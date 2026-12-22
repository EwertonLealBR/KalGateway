//! The control API. Every write to the store goes through here.
//!
//! Control identities authenticate with scoped bearer tokens. Secrets are sealed before
//! they reach the database, and caller keys are shown once, at creation.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use kalgateway_core::{
    validate_name, A2aAgentSpec, CachePolicySpec, GuardrailPluginSpec, GuardrailSpec,
    LimitPolicySpec, McpServerSpec, ModelSpec, Provider, ProviderKeySpec, Resource, ResourceKind,
    RoutingModelSpec,
};
use kalgateway_crypto::{sha256_hex, MasterKey};
use kalgateway_guard::CompiledGuardrail;
use kalgateway_store::{KalStore, NewApiKey};
use serde::Deserialize;
use serde_json::{json, Value};

mod access;
pub use access::{Access, Identity, IdentityConfig, Role};
const KEY_PREFIX: &str = "ki_";
const KEY_BYTES: usize = 32;

/// State shared by the control handlers.
pub struct AdminState {
    pub store: Arc<dyn KalStore>,
    pub master_key: Option<MasterKey>,
    pub access: Arc<Access>,
}

pub fn router(state: Arc<AdminState>) -> Router {
    Router::new()
        .route("/admin/v1/resources", get(list_resources))
        .route("/admin/v1/resources/{kind}", post(create_resource))
        .route(
            "/admin/v1/resources/{kind}/{name}",
            put(replace_resource).delete(delete_resource),
        )
        .route("/admin/v1/provider-keys", post(create_provider_key))
        .route(
            "/admin/v1/provider-keys/{name}",
            delete(delete_provider_key),
        )
        .route(
            "/admin/v1/api-keys",
            get(list_api_keys).post(create_api_key),
        )
        .route("/admin/v1/api-keys/{id}", delete(revoke_api_key))
        .route("/admin/v1/changes", get(list_changes))
        .route("/admin/v1/usage", get(list_usage))
        .route("/admin/v1/usage/daily", get(list_daily))
        .route("/admin/v1/budgets", get(list_budgets))
        .with_state(state)
}

#[derive(Debug)]
struct AdminError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl AdminError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }

    fn from_store(err: kalgateway_core::Error) -> Self {
        let status = match err {
            kalgateway_core::Error::NotFound(_) => StatusCode::NOT_FOUND,
            kalgateway_core::Error::Invalid(_) => StatusCode::BAD_REQUEST,
            kalgateway_core::Error::Conflict(_) => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, "store_error", err.to_string())
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let body = json!({ "error": { "code": self.code, "message": self.message } });
        (self.status, Json(body)).into_response()
    }
}

/// Length-independent, value-independent comparison of two secrets.
fn constant_time_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// The bearer token in the Authorization header, scheme matched case-insensitively.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// True when the request carries this bearer token.
pub fn bearer_matches(headers: &HeaderMap, expected: &str) -> bool {
    bearer_token(headers).is_some_and(|token| constant_time_eq(token, expected))
}

fn authorize<'a>(headers: &HeaderMap, state: &'a AdminState) -> Result<&'a Identity, AdminError> {
    state.access.identify(headers).ok_or_else(|| {
        AdminError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "invalid admin token",
        )
    })
}

fn writer(identity: &Identity, kind: Option<ResourceKind>) -> Result<&str, AdminError> {
    if identity.role == Role::Admin
        || (identity.role == Role::Operator
            && matches!(kind, Some(ResourceKind::Budget | ResourceKind::LimitPolicy)))
    {
        Ok(&identity.name)
    } else {
        Err(AdminError::new(
            StatusCode::FORBIDDEN,
            "insufficient_permissions",
            "this identity cannot make that change",
        ))
    }
}

/// Kinds that have dedicated endpoints because they carry secrets.
fn dedicated_kind(kind: ResourceKind) -> bool {
    matches!(kind, ResourceKind::ApiKey | ResourceKind::ProviderKey)
}

fn parse_kind(raw: &str) -> Result<ResourceKind, AdminError> {
    raw.parse::<ResourceKind>()
        .map_err(|_| AdminError::bad_request(format!("unknown resource kind: {raw}")))
}

fn resource_json(resource: &Resource) -> Value {
    json!({
        "id": resource.id,
        "kind": resource.kind,
        "name": resource.name,
        "spec": resource.spec,
        "revision": resource.revision,
        "created_at": resource.created_at,
        "updated_at": resource.updated_at,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    kind: Option<String>,
}

async fn list_resources(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, AdminError> {
    let identity = authorize(&headers, &state)?;
    let resources = state
        .store
        .list_resources()
        .await
        .map_err(AdminError::from_store)?;
    let filtered: Vec<Value> = resources
        .iter()
        .filter(|resource| match &query.kind {
            None => true,
            Some(kind) => resource.kind.as_str() == kind,
        })
        .map(|resource| {
            let mut row = resource_json(resource);
            if identity.role != Role::Admin {
                if let Some(headers) = row["spec"]
                    .get_mut("headers")
                    .and_then(Value::as_object_mut)
                {
                    for value in headers.values_mut() {
                        *value = Value::String("[redacted]".into());
                    }
                }
            }
            row
        })
        .collect();
    Ok(Json(json!({ "data": filtered })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateResource {
    name: String,
    spec: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceResource {
    spec: Value,
}

/// Check a spec against its kind, and against the resources it refers to.
async fn validate_spec(
    state: &AdminState,
    kind: ResourceKind,
    spec: &Value,
) -> Result<(), AdminError> {
    match kind {
        ResourceKind::Model => {
            let model: ModelSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("model spec: {err}")))?;
            model
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))?;

            let resources = state
                .store
                .list_resources()
                .await
                .map_err(AdminError::from_store)?;
            let exists = resources
                .iter()
                .any(|r| r.kind == ResourceKind::ProviderKey && r.name == model.provider_key);
            if !exists {
                return Err(AdminError::bad_request(format!(
                    "provider_key {} does not exist",
                    model.provider_key
                )));
            }
            for name in &model.guardrails {
                let exists = resources
                    .iter()
                    .any(|r| r.kind == ResourceKind::Guardrail && r.name == *name);
                if !exists {
                    return Err(AdminError::bad_request(format!(
                        "guardrail {name} does not exist"
                    )));
                }
            }
            if let Some(name) = &model.cache_policy {
                let exists = resources
                    .iter()
                    .any(|r| r.kind == ResourceKind::CachePolicy && r.name == *name);
                if !exists {
                    return Err(AdminError::bad_request(format!(
                        "cache_policy {name} does not exist"
                    )));
                }
            }
            Ok(())
        }
        ResourceKind::RoutingModel => {
            let route: RoutingModelSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("routing_model spec: {err}")))?;
            route
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))?;

            let resources = state
                .store
                .list_resources()
                .await
                .map_err(AdminError::from_store)?;
            for target in &route.targets {
                let exists = resources
                    .iter()
                    .any(|r| r.kind == ResourceKind::Model && r.name == target.model);
                if !exists {
                    return Err(AdminError::bad_request(format!(
                        "target model {} does not exist",
                        target.model
                    )));
                }
            }
            Ok(())
        }
        ResourceKind::Budget => {
            let budget: kalgateway_core::budget::BudgetSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("budget spec: {err}")))?;
            budget
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))?;
            let keys = state
                .store
                .list_api_keys()
                .await
                .map_err(AdminError::from_store)?;
            if budget
                .caller_key_ids
                .iter()
                .any(|id| !keys.iter().any(|k| &k.id == id && k.revoked_at.is_none()))
            {
                return Err(AdminError::bad_request(
                    "budget references an unknown or revoked caller key",
                ));
            }
            Ok(())
        }
        ResourceKind::LimitPolicy => {
            let policy: LimitPolicySpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("limit_policy spec: {err}")))?;
            policy
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))
        }
        ResourceKind::CachePolicy => {
            let policy: CachePolicySpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("cache_policy spec: {err}")))?;
            policy
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))
        }
        ResourceKind::Guardrail => {
            let guardrail: GuardrailSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("guardrail spec: {err}")))?;
            // Compiling here refuses a pattern that would fail on the request path.
            CompiledGuardrail::compile("guardrail", &guardrail)
                .map(|_| ())
                .map_err(|err| AdminError::bad_request(err.to_string()))?;
            if guardrail.plugins.is_empty() {
                return Ok(());
            }
            let resources = state
                .store
                .list_resources()
                .await
                .map_err(AdminError::from_store)?;
            for name in &guardrail.plugins {
                let exists = resources.iter().any(|resource| {
                    resource.kind == ResourceKind::GuardrailPlugin && resource.name == *name
                });
                if !exists {
                    return Err(AdminError::bad_request(format!(
                        "guardrail_plugin {name} does not exist"
                    )));
                }
            }
            Ok(())
        }
        ResourceKind::GuardrailPlugin => {
            let plugin: GuardrailPluginSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("guardrail_plugin spec: {err}")))?;
            plugin
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))
        }
        ResourceKind::McpServer => {
            let server: McpServerSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("mcp_server spec: {err}")))?;
            server
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))
        }
        ResourceKind::A2aAgent => {
            let agent: A2aAgentSpec = serde_json::from_value(spec.clone())
                .map_err(|err| AdminError::bad_request(format!("a2a_agent spec: {err}")))?;
            agent
                .validate()
                .map_err(|err| AdminError::bad_request(err.to_string()))
        }
        _ => Ok(()),
    }
}

async fn create_resource(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(body): Json<CreateResource>,
) -> Result<(StatusCode, Json<Value>), AdminError> {
    let identity = authorize(&headers, &state)?;
    let kind = parse_kind(&kind)?;
    let actor = writer(identity, Some(kind))?;
    if dedicated_kind(kind) {
        return Err(AdminError::bad_request(format!(
            "{kind} is managed through its own endpoint"
        )));
    }
    validate_name(&body.name).map_err(|err| AdminError::bad_request(err.to_string()))?;
    if body.name == "*" {
        return Err(AdminError::bad_request(
            "the wildcard is reserved for caller grants",
        ));
    }
    validate_spec(&state, kind, &body.spec).await?;

    let resource = state
        .store
        .upsert_resource(kind, &body.name, body.spec, actor)
        .await
        .map_err(AdminError::from_store)?;
    Ok((StatusCode::CREATED, Json(resource_json(&resource))))
}

async fn replace_resource(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path((kind, name)): Path<(String, String)>,
    Json(body): Json<ReplaceResource>,
) -> Result<Json<Value>, AdminError> {
    let identity = authorize(&headers, &state)?;
    let kind = parse_kind(&kind)?;
    let actor = writer(identity, Some(kind))?;
    if dedicated_kind(kind) {
        return Err(AdminError::bad_request(format!(
            "{kind} is managed through its own endpoint"
        )));
    }
    if name == "*" {
        return Err(AdminError::bad_request(
            "the wildcard is reserved for caller grants",
        ));
    }
    validate_spec(&state, kind, &body.spec).await?;

    let resource = state
        .store
        .upsert_resource(kind, &name, body.spec, actor)
        .await
        .map_err(AdminError::from_store)?;
    Ok(Json(resource_json(&resource)))
}

async fn delete_resource(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path((kind, name)): Path<(String, String)>,
) -> Result<StatusCode, AdminError> {
    let identity = authorize(&headers, &state)?;
    let kind = parse_kind(&kind)?;
    let actor = writer(identity, Some(kind))?;
    if dedicated_kind(kind) {
        return Err(AdminError::bad_request(format!(
            "{kind} is managed through its own endpoint"
        )));
    }
    let dependency = match kind {
        ResourceKind::GuardrailPlugin => Some((ResourceKind::Guardrail, "plugins")),
        ResourceKind::Guardrail => Some((ResourceKind::Model, "guardrails")),
        _ => None,
    };
    if let Some((dependent, field)) = dependency {
        let resources = state
            .store
            .list_resources()
            .await
            .map_err(AdminError::from_store)?;
        if let Some(owner) = resources.iter().find(|resource| {
            resource.kind == dependent
                && resource
                    .spec
                    .get(field)
                    .and_then(Value::as_array)
                    .is_some_and(|names| {
                        names
                            .iter()
                            .any(|item| item.as_str() == Some(name.as_str()))
                    })
        }) {
            return Err(AdminError::bad_request(format!(
                "{dependent} {} still references {kind} {name}",
                owner.name
            )));
        }
    }
    if kind == ResourceKind::LimitPolicy {
        let keys = state
            .store
            .list_api_keys()
            .await
            .map_err(AdminError::from_store)?;
        if let Some(key) = keys.iter().find(|key| {
            key.revoked_at.is_none() && key.limit_policy.as_deref() == Some(name.as_str())
        }) {
            return Err(AdminError::bad_request(format!(
                "caller key {} still references limit_policy {name}",
                key.name
            )));
        }
    }
    state
        .store
        .delete_resource(kind, &name, actor)
        .await
        .map_err(AdminError::from_store)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProviderKey {
    name: String,
    provider: Provider,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    api_key: String,
}

async fn create_provider_key(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Json(body): Json<CreateProviderKey>,
) -> Result<(StatusCode, Json<Value>), AdminError> {
    let actor = writer(authorize(&headers, &state)?, None)?;
    if body.api_key.trim().is_empty() {
        return Err(AdminError::bad_request("api_key must not be empty"));
    }
    let master_key = state.master_key.as_ref().ok_or_else(|| {
        AdminError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "master_key_missing",
            format!(
                "{} is not set, so provider secrets cannot be stored",
                kalgateway_crypto::MASTER_KEY_ENV
            ),
        )
    })?;

    let spec = ProviderKeySpec {
        provider: body.provider,
        base_url: body.base_url,
        headers: body.headers,
    };
    spec.validate()
        .map_err(|err| AdminError::bad_request(err.to_string()))?;
    let spec_value = serde_json::to_value(&spec).map_err(|err| {
        AdminError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialisation_error",
            err.to_string(),
        )
    })?;
    let sealed = master_key.seal(body.api_key.trim()).map_err(|err| {
        AdminError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "seal_failed",
            err.to_string(),
        )
    })?;

    // Secret first: a provider key resource must never exist without one.
    state
        .store
        .put_provider_secret(&body.name, &sealed, "env", actor)
        .await
        .map_err(AdminError::from_store)?;
    let resource = match state
        .store
        .upsert_resource(ResourceKind::ProviderKey, &body.name, spec_value, actor)
        .await
    {
        Ok(resource) => resource,
        Err(err) => {
            let _ = state.store.delete_provider_secret(&body.name, actor).await;
            return Err(AdminError::from_store(err));
        }
    };

    Ok((StatusCode::CREATED, Json(resource_json(&resource))))
}

async fn delete_provider_key(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode, AdminError> {
    let actor = writer(authorize(&headers, &state)?, None)?;
    state
        .store
        .delete_resource(ResourceKind::ProviderKey, &name, actor)
        .await
        .map_err(AdminError::from_store)?;
    state
        .store
        .delete_provider_secret(&name, actor)
        .await
        .map_err(AdminError::from_store)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateApiKey {
    name: String,
    #[serde(default)]
    allowed_models: Vec<String>,
    /// Names of mcp_server resources. Empty denies access.
    #[serde(default)]
    allowed_mcp_servers: Vec<String>,
    /// Names of a2a_agent resources. Empty denies access.
    #[serde(default)]
    allowed_a2a_agents: Vec<String>,
    /// Name of a limit_policy resource.
    #[serde(default)]
    limit_policy: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
}

fn generate_key() -> Result<String, AdminError> {
    let mut bytes = [0u8; KEY_BYTES];
    getrandom::fill(&mut bytes).map_err(|err| {
        AdminError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "randomness_unavailable",
            err.to_string(),
        )
    })?;
    Ok(format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

async fn create_api_key(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Json(body): Json<CreateApiKey>,
) -> Result<(StatusCode, Json<Value>), AdminError> {
    let actor = writer(authorize(&headers, &state)?, None)?;
    if let Some(expires_at) = body.expires_at.as_deref() {
        expires_at
            .parse::<jiff::Timestamp>()
            .map_err(|_| AdminError::bad_request("expires_at must be an RFC 3339 timestamp"))?;
    }
    for names in [
        &body.allowed_models,
        &body.allowed_mcp_servers,
        &body.allowed_a2a_agents,
    ] {
        if names.len() > 1 && names.iter().any(|name| name == "*") {
            return Err(AdminError::bad_request(
                "wildcard access must be the only list entry",
            ));
        }
    }
    for model in &body.allowed_models {
        validate_name(model).map_err(|err| AdminError::bad_request(err.to_string()))?;
    }
    for (label, kind, names) in [
        (
            "mcp_server",
            ResourceKind::McpServer,
            &body.allowed_mcp_servers,
        ),
        (
            "a2a_agent",
            ResourceKind::A2aAgent,
            &body.allowed_a2a_agents,
        ),
    ] {
        for name in names {
            if name == "*" {
                continue;
            }
            validate_name(name).map_err(|err| AdminError::bad_request(err.to_string()))?;
            let resources = state
                .store
                .list_resources()
                .await
                .map_err(AdminError::from_store)?;
            let exists = resources
                .iter()
                .any(|resource| resource.kind == kind && resource.name == *name);
            if !exists {
                return Err(AdminError::bad_request(format!(
                    "{label} {name} does not exist"
                )));
            }
        }
    }
    if let Some(policy) = body.limit_policy.as_deref() {
        validate_name(policy).map_err(|err| AdminError::bad_request(err.to_string()))?;
        let resources = state
            .store
            .list_resources()
            .await
            .map_err(AdminError::from_store)?;
        let exists = resources
            .iter()
            .any(|r| r.kind == ResourceKind::LimitPolicy && r.name == policy);
        if !exists {
            return Err(AdminError::bad_request(format!(
                "limit_policy {policy} does not exist"
            )));
        }
    }

    let key = generate_key()?;
    let key_prefix: String = key.chars().take(12).collect();
    let record = state
        .store
        .create_api_key(
            NewApiKey {
                name: &body.name,
                key_hash: &sha256_hex(&key),
                key_prefix: &key_prefix,
                allowed_models: &body.allowed_models,
                allowed_mcp_servers: &body.allowed_mcp_servers,
                allowed_a2a_agents: &body.allowed_a2a_agents,
                limit_policy: body.limit_policy.as_deref(),
                expires_at: body.expires_at.as_deref(),
            },
            actor,
        )
        .await
        .map_err(AdminError::from_store)?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": record.id,
            "name": record.name,
            "key": key,
            "key_prefix": record.key_prefix,
            "allowed_models": record.allowed_models,
            "allowed_mcp_servers": record.allowed_mcp_servers,
            "allowed_a2a_agents": record.allowed_a2a_agents,
            "limit_policy": record.limit_policy,
            "expires_at": record.expires_at,
            "created_at": record.created_at,
        })),
    ))
}

async fn list_budgets(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AdminError> {
    authorize(&headers, &state)?;
    let resources = state
        .store
        .list_resources()
        .await
        .map_err(AdminError::from_store)?;
    let usage = state
        .store
        .budget_usage(kalgateway_core::budget::Windows::now())
        .await
        .map_err(AdminError::from_store)?;
    let data: Vec<_> = resources.into_iter().filter(|r| r.kind==ResourceKind::Budget).map(|r| {
        let [daily, weekly, monthly] = usage.get(&r.name).copied().unwrap_or_default();
        json!({"name":r.name,"spec":r.spec,"spent_nanos":{"daily":daily,"weekly":weekly,"monthly":monthly}})
    }).collect();
    Ok(Json(json!({"data":data})))
}

async fn list_api_keys(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, AdminError> {
    authorize(&headers, &state)?;
    let records = state
        .store
        .list_api_keys()
        .await
        .map_err(AdminError::from_store)?;
    let data: Vec<Value> = records
        .iter()
        .map(|record| {
            json!({
                "id": record.id,
                "name": record.name,
                "key_prefix": record.key_prefix,
                "allowed_models": record.allowed_models,
                "allowed_mcp_servers": record.allowed_mcp_servers,
                "allowed_a2a_agents": record.allowed_a2a_agents,
                "limit_policy": record.limit_policy,
                "expires_at": record.expires_at,
                "revoked_at": record.revoked_at,
                "created_at": record.created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "data": data })))
}

async fn revoke_api_key(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, AdminError> {
    let actor = writer(authorize(&headers, &state)?, None)?;
    state
        .store
        .revoke_api_key(&id, actor)
        .await
        .map_err(AdminError::from_store)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangesQuery {
    #[serde(default)]
    since: u64,
    #[serde(default = "default_limit")]
    limit: u32,
}

fn default_limit() -> u32 {
    100
}

async fn list_changes(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Query(query): Query<ChangesQuery>,
) -> Result<Json<Value>, AdminError> {
    authorize(&headers, &state)?;
    let limit = query.limit.clamp(1, 1000);
    let changes = state
        .store
        .changes_since(query.since, limit)
        .await
        .map_err(AdminError::from_store)?;
    let data: Vec<Value> = changes
        .iter()
        .map(|change| {
            json!({
                "revision": change.revision,
                "subject_id": change.resource_id,
                "kind": change.kind,
                "op": change.op.as_str(),
                "actor": change.actor,
                "at": change.at,
            })
        })
        .collect();
    Ok(Json(json!({
        "revision": state.store.revision().await.map_err(AdminError::from_store)?,
        "data": data,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageQuery {
    #[serde(default = "default_limit")]
    limit: u32,
}

async fn list_daily(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Result<Json<Value>, AdminError> {
    authorize(&headers, &state)?;
    let data = state
        .store
        .daily_usage(query.limit.clamp(1, 1000))
        .await
        .map_err(AdminError::from_store)?;
    Ok(Json(json!({"data":data})))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventQuery {
    #[serde(default = "default_limit")]
    limit: u32,
    request_id: Option<String>,
}

async fn list_usage(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    Query(query): Query<EventQuery>,
) -> Result<Json<Value>, AdminError> {
    authorize(&headers, &state)?;
    let events = state
        .store
        .usage_by_request(
            query.request_id.as_deref().unwrap_or_default(),
            query.limit.clamp(1, 1000),
        )
        .await
        .map_err(AdminError::from_store)?;
    let data: Vec<Value> = events
        .iter()
        .map(|event| {
            json!({
                "id": event.id,
                "at": event.at,
                "request_id": event.request_id,
                "api_key_id": event.api_key_id,
                "model": event.model_id,
                "provider": event.provider,
                "upstream_model": event.upstream_model,
                "input_tokens": event.input_tokens,
                "output_tokens": event.output_tokens,
                "cached_tokens": event.cached_tokens,
                "cost_micros": event.cost_micros,
                "status": event.status,
                "latency_ms": event.latency_ms,
                "error": event.error,
            })
        })
        .collect();
    Ok(Json(json!({ "data": data })))
}

#[cfg(test)]
mod tests {
    use super::{constant_time_eq, generate_key, KEY_PREFIX};

    #[test]
    fn constant_time_eq_compares_values() {
        assert!(constant_time_eq("secret", "secret"));
        assert!(!constant_time_eq("secret", "secrez"));
        assert!(!constant_time_eq("secret", "secret-longer"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn generated_keys_are_unique_and_prefixed() {
        let first = generate_key().expect("key");
        let second = generate_key().expect("key");
        assert!(first.starts_with(KEY_PREFIX));
        assert_ne!(first, second);
        assert!(first.len() > 40, "keys carry 256 bits of entropy");
    }
}
