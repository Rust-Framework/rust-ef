//! Transaction handle abstraction.
//!
//! `DbContext::begin_transaction()` returns a context-scoped
//! [`ITransaction`]. The handle exposes `commit` / `rollback` (which consume
//! it), savepoint operations, isolation control, and a `connection()` accessor
//! used internally by `save_changes()`.
//!
//! ## Control modes
//!
//! - **Manual** — `let txn = ctx.begin_transaction().await?; ... txn.commit().await?;`
//!   The transaction is registered on the context: queries, bulk DML, raw SQL
//!   and `save_changes()` all use its connection. Commit or rollback explicitly.
//! - **Closure** — `ctx.use_transaction(|ctx| Box::pin(async move { ... })).await?`.
//!   Commits on `Ok`, rolls back on `Err`.
//!
//! Any handle dropped without `commit` / `rollback` is rolled back on a
//! background task, matching EF Core / ADO.NET `Dispose` semantics. The
//! runtime is captured when the handle is created, so dropping it outside a
//! Tokio context can still schedule the rollback. The rollback is best effort:
//! it cannot run if the runtime is already shut down, and `panic = "abort"`
//! skips `Drop` entirely.

use crate::error::{EFError, EFResult};
use crate::provider::{IAsyncConnection, IsolationLevel};
use crate::session::{Session, SessionConnection, SharedTxn};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Transaction handle abstracting the connection-level transaction methods.
///
/// `commit` / `rollback` consume `self: Box<Self>` so use-after-commit is
/// impossible at the type level. Savepoint and isolation methods borrow the
/// handle.
pub trait ITransaction: Send + Sync {
    /// Commits the transaction and consumes the handle.
    fn commit(self: Box<Self>) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'static>>;

    /// Rolls back the transaction and consumes the handle.
    fn rollback(self: Box<Self>) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'static>>;

    /// Creates a savepoint within the current transaction.
    fn create_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>>;

    /// Releases (commits) a previously created savepoint.
    fn release_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>>;

    /// Rolls back to the named savepoint, preserving the outer transaction.
    fn rollback_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>>;

    /// Sets the isolation level of the current transaction.
    fn set_isolation<'a>(
        &'a mut self,
        level: IsolationLevel,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>>;

    /// Exposes the underlying connection so `save_changes()` can reuse the
    /// transaction's connection.
    fn connection(&mut self) -> &mut (dyn IAsyncConnection + Send);
}

/// A connection that is discarded if the owning future is cancelled before it
/// can be returned to the pool. `disarm` transfers the connection back.
pub(crate) struct ConnectionGuard {
    conn: Option<Box<dyn IAsyncConnection>>,
}

impl ConnectionGuard {
    pub(crate) fn new(conn: Box<dyn IAsyncConnection>) -> Self {
        Self { conn: Some(conn) }
    }

    pub(crate) fn as_mut(&mut self) -> &mut dyn IAsyncConnection {
        self.conn
            .as_mut()
            .expect("connection guard already disarmed")
            .as_mut()
    }

    /// Returns the connection for normal pool release.
    pub(crate) fn disarm(mut self) -> Box<dyn IAsyncConnection> {
        self.conn.take().expect("connection guard already disarmed")
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // A cancelled commit/rollback or an unfinished managed save must
            // not return an open transaction to the pool.
            conn.discard();
        }
    }
}

/// A connection shared with the `DbContext` session.
struct TxnState {
    shared: Arc<SharedTxn>,
    facade: SessionConnection,
}

/// Default `ITransaction` implementation for context-scoped transactions.
pub struct DbTransaction {
    state: Option<TxnState>,
    /// Commit / rollback / drop clears the context's active transaction so
    /// subsequent statements fall back to the pool.
    session: Arc<Session>,
    /// Runtime captured at begin time, so dropping the handle outside a Tokio
    /// context can still schedule the rollback.
    runtime: Option<tokio::runtime::Handle>,
}

impl DbTransaction {
    pub(crate) fn new_shared(
        shared: Arc<SharedTxn>,
        facade: SessionConnection,
        session: Arc<Session>,
    ) -> Self {
        Self {
            state: Some(TxnState { shared, facade }),
            session,
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }
}

impl ITransaction for DbTransaction {
    fn commit(self: Box<Self>) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'static>> {
        Box::pin(async move {
            let mut this = self;
            let Some(state) = this.state.take() else {
                return Err(EFError::transaction("transaction already consumed"));
            };
            let result = match state.shared.take().await {
                Ok(conn) => {
                    let mut guard = ConnectionGuard::new(conn);
                    match guard.as_mut().commit_transaction().await {
                        Ok(()) => {
                            drop(guard.disarm());
                            Ok(())
                        }
                        Err(e) => {
                            // Best-effort cleanup if COMMIT failed; the
                            // connection may be in an unknown state either way,
                            // so the guard discards it instead of recycling.
                            let _ = guard.as_mut().rollback_transaction().await;
                            Err(e)
                        }
                    }
                }
                Err(e) => Err(e),
            };
            match &result {
                Ok(()) => {
                    // After-commit hooks run only once the commit succeeded.
                    let _ = this.session.drain_after_commit().await;
                }
                Err(_) => {
                    // Commit did not happen: treat as a rollback for hooks.
                    let _ = this.session.drain_after_rollback().await;
                }
            }
            this.session.clear().await;
            result
        })
    }

    fn rollback(self: Box<Self>) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'static>> {
        Box::pin(async move {
            let mut this = self;
            let Some(state) = this.state.take() else {
                return Err(EFError::transaction("transaction already consumed"));
            };
            let result = match state.shared.take().await {
                Ok(conn) => {
                    let mut guard = ConnectionGuard::new(conn);
                    match guard.as_mut().rollback_transaction().await {
                        Ok(()) => {
                            drop(guard.disarm());
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            };
            // After-rollback hooks run after the rollback (best effort even if
            // the rollback itself failed; the connection is discarded either
            // way).
            let _ = this.session.drain_after_rollback().await;
            this.session.clear().await;
            result
        })
    }

    fn create_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>> {
        Box::pin(async move {
            self.state
                .as_mut()
                .ok_or_else(|| EFError::transaction("transaction already consumed"))?
                .facade
                .create_savepoint(name)
                .await
        })
    }

    fn release_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>> {
        Box::pin(async move {
            self.state
                .as_mut()
                .ok_or_else(|| EFError::transaction("transaction already consumed"))?
                .facade
                .release_savepoint(name)
                .await
        })
    }

    fn rollback_point<'a>(
        &'a mut self,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>> {
        Box::pin(async move {
            self.state
                .as_mut()
                .ok_or_else(|| EFError::transaction("transaction already consumed"))?
                .facade
                .rollback_to_savepoint(name)
                .await
        })
    }

    fn set_isolation<'a>(
        &'a mut self,
        level: IsolationLevel,
    ) -> Pin<Box<dyn Future<Output = EFResult<()>> + Send + 'a>> {
        Box::pin(async move {
            self.state
                .as_mut()
                .ok_or_else(|| EFError::transaction("transaction already consumed"))?
                .facade
                .set_transaction_isolation(level)
                .await
        })
    }

    fn connection(&mut self) -> &mut (dyn IAsyncConnection + Send) {
        &mut self
            .state
            .as_mut()
            .expect("transaction already consumed")
            .facade
    }
}

impl Drop for DbTransaction {
    fn drop(&mut self) {
        let state = self.state.take();
        self.session.clear_now();
        let Some(state) = state else {
            return;
        };

        // Fast path: no statement is using the connection. Closing it is a
        // synchronous, reliable rollback (the database aborts on disconnect).
        if let Some(conn) = state.shared.try_take() {
            conn.discard();
            return;
        }

        // The connection is busy (a statement borrowed it). Schedule rollback
        // and close; `SharedTxn::drop` is the final fallback if the runtime is
        // already gone.
        let handle = self
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok());
        let Some(handle) = handle else {
            return;
        };
        let session = Arc::clone(&self.session);
        handle.spawn(async move {
            if let Ok(conn) = state.shared.take().await {
                let mut guard = ConnectionGuard::new(conn);
                let _ = guard.as_mut().rollback_transaction().await;
                // Guard drop discards the connection.
            }
            session.clear().await;
        });
    }
}
