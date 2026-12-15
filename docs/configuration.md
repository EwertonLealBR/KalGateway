# Configuration

The gateway reads one bootstrap file, `kalgateway.yaml` by default, and environment variables.
Everything else — credentials, models, keys, policies — lives in the database and is managed
through the [control API](control-api.md).

## The file

Only `store.url` is required. Unknown keys are rejected, so a typo stops the gateway at startup
instead of being ignored.

```yaml
log_level: info                       # default: info

store:
  url: "file:./kalgateway.db"           # required
  # auth_token: "..."                 # required for a remote URL

proxy:
  addr: "0.0.0.0:8000"                # default
  max_body_bytes: 16777216            # default 16 MiB
  max_response_bytes: 16777216        # buffered upstream body
  persistent_limits: false            # true uses the primary database
  # max_in_flight: 8                  # optional, 1 to 65535
  # read_timeout_ms: 60000            # optional upstream idle timeout

control:
  addr: "127.0.0.1:8001"              # default

metrics:
  addr: "127.0.0.1:9100"              # default

snapshot:
  poll_interval_ms: 2000              # default; anything below 100 is raised to 100

usage:
  batch_size: 500                     # events per write
  # queue_wait_ms: 25                 # optional wait for space in the memory queue
  flush_interval_ms: 1000             # longest wait; anything below 50 is raised to 50

telemetry:
  otlp:                               # optional; without it the gateway only writes to stdout
    endpoint: "http://127.0.0.1:4317"
    protocol: grpc                    # grpc (default) or http_protobuf
    service_name: kalgateway            # default
    headers: {}                       # extra headers for the collector
```

## The store

`store.url` decides where configuration and usage live:

| Value | Target |
|---|---|
| `file:./kalgateway.db` or a bare path | A local database file. No external service. |
| `libsql://…`, `https://…`, `http://…` | A remote database, reached over the Hrana protocol. `store.auth_token` is required. |

A remote URL is opened like a local file: the gateway applies pending migrations at startup, polls
the revision, and reads and writes the same tables. Every statement is a round trip over the
network, so usage events are written a few statements at a time instead of one per event. A
replica — a local read replica of a remote primary — is not implemented: the store refuses it
with `replica store targets are not implemented yet`, and the bootstrap file has no way to ask
for one.

## The listeners

The proxy listener is the only one that should face clients. The control listener carries the
control credentials and the console, so keep it on loopback or a private network. The metrics listener is
unauthenticated; the gateway logs a warning when it is bound to anything but loopback.

## Optional monitoring

[AI Gateway Scope and Watch](scope-and-watch.md) share the private control listener and require
a named identity or a legacy admin token at startup. Enable read-only MCP tools with `scope.enabled` and local alerts
with `watch.enabled`. Both default to false. Monitoring rules and optional explanation
limits live in the bootstrap file. Restart to apply edits.

## Proxy capacity

Body limits, timeouts and the optional in-flight cap require positive integers. A body larger than
`max_body_bytes` receives HTTP 413. If set, `max_in_flight` caps concurrent model, MCP
and A2A calls across callers, including uploads, model listings and streaming responses.
The gateway rejects excess calls before buffering with HTTP 503, code `gateway_busy`
and `Retry-After: 1`. Health, control and metrics endpoints remain available.
The limit applies per process and defaults to uncapped.

`read_timeout_ms` limits inactivity while waiting for upstream headers and between reads
on the shared HTTP client. It defaults to off. Connection establishment still has a
ten-second timeout. A timeout before headers follows the transport failure path. A timeout
after a stream starts can interrupt the body. The timer does not bound total generation
time or client upload duration. See [edge deployment](edge.md) for sizing guidance.

## Concurrency and connection pools

Choose a profile under `proxy`. Settings take effect on restart. The default is `balanced`.
The numbers below apply to **idle connections per upstream host**. Idle connections consume
file descriptors and memory. They do not reserve inference capacity.

| Profile | Runtime workers | Idle connections per host | Idle expiry | HTTPS |
|---|---|---:|---:|---|
| `edge` | Available CPUs up to 2 | 8 | 30 s | Negotiate HTTP/2 or HTTP/1.1 |
| `balanced` | Tokio default, honors `TOKIO_WORKER_THREADS` | 1,024 | 90 s | Negotiate HTTP/2 or HTTP/1.1 |
| `high_throughput` | Available CPUs up to 32 | 2,048 | 90 s | Also enable adaptive HTTP/2 flow control and 30 s pings on active connections |

The shared client reuses connections across requests. HTTP/2 can carry multiple requests on
one negotiated TLS connection. Plain HTTP uses HTTP/1.1. Set `http2: false` for upstreams
that require HTTP/1.1. WebSocket connections have their own lifetime.

```yaml
proxy:
  profile: high_throughput
  worker_threads: 8
  pool_max_idle_per_host: 128
  pool_idle_timeout_ms: 60000
  http2: true
  access_log_every: 100
  listen_backlog: 1024
  prewarm_provider_keys: [local_gpu]
  provider_pools:
    local_gpu:
      max_connecting: 4
      max_idle: 16
      prewarm: 2
  max_in_flight: 128
  upstreams:
    local_gpu:
      min: 2
      initial: 8
      max: 24
      target_ms: 600
      max_queue: 8
      queue_ms: 50
    vendor:
      min: 16
      initial: 16
      max: 16
      target_ms: 1000
```

Use the provider **key name** for each entry. The example overrides worker count and pool
defaults. `worker_threads` accepts 1 through 256. Setting the idle cap to zero disables idle
pooling on the shared client.

### Absorb a burst of connections

`listen_backlog` requests a proxy TCP accept backlog of 1 to 65,535. The OS can cap
it. Omit it to keep the platform default. It has no effect on established connections
or the control and metrics listeners.

Add a `provider_pools` entry only for keys that need isolation. Each entry creates
a dedicated HTTP client. All aliases using the key share its pool. In the example,
up to four TCP/TLS connection attempts can run at once. Existing connections remain
available for reuse. The pool grows with demand, keeps at most 16 idle connections
per host and expires them after 60 seconds. The shared client handles unlisted keys.
Waiting for a dial slot counts toward the ten-second connect timeout. Use the request
limits below to bound work waiting for connections. WebSocket upgrades use a separate
transport.

Only keys in `prewarm_provider_keys` receive startup probes. The default is one HEAD
request per distinct allowlisted key in the initial snapshot. Set `prewarm` for that
key to request more concurrent probes, up to the smallest of 32, `max_connecting`
and the idle cap. Probes have a two-second timeout, use no credentials or provider
headers, skip URLs with credentials or queries and never follow redirects. A server
can close a connection or multiplex the probes. The configured count does not guarantee
that many open sockets. There is no background refresh. Leave both lists empty on
memory-constrained nodes unless testing shows a benefit.

### Protect a slow upstream

Keys without an entry have no additional cap. All aliases using one key share its slots on
this gateway. Different keys and replicas are independent. Keep `max_in_flight` for the
whole process, especially on small hosts. Set `min`, `initial` and `max` equal to use a
fixed limit. Adaptive limits require `0 < min <= initial <= max` and a positive `target_ms`.
Choose a target from typical response times for that provider. Timing runs from slot
acquisition through the adapter response, normally until headers for streaming calls.
It can include budget reservation and translation.

A timeout, HTTP 408, 429 or 5xx, transport failure or four successive slow observations
halve the current limit down to the minimum. After 32 fast responses admitted at capacity,
the limit increases by one up to the maximum. Existing streams finish even when the limit
falls below current occupancy. Audio, realtime and streamed responses hold slots through
completion or disconnect. For batch jobs, only the HTTP exchange occupies a slot.

The default is immediate refusal. Set both `max_queue` and `queue_ms` to positive values
to allow bounded waiting. Slots go to waiting calls in arrival order. A cancelled or
expired call releases its place. Queued calls retain their request bodies and global slots.
Admission runs after cache lookup and before a budget reservation. A busy target can
use an eligible retry on a route. With no remaining option, the client receives HTTP 503,
code `upstream_busy` and `Retry-After: 1`. The caller's request-rate check still applies.
MCP and A2A relays use the gateway-wide limit.

The authenticated `/admin/v1/status` response includes aggregate counters under
`proxy.upstreams`. For configured gates, `waiting` is the current queue depth and
`queued` counts entries including timeouts. `wait_us` sums time to grant for queued
calls that received a slot. Divide the change in `response_us` by the change in
`observations` to estimate mean time from admission to the adapter result in
microseconds. These counters reset on restart and expose no provider names.

See [Scope and Watch](scope-and-watch.md) for pressure signals and
[the concurrency benchmark](../benchmarks_results.md#warm-concurrency) for sizing.

## Policy options

Set `proxy.max_response_bytes` to bound each buffered upstream response (16 MiB by default).
Enable `proxy.persistent_limits` to store minute windows in the primary database.
Use `control.identities` to associate personal bearer tokens with roles. Set `usage.journal_dir`
for durable delivery and both `usage.retention_days` and `usage.summary_days` for cleanup.
These settings are optional. See [examples and failure behavior](policies.md).

## Snapshot polling

Every configuration write bumps a revision. Each gateway polls `store.revision()` every
`snapshot.poll_interval_ms` and, when it moved, rebuilds its in-memory runtime and swaps it
atomically. A reload that fails keeps the previous runtime and is counted in
`kalgateway_snapshot_reload_errors`.

## Usage batching

The in-memory writer flushes after `batch_size` events or `flush_interval_ms`,
whichever comes first. By default a full queue drops new events immediately.
Set `usage.queue_wait_ms` to 1 through 65,535 milliseconds to let the request
wait for space only when the queue fills. Bound outstanding requests with
`proxy.max_in_flight` when enabling this option. A slow store can increase response
latency. Timeouts, cancelled waits and failed writes still count as drops. Monitor
`usage.written` and `usage.dropped` in the authenticated status response.

For crash recovery, enable `usage.journal_dir` instead. The gateway rejects a
configuration that combines this option with `queue_wait_ms`.

## Telemetry

With `telemetry.otlp` set, spans and log records are exported over OpenTelemetry and nothing else.
`protocol: grpc` sends to the endpoint as given; `http_protobuf` appends `/v1/traces` and
`/v1/logs` to the base URL, and an endpoint that already names a signal is refused. `headers` are
sent as gRPC metadata or HTTP headers. A malformed endpoint or an unknown protocol fails startup; a
collector that is down never blocks a request. See [Observability](observability.md).

## Environment variables

| Variable | Effect |
|---|---|
| `KALGATEWAY_MASTER_KEY` | 32 bytes of hex (64 characters). Seals and opens provider secrets. Without it, provider keys cannot be created and models cannot be called. |
| `KALGATEWAY_ADMIN_TOKEN` | Optional full-access credential. The listener starts with this token or named identities. |
| `KALGATEWAY_SCOPE_TOKEN` | Dedicated bearer token for read-only MCP monitoring. Required when Scope is enabled. |
| `KALGATEWAY_WATCH_API_KEY` | Optional provider credential for Watch explanations. Without it detection continues locally. |
| `KALGATEWAY_LOG` | Overrides `log_level`, in `tracing` filter syntax, for example `info,kalgateway_proxy=debug`. |

## The command line

```text
kalgateway [--config PATH] [run|migrate]
```

`run` is the default. `migrate` opens the store, applies pending migrations and exits. The config
path defaults to `kalgateway.yaml`.
