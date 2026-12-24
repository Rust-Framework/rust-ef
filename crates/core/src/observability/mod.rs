//! Tracing/observability instrumentation guards.
//!
//! When the `tracing` feature is disabled, all guards are zero-sized types
//! with no-op constructors — eliminated entirely by the compiler.
//!
//! # Usage
//!
//! Providers and connections create guards at the start of instrumented
//! operations. The guard emits a tracing event on `Drop`:
//!
//! - [`QueryGuard`] — wraps a single `query`/`execute` call; emits `DEBUG`
//!   on completion, `WARN` if the elapsed time exceeds the slow-query
//!   threshold.
//! - [`PoolAcquireGuard`] — wraps a connection-pool acquisition; emits
//!   `INFO` with the acquire duration.
//! - [`SaveChangesGuard`] — wraps a `save_changes` call; emits `INFO`
//!   with the total elapsed time.

mod pool_guard;
mod pool_metrics;
mod pool_options;
mod query_guard;
mod query_stats;
mod save_changes_guard;

pub use pool_guard::PoolAcquireGuard;
pub use pool_metrics::{
    AcquireOutcome, IPoolMetrics, NoopPoolMetrics, PoolMetricsRecorder, PoolMetricsSnapshot,
};
pub use pool_options::PoolOptions;
pub use query_guard::QueryGuard;
pub use query_stats::QueryStats;
pub use save_changes_guard::SaveChangesGuard;
