//! `MigrationEngine` database operations — apply/revert migrations, ensure schema, seed data.

use super::dialect::MigrationDialect;
use super::engine::MigrationEngine;
use super::history::{
    create_migration_history_table_sql, seed_insert_sql, split_sql_statements,
    MigrationHistoryEntry,
};
use super::lock::{MigrationLockOptions, MIGRATION_LOCK_NAME};
use super::schema_change::SchemaChange;
use super::types::Migration;
use crate::entity_snapshot::EntitySnapshot;
use crate::error::{EFError, EFResult};
use crate::metadata::EntityTypeMeta;
use crate::provider::{IAsyncConnection, IDatabaseProvider};
use std::time::Duration;

/// Seed rows declared for one entity type, as produced by
/// [`crate::model_builder::EntityTypeBuilder::has_data`].
#[derive(Debug, Clone, Copy)]
pub struct SeedData<'a> {
    /// Entity metadata the rows belong to.
    pub meta: &'a EntityTypeMeta,
    /// Rows in insertion order.
    pub rows: &'a [EntitySnapshot],
}

/// Describes how far a non-transactional (MySQL) migration script got before a
/// statement failed (EF-13).
///
/// MySQL DDL implicitly commits each statement, so a failed script cannot be
/// rolled back by the engine. The engine does not pretend it is atomic: it
/// reports exactly which statements were already committed so the caller can
/// clean the database up deterministically (drop the created objects or fix the
/// offending statement and re-run the remainder).
///
/// The report is attached to the returned [`EFError::Migration`] as its
/// `source`; retrieve it with
/// `err.source().and_then(|s| s.downcast_ref::<PartialMigrationFailure>())`, or
/// read the [`std::fmt::Display`] output directly (it lists the statements).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialMigrationFailure {
    /// Statements that committed successfully, in execution order.
    pub executed: Vec<String>,
    /// The statement that failed.
    pub failed: String,
    /// Statements that were not attempted after the failure.
    pub not_executed: Vec<String>,
    /// Underlying driver error message.
    pub cause: String,
}

impl std::fmt::Display for PartialMigrationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "migration script partially applied: MySQL DDL implicitly commits, so the \
             {} already executed statement(s) are committed and must be cleaned up manually",
            self.executed.len()
        )?;
        write!(f, "\n  failed statement: {}", self.failed)?;
        if !self.cause.is_empty() {
            write!(f, "\n  cause: {}", self.cause)?;
        }
        write!(f, "\n  executed statements (in order):")?;
        for (index, statement) in self.executed.iter().enumerate() {
            write!(f, "\n    {}. {}", index + 1, statement)?;
        }
        if self.not_executed.is_empty() {
            write!(f, "\n  not executed: none")?;
        } else {
            write!(f, "\n  not executed statements (in order):")?;
            for (index, statement) in self.not_executed.iter().enumerate() {
                write!(f, "\n    {}. {}", index + 1, statement)?;
            }
        }
        Ok(())
    }
}

/// Error returned when the advisory lock wait expires while the migration (or
/// part of the pending batch) is still unrecorded. Returning success here would
/// let an instance start serving against an un-migrated schema.
fn migration_lock_timeout_error(migration_id: &str) -> EFError {
    EFError::migration(format!(
        "timed out waiting for migration advisory lock '{MIGRATION_LOCK_NAME}': \
         migration '{migration_id}' is still pending on another instance; retry after it completes"
    ))
}

impl std::error::Error for PartialMigrationFailure {}

impl MigrationEngine {
    /// Ensures the migration history table exists.
    ///
    /// On PostgreSQL a concurrent first-apply can race this bootstrap: the
    /// `CREATE TABLE IF NOT EXISTS` from two sessions both see the table as
    /// absent, and the losing transaction raises a unique violation on the
    /// `pg_type` composite-type index (rather than the benign
    /// "already exists" outcome). That race is benign — the winner committed
    /// the table — so a single bounded retry absorbs it; the second CREATE is a
    /// no-op against the existing table. Non-PG providers keep the original
    /// single-shot DDL path.
    pub async fn ensure_history_table(&self, provider: &dyn IDatabaseProvider) -> EFResult<()> {
        let sql = create_migration_history_table_sql(self.dialect);
        match provider.execute_migration_command(&sql).await {
            Ok(()) => Ok(()),
            Err(err) => {
                if self.dialect == MigrationDialect::Postgres
                    && matches!(&err, EFError::UniqueViolation { .. })
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    provider.execute_migration_command(&sql).await
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Applies a migration's Up SQL against a database provider.
    ///
    /// PostgreSQL/SQLite execute the whole script (including the history row)
    /// in one transaction, so a failed statement rolls the migration back
    /// atomically. MySQL DDL implicitly commits, so its statements are executed
    /// individually and the script is **not** atomic: if a statement fails, the
    /// already executed statements stay committed, the migration stays
    /// unrecorded, and the returned error carries a [`PartialMigrationFailure`]
    /// listing the executed / failed / not-executed statements for
    /// deterministic manual cleanup.
    pub async fn apply(
        &self,
        provider: &dyn IDatabaseProvider,
        migration: &Migration,
    ) -> EFResult<()> {
        self.apply_with_options(provider, migration, &MigrationLockOptions::default())
            .await
    }

    /// Applies a migration under the given advisory-lock options.
    ///
    /// When the lock is enabled, the engine acquires the lock on a
    /// provider-owned connection, re-checks the history table under that lock,
    /// runs the migration script on the same connection, and releases the lock
    /// before returning. A lock wait timeout is only treated as "already
    /// applied" when the history table (read on that same connection) confirms
    /// the migration; otherwise it returns [`EFError::Migration`] so a timeout
    /// can never masquerade as a completed migration.
    pub async fn apply_with_options(
        &self,
        provider: &dyn IDatabaseProvider,
        migration: &Migration,
        options: &MigrationLockOptions,
    ) -> EFResult<()> {
        if !options.enabled {
            return self.apply_migration_unlocked(provider, migration).await;
        }
        // Fast path: an already recorded migration never needs the lock.
        if self.is_applied(provider, &migration.id).await? {
            return Ok(());
        }

        let mut conn = provider.get_connection().await?;
        if conn.as_migration_lock().is_none() {
            // Provider without advisory-lock support: unlocked execution path.
            // Drop the probe connection first so a pool of size 1 cannot
            // deadlock when the unlocked path borrows another connection.
            drop(conn);
            return self.apply_migration_unlocked(provider, migration).await;
        }
        let acquired = conn
            .as_migration_lock()
            .expect("lock port")
            .try_acquire_migration_lock(MIGRATION_LOCK_NAME, options.timeout)
            .await?;
        if !acquired {
            // Another instance holds the lock. Only treat the migration as
            // done when the history table (read on this same connection, so a
            // pool of size 1 cannot deadlock) confirms it; otherwise reporting
            // success would let an instance serve on an un-migrated schema.
            let applied = self.applied_ids_on_conn(&mut conn).await?;
            if applied.contains(&migration.id) {
                return Ok(());
            }
            return Err(migration_lock_timeout_error(&migration.id));
        }

        // Re-check under the lock: another instance may have applied the
        // migration between the fast-path check and lock acquisition.
        let result = async {
            let applied = self.applied_ids_on_conn(&mut conn).await?;
            if applied.contains(&migration.id) {
                return Ok(());
            }
            let sql = migration.up_sql.replace("{migration_id}", &migration.id);
            let statements = split_sql_statements(&sql, self.dialect);
            self.execute_statements_on_conn(&mut conn, &statements)
                .await
        }
        .await;
        // Release on the same connection that holds the lock; if releasing
        // fails the connection is discarded (closed), which also releases a
        // MySQL/PG session lock server-side.
        self.release_lock_after(conn, result).await
    }

    /// Unlocked single-migration execution (lock disabled, or a provider that
    /// does not implement [`IMigrationLock`]).
    async fn apply_migration_unlocked(
        &self,
        provider: &dyn IDatabaseProvider,
        migration: &Migration,
    ) -> EFResult<()> {
        self.ensure_history_table(provider).await?;
        if self.is_applied(provider, &migration.id).await? {
            return Ok(());
        }
        let sql = migration.up_sql.replace("{migration_id}", &migration.id);
        self.execute_script(provider, &sql).await
    }

    /// Ensures the history table exists on the supplied connection (the
    /// connection that holds the migration lock).
    async fn ensure_history_table_on_conn(
        &self,
        conn: &mut Box<dyn IAsyncConnection>,
    ) -> EFResult<()> {
        let sql = create_migration_history_table_sql(self.dialect);
        conn.execute_ddl(&sql).await.map(|_| ())
    }

    /// Reads applied migration ids on the supplied connection, without
    /// borrowing a second connection from the provider pool.
    async fn applied_ids_on_conn(
        &self,
        conn: &mut Box<dyn IAsyncConnection>,
    ) -> EFResult<std::collections::HashSet<String>> {
        self.ensure_history_table_on_conn(conn).await?;
        let q = |s: &str| self.dialect.quote(s);
        let sql = format!(
            "SELECT {}, {} FROM {} ORDER BY {}",
            q("migration_id"),
            q("product_version"),
            q(super::history::MIGRATION_HISTORY_TABLE),
            q("migration_id")
        );
        let rows = conn.query(&sql, &[]).await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                row.first()
                    .and_then(|value| String::try_from(value.clone()).ok())
            })
            .collect())
    }

    /// Releases the advisory lock held on `conn`, preserving the migration
    /// result. A failed release discards (closes) the connection so the
    /// server-side lock cannot leak back into the pool.
    async fn release_lock_after<T>(
        &self,
        mut conn: Box<dyn IAsyncConnection>,
        result: EFResult<T>,
    ) -> EFResult<T> {
        let released = match conn.as_migration_lock() {
            Some(lock) => lock.release_migration_lock(MIGRATION_LOCK_NAME).await,
            None => Ok(()),
        };
        match (result, released) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(err)) => {
                conn.discard();
                Err(EFError::migration(format!(
                    "migration finished but releasing advisory lock '{MIGRATION_LOCK_NAME}' \
                     failed; the connection was discarded: {err}"
                )))
            }
            (Err(err), Ok(())) => Err(err),
            (Err(err), Err(_)) => {
                conn.discard();
                Err(err)
            }
        }
    }

    /// Idempotent code-first install: creates the full schema (tables, indexes
    /// and foreign keys) for any model object missing from the database, and
    /// leaves existing objects untouched.
    ///
    /// This is the history-free bootstrap path (EF Core's `EnsureCreated`
    /// equivalent for the migration engine): it never creates the history table
    /// and the generated script contains no history `INSERT`.
    ///
    /// Safe to call on every startup — the live schema is introspected and
    /// only missing objects are emitted:
    /// - a fresh database gets the whole model (tables, indexes, foreign keys);
    /// - an already-initialized database is left as is, and any entity/index/FK
    ///   added to the model since the last run is created;
    /// - existing tables are never altered — use [`Self::apply_pending`] /
    ///   migrations for schema upgrades on existing tables;
    /// - views are not created (same as [`Self::ensure_created`]).
    ///
    /// Providers that do not implement introspection fall back to the strict
    /// empty-database semantics (`CREATE TABLE` fails loudly on a non-empty
    /// schema). MySQL DDL is non-transactional (see [`Self::apply`]); a failure
    /// leaves partially created objects behind and reports the executed
    /// statements, and a retry skips whatever was already created.
    pub async fn bootstrap(
        &self,
        provider: &dyn IDatabaseProvider,
        entity_types: &[EntityTypeMeta],
    ) -> EFResult<()> {
        if entity_types.is_empty() {
            return Err(EFError::model_validation(
                "bootstrap requires at least one entity type",
            ));
        }
        let snapshot = self.create_snapshot("__bootstrap__", entity_types);
        let changes = self.initial_create_with_fks(&snapshot);
        let changes = self.missing_schema_changes(provider, changes).await;
        let sql = self.generate_bootstrap_sql(&changes);
        self.execute_script(provider, &sql).await
    }

    /// Keeps only the initial-create changes whose object does not already
    /// exist in the live schema, so re-running `bootstrap` (or running it
    /// after the model gains a new entity) is a no-op for existing objects.
    async fn missing_schema_changes(
        &self,
        provider: &dyn IDatabaseProvider,
        changes: Vec<SchemaChange>,
    ) -> Vec<SchemaChange> {
        let live = match provider.introspect().await {
            Ok(live) => live,
            // Third-party providers without introspection keep the strict
            // empty-database behavior instead of failing bootstrap outright.
            Err(_) => return changes,
        };
        if live.is_empty() {
            return changes;
        }
        let by_name: std::collections::HashMap<&str, &crate::schema::DbTable> = live
            .iter()
            .map(|table| (table.name.as_str(), table))
            .collect();
        changes
            .into_iter()
            .filter(|change| match change {
                SchemaChange::CreateTable { table, .. } => !by_name.contains_key(table.as_str()),
                SchemaChange::CreateIndex { table, column, .. } => by_name
                    .get(table.as_str())
                    .is_none_or(|t| t.index(&Self::index_name(table, column)).is_none()),
                SchemaChange::CreateDeclaredIndex { table, index } => by_name
                    .get(table.as_str())
                    .is_none_or(|t| t.index(&index.name).is_none()),
                SchemaChange::AddForeignKey {
                    table,
                    column,
                    referenced_table,
                    ..
                } => by_name.get(table.as_str()).is_none_or(|t| {
                    t.foreign_key(std::slice::from_ref(column), referenced_table)
                        .is_none()
                }),
                SchemaChange::AddCompositeForeignKey { table, foreign_key } => {
                    by_name.get(table.as_str()).is_none_or(|t| {
                        t.foreign_key(&foreign_key.columns, &foreign_key.referenced_table)
                            .is_none()
                    })
                }
                SchemaChange::AddCheck { table, check } => by_name
                    .get(table.as_str())
                    .is_none_or(|t| t.check(&check.name).is_none()),
                SchemaChange::AlterTableOptions { table, .. }
                | SchemaChange::AlterTableComment { table, .. } => {
                    !by_name.contains_key(table.as_str())
                }
                _ => true,
            })
            .collect()
    }

    /// Bootstraps the schema and inserts rows declared with
    /// [`crate::model_builder::EntityTypeBuilder::has_data`] — the
    /// `bootstrap → seed` install path (EF-11). Safe to call repeatedly: the
    /// schema step skips existing objects and the seed inserts ignore conflicts.
    ///
    /// `seeds` is applied in slice order, so list principals before dependents
    /// when the schema enforces foreign keys (an empty database has no rows to
    /// violate them unless a seed references a later one). Views and empty
    /// row sets are skipped.
    pub async fn bootstrap_with_seed(
        &self,
        provider: &dyn IDatabaseProvider,
        entity_types: &[EntityTypeMeta],
        seeds: &[SeedData<'_>],
    ) -> EFResult<()> {
        self.bootstrap(provider, entity_types).await?;
        for seed in seeds {
            if seed.meta.is_view || seed.rows.is_empty() {
                continue;
            }
            self.apply_seed_data(provider, seed.meta, seed.rows).await?;
        }
        Ok(())
    }

    /// Executes a migration script with the best available atomicity.
    async fn execute_script(&self, provider: &dyn IDatabaseProvider, sql: &str) -> EFResult<()> {
        let statements = split_sql_statements(sql, self.dialect);
        self.execute_statements(provider, &statements).await
    }

    /// Executes already-split statements with the best available atomicity.
    ///
    /// This is the single execution plan shared by the versioned migration
    /// workflow (`apply`/`revert`/`bootstrap`) and the runtime schema upgrade
    /// path (`apply_diff`), so the MySQL non-atomic guarantee (EF-13 — a
    /// [`PartialMigrationFailure`] report with the executed / failed /
    /// not-executed statements) holds for every caller instead of being
    /// re-implemented per path.
    ///
    /// - MySQL: statements run one by one through the provider's DDL path (DDL
    ///   implicitly commits). A failure returns an [`EFError::Migration`] whose
    ///   source is a [`PartialMigrationFailure`].
    /// - SQLite/PostgreSQL: all statements run in one transaction; any failure
    ///   rolls the whole plan back.
    pub(crate) async fn execute_statements(
        &self,
        provider: &dyn IDatabaseProvider,
        statements: &[String],
    ) -> EFResult<()> {
        if statements.is_empty() {
            return Ok(());
        }

        // MySQL DDL forces an implicit commit per statement; a transaction
        // cannot make the script atomic. Keep the provider's DDL path (the
        // prepared-statement protocol rejects DDL) and report how far the
        // script got when a statement fails (EF-13).
        if self.dialect == MigrationDialect::MySql {
            let mut executed: Vec<String> = Vec::with_capacity(statements.len());
            for (index, statement) in statements.iter().enumerate() {
                match provider.execute_migration_command(statement).await {
                    Ok(()) => executed.push(statement.clone()),
                    Err(err) => {
                        let failure = PartialMigrationFailure {
                            executed,
                            failed: statement.clone(),
                            not_executed: statements[index + 1..].to_vec(),
                            cause: err.to_string(),
                        };
                        return Err(
                            EFError::migration(failure.to_string()).with_source(Box::new(failure))
                        );
                    }
                }
            }
            return Ok(());
        }

        let mut conn = provider.get_connection().await?;
        conn.begin_transaction().await?;
        for statement in statements {
            if let Err(err) = conn.execute(statement, &[]).await {
                let _ = conn.rollback_transaction().await;
                return Err(err);
            }
        }
        if let Err(err) = conn.commit_transaction().await {
            let _ = conn.rollback_transaction().await;
            return Err(err);
        }
        Ok(())
    }

    /// Executes already-split statements on an already-acquired connection.
    ///
    /// Shares the atomicity rules of [`execute_statements`]: MySQL runs each
    /// statement through the text protocol (DDL implicitly commits);
    /// PostgreSQL/SQLite run the whole plan in one transaction and roll back on
    /// failure. Used by the locked execution path so the advisory lock stays on
    /// the same connection that runs the DDL.
    async fn execute_statements_on_conn(
        &self,
        conn: &mut Box<dyn IAsyncConnection>,
        statements: &[String],
    ) -> EFResult<()> {
        if statements.is_empty() {
            return Ok(());
        }

        if self.dialect == MigrationDialect::MySql {
            let mut executed: Vec<String> = Vec::with_capacity(statements.len());
            for (index, statement) in statements.iter().enumerate() {
                match conn.execute_ddl(statement).await {
                    Ok(_) => executed.push(statement.clone()),
                    Err(err) => {
                        let failure = PartialMigrationFailure {
                            executed,
                            failed: statement.clone(),
                            not_executed: statements[index + 1..].to_vec(),
                            cause: err.to_string(),
                        };
                        return Err(
                            EFError::migration(failure.to_string()).with_source(Box::new(failure))
                        );
                    }
                }
            }
            return Ok(());
        }

        conn.begin_transaction().await?;
        for statement in statements {
            if let Err(err) = conn.execute(statement, &[]).await {
                let _ = conn.rollback_transaction().await;
                return Err(err);
            }
        }
        if let Err(err) = conn.commit_transaction().await {
            let _ = conn.rollback_transaction().await;
            return Err(err);
        }
        Ok(())
    }

    /// Reverts a migration using its Down SQL.
    ///
    /// Migrations produced by
    /// [`MigrationDiff::into_migration`](super::live_diff::MigrationDiff::into_migration)
    /// have no executable down script (a runtime diff cannot be reversed
    /// safely), so reverting one fails with a typed error instead of silently
    /// deleting the history row while leaving the schema upgraded.
    pub async fn revert(
        &self,
        provider: &dyn IDatabaseProvider,
        migration: &Migration,
    ) -> EFResult<()> {
        if !self.is_applied(provider, &migration.id).await? {
            return Err(EFError::migration(format!(
                "migration '{}' is not applied",
                migration.id
            )));
        }
        if super::live_diff::is_runtime_diff_migration(migration) {
            return Err(EFError::migration(format!(
                "cannot revert migration '{}': it was produced from a runtime schema diff \
                 (MigrationDiff::into_migration) and has no automatic down migration; \
                 restore from a backup or write a versioned migration",
                migration.id
            )));
        }
        let sql = migration.down_sql.replace("{migration_id}", &migration.id);
        self.execute_script(provider, &sql).await
    }

    /// Returns migrations already recorded in the database history table.
    pub async fn get_applied_migrations(
        &self,
        provider: &dyn IDatabaseProvider,
    ) -> EFResult<Vec<MigrationHistoryEntry>> {
        self.ensure_history_table(provider).await?;
        let q = |s: &str| self.dialect.quote(s);
        let table = q(super::history::MIGRATION_HISTORY_TABLE);
        let sql = format!(
            "SELECT {}, {} FROM {} ORDER BY {}",
            q("migration_id"),
            q("product_version"),
            table,
            q("migration_id")
        );
        let mut conn = provider.get_connection().await?;
        let rows = conn.query(&sql, &[]).await?;
        Ok(rows
            .into_iter()
            .map(|row| MigrationHistoryEntry {
                migration_id: row
                    .first()
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .unwrap_or_default(),
                product_version: row
                    .get(1)
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .unwrap_or_default(),
            })
            .collect())
    }

    /// Returns whether a migration id is already recorded in history.
    pub async fn is_applied(
        &self,
        provider: &dyn IDatabaseProvider,
        migration_id: &str,
    ) -> EFResult<bool> {
        let applied = self.get_applied_migrations(provider).await?;
        Ok(applied.iter().any(|e| e.migration_id == migration_id))
    }

    /// Applies all pending migrations in order, skipping already-applied ids.
    pub async fn apply_pending(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
    ) -> EFResult<usize> {
        self.apply_pending_with_options(provider, migrations, &MigrationLockOptions::default())
            .await
    }

    /// Applies all pending migrations under the given advisory-lock options.
    ///
    /// When the lock is enabled, one advisory lock guards the whole batch
    /// instead of being acquired and released per migration.
    pub async fn apply_pending_with_options(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
        options: &MigrationLockOptions,
    ) -> EFResult<usize> {
        if !options.enabled {
            return self.apply_pending_unlocked(provider, migrations).await;
        }

        let mut conn = provider.get_connection().await?;
        if conn.as_migration_lock().is_none() {
            drop(conn);
            return self.apply_pending_unlocked(provider, migrations).await;
        }
        let acquired = conn
            .as_migration_lock()
            .expect("lock port")
            .try_acquire_migration_lock(MIGRATION_LOCK_NAME, options.timeout)
            .await?;
        if !acquired {
            // Another instance holds the lock. Only report "nothing to do"
            // when every migration in the batch is recorded; otherwise the
            // batch is still pending and the caller must not treat the
            // database as migrated.
            let applied = self.applied_ids_on_conn(&mut conn).await?;
            if let Some(pending) = migrations.iter().find(|m| !applied.contains(&m.id)) {
                return Err(migration_lock_timeout_error(&pending.id));
            }
            return Ok(0);
        }

        let result = async {
            let applied = self.applied_ids_on_conn(&mut conn).await?;
            let mut count = 0usize;
            for migration in migrations {
                if applied.contains(&migration.id) {
                    continue;
                }
                let sql = migration.up_sql.replace("{migration_id}", &migration.id);
                let statements = split_sql_statements(&sql, self.dialect);
                self.execute_statements_on_conn(&mut conn, &statements)
                    .await?;
                count += 1;
            }
            Ok(count)
        }
        .await;
        // Release the batch lock on the same connection that acquired it; an
        // error path still releases (or discards) so the lock never leaks back
        // into the connection pool.
        self.release_lock_after(conn, result).await
    }

    /// Unlocked batch apply: per-migration lock acquisition is skipped, and each
    /// migration runs through the provider's normal execution path.
    async fn apply_pending_unlocked(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
    ) -> EFResult<usize> {
        let applied: std::collections::HashSet<String> = self
            .get_applied_migrations(provider)
            .await?
            .into_iter()
            .map(|e| e.migration_id)
            .collect();
        let mut count = 0usize;
        for migration in migrations {
            if applied.contains(&migration.id) {
                continue;
            }
            // `--no-lock`: every migration runs with the lock disabled; never
            // re-enter the lock-enabled `apply` path.
            self.apply_with_options(provider, migration, &MigrationLockOptions::disabled())
                .await?;
            count += 1;
        }
        Ok(count)
    }

    /// Reverts the most recently applied migration from the given list.
    pub async fn revert_last(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
    ) -> EFResult<Option<String>> {
        let applied = self.get_applied_migrations(provider).await?;
        let last = applied.last().map(|e| e.migration_id.clone());
        let Some(last_id) = last else {
            return Ok(None);
        };
        let migration = migrations.iter().find(|m| m.id == last_id).ok_or_else(|| {
            EFError::migration(format!(
                "applied migration '{}' not found in local migration set",
                last_id
            ))
        })?;
        self.revert(provider, migration).await?;
        Ok(Some(last_id))
    }

    /// Reverts all migrations applied strictly after `target` (exclusive),
    /// leaving the database at `target`'s state. Returns the reverted ids in
    /// the order they were reverted (most-recent first).
    ///
    /// If `target` is `None`, reverts ALL applied migrations.
    /// Returns an error if `target` is not currently applied.
    pub async fn revert_to_target(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
        target: Option<&str>,
    ) -> EFResult<Vec<String>> {
        let applied = self.get_applied_migrations(provider).await?;
        let applied_ids: Vec<&str> = applied.iter().map(|e| e.migration_id.as_str()).collect();

        let to_revert: Vec<String> = match target {
            Some(t) => {
                let idx = applied_ids.iter().position(|id| *id == t).ok_or_else(|| {
                    EFError::migration(format!("target migration '{t}' is not applied"))
                })?;
                applied_ids[idx + 1..]
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            }
            None => applied_ids.iter().map(|s| s.to_string()).collect(),
        };

        let mut reverted = Vec::with_capacity(to_revert.len());
        for id in to_revert.iter().rev() {
            let migration = migrations.iter().find(|m| m.id == *id).ok_or_else(|| {
                EFError::migration(format!(
                    "applied migration '{id}' not found in local migration set"
                ))
            })?;
            self.revert(provider, migration).await?;
            reverted.push(id.clone());
        }
        Ok(reverted)
    }

    /// Generates a combined SQL script transitioning the database from the
    /// `from` migration state to the `to` migration state.
    ///
    /// Semantics (mirroring `dotnet ef migrations script`):
    /// - `from` is exclusive: the DB is assumed to already be at `from`.
    /// - `to` is inclusive: the script brings the DB up to and including `to`.
    /// - `from = None`: start from an empty database (before any migration).
    /// - `to = None`: end at the latest migration.
    /// - When `from` precedes `to`: emits Up SQL for migrations in `(from, to]`.
    /// - When `from` follows `to`: emits Down SQL for migrations in `(to, from]`.
    /// - When `from == to`: emits a no-op comment.
    pub fn generate_script(
        migrations: &[Migration],
        from: Option<&str>,
        to: Option<&str>,
    ) -> EFResult<String> {
        // Resolve from/to to indices. from=None means "before first migration" (-1).
        // to=None means "after last migration" (migrations.len() - 1).
        let from_idx: i64 = match from {
            Some(f) => migrations.iter().position(|m| m.id == f).ok_or_else(|| {
                EFError::migration(format!("from migration '{f}' not found in local set"))
            })? as i64,
            None => -1,
        };
        let to_idx: i64 = match to {
            Some(t) => migrations.iter().position(|m| m.id == t).ok_or_else(|| {
                EFError::migration(format!("to migration '{t}' not found in local set"))
            })? as i64,
            None => migrations.len() as i64 - 1,
        };

        let mut sql = String::new();
        if from_idx < to_idx {
            // Forward: up scripts for migrations in (from_idx, to_idx].
            sql.push_str("-- Migration script (forward)\n\n");
            let start = (from_idx + 1) as usize;
            let end = (to_idx + 1) as usize; // exclusive
            for m in &migrations[start..end] {
                sql.push_str(&format!("-- Up: {}\n", m.id));
                sql.push_str(&m.up_sql.replace("{migration_id}", &m.id));
                sql.push('\n');
            }
        } else if from_idx > to_idx {
            // Reverse: down scripts for migrations in (to_idx, from_idx].
            sql.push_str("-- Migration script (reverse)\n\n");
            let start = to_idx as usize + 1; // inclusive
            let end = from_idx as usize + 1; // exclusive
            for m in migrations[start..end].iter().rev() {
                sql.push_str(&format!("-- Down: {}\n", m.id));
                sql.push_str(&m.down_sql.replace("{migration_id}", &m.id));
                sql.push('\n');
            }
        } else {
            sql.push_str("-- Nothing to do (from == to)\n");
        }
        Ok(sql)
    }

    /// Generates and applies the initial schema for the given entity types.
    /// Corresponds to EF Core `Database.EnsureCreated()`.
    /// Does not use the migrations history table (idempotent DDL only).
    pub async fn ensure_created(
        &self,
        provider: &dyn IDatabaseProvider,
        entity_types: &[EntityTypeMeta],
    ) -> EFResult<()> {
        let snapshot = self.create_snapshot("__ensure_created__", entity_types);
        let changes = self.initial_create(&snapshot);
        let sql = self.generate_ddl_sql(&changes);
        self.execute_script(provider, &sql).await
    }

    /// Drops all tables for the given entity types.
    /// Corresponds to EF Core `Database.EnsureDeleted()`.
    pub async fn ensure_deleted(
        &self,
        provider: &dyn IDatabaseProvider,
        entity_types: &[EntityTypeMeta],
    ) -> EFResult<()> {
        let q = |s: &str| self.dialect.quote(s);
        for meta in entity_types.iter().filter(|m| !m.is_view) {
            let sql = format!("DROP TABLE IF EXISTS {};", q(meta.table_name.as_ref()));
            provider.execute_migration_command(&sql).await?;
        }
        Ok(())
    }

    /// Inserts seed data configured via `ModelBuilder::has_data`.
    pub async fn apply_seed_data(
        &self,
        provider: &dyn IDatabaseProvider,
        meta: &EntityTypeMeta,
        rows: &[EntitySnapshot],
    ) -> EFResult<()> {
        if rows.is_empty() {
            return Ok(());
        }

        let gen = provider.sql_generator();
        let scalar_props: Vec<_> = meta.writable_scalar_properties().collect();
        if scalar_props.is_empty() {
            return Ok(());
        }

        let col_names: Vec<&str> = scalar_props
            .iter()
            .map(|p| p.column_name.as_ref())
            .collect();

        let mut conn = provider.get_connection().await?;
        for row in rows {
            let params: Vec<crate::provider::DbValue> = scalar_props
                .iter()
                .map(|p| {
                    row.get(p.field_name.as_ref())
                        .cloned()
                        .unwrap_or(crate::provider::DbValue::Null)
                })
                .collect();

            let sql = seed_insert_sql(self.dialect, meta.table_name.as_ref(), &col_names, gen);
            conn.execute(&sql, &params).await?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// EF-13: MySQL script failures report how far the script got
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{IAsyncConnection, ISqlGenerator};
    use std::sync::Mutex;

    /// A minimal provider that records DDL statements and fails on the
    /// `fail_at`-th one (1-based) — enough to exercise the MySQL
    /// `execute_script` path, which only needs `execute_migration_command`.
    struct RecordingProvider {
        fail_at: usize,
        calls: Mutex<Vec<String>>,
    }

    impl RecordingProvider {
        fn failing_at(fail_at: usize) -> Self {
            Self {
                fail_at,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl IDatabaseProvider for RecordingProvider {
        fn sql_generator(&self) -> &'static dyn ISqlGenerator {
            unimplemented!("execute_script does not use the SQL generator")
        }

        async fn get_connection(&self) -> EFResult<Box<dyn IAsyncConnection>> {
            unimplemented!("execute_script's MySQL path does not need a connection")
        }

        async fn execute_migration_command(&self, sql: &str) -> EFResult<()> {
            let mut calls = self.calls.lock().expect("calls lock");
            calls.push(sql.to_string());
            if calls.len() == self.fail_at {
                return Err(EFError::query("simulated DDL failure"));
            }
            Ok(())
        }

        fn name(&self) -> &str {
            "recording"
        }

        fn migration_dialect(&self) -> MigrationDialect {
            MigrationDialect::MySql
        }
    }

    fn partial_failure(err: &EFError) -> &PartialMigrationFailure {
        std::error::Error::source(err)
            .and_then(|source| source.downcast_ref::<PartialMigrationFailure>())
            .expect("error source must be the partial-migration report")
    }

    const THREE_STATEMENTS: &str = "CREATE TABLE partial_a (id INTEGER PRIMARY KEY);\n\
                                    CREATE TABLE partial_b (id INTEGER PRIMARY KEY);\n\
                                    CREATE TABLE partial_c (id INTEGER PRIMARY KEY);\n";

    #[tokio::test]
    async fn mysql_partial_failure_reports_executed_and_pending_statements() {
        let provider = RecordingProvider::failing_at(2);
        let engine = MigrationEngine::new(MigrationDialect::MySql);

        let err = engine
            .execute_script(&provider, THREE_STATEMENTS)
            .await
            .expect_err("the second statement fails");

        let failure = partial_failure(&err);
        assert_eq!(
            failure.executed,
            vec!["CREATE TABLE partial_a (id INTEGER PRIMARY KEY)"],
            "only the committed statements are reported"
        );
        assert!(failure.failed.contains("CREATE TABLE partial_b"));
        assert_eq!(
            failure.not_executed,
            vec!["CREATE TABLE partial_c (id INTEGER PRIMARY KEY)"]
        );
        assert!(failure.cause.contains("simulated DDL failure"));

        // The provider really received only the attempted statements (the
        // script stops at the failure); the executed ones cannot be rolled back.
        assert_eq!(
            provider.calls(),
            vec![
                "CREATE TABLE partial_a (id INTEGER PRIMARY KEY)",
                "CREATE TABLE partial_b (id INTEGER PRIMARY KEY)"
            ]
        );

        // The error message itself is the human-readable cleanup report.
        let message = err.message();
        assert!(
            message.contains("partially applied"),
            "message must state the non-atomic outcome:\n{message}"
        );
        assert!(
            message.contains("CREATE TABLE partial_a"),
            "message must list the executed statements:\n{message}"
        );
        assert!(
            message.contains("CREATE TABLE partial_c"),
            "message must list the pending statements:\n{message}"
        );
    }

    #[tokio::test]
    async fn mysql_partial_failure_is_empty_when_the_first_statement_fails() {
        let provider = RecordingProvider::failing_at(1);
        let engine = MigrationEngine::new(MigrationDialect::MySql);

        let err = engine
            .execute_script(&provider, THREE_STATEMENTS)
            .await
            .expect_err("the first statement fails");

        let failure = partial_failure(&err);
        assert!(failure.executed.is_empty());
        assert!(failure.failed.contains("CREATE TABLE partial_a"));
        assert_eq!(
            failure.not_executed,
            vec![
                "CREATE TABLE partial_b (id INTEGER PRIMARY KEY)",
                "CREATE TABLE partial_c (id INTEGER PRIMARY KEY)"
            ]
        );
        assert_eq!(provider.calls().len(), 1, "execution stops at the failure");
    }
}
