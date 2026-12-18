//! Unit-of-work transaction hooks (E-07).
//!
//! The transactional outbox / inbox pattern requires three writes to commit
//! atomically:
//!
//! 1. the business write (entity tracked through the `DbContext`);
//! 2. the outbox row enqueued for later publication;
//! 3. the inbox row marked processed (for at-least-once callback/idempotency).
//!
//! All three go through the same `DbContext` session, so they share one
//! transaction: a `commit` persists all of them, a `rollback` discards all of
//! them. This module adds the public extension point for running work **after**
//! the transaction outcome is known:
//!
//! - **after-commit hooks** run only once the transaction has committed
//!   successfully — this is where the outbox adapter publishes queued messages
//!   to the broker;
//! - **after-rollback hooks** run when the transaction is rolled back — used
//!   for cleanup, metrics, or releasing anything that must not outlive a
//!   failed unit of work.
//!
//! The hooks do not write to the database inside the transaction: by the time
//! they run the transaction is already decided. Database writes that must be
//! atomic with the business change belong in the tracked entity changes, not
//! in these callbacks.
//!
//! # Compatibility with the outbox-ef adapter (W-15)
//!
//! The W-15 `rust-webx-outbox` / `*-ef` adapter implements the outbox store on
//! the Web side. rust-ef exposes only this UoW boundary: the adapter writes its
//! outbox rows through the same context (same transaction) and registers an
//! after-commit hook to publish. The message payload/table shape remains the
//! adapter's concern; this module does not define an outbox message type.

use crate::error::EFResult;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

/// A side effect run once the transaction outcome is known.
///
/// The returned future is boxed so the hook can be stored as a type-erased
/// closure on the context/session.
pub type TxnHook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = EFResult<()>> + Send>> + Send>;

/// Registry of post-commit / post-rollback hooks for one unit of work.
///
/// The registry lives on the session so both the manual `begin_transaction`
/// handle and the `use_transaction` closure drain it after the same commit or
/// rollback.
#[derive(Default)]
pub struct TxnHookRegistry {
    after_commit: Vec<TxnHook>,
    after_rollback: Vec<TxnHook>,
}

impl TxnHookRegistry {
    /// Registers a hook to run after a successful commit.
    pub fn push_after_commit(&mut self, hook: TxnHook) {
        self.after_commit.push(hook);
    }

    /// Registers a hook to run after a rollback.
    pub fn push_after_rollback(&mut self, hook: TxnHook) {
        self.after_rollback.push(hook);
    }

    /// Runs every after-commit hook, in registration order.
    ///
    /// The database transaction has already committed by this point: a hook
    /// failure cannot roll it back. The first error encountered is returned
    /// after the remaining hooks still run, so a publishing failure in one
    /// hook does not suppress the others.
    pub async fn drain_after_commit(&mut self) -> EFResult<()> {
        drain_hooks(&mut self.after_commit).await
    }

    /// Runs every after-rollback hook, in registration order.
    pub async fn drain_after_rollback(&mut self) -> EFResult<()> {
        drain_hooks(&mut self.after_rollback).await
    }

    /// Whether any hook is registered.
    pub fn is_empty(&self) -> bool {
        self.after_commit.is_empty() && self.after_rollback.is_empty()
    }
}

async fn drain_hooks(hooks: &mut Vec<TxnHook>) -> EFResult<()> {
    let mut result: EFResult<()> = Ok(());
    for hook in hooks.drain(..) {
        if let Err(err) = hook().await {
            result = Err(err);
        }
    }
    result
}

/// Unit-of-work port.
///
/// Implemented by `DbContext`: register side effects that run after the
/// transaction commits or rolls back. Web/adapter code depends on this port,
/// not on the concrete context type.
pub trait IUnitOfWork: Send + Sync {
    /// Registers a hook that runs after the transaction commits successfully.
    fn on_committed(&mut self, hook: TxnHook);

    /// Registers a hook that runs after the transaction rolls back.
    fn on_rollback(&mut self, hook: TxnHook);
}

/// Thread-safe shareable hook registry, stored on the session.
pub type SharedTxnHooks = Arc<Mutex<TxnHookRegistry>>;

use std::sync::Arc;

/// Creates a new empty shared hook registry.
pub fn new_shared_hooks() -> SharedTxnHooks {
    Arc::new(Mutex::new(TxnHookRegistry::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EFError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn after_commit_hooks_run_in_registration_order() {
        let recorded: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let mut registry = TxnHookRegistry::default();

        for i in 0..3 {
            let recorded = Arc::clone(&recorded);
            let hook: TxnHook = Box::new(move || {
                let recorded = Arc::clone(&recorded);
                Box::pin(async move {
                    recorded.lock().unwrap().push(i);
                    Ok(())
                })
            });
            registry.push_after_commit(hook);
        }

        registry.drain_after_commit().await.expect("hooks succeed");
        assert_eq!(*recorded.lock().unwrap(), vec![0, 1, 2]);
        // Drained: a second run has nothing to do.
        registry.drain_after_commit().await.expect("empty drain ok");
    }

    #[tokio::test]
    async fn after_rollback_hooks_run_on_rollback() {
        let ran = Arc::new(AtomicUsize::new(0));
        let ran_clone = Arc::clone(&ran);
        let mut registry = TxnHookRegistry::default();
        let hook: TxnHook = Box::new(move || {
            let ran = Arc::clone(&ran_clone);
            Box::pin(async move {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        registry.push_after_rollback(hook);
        registry
            .drain_after_rollback()
            .await
            .expect("rollback hooks succeed");
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn hook_failure_does_not_suppress_later_hooks() {
        let second = Arc::new(AtomicUsize::new(0));
        let second_clone = Arc::clone(&second);
        let mut registry = TxnHookRegistry::default();
        let first: TxnHook =
            Box::new(|| Box::pin(async { Err(EFError::transaction("first hook failed")) }));
        let second_hook: TxnHook = Box::new(move || {
            let second = Arc::clone(&second_clone);
            Box::pin(async move {
                second.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        registry.push_after_commit(first);
        registry.push_after_commit(second_hook);
        let err = registry.drain_after_commit().await.unwrap_err();
        assert!(err.message().contains("first hook failed"));
        assert_eq!(second.load(Ordering::SeqCst), 1);
    }
}
