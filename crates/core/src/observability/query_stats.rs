//! Per-`DbContext` query statement counters.
//!
//! The counters are a session-level signal: they are independent of the
//! `tracing` feature, carry no SQL text or parameters, and do not feed the
//! shared provider's pool metrics.

/// Snapshot of the statements issued through one
/// [`DbContext`](crate::db_context::DbContext).
///
/// Reads and writes are counted separately:
///
/// - `select_count`: statements issued through `IAsyncConnection::query` —
///   ORM reads (`to_list` / `find` / `first`, count, existence checks),
///   `include` / navigation batch loads, and internal ORM readback SELECTs.
/// - `execute_count`: statements issued through `IAsyncConnection::execute` —
///   INSERT / UPDATE / DELETE statements, bulk DML, and `save_changes()`
///   writes.
///
/// Transaction-control statements (`BEGIN` / `COMMIT` / `ROLLBACK`,
/// savepoints, isolation changes) and migration DDL routed through the
/// provider are not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueryStats {
    /// Number of `query` calls (read statements).
    pub select_count: u64,
    /// Number of `execute` calls (write / executed statements).
    pub execute_count: u64,
}
