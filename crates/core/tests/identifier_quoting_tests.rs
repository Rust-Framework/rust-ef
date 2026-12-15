//! 2.11 — every identifier position is quoted, in every provider.
//!
//! The regression this pins: rust-ef 2.10 quoted DDL table names, DML table
//! and column names, CTE names and subquery identifiers, but emitted runtime
//! `FROM` / `JOIN` / `GROUP BY` / `ORDER BY` / projection identifiers
//! verbatim. A table named `user` or `grant` therefore could be created and
//! then never read, which pushed downstream projects into renaming their
//! tables (`identity_user`, `access_grant`).
//!
//! Two kinds of evidence live here:
//! - text assertions on every statement shape, so a future branch that
//!   interpolates an identifier without quoting fails loudly;
//! - an end-to-end SQLite round trip on a table named `user` with a column
//!   named `order`, which is the exact shape PostgreSQL rejected.

use rust_ef::db_context::{DbContext, DbContextOptionsBuilder};
use rust_ef::prelude::*;
use rust_ef::provider::{DbValue, ISqlGenerator, QuoteStyle};
use rust_ef::query::{BoolExpr, FilterCondition, JoinKind, QueryBuilder, SelectItem};
use rust_ef_sqlite::DbContextOptionsBuilderExt as _;

#[derive(Debug, Clone, EntityType)]
#[table("user")]
struct ReservedUser {
    #[primary_key]
    #[auto_increment]
    pub id: i32,

    /// A column that is also a reserved word in PostgreSQL.
    #[column("order")]
    pub order: i64,

    #[required]
    #[max_length(32)]
    pub name: String,
}

#[derive(Debug, Clone, EntityType)]
#[table("grant")]
struct ReservedGrant {
    #[primary_key]
    #[auto_increment]
    pub id: i32,

    /// Column that is a reserved word in PostgreSQL.
    #[column("group")]
    pub group: i64,

    pub user_id: i32,
}

fn make_ctx() -> DbContext {
    let mut builder = DbContextOptionsBuilder::new();
    builder.use_sqlite_in_memory();
    let options = builder.build();
    DbContext::from_options(&options).expect("context")
}

/// A generator that only overrides the delimiter pair, mimicking MySQL without
/// making `rust-ef` (core) depend on the MySQL provider crate.
struct BacktickGenerator;

impl ISqlGenerator for BacktickGenerator {
    fn insert(&self, _: &str, _: &[&str], _: bool) -> String {
        String::new()
    }
    fn update(&self, _: &str, _: &[&str], _: &str) -> String {
        String::new()
    }
    fn delete(&self, _: &str, _: &str) -> String {
        String::new()
    }
    fn create_table(&self, _: &str, _: &[(String, String)]) -> String {
        String::new()
    }
    fn drop_table(&self, _: &str) -> String {
        String::new()
    }
    fn pagination(&self, skip: Option<usize>, take: Option<usize>) -> String {
        match (skip, take) {
            (Some(s), Some(t)) => format!("LIMIT {} OFFSET {}", t, s),
            (None, Some(t)) => format!("LIMIT {}", t),
            (Some(s), None) => format!("OFFSET {}", s),
            (None, None) => String::new(),
        }
    }
    fn parameter_placeholder(&self, _: usize) -> String {
        "?".to_string()
    }
    fn quote_style(&self) -> QuoteStyle {
        QuoteStyle::MYSQL
    }
    fn auto_increment_syntax(&self) -> &'static str {
        "AUTO_INCREMENT"
    }
}

// ---------------------------------------------------------------------------
// Statement shapes
// ---------------------------------------------------------------------------

#[test]
fn base_table_in_from_is_quoted() {
    let sql = QueryBuilder::<ReservedUser>::new("user").to_sql();
    assert!(
        sql.contains("FROM \"user\""),
        "runtime FROM must quote the table: {sql}"
    );
}

#[test]
fn reserved_word_column_in_where_is_quoted() {
    let sql = QueryBuilder::<ReservedUser>::new("user")
        .filter(BoolExpr::Filter(FilterCondition::with_values(
            "order",
            ">",
            vec![DbValue::I64(0)],
        )))
        .to_sql();
    assert!(sql.contains("WHERE \"order\" > ?"), "{sql}");
}

#[test]
fn join_tables_and_both_key_sides_are_quoted() {
    let sql = QueryBuilder::<ReservedUser>::new("user")
        .join::<ReservedGrant>(JoinKind::Inner, &[("id", "user_id")])
        .to_sql();
    assert!(
        sql.contains("JOIN \"grant\" ON \"user\".\"id\" = \"grant\".\"user_id\""),
        "JOIN must quote the joined table and every key column: {sql}"
    );
}

#[test]
fn cte_reference_and_join_from_cte_are_quoted() {
    let sql = QueryBuilder::<ReservedUser>::new("user")
        .with_cte_internal("picked", "SELECT id FROM user", Vec::new(), &[])
        .from_cte("picked")
        .to_sql();
    assert!(sql.contains("WITH \"picked\" AS"), "{sql}");
    assert!(sql.contains("FROM \"picked\""), "{sql}");
}

#[test]
fn group_by_order_by_and_projection_are_quoted() {
    let sql = QueryBuilder::<ReservedUser>::new("user")
        .select_items(&[SelectItem::column("order"), SelectItem::sum("order")])
        .group_by(&["order"])
        .order_by_raw("sum_order")
        .to_sql();
    assert!(sql.contains("SELECT \"order\""), "{sql}");
    assert!(sql.contains("SUM(\"order\")"), "{sql}");
    assert!(
        sql.contains("AS \"order\"") || sql.contains("AS \"sum_order\""),
        "{sql}"
    );
    assert!(sql.contains("GROUP BY \"order\""), "{sql}");
    assert!(sql.contains("ORDER BY \"sum_order\""), "{sql}");
}

#[test]
fn bulk_update_quotes_table_and_set_columns() {
    let mut ctx = make_ctx();
    ctx.set::<ReservedUser>();
    let sql = ctx
        .set::<ReservedUser>()
        .query()
        .filter(linq!(|u: ReservedUser| u.order >= 0))
        .execute_update()
        .set_column(ReservedUser::COLUMN_ORDER, 5i64)
        .to_sql();
    assert!(
        sql.starts_with("UPDATE \"user\" SET \"order\" = ?"),
        "{sql}"
    );
}

#[test]
fn schema_qualified_table_quotes_each_part() {
    let sql = QueryBuilder::<ReservedUser>::new("app.user").to_sql();
    assert!(sql.contains("FROM \"app\".\"user\""), "{sql}");
}

#[test]
fn backtick_dialect_quotes_every_position() {
    let mut state = rust_ef::query::QueryState::new("user");
    state.set_projections(vec![SelectItem::column("order")]);
    state.group_bys = vec!["order".to_string()];
    let sql = state.to_sql_with(&BacktickGenerator);
    assert!(sql.contains("FROM `user`"), "{sql}");
    assert!(sql.contains("`order`"), "{sql}");
    assert!(
        !sql.contains('"'),
        "MySQL must not emit double quotes: {sql}"
    );
}

// ---------------------------------------------------------------------------
// End-to-end: the exact shape PostgreSQL rejected for the first adopter
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reserved_names_round_trip_through_create_select_update_delete() {
    let mut ctx = make_ctx();
    ctx.set::<ReservedUser>();
    ctx.ensure_created().await.expect("create table `user`");

    ctx.add::<ReservedUser>(ReservedUser {
        id: 1,
        order: 7,
        name: "first".into(),
    });
    ctx.save_changes().await.expect("insert into `user`");

    let rows = ctx
        .set::<ReservedUser>()
        .query()
        .filter(BoolExpr::Filter(FilterCondition::with_values(
            "order",
            ">",
            vec![DbValue::I64(0)],
        )))
        .to_list()
        .await
        .expect("select where `order` > 0");
    assert_eq!(rows.len(), 1, "reserved-word table must be readable");
    assert_eq!(rows[0].name, "first");

    let updated = ctx
        .set::<ReservedUser>()
        .query()
        .filter(BoolExpr::Filter(FilterCondition::with_values(
            "order",
            ">=",
            vec![DbValue::I64(0)],
        )))
        .execute_update()
        .set_column(ReservedUser::COLUMN_ORDER, 9i64)
        .execute()
        .await
        .expect("bulk update `user`.`order`");
    assert_eq!(updated, 1);

    let reloaded = ctx
        .set::<ReservedUser>()
        .query()
        .filter(linq!(|u: ReservedUser| u.id == 1))
        .to_list()
        .await
        .expect("select by primary key");
    assert_eq!(
        reloaded[0].order, 9,
        "bulk update must hit the quoted column"
    );

    let deleted = ctx
        .set::<ReservedUser>()
        .query()
        .filter(linq!(|u: ReservedUser| u.id == 1))
        .execute_delete()
        .await
        .expect("bulk delete from `user`");
    assert_eq!(deleted, 1);

    let empty: Vec<ReservedUser> = ctx
        .set::<ReservedUser>()
        .query()
        .to_list()
        .await
        .expect("select after delete");
    assert!(empty.is_empty());
}
