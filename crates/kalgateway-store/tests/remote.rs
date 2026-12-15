//! The remote store target, over HTTP against a stand-in Hrana server.
//!
//! The stand-in is a local libSQL file behind the two endpoints the libSQL
//! remote client calls, so these tests drive the real client, the real protocol
//! and the real SQL — everything except a Turso server itself.

mod support;

use kalgateway_core::{Error, ResourceKind};
use kalgateway_store::{ChangeOp, KalStore, LibsqlStore, NewApiKey, StoreTarget, UsageEvent};
use serde_json::{json, Value};

use support::hrana::HranaStub;

const TOKEN: &str = "stand-in-token";

async fn stub(dir: &tempfile::TempDir) -> HranaStub {
    HranaStub::start(&dir.path().join("remote.db"), TOKEN).await
}

async fn remote(stub: &HranaStub) -> LibsqlStore {
    LibsqlStore::open(&StoreTarget::Remote {
        url: stub.url().to_string(),
        auth_token: stub.token().to_string(),
    })
    .await
    .expect("open the remote store")
}

fn model(upstream_model: &str) -> Value {
    json!({ "provider_key": "main", "upstream_model": upstream_model })
}

fn usage_event(id: &str) -> UsageEvent {
    UsageEvent {
        id: id.to_string(),
        at: "2026-01-01T00:00:00Z".to_string(),
        request_id: format!("req-{id}"),
        api_key_id: Some("key-1".to_string()),
        model_id: Some("alpha".to_string()),
        provider: Some("openai_compatible".to_string()),
        upstream_model: Some("llama-3.3-70b".to_string()),
        input_tokens: Some(10),
        output_tokens: Some(20),
        cached_tokens: None,
        cost_micros: Some(42),
        status: "200".to_string(),
        latency_ms: Some(120),
        error: None,
    }
}

#[tokio::test]
async fn a_remote_store_runs_the_whole_contract() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = stub(&dir).await;
    let store = remote(&stub).await;

    assert_eq!(store.schema_version().await.expect("version"), 0);
    assert_eq!(store.migrate().await.expect("migrate"), 6);
    assert_eq!(store.migrate().await.expect("migrate again"), 6);
    assert_eq!(store.schema_version().await.expect("version"), 6);
    store.health().await.expect("health");

    let created = store
        .upsert_resource(ResourceKind::Model, "alpha", model("gpt-4o-mini"), "test")
        .await
        .expect("create");
    assert_eq!(created.revision, 1);
    let updated = store
        .upsert_resource(ResourceKind::Model, "alpha", model("gpt-4o"), "test")
        .await
        .expect("update");
    assert_eq!(updated.id, created.id, "identity is stable across updates");
    assert_eq!(updated.created_at, created.created_at);
    assert_eq!(updated.revision, 2);

    let listed = store.list_resources().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].spec["upstream_model"], json!("gpt-4o"));
    assert_eq!(store.revision().await.expect("revision"), 2);

    let changes = store.changes_since(0, 10).await.expect("changes");
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|change| change.op == ChangeOp::Upsert));
    assert!(store
        .changes_since(2, 10)
        .await
        .expect("changes")
        .is_empty());

    store
        .delete_resource(ResourceKind::Model, "alpha", "test")
        .await
        .expect("delete");
    assert!(store.list_resources().await.expect("list").is_empty());
    assert_eq!(store.revision().await.expect("revision"), 3);
    assert_eq!(
        store.changes_since(2, 10).await.expect("changes")[0].op,
        ChangeOp::Delete
    );

    let allowed = vec!["alpha".to_string()];
    let key = store
        .create_api_key(
            NewApiKey {
                name: "dev",
                key_hash: "hash-1",
                key_prefix: "ki_abcd",
                allowed_models: &allowed,
                allowed_mcp_servers: &[],
                allowed_a2a_agents: &[],
                limit_policy: Some("small"),
                expires_at: None,
            },
            "test",
        )
        .await
        .expect("create key");
    let keys = store.list_api_keys().await.expect("keys");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].allowed_models, allowed);
    assert_eq!(keys[0].limit_policy.as_deref(), Some("small"));
    assert!(keys[0].revoked_at.is_none());
    store.revoke_api_key(&key.id, "test").await.expect("revoke");
    assert!(store.list_api_keys().await.expect("keys")[0]
        .revoked_at
        .is_some());

    store
        .put_provider_secret("main", "sealed-1", "env", "test")
        .await
        .expect("put secret");
    store
        .put_provider_secret("main", "sealed-2", "env", "test")
        .await
        .expect("replace secret");
    let secrets = store.list_provider_secrets().await.expect("secrets");
    assert_eq!(secrets.len(), 1, "replacing keeps a single row");
    assert_eq!(secrets[0].ciphertext, "sealed-2");
    store
        .delete_provider_secret("main", "test")
        .await
        .expect("delete secret");
    assert!(store
        .list_provider_secrets()
        .await
        .expect("secrets")
        .is_empty());
}

#[tokio::test]
async fn a_second_store_sees_what_the_first_wrote() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = stub(&dir).await;

    let writer = remote(&stub).await;
    writer.migrate().await.expect("migrate");
    let reader = remote(&stub).await;
    assert_eq!(reader.schema_version().await.expect("version"), 6);
    assert_eq!(reader.revision().await.expect("revision"), 0);

    writer
        .upsert_resource(ResourceKind::Model, "alpha", model("gpt-4o-mini"), "test")
        .await
        .expect("create");
    assert_eq!(reader.revision().await.expect("revision"), 1);
    assert_eq!(reader.list_resources().await.expect("list").len(), 1);
    assert_eq!(reader.changes_since(0, 10).await.expect("changes").len(), 1);

    reader
        .upsert_resource(
            ResourceKind::Guardrail,
            "pii",
            json!({ "input": [{ "name": "email", "matcher": "email", "action": "redact" }] }),
            "test",
        )
        .await
        .expect("create");
    assert_eq!(writer.revision().await.expect("revision"), 2);
    assert_eq!(writer.list_resources().await.expect("list").len(), 2);
}

#[tokio::test]
async fn a_wrong_token_is_refused_by_the_first_statement() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = stub(&dir).await;

    let store = LibsqlStore::open(&StoreTarget::Remote {
        url: stub.url().to_string(),
        auth_token: "not-the-token".to_string(),
    })
    .await
    .expect("opening does not talk to the server");
    let err = store
        .health()
        .await
        .expect_err("the server refuses the token");
    assert!(err.to_string().contains("401"), "{err}");
}

#[tokio::test]
async fn a_server_that_is_not_there_fails_the_first_statement() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    drop(listener);

    let store = LibsqlStore::open(&StoreTarget::Remote {
        url,
        auth_token: TOKEN.to_string(),
    })
    .await
    .expect("opening does not talk to the server");
    let err = store.health().await.expect_err("nothing is listening");
    assert!(matches!(err, Error::Store(_)), "{err}");
}

#[tokio::test]
async fn a_write_that_rolls_back_leaves_the_revision_alone() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = stub(&dir).await;
    let store = remote(&stub).await;
    store.migrate().await.expect("migrate");

    let err = store
        .delete_resource(ResourceKind::Model, "missing", "test")
        .await
        .expect_err("not found");
    assert!(err.to_string().contains("not found"), "{err}");
    let err = store
        .revoke_api_key("no-such-key", "test")
        .await
        .expect_err("not found");
    assert!(err.to_string().contains("not found"), "{err}");

    assert_eq!(store.revision().await.expect("revision"), 0);
    assert!(store
        .changes_since(0, 10)
        .await
        .expect("changes")
        .is_empty());
}

#[tokio::test]
async fn usage_events_are_written_a_few_statements_at_a_time() {
    let dir = tempfile::tempdir().expect("temp dir");
    let stub = stub(&dir).await;
    let store = remote(&stub).await;
    store.migrate().await.expect("migrate");

    let events: Vec<UsageEvent> = (0..120)
        .map(|index| usage_event(&format!("evt-{index}")))
        .collect();
    let before = stub.requests();
    assert_eq!(
        store.insert_usage_events(&events).await.expect("usage"),
        120
    );
    let round_trips = stub.requests() - before;
    assert!(
        round_trips <= 10,
        "120 events cost {round_trips} round trips"
    );
    assert_eq!(
        store.insert_usage_events(&events).await.expect("again"),
        0,
        "the same ids insert nothing"
    );

    let stored = store.usage_events(500).await.expect("stored");
    assert_eq!(stored.len(), 120);
    let one = stored
        .iter()
        .find(|event| event.id == "evt-7")
        .expect("evt-7");
    assert_eq!(one.request_id, "req-evt-7");
    assert_eq!(one.model_id.as_deref(), Some("alpha"));
    assert_eq!(one.provider.as_deref(), Some("openai_compatible"));
    assert_eq!(one.upstream_model.as_deref(), Some("llama-3.3-70b"));
    assert_eq!(one.input_tokens, Some(10));
    assert_eq!(one.output_tokens, Some(20));
    assert_eq!(one.cost_micros, Some(42));
    assert_eq!(one.latency_ms, Some(120));
    assert_eq!(one.cached_tokens, None);
    assert_eq!(one.error, None);
}

#[tokio::test]
async fn remote_budget_reservations_are_shared_by_gateways() {
    use kalgateway_core::budget::{Budget, BudgetSpec, Windows};
    let dir = tempfile::tempdir().unwrap();
    let stub = stub(&dir).await;
    let first = remote(&stub).await;
    first.migrate().await.unwrap();
    let second = remote(&stub).await;
    let spec: BudgetSpec = serde_json::from_value(
        json!({"scope":"team","caller_key_ids":["first","second"],"daily_micros":1}),
    )
    .unwrap();
    let budgets = [Budget {
        name: "lab".into(),
        spec: spec.into(),
    }];
    let w = Windows::now();
    assert!(first.reserve_budget(&budgets, w, 800).await.unwrap());
    assert!(!second.reserve_budget(&budgets, w, 201).await.unwrap());
    second
        .adjust_budget(&["lab".into()], w.daily, -200)
        .await
        .unwrap();
    assert!(first.reserve_budget(&budgets, w, 400).await.unwrap());
    assert_eq!(second.budget_usage(w).await.unwrap()["lab"], [1000; 3]);
}

#[tokio::test]
async fn two_gateways_share_one_atomic_window_and_daily_rollups() {
    use kalgateway_store::WindowDecision::*;
    let dir = tempfile::tempdir().unwrap();
    let stub = stub(&dir).await;
    let a = remote(&stub).await;
    a.migrate().await.unwrap();
    let b = remote(&stub).await;
    let (x, y) = tokio::join!(
        a.check_window("key", "model", 1, Some(1), None),
        b.check_window("key", "model", 1, Some(1), None)
    );
    assert!(matches!(
        (x.unwrap(), y.unwrap()),
        (Allow, Requests) | (Requests, Allow)
    ));
    assert_eq!(
        b.check_window("key", "model", 2, Some(1), None)
            .await
            .unwrap(),
        Allow
    );
    a.add_tokens("key", "model", 2, 33).await.unwrap();
    assert_eq!(
        b.check_window("key", "model", 2, None, Some(33))
            .await
            .unwrap(),
        Tokens
    );
    assert_eq!(
        a.check_window("key", "second", 2, Some(1), None)
            .await
            .unwrap(),
        Allow
    );
    a.expire_windows(3).await.unwrap();
    assert_eq!(
        b.check_window("key", "model", 2, None, Some(33))
            .await
            .unwrap(),
        Allow
    );

    let mut unpriced = usage_event("b");
    unpriced.cost_micros = None;
    a.insert_usage_events(&[usage_event("a"), unpriced])
        .await
        .unwrap();
    assert_eq!(
        b.compact_usage("2026-01-02", "2025-12-01").await.unwrap(),
        2
    );
    assert!(a.usage_events(10).await.unwrap().is_empty());
    a.insert_usage_events(&[usage_event("late")]).await.unwrap();
    assert_eq!(
        b.compact_usage("2026-01-02", "2025-12-01").await.unwrap(),
        1
    );
    assert_eq!(
        a.daily_usage(10).await.unwrap(),
        vec![json!({
            "day":"2026-01-01","api_key_id":"key-1","model":"alpha","status":"200",
            "requests":3,"input_tokens":30,"output_tokens":60,"cost_micros":84,"priced":2,"reported":3
        })]
    );
    a.compact_usage("2026-01-03", "2026-01-02").await.unwrap();
    assert!(b.daily_usage(10).await.unwrap().is_empty());
    assert_eq!(a.revision().await.unwrap(), 0);
}
