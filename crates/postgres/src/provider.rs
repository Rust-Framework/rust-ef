use crate::sql_generator::PostgresSqlGenerator;
use crate::tls::{pg_tls_preference, without_ssl_mode_parameter, PgTlsMode};
use async_trait::async_trait;
use deadpool_postgres::{Config, Pool, PoolError, Runtime};
use rust_ef::error::{EFError, EFResult};
use rust_ef::observability::{
    AcquireOutcome, PoolMetricsRecorder, PoolMetricsSnapshot, PoolOptions,
};
#[cfg(feature = "tracing")]
use rust_ef::provider::IAsyncConnection;
use rust_ef::provider::{IDatabaseProvider, ISqlGenerator};
use std::sync::Arc;
use std::time::Instant;
use tokio_postgres::NoTls;

/// Options for a PostgreSQL provider.
///
/// Configured through the `use_postgres_with(connection_string, |options| { ... })`
/// delegate; additional PostgreSQL settings can be added here without new
/// `use_postgres_*` methods.
#[derive(Clone)]
pub struct PostgresOptions {
    pub(crate) connection_string: String,
    pub(crate) pool_size: Option<usize>,
    pub(crate) tls: Option<PgTlsMode>,
    /// Unified connection-pool knobs.
    pub(crate) pool: PoolOptions,
}

impl PostgresOptions {
    pub(crate) fn new(connection_string: impl Into<String>) -> Self {
        Self {
            connection_string: connection_string.into(),
            pool_size: None,
            tls: None,
            pool: PoolOptions::default(),
        }
    }

    /// Sets the connection pool size. `0` uses the provider default.
    pub fn pool_size(&mut self, pool_size: usize) -> &mut Self {
        self.pool_size = Some(pool_size);
        self
    }

    /// Accesses the unified pool options for acquire timeout and validation
    /// settings. `min_connections` / idle eviction are not exposed by the
    /// deadpool version this provider targets and are ignored.
    pub fn pool_options(&mut self) -> &mut PoolOptions {
        &mut self.pool
    }

    /// Overrides the TLS mode.
    pub fn tls(&mut self, tls: PgTlsMode) -> &mut Self {
        self.tls = Some(tls);
        self
    }

    /// Disables TLS (local development only).
    pub fn insecure(&mut self) -> &mut Self {
        self.tls(PgTlsMode::Disable)
    }
}

/// Resolves the TLS mode from the connection string preference, building a
/// native-tls connector when encryption is required.
fn resolve_tls(connection_string: &str) -> EFResult<PgTlsMode> {
    if pg_tls_preference(connection_string).is_encrypted() {
        let connector = native_tls::TlsConnector::builder()
            .build()
            .map_err(|e| EFError::connection(format!("TLS connector init failed: {}", e)))?;
        Ok(PgTlsMode::Require(connector))
    } else {
        Ok(PgTlsMode::Disable)
    }
}

pub struct PostgresProvider {
    pool: Pool,
    recorder: Arc<PoolMetricsRecorder>,
    max_connections: u32,
    #[cfg(feature = "tracing")]
    slow_query_threshold_ms: std::sync::atomic::AtomicU64,
}

impl PostgresProvider {
    /// Creates a provider with TLS required unless the connection string opts
    /// out explicitly (secure by default, consistent with MySQL).
    ///
    /// `sslmode=disable` (or `allow`) in the URL selects plaintext — the same
    /// explicit switch MySQL has — so a local/test database no longer needs a
    /// separate `insecure()` call. An absent `sslmode`, or `prefer`/`require`/
    /// `verify-*`, enforces TLS (`native_tls` with the platform trust store).
    /// Use [`PostgresProvider::new_insecure`] for an explicit plaintext
    /// override and [`PostgresProvider::new_with_tls`] for a custom connector.
    pub fn new(connection_string: &str, pool_size: usize) -> EFResult<Self> {
        let tls = resolve_tls(connection_string)?;
        Self::new_with_tls(connection_string, pool_size, tls)
    }

    /// Builds the pool from the supplied options, resolving TLS when no
    /// explicit mode was configured.
    pub(crate) fn new_with_options(options: PostgresOptions) -> EFResult<Self> {
        let tls = match options.tls.clone() {
            Some(tls) => tls,
            None => resolve_tls(&options.connection_string)?,
        };
        Self::build(&options.connection_string, &options, tls)
    }

    /// Creates a provider with TLS disabled (plaintext, local dev only).
    pub fn new_insecure(connection_string: &str, pool_size: usize) -> EFResult<Self> {
        Self::new_with_tls(connection_string, pool_size, PgTlsMode::Disable)
    }

    /// Creates a provider with configurable TLS.
    ///
    /// `PgTlsMode::Disable` is equivalent to [`PostgresProvider::new_insecure`].
    /// `PgTlsMode::Require(connector)` enforces TLS for all pooled connections.
    ///
    /// The TLS connector type is erased inside `deadpool_postgres::Manager`
    /// (via `Box<dyn Connect>`), so `Pool` and `PostgresConnection` are
    /// non-generic — TLS configuration is a per-pool construction-time
    /// decision, not a type-level parameter.
    pub fn new_with_tls(
        connection_string: &str,
        pool_size: usize,
        tls: PgTlsMode,
    ) -> EFResult<Self> {
        let options = PostgresOptions {
            connection_string: connection_string.to_string(),
            pool_size: Some(pool_size),
            tls: Some(tls.clone()),
            pool: PoolOptions::default(),
        };
        Self::build(connection_string, &options, tls)
    }

    /// Builds the pool from the supplied options and TLS mode.
    fn build(connection_string: &str, options: &PostgresOptions, tls: PgTlsMode) -> EFResult<Self> {
        // `tokio_postgres::Config` rejects `sslmode=verify-ca/verify-full`;
        // TLS is decided by `pg_tls_preference` and the `PgTlsMode`, so the
        // parameter is removed before parsing (EF-PG-02).
        let driver_url = without_ssl_mode_parameter(connection_string);
        let config: tokio_postgres::Config = driver_url
            .parse()
            .map_err(|e| EFError::connection(format!("Invalid connection string: {}", e)))?;
        let mut cfg = Config::new();
        if let Some(tokio_postgres::config::Host::Tcp(h)) = config.get_hosts().first() {
            cfg.host = Some(h.clone());
        }
        cfg.port = Some(config.get_ports().first().copied().unwrap_or(5432));
        cfg.dbname = Some(config.get_dbname().unwrap_or("postgres").to_string());
        cfg.user = Some(config.get_user().unwrap_or("postgres").to_string());
        cfg.password = config
            .get_password()
            .map(|p| String::from_utf8_lossy(p).to_string());

        let max_size = options
            .pool
            .max_connections
            .map(|m| m as usize)
            .or(options.pool_size)
            .filter(|&n| n > 0)
            .unwrap_or(5);
        cfg.pool.get_or_insert_default().max_size = max_size;
        if let Some(wait) = options.pool.acquire_timeout {
            cfg.pool.get_or_insert_default().timeouts.wait = Some(wait);
        }

        let pool = match tls {
            PgTlsMode::Disable => cfg
                .create_pool(Some(Runtime::Tokio1), NoTls)
                .map_err(|e| EFError::connection(format!("Failed to create pool: {}", e)))?,
            PgTlsMode::Require(connector) => {
                let tls = postgres_native_tls::MakeTlsConnector::new(connector);
                cfg.create_pool(Some(Runtime::Tokio1), tls)
                    .map_err(|e| EFError::connection(format!("Failed to create pool: {}", e)))?
            }
        };
        Ok(Self {
            pool,
            recorder: PoolMetricsRecorder::new(),
            max_connections: max_size as u32,
            #[cfg(feature = "tracing")]
            slow_query_threshold_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }
}

#[async_trait]
impl IDatabaseProvider for PostgresProvider {
    fn sql_generator(&self) -> &'static dyn ISqlGenerator {
        &PostgresSqlGenerator
    }

    async fn get_connection(&self) -> EFResult<Box<dyn rust_ef::provider::IAsyncConnection>> {
        let _guard = rust_ef::observability::PoolAcquireGuard::new("PostgreSQL");
        let start = Instant::now();
        let client = match self.pool.get().await {
            Ok(client) => {
                self.recorder
                    .record_acquire(AcquireOutcome::Success, start.elapsed());
                client
            }
            Err(e) => {
                let outcome = match &e {
                    PoolError::Timeout(_) => AcquireOutcome::Timeout,
                    _ => AcquireOutcome::Failure,
                };
                self.recorder.record_acquire(outcome, start.elapsed());
                return Err(EFError::connection(format!("Pool error: {e}")));
            }
        };
        #[cfg_attr(not(feature = "tracing"), allow(unused_mut))]
        let mut conn = Box::new(crate::connection::PostgresConnection::new(
            client,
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
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| EFError::connection(format!("Pool error: {}", e)))?;
        client
            .batch_execute(sql)
            .await
            .map_err(|e| crate::error_map::map_pg_error(e, "Migration execution failed", sql))?;
        Ok(())
    }

    fn name(&self) -> &str {
        "PostgreSQL"
    }

    fn migration_dialect(&self) -> rust_ef::migration::MigrationDialect {
        rust_ef::migration::MigrationDialect::Postgres
    }

    async fn introspect(&self) -> EFResult<Vec<rust_ef::schema::DbTable>> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|e| EFError::connection(format!("Pool error: {}", e)))?;
        crate::introspection::introspect_postgres_client(&client).await
    }

    fn pool_metrics(&self) -> Option<PoolMetricsSnapshot> {
        let status = self.pool.status();
        let active = status.size.saturating_sub(status.available);
        Some(self.recorder.snapshot(
            "PostgreSQL",
            self.max_connections,
            active as u32,
            status.available as u32,
            status.waiting as u32,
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

impl std::fmt::Debug for PostgresProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresProvider")
            .field("name", &self.name())
            .finish()
    }
}
