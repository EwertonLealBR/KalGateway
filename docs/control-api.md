# Control API

Every write to the store goes through the control API. It listens on the control address,
`127.0.0.1:8001` by default, and all `/admin/v1` endpoints require a [control identity](policies.md#individual-control-identities) or legacy administrator token.
The optional [Scope MCP endpoint](scope-and-watch.md) has a separate read-only token.
The health check and console assets are public on this listener.

```http
Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN
```

Credentials are checked using a constant-time hash comparison. A valid token outside its role receives `403 insufficient_permissions`. A missing or wrong token answers `401`.

See [usage retention](policies.md#usage-delivery-and-retention) for `GET /admin/v1/usage/daily?limit=100` and the meaning of compacted totals.

## Errors

```json
{ "error": { "code": "invalid_request", "message": "cache_policy missing does not exist" } }
```

| Code | Status | When |
|---|---|---|
| `invalid_request` | 400 | The body or spec is not valid, or it refers to something that does not exist. |
| `unauthorized` | 401 | The bearer token is missing or wrong. |
| `store_error` | 404, 400, 409, 500 | The store refused the write: not found, invalid, conflicting, or anything else. |
| `master_key_missing` | 503 | A provider key was sent but `KALGATEWAY_MASTER_KEY` is not set. |
| `seal_failed`, `serialisation_error` | 500 | The secret could not be sealed, or the spec could not be encoded. |

## Resources

One table holds every kind; the spec is validated per kind before it is written.

| Method | Path | Body | Answer |
|---|---|---|---|
| GET | `/admin/v1/resources?kind=model` | | `{"data": [resource, …]}` |
| POST | `/admin/v1/resources/{kind}` | `{"name": "…", "spec": {…}}` | `201` with the resource |
| PUT | `/admin/v1/resources/{kind}/{name}` | `{"spec": {…}}` | `200` with the resource |
| DELETE | `/admin/v1/resources/{kind}/{name}` | | `204` |

A resource is returned as:

```json
{
  "id": "01J…",
  "kind": "model",
  "name": "my-model",
  "spec": { "provider_key": "openai-main", "upstream_model": "gpt-4o-mini" },
  "revision": 7,
  "created_at": "2026-12-12T14:25:04.399Z",
  "updated_at": "2026-12-12T14:25:04.399Z"
}
```

The kinds the gateway uses are `budget`, `model`, `routing_model`, `limit_policy`, `guardrail`,
`guardrail_plugin`, `cache_policy`, `mcp_server` and `a2a_agent`, described in
[Resources](resources.md). Deletion returns `400` when a guardrail still references a plugin,
a model still references a guardrail, or an unrevoked caller key still references a limit
policy. Revoke expired keys too before removing their policy. `provider_key` and `api_key` have their own endpoints below. The remaining kinds the parser
accepts (`observability_exporter`, `oidc_provider`, `team`) are stored without validation
and the gateway does nothing with them yet.

## Spending budgets

Use the generic resource operations with kind `budget`. An authenticated `GET /admin/v1/budgets`
returns each budget with its current daily, weekly and monthly totals in nanodollars.
See [budgets](budgets.md) for membership, limits in USD micros and examples.

## Provider keys

| Method | Path | Body | Answer |
|---|---|---|---|
| POST | `/admin/v1/provider-keys` | `{"name": "…", "provider": "openai", "base_url": "…", "headers": {}, "api_key": "…"}` | `201` with the resource |
| DELETE | `/admin/v1/provider-keys/{name}` | | `204` |

The secret is sealed before it reaches the database and is never returned; `base_url` and
`headers` are optional, and `base_url` is required for `openai_compatible`, `azure_openai`, `bedrock` and `vertex_ai`. See [provider configuration](provider-compatibility.md). The sealed secret is
written first, so a key never exists without one; if the resource write fails the secret is
removed again. Provider keys are listed through `GET /admin/v1/resources?kind=provider_key`.

## Caller keys

| Method | Path | Body | Answer |
|---|---|---|---|
| GET | `/admin/v1/api-keys` | | `{"data": [key, …]}` |
| POST | `/admin/v1/api-keys` | `{"name": "…", "allowed_models": ["…"], "allowed_mcp_servers": ["…"], "allowed_a2a_agents": ["…"], "limit_policy": "…", "expires_at": "…"}` | `201` with `key` |
| DELETE | `/admin/v1/api-keys/{id}` | | `204` |

Only the SHA-256 hash and a twelve-character prefix are stored. The plaintext `key` is in the
`201` answer and nowhere else. An empty `allowed_models`, `allowed_mcp_servers` or
`allowed_a2a_agents` denies access in that category. A sole `["*"]` grants all. Each named server or agent must
name a resource that exists. `limit_policy` must name an existing policy; `expires_at` is an RFC
3339 timestamp checked on each lookup, including while the store is unreachable.
DELETE sets `revoked_at` and preserves the row. Revocation takes effect on the next successful reload.

## Gateway monitoring

The optional [Scope and Watch endpoints](scope-and-watch.md) use the control listener.
The console reads `GET /admin/v1/monitor` and posts incident actions under
`/admin/v1/watch/{id}/` with operator or admin access. The separate `POST /scope/mcp`
endpoint accepts only the Scope credential and provides read-only tools.

## Changes

```http
GET /admin/v1/changes?since=0&limit=100
```

```json
{
  "revision": 9,
  "data": [
    { "revision": 9, "subject_id": "01J…", "kind": "model", "op": "upsert", "actor": "admin-api", "at": "…" }
  ]
}
```

Every configuration write bumps the revision and appends one entry. `since` defaults to 0 and
`limit` to 100, clamped to 1000. Usage writes never appear here and never move the revision.

## Usage

```http
GET /admin/v1/usage?limit=100
GET /admin/v1/usage?request_id=<request-id>&limit=1
```

Returns the most recent events, newest first, with `id`, `at`, `request_id`, `api_key_id`, `model`,
`provider`, `upstream_model`, `input_tokens`, `output_tokens`, `cached_tokens`, `cost_micros`,
`status`, `latency_ms` and `error`. `limit` defaults to 100 and is clamped to 1000.

Use the optional `request_id` filter to look up a single chat call by its
`x-kalgateway-request-id` response header. Usage is written asynchronously.
A disconnected streaming client can produce a usage event with status `499`.

## Console endpoints

The console reads two endpoints on its own origin, both behind the admin token:

| Method | Path | Answer |
|---|---|---|
| GET | `/admin/v1/status` | The same document as `/status/config` on the metrics listener. |
| GET | `/admin/v1/metrics` | The Prometheus text, as served by `/metrics`. |

## Health

`GET /livez` on the control listener answers `ok` without a token.
