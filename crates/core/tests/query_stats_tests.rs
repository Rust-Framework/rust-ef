//! Per-`DbContext` query-statistics counters (R3 remaining gap).
//!
//! Real SQLite in-memory / file-database assertions:
//! - a fresh context reports zero counters;
//! - read statements increment `select_count` only;
//! - `save_changes` writes increment `execute_count` only;
//! - statements inside and outside a transaction are both counted, and the
//!   accumulated counters remain visible after commit;
//! - `include` batch loads are counted as reads;
//! - two contexts keep independent counters;
//! - the per-context counters do not write to the shared provider's pool
//!   metrics;
//! - raw SQL (`sql_query` / `sql_query_rows`), `execute_update` /
//!   `execute_delete`, batch INSERTs, and rolled-back transactions are
//!   attributed to the documented bucket;
//! - migration DDL and seed data do not touch the request-level counters.

use rust_ef::db_context::{DbContext, DbContextOptionsBuilder};
use rust_ef::error::EFError;
use rust_ef::observability::QueryStats;
use rust_ef::prelude::*;
use rust_ef::provider::DbValue;
use rust_ef::FromRow;
use rust_ef_sqlite::DbContextOptionsBuilderExt as _;

fn in_memory_ctx() -> DbContext {
    let mut builder = DbContextOptionsBuilder::new();
    builder.use_sqlite_in_memory();
    DbContext::from_options(&builder.build()).expect("DbContext")
}

/// Explicit primary key, no auto-increment: the INSERT path is `execute`
/// only (no `last_insert_id` readback SELECT).
#[derive(Debug, Clone, EntityType)]
#[table("qstats_items")]
struct QsItem {
    #[primary_key]
    id: i32,
    #[required]
    name: String,
}

#[derive(Debug, Clone, EntityType)]
#[table("qstats_blogs")]
struct QsBlog {
    #[primary_key]
    #[auto_increment]
    blog_id: i32,
    #[required]
    title: String,
    #[navigation]
    posts: HasMany<QsPost>,
}

#[derive(Debug, Clone, EntityType)]
#[table("qstats_posts")]
struct QsPost {
    #[primary_key]
    #[auto_increment]
    post_id: i32,
    #[required]
    title: String,
    #[foreign_key(QsBlog)]
    blog_id: i32,
    #[navigation]
    blog: BelongsTo<QsBlog>,
}

/// Auto-increment entity: a batch INSERT is followed by one
/// `last_insert_rowid()` readback SELECT (SQLite has no RETURNING).
#[derive(Debug, Clone, EntityType)]
#[table("qstats_inc")]
struct QsIncItem {
    #[primary_key]
    #[auto_increment]
    id: i32,
    #[required]
    name: String,
}

/// Positional row target for `sql_query_rows`.
#[derive(Debug, Clone, PartialEq, FromRow)]
struct QsNameRow {
    name: String,
}

#[tokio::test]
async fn fresh_context_reports_zero_stats() {
    let ctx = in_memory_ctx();
    assert_eq!(ctx.query_stats(), QueryStats::default());
    assert_eq!(ctx.query_stats().select_count, 0);
    assert_eq!(ctx.query_stats().execute_count, 0);
}

#[tokio::test]
async fn read_query_increments_select_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let items = ctx.set::<QsItem>().query().to_list().await.expect("query");
    assert_eq!(items.len(), 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.select_count, 1, "one to_list read");
    assert_eq!(stats.execute_count, 0, "no write statement");
}

#[tokio::test]
async fn save_changes_write_increments_execute_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    let saved = ctx.save_changes().await.expect("insert");
    assert_eq!(saved.added, 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one INSERT");
    assert_eq!(stats.select_count, 0, "insert does not read");

    ctx.update::<QsItem>(QsItem {
        id: 1,
        name: "alpha-edited".into(),
    });
    let updated = ctx.save_changes().await.expect("update");
    assert_eq!(updated.updated, 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 2, "one INSERT + one UPDATE");
    assert_eq!(stats.select_count, 0, "update does not read");
}

#[tokio::test]
async fn statements_inside_and_outside_transaction_are_counted() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    ctx.use_transaction(|ctx| {
        Box::pin(async move {
            ctx.add::<QsItem>(QsItem {
                id: 1,
                name: "txn".into(),
            });
            ctx.save_changes().await?;
            let items = ctx.set::<QsItem>().query().to_list().await?;
            assert_eq!(items.len(), 1);
            Ok::<_, EFError>(())
        })
    })
    .await
    .expect("transaction commits");

    // Counters survive the commit and cover statements issued on the
    // transaction connection.
    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one INSERT inside the transaction");
    assert_eq!(stats.select_count, 1, "one read inside the transaction");

    // A statement issued outside the transaction (pooled connection) counts
    // on the same context counters.
    let count = ctx.set::<QsItem>().query().count().await.expect("count");
    assert_eq!(count, 1);
    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1);
    assert_eq!(
        stats.select_count, 2,
        "one more read outside the transaction"
    );
}

#[tokio::test]
async fn include_batch_load_is_counted_as_select() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsBlog>();
    ctx.set::<QsPost>();
    ctx.ensure_created().await.expect("schema");

    ctx.add::<QsBlog>(QsBlog {
        blog_id: 0,
        title: "blog".into(),
        posts: HasMany::new(),
    });
    ctx.save_changes().await.expect("seed blog");
    let blog_id = ctx
        .set::<QsBlog>()
        .query()
        .to_list()
        .await
        .expect("blog id")[0]
        .blog_id;

    ctx.add::<QsPost>(QsPost {
        post_id: 0,
        title: "p1".into(),
        blog_id,
        blog: BelongsTo::new(),
    });
    ctx.add::<QsPost>(QsPost {
        post_id: 0,
        title: "p2".into(),
        blog_id,
        blog: BelongsTo::new(),
    });
    ctx.save_changes().await.expect("seed posts");
    ctx.reset_query_stats();

    let blogs = linq!(ctx.set::<QsBlog>(); include b.posts)
        .to_list()
        .await
        .expect("include query");
    assert_eq!(blogs.len(), 1);
    assert_eq!(blogs[0].posts.len(), 2);

    let stats = ctx.query_stats();
    // Main blog query plus the include batch load for posts.
    assert!(stats.select_count >= 2, "include issues read statements");
    assert_eq!(stats.execute_count, 0, "include does not write");
}

#[tokio::test]
async fn two_contexts_do_not_share_counters() {
    let mut first = in_memory_ctx();
    let mut second = in_memory_ctx();
    first.set::<QsItem>();
    second.set::<QsItem>();
    first.ensure_created().await.expect("schema first");
    second.ensure_created().await.expect("schema second");
    first.reset_query_stats();
    second.reset_query_stats();

    let _ = first
        .set::<QsItem>()
        .query()
        .to_list()
        .await
        .expect("first read");

    let first_stats = first.query_stats();
    let second_stats = second.query_stats();
    assert_eq!(first_stats.select_count, 1);
    assert_eq!(first_stats.execute_count, 0);
    assert_eq!(second_stats.select_count, 0);
    assert_eq!(second_stats.execute_count, 0);
}

#[tokio::test]
async fn counters_do_not_feed_pool_metrics() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");

    let before = ctx.provider().pool_metrics();
    let _ = ctx.set::<QsItem>().query().to_list().await.expect("read");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "pool".into(),
    });
    ctx.save_changes().await.expect("write");
    let after = ctx.provider().pool_metrics();

    // The per-context counter must not record onto the shared provider's pool
    // snapshot. In-memory SQLite exposes no pool; if a snapshot is present,
    // the slow-query counter must be unchanged by these statements.
    match (before, after) {
        (Some(before), Some(after)) => {
            assert_eq!(before.slow_query_total, after.slow_query_total);
            assert_eq!(before.acquire_total, after.acquire_total);
        }
        (None, None) => {}
        _ => panic!("pool metrics presence changed between snapshots"),
    }
}

// ---------------------------------------------------------------------------
// Raw SQL, bulk DML, rollback, concurrency and DDL attribution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn raw_sql_query_counts_as_select_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let rows: Vec<QsItem> = ctx
        .sql_query(
            "SELECT \"id\", \"name\" FROM \"qstats_items\" WHERE \"name\" = ?",
            &[DbValue::String("alpha".into())],
        )
        .await
        .expect("sql_query");
    assert_eq!(rows.len(), 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.select_count, 1, "raw SELECT is one read");
    assert_eq!(stats.execute_count, 0, "raw SELECT does not write");
}

#[tokio::test]
async fn raw_sql_query_rows_counts_as_select_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let rows: Vec<QsNameRow> = ctx
        .sql_query_rows("SELECT \"name\" FROM \"qstats_items\"", &[])
        .await
        .expect("sql_query_rows");
    assert_eq!(rows.len(), 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.select_count, 1, "raw report SELECT is one read");
    assert_eq!(stats.execute_count, 0);
}

#[tokio::test]
async fn execute_update_counts_as_execute_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let affected = ctx
        .set::<QsItem>()
        .query()
        .filter(linq!(|i: QsItem| i.id == 1))
        .execute_update()
        .set_column(QsItem::COLUMN_NAME, "beta")
        .execute()
        .await
        .expect("execute_update");
    assert_eq!(affected, 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one bulk UPDATE");
    assert_eq!(stats.select_count, 0, "execute_update does not read");
}

#[tokio::test]
async fn execute_delete_counts_as_execute_only() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let affected = ctx
        .set::<QsItem>()
        .query()
        .filter(linq!(|i: QsItem| i.id == 1))
        .execute_delete()
        .await
        .expect("execute_delete");
    assert_eq!(affected, 1);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one bulk DELETE");
    assert_eq!(stats.select_count, 0, "execute_delete does not read");
}

#[tokio::test]
async fn batch_insert_explicit_pk_counts_one_execute() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    for id in 1..=3 {
        ctx.add::<QsItem>(QsItem {
            id,
            name: format!("n{id}"),
        });
    }
    let saved = ctx.save_changes().await.expect("batch insert");
    assert_eq!(saved.added, 3);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one multi-value INSERT batch");
    assert_eq!(
        stats.select_count, 0,
        "explicit PK has no last-insert-id readback SELECT"
    );
}

#[tokio::test]
async fn batch_insert_auto_increment_counts_execute_plus_readback_select() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsIncItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    for _ in 1..=3 {
        ctx.add::<QsIncItem>(QsIncItem {
            id: 0,
            name: "x".into(),
        });
    }
    let saved = ctx.save_changes().await.expect("batch insert");
    assert_eq!(saved.added, 3);

    let stats = ctx.query_stats();
    assert_eq!(stats.execute_count, 1, "one INSERT batch");
    assert_eq!(
        stats.select_count, 1,
        "one last_insert_rowid() readback SELECT for the batch"
    );
}

#[tokio::test]
async fn rolled_back_transaction_statements_are_retained_in_counters() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    let result: Result<(), EFError> = ctx
        .use_transaction(|ctx| {
            Box::pin(async move {
                ctx.add::<QsItem>(QsItem {
                    id: 1,
                    name: "txn".into(),
                });
                ctx.save_changes().await?;
                let items = ctx.set::<QsItem>().query().to_list().await?;
                assert_eq!(items.len(), 1);
                Err(EFError::transaction("abort"))
            })
        })
        .await;
    assert!(result.is_err());

    // Counters survive the rollback: the statements issued inside the
    // aborted transaction still count, and BEGIN/ROLLBACK control statements
    // are not counted.
    let stats = ctx.query_stats();
    assert_eq!(
        stats.execute_count, 1,
        "one INSERT inside the aborted transaction"
    );
    assert_eq!(
        stats.select_count, 1,
        "one read inside the aborted transaction"
    );

    // The write itself was rolled back; the follow-up read is after this
    // snapshot, so it does not enter the assertions above.
    let count = ctx.set::<QsItem>().query().count().await.expect("count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn manual_rollback_retains_statement_counts() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "alpha".into(),
    });
    ctx.save_changes().await.expect("seed");
    ctx.reset_query_stats();

    let txn = ctx.begin_transaction().await.expect("begin");
    let affected = ctx
        .set::<QsItem>()
        .query()
        .filter(linq!(|i: QsItem| i.id == 1))
        .execute_update()
        .set_column(QsItem::COLUMN_NAME, "beta")
        .execute()
        .await
        .expect("update");
    assert_eq!(affected, 1);
    txn.rollback().await.expect("rollback");

    let stats = ctx.query_stats();
    assert_eq!(
        stats.execute_count, 1,
        "bulk UPDATE counted despite rollback"
    );
    assert_eq!(stats.select_count, 0);
}

#[tokio::test]
async fn concurrent_parallel_queries_do_not_lose_counts() {
    // A `DbContext` is not `Sync`, so the public concurrency shape is one
    // context per task; the shared per-session counters must not lose an
    // increment when the two futures run on parallel workers.
    let mut first = in_memory_ctx();
    let mut second = in_memory_ctx();
    first.set::<QsItem>();
    second.set::<QsItem>();
    first.ensure_created().await.expect("schema first");
    second.ensure_created().await.expect("schema second");
    first.add::<QsItem>(QsItem {
        id: 1,
        name: "a".into(),
    });
    second.add::<QsItem>(QsItem {
        id: 1,
        name: "b".into(),
    });
    first.save_changes().await.expect("seed first");
    second.save_changes().await.expect("seed second");
    first.reset_query_stats();
    second.reset_query_stats();

    let (first_items, second_items) = tokio::join!(
        first.set::<QsItem>().query().to_list(),
        second.set::<QsItem>().query().to_list(),
    );
    assert_eq!(first_items.expect("first read").len(), 1);
    assert_eq!(second_items.expect("second read").len(), 1);

    // Once both futures have completed, the relaxed atomic snapshot is exact:
    // each context recorded its own read with no lost increment.
    assert_eq!(first.query_stats().select_count, 1);
    assert_eq!(second.query_stats().select_count, 1);
    assert_eq!(first.query_stats().execute_count, 0);
    assert_eq!(second.query_stats().execute_count, 0);
}

#[tokio::test]
async fn file_db_pool_metrics_are_not_polluted_by_counters() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "rust_ef_qstats_pool_{}_{}.db",
        std::process::id(),
        unique
    ));
    let wal = path.with_extension("db-wal");
    let shm = path.with_extension("db-shm");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&wal);
    let _ = std::fs::remove_file(&shm);

    let mut builder = DbContextOptionsBuilder::new();
    builder.use_sqlite_with(&path.to_string_lossy(), |options| {
        options.max_pool_size(2);
    });
    let mut ctx = DbContext::from_options(&builder.build()).expect("ctx");
    ctx.set::<QsItem>();
    ctx.ensure_created().await.expect("schema");
    ctx.reset_query_stats();

    let before = ctx.provider().pool_metrics();
    let _ = ctx.set::<QsItem>().query().to_list().await.expect("read");
    ctx.add::<QsItem>(QsItem {
        id: 1,
        name: "pool".into(),
    });
    ctx.save_changes().await.expect("write");
    let after = ctx.provider().pool_metrics();

    // A pooled file SQLite provider exposes a snapshot through the context
    // facade; the per-context counter must not write onto it.
    let (Some(before), Some(after)) = (before, after) else {
        panic!("file DB should expose a pool metrics snapshot");
    };
    // The per-context counter never records onto the shared provider recorder:
    // the slow-query counter stays unchanged.
    assert_eq!(before.slow_query_total, after.slow_query_total);
    // `acquire_total` belongs to the provider's acquisition path; the counter
    // does not touch it. It may rise as connections are lent, but never moves
    // backwards.
    assert!(after.acquire_total >= before.acquire_total);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&wal);
    let _ = std::fs::remove_file(&shm);
}

#[tokio::test]
async fn migration_ddl_does_not_touch_counters() {
    let mut ctx = in_memory_ctx();
    ctx.set::<QsItem>();
    ctx.reset_query_stats();
    ctx.ensure_created().await.expect("schema");

    let stats = ctx.query_stats();
    assert_eq!(stats.select_count, 0, "CREATE TABLE DDL is not a read");
    assert_eq!(
        stats.execute_count, 0,
        "CREATE TABLE DDL is not counted as a write"
    );
}
