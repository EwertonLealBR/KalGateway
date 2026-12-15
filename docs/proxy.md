# Proxy

The proxy authenticates caller keys and resolves aliases from the [in-memory runtime](architecture.md).
[Budget checks](budgets.md) and batch ownership use the database. See the [provider guide](provider-compatibility.md)
for native request examples, credentials and transport-specific restrictions.

## Endpoints

| Method | Path | Shape | Notes |
|---|---|---|---|
| POST | `/v1/chat/completions` | OpenAI | Streaming and non-streaming. |
| POST | `/v1/completions` | OpenAI | The older text-completion endpoint. |
| POST | `/v1/embeddings` | OpenAI | |
| POST | `/v1/messages` | Anthropic | Chat only; translated to and from the chat shape. |
| GET | `/v1/models` | OpenAI | The models and routing models the key may use. |
| POST, GET, DELETE | `/mcp/{server}` | MCP | An MCP server the key may reach; see [MCP and A2A gateways](gateways.md). |
| POST | `/a2a/{agent}` | A2A | The agent's JSON-RPC binding. |
| GET | `/a2a/{agent}/.well-known/agent-card.json` | A2A | The agent's card, pointing at the gateway. |
| GET | `/livez` | plain | `ok` while the process is up. |
| GET | `/readyz` | plain | `ready` once the first configuration load succeeded, `503 not ready` before that. |
| GET | `/` | plain | `kalgateway <version>`. |

The default request limit is 16 MiB. See [proxy capacity](configuration.md#proxy-capacity) for request sizing, overload responses and read timeouts. Multipart uploads include framing in the size limit.

## Additional inference endpoints

See [provider compatibility](provider-compatibility.md) for the full route and authentication matrix.
This includes Responses, Gemini and Vertex generation, Bedrock Converse, Ollama chat, generation
and embedding, speech and transcription, image generation, realtime WebSockets and the Files
and Batches workflow. Moderation is outside this API.

## Authentication

A caller key is sent as a bearer token:

```http
Authorization: Bearer ki_...
```

The scheme is matched case-insensitively. On `/v1/messages` the key may also be sent in
`x-api-key`, which takes precedence when both are present. The gateway hashes the key with SHA-256
and looks the hash up in the runtime; a key that was revoked, has expired, or was never issued is
not there, and the answer is `401 invalid_api_key`.

## What happens to a request

1. **Authenticate.** No key, or an unknown key: `401`.
2. **Parse.** The body must be JSON (`400 invalid_json`) and must name a `model`
   (`400 missing_model`).
3. **Resolve the name.** The name may be a model or a routing model. An unknown name is
   `404 model_not_found`; a name the key is not allowed to use is `403 model_not_allowed`.
4. **Check the limits.** When the key carries a limit policy, the request window is checked here.
   A refusal is `429 rate_limit_exceeded` with `Retry-After` and never reaches an upstream.
5. **Choose targets.** A model is one target. A routing model is ordered by the router: targets
   that are not cooling down first, the rest last, each group in the order the strategy asks for.
   At most `retries + 1` targets are tried, and never more than the route has.
6. **For each target:**
   - If the provider's adapter cannot serve the endpoint: `501 not_implemented`.
   - Input guardrails run. A `block` is `403 guardrail_blocked`; a `redact` rewrites the body.
   - If the model caches, the cache is consulted. A hit is answered from memory.
   - Paid calls under a budget must reserve against each applicable cap. A refusal returns HTTP 429.
   - The adapter sends the call upstream, inside a `kalgateway.upstream` span.
   - A `408`, `429` or `5xx` answer, or a transport failure, puts the target in cooldown and the
     next target is tried. Anything else — a `4xx` the upstream rejected, or a body the gateway
     cannot translate — goes straight back to the client without a retry.
7. **Answer.** A non-streaming answer is buffered: usage is recorded, a `200` may be stored in the
   cache, output guardrails run, and the body is returned. A stream is relayed chunk by chunk as it
   arrives; its usage is read from the stream when it ends.

## Chat, completions and embedding providers

| Provider | Adapter | Endpoints | Default base URL |
|---|---|---|---|
| `openai` | OpenAI | chat, completions, embeddings | `https://api.openai.com/v1` |
| `openai_compatible` | OpenAI | chat, completions, embeddings | none; the provider key must set `base_url` |
| `azure_openai` | Azure API key | chat, completions, embeddings | configure the resource URL ending in `/openai/v1` |
| `anthropic` | Anthropic | chat only | `https://api.anthropic.com/v1` |

The OpenAI adapter posts to `<base_url>/<endpoint>` — `chat/completions`, `completions` or
`embeddings` — and relays the answer unchanged. It sends the secret as a bearer token unless the
provider key's `headers` already carry an `Authorization` header, adds the key's headers, and asks
for `text/event-stream` when the client asked for a stream.

The Anthropic adapter translates an OpenAI chat request into a Messages request and the answer
back into the OpenAI chat shape:

- `system` and `developer` messages become the `system` field; `user`, `assistant`, `tool` and
  `function` messages become content blocks, including tool calls and tool results.
- `temperature`, `top_p`, `stop` (as `stop_sequences`), `tools` and `tool_choice` are carried
  over. `max_tokens` is required by the Messages API and defaults to 4096 when the client did not
  send one.
- `stream_options.include_usage` is honoured, so a translated stream can still report usage.
- The answer comes back as an OpenAI chat completion, or as OpenAI server-sent events when
  streaming. An upstream error is re-shaped into the OpenAI error body.
- The request carries `anthropic-version: 2023-06-01` and the secret in `x-api-key`, unless the
  provider key's headers already set those.

Calling `/v1/completions` or `/v1/embeddings` on a model whose provider is `anthropic` answers
`501 not_implemented`.

## The Anthropic Messages endpoint

`/v1/messages` serves clients that speak the Anthropic shape. The request is turned into an OpenAI
chat request, sent through the same path as `/v1/chat/completions`, and the answer is turned back
into the Messages shape — a JSON message, or the Anthropic event stream. When the model's provider
is `anthropic` nothing is translated except the model name. Errors come back in the Anthropic error
shape. This endpoint maps to chat completions only.

## Listing models

`GET /v1/models` answers with every model and routing model the key is allowed to use, sorted by
name:

```json
{ "object": "list", "data": [{ "id": "my-model", "object": "model", "created": 0, "owned_by": "openai" }] }
```

`owned_by` is the provider behind the model's provider key, or `kalgateway` for a routing model.

## Limits

A limit policy caps one caller key. Windows are fixed one-minute buckets, counted separately per
key and per client-facing model:

- `requests_per_minute` is checked before the call. A refused call does not spend a request.
- `tokens_per_minute` is checked against what the window has already used, so a call is refused once
  the budget is spent; every completed call adds the tokens it reported.

A refusal answers `429` with `Retry-After` set to the whole seconds left in the window. The
default counters live in the gateway process. [Persistent limits](policies.md#rate-windows) share windows through the primary store.

## Guardrails

Input rules look at message content (plain strings and text inside content blocks), the `system`
field, and the `prompt` and `input` fields of the older endpoints. They run before the upstream
call, so a blocked request never leaves the gateway, and it is still recorded as a usage event with
status `403`.

Output rules look at the answer of a non-streaming call: `choices[].message.content`,
`choices[].text` and the text of Anthropic content blocks. An output rule or plugin requires buffered JSON. The gateway refuses streaming with
`400 stream_requires_buffering` and rejects unreadable JSON with 502. A `block` on the answer is `403 guardrail_blocked`; the call has already been made and
is recorded as the upstream call it was.

Every match is counted in `kalgateway_guardrail_hits` and written to the log with the policy, rule,
direction and action. A policy in `monitor` mode reports matches without changing content. Its output rules still require buffered JSON.

A guardrail can also name guardrail plugins: engines that run outside the gateway. The rules run
first, then each plugin is asked about every prose string of the body, on both sides of the call.
A plugin that refuses the text answers `403 guardrail_blocked` like a rule; one that returns
different text replaces exactly the string it was asked about, and the next plugin sees the
result. An engine that cannot answer follows its own `on_error`: `block`, the default, refuses
the call, and `allow` lets it through. Output plugins, like output rules, see only buffered
answers and run again on a cache hit. Calls are counted in `kalgateway_guardrail_plugin_calls`;
[Guardrail plugins](plugins.md) has the rest.

## Cache

A model that names a cache policy keeps its answers in the gateway process. The key is the caller
scope, the endpoint, the model and the request body, so only an equivalent call hits; the order of
fields in the body does not matter, but every other difference does.

- Only a non-streaming `200` is stored, and only for a plain model: a stream has nothing to replay
  and a routing model may pick another target next time.
- What is stored is the upstream body before any guardrail looked at it, so output guardrails run
  again on every hit.
- A hit is not written as a usage event and adds no tokens to the key's limit window.
- An answer from a cacheable model carries `x-kalgateway-cache: hit` or `miss`.
- `max_entries` is compared against every answer the gateway currently holds, not only those of
  that policy. Expired answers are dropped first, then the oldest.

## Usage

With usage recording on, JSON inference uses the following status mappings. Batch, realtime and multipart transcription operations have request counters only.

| Outcome | Recorded status |
|---|---|
| The upstream answered, whatever the status | that status, as text |
| The last attempt failed at the transport level | `error`, with the message |
| An input guardrail blocked the call | `403`, with the message |
| A cache hit | not recorded |
| `401`, `403`, `404`, `429`, `501`, invalid JSON | not recorded |

The gateway reads OpenAI and Anthropic usage, nested Responses events, Bedrock token counts,
Gemini usage metadata including thinking tokens, and Ollama evaluation counts. Streams use
the usage reported in SSE or newline-delimited JSON. `cached_tokens` is kept when the upstream reports it. Cost is computed when the model
carries `pricing` and the upstream reported tokens, and is rounded down to a whole micro. Latency is
measured from the start of the request to the moment usage is recorded, which for a stream is when
the stream ends.

Events use a memory queue or a durable local journal and are written in batches. See [Operations](operations.md).

## Errors

OpenAI-shaped endpoints answer with:

```json
{ "error": { "message": "the model x does not exist", "type": "invalid_request_error", "param": null, "code": "model_not_found" } }
```

`/v1/messages` answers with `{"type": "error", "error": {"type": …, "message": …}}`, where the
type follows the status: `invalid_request_error`, `authentication_error`, `permission_error`,
`not_found_error`, `rate_limit_error`, or `api_error` for anything else.

| Status | Code | When |
|---|---|---|
| 400 | `invalid_json` | The body is not JSON. |
| 400 | `missing_model` | The body has no `model` field. |
| 400 | `invalid_request` | The gateway could not translate the request. |
| 401 | `invalid_api_key` | The key is missing, unknown, revoked or expired. |
| 403 | `model_not_allowed` | The key may not use this name. |
| 403 | `guardrail_blocked` | A guardrail rule blocked the call. |
| 404 | `model_not_found` | No model or routing model has this name. |
| 429 | `rate_limit_exceeded` | A limit policy refused the call; `Retry-After` is set. |
| 400 | `budget_unsupported` | The paid request lacks a usable bound. |
| 429 | `budget_exceeded` | At least one spending allowance cannot cover the estimate. |
| 503 | `budget_unavailable` | The spending ledger could not authorize the request. |
| 501 | `not_implemented` | The provider cannot serve this endpoint. |
| 400 | `stream_requires_buffering` | This model requires buffered JSON for output checks. |
| 503 | `upstream_busy` | No eligible provider slot became available. The response includes `Retry-After`. |
| 503 | `limits_unavailable` | The gateway could not check the shared limit. |
| 502 | `response_too_large` | The buffered upstream body exceeded `proxy.max_response_bytes`. |
| 502 | `upstream_error` | The upstream could not be reached or its answer could not be read. |

The MCP and A2A endpoints answer the gateway's own refusals in the same shape, with the codes
`invalid_api_key` (401), `not_allowed` (403), `not_found` (404), `rate_limit_exceeded` (429) and
`upstream_error` (502). A refusal inside a relayed message is a JSON-RPC error, not one of these;
[MCP and A2A gateways](gateways.md) has the details.

An upstream status that is not an error of the gateway itself — a `400` or `401` from the provider,
for instance — is passed back with the upstream's status, and with its body translated into the
client's shape when the provider speaks another protocol.
