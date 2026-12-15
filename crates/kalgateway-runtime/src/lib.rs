//! The resolved view of configuration the request path reads.
//!
//! A Runtime is built from the store on every revision change: models are
//! bound to their provider credentials, secrets are opened in memory, and
//! caller keys are indexed by hash. Handlers read it without locking.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use jiff::Timestamp;
use kalgateway_core::{
    now_rfc3339, A2aAgentSpec, CachePolicySpec, CacheScope, Error, GuardrailPluginSpec,
    GuardrailSpec, LimitPolicySpec, McpServerSpec, ModelSpec, Pricing, Provider, ProviderKeySpec,
    Resource, ResourceKind, Result, RoutingModelSpec, RoutingStrategy, Snapshot,
};
use kalgateway_crypto::MasterKey;
use kalgateway_guard::CompiledGuardrail;
use kalgateway_plugins::Plugin;
use kalgateway_store::{KalStore, ProviderSecret};

/// An upstream credential with its secret opened.
#[derive(Debug, Clone)]
pub struct ResolvedProviderKey {
    pub name: String,
    pub provider: Provider,
    pub base_url: String,
    pub headers: BTreeMap<String, String>,
    pub secret: String,
}

/// A client-facing model name bound to an upstream model.
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    pub name: String,
    pub provider_key: String,
    pub upstream_model: String,
    pub pricing: Option<Pricing>,
    /// Guardrails applied to calls through this model.
    pub guardrails: Vec<Arc<GuardrailPolicy>>,
    /// The cache policy that keeps this model's answers, when it has one.
    pub cache: Option<CachePolicy>,
}

/// A guardrail as the request path sees it: the rules that run in process,
/// and the engines it asks over HTTP.
#[derive(Debug)]
pub struct GuardrailPolicy {
    pub rules: Arc<CompiledGuardrail>,
    /// Engines asked about every prose string, in the order the guardrail lists them.
    pub plugins: Vec<Arc<Plugin>>,
}

/// How long a model's answers are kept, and who shares them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePolicy {
    pub ttl: Duration,
    pub scope: CacheScope,
    pub max_entries: usize,
}

/// One model a routing model can send a request to.
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub pricing: Option<Pricing>,
    pub model: String,
    pub weight: u32,
}

/// A client-facing name that fans out to several models.
#[derive(Debug, Clone)]
pub struct ResolvedRoute {
    pub name: String,
    pub strategy: RoutingStrategy,
    pub targets: Vec<ResolvedTarget>,
    /// Extra attempts after the first one fails.
    pub retries: u32,
    /// How long a failing target is skipped.
    pub cooldown: Duration,
}

/// An MCP server the request path relays to.
#[derive(Debug, Clone)]
pub struct ResolvedMcpServer {
    pub name: String,
    /// The server's MCP endpoint.
    pub url: String,
    /// Environment variable holding the upstream bearer token. It is read when
    /// a call is made, so a gateway that starts without it refuses the call
    /// instead of calling the server without a credential.
    pub auth_token_env: Option<String>,
    pub headers: BTreeMap<String, String>,
    /// How long the server has to start answering.
    pub timeout: Duration,
    /// None means every tool is allowed.
    pub allowed_tools: Option<HashSet<String>>,
    /// Browser origins allowed to reach this server; empty refuses any Origin.
    pub allowed_origins: HashSet<String>,
}

/// An A2A agent the request path relays to.
#[derive(Debug, Clone)]
pub struct ResolvedA2aAgent {
    pub name: String,
    /// The agent's JSON-RPC endpoint.
    pub url: String,
    /// Where the agent's card is published.
    pub card_url: String,
    pub auth_token_env: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub timeout: Duration,
}

/// The limits that apply to a caller key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub requests_per_minute: Option<u64>,
    pub tokens_per_minute: Option<u64>,
}

/// A caller credential that is currently usable.
#[derive(Debug, Clone)]
pub struct CallerKey {
    pub id: String,
    pub name: String,
    /// None means every model is allowed.
    pub allowed_models: Option<HashSet<String>>,
    /// None means every MCP server is allowed.
    pub allowed_mcp_servers: Option<HashSet<String>>,
    /// None means every A2A agent is allowed.
    pub allowed_a2a_agents: Option<HashSet<String>>,
    pub expires_at: Option<Timestamp>,
    /// None means the key is not limited.
    pub limits: Option<Limits>,
}

impl CallerKey {
    /// Expiry must take effect even while the configuration store is offline.
    pub fn is_active(&self) -> bool {
        self.expires_at.is_none_or(|end| end > Timestamp::now())
    }

    pub fn allows(&self, model: &str) -> bool {
        match &self.allowed_models {
            None => true,
            Some(models) => models.contains(model),
        }
    }

    pub fn allows_mcp_server(&self, server: &str) -> bool {
        match &self.allowed_mcp_servers {
            None => true,
            Some(servers) => servers.contains(server),
        }
    }

    pub fn allows_a2a_agent(&self, agent: &str) -> bool {
        match &self.allowed_a2a_agents {
            None => true,
            Some(agents) => agents.contains(agent),
        }
    }
}

/// Everything the request path needs, at one store revision.
#[derive(Debug, Default)]
pub struct Runtime {
    pub revision: u64,
    pub loaded_at: String,
    pub models: HashMap<String, ResolvedModel>,
    pub routes: HashMap<String, ResolvedRoute>,
    pub provider_keys: HashMap<String, ResolvedProviderKey>,
    /// Indexed by the SHA-256 hash of the caller key.
    pub caller_keys: HashMap<String, CallerKey>,
    pub limit_policies: HashMap<String, Limits>,
    pub budgets: HashMap<String, Vec<kalgateway_core::budget::Budget>>,
    pub guardrails: HashMap<String, Arc<GuardrailPolicy>>,
    pub cache_policies: HashMap<String, CachePolicy>,
    pub mcp_servers: HashMap<String, ResolvedMcpServer>,
    pub a2a_agents: HashMap<String, ResolvedA2aAgent>,
    /// Resources that were skipped, with the reason.
    pub warnings: Vec<String>,
}

impl Runtime {
    pub fn resolve(&self, model: &str) -> Option<(&ResolvedModel, &ResolvedProviderKey)> {
        let model = self.models.get(model)?;
        let key = self.provider_keys.get(&model.provider_key)?;
        Some((model, key))
    }

    pub fn route(&self, name: &str) -> Option<&ResolvedRoute> {
        self.routes.get(name)
    }

    pub fn caller_key(&self, key_hash: &str) -> Option<&CallerKey> {
        self.caller_keys.get(key_hash).filter(|key| key.is_active())
    }

    pub fn mcp_server(&self, name: &str) -> Option<&ResolvedMcpServer> {
        self.mcp_servers.get(name)
    }

    pub fn a2a_agent(&self, name: &str) -> Option<&ResolvedA2aAgent> {
        self.a2a_agents.get(name)
    }
}

/// Lock-free holder for the current runtime.
#[derive(Clone, Default)]
pub struct RuntimeHandle {
    inner: Arc<ArcSwap<Runtime>>,
}

impl RuntimeHandle {
    pub fn new(runtime: Runtime) -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(runtime)),
        }
    }

    pub fn load(&self) -> Arc<Runtime> {
        self.inner.load_full()
    }

    pub fn store(&self, runtime: Runtime) {
        self.inner.store(Arc::new(runtime));
    }
}

/// Build a runtime from the store. Resources that cannot be resolved are
/// skipped and reported in warnings; a failure to read the store is an error
/// and the caller keeps the previous runtime.
pub async fn build(store: &dyn KalStore, master_key: Option<&MasterKey>) -> Result<Runtime> {
    let revision = store.revision().await?;
    build_at_revision(store, master_key, revision)
        .await
        .map(|(runtime, _)| runtime)
}

/// Read once for both views. If a writer commits between reads, leave the
/// previous runtime active and let the next poll retry the new revision.
pub async fn build_at_revision(
    store: &dyn KalStore,
    master_key: Option<&MasterKey>,
    revision: u64,
) -> Result<(Runtime, Snapshot)> {
    let resources = store.list_resources().await?;
    let secrets = store.list_provider_secrets().await?;
    let api_keys = store.list_api_keys().await?;
    if store.revision().await? != revision {
        return Err(Error::Conflict(
            "configuration changed during reload".into(),
        ));
    }

    let mut runtime = Runtime {
        revision,
        loaded_at: now_rfc3339(),
        ..Runtime::default()
    };

    let secret_by_name: HashMap<&str, &ProviderSecret> = secrets
        .iter()
        .map(|secret| (secret.name.as_str(), secret))
        .collect();

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::ProviderKey)
    {
        match load_provider_key(
            resource,
            secret_by_name.get(resource.name.as_str()).copied(),
            master_key,
        ) {
            Ok(key) => {
                runtime.provider_keys.insert(key.name.clone(), key);
            }
            Err(err) => runtime
                .warnings
                .push(format!("provider_key {}: {err}", resource.name)),
        }
    }

    let mut plugins: HashMap<String, Arc<Plugin>> = HashMap::new();
    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::GuardrailPlugin)
    {
        match load_plugin(resource) {
            Ok(plugin) => {
                plugins.insert(resource.name.clone(), Arc::new(plugin));
            }
            Err(err) => runtime
                .warnings
                .push(format!("guardrail_plugin {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::Guardrail)
    {
        let loaded = load_guardrail(resource, &plugins);
        match loaded {
            Ok(policy) => {
                runtime
                    .guardrails
                    .insert(resource.name.clone(), Arc::new(policy));
            }
            Err(err) => runtime
                .warnings
                .push(format!("guardrail {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::CachePolicy)
    {
        match load_cache_policy(resource) {
            Ok(policy) => {
                runtime.cache_policies.insert(resource.name.clone(), policy);
            }
            Err(err) => runtime
                .warnings
                .push(format!("cache_policy {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::Model)
    {
        match load_model(
            resource,
            &runtime.provider_keys,
            &runtime.guardrails,
            &runtime.cache_policies,
            &mut runtime.warnings,
        ) {
            Ok(model) => {
                runtime.models.insert(model.name.clone(), model);
            }
            Err(err) => runtime
                .warnings
                .push(format!("model {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::McpServer)
    {
        match load_mcp_server(resource) {
            Ok(server) => {
                runtime.mcp_servers.insert(server.name.clone(), server);
            }
            Err(err) => runtime
                .warnings
                .push(format!("mcp_server {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::A2aAgent)
    {
        match load_a2a_agent(resource) {
            Ok(agent) => {
                runtime.a2a_agents.insert(agent.name.clone(), agent);
            }
            Err(err) => runtime
                .warnings
                .push(format!("a2a_agent {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::LimitPolicy)
    {
        match load_limit_policy(resource) {
            Ok(limits) => {
                runtime.limit_policies.insert(resource.name.clone(), limits);
            }
            Err(err) => runtime
                .warnings
                .push(format!("limit_policy {}: {err}", resource.name)),
        }
    }

    for resource in resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::RoutingModel)
    {
        match load_route(resource, &runtime.models) {
            Ok(route) => {
                runtime.routes.insert(route.name.clone(), route);
            }
            Err(err) => runtime
                .warnings
                .push(format!("routing_model {}: {err}", resource.name)),
        }
    }

    for resource in resources.iter().filter(|r| r.kind == ResourceKind::Budget) {
        let spec: kalgateway_core::budget::BudgetSpec = resource.spec_as()?;
        spec.validate()?;
        let spec = Arc::new(spec);
        for id in &spec.caller_key_ids {
            runtime
                .budgets
                .entry(id.clone())
                .or_default()
                .push(kalgateway_core::budget::Budget {
                    name: resource.name.clone(),
                    spec: spec.clone(),
                });
        }
    }
    let now = Timestamp::now();
    for record in api_keys {
        if record.revoked_at.is_some() {
            continue;
        }
        let expires_at = match record.expires_at.as_deref() {
            None => None,
            Some(text) => match text.parse::<Timestamp>() {
                Ok(parsed) => Some(parsed),
                Err(_) => {
                    runtime
                        .warnings
                        .push(format!("api_key {}: invalid expires_at", record.name));
                    continue;
                }
            },
        };
        if expires_at.is_some_and(|at| at <= now) {
            continue;
        }
        let allowed_models = if record.allowed_models.len() == 1 && record.allowed_models[0] == "*"
        {
            None
        } else {
            Some(record.allowed_models.iter().cloned().collect())
        };
        let allowed_mcp_servers =
            if record.allowed_mcp_servers.len() == 1 && record.allowed_mcp_servers[0] == "*" {
                None
            } else {
                Some(record.allowed_mcp_servers.iter().cloned().collect())
            };
        let allowed_a2a_agents =
            if record.allowed_a2a_agents.len() == 1 && record.allowed_a2a_agents[0] == "*" {
                None
            } else {
                Some(record.allowed_a2a_agents.iter().cloned().collect())
            };
        let limits = match record.limit_policy.as_deref() {
            None => None,
            Some(policy) => match runtime.limit_policies.get(policy) {
                Some(limits) => Some(*limits),
                None => {
                    runtime.warnings.push(format!(
                        "api_key {}: limit_policy {policy} is not available",
                        record.name
                    ));
                    continue;
                }
            },
        };
        runtime.caller_keys.insert(
            record.key_hash.clone(),
            CallerKey {
                id: record.id,
                name: record.name,
                allowed_models,
                allowed_mcp_servers,
                allowed_a2a_agents,
                expires_at,
                limits,
            },
        );
    }

    for warning in &runtime.warnings {
        tracing::warn!(warning, "configuration issue");
    }
    let snapshot = Snapshot::new(revision, runtime.loaded_at.clone(), resources);
    Ok((runtime, snapshot))
}

fn load_provider_key(
    resource: &Resource,
    secret: Option<&ProviderSecret>,
    master_key: Option<&MasterKey>,
) -> Result<ResolvedProviderKey> {
    let spec: ProviderKeySpec = resource.spec_as()?;
    spec.validate()?;
    let secret = secret.ok_or_else(|| Error::Invalid("no stored secret for this key".into()))?;
    let master_key = master_key.ok_or_else(|| {
        Error::Config(format!(
            "{} is not set, so provider secrets cannot be opened",
            kalgateway_crypto::MASTER_KEY_ENV
        ))
    })?;
    let plaintext = master_key
        .open(&secret.ciphertext)
        .map_err(|err| Error::Internal(format!("cannot open provider secret: {err}")))?;

    Ok(ResolvedProviderKey {
        name: resource.name.clone(),
        provider: spec.provider,
        base_url: spec.base_url()?,
        headers: spec.headers,
        secret: plaintext,
    })
}

fn load_plugin(resource: &Resource) -> Result<Plugin> {
    let spec: GuardrailPluginSpec = resource.spec_as()?;
    Plugin::compile(&resource.name, &spec)
}

/// Resolve all required policies together. A missing reference must never
/// turn enforcement into an unguarded call.
fn required<T>(
    items: &HashMap<String, Arc<T>>,
    names: &[String],
    kind: &str,
) -> Result<Vec<Arc<T>>> {
    names
        .iter()
        .map(|name| {
            items
                .get(name)
                .cloned()
                .ok_or_else(|| Error::Invalid(format!("{kind} {name} is not available")))
        })
        .collect()
}

fn load_guardrail(
    resource: &Resource,
    plugins: &HashMap<String, Arc<Plugin>>,
) -> Result<GuardrailPolicy> {
    let spec: GuardrailSpec = resource.spec_as()?;
    let rules = CompiledGuardrail::compile(&resource.name, &spec)?;
    let resolved = required(plugins, &spec.plugins, "plugin")?;
    Ok(GuardrailPolicy {
        rules: Arc::new(rules),
        plugins: resolved,
    })
}

fn load_cache_policy(resource: &Resource) -> Result<CachePolicy> {
    let spec: CachePolicySpec = resource.spec_as()?;
    spec.validate()?;
    Ok(CachePolicy {
        ttl: Duration::from_millis(spec.ttl_ms),
        scope: spec.scope,
        max_entries: spec.max_entries,
    })
}

fn load_model(
    resource: &Resource,
    provider_keys: &HashMap<String, ResolvedProviderKey>,
    guardrails: &HashMap<String, Arc<GuardrailPolicy>>,
    cache_policies: &HashMap<String, CachePolicy>,
    warnings: &mut Vec<String>,
) -> Result<ResolvedModel> {
    let spec: ModelSpec = resource.spec_as()?;
    spec.validate()?;
    if !provider_keys.contains_key(&spec.provider_key) {
        return Err(Error::Invalid(format!(
            "provider_key {} is not available",
            spec.provider_key
        )));
    }
    let resolved = required(guardrails, &spec.guardrails, "guardrail")?;
    let cache = match spec.cache_policy.as_deref() {
        None => None,
        Some(name) => match cache_policies.get(name) {
            Some(policy) => Some(*policy),
            None => {
                warnings.push(format!(
                    "model {}: cache_policy {name} is not available",
                    resource.name
                ));
                None
            }
        },
    };
    Ok(ResolvedModel {
        name: resource.name.clone(),
        provider_key: spec.provider_key,
        upstream_model: spec.upstream_model,
        pricing: spec.pricing,
        guardrails: resolved,
        cache,
    })
}

fn load_mcp_server(resource: &Resource) -> Result<ResolvedMcpServer> {
    let spec: McpServerSpec = resource.spec_as()?;
    spec.validate()?;
    Ok(ResolvedMcpServer {
        name: resource.name.clone(),
        url: spec.url,
        auth_token_env: spec.auth_token_env,
        headers: spec.headers,
        timeout: Duration::from_millis(spec.timeout_ms),
        allowed_tools: (spec.allowed_tools.as_slice() != ["*"])
            .then(|| spec.allowed_tools.into_iter().collect()),
        allowed_origins: spec.allowed_origins.into_iter().collect(),
    })
}

fn load_a2a_agent(resource: &Resource) -> Result<ResolvedA2aAgent> {
    let spec: A2aAgentSpec = resource.spec_as()?;
    spec.validate()?;
    let card_url = spec.card_url()?;
    Ok(ResolvedA2aAgent {
        name: resource.name.clone(),
        url: spec.url,
        card_url,
        auth_token_env: spec.auth_token_env,
        headers: spec.headers,
        timeout: Duration::from_millis(spec.timeout_ms),
    })
}

fn load_limit_policy(resource: &Resource) -> Result<Limits> {
    let spec: LimitPolicySpec = resource.spec_as()?;
    spec.validate()?;
    Ok(Limits {
        requests_per_minute: spec.requests_per_minute,
        tokens_per_minute: spec.tokens_per_minute,
    })
}

fn load_route(
    resource: &Resource,
    models: &HashMap<String, ResolvedModel>,
) -> Result<ResolvedRoute> {
    let spec: RoutingModelSpec = resource.spec_as()?;
    spec.validate()?;
    if models.contains_key(&resource.name) {
        return Err(Error::Invalid(
            "a model with this name already exists".into(),
        ));
    }
    for target in &spec.targets {
        if !models.contains_key(&target.model) {
            return Err(Error::Invalid(format!(
                "target model {} is not available",
                target.model
            )));
        }
    }
    Ok(ResolvedRoute {
        name: resource.name.clone(),
        strategy: spec.strategy,
        targets: spec
            .targets
            .into_iter()
            .map(|target| ResolvedTarget {
                pricing: models.get(&target.model).and_then(|m| m.pricing),
                model: target.model,
                weight: target.weight,
            })
            .collect(),
        retries: spec.retries,
        cooldown: Duration::from_millis(spec.cooldown_ms),
    })
}
