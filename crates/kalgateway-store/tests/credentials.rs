use kalgateway_store::{ChangeOp, KalStore, LibsqlStore, NewApiKey, StoreTarget};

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
async fn caller_keys_are_stored_by_hash_and_revocable() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;

    let record = store
        .create_api_key(
            NewApiKey {
                name: "dev",
                key_hash: "hash-1",
                key_prefix: "ki_abcd",
                allowed_models: &["alpha".to_string()],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("create");
    assert_eq!(record.allowed_models, vec!["alpha".to_string()]);
    assert_eq!(store.revision().await.expect("revision"), 1);

    let listed = store.list_api_keys().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].key_hash, "hash-1");
    assert!(listed[0].revoked_at.is_none());

    store
        .revoke_api_key(&record.id, "test")
        .await
        .expect("revoke");
    assert_eq!(store.revision().await.expect("revision"), 2);
    let listed = store.list_api_keys().await.expect("list");
    assert!(
        listed[0].revoked_at.is_some(),
        "revoked keys stay for audit"
    );

    let err = store
        .revoke_api_key(&record.id, "test")
        .await
        .expect_err("already revoked");
    assert!(err.to_string().contains("not found"), "{err}");

    let changes = store.changes_since(0, 10).await.expect("changes");
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0].op, ChangeOp::Upsert);
    assert_eq!(changes[1].op, ChangeOp::Delete);
}

#[tokio::test]
async fn duplicate_key_hashes_are_rejected() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;

    let key = |name| NewApiKey {
        name,
        key_hash: "same-hash",
        key_prefix: "ki_a",
        allowed_models: &[],
        allowed_mcp_servers: &[],
        allowed_a2a_agents: &[],
        limit_policy: None,
        expires_at: None,
    };
    store
        .create_api_key(key("first"), "test")
        .await
        .expect("create");
    let err = store
        .create_api_key(key("second"), "test")
        .await
        .expect_err("duplicate hash");
    assert!(err.to_string().contains("store"), "{err}");
    assert_eq!(store.list_api_keys().await.expect("list").len(), 1);
}

#[tokio::test]
async fn caller_keys_carry_their_gateway_access_lists() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;

    let servers = vec!["search".to_string(), "files".to_string()];
    let agents = vec!["support".to_string()];
    let record = store
        .create_api_key(
            NewApiKey {
                name: "dev",
                key_hash: "hash-access",
                key_prefix: "ki_acc",
                allowed_models: &[],
                allowed_mcp_servers: &servers,
                allowed_a2a_agents: &agents,
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("create");
    assert_eq!(record.allowed_mcp_servers, servers);
    assert_eq!(record.allowed_a2a_agents, agents);

    // A list is read back sorted by name, so two gateways agree on its order.
    let mut sorted_servers = servers.clone();
    sorted_servers.sort();
    let listed = store.list_api_keys().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].allowed_mcp_servers, sorted_servers);
    assert_eq!(listed[0].allowed_a2a_agents, agents);

    let other = store
        .create_api_key(
            NewApiKey {
                name: "other",
                key_hash: "hash-other",
                key_prefix: "ki_oth",
                allowed_models: &[],
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("create");
    let listed = store.list_api_keys().await.expect("list");
    let first = listed
        .iter()
        .find(|key| key.id == record.id)
        .expect("first");
    let second = listed
        .iter()
        .find(|key| key.id == other.id)
        .expect("second");
    assert_eq!(
        first.allowed_mcp_servers, sorted_servers,
        "lists do not leak between keys"
    );
    assert!(second.allowed_mcp_servers.is_empty());
    assert!(second.allowed_a2a_agents.is_empty());

    let err = store
        .create_api_key(
            NewApiKey {
                name: "bad",
                key_hash: "hash-bad",
                key_prefix: "ki_bad",
                allowed_models: &[],
                allowed_mcp_servers: &[" leading-space".to_string()],
                allowed_a2a_agents: &[],
                limit_policy: None,
                expires_at: None,
            },
            "test",
        )
        .await
        .expect_err("an invalid server name is refused");
    assert!(err.to_string().contains("invalid"), "{err}");
}

#[tokio::test]
async fn provider_secrets_are_replaced_and_removed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;

    store
        .put_provider_secret("openai-main", "sealed-1", "env", "test")
        .await
        .expect("put");
    store
        .put_provider_secret("openai-main", "sealed-2", "env", "test")
        .await
        .expect("replace");

    let secrets = store.list_provider_secrets().await.expect("list");
    assert_eq!(secrets.len(), 1, "replacing keeps a single row");
    assert_eq!(secrets[0].ciphertext, "sealed-2");
    assert_eq!(store.revision().await.expect("revision"), 2);

    store
        .delete_provider_secret("openai-main", "test")
        .await
        .expect("delete");
    assert!(store
        .list_provider_secrets()
        .await
        .expect("list")
        .is_empty());

    let err = store
        .delete_provider_secret("openai-main", "test")
        .await
        .expect_err("already gone");
    assert!(err.to_string().contains("not found"), "{err}");
}
