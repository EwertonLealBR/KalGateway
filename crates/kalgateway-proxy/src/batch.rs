//! OpenAI batch jobs run upstream. Authorize each JSONL item on upload and
//! bind returned file and job IDs to the caller and original model mapping.
use super::*;
use crate::endpoints::{direct, invalid_form, relay_response, DirectTarget};
use axum::extract::{Multipart, Path};
use kalgateway_provider::authorize;
use kalgateway_store::BatchObject;

pub(super) fn routes() -> Router<Arc<ProxyState>> {
    Router::new()
        .route("/v1/files", post(upload))
        .route("/v1/batches", post(create))
        .route("/v1/batches/{id}", get(status))
        .route("/v1/batches/{id}/cancel", post(cancel))
        .route("/v1/files/{id}/content", get(content))
}
fn invalid() -> ApiError {
    ApiError::bad_request(
        "invalid_batch",
        "expected a batch JSONL file with a single model and endpoint",
    )
}
fn unavailable() -> ApiError {
    ApiError::bad_gateway("batch provider or ownership store unavailable")
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn binding(target: &Target) -> String {
    sha256_hex(
        &json!([
            target.provider,
            target.base_url,
            target.upstream_model,
            target.secret
        ])
        .to_string(),
    )
}

async fn owned(
    state: &ProxyState,
    headers: &HeaderMap,
    kind: &str,
    id: &str,
) -> Result<(BatchObject, DirectTarget), ApiError> {
    let rt = state.runtime.load();
    let caller = authenticate(&rt, headers)?;
    let obj = state
        .store
        .batch_object(&caller.id, kind, id)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(|| ApiError::gateway_not_found(kind, id))?;
    let (_, target) = direct(state, headers, &obj.model).await?;
    if obj.binding != binding(&target) {
        return Err(ApiError::forbidden(
            "batch provider or model binding changed",
        ));
    }
    Ok((obj, target))
}

async fn relay(
    state: &ProxyState,
    mut obj: BatchObject,
    request: reqwest::RequestBuilder,
    permit: Option<Arc<upstream::Permit>>,
    kind: &str,
) -> Result<Response, ApiError> {
    let upstream = request.send().await.map_err(|_| {
        upstream::Permit::transport_error(&permit);
        unavailable()
    })?;
    count(state, "batches", upstream.status().as_u16());
    if !upstream.status().is_success() {
        return Ok(relay_response(upstream, permit));
    }
    let status = upstream.status();
    if let Some(slot) = &permit {
        slot.observe(status.as_u16());
    }
    let value: Value =
        serde_json::from_slice(&read_response(upstream, state.max_response_bytes).await?)
            .map_err(|_| unavailable())?;
    for (field, object_kind) in [
        ("id", kind),
        ("output_file_id", "result"),
        ("error_file_id", "result"),
    ] {
        if let Some(id) = value[field].as_str() {
            if !valid_id(id) {
                return Err(unavailable());
            }
            obj.id = id.into();
            obj.kind = object_kind.into();
            state
                .store
                .save_batch_object(&obj)
                .await
                .map_err(|_| unavailable())?;
        } else if field == "id" {
            return Err(unavailable());
        }
    }
    Ok((status, Json(value)).into_response())
}

async fn upload(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    mut data: Multipart,
) -> Result<Response, ApiError> {
    authenticate(&state.runtime.load(), &headers)?;
    let mut purpose = None;
    let mut file = None;
    while let Some(field) = data.next_field().await.map_err(|_| invalid_form())? {
        match field.name() {
            Some("purpose") if purpose.is_none() => {
                purpose = Some(field.text().await.map_err(|_| invalid_form())?)
            }
            Some("file") if file.is_none() => {
                file = Some(field.bytes().await.map_err(|_| invalid_form())?)
            }
            _ => return Err(invalid_form()),
        }
    }
    if purpose.as_deref() != Some("batch") {
        return Err(invalid());
    }
    let bytes = file.ok_or_else(invalid)?;
    let mut rewritten = Vec::new();
    let mut resolved: Option<(BatchObject, DirectTarget)> = None;
    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let mut row: Value = serde_json::from_slice(line).map_err(|_| invalid())?;
        let model = row["body"]["model"].as_str().ok_or_else(invalid)?;
        let endpoint = row["url"].as_str().ok_or_else(invalid)?;
        if row["method"] != "POST"
            || !matches!(
                endpoint,
                "/v1/responses" | "/v1/chat/completions" | "/v1/embeddings" | "/v1/completions"
            )
            || row["body"]["stream"] == true
        {
            return Err(invalid());
        }
        if resolved.is_none() {
            let (caller, target) = direct(&state, &headers, model).await?;
            let obj = BatchObject {
                caller,
                model: model.into(),
                endpoint: endpoint.into(),
                kind: String::new(),
                id: String::new(),
                binding: binding(&target),
            };
            resolved = Some((obj, target));
        }
        let (obj, target) = resolved.as_ref().ok_or_else(invalid)?;
        if model != obj.model || endpoint != obj.endpoint {
            return Err(invalid());
        }
        row["body"]["model"] = json!(target.upstream_model);
        serde_json::to_writer(&mut rewritten, &row).map_err(|_| invalid())?;
        rewritten.push(b'\n');
        if rewritten.len() > state.max_body_bytes {
            return Err(invalid());
        }
    }
    let (obj, target) = resolved.ok_or_else(invalid)?;
    let form = reqwest::multipart::Form::new()
        .text("purpose", "batch")
        .part(
            "file",
            reqwest::multipart::Part::bytes(rewritten).file_name("batch.jsonl"),
        );
    let request = authorize(
        target.client.post(format!("{}/files", target.base_url)),
        &target,
    )
    .multipart(form);
    relay(&state, obj, request, target.permit, "input").await
}

async fn create(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let id = body["input_file_id"].as_str().ok_or_else(invalid)?;
    let (obj, target) = owned(&state, &headers, "input", id).await?;
    if body["endpoint"] != obj.endpoint {
        return Err(invalid());
    }
    let request = authorize(
        target.client.post(format!("{}/batches", target.base_url)),
        &target,
    )
    .json(&body);
    relay(&state, obj, request, target.permit, "job").await
}
async fn status(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (obj, target) = owned(&state, &headers, "job", &id).await?;
    let request = authorize(
        target
            .client
            .get(format!("{}/batches/{id}", target.base_url)),
        &target,
    );
    relay(&state, obj, request, target.permit, "job").await
}
async fn cancel(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (obj, target) = owned(&state, &headers, "job", &id).await?;
    let request = authorize(
        target
            .client
            .post(format!("{}/batches/{id}/cancel", target.base_url)),
        &target,
    );
    relay(&state, obj, request, target.permit, "job").await
}
async fn content(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (_, target) = owned(&state, &headers, "result", &id).await?;
    let request = authorize(
        target
            .client
            .get(format!("{}/files/{id}/content", target.base_url)),
        &target,
    );
    Ok(relay_response(
        request.send().await.map_err(|_| {
            upstream::Permit::transport_error(&target.permit);
            unavailable()
        })?,
        target.permit,
    ))
}
