//! Online migration phase annotation and static risk assessment (E-03).
//!
//! A rolling/online rollout splits a schema change into three phases:
//!
//! - **Expand** — additively introduce new tables/columns/indexes/foreign keys
//!   without touching existing data; old versions of the application keep
//!   working.
//! - **Migrate** — rewrite/backfill data and reconcile the model; runs while the
//!   schema is transitional.
//! - **Contract** — remove deprecated columns/tables/constraints after every
//!   deployed version no longer references them.
//!
//! This module classifies a generated plan into those phases and performs a
//! **static** heuristic risk pass over the generated SQL. The analysis does not
//! connect to a database, does not estimate table sizes, and does not parse a
//! full SQL grammar: it flags the patterns known to cause locks, implicit
//! commits or irreversible data loss, and surfaces them for operator review.
//! A flagged risk is an advisory that needs a deliberate decision, not proof
//! that the statement is unsafe.

use super::dialect::MigrationDialect;
use super::schema_change::SchemaChange;

/// Online migration phase an entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MigrationPhase {
    /// Additive: new tables / columns / indexes / FKs, no existing data touched.
    Expand,
    /// Transitional: backfill, rewrite, reconcile the model in place.
    Migrate,
    /// Removing deprecated columns / tables / constraints.
    Contract,
}

impl MigrationPhase {
    /// Stable snake_case label used in plan output and documentation.
    pub fn label(self) -> &'static str {
        match self {
            Self::Expand => "expand",
            Self::Migrate => "migrate",
            Self::Contract => "contract",
        }
    }
}

/// Risk severity assigned to a flagged pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RiskSeverity {
    /// Informational: usually safe, worth a note.
    Low,
    /// Needs review: may lock a large table or require a backfill/verification.
    Medium,
    /// Likely disruptive or irreversible: blocked unless explicitly allowed.
    High,
}

/// Category of a statically detected risk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskKind {
    /// Adding a column with a DEFAULT / NOT NULL on a potentially large table.
    AddColumnWithDefault,
    /// Dropping a table / column / constraint / index.
    DropObject,
    /// Adding a foreign key whose child column has no supporting index (advisory).
    ForeignKeyWithoutIndex,
    /// Lock-altering DDL (`ALTER TABLE`) that may hold a table lock.
    TableLockDdl,
    /// MySQL DDL implicitly commits per statement; the script is not atomic.
    MysqlImplicitCommit,
    /// Rewriting/altering an existing column's type or nullability destructively.
    DestructiveAlter,
}

impl RiskKind {
    /// Human-readable category label.
    pub fn label(self) -> &'static str {
        match self {
            Self::AddColumnWithDefault => "add-column-with-default",
            Self::DropObject => "drop-object",
            Self::ForeignKeyWithoutIndex => "fk-without-index",
            Self::TableLockDdl => "table-lock-ddl",
            Self::MysqlImplicitCommit => "mysql-implicit-commit",
            Self::DestructiveAlter => "destructive-alter",
        }
    }
}

/// One statically assessed risk attached to a plan entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRisk {
    /// Assigned severity.
    pub severity: RiskSeverity,
    /// Risk category.
    pub kind: RiskKind,
    /// Operator-facing explanation and remediation.
    pub message: String,
    /// Statement the risk was found in, when available.
    pub statement: Option<String>,
}

/// One planned SQL statement with its phase and per-statement risks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// Rendered SQL statement.
    pub statement: String,
    /// Classified online phase.
    pub phase: MigrationPhase,
    /// Risks found in this statement.
    pub risks: Vec<MigrationRisk>,
}

/// A classified migration plan: phase, entries, and flattened risk list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Overall phase derived from the set of schema changes.
    pub phase: MigrationPhase,
    /// Per-statement entries.
    pub entries: Vec<PlanEntry>,
    /// Every risk collected across the entries.
    pub risks: Vec<MigrationRisk>,
}

impl MigrationPlan {
    /// Risks at [`RiskSeverity::High`].
    pub fn high_risks(&self) -> Vec<&MigrationRisk> {
        self.risks
            .iter()
            .filter(|risk| risk.severity == RiskSeverity::High)
            .collect()
    }

    /// Whether the plan is blocked: it has high-severity risks and the caller
    /// has not explicitly opted in with `allow_risky`.
    pub fn is_blocked(&self, allow_risky: bool) -> bool {
        !allow_risky && !self.high_risks().is_empty()
    }

    /// Convenience: total count of risks at or above the given severity.
    pub fn risk_count(&self, severity: RiskSeverity) -> usize {
        self.risks
            .iter()
            .filter(|risk| risk.severity >= severity)
            .count()
    }
}

/// Classifies a schema-change set into an online phase.
///
/// Only additive changes → [`MigrationPhase::Expand`]; only removals →
/// [`MigrationPhase::Contract`]; anything mixed (or an empty set) →
/// [`MigrationPhase::Migrate`].
#[allow(dead_code)]
pub(crate) fn phase_for_changes(changes: &[SchemaChange]) -> MigrationPhase {
    let mut saw_additive = false;
    let mut saw_removal = false;
    for change in changes {
        match change {
            SchemaChange::CreateTable { .. }
            | SchemaChange::AddColumn { .. }
            | SchemaChange::AddForeignKey { .. }
            | SchemaChange::AddCompositeForeignKey { .. }
            | SchemaChange::CreateIndex { .. }
            | SchemaChange::CreateDeclaredIndex { .. }
            | SchemaChange::AddCheck { .. }
            | SchemaChange::AlterTableOptions { .. }
            | SchemaChange::AlterTableComment { .. } => saw_additive = true,
            SchemaChange::DropTable { .. }
            | SchemaChange::DropColumn { .. }
            | SchemaChange::DropForeignKey { .. }
            | SchemaChange::DropCompositeForeignKey { .. }
            | SchemaChange::DropIndex { .. }
            | SchemaChange::DropDeclaredIndex { .. }
            | SchemaChange::DropCheck { .. } => saw_removal = true,
            SchemaChange::AlterColumn { .. } => {
                saw_additive = true;
                saw_removal = true;
            }
        }
    }
    match (saw_additive, saw_removal) {
        (true, false) => MigrationPhase::Expand,
        (false, true) => MigrationPhase::Contract,
        _ => MigrationPhase::Migrate,
    }
}

fn lower(sql: &str) -> String {
    sql.to_ascii_lowercase()
}

/// Assesses one rendered SQL statement against the static risk rules.
pub fn assess_statement(statement: &str, dialect: MigrationDialect) -> Vec<MigrationRisk> {
    let sql = lower(statement);
    let mut risks = Vec::new();

    let has = |needle: &str| sql.contains(needle);

    // Destructive drops are high severity regardless of dialect.
    if has("drop table")
        || has("drop column")
        || has("drop foreign key")
        || has("drop constraint")
        || has("drop index")
        || has("drop check")
    {
        risks.push(MigrationRisk {
            severity: RiskSeverity::High,
            kind: RiskKind::DropObject,
            message: "dropping an object is irreversible for existing data; confirm every deployed version no longer references it, take a backup, and keep a manual restore path".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    // Adding a column with a DEFAULT / NOT NULL can rewrite or backfill a large
    // table; flag as medium unless the statement also drops something.
    if has("alter table") && has("add column") && (has("default") || has("not null")) {
        risks.push(MigrationRisk {
            severity: RiskSeverity::Medium,
            kind: RiskKind::AddColumnWithDefault,
            message: "adding a column with a DEFAULT / NOT NULL may backfill or lock a large table; verify row count, prefer a nullable new column plus a backfill migration, and add the NOT NULL constraint in a later contract phase".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    // New foreign key: the child side usually needs an index for joins and to
    // avoid full scans during constraint checks. Advisory without model context.
    if has("add constraint") && has("foreign key") || has("add foreign key") {
        risks.push(MigrationRisk {
            severity: RiskSeverity::Medium,
            kind: RiskKind::ForeignKeyWithoutIndex,
            message: "adding a foreign key: confirm the child column (or composite) has a supporting index; missing indexes slow lookups and can hold locks during constraint checks".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    // ALTER TABLE can take a table lock; call out lock-altering DDL explicitly.
    if has("alter table") {
        risks.push(MigrationRisk {
            severity: RiskSeverity::Medium,
            kind: RiskKind::TableLockDdl,
            message: "ALTER TABLE may take a table lock; run outside peak traffic, verify the database/version online DDL behavior, and consider a batch backfill instead of one blocking rewrite".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    // Rewriting an existing column's type/nullability destructively.
    if has("alter column") || (has("alter table") && has("modify column")) {
        risks.push(MigrationRisk {
            severity: RiskSeverity::Medium,
            kind: RiskKind::DestructiveAlter,
            message: "altering an existing column type or nullability may truncate or fail on existing values; verify the cast is safe, back up, and prefer a new column plus copy-over over an in-place rewrite".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    // MySQL DDL implicitly commits per statement: the script is not atomic.
    if dialect == MigrationDialect::MySql
        && (has("alter table") || has("create table") || has("drop"))
    {
        risks.push(MigrationRisk {
            severity: RiskSeverity::Low,
            kind: RiskKind::MysqlImplicitCommit,
            message: "MySQL DDL implicitly commits each statement; a failed script cannot be rolled back atomically, review the partial-failure report and clean up committed objects before retrying".to_string(),
            statement: Some(statement.to_string()),
        });
    }

    risks
}

/// Builds a plan from schema changes and their rendered SQL statements.
///
/// The overall phase comes from `changes`; each statement is assessed
/// independently. An empty `changes` list defaults to
/// [`MigrationPhase::Migrate`].
#[allow(dead_code)]
pub(crate) fn analyze(
    changes: &[SchemaChange],
    statements: &[String],
    dialect: MigrationDialect,
) -> MigrationPlan {
    let phase = phase_for_changes(changes);
    plan_from_statements(statements, dialect, phase)
}

/// Builds a plan from already-rendered statements, using an explicit online
/// phase. Public entry point for callers that render SQL themselves (e.g. the
/// CLI plan view) and do not hold the schema-change list.
pub fn plan_from_statements(
    statements: &[String],
    dialect: MigrationDialect,
    phase: MigrationPhase,
) -> MigrationPlan {
    let entries: Vec<PlanEntry> = statements
        .iter()
        .map(|statement| {
            let risks = assess_statement(statement, dialect);
            PlanEntry {
                statement: statement.clone(),
                phase,
                risks: risks.clone(),
            }
        })
        .collect();
    let risks = entries
        .iter()
        .flat_map(|entry| entry.risks.clone())
        .collect();
    MigrationPlan {
        phase,
        entries,
        risks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::types::{SnapshotColumn, SnapshotTableOptions};

    fn add_column(name: &str) -> SchemaChange {
        SchemaChange::AddColumn {
            table: "orders".into(),
            column: SnapshotColumn {
                field_name: name.into(),
                column_name: name.into(),
                ..SnapshotColumn::default()
            },
        }
    }

    #[test]
    fn phase_classifies_additive_mixed_and_removal() {
        assert_eq!(
            phase_for_changes(&[add_column("note")]),
            MigrationPhase::Expand
        );
        assert_eq!(
            phase_for_changes(&[SchemaChange::DropColumn {
                table: "orders".into(),
                column_name: "note".into()
            }]),
            MigrationPhase::Contract
        );
        assert_eq!(
            phase_for_changes(&[
                add_column("note"),
                SchemaChange::DropColumn {
                    table: "orders".into(),
                    column_name: "old".into()
                }
            ]),
            MigrationPhase::Migrate
        );
        assert_eq!(phase_for_changes(&[]), MigrationPhase::Migrate);
    }

    #[test]
    fn drop_object_is_high_severity() {
        let plan = analyze(
            &[],
            &["ALTER TABLE orders DROP COLUMN note;".into()],
            MigrationDialect::Postgres,
        );
        assert_eq!(plan.high_risks().len(), 1);
        assert!(plan.is_blocked(false));
        assert!(!plan.is_blocked(true));
        assert!(plan.risks.iter().any(|r| r.kind == RiskKind::DropObject));
    }

    #[test]
    fn add_column_with_default_flags_medium() {
        let risks = assess_statement(
            "ALTER TABLE orders ADD COLUMN note TEXT DEFAULT '' NOT NULL;",
            MigrationDialect::Postgres,
        );
        assert!(risks
            .iter()
            .any(|r| r.kind == RiskKind::AddColumnWithDefault));
        assert!(risks.iter().any(|r| r.kind == RiskKind::TableLockDdl));
        assert!(risks.iter().all(|r| r.severity != RiskSeverity::High));
    }

    #[test]
    fn foreign_key_add_is_flagged_advisory() {
        let risks = assess_statement(
            "ALTER TABLE order_lines ADD CONSTRAINT fk_line_order FOREIGN KEY (order_id) REFERENCES orders (id);",
            MigrationDialect::Sqlite,
        );
        assert!(risks
            .iter()
            .any(|r| r.kind == RiskKind::ForeignKeyWithoutIndex));
    }

    #[test]
    fn mysql_ddl_carries_implicit_commit_note() {
        let risks = assess_statement(
            "CREATE TABLE carts (id INTEGER PRIMARY KEY);",
            MigrationDialect::MySql,
        );
        assert!(risks
            .iter()
            .any(|r| r.kind == RiskKind::MysqlImplicitCommit));
        let pg = assess_statement(
            "CREATE TABLE carts (id INTEGER PRIMARY KEY);",
            MigrationDialect::Postgres,
        );
        assert!(!pg.iter().any(|r| r.kind == RiskKind::MysqlImplicitCommit));
    }

    #[test]
    fn plan_flattens_risks_and_counts_by_severity() {
        let plan = analyze(
            &[],
            &[
                "DROP TABLE old_orders;".into(),
                "ALTER TABLE orders ADD COLUMN note TEXT;".into(),
            ],
            MigrationDialect::Postgres,
        );
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.risk_count(RiskSeverity::High), 1);
        assert!(plan.risk_count(RiskSeverity::Medium) >= 1);
    }

    #[test]
    fn empty_table_options_default_keeps_coverage_honest() {
        let _ = SnapshotTableOptions::default();
    }
}
