# Observability

KalGateway publishes metrics for scraping, and exports traces and logs over OpenTelemetry. There is no
other exporter: metrics are not sent over OTLP, and traces and logs are not written anywhere but
stdout and the collector.

## Endpoints

| Listener | Path | Answer |
|---|---|---|
| metrics | `/metrics` | The registry in OpenMetrics text format. |
| metrics | `/status/config` | The loaded configuration, as JSON. |
| metrics | `/status/ready` | `ready` or `503 not ready`. |
| proxy | `/livez`, `/readyz` | Liveness and readiness. |
| control | `/livez` | Liveness, without a token. |

The metrics listener is unauthenticated. Keep it on loopback or a private network; the gateway logs
a warning when it is bound to anything else. The console reads the same data through
`/admin/v1/status` and `/admin/v1/metrics` on the control listener, behind the admin token.

## Metrics

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `kalgateway_snapshot_revision` | gauge | | Store revision of the loaded configuration. |
| `kalgateway_snapshot_resources` | gauge | | Resources in the loaded snapshot. |
| `kalgateway_snapshot_reloads` | counter | | Snapshots loaded since start. |
| `kalgateway_snapshot_reload_errors` | counter | | Reloads that failed and kept the previous configuration. |
| `kalgateway_store_healthy` | gauge | | 1 when the last store poll succeeded, 0 otherwise. |
| `kalgateway_store_polls` | counter | `outcome` | Store polls, by `ok` or `error`. |
| `kalgateway_store_poll_duration_seconds` | histogram | | Duration of a store poll. |
| `kalgateway_requests` | counter | `endpoint`, `status` | Proxied requests by endpoint and the status the client received. |
| `kalgateway_tokens` | counter | `model`, `kind` | Tokens reported by upstreams, by client-facing model and `input` or `output`. |
| `kalgateway_gateway_requests` | counter | `surface`, `name`, `status` | Calls through the MCP and A2A gateways, by `mcp`, `a2a` or `a2a_card`, the server or agent name, and the status the client received. |
| `kalgateway_failovers` | counter | | Upstream attempts that moved on to another target. |
| `kalgateway_overloaded` | counter | | Proxy calls refused with 503 because all slots were busy. |
| `kalgateway_rate_limited` | counter | | Requests refused by a limit policy. |
| `kalgateway_guardrail_hits` | counter | `policy`, `direction`, `action` | Guardrail rules that matched. |
| `kalgateway_guardrail_plugin_calls` | counter | `policy`, `plugin`, `direction`, `outcome` | Calls to guardrail engines, by `clean`, `rewritten`, `blocked` or `error`. |
| `kalgateway_cache_hits` | counter | | Calls answered from the cache. |
| `kalgateway_cache_misses` | counter | | Cacheable calls with no stored answer. |
| `kalgateway_build_info` | gauge | `version` | Always 1; the label carries the version. |

Counters are exposed with the `_total` suffix, as `kalgateway_requests_total{endpoint="chat_completions",status="200"}`.
The `endpoint` label is one of `chat_completions`, `completions`, `embeddings`, `messages` and
`models`. The store poll histogram has buckets at 1, 5, 10, 25, 50 and 100 milliseconds, then 0.25,
0.5, 1, 2.5 and 5 seconds.

A call through the MCP or A2A gateway is not a usage event: it reports no tokens and has no
price, so it appears in `kalgateway_gateway_requests` and in its span, and nowhere in
`/admin/v1/usage`.

`kalgateway_tokens` only counts what an upstream reported: a call whose answer carried no usage adds
nothing. Request latency is not a metric; it is recorded per call in the usage events and on the
request span.

A scrape configuration is the usual one:

```yaml
scrape_configs:
  - job_name: kalgateway
    static_configs:
      - targets: ["127.0.0.1:9100"]
```

## Spans

Every proxied request opens a `kalgateway.request` span, and every upstream attempt a
`kalgateway.upstream` span inside it.

| Span | Fields |
|---|---|
| `kalgateway.request` | `endpoint`, `shape` (`openai` or `anthropic`), `client_model`, `caller_id`, `target_model`, `status`, `input_tokens`, `output_tokens`, `cost_micros` |
| `kalgateway.upstream` | `target_model`, `provider`, `upstream_model`, `upstream_status`, `error` |
| `kalgateway.mcp` | `server`, `method`, `caller_id`, `status` |
| `kalgateway.a2a` | `agent`, `method`, `caller_id`, `status` |
| `kalgateway.a2a_card` | `agent`, `caller_id`, `status` |

A field is filled in when it becomes known: the caller and the client-facing model as soon as the
request is parsed, the target when a target answered or was the last one tried, the status always,
and the token counts and cost when usage was recorded. A cached answer records the target it was
stored from and no tokens.

## Logs

Logs always go to stdout in a readable format. `KALGATEWAY_LOG` overrides the level from the
configuration file and takes `tracing` filter syntax, for example `info,kalgateway_proxy=debug`.

The gateway logs what an operator needs to follow it: the store revision it loaded and how many
models, keys and warnings came with it; configuration issues, one line per skipped resource; target
failures and failovers; guardrail matches; cache hits; usage flush failures; and the listener
addresses at startup.

Successful proxy and cache access lines use a dedicated worker and a bounded queue of
2,048 entries. `proxy.access_log_every` defaults to 100, which records one in every 100
successes at info level. Set it to 1 to enqueue every success or 0 to disable these lines.
The gateway counts queue loss in `proxy.access_logs_dropped` on the status endpoint.
Error messages, audit records, usage accounting, rate limits and tracing spans are independent
of this setting. Access logs are best effort. Use the [durable journal](policies.md) for usage.

## OpenTelemetry export

Set `telemetry.otlp` in the configuration file to export spans and log records:

```yaml
telemetry:
  otlp:
    endpoint: "http://127.0.0.1:4317"   # collector base URL
    protocol: grpc                      # or http_protobuf, usually port 4318
    service_name: kalgateway              # the service.name resource attribute
    headers: {}                         # optional, for a collector behind an authenticating proxy
```

- `grpc` sends to the endpoint as given. `http_protobuf` appends `/v1/traces` and `/v1/logs` to the
  base URL, and refuses an endpoint that already ends in `/v1/traces`, `/v1/logs` or `/v1/metrics`.
- `headers` become gRPC metadata, which needs lower-case ASCII names and printable values, or HTTP
  headers. A header gRPC cannot carry is a configuration error.
- A malformed endpoint, an unknown protocol or a bad header fails startup rather than being
  discovered later.
- Spans and log records are batched on the gateway runtime. A collector that is down or slow never
  blocks a request; the exporter reports the failure and keeps going.
- On shutdown the gateway flushes what is queued before it exits.

Without `telemetry.otlp` the gateway writes to stdout and exports nothing. Exporting metrics over
OTLP is not implemented.

## The status document

`/status/config` is the quickest way to see what a gateway has loaded:

```json
{
  "service": "kalgateway",
  "version": "0.1.0",
  "ready": true,
  "snapshot": { "revision": 9, "loaded_at": "…", "resources": { "model": 2, "api_key": 1 } },
  "runtime": {
    "revision": 9,
    "loaded_at": "…",
    "models": 2, "routes": 1, "provider_keys": 1, "caller_keys": 1,
    "limit_policies": 1, "guardrails": 1, "cache_policies": 1, "cached_answers": 3,
    "warnings": []
  },
  "usage": { "recording": true, "written": 42, "dropped": 0 },
  "store": { "healthy": true, "schema_version": 6 }
}
```

`runtime.warnings` lists every resource that was skipped and why, which is where a missing master
key, a model pointing at a provider key that is not there, or a key bound to a limit policy that
does not exist shows up. Check [usage delivery](operations.md#usage-events) when
`usage.dropped` increases.

The `proxy` object in `/status/config` and `/admin/v1/status` includes `max_body_bytes`,
`max_in_flight`, `read_timeout_ms`, `in_flight` and `overloaded`. With no concurrency limit,
both slot fields are null. Overload refusals happen before endpoint handlers and are counted
separately from model requests and key policy refusals.

To investigate a spike in latency, sample `proxy.upstreams` on the authenticated
status endpoint twice during the spike. A rising `waiting` count means calls
are waiting for provider capacity. If `response_us` grows faster per observation
while the queue stays empty, look at time spent after admission, including budget
checks and the upstream call. The [counter definitions](configuration.md#protect-a-slow-upstream)
explain which requests contribute. These counters aggregate all configured keys
and reset on restart.
