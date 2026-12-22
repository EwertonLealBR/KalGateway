//! Control-plane storage for KalGateway, backed by Turso (libSQL).
//!
//! The store is the source of truth for every dynamic resource. The request
//! path uses a snapshot for configuration and the store for spending and batch ownership.

mod hrana;
mod libsql_store;
mod migrations;
mod session;

pub use libsql_store::LibsqlStore;
pub use migrations::MIGRATIONS;

use async_trait::async_trait;
use kalgateway_core::{Resource, ResourceKind, Result};

#[derive(Clone, Debug)]
pub struct BatchObject {
    pub caller: String,
    pub kind: String,
    pub id: String,
    pub model: String,
    pub binding: String,
    pub endpoint: String,
}

/// A change recorded in the store changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub revision: u64,
    pub resource_id: String,
    pub kind: ResourceKind,
    pub op: ChangeOp,
    pub actor: String,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOp {
    Upsert,
    Delete,
}

impl ChangeOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            ChangeOp::Upsert => "upsert",
            ChangeOp::Delete => "delete",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "upsert" => Some(ChangeOp::Upsert),
            "delete" => Some(ChangeOp::Delete),
            _ => None,
        }
    }
}

/// What to store when a caller key is created.
#[derive(Debug, Clone, Copy)]
pub struct NewApiKey<'a> {
    pub name: &'a str,
    pub key_hash: &'a str,
    pub key_prefix: &'a str,
    pub allowed_models: &'a [String],
    /// Names of the mcp_server resources the key may reach. Empty denies access. A single star allows all.
    pub allowed_mcp_servers: &'a [String],
    /// Names of the a2a_agent resources the key may reach. Empty denies access. A single star allows all.
    pub allowed_a2a_agents: &'a [String],
    /// Name of the limit_policy resource that governs the key, if any.
    pub limit_policy: Option<&'a str>,
    pub expires_at: Option<&'a str>,
}

/// A caller credential. Only the hash of the key is ever stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKeyRecord {
    pub id: String,
    pub name: String,
    pub key_hash: String,
    pub key_prefix: String,
    /// Empty denies access. A single star allows all.
    pub allowed_models: Vec<String>,
    /// Empty denies access. A single star allows all.
    pub allowed_mcp_servers: Vec<String>,
    /// Empty denies access. A single star allows all.
    pub allowed_a2a_agents: Vec<String>,
    /// Name of the limit_policy resource that governs this key, if any.
    pub limit_policy: Option<String>,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

/// One completed or failed upstream call. Append-only; never configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UsageEvent {
    pub id: String,
    pub at: String,
    pub request_id: String,
    pub api_key_id: Option<String>,
    /// The client-facing model or routing model name.
    pub model_id: Option<String>,
    pub provider: Option<String>,
    pub upstream_model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    /// Cost in USD micros, when the model has a price.
    pub cost_micros: Option<u64>,
    /// The upstream status as text, or "error" when the call never got one.
    pub status: String,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

/// What to store when a console account is created.
#[derive(Debug, Clone, Copy)]
pub struct NewUser<'a> {
    pub username: &'a str,
    pub password_hash: &'a str,
    /// The account has to change its password before it can do anything else.
    pub must_change_password: bool,
    /// The account is the demo account a fresh gateway starts with.
    pub is_demo: bool,
}

/// A console account. Only the hash of the password is ever stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub must_change_password: bool,
    pub is_demo: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// An upstream credential, sealed under the master key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSecret {
    pub name: String,
    pub ciphertext: String,
    pub kek_id: String,
}

/// Where the store lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreTarget {
    /// A local database file; no external service.
    Local { path: String },
    /// An over-the-wire connection to a remote database.
    Remote { url: String, auth_token: String },
    /// A local replica: reads are local, writes go to a remote primary.
    Replica {
        path: String,
        url: String,
        auth_token: String,
        sync_interval_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowDecision {
    Allow,
    Requests,
    Tokens,
}

/// The storage contract every KalGateway deployment depends on.
#[async_trait]
pub trait KalStore: Send + Sync + 'static {
    async fn check_window(
        &self,
        caller: &str,
        subject: &str,
        minute: i64,
        requests: Option<u64>,
        tokens: Option<u64>,
    ) -> Result<WindowDecision>;
    async fn add_tokens(&self, caller: &str, subject: &str, minute: i64, tokens: u64)
        -> Result<()>;
    async fn expire_windows(&self, before: i64) -> Result<()>;
    async fn compact_usage(&self, raw_before: &str, daily_before: &str) -> Result<u64>;
    async fn daily_usage(&self, limit: u32) -> Result<Vec<serde_json::Value>>;
    async fn save_batch_object(&self, object: &BatchObject) -> Result<()>;
    async fn batch_object(&self, caller: &str, kind: &str, id: &str)
        -> Result<Option<BatchObject>>;
    /// Atomically precharge every applicable budget, or none of them.
    async fn reserve_budget(
        &self,
        budgets: &[kalgateway_core::budget::Budget],
        windows: kalgateway_core::budget::Windows,
        nanos: i64,
    ) -> Result<bool>;
    async fn adjust_budget(&self, names: &[String], day: i64, delta: i64) -> Result<()>;
    /// Daily, weekly and monthly spend in nanodollars, including holds.
    async fn budget_usage(
        &self,
        windows: kalgateway_core::budget::Windows,
    ) -> Result<std::collections::HashMap<String, [i64; 3]>>;
    /// Apply pending migrations and return the resulting schema version.
    async fn migrate(&self) -> Result<u64>;
    /// Current schema version, or 0 when the store is empty.
    async fn schema_version(&self) -> Result<u64>;
    /// Cheap round trip that proves the store is reachable.
    async fn health(&self) -> Result<()>;
    /// Revision of the latest committed change.
    async fn revision(&self) -> Result<u64>;
    /// Every live resource, ordered by kind and name.
    async fn list_resources(&self) -> Result<Vec<Resource>>;
    /// Changes committed after the given revision, oldest first.
    async fn changes_since(&self, revision: u64, limit: u32) -> Result<Vec<Change>>;
    /// Create or replace a resource by kind and name.
    async fn upsert_resource(
        &self,
        kind: ResourceKind,
        name: &str,
        spec: serde_json::Value,
        actor: &str,
    ) -> Result<Resource>;
    /// Soft-delete a resource by kind and name.
    async fn delete_resource(&self, kind: ResourceKind, name: &str, actor: &str) -> Result<()>;

    /// Every caller key, including revoked ones.
    async fn list_api_keys(&self) -> Result<Vec<ApiKeyRecord>>;
    /// Store a caller key by hash. The plaintext never reaches the store.
    async fn create_api_key(&self, key: NewApiKey<'_>, actor: &str) -> Result<ApiKeyRecord>;
    /// Revoke a caller key by id.
    async fn revoke_api_key(&self, id: &str, actor: &str) -> Result<()>;

    /// Every sealed upstream credential.
    async fn list_provider_secrets(&self) -> Result<Vec<ProviderSecret>>;
    /// Create or replace the sealed credential for a provider key name.
    async fn put_provider_secret(
        &self,
        name: &str,
        ciphertext: &str,
        kek_id: &str,
        actor: &str,
    ) -> Result<()>;
    /// Remove the sealed credential for a provider key name.
    async fn delete_provider_secret(&self, name: &str, actor: &str) -> Result<()>;

    /// Every console account, oldest first.
    async fn list_users(&self) -> Result<Vec<UserRecord>>;
    /// One console account by username, when it exists.
    async fn user_by_name(&self, username: &str) -> Result<Option<UserRecord>>;
    /// Create a console account. A username already taken is a conflict.
    async fn create_user(&self, user: NewUser<'_>) -> Result<UserRecord>;
    /// Replace an account's username and password hash, and clear the flags
    /// that mark it as a demo account still on its first password.
    async fn set_credentials(&self, id: &str, username: &str, password_hash: &str) -> Result<()>;
    /// Open a session for an account, dropping the sessions that have ended.
    /// `now` and `expires_at` are Unix seconds.
    async fn create_session(
        &self,
        token_hash: &str,
        user_id: &str,
        now: i64,
        expires_at: i64,
    ) -> Result<()>;
    /// The account a session belongs to, while the session has not ended.
    async fn session_user(&self, token_hash: &str, now: i64) -> Result<Option<UserRecord>>;
    /// Close one session.
    async fn delete_session(&self, token_hash: &str) -> Result<()>;
    /// Close every other session of an account. Returns how many were closed.
    async fn delete_other_sessions(&self, user_id: &str, keep: &str) -> Result<u64>;

    /// Append usage events. This is not configuration, so the revision does
    /// not move and no changelog entry is written. Returns rows inserted.
    async fn insert_usage_events(&self, events: &[UsageEvent]) -> Result<u64>;
    /// The most recent usage events, newest first.
    async fn usage_events(&self, limit: u32) -> Result<Vec<UsageEvent>>;
    async fn usage_by_request(&self, request_id: &str, limit: u32) -> Result<Vec<UsageEvent>>;
}
