use super::*;
use axum::extract::{Multipart, Path, Query, WebSocketUpgrade};
use kalgateway_provider::authorize;

pub(super) fn routes() -> Router<Arc<ProxyState>> {
    let mut router = Router::new();
    for endpoint in [
        Endpoint::Responses,
        Endpoint::Speech,
        Endpoint::Images,
        Endpoint::OllamaChat,
        Endpoint::OllamaGenerate,
        Endpoint::OllamaEmbed,
    ] {
        let prefix = if endpoint.path().starts_with("api/") {
            ""
        } else {
            "/v1"
        };
        let path = format!("{prefix}/{}", endpoint.path());
        let handler = move |State(state): State<Arc<ProxyState>>,
                            headers: HeaderMap,
                            body: Bytes| async move {
            forward(
                &state,
                headers,
                body,
                endpoint,
                Shape::OpenAi,
                endpoint.label(),
            )
            .await
        };
        router = router.route(&path, post(handler));
    }
    router
        .route("/v1/realtime", get(realtime))
        .route("/v1/audio/transcriptions", post(transcribe))
        .route("/v1beta/models/{operation}", post(google))
        .route("/v1/models/{operation}", post(google))
        .route("/model/{model}/converse", post(converse))
}

async fn google(
    State(state): State<Arc<ProxyState>>,
    Path(operation): Path<String>,
    mut headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (model, action) = operation
        .rsplit_once(':')
        .ok_or_else(|| ApiError::not_found("missing Gemini operation"))?;
    let endpoint = match action {
        "generateContent" => Endpoint::Gemini,
        "streamGenerateContent" => Endpoint::GeminiStream,
        _ => return Err(ApiError::not_found("unknown Gemini operation")),
    };
    if !headers.contains_key(header::AUTHORIZATION) {
        if let Some(key) = headers.get("x-goog-api-key") {
            let value =
                HeaderValue::from_str(&format!("Bearer {}", key.to_str().unwrap_or_default()))
                    .map_err(|_| ApiError::unauthorized("invalid caller key"))?;
            headers.insert(header::AUTHORIZATION, value);
        }
    }
    path_model(&state, headers, body, model, endpoint).await
}

async fn converse(
    State(state): State<Arc<ProxyState>>,
    Path(model): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    path_model(&state, headers, body, &model, Endpoint::Converse).await
}

async fn path_model(
    state: &ProxyState,
    headers: HeaderMap,
    body: Bytes,
    model: &str,
    endpoint: Endpoint,
) -> Result<Response, ApiError> {
    authenticate(&state.runtime.load(), &headers)?;
    let mut value: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid_json", "expected JSON"))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| ApiError::bad_request("invalid_json", "expected an object"))?;
    object.insert("model".into(), json!(model));
    forward(
        state,
        headers,
        Bytes::from(value.to_string()),
        endpoint,
        Shape::OpenAi,
        endpoint.label(),
    )
    .await
}

// These protocols have no reliable per-request text token bound. Allow only
// direct aliases with policies we can actually enforce on this transport.
pub(super) struct DirectTarget {
    pub client: reqwest::Client,
    target: Target,
    pub permit: Option<Arc<upstream::Permit>>,
}
impl std::ops::Deref for DirectTarget {
    type Target = Target;
    fn deref(&self) -> &Target {
        &self.target
    }
}

pub(super) async fn direct(
    state: &ProxyState,
    headers: &HeaderMap,
    name: &str,
) -> Result<(String, DirectTarget), ApiError> {
    let rt = state.runtime.load();
    let caller = authenticate(&rt, headers)?;
    if !caller.allows(name) {
        return Err(ApiError::forbidden("model is not allowed"));
    }
    let (model, key) = rt
        .resolve(name)
        .ok_or_else(|| ApiError::not_found("a direct model alias is required"))?;
    if !matches!(
        key.provider,
        Provider::OpenAi | Provider::OpenAiCompatible | Provider::AzureOpenAi
    ) {
        return Err(ApiError::not_implemented(
            "this endpoint needs an OpenAI wire provider",
        ));
    }
    if rt.budgets.contains_key(&caller.id)
        || caller.limits.is_some_and(|l| l.tokens_per_minute.is_some())
        || !model.guardrails.is_empty()
    {
        return Err(ApiError::forbidden(
            "this transport cannot enforce the configured spending, token or content policy",
        ));
    }
    relay::check_limits(state, caller, name).await?;
    Ok((
        caller.id.clone(),
        DirectTarget {
            permit: state.upstreams.acquire(&model.provider_key).await?,
            client: state.provider_client(&model.provider_key).clone(),
            target: Target {
                max_response_bytes: state.max_response_bytes,
                provider: key.provider,
                base_url: key.base_url.clone(),
                secret: key.secret.clone(),
                headers: key.headers.clone(),
                upstream_model: model.upstream_model.clone(),
                client_model: name.into(),
            },
        },
    ))
}

pub(super) fn invalid_form() -> ApiError {
    ApiError::bad_request(
        "invalid_multipart",
        "expected a valid multipart file and fields within the proxy body limit",
    )
}

pub(super) fn relay_response(
    upstream: reqwest::Response,
    permit: Option<Arc<upstream::Permit>>,
) -> Response {
    if let Some(slot) = &permit {
        slot.observe(upstream.status().as_u16());
    }
    let mut builder = Response::builder().status(upstream.status());
    if let Some(ct) = upstream.headers().get(header::CONTENT_TYPE) {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    build(
        builder.body(Body::from_stream(upstream.bytes_stream().inspect(
            move |_| {
                let _ = &permit;
            },
        ))),
    )
}

async fn transcribe(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    mut data: Multipart,
) -> Result<Response, ApiError> {
    authenticate(&state.runtime.load(), &headers)?;
    let mut name = None;
    let mut file = false;
    let mut form = reqwest::multipart::Form::new();
    while let Some(field) = data.next_field().await.map_err(|_| invalid_form())? {
        let key = field.name().ok_or_else(invalid_form)?.to_owned();
        match key.as_str() {
            "model" if name.is_none() => {
                name = Some(field.text().await.map_err(|_| invalid_form())?)
            }
            "file" if !file => {
                file = true;
                let filename = field.file_name().unwrap_or("audio.wav").to_owned();
                let mime = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let bytes = field.bytes().await.map_err(|_| invalid_form())?;
                let part = reqwest::multipart::Part::stream(bytes)
                    .file_name(filename)
                    .mime_str(&mime)
                    .map_err(|_| invalid_form())?;
                form = form.part("file", part);
            }
            "file" | "model" => return Err(invalid_form()),
            "language"
            | "prompt"
            | "response_format"
            | "temperature"
            | "stream"
            | "timestamp_granularities[]"
            | "include[]"
            | "chunking_strategy" => {
                form = form.text(key, field.text().await.map_err(|_| invalid_form())?)
            }
            _ => return Err(invalid_form()),
        }
    }
    if !file {
        return Err(invalid_form());
    }
    let (_, target) = direct(&state, &headers, &name.ok_or_else(invalid_form)?).await?;
    let form = form.text("model", target.upstream_model.clone());
    let upstream = authorize(
        target
            .client
            .post(format!("{}/audio/transcriptions", target.base_url)),
        &target,
    )
    .multipart(form)
    .send()
    .await
    .map_err(|_| {
        upstream::Permit::transport_error(&target.permit);
        ApiError::bad_gateway("transcription request failed")
    })?;
    count(&state, "audio_transcriptions", upstream.status().as_u16());
    Ok(relay_response(upstream, target.permit))
}

#[derive(serde::Deserialize)]
struct RealtimeQuery {
    model: String,
}

async fn realtime(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Query(query): Query<RealtimeQuery>,
    permit: Option<axum::Extension<Arc<tokio::sync::OwnedSemaphorePermit>>>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    use axum::extract::ws::Message as Down;
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as Up};
    let (_, target) = direct(&state, &headers, &query.model).await?;
    let failed = || ApiError::bad_gateway("realtime connection failed");
    let base = format!("{}/realtime", target.base_url);
    let auth = authorize(state.client.get(&base), &target)
        .build()
        .map_err(|_| failed())?;
    let mut url = auth.url().clone();
    url.set_scheme(match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return Err(failed()),
    })
    .map_err(|_| failed())?;
    url.query_pairs_mut()
        .append_pair("model", &target.upstream_model);
    let mut request = url.as_str().into_client_request().map_err(|_| failed())?;
    request.headers_mut().extend(auth.headers().clone());
    let (mut remote, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| {
        upstream::Permit::transport_error(&target.permit);
        failed()
    })?
    .map_err(|error| {
        if let Some(slot) = &target.permit {
            slot.observe(match error {
                tokio_tungstenite::tungstenite::Error::Http(response) => response.status().as_u16(),
                _ => 502,
            });
        }
        failed()
    })?;
    if let Some(slot) = &target.permit {
        slot.observe(101);
    }
    count(&state, "realtime", 101);
    Ok(ws
        .protocols(["realtime"])
        .max_message_size(state.max_body_bytes)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            let _slot = target.permit;
            let bridge = async {
                loop {
                    tokio::select! {
                        incoming=socket.recv()=>{
                            let message=match incoming {
                                Some(Ok(Down::Text(s)))=>Up::Text(s.to_string().into()),
                                Some(Ok(Down::Binary(b)))=>Up::Binary(b),
                                Some(Ok(Down::Ping(_) | Down::Pong(_)))=>continue,
                                _=>break,
                            };
                            if remote.send(message).await.is_err(){break;}
                        }
                        incoming=remote.next()=>{
                            let message=match incoming {
                                Some(Ok(Up::Text(s)))=>Down::Text(s.to_string().into()),
                                Some(Ok(Up::Binary(b)))=>Down::Binary(b),
                                Some(Ok(Up::Ping(_) | Up::Pong(_)))=>continue,
                                _=>break,
                            };
                            if socket.send(message).await.is_err(){break;}
                        }
                    }
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(3600), bridge).await;
            let _ = remote.close(None).await;
            let _ = socket.close().await;
        }))
}
