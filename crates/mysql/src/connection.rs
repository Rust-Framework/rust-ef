use async_trait::async_trait;
use rust_ef::error::{EFError, EFResult};
use rust_ef::migration::IMigrationLock;
use rust_ef::observability::PoolMetricsRecorder;
use rust_ef::provider::{DbValue, IAsyncConnection, IsolationLevel};
use sqlx_core::executor::Executor;
use sqlx_core::raw_sql::raw_sql;
use sqlx_core::row::Row;
use sqlx_mysql::MySql;
use std::sync::Arc;
use std::time::Duration;

use crate::error_map::map_sqlx_error;

pub struct MySqlConnection {
    conn: Option<sqlx_core::pool::PoolConnection<MySql>>,
    metrics: Option<Arc<PoolMetricsRecorder>>,
    #[cfg(feature = "tracing")]
    slow_query_threshold: Option<std::time::Duration>,
}

fn isolation_sql(level: IsolationLevel) -> &'static str {
    match level {
        IsolationLevel::ReadUncommitted => "READ UNCOMMITTED",
        IsolationLevel::ReadCommitted => "READ COMMITTED",
        IsolationLevel::RepeatableRead => "REPEATABLE READ",
        IsolationLevel::Serializable => "SERIALIZABLE",
    }
}

impl MySqlConnection {
    pub(crate) fn new(
        conn: sqlx_core::pool::PoolConnection<MySql>,
        metrics: Option<&Arc<PoolMetricsRecorder>>,
    ) -> Self {
        Self {
            conn: Some(conn),
            metrics: metrics.cloned(),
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

    /// Executes a statement through MySQL's text protocol.
    ///
    /// Transaction control and DDL statements are not supported by the
    /// prepared-statement protocol (MySQL error 1295), so they must use
    /// `raw_sql` instead of `sqlx::query`.
    async fn execute_raw(&mut self, sql: &str) -> EFResult<u64> {
        let _guard = rust_ef::observability::QueryGuard::with_metrics(
            sql,
            self.threshold(),
            self.metrics.as_ref(),
        );
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| EFError::connection("Connection already closed".to_string()))?;
        let result = conn
            .execute(raw_sql(sqlx_core::sql_str::AssertSqlSafe(sql)))
            .await
            .map_err(|e| map_sqlx_error(e, "Execution error", sql))?;
        Ok(result.rows_affected())
    }
}

#[async_trait::async_trait]
impl IMigrationLock for MySqlConnection {
    async fn try_acquire_migration_lock(
        &mut self,
        name: &str,
        timeout: Duration,
    ) -> EFResult<bool> {
        // MySQL's `GET_LOCK` timeout is whole seconds: a fractional value such
        // as 0.25 is truncated to 0 by the server (including MySQL 8.0), which
        // would turn any sub-second wait into an immediate failure. Pass a
        // whole-second timeout and round sub-second waits up so a short wait
        // still waits (at most one second longer than requested).
        let timeout_secs = if timeout.is_zero() {
            0
        } else {
            timeout
                .as_secs()
                .saturating_add(u64::from(timeout.subsec_nanos() > 0))
        };
        let timeout_value = i64::try_from(timeout_secs).unwrap_or(i64::MAX);
        let rows = self
            .query(
                "SELECT GET_LOCK(?, ?)",
                &[
                    DbValue::String(name.to_string()),
                    DbValue::I64(timeout_value),
                ],
            )
            .await?;
        let Some(row) = rows.first() else {
            return Ok(false);
        };
        // `GET_LOCK` returns 1 (acquired), 0 (wait timeout), NULL (error). The
        // scalar may decode as integer, bool or string depending on the driver;
        // match all three for the acquired case.
        let acquired = match row.first() {
            Some(DbValue::I64(1)) | Some(DbValue::I32(1)) | Some(DbValue::Bool(true)) => true,
            Some(DbValue::String(s)) => s == "1",
            _ => false,
        };
        Ok(acquired)
    }

    async fn release_migration_lock(&mut self, name: &str) -> EFResult<()> {
        let rows = self
            .query(
                "SELECT RELEASE_LOCK(?)",
                &[DbValue::String(name.to_string())],
            )
            .await?;
        // RELEASE_LOCK returns 1 (released), 0 (not held by this connection)
        // or NULL (lock does not exist). A 0/NULL means this connection no
        // longer owns the lock it is supposed to release — surface it so the
        // engine discards the connection instead of assuming a clean release.
        let released = match rows.first().and_then(|row| row.first()) {
            Some(DbValue::I64(1)) | Some(DbValue::I32(1)) | Some(DbValue::Bool(true)) => true,
            Some(DbValue::String(s)) => s == "1",
            _ => false,
        };
        if released {
            Ok(())
        } else {
            Err(EFError::connection(format!(
                "RELEASE_LOCK('{name}') did not release a lock held by this connection"
            )))
        }
    }
}

#[async_trait]
impl IAsyncConnection for MySqlConnection {
    async fn execute(&mut self, sql: &str, params: &[DbValue]) -> EFResult<u64> {
        let _guard = rust_ef::observability::QueryGuard::with_metrics(
            sql,
            self.threshold(),
            self.metrics.as_ref(),
        );
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| EFError::connection("Connection already closed".to_string()))?;
        let result = crate::type_conversion::build_mysql_query(sql, params)
            .execute(&mut **conn)
            .await
            .map_err(|e| map_sqlx_error(e, "Execution error", sql))?;
        Ok(result.rows_affected())
    }

    async fn query(&mut self, sql: &str, params: &[DbValue]) -> EFResult<Vec<Vec<DbValue>>> {
        let _guard = rust_ef::observability::QueryGuard::with_metrics(
            sql,
            self.threshold(),
            self.metrics.as_ref(),
        );
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| EFError::connection("Connection already closed".to_string()))?;
        let rows = crate::type_conversion::build_mysql_query(sql, params)
            .fetch_all(&mut **conn)
            .await
            .map_err(|e| map_sqlx_error(e, "Query error", sql))?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let result = rows
            .iter()
            .map(|row| {
                row.columns()
                    .iter()
                    .enumerate()
                    .map(|(i, _)| crate::row_conversion::cell_to_db_value(row, i))
                    .collect()
            })
            .collect();

        Ok(result)
    }

    async fn begin_transaction(&mut self) -> EFResult<()> {
        self.execute_raw("START TRANSACTION").await.map(|_| ())
    }

    async fn begin_transaction_with(&mut self, level: IsolationLevel) -> EFResult<()> {
        // MySQL only accepts SET TRANSACTION before the transaction starts.
        let sql = format!("SET TRANSACTION ISOLATION LEVEL {}", isolation_sql(level));
        self.execute_raw(&sql).await?;
        self.begin_transaction().await
    }

    async fn commit_transaction(&mut self) -> EFResult<()> {
        self.execute_raw("COMMIT").await.map(|_| ())
    }

    async fn rollback_transaction(&mut self) -> EFResult<()> {
        self.execute_raw("ROLLBACK").await.map(|_| ())
    }

    async fn create_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute_raw(&format!("SAVEPOINT {}", name))
            .await
            .map(|_| ())
    }

    async fn release_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute_raw(&format!("RELEASE SAVEPOINT {}", name))
            .await
            .map(|_| ())
    }

    async fn rollback_to_savepoint(&mut self, name: &str) -> EFResult<()> {
        self.execute_raw(&format!("ROLLBACK TO SAVEPOINT {}", name))
            .await
            .map(|_| ())
    }

    async fn set_transaction_isolation(&mut self, level: IsolationLevel) -> EFResult<()> {
        // Legacy post-BEGIN API: keep the historical SQL. MySQL only applies
        // it reliably before START TRANSACTION; use `begin_transaction_with`
        // for the portable entry point.
        let sql = format!("SET TRANSACTION ISOLATION LEVEL {}", isolation_sql(level));
        self.execute_raw(&sql).await.map(|_| ())
    }

    #[cfg(feature = "tracing")]
    fn set_slow_query_threshold(&mut self, threshold: std::time::Duration) {
        self.slow_query_threshold = Some(threshold);
    }

    fn as_migration_lock(&mut self) -> Option<&mut dyn IMigrationLock> {
        Some(self)
    }

    async fn execute_ddl(&mut self, sql: &str) -> EFResult<u64> {
        // MySQL's prepared-statement protocol rejects DDL (error 1295); run it
        // through the text protocol on this same locked connection.
        self.execute_raw(sql).await
    }

    fn discard(self: Box<Self>) {
        let this = *self;
        if let Some(conn) = this.conn {
            // Detach from the pool; dropping the underlying connection closes
            // it, and MySQL rolls back any open transaction on disconnect.
            let _ = conn.detach();
        }
    }
}
