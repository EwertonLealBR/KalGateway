//! Individual credentials are resolved once at bootstrap. Request bodies and
//! caller-provided headers never supply the changelog actor.
use super::{bearer_token, constant_time_eq, sha256_hex};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityConfig {
    pub token_env: String,
    pub role: Role,
}

#[derive(Debug, Serialize)]
pub struct Identity {
    pub name: String,
    pub role: Role,
}

#[derive(Default)]
pub struct Access(Vec<(String, Identity)>);

impl Access {
    pub fn legacy(token: &str) -> Self {
        Self(vec![(
            sha256_hex(token),
            Identity {
                name: "admin-api".into(),
                role: Role::Admin,
            },
        )])
    }
    pub fn load(
        config: &BTreeMap<String, IdentityConfig>,
        legacy: Option<&str>,
    ) -> Result<Self, String> {
        Self::resolve(config, legacy, |name| std::env::var(name).ok())
    }
    pub fn resolve(
        config: &BTreeMap<String, IdentityConfig>,
        legacy: Option<&str>,
        secret: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let mut access = legacy.map(Self::legacy).unwrap_or_default();
        for (name, entry) in config {
            if name == "admin-api" || kalgateway_core::validate_name(name).is_err() {
                return Err(format!("invalid or reserved control identity {name}"));
            }
            let value = secret(&entry.token_env).unwrap_or_default();
            let token = value.trim();
            if token.len() < 24 || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(format!("control identity {name} needs a token of at least 24 printable bytes without spaces"));
            }
            let hash = sha256_hex(token);
            if access.0.iter().any(|(h, _)| h == &hash)
                || [
                    "KALGATEWAY_SCOPE_TOKEN",
                    "KALGATEWAY_MASTER_KEY",
                    "KALGATEWAY_WATCH_API_KEY",
                ]
                .iter()
                .any(|v| secret(v).is_some_and(|s| s.trim() == token))
            {
                return Err(format!(
                    "control identity {name} needs its own unique token"
                ));
            }
            access.0.push((
                hash,
                Identity {
                    name: name.clone(),
                    role: entry.role,
                },
            ));
        }
        Ok(access)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn identify(&self, headers: &HeaderMap) -> Option<&Identity> {
        let hash = sha256_hex(bearer_token(headers)?);
        self.0
            .iter()
            .find(|(h, _)| constant_time_eq(&hash, h))
            .map(|(_, identity)| identity)
    }
}
