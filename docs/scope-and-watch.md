# AI Gateway Scope and AI Gateway Watch

Both run inside KalGateway. Enable **Scope** to let a trusted MCP client read node-level trends. Enable **Watch** to detect sustained changes, keep incident history and optionally request an explanation from a model you choose. They can run independently and are off by default. Neither changes routing or policy.

## Enable local monitoring

Keep the control listener private. Both features need a control listener with [personal identities](policies.md#individual-control-identities) or the legacy admin token. Scope requires its own token of at least 16 bytes. Generate a random value once, store it securely and give the MCP client only that value.

```sh
export KALGATEWAY_SCOPE_TOKEN="$(openssl rand -hex 32)"
```

Add these top-level sections to your bootstrap YAML and restart the gateway. Omit the Scope section to use Watch without an MCP endpoint. No model or provider credential is needed for local detection.

```yaml
scope:
  enabled: true
  node: plant-west
watch:
  enabled: true
  window_minutes: 5
  min_requests: 20
  breaches: 2
  recoveries: 2
```

The optional node label defaults to `local`. Use a non-sensitive label of up to 80 bytes. This is a node-local view. In a multi-node installation connect to each node directly. The change log reflects the shared configuration store.

For [edge Compose](edge.md), copy `deploy/edge.yaml` to a private path, add the sections above and set `KALGATEWAY_EDGE_CONFIG` to its absolute path in the protected `.env.edge` file. Add `KALGATEWAY_SCOPE_TOKEN` there when using Scope. Recreate the gateway with the existing project and credentials. Admin and Scope share port 8001. No other port is needed.

```sh
docker compose --env-file .env.edge -f compose.edge.yml up -d --build --wait
```

## Inspect a signal

Open **Overview** on the [console](console.md). The chart shows requests per completed minute, oldest on the left. Stripes indicate missing minutes. Choose **5m**, **15m** or **60m** to compare with the preceding window. The selection only affects the display. Expand **Watch rules** to see the configured evaluation window.

The first UTC minute boundary establishes a baseline. The next boundary produces the first full minute. A five-minute comparison needs ten complete minutes. A restart clears history, incident state and model allowances. Late samples, clock jumps and decreasing counters can cause gaps. A valid zero-request minute counts toward coverage. Missing minutes are never filled with zeroes.

The node keeps at most 120 completed minutes and 32 incidents in memory. Traffic includes matched model, model listing, MCP relay and A2A routes, including authentication failures and admission refusals. Health, admin and Scope traffic are excluded. Latency runs through response creation, including buffered upstream work. For streams it ends when the response is ready to return, before the stream finishes. The histogram gives upper bounds. A percentile outside the largest one-hour bin is unavailable. Token and cost observations for streams arrive separately when usage is reported.

Rates use sampled time. Error and cache ratios use total counts. An empty denominator gives a null value. Tokens and costs reflect only reporting and priced calls, respectively. The API includes their counts. A missing price is distinct from zero cost. Compare values only when both windows are complete. Changes are current minus previous, in percentage points for percentages.

When [provider limits](configuration.md#protect-a-slow-upstream) are configured, Overview
and `gateway_summary` show aggregate slots, waiting requests, refusals, upstream 429s and
capacity changes for this process. The current limit may be below occupancy while
existing streams finish. Provider names and credentials stay out of Scope. Use
`upstream_busy` to count attempts denied by a provider gate, even if another target
succeeds. `upstream_throttled` counts 429s returned by configured upstreams. Both signals
are available in rolling comparisons and Watch rules. A local gateway-wide refusal
increments `overloaded`. Caller policy refusals use `rate_limited`.

## Connect an MCP client

Use the stateless [Streamable HTTP transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) at `http://127.0.0.1:8001/scope/mcp` with a bearer header. Use private TLS or a trusted tunnel across hosts. The endpoint supports JSON responses to POST, initialization, initialized notifications, ping, tool discovery and calls. It accepts protocol versions 2025-11-25, 2025-06-18 and 2025-03-26. There is no persistent session or SSE feed. Browser Origin headers are rejected. The request limit is 16 KiB.

| Read-only tool | Input | Result |
|---|---|---|
| `gateway_summary` | Empty object | Node, readiness, revision, store health, capacity, usage recording, drops and sample freshness |
| `gateway_trends` | Optional `window_minutes` of 5, 15 or 60, default 5 | Current and previous aggregates, coverage, deltas and per-minute request counts |
| `gateway_changes` | Same window option | Revision, kind, operation and UTC time in those two windows, drawn from the latest 100 revisions. Check `possibly_truncated`. A failed store read returns a tool error. |

For a direct diagnostic call, use the Scope credential. A normal MCP client initializes and discovers tools first.

```sh
curl -fsS http://127.0.0.1:8001/scope/mcp \
  -H "Authorization: Bearer $KALGATEWAY_SCOPE_TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"gateway_trends","arguments":{"window_minutes":15}}}'
```

Scope excludes resource IDs, actors, names, credentials, request text, completions and tool arguments. A caller or admin token cannot take the place of the Scope token. The public proxy's `/mcp/{server}` relay is separate.

## Set Watch rules

Watch evaluates once per completed minute. The default rules open after two consecutive breaches and recover after two consecutive clear readings. Unavailable evidence breaks either streak and leaves an open incident unresolved. Repeated breaches update the same incident. Opening evidence remains visible beside the latest reading.

| Signal | Default threshold per five-minute window |
|---|---|
| `server_error_pct`, `client_error_pct` | Above 5% and 25%, respectively |
| `p95_ms` | Above 3,000 ms |
| `failovers`, `rate_limited` | Above 5 and 10, respectively |
| `overloaded`, `upstream_busy`, `upstream_throttled`, `dropped`, `recording_off` | Above zero |
| `missing_minutes` | Above zero after the initial window has elapsed |
| `cache_hit_pct` | Down by more than 20 percentage points against the preceding window |
| `requests_per_second`, `tokens`, `cost_micros` | Available for custom rules |

A custom `rules` list **replaces** the defaults. Use one rule per signal. Each threshold uses a strict greater-than comparison unless `below: true`. Set `change: true` to compare the signed difference between complete windows. Recording and sampling availability require absolute rules. For example, to monitor rising failures and falling request volume, replace the Watch section with the following.

```yaml
watch:
  enabled: true
  window_minutes: 15
  min_requests: 50
  breaches: 2
  recoveries: 3
  rules:
    - {signal: server_error_pct, threshold: 2, change: true}
    - {signal: requests_per_second, threshold: -10, change: true, below: true}
    - {signal: cost_micros, threshold: 500000}
    - {signal: dropped, threshold: 0}
    - {signal: missing_minutes, threshold: 0}
```

The minimum applies to request counts for error rates and latency, cache lookups for cache ratios, and reporting or priced calls for token or cost rules. It does not suppress absolute refusal counts, volume declines or availability signals. Adjust it for quiet devices.

## Optional model explanations with your own key

Set `KALGATEWAY_WATCH_API_KEY` to a separate provider key in the gateway environment. With edge Compose, put it in the protected environment file. Add the following under the existing `watch` section. Replace the example endpoint and model with an approved OpenAI-compatible Chat Completions service. Use HTTPS outside loopback. Never point it back at this gateway.

```yaml
  explanation:
    endpoint: https://model.example.com/v1/chat/completions
    model: approved-model
    allowed_signals: [server_error_pct, p95_ms]
    max_calls: 10
    budget_micros: 100000
    reserve_per_call_micros: 10000
```

Only a newly opened incident for an allowed signal can request a suggestion. The model receives the signal name, current and available previous value, observed value, comparison flags and threshold. It gets no credentials beyond its own bearer key, no raw content, no node name and no write tools. The client disables redirects, limits output to 180 requested tokens and reads at most 64 KiB with a ten-second timeout. A missing key, budget refusal or failed call leaves the local incident available. There are no retries. The console displays model text as untrusted plain text separately from the evidence.

The budget is a **local reservation limit per process lifetime**. In this example, reserve 10,000 USD micros ($0.01) before each attempt, including failures. Stop after ten calls or when the next reservation would exceed 100,000 micros ($0.10). Set a conservative reservation for your model. This is not a verified provider bill or a durable spending cap. Enforce hard limits at the provider, especially across restarts or replicas.

## Human review

The console uses `GET /admin/v1/monitor?window_minutes=5` with a control token. Operators and administrators can use **Acknowledge** to mark a review or **Mute this incident** to collapse it into history. Unmute restores it. Muting does not disable sampling, alter future incidents or modify gateway policy. The corresponding admin operations are `POST /admin/v1/watch/{id}/acknowledge`, `/mute` and `/unmute` on an active incident. They return 204 on success. Scope credentials cannot perform them.

Use a separate system for durable alerting, audit, security monitoring and host or network monitoring. A stopped gateway cannot report its own outage.
