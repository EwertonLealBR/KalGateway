# Resources

Every resource has a `kind` and a `name`. Names are 1 to 128 bytes, without leading or trailing
whitespace and without control characters. A spec is validated when it is written, so the request
path never sees a broken configuration; a resource that cannot be resolved at load time is skipped
and reported in the `warnings` list of `/status/config`.

Unknown fields in a spec are rejected.

## budget

[Spending budgets](budgets.md) bind `scope` (device, user, agent or team) to `caller_key_ids` and
at least one of `daily_micros`, `weekly_micros` and `monthly_micros`. Each name has a shared ledger.
An invalid budget aborts a reload so the previous snapshot stays active.

## provider_key

An upstream credential. Created through `POST /admin/v1/provider-keys`.

| Field | Type | Notes |
|---|---|---|
| `provider` | `openai`, `anthropic`, `openai_compatible`, `azure_openai`, `gemini`, `vertex_ai`, `bedrock`, `ollama` | Required. |
| `base_url` | string | Required for `openai_compatible`, `azure_openai`, `bedrock` and `vertex_ai`. Trailing slashes are dropped. |
| `headers` | object of strings | Optional. Names must be printable, values single-line. |

### Llama-family and other OpenAI-compatible models

Anything that speaks the OpenAI API is reached with `provider: openai_compatible` and that
endpoint's `base_url`. That covers Llama-family models on Together, Groq, Fireworks, vLLM, Ollama
or a self-hosted endpoint, and every other OpenAI-compatible vendor: the client-facing name stays
yours, and `upstream_model` is the name that host knows the model by.

`headers` are sent with every call. An `Authorization` header among them replaces the sealed
secret, which suits a host that authenticates with its own token or needs a tenant header. See [native provider setup](provider-compatibility.md) for Bedrock, Vertex AI, Gemini and Ollama.

## model

A client-facing name bound to an upstream model.

| Field | Type | Notes |
|---|---|---|
| `provider_key` | name | Required, must exist. |
| `upstream_model` | string | Required, not empty. Sent to the provider in place of the client-facing name. |
| `pricing` | object | Optional: `input_micros_per_1k` and `output_micros_per_1k`, USD micros per 1,000 tokens. Cost of a call is rounded down to a whole micro. |
| `guardrails` | list of names | Optional, each must exist, each listed once. |
| `cache_policy` | name | Optional, must exist. |

## routing_model

A client-facing name in front of several models.

| Field | Type | Default | Notes |
|---|---|---|---|
| `targets` | list of `{"model": name, "weight": n}` | | 1 to 16 targets; every model must exist. |
| `strategy` | `priority`, `weighted_round_robin`, `health`, `latency`, `cost`, `capacity` | `priority` | See [ranking and cooldowns](policies.md#routing-strategies). |
| `retries` | integer | 1 | Extra attempts after the first, 0 to 4. |
| `cooldown_ms` | integer | 30000 | How long a failing target is skipped, 0 to 600000. |
| `targets[].weight` | integer | 1 | 1 to 1000; used by weighted round robin and capacity. |

A routing model cannot share its name with a model.

## limit_policy

A cap a caller key can carry.

| Field | Type | Notes |
|---|---|---|
| `requests_per_minute` | integer | Optional, greater than zero. Checked before the call. |
| `tokens_per_minute` | integer | Optional, greater than zero. Checked against the tokens the call used. |

At least one of the two is required. Windows are one minute, per key and per client-facing model.

## guardrail

Rules a model applies to what clients send and what upstreams answer.

| Field | Type | Default | Notes |
|---|---|---|---|
| `mode` | `block`, `monitor` | `block` | `monitor` reports matches and changes nothing. |
| `input` | list of rules | `[]` | At most 32 rules. |
| `output` | list of rules | `[]` | At most 32 rules. |
| `plugins` | list of names | `[]` | At most 8 names of `guardrail_plugin` resources, each listed once. Asked about both sides of a call. |

A guardrail needs at least one rule or plugin. A rule is:

| Field | Type | Default | Notes |
|---|---|---|---|
| `name` | string | | Required, unique within its direction; reported in errors, logs and metrics. |
| `matcher` | `keyword`, `regex`, `email`, `phone`, `ssn`, `card` | | Required. `keyword` is a case-insensitive substring. |
| `pattern` | string | | Required for `keyword` and `regex`; not allowed for the others. |
| `action` | `block`, `redact` | `block` | `redact` replaces the match with `[redacted]`. |

A regular expression is compiled when the guardrail is written; one that does not compile, or is
larger than 1 MiB, is refused. The built-in personal-data matchers are heuristics for the common
shapes, not a substitute for a dedicated detector.

## guardrail_plugin

A guardrail engine that runs outside the gateway. [Guardrail plugins](plugins.md) covers what
each engine is asked and how to run it.

| Field | Type | Default | Notes |
|---|---|---|---|
| `engine` | `llm_guard`, `llama_firewall`, `presidio`, `nemo_guardrails` | | Required. Picks the adapter and the fields below. |
| `url` | string | | Required. Absolute `http` or `https` base URL of the service, without whitespace. |
| `auth_token_env` | string | | Optional. Name of an environment variable holding the bearer token. Read at call time, never stored. |
| `timeout_ms` | integer | 3000 | 50 to 60000. How long one engine call may take. |
| `on_error` | `block`, `allow` | `block` | What happens when the engine cannot be reached, times out, answers a status other than 2xx, returns an answer that cannot be read, or the token variable is not set. |

Fields by engine:

| Engine | Extra fields |
|---|---|
| `llm_guard` | `scanners_suppress`: scanner class names to leave out of a call. |
| `llama_firewall` | None. The sidecar chooses the scanners. |
| `presidio` | `action`: `block` (the default) or `redact`. `anonymizer_url`: required when the action is `redact`. `language`: defaults to `en`. `entities`: entity types to look for, empty for all. `score_threshold`: 0 to 1. |
| `nemo_guardrails` | `model`: required, the model name the rails call. `config_ids`: configuration ids to combine, empty for the server's default. |

A plugin a guardrail names cannot be deleted: the control API refuses with `400`. An unknown
field, a URL that is not absolute http or https, a timeout outside the range, an
`auth_token_env` that is not a variable name and a `nemo_guardrails` plugin without a `model`
are all refused when the resource is written.

## cache_policy

How long a model's answers are kept, and who shares them.

| Field | Type | Default | Notes |
|---|---|---|---|
| `ttl_ms` | integer | | Required, 1 to 86400000 (24 hours). |
| `scope` | `caller`, `global` | `caller` | `caller` gives each caller key its own answers. |
| `max_entries` | integer | 1000 | 1 to 10000. Expired entries are dropped first, then the oldest. |

## mcp_server

A Model Context Protocol server the gateway relays to. [MCP and A2A gateways](gateways.md) covers
the routes and what is checked on a call.

| Field | Type | Default | Notes |
|---|---|---|---|
| `url` | string | | Required. The server's MCP endpoint: absolute `http` or `https`, without whitespace. |
| `auth_token_env` | string | | Optional. Name of an environment variable holding the bearer token sent upstream. Read at call time, never stored. |
| `headers` | object of strings | `{}` | Optional, at most 32. Sent on every call. May not set `Authorization`, `Host`, `Origin`, `Cookie`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Upgrade` or any `Mcp-*` header. |
| `timeout_ms` | integer | 30000 | 100 to 600000. How long the server has to start answering; a stream that has begun is relayed for as long as it lasts. |
| `allowed_tools` | list of strings | `[]` | Optional, at most 256, each 1 to 128 bytes and listed once. Empty denies every tool. Use `["*"]` for all. |
| `allowed_origins` | list of strings | `[]` | Optional, at most 256. Scheme and authority only, such as `https://app.example`. Empty refuses every request that carries an `Origin` header. |

## a2a_agent

An Agent2Agent agent the gateway relays to.

| Field | Type | Default | Notes |
|---|---|---|---|
| `url` | string | | Required. The agent's JSON-RPC endpoint: absolute `http` or `https`, without whitespace. |
| `card_url` | string | | Optional. Where the agent's card is published; defaults to `/.well-known/agent-card.json` on the endpoint's own origin. |
| `auth_token_env` | string | | Optional. Name of an environment variable holding the bearer token sent upstream. Read at call time, never stored. |
| `headers` | object of strings | `{}` | Optional, at most 32. Sent on every call, including the card request. May not set the headers the gateway owns, as for `mcp_server`. |
| `timeout_ms` | integer | 30000 | 100 to 600000. How long the agent has to start answering. |

## api_key

A caller credential. Created through `POST /admin/v1/api-keys` with `name`, `allowed_models`,
`allowed_mcp_servers`, `allowed_a2a_agents`, `limit_policy` and `expires_at`; see
[Control API](control-api.md). An empty `allowed_models`, `allowed_mcp_servers` or
`allowed_a2a_agents` denies that category. A sole `["*"]` grants all.
