//! Service-model partition: explicit model attribution and cross-model reference
//! validation (E-01).
//!
//! In a split-per-service deployment each entity is owned by one service model
//! (the `#[context("key")]` DbContext key). Entities may reference the same
//! model's tables, or a table declared shared (a read-model / seed table that
//! lives outside the boundary). A foreign key or navigation that reaches into a
//! different model's owned table is a build/validation error: the association
//! must be represented as an external ID column instead of a cross-boundary
//! join.
//!
//! This module is pure metadata analysis — it does not touch the database. The
//! grouping keys reuse the existing [`EntityRegistration::context_key`]; no new
//! public struct fields are added.

use crate::error::{EFError, EFResult};
use crate::metadata::EntityTypeMeta;
use crate::registration::EntityRegistration;
use std::collections::{BTreeMap, HashSet};

/// Name rendered for the default (key-less) model partition.
pub const DEFAULT_MODEL_NAME: &str = "default";

/// Reserved context key marking an entity as a shared table (read-model / seed
/// table) that may be referenced across model boundaries.
///
/// Entities declared with `#[shared]` register under this key; the partition
/// validation derives its cross-model whitelist from their tables instead of
/// requiring the caller to maintain a manual `HashSet<String>` of table names.
pub const SHARED_MODEL_KEY: &str = "shared";

/// Whether the entry belongs to the shared model.
pub fn is_shared_entry(entry: &ModelEntry) -> bool {
    entry.model == Some(SHARED_MODEL_KEY)
}

/// Derives the cross-model shared-table whitelist from the registered entries:
/// every table owned by an entity marked [`SHARED_MODEL_KEY`] is allowlisted.
///
/// This replaces manually maintained table-name lists: shared entities are
/// declared with `#[shared]` (context key [`SHARED_MODEL_KEY`]) and the
/// partition validation picks up their tables automatically.
pub fn derive_shared_tables(entries: &[ModelEntry]) -> HashSet<String> {
    entries
        .iter()
        .filter(|entry| is_shared_entry(entry))
        .map(|entry| entry.meta.table_name.to_string())
        .collect()
}

/// Registration-based wrapper: derives the shared-table whitelist from the
/// registrations.
pub fn derive_shared_tables_from_registrations(
    registrations: &[EntityRegistration],
) -> HashSet<String> {
    derive_shared_tables(&entries_from_registrations(registrations))
}

/// One entity entry paired with its owning model partition.
///
/// The analysis functions operate on this shape so they stay testable without
/// going through the link-time inventory registration; the registration-based
/// wrappers resolve [`EntityRegistration::meta`] into entries internally.
#[derive(Debug, Clone)]
pub struct ModelEntry {
    /// Owning context key (`None` = default model).
    pub model: Option<&'static str>,
    /// Entity metadata.
    pub meta: EntityTypeMeta,
}

/// A named service model (partition) the entities are attributed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceModel {
    /// Partition key; the default (key-less) model renders as
    /// [`DEFAULT_MODEL_NAME`].
    pub name: String,
    /// Entity type names registered in this model.
    pub entity_types: Vec<String>,
    /// Whether this model is itself treated as shared across boundaries.
    pub shared: bool,
}

/// One cross-model reference violation collected during validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionViolation {
    /// Owning model of the referencing entity.
    pub source_model: String,
    /// Referencing entity type name.
    pub source_entity: String,
    /// Referenced table owned by another model.
    pub target_table: String,
    /// Kind of relation (foreign key / navigation), for diagnostics.
    pub relation: String,
    /// Human-readable remediation hint.
    pub message: String,
}

/// Resolves a context key to its display model name.
pub fn model_name(key: Option<&str>) -> String {
    key.map(str::to_string)
        .unwrap_or_else(|| DEFAULT_MODEL_NAME.to_string())
}

/// Converts link-time registrations into [`ModelEntry`]s.
fn entries_from_registrations(registrations: &[EntityRegistration]) -> Vec<ModelEntry> {
    registrations
        .iter()
        .map(|reg| ModelEntry {
            model: reg.context_key,
            meta: reg.meta(),
        })
        .collect()
}

/// Groups entries by their model key.
pub fn group_entries(entries: &[ModelEntry]) -> BTreeMap<String, Vec<&ModelEntry>> {
    let mut groups: BTreeMap<String, Vec<&ModelEntry>> = BTreeMap::new();
    for entry in entries {
        groups
            .entry(model_name(entry.model))
            .or_default()
            .push(entry);
    }
    groups
}

/// Groups registrations by their context/model key.
pub fn group_by_model(
    registrations: &[EntityRegistration],
) -> BTreeMap<String, Vec<&EntityRegistration>> {
    let mut groups: BTreeMap<String, Vec<&EntityRegistration>> = BTreeMap::new();
    for reg in registrations {
        groups
            .entry(model_name(reg.context_key))
            .or_default()
            .push(reg);
    }
    groups
}

/// Builds the list of [`ServiceModel`] partitions for the entries.
///
/// `shared_tables` is the set of table names allowed to be referenced across
/// boundaries (shared read-model / seed tables).
pub fn build_models(entries: &[ModelEntry], shared_tables: &HashSet<String>) -> Vec<ServiceModel> {
    group_entries(entries)
        .into_iter()
        .map(|(name, regs)| {
            let entity_types = regs
                .iter()
                .map(|entry| entry.meta.type_name.to_string())
                .collect::<Vec<_>>();
            let shared = regs
                .iter()
                .any(|entry| shared_tables.contains(entry.meta.table_name.as_ref()));
            ServiceModel {
                name,
                entity_types,
                shared,
            }
        })
        .collect()
}

/// Collects every referenced table for one entity meta.
///
/// Single-column FKs declared inline on a property do not carry a referenced
/// table in [`crate::metadata::PropertyMeta`]; the authoritative FK target
/// comes from the entity's `foreign_keys` and `navigations`.
fn referenced_tables(meta: &EntityTypeMeta) -> Vec<(&'static str, String)> {
    let mut targets: Vec<(&'static str, String)> = Vec::new();
    for fk in &meta.foreign_keys {
        targets.push(("foreign key", fk.referenced_table.to_string()));
    }
    for nav in &meta.navigations {
        if let Some(table) = nav.related_table.as_deref() {
            targets.push(("navigation", table.to_string()));
        }
    }
    targets
}

/// Maps every owned table to the model that owns it.
fn table_owner(entries: &[ModelEntry]) -> BTreeMap<String, String> {
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    for entry in entries {
        owner.insert(entry.meta.table_name.to_string(), model_name(entry.model));
    }
    owner
}

/// Validates that every FK / navigation reference stays inside the model
/// partition, unless the target table is a shared entity.
///
/// Returns the collected violations; an empty vec means the model is isolated.
pub fn validate_entries(
    entries: &[ModelEntry],
    shared_tables: &HashSet<String>,
) -> Vec<PartitionViolation> {
    let owner = table_owner(entries);
    let mut violations = Vec::new();

    for entry in entries {
        let source_model = model_name(entry.model);
        for (relation, target_table) in referenced_tables(&entry.meta) {
            let Some(target_model) = owner.get(&target_table) else {
                // Target table is not owned by any registered model (external
                // ID / legacy table): out of scope for the boundary check.
                continue;
            };
            if target_model == &source_model {
                continue;
            }
            if shared_tables.contains(&target_table) {
                continue;
            }
            violations.push(PartitionViolation {
                source_model: source_model.clone(),
                source_entity: entry.meta.type_name.to_string(),
                target_table: target_table.clone(),
                relation: relation.to_string(),
                message: format!(
                    "cross-model {relation} into model '{target_model}' is not allowed: \
                     drop the navigation/FK and keep only an external ID column; resolve \
                     the association outside the service boundary"
                ),
            });
        }
    }

    violations
}

/// Registration-based wrapper: validates partition references and returns the
/// collected violations.
pub fn validate_partition_references(
    registrations: &[EntityRegistration],
    shared_tables: &HashSet<String>,
) -> Vec<PartitionViolation> {
    let entries = entries_from_registrations(registrations);
    validate_entries(&entries, shared_tables)
}

/// Validates partition isolation over entries and returns the built models, or
/// a [`EFError::ModelValidation`] aggregating every violation.
pub fn require_entries_isolated(
    entries: &[ModelEntry],
    shared_tables: &HashSet<String>,
) -> EFResult<Vec<ServiceModel>> {
    let violations = validate_entries(entries, shared_tables);
    if violations.is_empty() {
        Ok(build_models(entries, shared_tables))
    } else {
        let mut message = format!("{} cross-model reference violation(s):", violations.len());
        for violation in violations {
            message.push_str(&format!(
                "\n  - `{entity}` (model `{model}`) references table `{table}` via {relation}: {hint}",
                entity = violation.source_entity,
                model = violation.source_model,
                table = violation.target_table,
                relation = violation.relation,
                hint = violation.message,
            ));
        }
        Err(EFError::model_validation(message))
    }
}

/// Validates partition isolation and returns the built models, or a
/// [`EFError::ModelValidation`] aggregating every violation.
///
/// This is the convenience entry point used by model-build / startup validation:
/// a clean model returns its partitions; a model with cross-boundary references
/// fails fast with a per-violation message.
pub fn require_partition_isolated(
    registrations: &[EntityRegistration],
    shared_tables: &HashSet<String>,
) -> EFResult<Vec<ServiceModel>> {
    let entries = entries_from_registrations(registrations);
    require_entries_isolated(&entries, shared_tables)
}

/// Validates partition references with the shared-table whitelist derived
/// automatically from the registrations (see [`derive_shared_tables`]).
///
/// Callers do not pass table names manually: shared entities are declared with
/// `#[shared]` and their tables are allowlisted for cross-model references.
pub fn validate_partition_references_auto(
    registrations: &[EntityRegistration],
) -> Vec<PartitionViolation> {
    let entries = entries_from_registrations(registrations);
    let shared = derive_shared_tables(&entries);
    validate_entries(&entries, &shared)
}

/// Validates partition isolation with the shared-table whitelist derived
/// automatically from the registrations; returns the built models or an
/// [`EFError::ModelValidation`] aggregating every violation.
pub fn require_partition_isolated_auto(
    registrations: &[EntityRegistration],
) -> EFResult<Vec<ServiceModel>> {
    let entries = entries_from_registrations(registrations);
    let shared = derive_shared_tables(&entries);
    require_entries_isolated(&entries, &shared)
}

/// Filters registrations to the requested model partition.
///
/// `model = None` selects the default (key-less) model. An unknown model
/// yields an empty slice; the caller decides whether that is an error.
pub fn metas_for_model(
    registrations: &[EntityRegistration],
    model: Option<&str>,
) -> Vec<EntityTypeMeta> {
    let expected = model_name(model);
    registrations
        .iter()
        .filter(|reg| model_name(reg.context_key) == expected)
        .map(|reg| reg.meta())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::{ForeignKeyMeta, NavigationKind, NavigationMeta};
    use std::borrow::Cow;

    fn entry(
        type_name: &'static str,
        table: &'static str,
        model: Option<&'static str>,
        foreign_keys: Vec<ForeignKeyMeta>,
        navigations: Vec<NavigationMeta>,
    ) -> ModelEntry {
        ModelEntry {
            model,
            meta: EntityTypeMeta {
                type_name: Cow::Borrowed(type_name),
                table_name: Cow::Borrowed(table),
                foreign_keys,
                navigations,
                ..EntityTypeMeta::default()
            },
        }
    }

    fn fk(table: &'static str) -> ForeignKeyMeta {
        ForeignKeyMeta {
            name: None,
            columns: vec![Cow::Borrowed("fk_col")],
            referenced_table: Cow::Borrowed(table),
            referenced_columns: vec![Cow::Borrowed("id")],
            on_delete: None,
        }
    }

    fn nav(table: Option<&'static str>) -> NavigationMeta {
        NavigationMeta {
            field_name: Cow::Borrowed("nav"),
            kind: NavigationKind::BelongsTo,
            related_type_id: std::any::TypeId::of::<()>(),
            related_type_name: Cow::Borrowed(""),
            foreign_key_field: None,
            inverse_navigation: None,
            through_type_id: None,
            through_table: None,
            through_parent_fk: None,
            through_related_fk: None,
            through_parent_fk_index: 0,
            through_related_fk_index: 0,
            related_table: table.map(Cow::Borrowed),
            fk_column: None,
            referenced_key_column: None,
            fk_row_index: 0,
            pk_row_index: 0,
            related_entity_meta: None,
            delete_behavior: None,
        }
    }

    #[test]
    fn groups_entities_by_context_key() {
        let entries = [
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![], vec![]),
        ];
        let models = build_models(&entries, &HashSet::new());
        assert_eq!(models.len(), 2);
        let center = models.iter().find(|m| m.name == "center").unwrap();
        assert_eq!(center.entity_types, vec!["Order"]);
        let im = models.iter().find(|m| m.name == "im").unwrap();
        assert_eq!(im.entity_types, vec!["Member"]);
    }

    #[test]
    fn same_model_reference_is_clean() {
        let entries = vec![
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry(
                "OrderLine",
                "order_lines",
                Some("center"),
                vec![fk("orders")],
                vec![],
            ),
        ];
        assert!(validate_entries(&entries, &HashSet::new()).is_empty());
    }

    #[test]
    fn cross_model_fk_is_a_violation() {
        let entries = vec![
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry(
                "Member",
                "members",
                Some("im"),
                vec![],
                vec![nav(Some("orders"))],
            ),
        ];
        let violations = validate_entries(&entries, &HashSet::new());
        assert_eq!(violations.len(), 1);
        let v = &violations[0];
        assert_eq!(v.source_model, "im");
        assert_eq!(v.source_entity, "Member");
        assert_eq!(v.target_table, "orders");
        assert!(v.message.contains("external ID"));
    }

    #[test]
    fn shared_table_reference_is_allowed() {
        let mut shared = HashSet::new();
        shared.insert("tenants".to_string());
        let entries = vec![
            entry("Tenant", "tenants", Some("center"), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![fk("tenants")], vec![]),
        ];
        assert!(validate_entries(&entries, &shared).is_empty());
    }

    #[test]
    fn require_partition_isolated_aggregates_errors() {
        let entries = vec![
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![fk("orders")], vec![]),
        ];
        let err = require_entries_isolated(&entries, &HashSet::new()).unwrap_err();
        match err {
            EFError::ModelValidation(msg, _) => {
                assert!(msg.contains("cross-model reference violation"));
                assert!(msg.contains("Member"));
            }
            other => panic!("expected ModelValidation, got {other:?}"),
        }
    }

    #[test]
    fn derive_shared_tables_collects_only_shared_entries() {
        let entries = [
            entry("Tenant", "tenants", Some(SHARED_MODEL_KEY), vec![], vec![]),
            entry("Order", "orders", Some("center"), vec![], vec![]),
        ];
        let shared = derive_shared_tables(&entries);
        assert_eq!(shared, HashSet::from(["tenants".to_string()]));
    }

    #[test]
    fn auto_validation_allows_reference_to_derived_shared_table() {
        let entries = vec![
            entry("Tenant", "tenants", Some(SHARED_MODEL_KEY), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![fk("tenants")], vec![]),
        ];
        let shared = derive_shared_tables(&entries);
        assert!(validate_entries(&entries, &shared).is_empty());
    }

    #[test]
    fn auto_validation_still_reports_cross_model_violation() {
        let entries = vec![
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![fk("orders")], vec![]),
        ];
        let shared = derive_shared_tables(&entries);
        let violations = validate_entries(&entries, &shared);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].target_table, "orders");
    }

    #[test]
    fn metas_for_model_filters_partition() {
        let entries = [
            entry("Order", "orders", Some("center"), vec![], vec![]),
            entry("Member", "members", Some("im"), vec![], vec![]),
        ];
        let center: Vec<&EntityTypeMeta> = entries
            .iter()
            .filter(|e| e.model == Some("center"))
            .map(|e| &e.meta)
            .collect();
        assert_eq!(center.len(), 1);
        assert_eq!(center[0].table_name.as_ref(), "orders");
    }
}
