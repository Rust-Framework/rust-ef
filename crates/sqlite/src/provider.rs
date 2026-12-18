use crate::pool_strategy::{
    connection_init_sql, SqliteConnectionCustomizer, SqliteConnectionManager, SqliteProviderInner,
    SQLITE_DEFAULT_POOL_ACQUIRE_TIMEOUT, SQLITE_DEFAULT_POOL_SIZE,
};
use crate::sql_generator::SqliteSqlGenerator;
use async_trait::async_trait;
use rust_ef::error::{EFError, EFResult};
use rust_ef::observability::{
    AcquireOutcome, PoolMetricsRecorder, PoolMetricsSnapshot, PoolOptions,
};
use rust_ef::provider::{IDatabaseProvider, ISqlGenerator};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Options for a file-based SQLite provider.
///
/// Configured through the `use_sqlite_with(path, |options| { ... })` delegate;
/// new SQLite capabilities (read-only mode, busy timeout, journal mode, …) can
/// be added here without growing the number of `use_sqlite_*` methods.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    pub(crate) path: String,
    pub(crate) max_pool_size: u32,
    pub(crate) pool_acquire_timeout: Duration,
    pub(crate) foreign_keys: bool,
    /// Unified connection-pool knobs.
    pub(crate) pool: PoolOptions,
}

impl SqliteOptions {
    pub(crate) fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            max_pool_size: SQLITE_DEFAULT_POOL_SIZE,
            pool_acquire_timeout: SQLITE_DEFAULT_POOL_ACQUIRE_TIMEOUT,
            foreign_keys: false,
            pool: PoolOptions::default(),
        }
    }

    /// Enables SQLite foreign-key enforcement on every connection.
    ///
    /// SQLite's `PRAGMA foreign_keys` is a **connection-level** switch, and its
    /// initial value depends on how the SQLite library was compiled (`rusqlite`
    /// bundles SQLite with `SQLITE_DEFAULT_FOREIGN_KEYS`, while a system SQLite
    /// usually starts `OFF`). Enabling this option makes the behavior explicit
    /// and build-independent: `PRAGMA foreign_keys=ON` runs on the same
    /// acquisition hook as `journal_mode=WAL`/`busy_timeout`, so every pooled
    /// or shared connection enforces `REFERENCES` constraints.
    pub fn foreign_keys(&mut self, enabled: bool) -> &mut Self {
        self.foreign_keys = enabled;
        self
    }

    /// Sets the maximum number of pooled connections.
    ///
    /// Use `1` for the write context in a read/write split; the read context can
    /// keep the default.
    pub fn max_pool_size(&mut self, max_pool_size: u32) -> &mut Self {
        self.max_pool_size = max_pool_size;
        self
    }

    /// Sets how long to wait for a pooled connection before returning
    /// `ConnectionTimeout`.
    pub fn pool_acquire_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.pool_acquire_timeout = timeout;
        self
    }

    /// Accesses the unified pool options for min-idle, timeouts and validation
    /// settings. Connection lifetime/eviction are not exposed by the r2d2
    /// version this provider targets and are ignored.
    pub fn pool_options(&mut self) -> &mut PoolOptions {
        &mut self.pool
    }
}

pub struct SqliteProvider {
    inner: SqliteProviderInner,
    acquire_timeout: Duration,
    recorder: Arc<PoolMetricsRecorder>,
    max_connections: u32,
    #[cfg(feature = "tracing")]
    slow_query_threshold_ms: std::sync::atomic::AtomicU64,
}

impl SqliteProvider {
    /// Creates a provider for a file-based SQLite database with a connection
    /// pool (default 8 connections). WAL mode and a 5s busy timeout are
    /// applied to every pooled connection.
    ///
    /// Note: `:memory:` (without URI) is special-cased to delegate to
    /// [`new_in_memory`](Self::new_in_memory) because SQLite `:memory:`
    /// databases are per-connection — a pool would give each connection its
    /// own isolated database. URI-form shared in-memory DBs (e.g.
    /// `file::memory:?cache=shared`) intentionally use `Pooled` mode.
    pub fn new(path: impl AsRef<std::path::Path>) -> EFResult<Self> {
        let path_ref = path.as_ref();
        if path_ref == std::path::Path::new(":memory:") {
            return Self::new_in_memory();
        }
        Self::new_with_pool(path_ref, SQLITE_DEFAULT_POOL_SIZE)
    }

    /// Creates a file-based provider with an explicit pool size.
    ///
    /// For read/write separation, the write context should use `max_size = 1`
    /// so writes are serialized inside the framework, while the read context
    /// keeps the default pool. `:memory:` is rejected: each connection would
    /// get its own isolated database.
    pub fn new_with_pool(path: impl AsRef<std::path::Path>, max_size: u32) -> EFResult<Self> {
        let mut options = SqliteOptions::new(path.as_ref().to_string_lossy().into_owned());
        options.max_pool_size = max_size;
        Self::build_pool(&options)
    }

    /// Creates a file-based provider from [`SqliteOptions`].
    pub(crate) fn new_with_options(options: &SqliteOptions) -> EFResult<Self> {
        Self::build_pool(options)
    }

    fn build_pool(options: &SqliteOptions) -> EFResult<Self> {
        let path = std::path::Path::new(&options.path);
        if path == std::path::Path::new(":memory:") {
            return Err(EFError::configuration(
                "use_sqlite_with does not support :memory:; use use_sqlite_in_memory",
            ));
        }
        let max = options
            .pool
            .max_connections
            .unwrap_or(options.max_pool_size);
        if max == 0 {
            return Err(EFError::configuration(
                "SQLite pool max_size must be greater than 0",
            ));
        }
        let acquire_timeout = options
            .pool
            .acquire_timeout
            .unwrap_or(options.pool_acquire_timeout);
        if acquire_timeout.is_zero() {
            return Err(EFError::configuration(
                "SQLite pool acquire timeout must be greater than 0",
            ));
        }
        let manager = SqliteConnectionManager::file(path);
        let mut builder = r2d2::Pool::builder()
            .max_size(max)
            .connection_timeout(acquire_timeout)
            .connection_customizer(Box::new(SqliteConnectionCustomizer {
                foreign_keys: options.foreign_keys,
            }))
            .test_on_check_out(options.pool.test_before_acquire);
        if options.pool.min_connections > 0 {
            builder = builder.min_idle(Some(options.pool.min_connections));
        }
        let pool = builder
            .build(manager)
            .map_err(|e| EFError::connection(format!("SQLite pool creation failed: {}", e)))?;
        Ok(Self {
            inner: SqliteProviderInner::Pooled(pool),
            acquire_timeout,
            recorder: PoolMetricsRecorder::new(),
            max_connections: max,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Creates a provider for an in-memory SQLite database.
    ///
    /// Uses a single shared connection (`Arc<Mutex<Connection>>`) because
    /// SQLite `:memory:` databases are per-connection — a pool would give
    /// each connection its own isolated database. This preserves the
    /// pre-v1.4 behavior: each `new_in_memory()` call creates a fresh,
    /// independent database with full test isolation.
    pub fn new_in_memory() -> EFResult<Self> {
        Self::new_in_memory_with_options(&SqliteOptions::new(":memory:"))
    }

    /// Creates an in-memory provider from [`SqliteOptions`].
    ///
    /// `:memory:` has a single shared connection, so the WAL/busy_timeout/
    /// foreign_keys PRAGMAs are applied once when the connection opens.
    pub(crate) fn new_in_memory_with_options(options: &SqliteOptions) -> EFResult<Self> {
        let conn = rusqlite::Connection::open_in_memory()
            .map_err(|e| EFError::connection(format!("SQLite in-memory open failed: {}", e)))?;
        // WAL isn't supported for in-memory databases (SQLite silently
        // ignores the PRAGMA), but busy_timeout and (when enabled)
        // foreign_keys still apply.
        conn.execute_batch(connection_init_sql(options.foreign_keys))
            .map_err(|e| EFError::connection(format!("SQLite pragma setup failed: {}", e)))?;
        Ok(Self {
            inner: SqliteProviderInner::Single(Arc::new(Mutex::new(conn))),
            acquire_timeout: SQLITE_DEFAULT_POOL_ACQUIRE_TIMEOUT,
            recorder: PoolMetricsRecorder::new(),
            max_connections: 1,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Reads the live schema through the provider's pool/shared connection.
    pub(crate) async fn introspect_live(&self) -> EFResult<Vec<rust_ef::schema::DbTable>> {
        self.inner.introspect(self.acquire_timeout).await
    }
}

#[async_trait]
impl IDatabaseProvider for SqliteProvider {
    fn sql_generator(&self) -> &'static dyn ISqlGenerator {
        // Stateless generator: rvalue static promotion gives `&'static`.
        &SqliteSqlGenerator
    }

    async fn get_connection(&self) -> EFResult<Box<dyn rust_ef::provider::IAsyncConnection>> {
        let _guard = rust_ef::observability::PoolAcquireGuard::new("SQLite");
        let start = std::time::Instant::now();
        #[cfg_attr(not(feature = "tracing"), allow(unused_mut))]
        let mut conn = match self
            .inner
            .get_connection(self.acquire_timeout, &self.recorder)
            .await
        {
            Ok(conn) => {
                self.recorder
                    .record_acquire(AcquireOutcome::Success, start.elapsed());
                conn
            }
            Err(e) => {
                let outcome = if e.code() == rust_ef::error::EFErrorCode::ConnectionTimeout {
                    AcquireOutcome::Timeout
                } else {
                    AcquireOutcome::Failure
                };
                self.recorder.record_acquire(outcome, start.elapsed());
                return Err(e);
            }
        };
        #[cfg(feature = "tracing")]
        {
            let ms = self
                .slow_query_threshold_ms
                .load(std::sync::atomic::Ordering::Relaxed);
            if ms > 0 {
                conn.set_slow_query_threshold(std::time::Duration::from_millis(ms));
            }
        }
        Ok(conn)
    }

    async fn execute_migration_command(&self, sql: &str) -> EFResult<()> {
        self.inner
            .execute_migration_command(sql, self.acquire_timeout)
            .await
    }

    fn name(&self) -> &str {
        "SQLite"
    }

    fn migration_dialect(&self) -> rust_ef::migration::MigrationDialect {
        rust_ef::migration::MigrationDialect::Sqlite
    }

    async fn introspect(&self) -> EFResult<Vec<rust_ef::schema::DbTable>> {
        self.introspect_live().await
    }

    fn pool_metrics(&self) -> Option<PoolMetricsSnapshot> {
        let (active, idle, waiting) = self.inner.pool_state()?;
        Some(
            self.recorder
                .snapshot("SQLite", self.max_connections, active, idle, waiting),
        )
    }

    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&self, threshold: std::time::Duration) {
        self.slow_query_threshold_ms.store(
            threshold.as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

impl std::fmt::Debug for SqliteProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteProvider")
            .field("name", &self.name())
            .finish()
    }
}
