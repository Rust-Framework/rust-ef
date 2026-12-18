use crate::sql_generator::MySqlSqlGenerator;
use crate::tls::{tls_mode_from_connection_string, MySqlTlsMode};
use async_trait::async_trait;
use rust_ef::error::{EFError, EFResult};
use rust_ef::observability::{
    AcquireOutcome, PoolMetricsRecorder, PoolMetricsSnapshot, PoolOptions,
};
#[cfg(feature = "tracing")]
use rust_ef::provider::IAsyncConnection;
use rust_ef::provider::{IDatabaseProvider, ISqlGenerator};
use sqlx_core::raw_sql::raw_sql;
use sqlx_mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions};
use std::sync::Arc;
use std::time::Instant;

/// Options for a MySQL provider.
///
/// Configured through the `use_mysql_with(connection_string, |options| { ... })`
/// delegate; additional MySQL settings can be added here without new
/// `use_mysql_*` methods.
#[derive(Clone, Debug)]
pub struct MySqlOptions {
    pub(crate) connection_string: String,
    pub(crate) max_pool_size: Option<u32>,
    /// Explicit override; `None` means "the connection string decides, else
    /// `Required`" (secure by default).
    pub(crate) tls: Option<MySqlTlsMode>,
    /// Unified connection-pool knobs.
    pub(crate) pool: PoolOptions,
}

impl MySqlOptions {
    pub(crate) fn new(connection_string: impl Into<String>) -> Self {
        Self {
            connection_string: connection_string.into(),
            max_pool_size: None,
            tls: None,
            pool: PoolOptions::default(),
        }
    }

    /// Sets the connection pool's maximum size.
    pub fn max_pool_size(&mut self, max_pool_size: u32) -> &mut Self {
        self.max_pool_size = Some(max_pool_size);
        self
    }

    /// Accesses the unified pool options for min-idle, timeouts, eviction and
    /// validation settings.
    pub fn pool_options(&mut self) -> &mut PoolOptions {
        &mut self.pool
    }

    /// Overrides the TLS mode (wins over `ssl-mode` in the connection string).
    pub fn tls(&mut self, tls: MySqlTlsMode) -> &mut Self {
        self.tls = Some(tls);
        self
    }

    /// Disables TLS (local development only).
    pub fn insecure(&mut self) -> &mut Self {
        self.tls(MySqlTlsMode::Disabled)
    }

    /// The TLS mode used when the caller did not override it: an explicit
    /// `ssl-mode`/`sslmode` in the URL wins, otherwise `Required`.
    pub(crate) fn resolved_tls_mode(&self) -> MySqlTlsMode {
        self.tls.unwrap_or_else(|| {
            tls_mode_from_connection_string(&self.connection_string)
                .unwrap_or(MySqlTlsMode::Required)
        })
    }
}

/// Builds a configured sqlx pool from the unified pool options. The legacy
/// `max_pool_size` still wins when set; `None` leaves the sqlx default.
pub(crate) fn build_pool(
    connect_opts: MySqlConnectOptions,
    options: &MySqlOptions,
) -> EFResult<(MySqlPool, u32)> {
    let max = options.pool.max_connections.or(options.max_pool_size);
    if let Some(max) = max {
        if max == 0 {
            return Err(EFError::configuration(
                "MySQL pool max size must be greater than 0",
            ));
        }
    }
    let mut pool_options = MySqlPoolOptions::new();
    if let Some(max) = max {
        pool_options = pool_options.max_connections(max);
    }
    pool_options = pool_options.min_connections(options.pool.min_connections);
    if let Some(timeout) = options.pool.acquire_timeout {
        pool_options = pool_options.acquire_timeout(timeout);
    }
    if let Some(idle) = options.pool.idle_timeout {
        pool_options = pool_options.idle_timeout(idle);
    }
    if let Some(lifetime) = options.pool.max_lifetime {
        pool_options = pool_options.max_lifetime(lifetime);
    }
    pool_options = pool_options.test_before_acquire(options.pool.test_before_acquire);
    let pool = pool_options.connect_lazy_with(connect_opts);
    Ok((pool, max.unwrap_or(10)))
}

pub struct MySqlProvider {
    pool: MySqlPool,
    recorder: Arc<PoolMetricsRecorder>,
    max_connections: u32,
    #[cfg(feature = "tracing")]
    slow_query_threshold_ms: std::sync::atomic::AtomicU64,
}

impl MySqlProvider {
    /// Creates a provider with TLS required unless the connection string opts
    /// out explicitly (secure by default).
    ///
    /// An `ssl-mode`/`sslmode` in the URL is honored (`disabled`, `preferred`,
    /// `required`, `verify_ca`, `verify_identity`); without one, TLS is
    /// required. For a hard plaintext override, use
    /// [`MySqlProvider::new_insecure`]; use [`MySqlProvider::new_with_tls`] to
    /// force a mode regardless of the URL.
    pub async fn new(connection_string: &str) -> EFResult<Self> {
        let tls =
            tls_mode_from_connection_string(connection_string).unwrap_or(MySqlTlsMode::Required);
        Self::new_with_tls(connection_string, tls).await
    }

    /// Creates a provider with TLS disabled (plaintext, local dev only).
    pub async fn new_insecure(connection_string: &str) -> EFResult<Self> {
        Self::new_with_tls(connection_string, MySqlTlsMode::Disabled).await
    }

    pub fn from_pool(pool: MySqlPool) -> Self {
        Self::from_pool_with_capacity(pool, 10)
    }

    pub(crate) fn from_pool_with_capacity(pool: MySqlPool, max_connections: u32) -> Self {
        Self {
            pool,
            recorder: PoolMetricsRecorder::new(),
            max_connections,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Creates a lazy provider with TLS required unless the connection string
    /// opts out explicitly (secure by default). See [`MySqlProvider::new`].
    pub fn new_lazy(connection_string: &str) -> EFResult<Self> {
        let tls =
            tls_mode_from_connection_string(connection_string).unwrap_or(MySqlTlsMode::Required);
        Self::new_lazy_with_tls(connection_string, tls)
    }

    /// Creates a lazy provider with TLS disabled (plaintext, local dev only).
    pub fn new_lazy_insecure(connection_string: &str) -> EFResult<Self> {
        Self::new_lazy_with_tls(connection_string, MySqlTlsMode::Disabled)
    }

    /// Creates a provider with explicit TLS configuration.
    ///
    /// The TLS mode overrides any `ssl-mode` in the connection string.
    /// For CA certificate verification (`VerifyCa` / `VerifyIdentity`),
    /// provide the CA certificate via the connection string's `ssl-ca`
    /// parameter.
    ///
    /// For the secure-by-default convenience constructor, use
    /// [`MySqlProvider::new`]. For plaintext (local dev), use
    /// [`MySqlProvider::new_insecure`].
    pub async fn new_with_tls(connection_string: &str, tls: MySqlTlsMode) -> EFResult<Self> {
        let connect_opts: MySqlConnectOptions = connection_string
            .parse()
            .map_err(|e| EFError::connection(format!("MySQL URL parse: {}", e)))?;
        let connect_opts = connect_opts.ssl_mode(tls.into());
        let options = MySqlOptions {
            connection_string: connection_string.to_string(),
            max_pool_size: None,
            tls: Some(tls),
            pool: PoolOptions::default(),
        };
        let (pool, max_connections) = build_pool(connect_opts, &options)?;
        Ok(Self {
            pool,
            recorder: PoolMetricsRecorder::new(),
            max_connections,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Creates a lazy provider (no immediate connection) with explicit TLS.
    ///
    /// See [`MySqlProvider::new_with_tls`] for TLS mode details.
    pub fn new_lazy_with_tls(connection_string: &str, tls: MySqlTlsMode) -> EFResult<Self> {
        let connect_opts: MySqlConnectOptions = connection_string
            .parse()
            .map_err(|e| EFError::connection(format!("MySQL URL parse: {}", e)))?;
        let connect_opts = connect_opts.ssl_mode(tls.into());
        let options = MySqlOptions {
            connection_string: connection_string.to_string(),
            max_pool_size: None,
            tls: Some(tls),
            pool: PoolOptions::default(),
        };
        let (pool, max_connections) = build_pool(connect_opts, &options)?;
        Ok(Self {
            pool,
            recorder: PoolMetricsRecorder::new(),
            max_connections,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }
}

#[async_trait]
impl IDatabaseProvider for MySqlProvider {
    fn sql_generator(&self) -> &'static dyn ISqlGenerator {
        &MySqlSqlGenerator
    }

    async fn get_connection(&self) -> EFResult<Box<dyn rust_ef::provider::IAsyncConnection>> {
        let _guard = rust_ef::observability::PoolAcquireGuard::new("MySQL");
        let start = Instant::now();
        let conn = match self.pool.acquire().await {
            Ok(conn) => {
                self.recorder
                    .record_acquire(AcquireOutcome::Success, start.elapsed());
                conn
            }
            Err(e) => {
                let outcome = if matches!(&e, sqlx_core::error::Error::PoolTimedOut) {
                    AcquireOutcome::Timeout
                } else {
                    AcquireOutcome::Failure
                };
                self.recorder.record_acquire(outcome, start.elapsed());
                return Err(crate::error_map::map_sqlx_error(
                    e,
                    "Pool acquire failed",
                    "",
                ));
            }
        };
        #[cfg_attr(not(feature = "tracing"), allow(unused_mut))]
        let mut conn = Box::new(crate::connection::MySqlConnection::new(
            conn,
            Some(&self.recorder),
        ));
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
        // DDL is not supported by the prepared-statement protocol (MySQL error
        // 1295); use the text protocol.
        raw_sql(sqlx_core::sql_str::AssertSqlSafe(sql))
            .execute(&self.pool)
            .await
            .map_err(|e| crate::error_map::map_sqlx_error(e, "Migration execution failed", sql))?;
        Ok(())
    }

    fn name(&self) -> &str {
        "MySQL"
    }

    fn migration_dialect(&self) -> rust_ef::migration::MigrationDialect {
        rust_ef::migration::MigrationDialect::MySql
    }

    async fn introspect(&self) -> EFResult<Vec<rust_ef::schema::DbTable>> {
        crate::introspection::introspect_mysql_pool(&self.pool).await
    }

    fn pool_metrics(&self) -> Option<PoolMetricsSnapshot> {
        let size = self.pool.size();
        let idle = self.pool.num_idle() as u32;
        Some(self.recorder.snapshot(
            "MySQL",
            self.max_connections,
            size.saturating_sub(idle),
            idle,
            0,
        ))
    }

    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&self, threshold: std::time::Duration) {
        self.slow_query_threshold_ms.store(
            threshold.as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

impl std::fmt::Debug for MySqlProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MySqlProvider")
            .field("name", &self.name())
            .finish()
    }
}
