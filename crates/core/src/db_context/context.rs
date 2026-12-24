//! `DbContext` struct and non-save methods.
//!
//! `DbContext` is the concrete context type. Entity sets use a type-map:
//! `ctx.set::<Blog>()` lazy-creates `DbSet<Blog>`. `SetOps<T>` dispatchers
//! enable `save_changes()` to iterate all entity types.
//!
//! ## Ownership and Mutation
//!
//! `DbContext` methods (`set::<T>()`, `save_changes()`, `detect_changes()`)
//! require `&mut self` — this is idiomatic Rust, not a limitation. The DI
//! integration (`add_dbcontext`) registers the context as **Scoped** and
//! supports owned resolution via `get_owned::<DbContext>()`.
//!
//! `DbContext` is **not** thread-safe — a single instance must not be shared
//! across threads (aligned with EFCore).

use crate::db_set::DbSet;
use crate::entity::{EntityState, IEntitySnapshot, IEntityType, IGetKeyValues, INavigationSetter};
use crate::error::{EFError, EFResult};
use crate::interceptor::InterceptorPipeline;
use crate::metadata::EntityTypeMeta;
use crate::migration::{MigrationEngine, SeedData};
use crate::model_builder::ModelBuilder;
use crate::observability::QueryStats;
use crate::provider::{DbValue, IDatabaseProvider, IsolationLevel};
use crate::row::IRow;
use crate::session::{Session, SessionConnection, SessionProvider};
use crate::tracking::ChangeTracker;
use crate::transaction::{DbTransaction, ITransaction};
use crate::uow::{IUnitOfWork, TxnHook};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::{DbContextOptions, ErasedSetOps, SetOps};

/// The session / unit-of-work entry point.
///
/// Entity sets are lazy-created via `ctx.set::<T>()`. Metadata is loaded from
/// the process-level `MetadataCache` on `DbContextOptions` (built once per
/// `context_key`, then `Arc`-shared). `save_changes()` commits all pending
/// changes in a transaction.
pub struct DbContext {
    pub(crate) sets: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    pub(crate) savers: HashMap<TypeId, Box<dyn ErasedSetOps>>,
    pub(crate) entity_metas: Arc<HashMap<TypeId, EntityTypeMeta>>,
    pub(crate) model_builder: ModelBuilder,
    pub(crate) change_tracker: ChangeTracker,
    pub(crate) provider: Arc<dyn IDatabaseProvider>,
    /// Keyed context key (`None` for the default model). Used only for
    /// actionable diagnostics when a keyed replica forgets
    /// `use_default_entity_model()`.
    pub(crate) context_key: Option<String>,
    /// Per-context connection session. While an explicit transaction is open,
    /// every statement issued through `provider` borrows the transaction's
    /// connection instead of acquiring a new pooled connection.
    pub(crate) session: Arc<Session>,
    pub(crate) interceptor_pipeline: InterceptorPipeline,
    pub(crate) lazy_loading_enabled: bool,
}

impl DbContext {
    /// Creates the context from options (uses the provider factory stored in options).
    ///
    /// Entity metadata is loaded from the process-level `MetadataCache` on
    /// `DbContextOptions` — `inventory::iter` + `IEntityTypeConfiguration::configure()`
    /// run once per `context_key` (first call), then the result is `Arc`-shared
    /// across all `DbContext` instances. Per-instance `ModelBuilder` mutations
    /// (`has_query_filter`, etc.) after construction only affect this instance.
    pub fn from_options(options: &DbContextOptions) -> EFResult<Self> {
        let write_provider = options.create_provider()?;
        let session = Arc::new(Session::new(write_provider));
        let provider: Arc<dyn IDatabaseProvider> =
            Arc::new(SessionProvider::new(Arc::clone(&session)));
        let built = options
            .metadata_cache
            .get_or_build(options.context_key.as_deref());
        let ctx = Self {
            sets: HashMap::new(),
            savers: HashMap::new(),
            entity_metas: Arc::clone(&built.entity_metas),
            model_builder: ModelBuilder::from_built(&built),
            change_tracker: ChangeTracker::new(),
            provider,
            context_key: options.context_key.clone(),
            session,
            interceptor_pipeline: InterceptorPipeline::new(options.interceptors.clone()),
            lazy_loading_enabled: options.lazy_loading_enabled,
        };
        Ok(ctx)
    }

    pub fn set<T>(&mut self) -> &mut DbSet<T>
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let type_id = TypeId::of::<T>();
        self.savers
            .entry(type_id)
            .or_insert_with(|| Box::new(SetOps::<T>::new()));
        if !self.entity_metas.contains_key(&type_id) {
            Arc::make_mut(&mut self.entity_metas).insert(type_id, T::entity_meta());
        }
        if !self.model_builder.has_entity(type_id) {
            self.model_builder.register_entity_meta(T::entity_meta());
        }
        self.sets.entry(type_id).or_insert_with(|| {
            let table_name = self
                .model_builder
                .build_shared()
                .iter()
                .find(|m| m.type_id == type_id)
                .map(|m| m.table_name.to_string())
                .unwrap_or_else(|| T::entity_meta().table_name.to_string());
            let mut db_set = DbSet::<T>::with_provider(table_name, Arc::clone(&self.provider));
            if let Some(filter) = self.model_builder.get_query_filter(&type_id) {
                db_set.set_query_filter(filter.clone());
            }
            db_set.set_filter_map(self.model_builder.filters_by_table());
            db_set.set_lazy_loading_enabled(self.lazy_loading_enabled);
            Box::new(db_set)
        });
        self.sets
            .get_mut(&type_id)
            .and_then(|b| b.downcast_mut::<DbSet<T>>())
            .expect("DbSet type mismatch")
    }

    /// Returns the model builder for Fluent API configuration.
    pub fn model(&mut self) -> &mut ModelBuilder {
        &mut self.model_builder
    }

    /// Returns a read-only reference to the model builder.
    pub fn model_builder(&self) -> &ModelBuilder {
        &self.model_builder
    }

    /// Returns `true` if an entity of type `T` has been discovered and
    /// registered in the entity metadata map.
    pub fn entity_metas_contains<T: IEntityType>(&self) -> bool {
        self.entity_metas.contains_key(&TypeId::of::<T>())
    }

    /// No-op since metadata caching was introduced.
    ///
    /// Historically, this method iterated `inventory::iter` to register entity
    /// metadata and apply `#[entity(T)]` configurations. That work now happens
    /// in `MetadataCache::build()`, invoked lazily by `from_options()` via
    /// `MetadataCache::get_or_build()`. The result is `Arc`-shared across all
    /// `DbContext` instances with the same `context_key`.
    ///
    /// Retained as a public method for backward compatibility — existing code
    /// calling `ctx.discover_entities()?` after `from_options()` continues to
    /// compile and run (as a no-op). The metadata is already populated.
    pub fn discover_entities(&mut self) -> EFResult<()> {
        Ok(())
    }

    /// Detects changes on all tracked DbSets by comparing property snapshots.
    pub fn detect_changes(&mut self) {
        let type_ids: Vec<TypeId> = self.sets.keys().copied().collect();
        for type_id in type_ids {
            let Some(set) = self.sets.get_mut(&type_id) else {
                continue;
            };
            let Some(saver) = self.savers.get(&type_id) else {
                continue;
            };
            saver.detect_changes(set.as_mut(), &mut self.change_tracker);
        }
    }

    /// Creates all tables for registered entity types.
    ///
    /// Sources metas from `model_builder.build()`, which applies all Fluent
    /// API configurations and `#[entity(T)]` overrides. Entities are
    /// discovered automatically from `#[derive(EntityType)]`; call
    /// `set::<T>()` to register an entity manually.
    pub async fn ensure_created(&self) -> EFResult<()> {
        let mut metas: Vec<EntityTypeMeta> = self.model_builder.build();
        if metas.is_empty() {
            metas = self.entity_metas.values().cloned().collect();
        }
        if metas.is_empty() {
            return Err(self.empty_model_error("ensure_created"));
        }
        let dialect = self.provider.migration_dialect();
        MigrationEngine::new(dialect)
            .ensure_created(self.session.raw_provider(), &metas)
            .await?;

        for meta in &metas {
            // Views are read-only mappings; seeding them is not meaningful.
            if meta.is_view {
                continue;
            }
            let rows = self.model_builder.seed_rows_for(&meta.type_id);
            if !rows.is_empty() {
                MigrationEngine::new(dialect)
                    .apply_seed_data(self.session.raw_provider(), meta, rows)
                    .await?;
            }
        }
        Ok(())
    }

    /// Creates the full schema (tables, indexes and foreign keys) for any
    /// registered entity missing from the database, then inserts the rows
    /// declared with `has_data` (`bootstrap → seed`, EF-8/EF-11).
    ///
    /// **Idempotent and safe to call on every startup**: the live schema is
    /// introspected and only missing objects are created; existing tables keep
    /// their data and structure, and entities/indexes added to the model later
    /// are created on the next run. It never creates or writes
    /// `__ef_migrations_history`. Use [`Self::migrate`] to alter existing
    /// tables when the model changes.
    pub async fn bootstrap(&self) -> EFResult<()> {
        let mut metas: Vec<EntityTypeMeta> = self.model_builder.build();
        if metas.is_empty() {
            metas = self.entity_metas.values().cloned().collect();
        }
        if metas.is_empty() {
            return Err(self.empty_model_error("bootstrap"));
        }
        let seeds: Vec<SeedData<'_>> = metas
            .iter()
            .filter(|meta| !meta.is_view)
            .filter_map(|meta| {
                let rows = self.model_builder.seed_rows_for(&meta.type_id);
                (!rows.is_empty()).then_some(SeedData { meta, rows })
            })
            .collect();
        let dialect = self.provider.migration_dialect();
        MigrationEngine::new(dialect)
            .bootstrap_with_seed(self.session.raw_provider(), &metas, &seeds)
            .await
    }

    /// Applies all pending migrations from `dir` (EF Core `Database.Migrate()`).
    ///
    /// Loads `up.sql`/`down.sql` pairs from the migrations directory, applies
    /// every migration not recorded in `__ef_migrations_history`, and returns
    /// the number of applied migrations. This is the production upgrade path;
    /// [`Self::ensure_created`] only creates missing tables and never alters an
    /// existing schema.
    pub async fn migrate(&self, dir: impl AsRef<std::path::Path>) -> EFResult<usize> {
        let store = crate::migration::MigrationStore::new(dir.as_ref());
        let migrations = store.load_all()?;
        let dialect = self.provider.migration_dialect();
        MigrationEngine::new(dialect)
            .apply_pending(self.session.raw_provider(), &migrations)
            .await
    }

    /// Drops all tables for registered entity types.
    pub async fn ensure_deleted(&self) -> EFResult<()> {
        let mut metas: Vec<EntityTypeMeta> = self.model_builder.build();
        if metas.is_empty() {
            metas = self.entity_metas.values().cloned().collect();
        }
        if metas.is_empty() {
            return Err(self.empty_model_error("ensure_deleted"));
        }
        let dialect = self.provider.migration_dialect();
        MigrationEngine::new(dialect)
            .ensure_deleted(self.session.raw_provider(), &metas)
            .await
    }

    /// Actionable error for a context that discovered no entities.
    fn empty_model_error(&self, operation: &str) -> EFError {
        let mut message = format!(
            "No entity types are registered for this DbContext, so {operation}() has no model. \
             Entities are discovered from the crates linked into this binary. If this binary \
             does not reference your entity crate (common in integration tests that only touch \
             the database), add `use <your_entity_crate> as _;` to it, or call ctx.set::<T>() \
             before {operation}()."
        );
        if let Some(key) = &self.context_key {
            message.push_str(&format!(
                " This is keyed context '{key}', which only discovers entities tagged #[context(\"{key}\")]. \
                 For a read/write replica sharing the default schema, call \
                 DbContextOptionsBuilder::use_default_entity_model()."
            ));
        }
        EFError::configuration(message)
    }
}

// ---------------------------------------------------------------------------
// DbContext inherent methods (formerly on IDbContext / IDbContextExt traits)
// ---------------------------------------------------------------------------

impl DbContext {
    /// Returns the database provider.
    pub fn provider(&self) -> &dyn IDatabaseProvider {
        &*self.provider
    }

    /// Returns a snapshot of this context's read/write statement counters.
    ///
    /// `select_count` counts `query` calls (ORM reads, including `include`
    /// batch loads and internal readback SELECTs); `execute_count` counts
    /// `execute` calls (INSERT / UPDATE / DELETE and bulk DML). Transaction
    /// control statements and migration DDL are not counted. Counters are
    /// per-context and do not affect the shared provider's pool metrics.
    ///
    /// The counter works regardless of the `tracing` feature and carries no
    /// SQL text or parameters.
    pub fn query_stats(&self) -> QueryStats {
        self.session.query_stats()
    }

    /// Resets this context's read/write statement counters to zero.
    ///
    /// Intended for tests and benchmarks; production code can use
    /// [`Self::query_stats`] directly.
    pub fn reset_query_stats(&mut self) {
        self.session.reset_query_stats();
    }

    /// Returns a read-only reference to the change tracker.
    pub fn change_tracker(&self) -> &ChangeTracker {
        &self.change_tracker
    }

    /// Returns a mutable reference to the change tracker.
    pub fn change_tracker_mut(&mut self) -> &mut ChangeTracker {
        &mut self.change_tracker
    }

    /// Detaches every tracked entity and clears the change tracker.
    ///
    /// Call this after a rollback when the handler is not going to retry, so
    /// the rolled-back entities cannot leak into a later `save_changes`.
    /// Entity instances themselves are not modified — only the context's
    /// tracking state is dropped.
    pub fn clear_tracking(&mut self) {
        let type_ids: Vec<TypeId> = self.sets.keys().copied().collect();
        for type_id in type_ids {
            let Some(saver) = self.savers.get(&type_id) else {
                continue;
            };
            let Some(set) = self.sets.get_mut(&type_id) else {
                continue;
            };
            saver.clear_entries(set.as_mut());
        }
        self.change_tracker.clear();
    }

    /// Executes a raw SQL query and materializes the result rows into entities.
    ///
    /// This is the escape hatch for complex queries (multi-table JOINs, CTEs,
    /// window functions) that are hard to express via LINQ. The caller is
    /// responsible for SQL correctness and parameterization.
    ///
    /// # Example
    /// ```rust,ignore
    /// let blogs: Vec<Blog> = ctx
    ///     .sql_query("SELECT * FROM blogs WHERE id = ?", &[DbValue::I32(1)])
    ///     .await?;
    /// ```
    pub async fn sql_query<T: IEntityType + IRow>(
        &self,
        sql: &str,
        params: &[DbValue],
    ) -> EFResult<Vec<T>> {
        let mut conn = self.provider.get_connection().await?;
        let rows = conn.query(sql, params).await?;
        crate::entity::materialize_entities(&rows)
    }

    /// Executes a raw SQL query and materializes the result rows into any
    /// [`IRow`] target — a `#[derive(FromRow)]` struct or a tuple — instead of
    /// an entity.
    ///
    /// This is the escape hatch for report queries (multi-table JOINs, CTEs,
    /// window functions) whose result shape is not an entity. Mapping is
    /// positional: the `SELECT` list order must match the struct field / tuple
    /// element order (providers return rows without column names). Values are
    /// bound via `DbValue`; never interpolate user input into `sql`.
    ///
    /// ```rust,ignore
    /// #[derive(FromRow)]
    /// struct SalesRow {
    ///     category: String,
    ///     total: i64,
    /// }
    ///
    /// let rows: Vec<SalesRow> = ctx
    ///     .sql_query_rows(
    ///         "SELECT category, SUM(amount) FROM orders GROUP BY category",
    ///         &[],
    ///     )
    ///     .await?;
    /// ```
    pub async fn sql_query_rows<R: IRow>(&self, sql: &str, params: &[DbValue]) -> EFResult<Vec<R>> {
        let mut conn = self.provider.get_connection().await?;
        let rows = conn.query(sql, params).await?;
        crate::row::materialize_rows(&rows)
    }

    /// Begins a context-scoped transaction and returns its handle.
    ///
    /// This is the EF Core-style API: the transaction is registered on the
    /// context, so queries, navigation loading, bulk DML, raw SQL and
    /// `save_changes()` all use the transaction connection. Nothing is
    /// committed or rolled back until the returned handle is consumed.
    ///
    /// ```rust,ignore
    /// let txn = ctx.begin_transaction().await?;
    /// ctx.add::<Account>(account);
    /// ctx.save_changes().await?; // joins, does not commit
    /// txn.commit().await?;       // or txn.rollback().await?
    /// ```
    ///
    /// Dropping the handle without committing rolls back (best effort).
    /// Nested transactions are not supported.
    pub async fn begin_transaction(&mut self) -> EFResult<Box<dyn ITransaction>> {
        self.begin_transaction_with_opt(None).await
    }

    /// Like [`DbContext::begin_transaction`], with an isolation level applied
    /// at transaction start.
    pub async fn begin_transaction_with(
        &mut self,
        isolation: IsolationLevel,
    ) -> EFResult<Box<dyn ITransaction>> {
        self.begin_transaction_with_opt(Some(isolation)).await
    }

    async fn begin_transaction_with_opt(
        &mut self,
        isolation: Option<IsolationLevel>,
    ) -> EFResult<Box<dyn ITransaction>> {
        let shared = self.session.begin_with(isolation).await?;
        let facade =
            SessionConnection::new(Arc::clone(&shared), Arc::clone(self.session.counters()));
        Ok(Box::new(DbTransaction::new_shared(
            shared,
            facade,
            Arc::clone(&self.session),
        )))
    }

    /// Executes a closure within a context-scoped transaction.
    ///
    /// Registers the transaction on the context session for the duration of
    /// `f`, so every statement issued through the context — queries, navigation
    /// loading, bulk DML, raw SQL and `save_changes()` — reuses the same
    /// transaction connection. Commits on `Ok`, rolls back on `Err`.
    ///
    /// For a business rejection that must roll back and still return a value,
    /// use the manual [`DbContext::begin_transaction`] handle and call
    /// `rollback()` explicitly. For a closure whose error type is not
    /// [`EFError`], use [`DbContext::use_transaction_generic`] (when the error
    /// type implements `From<EFError>`) or
    /// [`DbContext::use_transaction_map_err`] (when it cannot).
    ///
    /// The closure receives `&mut DbContext` and must return a pinned boxed
    /// future. This signature works around Rust's async borrow checker by
    /// letting the closure capture `ctx` by mutable reference while still
    /// producing a `Send` future.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// ctx.use_transaction(|ctx| Box::pin(async move {
    ///     ctx.add::<Blog>(blog);
    ///     ctx.save_changes().await?;
    ///     Ok(())
    /// })).await?;
    /// ```
    pub async fn use_transaction<F, R>(&mut self, f: F) -> EFResult<R>
    where
        for<'a> F: FnOnce(&'a mut Self) -> Pin<Box<dyn Future<Output = EFResult<R>> + Send + 'a>>,
        R: Send + 'static,
    {
        self.use_transaction_generic(f).await
    }

    /// Like [`DbContext::use_transaction`], with an explicit isolation level
    /// applied at transaction start.
    pub async fn use_transaction_with<F, R>(
        &mut self,
        isolation: IsolationLevel,
        f: F,
    ) -> EFResult<R>
    where
        for<'a> F: FnOnce(&'a mut Self) -> Pin<Box<dyn Future<Output = EFResult<R>> + Send + 'a>>,
        R: Send + 'static,
    {
        self.use_transaction_map_err_with_opt(Some(isolation), std::convert::identity, f)
            .await
    }

    /// Like [`DbContext::use_transaction`], but for callers whose error type is
    /// not [`EFError`].
    ///
    /// The closure may return any `Result<R, E>` where `E: From<EFError>`, so a
    /// Web-agnostic application error boundary can be used directly: implement
    /// `From<EFError>` once for the application error type and share business
    /// functions between the transaction entry point and the HTTP layer,
    /// instead of splitting every use case into an `EFResult` version and a
    /// domain-error version. rust-ef itself stays Web-agnostic.
    ///
    /// Commits on `Ok`, rolls back on `Err`. The closure's error is returned
    /// **unchanged** (a best-effort rollback failure never replaces it);
    /// transaction-start and commit errors are converted with `E::from`.
    ///
    /// If the downstream error type cannot implement `From<EFError>` — e.g. a
    /// Web framework error type from another crate, where Rust's orphan rule
    /// blocks the impl on both sides — use
    /// [`DbContext::use_transaction_map_err`] with an explicit boundary mapping
    /// function instead.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// #[derive(Debug)]
    /// enum AppError {
    ///     Ef(EFError),
    ///     Business(&'static str),
    /// }
    ///
    /// impl From<EFError> for AppError {
    ///     fn from(error: EFError) -> Self {
    ///         Self::Ef(error)
    ///     }
    /// }
    ///
    /// let result: Result<u64, AppError> = ctx
    ///     .use_transaction_generic(|ctx| {
    ///         Box::pin(async move {
    ///             ctx.save_changes().await?; // EFError -> AppError via From
    ///             Ok(42)
    ///         })
    ///     })
    ///     .await;
    /// ```
    pub async fn use_transaction_generic<F, R, E>(&mut self, f: F) -> Result<R, E>
    where
        E: From<EFError>,
        for<'a> F: FnOnce(&'a mut Self) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'a>>,
        R: Send + 'static,
    {
        self.use_transaction_map_err(E::from, f).await
    }

    /// Executes a closure within a context-scoped transaction, converting every
    /// framework error through an explicit mapping function.
    ///
    /// This is the 2.x-compatible entry point for a downstream error type that
    /// cannot implement `From<EFError>`: when the error type belongs to another
    /// crate (e.g. a Web framework's error), Rust's orphan rule lets neither
    /// the application nor the framework add `impl From<EFError> for webx::Error`,
    /// so the boundary mapping function is passed in instead.
    ///
    /// Semantics are identical to [`DbContext::use_transaction_generic`]:
    ///
    /// - `Ok` commits and returns the value;
    /// - `Err` **first rolls back**, then returns the closure's error
    ///   **unchanged** — `map_err` is never applied to it, and a best-effort
    ///   rollback failure never replaces it;
    /// - transaction-start and commit failures are converted with `map_err`.
    ///
    /// Note that only the transaction-boundary errors go through `map_err`;
    /// framework calls *inside* the closure still need the application's own
    /// mapping (`.map_err(map_ef_error)?`), or should call shared use cases that
    /// already return the application error type.
    ///
    /// # Example (2.x: explicit boundary mapping)
    ///
    /// ```rust,ignore
    /// use webx_ef::map_ef_error; // adapter provided by the Web layer
    ///
    /// let result: Result<PlanVersion, webx::Error> = ctx
    ///     .use_transaction_map_err(map_ef_error, |ctx| {
    ///         Box::pin(async move {
    ///             // Shared use case: already returns Result<_, webx::Error>.
    ///             billing::queries::record_plan_version(ctx).await
    ///         })
    ///     })
    ///     .await;
    /// ```
    ///
    /// # Example (after the application error type exists)
    ///
    /// Once the application defines `enum AppError` and implements
    /// `From<EFError>` for it, prefer [`DbContext::use_transaction_generic`]:
    /// the closure can then use `?` on framework calls directly.
    pub async fn use_transaction_map_err<F, R, E, M>(&mut self, map_err: M, f: F) -> Result<R, E>
    where
        M: Fn(EFError) -> E + Send,
        for<'a> F: FnOnce(&'a mut Self) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'a>>,
        R: Send + 'static,
    {
        self.use_transaction_map_err_with_opt(None, map_err, f)
            .await
    }

    async fn use_transaction_map_err_with_opt<F, R, E, M>(
        &mut self,
        isolation: Option<IsolationLevel>,
        map_err: M,
        f: F,
    ) -> Result<R, E>
    where
        M: Fn(EFError) -> E,
        for<'a> F: FnOnce(&'a mut Self) -> Pin<Box<dyn Future<Output = Result<R, E>> + Send + 'a>>,
        R: Send + 'static,
    {
        if self.session.is_active().await {
            return Err(map_err(EFError::transaction(
                "a transaction is already active on this DbContext",
            )));
        }
        let shared = self.session.begin_with(isolation).await.map_err(&map_err)?;
        let facade =
            SessionConnection::new(Arc::clone(&shared), Arc::clone(self.session.counters()));
        let txn: Box<dyn ITransaction> = Box::new(DbTransaction::new_shared(
            shared,
            facade,
            Arc::clone(&self.session),
        ));
        // `txn` is a local guard: if `f` returns Err, panics, or is cancelled,
        // its Drop discards the connection and rolls back.
        let result = f(self).await;
        match result {
            Ok(r) => {
                txn.commit().await.map_err(&map_err)?;
                Ok(r)
            }
            Err(e) => {
                // Roll back first, then return the closure's error unchanged:
                // `map_err` only covers transaction-boundary failures.
                let _ = txn.rollback().await;
                Err(e)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit-of-work hooks (E-07): after-commit / after-rollback side effects
// ---------------------------------------------------------------------------

impl DbContext {
    /// Registers a hook that runs after the active transaction commits
    /// successfully.
    ///
    /// Database writes that must be atomic with the business change belong in
    /// the tracked entity changes; this hook runs after the commit and is for
    /// side effects such as publishing queued outbox messages to the broker.
    pub fn register_after_commit(&mut self, hook: TxnHook) {
        let mut guard = self
            .session
            .hooks()
            .lock()
            .expect("hook registry lock poisoned");
        guard.push_after_commit(hook);
    }

    /// Registers a hook that runs after the active transaction rolls back.
    pub fn register_after_rollback(&mut self, hook: TxnHook) {
        let mut guard = self
            .session
            .hooks()
            .lock()
            .expect("hook registry lock poisoned");
        guard.push_after_rollback(hook);
    }

    /// Convenience: registers an after-commit hook from a closure returning a
    /// pinned future.
    pub fn on_committed<F>(&mut self, hook: F)
    where
        F: FnOnce() -> Pin<Box<dyn Future<Output = EFResult<()>> + Send>> + Send + 'static,
    {
        self.register_after_commit(Box::new(hook));
    }

    /// Convenience: registers an after-rollback hook from a closure returning a
    /// pinned future.
    pub fn on_rollback<F>(&mut self, hook: F)
    where
        F: FnOnce() -> Pin<Box<dyn Future<Output = EFResult<()>> + Send>> + Send + 'static,
    {
        self.register_after_rollback(Box::new(hook));
    }
}

impl IUnitOfWork for DbContext {
    fn on_committed(&mut self, hook: TxnHook) {
        self.register_after_commit(hook);
    }

    fn on_rollback(&mut self, hook: TxnHook) {
        self.register_after_rollback(hook);
    }
}

// ---------------------------------------------------------------------------
// Entity mutation methods — coordinate DbSet + ChangeTracker
// ---------------------------------------------------------------------------

impl DbContext {
    /// Ensures the entity type is registered (saver, metadata, model builder).
    /// Returns `(type_id, type_name)`.
    fn ensure_registered<T>(&mut self) -> (TypeId, String)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let type_id = TypeId::of::<T>();
        self.savers
            .entry(type_id)
            .or_insert_with(|| Box::new(SetOps::<T>::new()));
        Arc::make_mut(&mut self.entity_metas)
            .entry(type_id)
            .or_insert_with(T::entity_meta);
        if !self.model_builder.has_entity(type_id) {
            self.model_builder.register_entity_meta(T::entity_meta());
        }
        let type_name = self.entity_metas[&type_id].type_name.to_string();
        (type_id, type_name)
    }

    /// Adds a new entity in `Added` state. The entity will be INSERTed during
    /// `save_changes()`.
    pub fn add<T>(&mut self, entity: T)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let (type_id, type_name) = self.ensure_registered::<T>();
        let entry_id =
            self.change_tracker
                .track(type_id, &type_name, EntityState::Added, None, false);
        self.set::<T>().push_entry(entity, entry_id);
    }

    /// Attaches an existing entity in `Unchanged` state with a snapshot for
    /// future change detection.
    pub fn attach<T>(&mut self, entity: T)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let (type_id, type_name) = self.ensure_registered::<T>();
        let snapshot = entity.snapshot();
        let entry_id = self.change_tracker.track(
            type_id,
            &type_name,
            EntityState::Unchanged,
            Some(snapshot),
            false,
        );
        self.set::<T>().push_entry(entity, entry_id);
    }

    /// Attaches `entity` in `Unchanged` state (snapshot = current values), then
    /// applies `f` to the **tracked** copy, so a following `detect_changes()`
    /// writes only the columns `f` changed.
    ///
    /// Use it for the "load detached → modify → save" path:
    ///
    /// ```rust,ignore
    /// let order = ctx.set::<Order>().query().find(id).await?.ok_or(...)?;
    /// ctx.edit(order, |o| o.patch(req.patch));
    /// ctx.detect_changes();
    /// ctx.save_changes().await?;
    /// ```
    ///
    /// [`attach`](Self::attach) snapshots the values it is given, so changing
    /// the detached entity *before* attaching it is invisible to
    /// `detect_changes()` — the original snapshot already contains the new
    /// values. `edit` snapshots first and hands the tracked instance to `f`, so
    /// the snapshot stays the pre-edit row and only `f`'s columns are dirty.
    ///
    /// Unlike [`update`](Self::update), which marks every column `Modified`,
    /// `edit` relies on snapshot comparison: unchanged columns are not UPDATEd.
    /// It neither saves nor calls `detect_changes()`; the caller keeps control
    /// of both, which preserves the transaction boundary.
    ///
    /// If a database row with the same key is already tracked, `f` runs on that
    /// tracked instance and the passed-in `entity` is dropped, so the tracker
    /// never holds two entries for one key. The existing entry keeps its state
    /// and its original snapshot (an `Unchanged`/`Modified` entry is compared
    /// against the snapshot captured when it was first tracked; a `Deleted`
    /// entry stays deleted). Pending `Added` entries are not matched: two
    /// unsaved entities can share the default key and must stay distinct.
    pub fn edit<T, F>(&mut self, entity: T, f: F)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
        F: FnOnce(&mut T),
    {
        let key = entity.key_values();
        let candidate = self
            .set::<T>()
            .entries
            .iter()
            .find(|e| e.entity.key_values() == key)
            .map(|e| e.entry_id);
        // Reuse only entries that already have a database identity: two
        // not-yet-saved entities share the default key and must stay distinct.
        let existing = candidate.filter(|entry_id| {
            self.change_tracker.entry_state(*entry_id) != Some(EntityState::Added)
        });
        if let Some(entry_id) = existing {
            let set = self.set::<T>();
            if let Some(entry) = set.entries.iter_mut().find(|e| e.entry_id == entry_id) {
                f(&mut entry.entity);
                return;
            }
        }

        self.attach(entity);
        // `attach` moved `entity` into the set after snapshotting it, so the
        // last entry is the tracked copy whose original predates `f`.
        let tracked = self
            .set::<T>()
            .tracked_entries_mut()
            .last()
            .expect("attach always pushes exactly one entry");
        f(tracked);
    }

    /// Marks an entity as `Modified` — all fields will be UPDATEd during
    /// `save_changes()`.
    pub fn update<T>(&mut self, entity: T)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let (type_id, type_name) = self.ensure_registered::<T>();
        let entry_id =
            self.change_tracker
                .track(type_id, &type_name, EntityState::Modified, None, false);
        self.set::<T>().push_entry(entity, entry_id);
    }

    /// Marks an entity for upsert (INSERT ... ON CONFLICT DO UPDATE).
    pub fn upsert<T>(&mut self, entity: T)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let (type_id, type_name) = self.ensure_registered::<T>();
        let entry_id =
            self.change_tracker
                .track(type_id, &type_name, EntityState::Added, None, true);
        self.set::<T>().push_entry(entity, entry_id);
    }

    /// Marks an entity for upsert, with the listed columns **incremented** on
    /// conflict instead of overwritten from the inserted row:
    /// `SET col = col + EXCLUDED.col` (MySQL: `col = col + VALUES(col)`).
    ///
    /// This is the counter/UPSERT-increment form of [`DbContext::upsert`]:
    /// pass the delta as the entity's counter value. On INSERT it becomes the
    /// initial value; when a row with the same primary key already exists the
    /// database adds it to the stored value in the same statement — one
    /// statement covers "exists ? add : insert", no read-modify-write round
    /// trip and no lost update. Parameters are bound once (the VALUES list).
    ///
    /// - The conflict target is the entity's primary key, exactly like
    ///   [`DbContext::upsert`]. Model a counter row with a composite primary
    ///   key (e.g. `(tenant_id, metric)`) so the key identifies the counter.
    /// - All other non-key columns keep the plain upsert behaviour: they are
    ///   overwritten from the inserted row.
    /// - `increment_columns` must be insertable, non-key columns; names are
    ///   validated at `save_changes()`. An empty slice behaves exactly like
    ///   [`DbContext::upsert`].
    /// - Like every upsert, this bypasses the read path: there is no
    ///   pre-check `SELECT`, so concurrent writers cannot lose an increment.
    ///
    /// ```rust,ignore
    /// // quantity holds the delta: 5 -> inserted as 5, next call adds 7 -> 12.
    /// ctx.upsert_increment::<UsageCounter>(
    ///     UsageCounter { tenant_id, metric, quantity: 7, ..row },
    ///     &[UsageCounter::COLUMN_QUANTITY],
    /// );
    /// ctx.save_changes().await?;
    /// ```
    pub fn upsert_increment<T>(&mut self, entity: T, increment_columns: &[&str])
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let (type_id, type_name) = self.ensure_registered::<T>();
        let entry_id =
            self.change_tracker
                .track(type_id, &type_name, EntityState::Added, None, true);
        if !increment_columns.is_empty() {
            self.change_tracker
                .set_upsert_increment(entry_id, increment_columns);
        }
        self.set::<T>().push_entry(entity, entry_id);
    }

    /// Marks the entity at the given index as `Deleted`.
    pub fn remove_at<T>(&mut self, index: usize) -> EFResult<()>
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let entry_id = self
            .set::<T>()
            .entry_id_at(index)
            .ok_or_else(|| EFError::not_found("Entity not found at the given index".to_string()))?;
        self.change_tracker
            .set_state(entry_id, EntityState::Deleted);
        Ok(())
    }

    /// Marks all entities of type `T` as `Deleted`.
    pub fn remove_all<T>(&mut self)
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + Send
            + Sync
            + 'static,
    {
        let entry_ids: Vec<u64> = self.set::<T>().entries.iter().map(|e| e.entry_id).collect();
        for entry_id in entry_ids {
            self.change_tracker
                .set_state(entry_id, EntityState::Deleted);
        }
    }

    /// Test/observability hook: `true` when two contexts share the same
    /// process-level `Arc<BuiltMetadata>` (metadata cache hit, no deep clone).
    #[doc(hidden)]
    pub fn shares_metadata_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entity_metas, &other.entity_metas)
            && self
                .model_builder
                .shares_metadata_with(&other.model_builder)
    }

    /// Loads all rows from the database into the DbSet as `Unchanged`.
    /// Clears existing entries and tracker state for type `T` first.
    pub async fn load_all<T>(&mut self) -> EFResult<()>
    where
        T: IEntityType
            + IEntitySnapshot
            + IGetKeyValues
            + IRow
            + INavigationSetter
            + crate::entity::ILazyInit
            + Send
            + Sync
            + 'static,
    {
        let type_id = TypeId::of::<T>();
        let items = self.set::<T>().query().to_list().await?;
        self.set::<T>().clear_entries();
        self.change_tracker.clear_by_type(type_id);
        for item in items {
            self.attach::<T>(item);
        }
        Ok(())
    }
}
