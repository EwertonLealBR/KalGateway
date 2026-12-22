use super::*;
use axum::{
    extract::{Multipart, OriginalUri, WebSocketUpgrade},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

async fn provision(h: &Harness, provider: &str, name: &str, url: &str) {
    let c = reqwest::Client::new();
    admin_post(&c,h,"/admin/v1/provider-keys",json!({"name":name,"provider":provider,"base_url":url,"api_key":if provider=="ollama" {"-"} else {"provider-secret"}})).await;
    admin_post(&c,h,"/admin/v1/resources/model",json!({"name":name,"spec":{"provider_key":name,"upstream_model":"mapped-v2","pricing":{"input_micros_per_1k":0,"output_micros_per_1k":1000}}})).await;
    poll_once(&h.state).await;
}
async fn caller(h: &Harness, name: &str) -> Value {
    let value = admin_post(
        &reqwest::Client::new(),
        h,
        "/admin/v1/api-keys",
        json!({"name":name,"allowed_models":["*"]}),
    )
    .await;
    poll_once(&h.state).await;
    value
}
async fn call(h: &Harness, key: &Value, path: &str, body: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{}{path}", h.proxy))
        .bearer_auth(key["key"].as_str().unwrap())
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn overlapping_budgets_settle_and_block_before_dispatch() {
    let h = harness().await;
    let c = reqwest::Client::new();
    provision(&h, "openai", "metered", &format!("{}/v1", h.upstream_url)).await;
    let a = caller(&h, "a").await;
    let b = caller(&h, "b").await;
    for scope in ["device", "user", "agent", "team"] {
        let ids = if scope == "team" {
            json!([a["id"], b["id"]])
        } else {
            json!([a["id"]])
        };
        admin_post(&c,&h,"/admin/v1/resources/budget",json!({"name":scope,"spec":{"scope":scope,"caller_key_ids":ids,"daily_micros":5,"weekly_micros":4,"monthly_micros":3}})).await;
    }
    poll_once(&h.state).await;
    let path = "/v1/chat/completions";
    let body = json!({"model":"metered","messages":[],"max_tokens":2,"user":"spoofed"});
    for key in [&a, &b] {
        assert_eq!(call(&h, key, path, body.clone()).await.status(), 200);
    }
    let denied = call(&h, &a, path, body).await;
    assert_eq!(denied.status(), 429);
    assert_eq!(
        denied.json::<Value>().await.unwrap()["error"]["code"],
        "budget_exceeded"
    );
    assert_eq!(
        call(&h, &a, path, json!({"model":"alpha","max_tokens":1}))
            .await
            .status(),
        403
    );
    assert_eq!(
        call(&h, &a, path, json!({"model":"metered"}))
            .await
            .status(),
        400
    );
    assert_eq!(
        call(&h, &a, "/v1/images/generations", json!({"model":"metered"}))
            .await
            .status(),
        400
    );
    let url = format!("{}/admin/v1/budgets", h.control);
    assert_eq!(c.get(&url).send().await.unwrap().status(), 401);
    let data = c
        .get(url)
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(data["data"].as_array().unwrap().len(), 4);
    for row in data["data"].as_array().unwrap() {
        let n = if row["name"] == "team" { 2000 } else { 1000 };
        assert_eq!(
            row["spent_nanos"],
            json!({"daily":n,"weekly":n,"monthly":n})
        );
    }
    assert_eq!(h.upstream.seen.lock().unwrap().len(), 2);
    for ids in [json!([]), json!(["unknown"]), json!([a["id"], a["id"]])] {
        let invalid=c.post(format!("{}/admin/v1/resources/budget",h.control)).bearer_auth(ADMIN_TOKEN).json(&json!({"name":"bad","spec":{"scope":"team","caller_key_ids":ids,"daily_micros":1}})).send().await.unwrap();
        assert_eq!(invalid.status(), 400);
    }
}

async fn echo(
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if uri.path() == "/audio/speech" {
        return ([(header::CONTENT_TYPE, "audio/mpeg")], vec![0u8, 255, 1]).into_response();
    }
    if uri.query() == Some("alt=sse") || body["stream"] == true {
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"response\":{\"usage\":{\"input_tokens\":8,\"output_tokens\":2}}}\n\n",
        )
            .into_response();
    }
    let auth = ["authorization", "x-goog-api-key", "api-key"]
        .map(|k| headers.get(k).and_then(|v| v.to_str().ok()));
    Json(json!({"path":uri.to_string(),"auth":auth,"body":body,"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":3}})).into_response()
}

#[tokio::test]
async fn native_paths_credentials_media_and_streams() {
    let h = harness().await;
    let url = serve(Router::new().fallback(post(echo))).await;
    let key = caller(&h, "all").await;
    for (provider, path, upstream, auth) in [
        (
            "gemini",
            "/v1beta/models/gemini:generateContent",
            "/models/mapped-v2:generateContent",
            json!([null, "provider-secret", null]),
        ),
        (
            "vertex_ai",
            "/v1/models/vertex_ai:generateContent",
            "/models/mapped-v2:generateContent",
            json!(["Bearer provider-secret", null, null]),
        ),
        (
            "bedrock",
            "/model/bedrock/converse",
            "/model/mapped-v2/converse",
            json!(["Bearer provider-secret", null, null]),
        ),
        (
            "ollama",
            "/api/chat",
            "/api/chat",
            json!([null, null, null]),
        ),
        (
            "azure_openai",
            "/v1/responses",
            "/responses",
            json!([null, null, "provider-secret"]),
        ),
        (
            "openai",
            "/v1/responses",
            "/responses",
            json!(["Bearer provider-secret", null, null]),
        ),
    ] {
        provision(&h, provider, provider, &url).await;
        let response = call(
            &h,
            &key,
            path,
            json!({"model":provider,"input":"test","stream":false}),
        )
        .await;
        assert_eq!(response.status(), 200, "{path}");
        let result = response.json::<Value>().await.unwrap();
        assert_eq!(result["path"], upstream);
        assert_eq!(result["auth"], auth);
        if matches!(provider, "gemini" | "bedrock" | "vertex_ai") {
            assert_eq!(result["body"]["model"], Value::Null);
        } else {
            assert_eq!(result["body"]["model"], "mapped-v2");
        }
    }
    let c = reqwest::Client::new();
    let stream = c
        .post(format!(
            "{}/v1beta/models/gemini:streamGenerateContent",
            h.proxy
        ))
        .header("x-goog-api-key", key["key"].as_str().unwrap())
        .json(&json!({"contents":[]}))
        .send()
        .await
        .unwrap();
    assert!(stream.text().await.unwrap().starts_with("data: "));
    for path in ["/api/generate", "/api/embed"] {
        assert_eq!(
            call(&h, &key, path, json!({"model":"ollama","stream":false}))
                .await
                .status(),
            200
        );
    }
    let response = call(
        &h,
        &key,
        "/v1/audio/speech",
        json!({"model":"openai","input":"Hi"}),
    )
    .await;
    assert_eq!(response.headers()["content-type"], "audio/mpeg");
    assert_eq!(response.bytes().await.unwrap().as_ref(), &[0, 255, 1]);
    assert_eq!(
        call(
            &h,
            &key,
            "/v1/images/generations",
            json!({"model":"openai","prompt":"tree"})
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        call(&h, &key, "/api/chat", json!({"model":"openai"}))
            .await
            .status(),
        501
    );
    assert_eq!(
        call(
            &h,
            &json!({"key":h.caller_key}),
            "/v1/responses",
            json!({"model":"openai"})
        )
        .await
        .status(),
        403
    );
}

async fn multipart(mut form: Multipart) -> Json<Value> {
    let mut fields = json!({});
    while let Some(field) = form.next_field().await.unwrap() {
        let name = field.name().unwrap().to_owned();
        fields[name] = json!(field.text().await.unwrap());
    }
    Json(json!({"id":"file-in","fields":fields}))
}

#[tokio::test]
async fn transcription_and_batch_follow_aliases_and_isolate_files() {
    let h = harness().await;
    let url = serve(
        Router::new()
            .route("/audio/transcriptions", post(multipart))
            .route("/files", post(multipart))
            .route("/batches", post(|| async { Json(json!({"id":"batch-1"})) }))
            .route(
                "/batches/batch-1",
                get(|| async { Json(json!({"id":"batch-1","output_file_id":"file-out"})) }),
            )
            .route(
                "/batches/batch-1/cancel",
                post(|| async { Json(json!({"id":"batch-1","status":"cancelled"})) }),
            )
            .route("/files/file-out/content", get(|| async { "result" })),
    )
    .await;
    provision(&h, "openai", "cloud", &url).await;
    let a = caller(&h, "a").await;
    let b = caller(&h, "b").await;
    let c = reqwest::Client::new();
    let upload = |path: &str, key: &str, val: &str, file: &str| {
        let form = reqwest::multipart::Form::new()
            .text(key.to_owned(), val.to_owned())
            .part(
                "file",
                reqwest::multipart::Part::text(file.to_owned()).file_name("input"),
            );
        c.post(format!("{}{path}", h.proxy))
            .bearer_auth(a["key"].as_str().unwrap())
            .multipart(form)
    };
    let audio = upload("/v1/audio/transcriptions", "model", "cloud", "bytes")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(audio["fields"]["model"], "mapped-v2");
    assert_eq!(audio["fields"]["file"], "bytes");
    let row=json!({"custom_id":"item","method":"POST","url":"/v1/responses","body":{"model":"cloud","input":"hey"}}).to_string();
    let file = upload("/v1/files", "purpose", "batch", &row)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(file["fields"]["file"]
        .as_str()
        .unwrap()
        .contains("mapped-v2"));
    let job =
        json!({"input_file_id":"file-in","endpoint":"/v1/responses","completion_window":"24h"});
    assert_eq!(call(&h, &b, "/v1/batches", job.clone()).await.status(), 404);
    assert_eq!(call(&h, &a, "/v1/batches", job).await.status(), 200);
    for path in ["/v1/batches/batch-1", "/v1/files/file-out/content"] {
        for (key, code) in [(&b, 404), (&a, 200)] {
            assert_eq!(
                c.get(format!("{}{path}", h.proxy))
                    .bearer_auth(key["key"].as_str().unwrap())
                    .send()
                    .await
                    .unwrap()
                    .status(),
                code
            );
        }
    }
    assert_eq!(
        call(&h, &a, "/v1/batches/batch-1/cancel", json!({}))
            .await
            .status(),
        200
    );
}

async fn socket(
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    assert_eq!(uri.query(), Some("model=mapped-v2"));
    assert_eq!(headers["authorization"], "Bearer provider-secret");
    ws.on_upgrade(|mut ws| async move {
        while let Some(Ok(msg)) = ws.recv().await {
            if ws.send(msg).await.is_err() {
                break;
            }
        }
    })
}
#[tokio::test]
async fn realtime_roundtrips_text_and_binary_frames() {
    let h = harness().await;
    let url = serve(Router::new().route("/realtime", get(socket))).await;
    provision(&h, "openai", "live", &url).await;
    let key = caller(&h, "ws").await;
    let mut req = format!("{}/v1/realtime?model=live", h.proxy.replace("http:", "ws:"))
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", key["key"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    for msg in [Message::text("hello"), Message::binary(vec![1, 2])] {
        ws.send(msg.clone()).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), msg);
    }
}

#[tokio::test]
async fn streamed_responses_settle_and_unknown_usage_keeps_the_hold() {
    let h = harness().await;
    let url = serve(Router::new().fallback(post(echo))).await;
    provision(&h, "openai", "cloud", &url).await;
    provision(&h, "openai", "silent", &format!("{}/v1", h.upstream_url)).await;
    let key = caller(&h, "streaming").await;
    admin_post(&reqwest::Client::new(),&h,"/admin/v1/resources/budget",json!({"name":"streaming","spec":{"scope":"agent","caller_key_ids":[key["id"]],"daily_micros":5}})).await;
    poll_once(&h.state).await;
    let response = call(
        &h,
        &key,
        "/v1/responses",
        json!({"model":"cloud","input":"hi","stream":true,"max_output_tokens":5}),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert!(response.text().await.unwrap().contains("output_tokens"));
    let w = kalgateway_core::budget::Windows::now();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while h.state.store.budget_usage(w).await.unwrap()["streaming"][0] != 2000 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let chat = json!({"model":"silent","stream":true,"max_tokens":3,"messages":[]});
    let response = call(&h, &key, "/v1/chat/completions", chat.clone()).await;
    assert_eq!(response.status(), 200);
    response.bytes().await.unwrap();
    assert_eq!(
        h.state.store.budget_usage(w).await.unwrap()["streaming"][0],
        5000
    );
    assert_eq!(
        call(&h, &key, "/v1/chat/completions", chat).await.status(),
        429
    );
}

#[test]
fn usage_formats_include_thinking_and_split_stream_counts() {
    use kalgateway_usage::TokenUsage;
    for body in [
        json!({"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":4,"thoughtsTokenCount":2}}),
        json!({"usage":{"inputTokens":3,"outputTokens":6}}),
        json!({"prompt_eval_count":3,"eval_count":6,"response":"words"}),
        json!({"response":{"usage":{"input_tokens":3,"output_tokens":6}}}),
    ] {
        let usage = TokenUsage::from_body(body.to_string().as_bytes()).unwrap();
        assert_eq!((usage.input, usage.output), (3, 6));
    }
}

#[tokio::test]
async fn playground_enforces_model_scope_budget_and_timeouts() {
    let h = harness_with_config(serde_yaml_ng::from_str("read_timeout_ms: 100").unwrap()).await;
    let client = reqwest::Client::new();
    let url = format!("{}/console-api/v1/chat/completions", h.control);
    let scoped = || client.post(&url).bearer_auth(&h.caller_key);
    let denied = scoped()
        .json(&json!({"model":"beta","messages":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    provision(&h, "openai", "metered", &format!("{}/v1", h.upstream_url)).await;
    let key = caller(&h, "test-budget").await;
    admin_post(&client, &h, "/admin/v1/resources/budget",
        json!({"name":"limited","spec":{"scope":"agent","caller_key_ids":[key["id"]],"daily_micros":1}})).await;
    poll_once(&h.state).await;
    let over = client
        .post(&url)
        .bearer_auth(key["key"].as_str().unwrap())
        .json(&json!({"model":"metered","messages":[],"stream":true,"max_tokens":2}))
        .send()
        .await
        .unwrap();
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        over.json::<Value>().await.unwrap()["error"]["code"],
        "budget_exceeded"
    );
    assert!(h.upstream.seen.lock().unwrap().is_empty());
    let timeout = scoped()
        .json(&json!({"model":"alpha","stall":true}))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .unwrap();
    assert_eq!(timeout.status(), StatusCode::BAD_GATEWAY);
}
