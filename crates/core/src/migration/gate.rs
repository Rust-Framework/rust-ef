//! Startup migration readiness gate (E-04).
//!
//! A service should not report ready until its schema is at least at the
//! expected migration level and (optionally) the live schema matches the model.
//! This module evaluates that state against the database without taking over the
//! HTTP/health layer: rust-ef stays Web-agnostic and exposes a plain readiness
//! report plus a port trait a Web adapter maps to its readiness probe.
//!
//! Semantics:
//! - **Live traffic is unaffected.** The gate only evaluates readiness; it
//!   never applies migrations, blocks startup, or alters the schema. A failed
//!   gate makes the readiness probe return not-ready while the liveness probe
//!   stays green.
//! - **Drift is read-only.** When the model snapshot is supplied, the live
//!   schema is introspected and diffed against it; a drift that is not allowed
//!   fails the gate. The gate never auto-applies a runtime diff.
//! - **Defaults are safe.** An unset minimum version means no version check;
//!   drift is disallowed by default unless [`MigrationGateConfig::allow_drift`]
//!   is set.

use super::engine::MigrationEngine;
use super::types::{Migration, ModelSnapshot};
use crate::error::{EFError, EFResult};
use crate::provider::IDatabaseProvider;

/// Configuration for the startup migration readiness gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationGateConfig {
    /// Minimum required migration id (or product version) that must be recorded
    /// in the history table. `None` skips the version check.
    pub min_version: Option<String>,
    /// Whether drift between the model snapshot and the live schema is allowed.
    /// When `false` (default), any drift fails the gate.
    pub allow_drift: bool,
}

impl MigrationGateConfig {
    /// Sets the minimum required migration id / version.
    pub fn with_min_version(mut self, version: impl Into<String>) -> Self {
        self.min_version = Some(version.into());
        self
    }

    /// Allows model/live drift (read-only; does not apply a diff).
    pub fn allow_drift(mut self, allow: bool) -> Self {
        self.allow_drift = allow;
        self
    }
}

/// Readiness outcome produced by [`MigrationGate::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationGateReport {
    /// `true` when the gate passes: minimum version applied and no disallowed
    /// drift.
    pub ready: bool,
    /// Human-readable reasons the gate failed (empty when ready).
    pub reasons: Vec<String>,
    /// Migration ids recorded in the history table at evaluation time.
    pub applied: Vec<String>,
    /// Drift descriptions between the model snapshot and the live schema.
    pub drift: Vec<String>,
}

impl MigrationGateReport {
    /// Convenience: whether the gate is ready for the readiness probe.
    pub fn is_ready(&self) -> bool {
        self.ready
    }
}

/// Readiness evaluation port.
///
/// A Web adapter (e.g. a rust-webx `IReadinessContributor`) implements this
/// port by delegating to a [`MigrationGate`]; rust-ef itself has no dependency
/// on the Web framework.
#[async_trait::async_trait]
pub trait IReadinessProbe: Send + Sync {
    /// Returns `Ok(true)` when the service is ready to receive traffic.
    async fn is_ready(&self) -> EFResult<bool>;
}

/// Evaluates migration-level readiness against a database provider.
#[derive(Debug, Clone, Default)]
pub struct MigrationGate {
    config: MigrationGateConfig,
}

impl MigrationGate {
    /// Creates a gate with the given configuration.
    pub fn new(config: MigrationGateConfig) -> Self {
        Self { config }
    }

    /// Returns the gate configuration.
    pub fn config(&self) -> &MigrationGateConfig {
        &self.config
    }

    /// Evaluates the gate against the provider.
    ///
    /// - `migrations` is the local migration set used to resolve version state;
    ///   the history table itself is read from the database.
    /// - `snapshot`, when supplied, enables the model/live drift check.
    pub async fn evaluate(
        &self,
        provider: &dyn IDatabaseProvider,
        migrations: &[Migration],
        snapshot: Option<&ModelSnapshot>,
    ) -> EFResult<MigrationGateReport> {
        let engine = MigrationEngine::new(provider.migration_dialect());
        let applied = engine.get_applied_migrations(provider).await?;
        let applied_ids: Vec<String> = applied.iter().map(|e| e.migration_id.clone()).collect();

        let mut reasons = Vec::new();

        // Minimum-version check: the required migration (or product version)
        // must be recorded in the history table. A dotted product version is
        // compared with semver-like `>=` semantics; any other value keeps the
        // legacy exact match against the migration id / product version.
        if let Some(min_version) = &self.config.min_version {
            let satisfied = applied.iter().any(|entry| {
                super::version::min_version_satisfied(
                    &entry.migration_id,
                    &entry.product_version,
                    min_version,
                )
            });
            if !satisfied {
                reasons.push(format!(
                    "minimum migration '{min_version}' is not applied; applied: {}",
                    applied_ids.join(", ")
                ));
            }
        }

        // Drift check: compare the model snapshot against the introspected live
        // schema. Read-only; a disallowed drift fails the gate.
        let mut drift: Vec<String> = Vec::new();
        if let Some(model) = snapshot {
            let live = provider.introspect().await?;
            let diff = engine.diff(model, &live);
            if diff.has_drift() {
                drift = diff
                    .warnings
                    .iter()
                    .map(|warning| {
                        format!(
                            "[{}:{}] {}",
                            warning.severity.as_str(),
                            warning.kind.as_str(),
                            warning.message
                        )
                    })
                    .collect();
                if diff.statements.is_empty() {
                    // Warnings only: keep the statement count out of the reason
                    // but still record the drift summary.
                } else {
                    drift.push(format!(
                        "{} pending schema statement(s)",
                        diff.statements.len()
                    ));
                }
                if !self.config.allow_drift {
                    reasons.push(format!(
                        "schema drift detected and drift is not allowed: {}",
                        drift.join("; ")
                    ));
                }
            }
        }

        // `migrations` is kept in the signature for future version-range
        // resolution; the current check matches ids / product versions directly.
        let _ = migrations;

        let ready = reasons.is_empty();
        Ok(MigrationGateReport {
            ready,
            reasons,
            applied: applied_ids,
            drift,
        })
    }
}

#[async_trait::async_trait]
impl IReadinessProbe for MigrationGate {
    async fn is_ready(&self) -> EFResult<bool> {
        // The Web adapter supplies the provider/migration set/snapshot through
        // its own construction; this default delegation cannot reach them. Use
        // [`MigrationGate::evaluate`] directly in the adapter, or implement the
        // port on a small adapter struct that holds the gate + provider.
        Err(EFError::configuration(
            "MigrationGate::is_ready requires a provider-bound adapter; call evaluate() instead",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::MigrationDialect;
    use crate::provider::{DbValue, IAsyncConnection, ISqlGenerator};
    use crate::schema::DbTable;

    struct FakeConn;

    #[async_trait::async_trait]
    impl IAsyncConnection for FakeConn {
        async fn execute(&mut self, _sql: &str, _params: &[DbValue]) -> EFResult<u64> {
            Ok(0)
        }
        async fn query(&mut self, _sql: &str, _params: &[DbValue]) -> EFResult<Vec<Vec<DbValue>>> {
            Ok(Vec::new())
        }
        async fn begin_transaction(&mut self) -> EFResult<()> {
            Ok(())
        }
        async fn commit_transaction(&mut self) -> EFResult<()> {
            Ok(())
        }
        async fn rollback_transaction(&mut self) -> EFResult<()> {
            Ok(())
        }
        async fn create_savepoint(&mut self, _name: &str) -> EFResult<()> {
            Ok(())
        }
        async fn release_savepoint(&mut self, _name: &str) -> EFResult<()> {
            Ok(())
        }
        async fn rollback_to_savepoint(&mut self, _name: &str) -> EFResult<()> {
            Ok(())
        }
        async fn set_transaction_isolation(
            &mut self,
            _level: crate::provider::IsolationLevel,
        ) -> EFResult<()> {
            Ok(())
        }
        fn discard(self: Box<Self>) {}
    }

    struct FakeGenerator;
    impl ISqlGenerator for FakeGenerator {
        fn insert(&self, _t: &str, _c: &[&str], _r: bool) -> String {
            String::new()
        }
        fn update(&self, _t: &str, _s: &[&str], _w: &str) -> String {
            String::new()
        }
        fn delete(&self, _t: &str, _w: &str) -> String {
            String::new()
        }
        fn create_table(&self, _t: &str, _c: &[(String, String)]) -> String {
            String::new()
        }
        fn drop_table(&self, _t: &str) -> String {
            String::new()
        }
        fn pagination(&self, _s: Option<usize>, _t: Option<usize>) -> String {
            String::new()
        }
        fn parameter_placeholder(&self, _i: usize) -> String {
            "?".into()
        }
        fn auto_increment_syntax(&self) -> &'static str {
            ""
        }
    }

    struct FakeProvider;

    #[async_trait::async_trait]
    impl IDatabaseProvider for FakeProvider {
        fn sql_generator(&self) -> &'static dyn ISqlGenerator {
            &FakeGenerator
        }
        async fn get_connection(&self) -> EFResult<Box<dyn IAsyncConnection>> {
            Ok(Box::new(FakeConn))
        }
        async fn execute_migration_command(&self, _sql: &str) -> EFResult<()> {
            Ok(())
        }
        fn name(&self) -> &str {
            "fake"
        }
        fn migration_dialect(&self) -> MigrationDialect {
            MigrationDialect::Sqlite
        }
        async fn introspect(&self) -> EFResult<Vec<DbTable>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn default_config_skips_version_check_and_disallows_drift() {
        let config = MigrationGateConfig::default();
        assert!(config.min_version.is_none());
        assert!(!config.allow_drift);
    }

    #[test]
    fn report_reflects_ready_state() {
        let ok = MigrationGateReport {
            ready: true,
            ..Default::default()
        };
        assert!(ok.is_ready());
        let bad = MigrationGateReport {
            ready: false,
            reasons: vec!["pending migration".to_string()],
            ..Default::default()
        };
        assert!(!bad.is_ready());
        assert_eq!(bad.reasons.len(), 1);
    }

    #[test]
    fn config_builder_sets_fields() {
        let config = MigrationGateConfig::default()
            .with_min_version("2026-12-01")
            .allow_drift(true);
        assert_eq!(config.min_version.as_deref(), Some("2026-12-01"));
        assert!(config.allow_drift);
    }

    #[tokio::test]
    async fn empty_history_fails_min_version_check() {
        let gate = MigrationGate::new(MigrationGateConfig::default().with_min_version("m001"));
        let report = gate
            .evaluate(&FakeProvider, &[], None)
            .await
            .expect("evaluate should not fail on an empty sqlite history");
        assert!(!report.ready);
        assert!(report.reasons[0].contains("minimum migration 'm001'"));
    }

    #[tokio::test]
    async fn no_snapshot_means_no_drift_reason() {
        let gate = MigrationGate::new(MigrationGateConfig::default());
        let report = gate
            .evaluate(&FakeProvider, &[], None)
            .await
            .expect("evaluate should succeed");
        assert!(report.ready);
        assert!(report.drift.is_empty());
    }
}
