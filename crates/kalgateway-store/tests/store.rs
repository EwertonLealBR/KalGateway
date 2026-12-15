use kalgateway_core::ResourceKind;
use kalgateway_store::{ChangeOp, KalStore, LibsqlStore, StoreTarget};
use serde_json::json;

async fn open(dir: &tempfile::TempDir) -> LibsqlStore {
    let path = dir.path().join("kalgateway.db");
    LibsqlStore::open(&StoreTarget::Local {
        path: path.to_string_lossy().into_owned(),
    })
    .await
    .expect("open local store")
}

#[tokio::test]
async fn migrations_are_idempotent_and_versioned() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;

    assert_eq!(store.schema_version().await.expect("version"), 0);
    assert_eq!(store.migrate().await.expect("migrate"), 6);
    assert_eq!(store.migrate().await.expect("migrate again"), 6);
    assert_eq!(store.schema_version().await.expect("version"), 6);
    store.health().await.expect("health");
}

#[tokio::test]
async fn resource_lifecycle_bumps_revision_and_records_changes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    store.migrate().await.expect("migrate");

    assert_eq!(store.revision().await.expect("revision"), 0);
    assert!(store.list_resources().await.expect("list").is_empty());

    let created = store
        .upsert_resource(
            ResourceKind::Model,
            "alpha",
            json!({ "provider": "openai", "model_name": "gpt-4o-mini" }),
            "test",
        )
        .await
        .expect("create");
    assert_eq!(created.revision, 1);

    let updated = store
        .upsert_resource(
            ResourceKind::Model,
            "alpha",
            json!({ "provider": "openai", "model_name": "gpt-4o" }),
            "test",
        )
        .await
        .expect("update");
    assert_eq!(updated.id, created.id, "identity is stable across updates");
    assert_eq!(updated.created_at, created.created_at);
    assert_eq!(updated.revision, 2);

    let listed = store.list_resources().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].spec["model_name"], json!("gpt-4o"));
    assert_eq!(store.revision().await.expect("revision"), 2);

    let changes = store.changes_since(0, 10).await.expect("changes");
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|c| c.op == ChangeOp::Upsert));
    assert_eq!(changes[1].revision, 2);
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

    let changes = store.changes_since(2, 10).await.expect("changes");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].op, ChangeOp::Delete);
}

#[tokio::test]
async fn deleting_a_missing_resource_is_not_found() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    store.migrate().await.expect("migrate");

    let err = store
        .delete_resource(ResourceKind::Guardrail, "nope", "test")
        .await
        .expect_err("missing resource");
    assert!(err.to_string().contains("not found"), "{err}");
}

#[tokio::test]
async fn invalid_names_are_rejected_before_any_write() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = open(&dir).await;
    store.migrate().await.expect("migrate");

    let err = store
        .upsert_resource(ResourceKind::Model, "  ", json!({}), "test")
        .await
        .expect_err("invalid name");
    assert!(err.to_string().contains("invalid"), "{err}");
    assert_eq!(store.revision().await.expect("revision"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_caps_are_atomic_and_survive_reopening_and_rollover() {
    use kalgateway_core::budget::{Budget, BudgetScope, BudgetSpec, Windows};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(&dir).await);
    store.migrate().await.unwrap();
    let other = Arc::new(open(&dir).await);
    let at = |s: &str| Windows::at(s.parse().unwrap());
    let today = at("2024-03-30T12:00:00Z");
    let mut tasks = vec![];
    for i in 0..20 {
        let conn = if i % 2 == 0 {
            store.clone()
        } else {
            other.clone()
        };
        tasks.push(tokio::spawn(async move {
            let spec = BudgetSpec {
                scope: BudgetScope::Team,
                caller_key_ids: vec!["dev".into()],
                daily_micros: None,
                weekly_micros: Some(1),
                monthly_micros: Some(2),
            };
            let spec = Arc::new(spec);
            let budgets = [
                Budget {
                    name: format!("device-{i}"),
                    spec: spec.clone(),
                },
                Budget {
                    name: "team".into(),
                    spec,
                },
            ];
            conn.reserve_budget(&budgets, today, 100).await.unwrap()
        }));
    }
    let mut accepted = 0;
    for t in tasks {
        accepted += usize::from(t.await.unwrap());
    }
    assert_eq!(accepted, 10);
    drop((store, other));
    let store = open(&dir).await;
    let totals = store.budget_usage(today).await.unwrap();
    assert_eq!(totals.len(), 11);
    assert_eq!(totals["team"], [1000, 1000, 1000]);
    store
        .adjust_budget(&["team".into()], today.daily, -1)
        .await
        .unwrap();
    assert_eq!(
        store
            .budget_usage(at("2024-03-31T00:00:00Z"))
            .await
            .unwrap()["team"],
        [0, 999, 999]
    );
    assert!(store
        .budget_usage(at("2024-04-01T00:00:00Z"))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn shared_limits_survive_reopen() {
    use kalgateway_store::WindowDecision::*;
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    db.migrate().await.unwrap();
    assert_eq!(
        db.check_window("key", "alpha", 10, Some(1), None)
            .await
            .unwrap(),
        Allow
    );
    drop(db);
    let db = open(&dir).await;
    assert_eq!(
        db.check_window("key", "alpha", 10, Some(1), None)
            .await
            .unwrap(),
        Requests
    );
    assert_eq!(
        db.check_window("key", "alpha", 11, Some(1), None)
            .await
            .unwrap(),
        Allow
    );
}

#[tokio::test]
async fn migration_distinguishes_legacy_grants_from_explicit_denials_on_replay() {
    use kalgateway_store::MIGRATIONS;
    let dir = tempfile::tempdir().unwrap();
    let db = libsql::Builder::new_local(dir.path().join("kalgateway.db"))
        .build()
        .await
        .unwrap();
    let conn = db.connect().unwrap();
    for (_, sql) in &MIGRATIONS[..5] {
        conn.execute_batch(sql).await.unwrap();
    }
    conn.execute_batch(
        r#"
        UPDATE meta SET value='5' WHERE key='schema_version';
        INSERT INTO api_keys(id,name,key_hash,key_prefix,allowed_models,created_at)
        VALUES ('one','old','hash1','prefix','[]','2026-01-01'),
               ('two','restricted','hash2','prefix','["alpha","*"]','2026-01-01');
        INSERT INTO api_key_mcp_servers VALUES ('two','*');
        INSERT INTO api_key_a2a_agents VALUES ('two','agent');
        INSERT INTO resources (id,kind,name,spec,revision,created_at,updated_at) VALUES
        ('r','mcp_server','old','{"url":"http://localhost/mcp"}',1,'2026-01-01','2026-01-01');
    "#,
    )
    .await
    .unwrap();
    let store = open(&dir).await;
    store.migrate().await.unwrap();
    let keys = store.list_api_keys().await.unwrap();
    let old = keys.iter().find(|k| k.id == "one").unwrap();
    assert_eq!(old.allowed_models, ["*"]);
    assert_eq!(old.allowed_mcp_servers, ["*"]);
    assert_eq!(old.allowed_a2a_agents, ["*"]);
    let restricted = keys.iter().find(|k| k.id == "two").unwrap();
    assert_eq!(restricted.allowed_models, ["alpha"]);
    assert!(restricted.allowed_mcp_servers.is_empty());
    assert_eq!(restricted.allowed_a2a_agents, ["agent"]);
    assert_eq!(
        store.list_resources().await.unwrap()[0].spec["allowed_tools"],
        json!(["*"])
    );
    conn.execute_batch(
        "UPDATE meta SET value='5' WHERE key='schema_version';
        UPDATE api_keys SET allowed_models='[]'; DELETE FROM api_key_mcp_servers;",
    )
    .await
    .unwrap();
    store.migrate().await.unwrap();
    assert!(store
        .list_api_keys()
        .await
        .unwrap()
        .iter()
        .all(|k| k.allowed_models.is_empty() && k.allowed_mcp_servers.is_empty()));
}

#[tokio::test]
async fn multi_statement_usage_batches_roll_back_together_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir).await;
    store.migrate().await.unwrap();
    let db = libsql::Builder::new_local(dir.path().join("kalgateway.db"))
        .build()
        .await
        .unwrap();
    let conn = db.connect().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_late BEFORE INSERT ON usage_events
        WHEN NEW.id = '75' BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
    )
    .await
    .unwrap();
    let events: Vec<_> = (0..120)
        .map(|i| kalgateway_store::UsageEvent {
            id: i.to_string(),
            request_id: format!("req-{i}"),
            at: "2026-01-01T00:00:00Z".into(),
            api_key_id: None,
            model_id: None,
            provider: None,
            upstream_model: None,
            input_tokens: Some(i),
            output_tokens: None,
            cached_tokens: None,
            cost_micros: None,
            status: "200".into(),
            latency_ms: None,
            error: None,
        })
        .collect();
    assert!(store.insert_usage_events(&events).await.is_err());
    assert!(store.usage_events(120).await.unwrap().is_empty());
    conn.execute("DROP TRIGGER fail_late", ()).await.unwrap();
    assert_eq!(store.insert_usage_events(&events).await.unwrap(), 120);
    assert_eq!(store.insert_usage_events(&events).await.unwrap(), 0);
    let rows = store.usage_events(120).await.unwrap();
    assert_eq!(rows.len(), 120);
    for row in rows {
        assert_eq!(row.input_tokens.unwrap().to_string(), row.id);
    }
}
