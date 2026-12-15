use super::*;
use crate::app::{control_router, proxy_router, AppState};
use axum::{
    body::{to_bytes, Body},
    http::StatusCode,
    routing::post,
    Json,
};
use kalgateway_core::SnapshotHandle;
use kalgateway_obs::Metrics;
use kalgateway_runtime::RuntimeHandle;
use kalgateway_store::{KalStore, LibsqlStore, StoreTarget};
use tower::ServiceExt;
use trends::Signal;

const SCOPE: &str = "test-scope-view-only";
const ADMIN: &str = "test-admin";

async fn setup(advisor: Option<Advisor>) -> (SharedState, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        LibsqlStore::open(&StoreTarget::Local {
            path: dir.path().join("monitor.db").to_string_lossy().into(),
        })
        .await
        .unwrap(),
    );
    store.migrate().await.unwrap();
    let usage = UsageRecorder::spawn(store.clone(), 10, Duration::from_secs(1));
    let mut app = AppState::new(
        store,
        SnapshotHandle::default(),
        RuntimeHandle::default(),
        Arc::new(Metrics::new("test")),
        None,
    )
    .with_usage(usage.clone());
    app.monitor = Some(Arc::new(Monitor {
        node: "test-node".into(),
        scope_token: Some(SCOPE.into()),
        traffic: Traffic::default(),
        data: Mutex::default(),
        totals: usage.enable_totals(),
        config: WatchConfig {
            enabled: true,
            breaches: 1,
            ..Default::default()
        },
        advisor,
    }));
    (Arc::new(app), dir)
}

async fn invoke(
    router: &Router,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .uri(path)
        .method(if body.is_some() { "POST" } else { "GET" })
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
        .unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn rpc(method: &str, params: Value) -> Option<Value> {
    Some(json!({"jsonrpc":"2.0","id":"one","method":method,"params":params}))
}

#[tokio::test]
async fn scope_only_reads_aggregates_with_its_own_credential() {
    let (state, _dir) = setup(None).await;
    let router = control_router(state.clone(), ADMIN.into());
    let path = "/scope/mcp";
    for token in ["", ADMIN, "wrong"] {
        assert_eq!(
            invoke(&router, path, token, rpc("tools/list", json!({})))
                .await
                .0,
            401
        );
    }
    for url in [
        "/admin/v1/monitor",
        "/admin/v1/status",
        "/admin/v1/api-keys",
    ] {
        assert_eq!(invoke(&router, url, SCOPE, None).await.0, 401);
    }
    assert_eq!(invoke(&router, path, SCOPE, None).await.0, 405);
    let req = Request::builder()
        .uri(path)
        .method("POST")
        .header("origin", "https://untrusted.example")
        .header("authorization", format!("Bearer {SCOPE}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 403);
    let init = invoke(
        &router,
        path,
        SCOPE,
        rpc("initialize", json!({"protocolVersion":"2025-06-18"})),
    )
    .await
    .1;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        invoke(
            &router,
            path,
            SCOPE,
            Some(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        )
        .await
        .0,
        202
    );
    let list = invoke(&router, path, SCOPE, rpc("tools/list", json!({})))
        .await
        .1;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        let result = invoke(
            &router,
            path,
            SCOPE,
            rpc("tools/call", json!({"name":tool["name"]})),
        )
        .await
        .1;
        assert!(
            result["result"]["structuredContent"].is_object(),
            "{result}"
        );
        assert!(!result.to_string().contains("api_key_id"));
    }
    for params in [
        json!({"name":"write_policy"}),
        json!({"name":"gateway_trends","arguments":{"window_minutes":6}}),
        json!({"name":"gateway_summary","arguments":{"url":"https://example.com"}}),
    ] {
        assert_eq!(
            invoke(&router, path, SCOPE, rpc("tools/call", params))
                .await
                .1["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        invoke(&router, "/admin/v1/monitor?window_minutes=2", ADMIN, None)
            .await
            .0,
        400
    );
    assert_eq!(
        invoke(
            &proxy_router(state),
            path,
            SCOPE,
            rpc("tools/list", json!({}))
        )
        .await
        .0,
        404
    );
}

fn advice_config(endpoint: String) -> advice::AdviceConfig {
    advice::AdviceConfig {
        endpoint,
        model: "example".into(),
        allowed_signals: vec![Signal::ClientErrorPct],
        max_calls: 3,
        budget_micros: 150,
        reserve_per_call_micros: 100,
    }
}

#[tokio::test]
async fn model_receives_only_allowed_evidence_and_admin_can_acknowledge() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = Router::new().route(
        "/chat",
        post(
            |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer fake-model-only");
                let payload = body.to_string();
                assert!(payload.contains("client_error_pct"));
                for forbidden in [
                    "secret-prompt",
                    "test-node",
                    "test-admin",
                    "test-scope",
                    "revision",
                    "usage_dropped",
                ] {
                    assert!(!payload.contains(forbidden));
                }
                Json(json!({"choices":[{"message":{"content":"Check caller configuration."}}]}))
            },
        ),
    );
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let advisor = Advisor::new(
        advice_config(format!("http://{addr}/chat")),
        Some("fake-model-only".into()),
        8000,
    )
    .unwrap();
    let (state, _dir) = setup(Some(advisor)).await;
    let proxy = proxy_router(state.clone());
    let control = control_router(state.clone(), ADMIN.into());
    let m = state.monitor.as_ref().unwrap();
    let now = minute();
    m.tick(&state, now - 5);
    for _ in 0..20 {
        assert_eq!(
            invoke(
                &proxy,
                "/v1/chat/completions",
                "invalid",
                Some(json!({"model":"secret-prompt"}))
            )
            .await
            .0,
            401
        );
    }
    invoke(&proxy, "/livez", "", None).await;
    for i in 1..5 {
        assert!(m.tick(&state, now - 5 + i).is_empty())
    }
    let mut jobs = m.tick(&state, now);
    assert_eq!(jobs.len(), 1);
    m.explain(jobs.pop().unwrap()).await;
    let result = invoke(&control, "/admin/v1/monitor", ADMIN, None).await.1;
    assert_eq!(result["trends"]["current"]["requests"], 20);
    let i = &result["incidents"][0];
    assert_eq!(i["advice"], "Check caller configuration.");
    let url = format!("/admin/v1/watch/{}/acknowledge", i["id"].as_str().unwrap());
    assert_eq!(invoke(&control, &url, SCOPE, Some(json!({}))).await.0, 401);
    assert_eq!(invoke(&control, &url, ADMIN, Some(json!({}))).await.0, 204);
    assert!(m.data.lock().unwrap().watch.incidents[0].acknowledged);
}

#[test]
fn advice_limits_and_invalid_rules() {
    let make = || advice_config("https://example.org/chat".into());
    let mut calls = 0;
    let missing = Advisor::new(make(), None, 8000).unwrap();
    assert_eq!(
        missing.reserve(Signal::ClientErrorPct, &mut calls),
        Err("missing_key")
    );
    let a = Advisor::new(make(), Some("test-key".into()), 8000).unwrap();
    assert_eq!(a.reserve(Signal::Dropped, &mut calls), Err("private"));
    assert!(a.reserve(Signal::ClientErrorPct, &mut calls).is_ok());
    assert_eq!(
        a.reserve(Signal::ClientErrorPct, &mut calls),
        Err("budget_exhausted")
    );
    assert_eq!(calls, 1);
    for endpoint in [
        "http://example.org",
        "https://secret@example.org",
        "http://127.0.0.1:8000/chat",
        "https://example.org/?key=test",
    ] {
        assert!(Advisor::new(advice_config(endpoint.into()), None, 8000).is_err());
    }
    let mut config = WatchConfig::default();
    config.rules.push(config.rules[0].clone());
    assert!(config.validate().is_err());
}

#[tokio::test]
async fn usage_totals_exclude_identifiers_and_distinguish_zero_cost_from_missing_prices() {
    use kalgateway_usage::UsageEvent;
    let (state, _dir) = setup(None).await;
    let m = state.monitor.as_ref().unwrap();
    let now = minute();
    m.tick(&state, now - 1);
    state
        .usage
        .as_ref()
        .unwrap()
        .record(UsageEvent {
            id: kalgateway_core::new_id(),
            at: kalgateway_core::now_rfc3339(),
            request_id: "private-request".into(),
            api_key_id: None,
            model_id: Some("private-model".into()),
            provider: None,
            upstream_model: None,
            input_tokens: Some(50),
            output_tokens: Some(25),
            cached_tokens: None,
            cost_micros: Some(0),
            status: "200".into(),
            latency_ms: Some(100),
            error: None,
        })
        .await;
    m.tick(&state, now);
    let pair = m.data.lock().unwrap().history.compare(now, 5, 20, true);
    assert_eq!(pair.current.values[&Signal::Tokens], Some(75.));
    assert_eq!(pair.current.values[&Signal::CostMicros], Some(0.));
    assert_eq!(pair.previous.values[&Signal::CostMicros], None);
    assert!(!json!(pair).to_string().contains("private-"));
    state.usage.as_ref().unwrap().shutdown().await;
}

#[tokio::test]
async fn failed_provider_keeps_the_incident_and_never_follows_a_redirect() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/chat",
            post(|| async { axum::response::Redirect::temporary("/other") }),
        )
        .route(
            "/other",
            post(|| async { Json(json!({"choices":[{"message":{"content":"unexpected"}}]})) }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let advisor = Advisor::new(
        advice_config(format!("http://{addr}/chat")),
        Some("model-only".into()),
        8000,
    )
    .unwrap();
    let (state, _dir) = setup(Some(advisor)).await;
    let m = state.monitor.as_ref().unwrap();
    m.tick(&state, 0);
    for i in 1..=5 {
        for _ in 0..10 {
            m.traffic.observe(429, 25);
        }
        for job in m.tick(&state, i) {
            m.explain(job).await;
        }
    }
    let data = m.data.lock().unwrap();
    assert_eq!(data.calls, 1);
    assert_eq!(data.watch.incidents.len(), 1);
    assert_eq!(data.watch.incidents[0].advice_status, "unavailable");
    assert!(data.watch.incidents[0].advice.is_none());
}

#[test]
fn documented_watch_configuration_parses_and_rejects_unknown_signals() {
    let yaml = r#"
store:
  url: 'file:/tmp/example.db'
scope:
  enabled: true
  node: plant-west
watch:
  enabled: true
  rules:
    - {signal: server_error_pct, threshold: 5}
    - {signal: p95_ms, threshold: 500}
    - {signal: cache_hit_pct, threshold: -20, change: true, below: true}
  explanation:
    endpoint: https://model.example.com/v1/chat/completions
    model: approved-model
    allowed_signals: [server_error_pct, p95_ms]
    max_calls: 10
    budget_micros: 100000
    reserve_per_call_micros: 10000
"#;
    let cfg: Config = serde_yaml_ng::from_str(yaml).unwrap();
    assert!(cfg.scope.enabled && cfg.watch.enabled);
    cfg.watch.validate().unwrap();
    assert!(
        serde_yaml_ng::from_str::<Config>(&yaml.replace("cache_hit_pct", "wrong_signal")).is_err()
    );
}
