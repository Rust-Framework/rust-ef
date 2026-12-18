//! Real-PostgreSQL integration tests for the migration advisory lock (E-02)
//! and transient/unique error helpers (E-06).
//!
//! Set `RUST_EF_PG_URL` to a disposable PostgreSQL database; when the variable
//! is unset the tests skip (like `postgres_crud_tests.rs`). When it is set but
//! the server cannot be reached the tests fail loudly instead of producing a
//! false green. Run with `--test-threads=1` because the engine lock has one
//! shared name per database.
//!
//! ```powershell
//! $env:RUST_EF_PG_URL = 'postgresql://postgres:<password>@127.0.0.1:5432/postgres'
//! cargo +1.99.1 test -p rust-ef --test postgres_migration_lock_tests -- --test-threads=1
//! ```
//!
//! The tests only touch scratch tables under the `ef_pg_*` prefixes and their
//! own migration-history rows (`it_pg_*`); no pre-existing object is dropped.

use rust_ef::error::{retry_transient, EFError, EFErrorCode, RetryPolicy};
use rust_ef::migration::{
    Migration, MigrationDialect, MigrationEngine, MigrationLockOptions, MIGRATION_LOCK_NAME,
};
use rust_ef::provider::{DbValue, IDatabaseProvider};
use rust_ef_postgres::PostgresProvider;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// All tests in this file share the database-wide migration lock name and a
/// small test table namespace, so they serialize even if the test harness runs
/// them in parallel (`--test-threads=1` is still recommended for shared CI DBs).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn pg_url() -> Option<String> {
    std::env::var("RUST_EF_PG_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
}

/// Drops tables left behind by an earlier failed run of this file. Only tables
/// under this file's dedicated prefixes are touched; history rows not owned by
/// this file are left alone.
async fn cleanup_test_artifacts(provider: &dyn IDatabaseProvider) {
    let mut conn = match provider.get_connection().await {
        Ok(conn) => conn,
        Err(_) => return,
    };
    let tables = conn
        .query(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = current_schema() AND ( \
               table_name LIKE 'ef_pg_lock_it_%' \
               OR table_name LIKE 'ef_pg_lock_wait_%' \
               OR table_name LIKE 'ef_pg_e06_it_%')",
            &[],
        )
        .await
        .unwrap_or_default();
    for row in tables {
        if let Some(DbValue::String(name)) = row.first() {
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let _ = provider
                    .execute_migration_command(&format!("DROP TABLE IF EXISTS \"{name}\""))
                    .await;
            }
        }
    }
    let _ = provider
        .execute_migration_command(
            "DELETE FROM \"__ef_migrations_history\" \
             WHERE migration_id LIKE 'it_pg_lock_%' OR migration_id LIKE 'it_pg_wait_%'",
        )
        .await;
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    format!("{:x}_{:x}", std::process::id(), nanos & 0xffff_ffff)
}

fn connect(url: &str) -> PostgresProvider {
    PostgresProvider::new_insecure(url, 5)
        .expect("RUST_EF_PG_URL is set but PostgreSQL is unreachable")
}

fn migration_for(dialect_table: &str, migration_id: &str) -> Migration {
    Migration {
        id: migration_id.to_string(),
        description: migration_id.to_string(),
        up_sql: format!(
            "CREATE TABLE \"{dialect_table}\" (\"id\" BIGINT NOT NULL PRIMARY KEY);\n\
             INSERT INTO \"__ef_migrations_history\" (\"migration_id\", \"product_version\") \
             VALUES ('{{migration_id}}', 'test');\n"
        ),
        down_sql: format!("DROP TABLE IF EXISTS \"{dialect_table}\";\n"),
    }
}

async fn drop_table(provider: &dyn IDatabaseProvider, table: &str) {
    let _ = provider
        .execute_migration_command(&format!("DROP TABLE IF EXISTS \"{table}\""))
        .await;
}

async fn delete_history_row(provider: &dyn IDatabaseProvider, migration_id: &str) {
    let _ = provider
        .execute_migration_command(&format!(
            "DELETE FROM \"__ef_migrations_history\" WHERE \"migration_id\" = '{migration_id}'"
        ))
        .await;
}

async fn history_count(provider: &dyn IDatabaseProvider, migration_id: &str) -> i64 {
    let mut conn = provider.get_connection().await.expect("connection");
    let rows = conn
        .query(
            "SELECT COUNT(*) FROM \"__ef_migrations_history\" WHERE \"migration_id\" = $1",
            &[DbValue::String(migration_id.to_string())],
        )
        .await
        .expect("history count query");
    match rows.first().and_then(|row| row.first()) {
        Some(DbValue::I64(count)) => *count,
        Some(DbValue::I32(count)) => i64::from(*count),
        other => panic!("unexpected COUNT(*) value: {other:?}"),
    }
}

async fn table_exists(provider: &dyn IDatabaseProvider, table: &str) -> bool {
    let mut conn = provider.get_connection().await.expect("connection");
    let rows = conn
        .query(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = current_schema() AND table_name = $1",
            &[DbValue::String(table.to_string())],
        )
        .await
        .expect("table existence query");
    matches!(
        rows.first().and_then(|row| row.first()),
        Some(DbValue::I64(1)) | Some(DbValue::I32(1))
    )
}

#[tokio::test]
async fn postgres_lock_is_connection_bound_times_out_and_releases() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_lock_is_connection_bound_times_out_and_releases: RUST_EF_PG_URL not set"
        );
        return;
    };
    let _serial = SERIAL.lock().await;
    let provider = connect(&url);
    cleanup_test_artifacts(&provider).await;
    let name = format!("rust_ef_pg_it_{}", unique_suffix());

    // 1. Instance A acquires the lock.
    let mut conn_a = provider.get_connection().await.expect("connection A");
    let acquired = conn_a
        .as_migration_lock()
        .expect("PostgreSQL implements IMigrationLock")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("pg_try_advisory_lock on A");
    assert!(acquired, "first instance acquires the free lock");

    // 2. Instance B waits (fractional timeout) and times out. PostgreSQL
    //    honors the timeout directly (busy-polled in 50 ms slices); it must
    //    not return immediately and must stay bounded.
    let mut conn_b = provider.get_connection().await.expect("connection B");
    let started = Instant::now();
    let acquired_b = conn_b
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_millis(250))
        .await
        .expect("pg_try_advisory_lock on B");
    let waited = started.elapsed();
    assert!(
        !acquired_b,
        "second connection must not acquire a held lock"
    );
    assert!(
        waited >= Duration::from_millis(150),
        "advisory lock wait must respect the timeout, waited {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(3),
        "advisory lock wait must be bounded, waited {waited:?}"
    );

    // 3. Release on A lets B acquire the same name.
    conn_a
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("pg_advisory_unlock on A");
    let acquired_b = conn_b
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("pg_try_advisory_lock on B after release");
    assert!(acquired_b, "B acquires after A releases");
    conn_b
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("pg_advisory_unlock on B");

    // 4. Discarding the owning connection (physical close) releases the lock.
    //    PostgreSQL rolls back and releases session advisory locks on disconnect.
    let mut conn_c = provider.get_connection().await.expect("connection C");
    let acquired_c = conn_c
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("pg_try_advisory_lock on C");
    assert!(acquired_c);
    conn_c.discard();

    let mut conn_d = provider.get_connection().await.expect("connection D");
    let acquired_d = conn_d
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(&name, Duration::from_secs(2))
        .await
        .expect("pg_try_advisory_lock on D after drop");
    assert!(
        acquired_d,
        "a lock held on a discarded connection must be released server-side"
    );
    conn_d
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(&name)
        .await
        .expect("pg_advisory_unlock on D");
}

#[tokio::test]
async fn postgres_engine_apply_is_mutually_exclusive_across_instances() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_engine_apply_is_mutually_exclusive_across_instances: RUST_EF_PG_URL not set"
        );
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_pg_lock_it_{suffix}");
    let migration_id = format!("it_pg_lock_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider_a = Arc::new(connect(&url));
    let provider_b = Arc::new(connect(&url));
    let probe = connect(&url);
    cleanup_test_artifacts(&probe).await;

    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;

    let migration = migration_for(&table, &migration_id);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let engine_a = MigrationEngine::new(MigrationDialect::Postgres);
    let engine_b = MigrationEngine::new(MigrationDialect::Postgres);

    let task_a = {
        let provider = provider_a.clone();
        let barrier = barrier.clone();
        let migration = migration.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            engine_a.apply(provider.as_ref(), &migration).await
        })
    };
    let task_b = {
        let provider = provider_b.clone();
        let barrier = barrier.clone();
        let migration = migration.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            engine_b.apply(provider.as_ref(), &migration).await
        })
    };
    let (result_a, result_b) = tokio::join!(task_a, task_b);
    let result_a = result_a.expect("task A joins");
    let result_b = result_b.expect("task B joins");
    assert!(result_a.is_ok(), "instance A apply failed: {result_a:?}");
    assert!(
        result_b.is_ok(),
        "instance B apply failed (race between history check and lock): {result_b:?}"
    );

    assert_eq!(
        history_count(&probe, &migration_id).await,
        1,
        "exactly one history row is recorded"
    );
    assert!(
        table_exists(&probe, &table).await,
        "the migrated table exists"
    );

    // The engine must have released the shared lock: a fresh provider (new
    // pool, different physical connections) acquires it immediately.
    let mut lock_conn = probe.get_connection().await.expect("lock probe");
    let acquired = lock_conn
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(MIGRATION_LOCK_NAME, Duration::from_millis(500))
        .await
        .expect("advisory lock after apply");
    assert!(
        acquired,
        "migration lock must not leak back into the connection pool"
    );
    lock_conn
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(MIGRATION_LOCK_NAME)
        .await
        .expect("release probe lock");

    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;
}

#[tokio::test]
async fn postgres_engine_lock_timeout_errors_when_pending_and_skips_when_completed() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_engine_lock_timeout_errors_when_pending_and_skips_when_completed: \
             RUST_EF_PG_URL not set"
        );
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_pg_lock_wait_{suffix}");
    let migration_id = format!("it_pg_wait_{suffix}");
    let _serial = SERIAL.lock().await;
    let probe = connect(&url);
    let contender = connect(&url);
    cleanup_test_artifacts(&probe).await;
    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;

    // Instance A holds the shared migration lock.
    let mut holder = probe.get_connection().await.expect("holder connection");
    let acquired = holder
        .as_migration_lock()
        .expect("lock port")
        .try_acquire_migration_lock(MIGRATION_LOCK_NAME, Duration::from_secs(2))
        .await
        .expect("holder advisory lock");
    assert!(acquired, "holder acquires the free migration lock");

    let migration = migration_for(&table, &migration_id);
    let engine = MigrationEngine::new(MigrationDialect::Postgres);
    let short_wait = MigrationLockOptions {
        enabled: true,
        timeout: Duration::from_millis(250),
    };

    // Pending + timeout: must be an error, never a silent success.
    let started = Instant::now();
    let err = engine
        .apply_with_options(&contender, &migration, &short_wait)
        .await
        .expect_err("pending migration timed out on the lock must not report success");
    assert!(
        matches!(err, EFError::Migration(..)),
        "expected EFError::Migration, got {err:?}"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "contender actually waited for the lock"
    );
    assert!(
        !table_exists(&probe, &table).await,
        "the failed contender must not have created the table"
    );

    // Instance A applies the migration while still holding the lock (simulated
    // with the unlocked path on a third connection).
    engine
        .apply_with_options(&contender, &migration, &MigrationLockOptions::disabled())
        .await
        .expect("holder-side migration applies");

    // Now the timeout sees the recorded history row and skips as complete.
    engine
        .apply_with_options(&contender, &migration, &short_wait)
        .await
        .expect("an already recorded migration is skipped on lock timeout");

    holder
        .as_migration_lock()
        .expect("lock port")
        .release_migration_lock(MIGRATION_LOCK_NAME)
        .await
        .expect("holder release");

    assert_eq!(history_count(&probe, &migration_id).await, 1);
    drop_table(&probe, &table).await;
    delete_history_row(&probe, &migration_id).await;
}

#[tokio::test]
async fn postgres_unique_violation_maps_to_typed_non_transient_conflict() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_unique_violation_maps_to_typed_non_transient_conflict: \
             RUST_EF_PG_URL not set"
        );
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_pg_e06_it_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider = connect(&url);
    cleanup_test_artifacts(&provider).await;

    let constraint = format!("ux_{suffix}_code");
    provider
        .execute_migration_command(&format!(
            "CREATE TABLE \"{table}\" (\
             \"id\" BIGINT NOT NULL PRIMARY KEY, \
             \"code\" VARCHAR(32) NOT NULL, \
             \"note\" VARCHAR(32) NULL, \
             CONSTRAINT \"{constraint}\" UNIQUE (\"code\"))"
        ))
        .await
        .expect("create fixture table");
    provider
        .execute_migration_command(&format!(
            "INSERT INTO \"{table}\" (\"id\", \"code\", \"note\") \
             VALUES (1, 'a', 'first'), (2, 'b', 'initial')"
        ))
        .await
        .expect("seed fixture rows");

    // UniqueViolation: typed, non-transient, mapped to 409 by AppError.
    let unique = provider
        .execute_migration_command(&format!(
            "INSERT INTO \"{table}\" (\"id\", \"code\", \"note\") VALUES (3, 'a', 'duplicate')"
        ))
        .await
        .expect_err("duplicate unique key must fail");
    match &unique {
        EFError::UniqueViolation {
            constraint: driver_constraint,
            table: driver_table,
        } => {
            assert_eq!(
                driver_constraint.as_deref(),
                Some(constraint.as_str()),
                "PostgreSQL 23505 exposes the constraint name"
            );
            assert!(
                driver_table.as_deref().is_none_or(|name| name == table),
                "unexpected table metadata: {driver_table:?}"
            );
        }
        other => panic!("expected EFError::UniqueViolation, got {other:?}"),
    }
    assert_eq!(unique.code(), EFErrorCode::UniqueViolation);
    assert!(
        !unique.is_transient(),
        "unique violations are not transient"
    );
    let app_error: rust_core::AppError = unique.into();
    assert_eq!(app_error.status_code(), 409);

    drop_table(&provider, &table).await;
}

#[tokio::test]
async fn postgres_real_deadlock_aborts_with_transient_40p01() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_real_deadlock_aborts_with_transient_40p01: RUST_EF_PG_URL not set"
        );
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_pg_e06_it_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider = Arc::new(connect(&url));
    cleanup_test_artifacts(provider.as_ref()).await;

    provider
        .execute_migration_command(&format!(
            "CREATE TABLE \"{table}\" (\
             \"id\" BIGINT NOT NULL PRIMARY KEY, \
             \"note\" VARCHAR(32) NULL)"
        ))
        .await
        .expect("create fixture table");
    provider
        .execute_migration_command(&format!(
            "INSERT INTO \"{table}\" (\"id\", \"note\") VALUES (1, 'one'), (2, 'two')"
        ))
        .await
        .expect("seed fixture rows");

    // Two transactions lock rows in opposite order; the deadlock detector
    // aborts one with SQLSTATE 40P01 (deadlock_detected).
    let barrier = Arc::new(tokio::sync::Barrier::new(2));

    let holder = {
        let provider = provider.clone();
        let barrier = barrier.clone();
        let table = table.clone();
        tokio::spawn(async move {
            let mut conn = provider.get_connection().await.expect("holder connection");
            conn.begin_transaction().await.expect("holder begin");
            let _ = conn
                .query(
                    &format!("SELECT \"id\" FROM \"{table}\" WHERE \"id\" = 1 FOR UPDATE"),
                    &[],
                )
                .await
                .expect("holder row lock");
            barrier.wait().await;
            let result = conn
                .execute(
                    &format!("UPDATE \"{table}\" SET \"note\" = 'h' WHERE \"id\" = 2"),
                    &[],
                )
                .await;
            let _ = conn.rollback_transaction().await;
            result
        })
    };
    let contender = {
        let provider = provider.clone();
        let barrier = barrier.clone();
        let table = table.clone();
        tokio::spawn(async move {
            let mut conn = provider
                .get_connection()
                .await
                .expect("contender connection");
            conn.begin_transaction().await.expect("contender begin");
            let _ = conn
                .query(
                    &format!("SELECT \"id\" FROM \"{table}\" WHERE \"id\" = 2 FOR UPDATE"),
                    &[],
                )
                .await
                .expect("contender row lock");
            barrier.wait().await;
            let result = conn
                .execute(
                    &format!("UPDATE \"{table}\" SET \"note\" = 'v' WHERE \"id\" = 1"),
                    &[],
                )
                .await;
            let _ = conn.rollback_transaction().await;
            result
        })
    };

    let (holder_result, contender_result) = tokio::join!(holder, contender);
    let holder_result = holder_result.expect("holder task joins");
    let contender_result = contender_result.expect("contender task joins");

    let aborted = [holder_result, contender_result]
        .into_iter()
        .filter_map(|result| result.err())
        .collect::<Vec<_>>();
    assert!(
        !aborted.is_empty(),
        "the deadlock must abort one transaction with a server error"
    );
    let victim = &aborted[0];
    match victim {
        EFError::Database(info, _) => {
            assert_eq!(
                info.sqlstate.as_deref(),
                Some("40P01"),
                "PG deadlock reports SQLSTATE 40P01: {info:?}"
            );
        }
        other => panic!("expected EFError::Database(40P01), got {other:?}"),
    }
    assert!(
        victim.is_transient(),
        "PG 40P01 deadlock must classify as transient"
    );

    drop_table(provider.as_ref(), &table).await;
}

#[tokio::test]
async fn postgres_lock_timeout_is_transient_and_bounded_retry_succeeds() {
    let Some(url) = pg_url() else {
        eprintln!(
            "skip postgres_lock_timeout_is_transient_and_bounded_retry_succeeds: \
             RUST_EF_PG_URL not set"
        );
        return;
    };
    let suffix = unique_suffix();
    let table = format!("ef_pg_e06_it_{suffix}");
    let _serial = SERIAL.lock().await;
    let provider = Arc::new(connect(&url));
    cleanup_test_artifacts(provider.as_ref()).await;

    provider
        .execute_migration_command(&format!(
            "CREATE TABLE \"{table}\" (\
             \"id\" BIGINT NOT NULL PRIMARY KEY, \
             \"note\" VARCHAR(32) NULL)"
        ))
        .await
        .expect("create fixture table");
    provider
        .execute_migration_command(&format!(
            "INSERT INTO \"{table}\" (\"id\", \"note\") VALUES (2, 'initial')"
        ))
        .await
        .expect("seed fixture row");

    // Holder locks row 2 and stays in its transaction until the victim's
    // first attempt times out (lock_timeout), then releases it so the retry
    // can succeed.
    let mut holder = provider.get_connection().await.expect("holder");
    holder.begin_transaction().await.expect("holder begin");
    let _ = holder
        .query(
            &format!("SELECT \"id\" FROM \"{table}\" WHERE \"id\" = 2 FOR UPDATE"),
            &[],
        )
        .await
        .expect("holder row lock");
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let release_task = tokio::spawn(async move {
        let _ = release_rx.await;
        let _ = holder.rollback_transaction().await;
    });

    let attempts = Arc::new(AtomicUsize::new(0));
    let provider_for_op = provider.clone();
    let table_for_op = table.clone();
    let attempts_for_op = attempts.clone();
    let mut release_signal = Some(release_tx);
    let op = move || {
        let provider = provider_for_op.clone();
        let table = table_for_op.clone();
        let attempts = attempts_for_op.clone();
        // Only the first attempt owns the signal: it releases the holder's row
        // lock after its own lock timeout, so the retry cannot race a sleep.
        let release_signal = release_signal.take();
        async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            let mut conn = provider.get_connection().await?;
            conn.begin_transaction().await?;
            conn.execute_ddl("SET LOCAL lock_timeout = '600ms'").await?;
            let result = conn
                .execute(
                    &format!("UPDATE \"{table}\" SET \"note\" = $1 WHERE \"id\" = 2"),
                    &[DbValue::String("retried".into())],
                )
                .await;
            match result {
                Ok(_) => {
                    conn.commit_transaction().await?;
                    Ok(())
                }
                Err(err) => {
                    let _ = conn.rollback_transaction().await;
                    if let Some(tx) = release_signal {
                        let _ = tx.send(());
                    }
                    Err(err)
                }
            }
        }
    };

    let policy = RetryPolicy::constant(3, Duration::from_millis(700));
    retry_transient(op, &policy)
        .await
        .expect("retry_transient succeeds after the row lock is released");
    release_task.await.expect("release task joins");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "the first attempt hit the lock timeout and exactly one retry succeeded"
    );

    let mut check = provider.get_connection().await.expect("check");
    let rows = check
        .query(
            &format!("SELECT \"note\" FROM \"{table}\" WHERE \"id\" = 2"),
            &[],
        )
        .await
        .expect("read updated row");
    assert_eq!(
        rows.first().and_then(|row| row.first()),
        Some(&DbValue::String("retried".to_string()))
    );

    drop_table(provider.as_ref(), &table).await;
}
