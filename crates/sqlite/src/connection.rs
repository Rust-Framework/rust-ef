use crate::pool_strategy::SqliteConnectionManager;
use async_trait::async_trait;
use r2d2::PooledConnection;
use rust_ef::error::{EFError, EFResult};
use rust_ef::migration::IMigrationLock;
use rust_ef::observability::PoolMetricsRecorder;
use rust_ef::provider::{DbValue, IAsyncConnection, IsolationLevel};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::sync::Mutex as TokioMutex;

use crate::sync_ops::{execute_sync, query_sync};

/// The underlying SQLite connection handle.
///
/// `Pooled` wraps an `r2d2::PooledConnection` (used for file-based databases
/// with a connection pool). The `Option` allows temporarily taking the
/// connection out so it can be moved into `spawn_blocking` — the connection is
/// returned from the blocking task and put back for subsequent operations.
///
/// `Shared` wraps an `Arc<tokio::sync::Mutex<Connection>>` (used for `:memory:`
/// databases, which must share a single connection). Operations on `Shared`
/// call `rusqlite` directly (in-memory operations are sub-millisecond, so
/// blocking the tokio worker is acceptable).
// The pooled variant carries an r2d2 connection handle; `SqliteConnection`
// itself is always heap-allocated behind `Box<dyn IAsyncConnection>`, so the
// inline size difference does not affect the provider's footprint.
#[allow(clippy::large_enum_variant)]
enum SqliteConnectionInner {
    Pooled(StdMutex<Option<PooledConnection<SqliteConnectionManager>>>),
    Shared(Arc<TokioMutex<rusqlite::Connection>>),
}

pub struct SqliteConnection {
    inner: SqliteConnectionInner,
    metrics: Option<Arc<PoolMetricsRecorder>>,
    #[cfg(feature = "tracing")]
    slow_query_threshold: Option<std::time::Duration>,
}

impl SqliteConnection {
    pub(crate) fn new_pooled(
        conn: PooledConnection<SqliteConnectionManager>,
        metrics: Option<&Arc<PoolMetricsRecorder>>,
    ) -> Self {
        Self {
            inner: SqliteConnectionInner::Pooled(StdMutex::new(Some(conn))),
            metrics: metrics.cloned(),
            #[cfg(feature = "tracing")]
            slow_query_threshold: None,
        }
    }

    pub(crate) fn new_shared(conn: Arc<TokioMutex<rusqlite::Connection>>) -> Self {
        Self {
            inner: SqliteConnectionInner::Shared(conn),
            metrics: None,
            #[cfg(feature = "tracing")]
            slow_query_threshold: None,
        }
    }

    fn threshold(&self) -> Option<std::time::Duration> {
        #[cfg(feature = "tracing")]
        {
            self.slow_query_threshold
        }
        #[cfg(not(feature = "tracing"))]
        {
            None
        }
    }
}

#[async_trait]
impl IAsyncConnection for SqliteConnection {
    async fn execute(&mut self, sql: &str, params: &[DbValue]) -> EFResult<u64> {
        let _guard = rust_ef::observability::QueryGuard::with_metrics(
            sql,
            self.threshold(),
            self.metrics.as_ref(),
        );
        match &self.inner {
            SqliteConnectionInner::Pooled(m) => {
                let conn = {
                    let mut guard = m.lock().unwrap_or_else(|p| p.into_inner());
                    guard.take().ok_or_else(|| {
                        EFError::connection(
                            "SQLite connection unavailable (previous spawn_blocking panicked)",
                        )
                    })?
                };
                let sql_owned = sql.to_string();
                let params_owned = params.to_vec();
                let (result, conn) = tokio::task::spawn_blocking(move || {
                    (execute_sync(&conn, &sql_owned, &params_owned), conn)
                })
                .await
                .map_err(|e| EFError::provider(format!("spawn_blocking panicked: {}", e)))?;
                let mut guard = m.lock().unwrap_or_else(|p| p.into_inner());
                *guard = Some(conn);
                result
            }
            SqliteConnectionInner::Shared(m) => {
                let conn = m.lock().await;
                execute_sync(&conn, sql, params)
            }
        }
    }

    async fn query(&mut self, sql: &str, params: &[DbValue]) -> EFResult<Vec<Vec<DbValue>>> {
        let _guard = rust_ef::observability::QueryGuard::with_metrics(
            sql,
            self.threshold(),
            self.metrics.as_ref(),
        );
        match &self.inner {
            SqliteConnectionInner::Pooled(m) => {
                let conn = {
                    let mut guard = m.lock().unwrap_or_else(|p| p.into_inner());
                    guard.take().ok_or_else(|| {
                        EFError::connection(
                            "SQLite connection unavailable (previous spawn_blocking panicked)",
                        )
                    })?
                };
                let sql_owned = sql.to_string();
                let params_owned = params.to_vec();
                let (result, conn) = tokio::task::spawn_blocking(move || {
                    (query_sync(&conn, &sql_owned, &params_owned), conn)
                })
                .await
                .map_err(|e| EFError::provider(format!("spawn_blocking panicked: {}", e)))?;
                let mut guard = m.lock().unwrap_or_else(|p| p.into_inner());
                *guard = Some(conn);
                result
            }
            SqliteConnectionInner::Shared(m) => {
                let conn = m.lock().await;
                query_sync(&conn, sql, params)
            }
        }
    }

    async fn begin_transaction(&mut self) -> EFResult<()> {
        self.execute("BEGIN TRANSACTION", &[]).await.map(|_| ())
    }

    async fn begin_transaction_with(&mut self, level: IsolationLevel) -> EFResult<()> {
        // SQLite has one isolation mode (serializable); other levels would be
        // a silent lie, so fail loudly like the EF Core SQLite provider.
        match level {
            IsolationLevel::Serializable => self.begin_transaction().await,
            other => Err(EFError::provider(format!(
                "SQLite supports only Serializable isolation, got {:?}",
                other
            ))),
        }
    }

    async fn commit_transaction(&mut self) -> EFResult<()> {
        self.execute("COMMIT", &[]).await.map(|_| ())
    }

    async fn rollback_transaction(&mut self) -> EFResult<()> {
        self.execute("ROLLBACK", &[]).await.map(|_| ())
    }

    async fn create_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute(&format!("SAVEPOINT {}", name), &[])
            .await
            .map(|_| ())
    }

    async fn release_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute(&format!("RELEASE {}", name), &[])
            .await
            .map(|_| ())
    }

    async fn rollback_to_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute(&format!("ROLLBACK TO {}", name), &[])
            .await
            .map(|_| ())
    }

    async fn set_transaction_isolation(&mut self, level: IsolationLevel) -> EFResult<()> {
        // Legacy post-BEGIN API: keep the historical PRAGMA behavior. The
        // portable, strict entry point is `begin_transaction_with`.
        let sql = match level {
            IsolationLevel::ReadUncommitted => "PRAGMA read_uncommitted = ON",
            _ => "PRAGMA read_uncommitted = OFF",
        };
        self.execute(sql, &[]).await.map(|_| ())
    }

    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&mut self, threshold: std::time::Duration) {
        self.slow_query_threshold = Some(threshold);
    }

    fn as_migration_lock(&mut self) -> Option<&mut dyn IMigrationLock> {
        Some(self)
    }

    fn discard(self: Box<Self>) {
        let this = *self;
        match this.inner {
            SqliteConnectionInner::Pooled(m) => {
                if let Ok(mut guard) = m.lock() {
                    if let Some(conn) = guard.take() {
                        // r2d2 has no detach API; roll back synchronously
                        // before returning the connection to the pool.
                        let _ = conn.execute_batch("ROLLBACK");
                    }
                }
            }
            SqliteConnectionInner::Shared(conn) => {
                if let Ok(conn) = conn.try_lock() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl IMigrationLock for SqliteConnection {
    async fn try_acquire_migration_lock(
        &mut self,
        _name: &str,
        _timeout: Duration,
    ) -> EFResult<bool> {
        // SQLite serializes writers through its own file locking (WAL + busy
        // timeout); no application-level advisory lock is required, so the
        // guard always acquires.
        Ok(true)
    }

    async fn release_migration_lock(&mut self, _name: &str) -> EFResult<()> {
        Ok(())
    }
}
