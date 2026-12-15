//! KalGateway core: the resource model, the in-memory configuration snapshot and
//! the error type shared by every KalGateway crate.

pub mod budget;
pub mod error;
pub mod ids;
pub mod provider;
pub mod resource;
pub mod snapshot;
pub mod spec;
pub mod time;

pub use error::{Error, Result};
pub use ids::new_id;
pub use provider::Provider;
pub use resource::{validate_name, Resource, ResourceKind};
pub use snapshot::{Snapshot, SnapshotHandle};
pub use spec::{
    A2aAgentSpec, CachePolicySpec, CacheScope, GuardrailAction, GuardrailMatcher, GuardrailMode,
    GuardrailPluginSpec, GuardrailRule, GuardrailSpec, LimitPolicySpec, McpServerSpec, ModelSpec,
    PluginAction, PluginOnError, Pricing, ProviderKeySpec, RouteTarget, RoutingModelSpec,
    RoutingStrategy,
};
pub use time::now_rfc3339;
