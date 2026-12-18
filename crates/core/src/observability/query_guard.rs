use std::sync::Arc;
#[cfg(feature = "tracing")]
use std::time::Instant;

use super::pool_metrics::PoolMetricsRecorder;

/// Truncates a SQL statement for logs and replaces quoted string literals
/// with `?` so bound values (emails, phones, tokens, free-text content) do
/// not leak into slow-query logs.
#[cfg(feature = "tracing")]
fn redact_query_sql(sql: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut out = String::with_capacity(sql.len().min(MAX_CHARS));
    let mut in_single = false;
    let mut in_double = false;
    for c in sql.chars() {
        match c {
            '\'' if !in_double => {
                in_single = !in_single;
                out.push('?');
            }
            '"' if !in_single => {
                in_double = !in_double;
                out.push('?');
            }
            _ if in_single || in_double => {}
            _ => out.push(c),
        }
    }
    if out.chars().count() > MAX_CHARS {
        out = out.chars().take(MAX_CHARS).collect();
        out.push_str("…");
    }
    out
}

/// Guards a query, emitting a warn-level log entry when it exceeds the
/// configured slow-query threshold. When a recorder is attached, the slow
/// query is also counted toward the pool metrics.
#[cfg(feature = "tracing")]
pub struct QueryGuard {
    sql: String,
    start: Instant,
    threshold: Option<std::time::Duration>,
    metrics: Option<Arc<PoolMetricsRecorder>>,
}

#[cfg(feature = "tracing")]
impl QueryGuard {
    /// Creates a guard without a metrics recorder.
    pub fn new(sql: &str, threshold: Option<std::time::Duration>) -> Self {
        Self::with_metrics(sql, threshold, None)
    }

    /// Creates a guard that counts slow queries against the supplied recorder.
    pub fn with_metrics(
        sql: &str,
        threshold: Option<std::time::Duration>,
        metrics: Option<&Arc<PoolMetricsRecorder>>,
    ) -> Self {
        Self {
            sql: sql.to_string(),
            start: Instant::now(),
            threshold,
            metrics: metrics.cloned(),
        }
    }
}

#[cfg(feature = "tracing")]
impl Drop for QueryGuard {
    fn drop(&mut self) {
        let Some(threshold) = self.threshold else {
            return;
        };
        let elapsed = self.start.elapsed();
        if elapsed >= threshold {
            if let Some(metrics) = &self.metrics {
                metrics.record_slow_query();
            }
            tracing::warn!(
                target: "rust_ef::slow_query",
                elapsed_ms = elapsed.as_millis() as u64,
                sql = %redact_query_sql(&self.sql),
                "slow query detected"
            );
        }
    }
}

#[cfg(not(feature = "tracing"))]
pub struct QueryGuard;

#[cfg(not(feature = "tracing"))]
impl QueryGuard {
    pub fn new(_sql: &str, _threshold: Option<std::time::Duration>) -> Self {
        Self
    }

    pub fn with_metrics(
        _sql: &str,
        _threshold: Option<std::time::Duration>,
        _metrics: Option<&Arc<PoolMetricsRecorder>>,
    ) -> Self {
        Self
    }
}

#[cfg(all(test, feature = "tracing"))]
mod tests {
    use super::redact_query_sql;

    #[test]
    fn redacts_string_literals() {
        let sql = "SELECT * FROM users WHERE email = 'a@example.com' AND name = \"alice\"";
        let redacted = redact_query_sql(sql);
        assert!(!redacted.contains("a@example.com"));
        assert!(!redacted.contains("alice"));
        assert!(redacted.contains('?'));
    }

    #[test]
    fn truncates_long_sql() {
        let sql = "SELECT * FROM t WHERE id = 1 AND ".to_string().repeat(20);
        let redacted = redact_query_sql(&sql);
        assert!(redacted.chars().count() <= 201);
        assert!(redacted.ends_with('…'));
    }
}
