//! Provider-neutral connection-pool options.
//!
//! Every provider maps these knobs onto its driver's pool builder. `None`
//! leaves the driver's historical default in place so existing callers keep
//! previous behavior; only explicitly set values override the driver.

use std::time::Duration;

/// Unified connection-pool configuration shared by every provider.
///
/// Defaults match the previous per-provider behavior:
/// - `max_connections = None` → driver/provider default
///   (MySQL sqlx default, PostgreSQL 5, SQLite 8).
/// - `min_connections = 0` → the pool starts empty and grows on demand.
/// - `acquire_timeout = None` → driver default acquire timeout.
/// - `idle_timeout` / `max_lifetime = None` → driver default eviction policy.
/// - `test_before_acquire = true` → connections are validated before use,
///   matching sqlx / r2d2 defaults.
#[derive(Clone, Debug)]
pub struct PoolOptions {
    /// Upper bound on pooled connections; `None` keeps the driver default.
    pub max_connections: Option<u32>,
    /// Minimum idle connections kept alive in the pool.
    pub min_connections: u32,
    /// Maximum wait for a pooled connection before reporting an acquire
    /// timeout; `None` keeps the driver default.
    pub acquire_timeout: Option<Duration>,
    /// How long an idle connection may remain in the pool before eviction;
    /// `None` keeps the driver default.
    pub idle_timeout: Option<Duration>,
    /// Maximum lifetime of a pooled connection before it is replaced; `None`
    /// keeps the driver default.
    pub max_lifetime: Option<Duration>,
    /// Whether a connection is validated before it is handed out.
    pub test_before_acquire: bool,
}

impl Default for PoolOptions {
    fn default() -> Self {
        Self {
            max_connections: None,
            min_connections: 0,
            acquire_timeout: None,
            idle_timeout: None,
            max_lifetime: None,
            test_before_acquire: true,
        }
    }
}

impl PoolOptions {
    /// Creates a default pool options value.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the upper bound on pooled connections.
    pub fn max_connections(&mut self, max: u32) -> &mut Self {
        self.max_connections = Some(max);
        self
    }

    /// Sets the minimum idle connections kept alive.
    pub fn min_connections(&mut self, min: u32) -> &mut Self {
        self.min_connections = min;
        self
    }

    /// Sets the acquire timeout.
    pub fn acquire_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.acquire_timeout = Some(timeout);
        self
    }

    /// Sets the idle connection eviction timeout.
    pub fn idle_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.idle_timeout = Some(timeout);
        self
    }

    /// Sets the maximum connection lifetime.
    pub fn max_lifetime(&mut self, lifetime: Duration) -> &mut Self {
        self.max_lifetime = Some(lifetime);
        self
    }

    /// Sets whether connections are validated before use.
    pub fn test_before_acquire(&mut self, test: bool) -> &mut Self {
        self.test_before_acquire = test;
        self
    }
}
