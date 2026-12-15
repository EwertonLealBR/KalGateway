use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Every kind of dynamic resource the gateway reads from the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    ProviderKey,
    Model,
    RoutingModel,
    ApiKey,
    LimitPolicy,
    Guardrail,
    GuardrailPlugin,
    CachePolicy,
    McpServer,
    A2aAgent,
    ObservabilityExporter,
    OidcProvider,
    Budget,
    Team,
}

impl ResourceKind {
    pub const ALL: [ResourceKind; 14] = [
        ResourceKind::ProviderKey,
        ResourceKind::Model,
        ResourceKind::RoutingModel,
        ResourceKind::ApiKey,
        ResourceKind::LimitPolicy,
        ResourceKind::Guardrail,
        ResourceKind::GuardrailPlugin,
        ResourceKind::CachePolicy,
        ResourceKind::McpServer,
        ResourceKind::A2aAgent,
        ResourceKind::ObservabilityExporter,
        ResourceKind::OidcProvider,
        ResourceKind::Budget,
        ResourceKind::Team,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ResourceKind::ProviderKey => "provider_key",
            ResourceKind::Model => "model",
            ResourceKind::RoutingModel => "routing_model",
            ResourceKind::ApiKey => "api_key",
            ResourceKind::LimitPolicy => "limit_policy",
            ResourceKind::Guardrail => "guardrail",
            ResourceKind::GuardrailPlugin => "guardrail_plugin",
            ResourceKind::CachePolicy => "cache_policy",
            ResourceKind::McpServer => "mcp_server",
            ResourceKind::A2aAgent => "a2a_agent",
            ResourceKind::ObservabilityExporter => "observability_exporter",
            ResourceKind::OidcProvider => "oidc_provider",
            ResourceKind::Budget => "budget",
            ResourceKind::Team => "team",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResourceKind {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
            .ok_or_else(|| Error::Invalid(format!("unknown resource kind: {value}")))
    }
}

/// One stored resource: identity, kind and a document validated per kind elsewhere.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub spec: serde_json::Value,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

impl Resource {
    /// Decode the document into a typed spec for this kind.
    pub fn spec_as<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_value(self.spec.clone())
            .map_err(|err| Error::Invalid(format!("{} spec: {err}", self.kind)))
    }
}

const MAX_NAME_LEN: usize = 128;

/// Resource names are short, printable and free of leading or trailing space.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Invalid("name must not be empty".into()));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(Error::Invalid(format!(
            "name must be at most {MAX_NAME_LEN} bytes"
        )));
    }
    if name.trim() != name {
        return Err(Error::Invalid(
            "name must not have leading or trailing whitespace".into(),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "name must not contain control characters".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_name, Resource, ResourceKind};

    #[test]
    fn kinds_round_trip_through_their_wire_names() {
        for kind in ResourceKind::ALL {
            let parsed: ResourceKind = kind.as_str().parse().expect("known kind");
            assert_eq!(parsed, kind);
        }
    }

    #[test]
    fn serde_names_match_the_storage_names() {
        for kind in ResourceKind::ALL {
            let json = serde_json::to_value(kind).expect("serialize");
            assert_eq!(json.as_str(), Some(kind.as_str()), "{kind:?}");
            let parsed: ResourceKind = serde_json::from_value(json).expect("deserialize");
            assert_eq!(parsed, kind);
        }
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!("not_a_kind".parse::<ResourceKind>().is_err());
    }

    #[test]
    fn name_validation_rejects_bad_names() {
        assert!(validate_name("my-model").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name(" leading").is_err());
        assert!(validate_name("trailing ").is_err());
        assert!(validate_name("with\u{7}bell").is_err());
        assert!(validate_name(&"x".repeat(129)).is_err());
    }

    #[test]
    fn typed_specs_decode_and_reject_unknown_fields() {
        let resource = Resource {
            id: "id".into(),
            kind: ResourceKind::Model,
            name: "alpha".into(),
            spec: serde_json::json!({ "provider_key": "main", "upstream_model": "gpt-4o" }),
            revision: 1,
            created_at: "t".into(),
            updated_at: "t".into(),
        };
        let spec: crate::spec::ModelSpec = resource.spec_as().expect("spec");
        assert_eq!(spec.upstream_model, "gpt-4o");

        let bad = Resource {
            spec: serde_json::json!({ "provider_key": "main", "upstream_model": "x", "oops": 1 }),
            ..resource
        };
        assert!(bad.spec_as::<crate::spec::ModelSpec>().is_err());
    }
}
