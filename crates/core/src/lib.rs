//! # Rust Entity Framework (rust-ef)
//!
//! An EFCore-inspired ORM for Rust, bringing the familiar
//! DbContext/DbSet/EntityType patterns to the Rust ecosystem.
//!
//! ## Example
//!
//! ```rust,ignore
//! use rust_ef::prelude::*;
//!
//! #[derive(EntityType)]
//! #[table("blogs")]
//! pub struct Blog {
//!     #[primary_key]
//!     #[auto_increment]
//!     pub blog_id: i32,
//!     #[required]
//!     #[max_length(200)]
//!     pub url: String,
//!     pub rating: i32,
//!     #[navigation]
//!     pub posts: HasMany<Post>,
//! }
//! ```

#![forbid(unsafe_code)]

pub mod audit;
pub mod cascade;
pub mod change_executor;
pub mod check_expr;
pub mod connection_string;
pub mod db_context;
pub mod db_set;
pub mod dependency_graph;
pub mod di;
pub mod entity;
pub mod entity_snapshot;
pub mod error;
pub mod interceptor;
pub mod lazy;
pub mod metadata;
pub(crate) mod metadata_cache;
pub mod migration;
pub mod model_builder;
pub mod model_partition;
pub mod navigation_loader;
pub mod observability;
pub mod provider;
pub mod query;
pub mod registration;
pub mod relations;
pub mod row;
pub mod schema;
pub(crate) mod session;
pub mod tracking;
pub mod transaction;
pub mod uow;

pub use async_trait;

pub use inventory;

pub use rust_ef_macros::{column, entity, linq, DbContextKey, DbEnum, EntityType, FromRow};

/// Re-exports of the most commonly used types.
pub mod prelude {
    pub use crate::audit::{
        AuditInterceptor, IAuditActor, IAuditable, IClock, NoAuditActor, SystemClock,
    };
    pub use crate::check_expr::CheckExpr;
    pub use crate::db_context::{
        AsyncPreflight, AsyncPreflightFuture, DbContext, DbContextOptions, DbContextOptionsBuilder,
        SaveChangesResult,
    };
    pub use crate::db_set::{DbSet, IDbSet};
    pub use crate::di::{DbContextResolver, DbContextServiceCollectionExt, IDbContextKey};
    pub use crate::entity::{
        EntityState, IEntitySnapshot, IEntityType, IFromRow, IGetKeyValues, ILazyInit,
        INavigationSetter,
    };
    pub use crate::entity_snapshot::EntitySnapshot;
    pub use crate::error::{
        retry_transient, DatabaseErrorInfo, EFError, EFErrorCode, EFResult, RetryPolicy,
    };
    pub use crate::interceptor::{
        ISaveChangesInterceptor, MutableEntityEntry, MutableSaveChangesContext, SaveChangesContext,
        SaveChangesResultContext,
    };
    pub use crate::lazy::{LazyContext, LazyContextImpl, MAX_LAZY_DEPTH};
    pub use crate::metadata::EntityTypeMeta;
    pub use crate::metadata::NavigationMeta;
    pub use crate::metadata::PropertyMeta;
    pub use crate::migration::{
        min_version_satisfied, parse_version, IReadinessProbe, MigrationGate, MigrationGateConfig,
        MigrationGateReport, MigrationPhase, MigrationPlan, MigrationRisk, RiskKind, RiskSeverity,
    };
    pub use crate::model_builder::{
        EntityTypeBuilder, IEntityTypeConfiguration, ModelBuilder, PropertyBuilder,
    };
    pub use crate::model_partition::{
        build_models, derive_shared_tables, derive_shared_tables_from_registrations,
        is_shared_entry, metas_for_model, require_partition_isolated,
        require_partition_isolated_auto, validate_partition_references,
        validate_partition_references_auto, ModelEntry, PartitionViolation, ServiceModel,
        SHARED_MODEL_KEY,
    };
    pub use crate::observability::QueryStats;
    pub use crate::provider::DbValue;
    pub use crate::provider::IDatabaseProvider;
    pub use crate::provider::IsolationLevel;
    pub use crate::query::{
        BoolExpr, CteSpec, Field, LinqSource, Predicate, SetOpSpec, SetOperator, Sortable,
        WindowFuncKind, WindowSpec,
    };
    pub use crate::registration::{EntityConfigRegistration, EntityRegistration};
    pub use crate::relations::{BelongsTo, DeleteBehavior, HasMany, HasOne};
    pub use crate::row::{materialize_rows, IRow};
    pub use crate::tracking::ChangeTracker;
    pub use crate::transaction::{DbTransaction, ITransaction};
    pub use crate::uow::{IUnitOfWork, TxnHook, TxnHookRegistry};
    pub use rust_ef_macros::column;
    pub use rust_ef_macros::entity;
    pub use rust_ef_macros::linq;
    pub use rust_ef_macros::DbContextKey;
    pub use rust_ef_macros::DbEnum;
    pub use rust_ef_macros::EntityType;
    pub use rust_ef_macros::FromRow;
}
