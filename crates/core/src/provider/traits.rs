//! Provider traits: `ISqlGenerator`, `IAsyncConnection`, `IDatabaseProvider`.

use crate::error::{EFError, EFResult};
use crate::schema::DbTable;
use async_trait::async_trait;

use super::db_value::DbValue;

/// Represents a SQL dialect with specific syntax for common operations.
pub trait ISqlGenerator: Send + Sync {
    /// Generates an INSERT statement.
    fn insert(&self, table: &str, columns: &[&str], returning: bool) -> String;
    /// Generates a multi-row INSERT statement with `row_count` value groups
    /// (`INSERT INTO t (c1, c2) VALUES (?, ?), (?, ?), ...`). Placeholders
    /// follow the dialect's numbering (`?` for SQLite/MySQL, `$n` for PG).
    fn insert_batch(&self, table: &str, columns: &[&str], row_count: usize) -> String {
        let _ = (table, columns, row_count);
        String::new()
    }
    /// Generates an UPDATE statement.
    fn update(&self, table: &str, set_columns: &[&str], where_clause: &str) -> String;
    /// Generates a batch UPDATE using `CASE pk_col WHEN ? THEN ?` for
    /// `row_count` rows, reducing N round trips to 1.
    ///
    /// The SET clause uses `2 * set_columns.len() * row_count` placeholders
    /// (numbered from 1). The caller-built `where_clause` must number its
    /// placeholders starting from `2 * set_columns.len() * row_count + 1`.
    ///
    /// Parameter layout (caller must arrange params in this order):
    /// - For each set column, for each row: `[pk_value, col_value]`
    /// - Then the `where_clause` params (PK IN-list + optional filter)
    fn update_batch(
        &self,
        table: &str,
        set_columns: &[&str],
        pk_col: &str,
        row_count: usize,
        where_clause: &str,
    ) -> String {
        let mut idx = 1usize;
        let mut sql = String::with_capacity(256 + set_columns.len() * row_count * 20);
        sql.push_str("UPDATE ");
        sql.push_str(&self.quote_identifier(table));
        sql.push_str(" SET ");
        let quoted_pk = self.quote_identifier(pk_col);
        for (i, col) in set_columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&self.quote_identifier(col));
            sql.push_str(" = CASE ");
            sql.push_str(&quoted_pk);
            sql.push(' ');
            for _ in 0..row_count {
                let pk_ph = self.parameter_placeholder(idx);
                idx += 1;
                let val_ph = self.parameter_placeholder(idx);
                idx += 1;
                sql.push_str("WHEN ");
                sql.push_str(&pk_ph);
                sql.push_str(" THEN ");
                sql.push_str(&val_ph);
                sql.push(' ');
            }
            sql.push_str("END");
        }
        sql.push_str(" WHERE ");
        sql.push_str(where_clause);
        sql
    }
    /// Generates a DELETE statement.
    fn delete(&self, table: &str, where_clause: &str) -> String;
    /// Generates a CREATE TABLE statement.
    fn create_table(&self, table: &str, columns: &[(String, String)]) -> String;
    /// Generates a DROP TABLE statement.
    fn drop_table(&self, table: &str) -> String;
    /// Generates a pagination clause.
    fn pagination(&self, skip: Option<usize>, take: Option<usize>) -> String;
    /// Returns the parameter placeholder (e.g., `$1` for PG, `?` for MySQL).
    fn parameter_placeholder(&self, index: usize) -> String;
    /// The delimiter pair this dialect quotes identifiers with.
    ///
    /// The only dialect difference in quoting is this pair: splitting a
    /// qualified name and doubling an embedded delimiter are shared, so a
    /// provider overrides this and not the algorithm.
    fn quote_style(&self) -> super::quoting::QuoteStyle {
        super::quoting::QuoteStyle::ANSI
    }

    /// Quotes one identifier (or dotted `schema.table` name) for this dialect.
    ///
    /// Every identifier position in generated SQL goes through this method:
    /// `FROM` / `JOIN` tables, projection columns and aliases, `WHERE` /
    /// `GROUP BY` / `ORDER BY` columns, `SET` targets, and the hand-built
    /// statements in the save pipeline. See [`QuoteStyle`](super::quoting::QuoteStyle).
    fn quote_identifier(&self, identifier: &str) -> String {
        self.quote_style().quote(identifier)
    }
    /// Returns the dialect-specific auto-increment syntax.
    fn auto_increment_syntax(&self) -> &'static str;

    /// Whether the dialect uses numbered placeholders (e.g. PostgreSQL `$1`,
    /// `$2`) where the index depends on position within the full statement.
    ///
    /// When `false` (SQLite/MySQL `?`), compiled filter SQL fragments are
    /// index-independent and can be cached across batches. When `true`, each
    /// batch must recompile the filter because placeholder numbering shifts.
    fn uses_numbered_placeholders(&self) -> bool {
        false
    }

    /// Whether the dialect can use the `CASE pk WHEN ? THEN ?` batch UPDATE.
    ///
    /// PostgreSQL does not propagate the SET target column's type into the
    /// CASE's parameter in `SET col = CASE pk WHEN $1 THEN $2 END`, so a
    /// mixed-type batch resolves numeric parameters to `text` and the update
    /// fails with SQLSTATE 42804. Such dialects fall back to per-row UPDATE,
    /// where each parameter is inferred from its own target column.
    fn supports_batch_update(&self) -> bool {
        true
    }

    /// Whether `insert_batch` includes a `RETURNING *` clause (PostgreSQL).
    /// When true, `execute_inserts` uses `query()` to read back generated PKs
    /// directly from the INSERT result set.
    fn supports_returning(&self) -> bool {
        false
    }

    /// SQL that retrieves the auto-increment key generated by the most recent
    /// batch INSERT. Returns `None` when the dialect uses `RETURNING` instead.
    /// - SQLite: `SELECT last_insert_rowid()` (returns the LAST rowid)
    /// - MySQL: `SELECT LAST_INSERT_ID()` (returns the FIRST generated ID)
    fn last_insert_id_sql(&self) -> Option<&'static str> {
        None
    }

    /// Whether `last_insert_id_sql()` returns the FIRST (MySQL) or LAST
    /// (SQLite) generated ID in a batch INSERT. The executor uses this to
    /// compute the full key sequence: `first_id..first_id+N` or
    /// `last_id-N+1..last_id`.
    fn last_insert_id_returns_first(&self) -> bool {
        true
    }

    /// Generates a batch UPSERT statement (`row_count` value groups).
    ///
    /// - SQLite/PostgreSQL: `INSERT INTO t (cols) VALUES (...) ON CONFLICT(conflict_cols) DO UPDATE SET ...`
    /// - MySQL: `INSERT INTO t (cols) VALUES (...) ON DUPLICATE KEY UPDATE ...`
    ///
    /// `columns` are the INSERT columns (excluding auto-increment).
    /// `conflict_cols` are the PK (or unique constraint) column names used as
    /// the conflict target. The UPDATE SET clause is generated for all
    /// `columns` that are NOT in `conflict_cols`.
    fn upsert_batch(
        &self,
        table: &str,
        columns: &[&str],
        conflict_cols: &[&str],
        row_count: usize,
    ) -> String {
        let _ = (table, columns, conflict_cols, row_count);
        String::new()
    }

    /// Generates a batch UPSERT where the listed columns are **incremented**
    /// on conflict instead of being overwritten from the inserted row.
    ///
    /// - SQLite/PostgreSQL: `... ON CONFLICT(conflict_cols) DO UPDATE SET
    ///   inc = inc + EXCLUDED.inc, other = EXCLUDED.other`
    /// - MySQL: `... ON DUPLICATE KEY UPDATE inc = inc + VALUES(inc), other = VALUES(other)`
    ///
    /// `columns` and `conflict_cols` follow [`upsert_batch`](Self::upsert_batch).
    /// `increment_cols` must be a subset of `columns` and disjoint from
    /// `conflict_cols`; the executor validates this. Parameters are the
    /// `row_count * columns.len()` VALUES values — the insertion value of an
    /// increment column is its delta and is bound exactly once.
    fn upsert_batch_increment(
        &self,
        table: &str,
        columns: &[&str],
        conflict_cols: &[&str],
        increment_cols: &[&str],
        row_count: usize,
    ) -> String {
        let _ = (table, columns, conflict_cols, increment_cols, row_count);
        String::new()
    }
}

/// ANSI SQL transaction isolation levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

/// Trait for async database connections.
#[async_trait]
pub trait IAsyncConnection: Send + Sync {
    /// Executes a query with parameters and returns the number of affected rows.
    async fn execute(&mut self, sql: &str, params: &[DbValue]) -> EFResult<u64>;
    /// Executes a query with parameters and returns rows.
    async fn query(&mut self, sql: &str, params: &[DbValue]) -> EFResult<Vec<Vec<DbValue>>>;
    /// Begins a transaction.
    async fn begin_transaction(&mut self) -> EFResult<()>;
    /// Begins a transaction with the requested isolation level.
    ///
    /// The default implementation begins the transaction and then calls
    /// [`set_transaction_isolation`](Self::set_transaction_isolation). Providers
    /// whose database requires the isolation level *before* the transaction
    /// starts (MySQL) override this method.
    async fn begin_transaction_with(&mut self, level: IsolationLevel) -> EFResult<()> {
        self.begin_transaction().await?;
        if let Err(e) = self.set_transaction_isolation(level).await {
            let _ = self.rollback_transaction().await;
            return Err(e);
        }
        Ok(())
    }
    /// Commits the current transaction.
    async fn commit_transaction(&mut self) -> EFResult<()>;
    /// Rolls back the current transaction.
    async fn rollback_transaction(&mut self) -> EFResult<()>;
    /// Creates a savepoint within the current transaction.
    async fn create_savepoint(&mut self, name: &str) -> EFResult<()>;
    /// Releases (commits) a previously created savepoint, discarding its rollback point.
    async fn release_savepoint(&mut self, name: &str) -> EFResult<()>;
    /// Rolls back to the named savepoint, preserving the outer transaction.
    async fn rollback_to_savepoint(&mut self, name: &str) -> EFResult<()>;
    /// Sets the isolation level of the current transaction.
    ///
    /// Provider-dependent: PostgreSQL accepts this after `BEGIN` and before the
    /// first query; MySQL requires the level at `START TRANSACTION` time and
    /// rejects this call. Prefer [`begin_transaction_with`](Self::begin_transaction_with).
    async fn set_transaction_isolation(&mut self, level: IsolationLevel) -> EFResult<()>;

    /// Synchronously discards the underlying connection without returning it
    /// to the pool.
    ///
    /// Used when a transaction is dropped unfinished or a commit/rollback
    /// fails: closing the connection lets the database roll back any open
    /// transaction, and prevents a poisoned connection from being reused.
    fn discard(self: Box<Self>);

    /// Sets the slow query threshold for this connection.
    ///
    /// Only available when the `tracing` feature is enabled on the core
    /// crate. Default implementation is a no-op; provider connections
    /// override to store the threshold for `QueryGuard` comparison.
    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&mut self, _threshold: std::time::Duration) {}

    /// Returns the migration advisory lock port for this connection, when the
    /// provider implements server-side locks.
    ///
    /// The default returns `None`: third-party providers that do not support
    /// advisory locks are unaffected, and the migration engine falls back to
    /// the unlocked execution path. The lock handle is never exposed to the
    /// pool (report §9.1).
    fn as_migration_lock(&mut self) -> Option<&mut dyn crate::migration::IMigrationLock> {
        None
    }

    /// Executes a DDL / transaction-control statement through the provider's
    /// text protocol.
    ///
    /// The default delegates to [`execute`](Self::execute); providers whose
    /// prepared-statement protocol rejects DDL (MySQL error 1295) override this
    /// so the migration engine can run DDL on the same connection that holds
    /// the advisory lock.
    async fn execute_ddl(&mut self, sql: &str) -> EFResult<u64> {
        self.execute(sql, &[]).await
    }
}

/// The database provider abstraction.
/// Corresponds to EFCore's provider model.
#[async_trait]
pub trait IDatabaseProvider: Send + Sync {
    /// Returns the SQL dialect generator for this provider.
    ///
    /// Implementations are stateless, so a `&'static` reference is returned —
    /// no heap allocation per call.
    fn sql_generator(&self) -> &'static dyn ISqlGenerator;

    /// Gets an async database connection from the pool.
    async fn get_connection(&self) -> EFResult<Box<dyn IAsyncConnection>>;

    /// Executes a migration command (DDL).
    async fn execute_migration_command(&self, sql: &str) -> EFResult<()>;

    /// Returns the provider name (e.g., "PostgreSQL", "MySQL").
    fn name(&self) -> &str;

    /// Returns the migration dialect for this provider.
    fn migration_dialect(&self) -> crate::migration::MigrationDialect;

    /// Reads the live database schema.
    ///
    /// Returns every user table (migration-internal tables such as
    /// `__ef_migrations_history` are excluded) with its columns, indexes,
    /// foreign keys, and — where the provider can report them — checks and
    /// triggers. The shape is provider-neutral ([`DbTable`]) so callers can
    /// diff it against a model without dispatching on the dialect.
    ///
    /// The default implementation reports that introspection is unsupported,
    /// keeping third-party providers source-compatible. Existing providers
    /// override it.
    ///
    /// [`DbTable`]: crate::schema::DbTable
    async fn introspect(&self) -> EFResult<Vec<DbTable>> {
        Err(EFError::provider(format!(
            "database introspection is not implemented for provider '{}'",
            self.name()
        )))
    }

    /// Sets the slow query threshold for all connections from this provider.
    ///
    /// Only available when the `tracing` feature is enabled on the core
    /// crate. Default implementation is a no-op; providers override to
    /// store the threshold and pass it to connections on acquisition.
    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&self, _threshold: std::time::Duration) {}

    /// Returns a snapshot of the pool's gauges and counters, if the provider
    /// exposes a pooled connection. The default returns `None` for providers
    /// without a pool. Labels are limited to the static provider name.
    fn pool_metrics(&self) -> Option<crate::observability::PoolMetricsSnapshot> {
        None
    }
}
