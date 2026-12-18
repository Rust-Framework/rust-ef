//! Low-cardinality connection-pool metrics.
//!
//! The recorder keeps only counters and the last acquire latency per pool;
//! labels are limited to the static provider name so the metric series
//! cannot grow without bound. Hosts can attach an external recorder through
//! the [`IPoolMetrics`] port; the default [`NoopPoolMetrics`] records nothing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Outcome of a pool acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireOutcome {
    /// A connection was handed out.
    Success,
    /// Acquisition waited past the acquire timeout.
    Timeout,
    /// The connection could not be established (creation failed, pool closed,
    /// etc.).
    Failure,
}

/// Snapshot of one pool's gauges and counters.
///
/// Labels are limited to the static [`provider`](Self::provider) name; no
/// table, query, tenant or connection string is carried as a metric label.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PoolMetricsSnapshot {
    /// Static provider name (e.g. `"MySQL"`).
    pub provider: &'static str,
    /// Configured upper bound on pooled connections.
    pub max_connections: u32,
    /// Connections currently checked out.
    pub active: u32,
    /// Connections idle and available in the pool.
    pub idle: u32,
    /// Waiters blocked waiting for a connection.
    pub waiting: u32,
    /// Total acquisitions attempted (success + timeout + failure).
    pub acquire_total: u64,
    /// Acquisitions that timed out waiting for a connection.
    pub acquire_timeout_total: u64,
    /// Acquisitions that failed to establish a connection.
    pub acquire_failure_total: u64,
    /// Queries that exceeded the slow-query threshold.
    pub slow_query_total: u64,
    /// Last recorded acquire latency, in milliseconds.
    pub last_acquire_latency_ms: u64,
}

/// Internal atomic recorder shared by a provider's connections.
///
/// Cloning shares the same counters (it is held behind an `Arc` by the
/// provider). All updates are relaxed atomics; this is a best-effort operational
/// signal, not a transactional counter.
#[derive(Debug, Default)]
pub struct PoolMetricsRecorder {
    acquire_total: AtomicU64,
    acquire_timeout_total: AtomicU64,
    acquire_failure_total: AtomicU64,
    slow_query_total: AtomicU64,
    last_acquire_latency_ms: AtomicU64,
}

impl PoolMetricsRecorder {
    /// Creates a new recorder wrapped in an `Arc`.
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// Records one acquisition outcome and its latency.
    pub fn record_acquire(&self, outcome: AcquireOutcome, latency: Duration) {
        self.acquire_total.fetch_add(1, Ordering::Relaxed);
        match outcome {
            AcquireOutcome::Success => {
                self.last_acquire_latency_ms
                    .store(latency.as_millis() as u64, Ordering::Relaxed);
            }
            AcquireOutcome::Timeout => {
                self.acquire_timeout_total.fetch_add(1, Ordering::Relaxed);
            }
            AcquireOutcome::Failure => {
                self.acquire_failure_total.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Records one slow query.
    pub fn record_slow_query(&self) {
        self.slow_query_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Builds a snapshot with the supplied current pool gauges.
    pub fn snapshot(
        &self,
        provider: &'static str,
        max_connections: u32,
        active: u32,
        idle: u32,
        waiting: u32,
    ) -> PoolMetricsSnapshot {
        PoolMetricsSnapshot {
            provider,
            max_connections,
            active,
            idle,
            waiting,
            acquire_total: self.acquire_total.load(Ordering::Relaxed),
            acquire_timeout_total: self.acquire_timeout_total.load(Ordering::Relaxed),
            acquire_failure_total: self.acquire_failure_total.load(Ordering::Relaxed),
            slow_query_total: self.slow_query_total.load(Ordering::Relaxed),
            last_acquire_latency_ms: self.last_acquire_latency_ms.load(Ordering::Relaxed),
        }
    }
}

/// Minimal injectable pool-metrics port.
///
/// A host adapter implements this to route pool observations into its metrics
/// backend. Default methods are no-op so an unset port records nothing.
pub trait IPoolMetrics: Send + Sync {
    /// Observes one pool acquisition.
    fn record_acquire(&self, _provider: &str, _elapsed: Duration, _outcome: AcquireOutcome) {}

    /// Observes one slow query.
    fn record_slow_query(&self, _provider: &str) {}
}

/// Default no-op [`IPoolMetrics`] implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPoolMetrics;

impl IPoolMetrics for NoopPoolMetrics {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn recorder_counts_outcomes_and_latency() {
        let recorder = PoolMetricsRecorder::new();
        recorder.record_acquire(AcquireOutcome::Success, Duration::from_millis(12));
        recorder.record_acquire(AcquireOutcome::Timeout, Duration::from_millis(3));
        recorder.record_acquire(AcquireOutcome::Failure, Duration::from_millis(5));
        recorder.record_slow_query();

        let snapshot = recorder.snapshot("MySQL", 10, 2, 1, 0);
        assert_eq!(snapshot.acquire_total, 3);
        assert_eq!(snapshot.acquire_timeout_total, 1);
        assert_eq!(snapshot.acquire_failure_total, 1);
        assert_eq!(snapshot.slow_query_total, 1);
        // Only a successful acquisition updates the recorded latency; the last
        // success in this sequence is the 12 ms acquisition.
        assert_eq!(snapshot.last_acquire_latency_ms, 12);
        assert_eq!(snapshot.max_connections, 10);
        assert_eq!(snapshot.active, 2);
        assert_eq!(snapshot.idle, 1);
        assert_eq!(snapshot.waiting, 0);
    }

    #[test]
    fn noop_port_records_nothing() {
        let noop = NoopPoolMetrics;
        noop.record_acquire("MySQL", Duration::from_millis(1), AcquireOutcome::Success);
        noop.record_slow_query("MySQL");
        // No observable state; the port simply must not panic.
    }
}
