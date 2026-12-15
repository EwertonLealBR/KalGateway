# Provider compatibility

Use **Provider keys** to store an upstream credential and **Models** to map a gateway alias to an upstream model. Give applications a KalGateway caller key. The proxy checks the alias and substitutes the upstream credential and model. Use a compatible provider for each target of a route. An unsupported protocol returns HTTP 501.

## Provider configuration

| Provider ID | Base URL | Sealed `api_key` and upstream authentication |
|---|---|---|
| `openai` | Defaults to `https://api.openai.com/v1` | OpenAI bearer key |
| `openai_compatible` | Required, including the API prefix | Bearer key for a compatible server |
| `azure_openai` | `https://RESOURCE.openai.azure.com/openai/v1` | Azure resource key sent in `api-key`. Set the model to the deployment name. [Azure v1 reference](https://learn.microsoft.com/en-us/azure/ai-foundry/openai/api-version-lifecycle) |
| `anthropic` | Defaults to `https://api.anthropic.com/v1` | Messages API key |
| `gemini` | Defaults to `https://generativelanguage.googleapis.com/v1beta` | Gemini key sent in `x-goog-api-key` |
| `vertex_ai` | `https://REGION-aiplatform.googleapis.com/v1/projects/PROJECT/locations/REGION/publishers/google` | Google OAuth access token sent as bearer. Operators must rotate expiring tokens. [Vertex inference](https://docs.cloud.google.com/vertex-ai/generative-ai/docs/model-reference/inference) |
| `bedrock` | `https://bedrock-runtime.REGION.amazonaws.com` | [Bedrock API key](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys-use.html) sent as bearer. IAM SigV4 signing is unavailable. |
| `ollama` | Defaults to `http://127.0.0.1:11434` | Use `-` for unauthenticated local access or supply a bearer token. In containers, use a reachable host or service address. |

Use the encrypted key field for secrets. Custom provider headers are configuration visible to administrators. Use HTTPS off loopback, point directly at the final base URL and keep credentials scoped to the intended upstream project. The gateway does not follow HTTP redirects.

## Routes

| Capability | Gateway operation | Coverage |
|---|---|---|
| [OpenAI Responses](https://developers.openai.com/api/docs/guides/migrate-to-responses) | `POST /v1/responses` | Create a response with JSON or server-sent events (SSE). Nested response usage is captured. No retrieval, deletion or background polling routes. |
| [Gemini](https://ai.google.dev/api/generate-content) and Vertex AI | `POST /v1beta/models/{alias}:generateContent` or `:streamGenerateContent` | Also available under `/v1/models/`. The gateway requests SSE for streams. Use a bare upstream model ID without the `models/` prefix. |
| [Bedrock Converse](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html) | `POST /model/{alias}/converse` | Native Converse JSON. No ConverseStream or InvokeModel. |
| [Ollama](https://docs.ollama.com/api/chat) | `POST /api/chat`, `/api/generate`, `/api/embed` | Native JSON and newline-delimited streaming replies. No model installation or deletion. |
| [Realtime](https://developers.openai.com/api/docs/guides/realtime-websocket) | `GET /v1/realtime?model={alias}` with WebSocket upgrade | Authenticated server clients, text and binary frames. Sessions close after at most one hour. No WebRTC or browser token minting. |
| [Speech](https://developers.openai.com/api/docs/guides/text-to-speech) and [transcription](https://developers.openai.com/api/docs/guides/speech-to-text) | `POST /v1/audio/speech`, `POST /v1/audio/transcriptions` | Speech accepts JSON and relays audio. Transcription accepts multipart `model`, `file` and common options including language and response format. |
| [Images](https://developers.openai.com/api/docs/guides/image-generation) | `POST /v1/images/generations` | JSON generation. No image edits or variations. |
| [Batch](https://developers.openai.com/api/docs/guides/batch) | Files and Batches workflow below | Jobs execute at the provider. |

The OpenAI routes work with `openai`, `openai_compatible` and `azure_openai` where the configured upstream supports the operation. Use native request bodies for the Google, Bedrock and Ollama routes. Chat Completions and Anthropic Messages retain their existing translation path. For Ollama's OpenAI mode use a separate `openai_compatible` credential ending in `/v1`.

## Try a request

Replace the aliases with models in your gateway. Use `Authorization: Bearer` for all routes. The Google routes also accept a gateway key in `x-goog-api-key`.

```bash
GATEWAY=http://127.0.0.1:8000
curl -N "$GATEWAY/v1/responses" -H "Authorization: Bearer $CALLER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"writer","input":"Describe an edge gateway.","max_output_tokens":128,"stream":true}'

curl "$GATEWAY/v1beta/models/assistant:generateContent" -H "x-goog-api-key: $CALLER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"contents":[{"role":"user","parts":[{"text":"Summarize the shift."}]}],"generationConfig":{"maxOutputTokens":128}}'

curl "$GATEWAY/model/analyst/converse" -H "Authorization: Bearer $CALLER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"messages":[{"role":"user","content":[{"text":"Explain a cold start."}]}],"inferenceConfig":{"maxTokens":128}}'

curl "$GATEWAY/api/generate" -H "Authorization: Bearer $CALLER_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"local","prompt":"Summarize the shift.","stream":false,"options":{"num_predict":128}}'

curl "$GATEWAY/v1/audio/transcriptions" -H "Authorization: Bearer $CALLER_KEY" \
  -F model=transcriber -F file=@recording.wav
```

## Batch workflow

1. Create a JSONL file. Every line must use POST, one common model alias and one common URL from `/v1/responses`, `/v1/chat/completions`, `/v1/completions` or `/v1/embeddings`. Turn off streaming.
2. Send multipart `purpose=batch` and `file` to `POST /v1/files`. The gateway validates and rewrites each row before upload.
3. Send `{"input_file_id":"file-...","endpoint":"/v1/responses","completion_window":"24h"}` to `POST /v1/batches`. The endpoint must match the uploaded rows.
4. Poll `GET /v1/batches/{id}` or cancel with `POST /v1/batches/{id}/cancel`. Download a reported output or error file at `GET /v1/files/{id}/content`. Use the same caller key, provider credential and model mapping throughout. Changing the credential or upstream model invalidates access through that mapping.

Batch ownership is persisted in the gateway store. There is no general file browser or job listing. Each HTTP operation counts toward the request window. Jobs do not produce individual gateway usage events for their rows.

## Operational boundaries

- Use direct aliases for transcription, realtime and batch. These routes reject keys with token limits or [spending budgets](budgets.md) and models with guardrails. They cannot meter or inspect the entire job or session. The guardrail engine inspects supported text fields and buffered text replies. Models with output checks refuse streamed inference. Binary media is outside text inspection.
- Token pricing cannot represent per-image, duration or tool fees. Use provider-side controls for those operations. For paid budgeted calls, use bounded text generation or embeddings.
- Stateful provider resources can be shared within the same upstream project. Use isolated projects for mutually untrusted callers. Responses are never cached by the gateway.
- The default HTTP request limit is 16 MiB including multipart framing. Rewritten batch input must also fit. Configure the reverse proxy for WebSocket upgrades and unbuffered streaming. Realtime admission checks apply at connection time.
- [Integration tests](../crates/kalgateway-server/tests/support/compatibility.rs) use local stand-ins. They check wire behavior, authentication and isolation. Verify model access, regional availability, quotas and credentials against your own deployment before production use.
