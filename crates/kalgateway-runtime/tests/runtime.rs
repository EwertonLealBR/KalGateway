use kalgateway_core::ResourceKind;
use kalgateway_crypto::{sha256_hex, MasterKey};
use kalgateway_runtime::build;
use kalgateway_store::{KalStore, LibsqlStore, NewApiKey, StoreTarget};
use serde_json::json;

const MASTER: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

async fn open(dir: &tempfile::TempDir) -> LibsqlStore {
    let path = dir.path().join("kalgateway.db");
    let store = LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open local store");
    store.migrate().await.expect("migrate");
    store
}

#[tokio::test]
async fn resolves_models_credentials_and_caller_keys() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    let master = MasterKey::from_hex(MASTER).expect("master key");

    store
        .upsert_resource(
            ResourceKind::ProviderKey,
            "openai-main",
            json!({ "provider": "openai" }),
            "test",
        )
        .await
        .expect("provider key");
    store
        .put_provider_secret(
            "openai-main",
            &master.seal("sk-upstream").expect("seal"),
            "env",
            "test",
        )
        .await
        .expect("secret");
    store
        .upsert_resource(
            ResourceKind::Model,
            "alpha",
            json!({ "provider_key": "openai-main", "upstream_model": "gpt-4o-mini" }),
            "test",
        )
        .await
        .expect("model");
    store
        .create_api_key(
            NewApiKey {
                name: "dev",
                key_hash: &sha256_hex("ki_plain"),
                key_prefix: "ki_plain",
                allowed_models: &[],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("api key");

    let runtime = build(&store, Some(&master)).await.expect("build");

    assert!(runtime.warnings.is_empty(), "{:?}", runtime.warnings);
    let (model, key) = runtime.resolve("alpha").expect("resolved model");
    assert_eq!(model.upstream_model, "gpt-4o-mini");
    assert_eq!(key.base_url, "https://api.openai.com/v1");
    assert_eq!(key.secret, "sk-upstream");

    let caller = runtime
        .caller_key(&sha256_hex("ki_plain"))
        .expect("caller key");
    assert_eq!(caller.name, "dev");
    assert!(!caller.allows("anything"));
    assert!(!caller.allows_mcp_server("search"));
    assert!(!caller.allows_a2a_agent("agent"));
    assert!(runtime.caller_key(&sha256_hex("ki_wrong")).is_none());
}

#[tokio::test]
async fn skips_models_whose_credentials_are_missing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    let master = MasterKey::from_hex(MASTER).expect("master key");

    store
        .upsert_resource(
            ResourceKind::Model,
            "orphan",
            json!({ "provider_key": "missing", "upstream_model": "gpt-4o" }),
            "test",
        )
        .await
        .expect("model");

    let runtime = build(&store, Some(&master)).await.expect("build");
    assert!(runtime.models.is_empty());
    assert_eq!(runtime.warnings.len(), 1);
    assert!(
        runtime.warnings[0].contains("orphan"),
        "{:?}",
        runtime.warnings
    );
}

#[tokio::test]
async fn drops_revoked_expired_and_restricted_caller_keys() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    let master = MasterKey::from_hex(MASTER).expect("master key");

    let past = "2000-01-01T00:00:00Z".to_string();
    let future = "2999-01-01T00:00:00Z".to_string();

    store
        .create_api_key(
            NewApiKey {
                name: "expired",
                key_hash: &sha256_hex("ki_expired"),
                key_prefix: "ki_exp",
                allowed_models: &[],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: Some(&past),
            },
            "test",
        )
        .await
        .expect("expired");
    store
        .create_api_key(
            NewApiKey {
                name: "live",
                key_hash: &sha256_hex("ki_live"),
                key_prefix: "ki_live",
                allowed_models: &["alpha".to_string()],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: Some(&future),
            },
            "test",
        )
        .await
        .expect("live");
    let revoked = store
        .create_api_key(
            NewApiKey {
                name: "revoked",
                key_hash: &sha256_hex("ki_revoked"),
                key_prefix: "ki_rev",
                allowed_models: &[],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("revoked");
    store
        .revoke_api_key(&revoked.id, "test")
        .await
        .expect("revoke");

    let runtime = build(&store, Some(&master)).await.expect("build");

    assert!(runtime.caller_key(&sha256_hex("ki_expired")).is_none());
    assert!(runtime.caller_key(&sha256_hex("ki_revoked")).is_none());
    let live = runtime
        .caller_key(&sha256_hex("ki_live"))
        .expect("live key");
    assert!(live.allows("alpha"));
    assert!(!live.allows("beta"));
}

#[tokio::test]
async fn secrets_stay_closed_without_a_master_key() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    let master = MasterKey::from_hex(MASTER).expect("master key");

    store
        .upsert_resource(
            ResourceKind::ProviderKey,
            "openai-main",
            json!({ "provider": "openai" }),
            "test",
        )
        .await
        .expect("provider key");
    store
        .put_provider_secret(
            "openai-main",
            &master.seal("sk").expect("seal"),
            "env",
            "test",
        )
        .await
        .expect("secret");

    let runtime = build(&store, None).await.expect("build");
    assert!(runtime.provider_keys.is_empty());
    assert!(
        runtime.warnings[0].contains("KALGATEWAY_MASTER_KEY"),
        "{:?}",
        runtime.warnings
    );
}

#[tokio::test]
async fn expiry_is_checked_on_lookup_without_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let hash = sha256_hex("ki_temporary");
    store
        .create_api_key(
            NewApiKey {
                name: "temporary",
                key_hash: &hash,
                key_prefix: "ki_temp",
                allowed_models: &[],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: Some("2999-01-01T00:00:00Z"),
            },
            "test",
        )
        .await
        .unwrap();
    let mut runtime = build(&store, None).await.unwrap();
    assert!(runtime.caller_key(&hash).is_some());
    // Move the deadline past the clock without sleeping or rebuilding.
    runtime.caller_keys.get_mut(&hash).unwrap().expires_at = Some(jiff::Timestamp::now());
    assert!(runtime.caller_key(&hash).is_none());
}

#[tokio::test]
async fn reload_rejects_a_revision_that_changed_during_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    let old = store.revision().await.unwrap();
    store
        .upsert_resource(
            ResourceKind::LimitPolicy,
            "device",
            json!({"requests_per_minute":5}),
            "test",
        )
        .await
        .unwrap();
    let stale = kalgateway_runtime::build_at_revision(&store, None, old).await;
    assert!(matches!(stale, Err(kalgateway_core::Error::Conflict(_))));
    let revision = store.revision().await.unwrap();
    let (runtime, snapshot) = kalgateway_runtime::build_at_revision(&store, None, revision)
        .await
        .unwrap();
    assert_eq!(snapshot.revision(), runtime.revision);
    assert_eq!(snapshot.loaded_at(), runtime.loaded_at);
    assert!(runtime.limit_policies.contains_key("device"));
}
