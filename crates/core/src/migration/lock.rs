//! Migration advisory lock port (E-02).
//!
//! Multi-instance deployments must serialize schema upgrades so that exactly
//! one instance applies each migration. The port abstracts the dialect-specific
//! server-side lock:
//!
//! - MySQL: `GET_LOCK(name, timeout)` / `RELEASE_LOCK(name)` — connection-bound;
//!   the lock releases automatically when the connection drops.
//! - PostgreSQL: `pg_try_advisory_lock(key)` / `pg_advisory_unlock(key)` —
//!   also connection-bound and released on disconnect.
//! - SQLite: the database serializes writers itself (WAL + busy timeout), so
//!   the implementation is a no-op guard.
//!
//! Per report §9.1, the lock is held on the provider-owned connection passed
//! to the engine; the lock handle is never handed out from the pool to a
//! second object.

use crate::error::EFResult;
use crate::provider::IAsyncConnection;
use std::time::Duration;

/// Default wait for the migration advisory lock: 30 seconds.
pub const DEFAULT_MIGRATION_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Advisory lock name shared by every instance migrating one database.
///
/// MySQL `GET_LOCK` and PostgreSQL `pg_advisory_lock` are per-database
/// advisory locks, so one shared name serializes every migration run against
/// that database.
pub const MIGRATION_LOCK_NAME: &str = "rust_ef_migration_lock";

/// Options for the migration advisory lock.
///
/// The lock is enabled by default. Disable it only in tests/local development
/// (the CLI `--no-lock` flag); production multi-instance deployments need the
/// lock so exactly one instance applies each migration.
#[derive(Debug, Clone, Copy)]
pub struct MigrationLockOptions {
    /// Whether to acquire the server-side advisory lock around the migration.
    pub enabled: bool,
    /// How long to wait for the lock before treating it as held by another
    /// instance.
    pub timeout: Duration,
}

impl Default for MigrationLockOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout: DEFAULT_MIGRATION_LOCK_TIMEOUT,
        }
    }
}

impl MigrationLockOptions {
    /// Lock disabled: migrations run without the advisory lock.
    ///
    /// Test/development only.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Default::default()
        }
    }
}

/// Provider-side migration advisory lock port.
///
/// Implementations hold the lock on the provider-owned connection passed to
/// the engine; the lock handle is never exposed to the pool.
#[async_trait::async_trait]
pub trait IMigrationLock: Send + Sync {
    /// Attempts to acquire the named lock on this connection, waiting up to
    /// `timeout`.
    ///
    /// MySQL `GET_LOCK` only accepts whole seconds, so a sub-second timeout is
    /// rounded up to the next whole second by the MySQL implementation (a
    /// fractional timeout is never treated as zero). PostgreSQL and SQLite
    /// honor `timeout` directly.
    ///
    /// Returns `Ok(true)` when acquired. Returns `Ok(false)` when the wait
    /// timed out: another instance still holds the lock. The caller must not
    /// treat that as migration success unless the history table (read on this
    /// same connection) records the migration.
    async fn try_acquire_migration_lock(&mut self, name: &str, timeout: Duration)
        -> EFResult<bool>;

    /// Releases the named lock held on this connection.
    async fn release_migration_lock(&mut self, name: &str) -> EFResult<()>;
}

/// Downcasts a provider connection to its migration lock port, when the
/// provider implements one.
pub fn connection_migration_lock(
    conn: &mut Box<dyn IAsyncConnection>,
) -> Option<&mut dyn IMigrationLock> {
    conn.as_migration_lock()
}
