# Gateway policies and failure handling

## Upgrade to schema 6

Back up the store, preserve the master key separately and stop old writers before migration. Upgrade all gateways sharing the database together. Older binaries interpret empty lists as unrestricted and cannot safely serve new keys. For rollback, restore the matching pre-upgrade backup and binary together.

New caller keys start with **no access**. Omit a category or send `[]` to deny it. List specific model or route names, MCP servers and A2A agents independently. On an MCP server, `allowed_tools` follows the same rule. A sole `["*"]` grants every current and future entry in that category. Mixing a wildcard and names is invalid. Browser origins still require an exact match.

```json
{
  "name": "dock-sensor",
  "allowed_models": ["local-vision"],
  "allowed_mcp_servers": ["inventory"],
  "allowed_a2a_agents": []
}
```

Migration preserves previously unrestricted categories with an explicit wildcard. It removes old literal `*` names from restricted lists to prevent accidental expansion. Review `GET /admin/v1/api-keys` and `GET /admin/v1/resources?kind=mcp_server`. Replace broad keys with named grants, switch clients and revoke the old keys. Check provisioning scripts that used to omit lists.

## Bootstrap example

Merge these sections into the gateway YAML. Inject each token separately at startup. Mount the journal on durable, writable storage private to this instance.

```yaml
control:
  addr: "127.0.0.1:8001"
  identities:
    sam: {token_env: KALGATEWAY_CONTROL_VIEWER, role: viewer}
    lee: {token_env: KALGATEWAY_CONTROL_OPS, role: operator}
    alex: {token_env: KALGATEWAY_CONTROL_ADMIN, role: admin}
proxy:
  persistent_limits: true
  max_response_bytes: 4194304
usage:
  journal_dir: /var/lib/kalgateway/journal
  retention_days: 7
  summary_days: 90
```

The [edge example](../deploy/edge.yaml) includes commented options. Its [Compose file](../compose.edge.yml) passes the example admin and viewer variables. Add any other token variables to the container environment. Keep control and unauthenticated metrics on private interfaces.

## Individual control identities

Use a different random token per person, for example the output of `openssl rand -hex 32`. Named tokens require at least 24 printable ASCII characters without spaces. Missing or duplicate credentials prevent startup. Restart after rotating or removing credentials. Log in through the console or send `Authorization: Bearer <token>`. Check `GET /admin/v1/status` for the active identity.

| Role | Permissions |
|---|---|
| `viewer` | Read configuration, usage, budgets, changes, metrics and Watch. Custom header values in resource listings are masked. |
| `operator` | Viewer access plus changes to budgets and limit policies, and Watch incident actions. |
| `admin` | All control operations, including caller and provider credentials, destinations and guardrails. |

Permissions apply across this gateway. Assign the operator role only to people trusted to change spending limits. Resource writes record the authenticated name in `GET /admin/v1/changes`. Watch logs incident actions separately. A wrong token gives 401 and insufficient permission gives 403. [Scope](scope-and-watch.md) uses its own read-only credential.

The optional `KALGATEWAY_ADMIN_TOKEN` still grants full access as `admin-api`. Unset it after verifying a personal administrator login. With neither form of credential the control listener stays off.

## Streaming and buffering

An output rule or guardrail plugin requires a buffered JSON answer, including in monitor mode. Requests for a stream on that target receive HTTP 400 with `stream_requires_buffering` before dispatch. Use `"stream": false` explicitly for Ollama chat and generation, and use Gemini's non-streaming operation. Input-only rules can still run before a stream. Unexpected SSE, NDJSON, audio or unreadable JSON cannot pass through an output policy unchecked. Keep equivalent policies on every failover target. Rules inspect supported text fields. They cannot inspect arbitrary binary content.

`proxy.max_response_bytes` limits each buffered upstream body. The default is 16 MiB and the edge profile uses 4 MiB. Oversized bodies return 502. Both declared lengths and actual chunks are checked. This covers translated JSON, MCP tool listings that need filtering, A2A cards and batch metadata. It excludes pass-through streams and does not cap total process memory. Allow space for concurrent requests, parsing, translations and cache entries. See [proxy capacity](configuration.md#proxy-capacity).

## Rate windows

The default in-memory limiter resets on restart. Set `proxy.persistent_limits: true` for restart-safe local windows. The included two-gateway Compose profile enables persistent windows. For distributed limits, use the same writable remote primary and enable this setting on **every** gateway. Keep clocks synchronized. Each request under a limit policy adds a store round trip. A failed admission check returns 503. A spent window returns 429 with `Retry-After`.

Request admission is atomic per caller and client-facing model, MCP server or A2A agent in fixed UTC minutes. Reported inference tokens are added at completion. Concurrent calls can overshoot a token cap. Missing usage, a disconnected stream or a failed token write can leave an undercount. Token write failures are logged. Use [spending reservations](budgets.md) for monetary controls. A remote limit store must be reachable even when inference runs locally.

## Usage delivery and retention

The default queue holds 4,096 events in memory. Overflow or a failed write can lose events. Setting `usage.journal_dir` enables a dedicated writer with a bounded queue. Each completed event waits for its group to sync to disk. Concurrent requests share a segment of up to `min(batch_size, 512)` events. A full queue applies backpressure. Store delivery runs independently and can retry. Disk sync adds latency and flash writes. Each gateway needs a separate directory. The writer retries failed batches and replays pending records on restart. Committed event IDs are unique in raw history. Files are removed only after commit. The pending count measures events. Recovery reads legacy single-event files and newline-delimited segments. If a crash tears a segment, the gateway replays complete records and quarantines the damaged file. Drain the spool before downgrading to a release that only reads single-event files.

Monitor `usage.journal_pending`, `usage.written` and `usage.dropped` in status, and watch free space and inode counts. A prolonged outage grows the journal. Disk failures are logged and can lose events. Check for quarantined `.incomplete` files after a crash. Protect and back up the spool alongside the store. The journal records usage metadata, does not replay model calls and cannot recover usage that a provider never sent.

Retention is off until both day counts are set. Choose `1 ≤ retention_days ≤ summary_days ≤ 36500`. On startup and hourly, the gateway moves raw events older than the UTC date cutoff into daily summaries in transactions of up to 1,000 events. Rows older than the summary cutoff expire. This deletes detail permanently. Use consistent settings on a shared store. Budget ledgers are separate.

```sh
curl -H "Authorization: Bearer $KALGATEWAY_CONTROL_VIEWER" \
  'http://127.0.0.1:8001/admin/v1/usage/daily?limit=100'
```

Summaries contain compacted history only. Each row groups one UTC day, caller key ID, client model and status. It includes request count, input and output tokens, USD micros, and counts of priced and token-reporting calls. Check those counts before interpreting a zero. The endpoint returns up to 1,000 groups, newest days first.

## Routing strategies

Set `strategy` on a [routing model](resources.md#routing_model). Eligible targets come before cooling targets. Ties use declaration order for the four new strategies.

| Strategy | Selection |
|---|---|
| `priority` | Use the first eligible target. This is the default. |
| `weighted_round_robin` | Split calls according to configured weights. |
| `health` | Prefer fewer consecutive retryable failures. A successful response clears the penalty and an inactive penalty expires after 60 seconds. No background probes run. |
| `latency` | Try unsampled targets first, then prefer the lowest moving average of successful adapter response times. Each new sample gets 25% weight. Re-sample after 60 seconds without a reading. This measures time to the adapter response, which may include translation. |
| `cost` | Compare configured prices for 1,000 input and 1,000 output tokens. Unpriced targets rank last. Actual bills depend on the workload. |
| `capacity` | Minimize projected active requests divided by target weight across capacity routes on this gateway. A streaming request holds its slot until completion or disconnect. This estimates load without querying GPU utilization. |

Routing measurements are local to the running gateway. No strategy grants extra access, supplies missing credentials or replaces a spending limit.
