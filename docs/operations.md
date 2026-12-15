# Operations

This page is about running the gateway: what it does at startup, how configuration reaches it, what
lives in the database, and what to do about keys, backups and shutdown.

## Startup

```text
kalgateway [--config PATH] [run|migrate]
```

1. The bootstrap file is read. Only `store.url` is required, and an unknown key stops the process
   rather than being ignored.
2. Telemetry is set up. A malformed OTLP endpoint, an unknown protocol or a header gRPC cannot
   carry fails here.
3. The store is opened and pending migrations are applied. A remote URL needs `store.auth_token`;
   a replica target is refused with `replica store targets are not implemented yet`.
4. `KALGATEWAY_MASTER_KEY` is read. If it is missing or malformed the gateway still starts, logs a
   warning, and leaves provider secrets sealed.
5. The usage writer starts, the first configuration load runs, and the listeners bind.
6. The control listener binds with individual identities or a nonblank `KALGATEWAY_ADMIN_TOKEN`. Otherwise the
   gateway logs that the control API is disabled.

`kalgateway migrate` does steps 1 to 3 and exits, which is the way to bring a database up to date
before a rollout.

## Tuning a node

Choose a [runtime profile](configuration.md#concurrency-and-connection-pools) before
changing individual pool settings. The edge bootstrap file sets a global request cap.
An upstream slot cap can protect one model server while other providers keep serving.
If the queue fills, look at `upstream_busy`, `upstream_throttled` and p95 together
before adding capacity. A rise in 429s means the provider is asking the gateway to slow down.

A file database uses a writer and a separate reader with bounded statement caches.
A private in-memory database keeps one connection. The remote store allows eight
independent statement streams alongside one serialized multi-statement transaction
per gateway. Reservations and persistent limit checks still run on the writable
primary. Size that primary for the combined load from all replicas.

The default success access log samples one request in 100. Set `proxy.access_log_every: 1`
to enqueue every success. Check `proxy.access_logs_dropped` separately from usage loss.
For deployments using the Rust crates directly, await `UsageRecorder::record` so journal
acknowledgements complete before returning the response.

## Readiness and health

| Check | Path | Answer |
|---|---|---|
| Liveness | `/livez` on the proxy and control listeners | `ok` |
| Readiness | `/readyz` on the proxy listener, `/status/ready` on the metrics listener | `ready`, or `503 not ready` until the first load succeeded |

A failed store poll does not take the gateway out of service: it keeps the configuration it has,
sets `kalgateway_store_healthy` to 0 and logs the error. A reload that fails is counted in
`kalgateway_snapshot_reload_errors` and also keeps the previous configuration.

## Hot reload

Every configuration write bumps a revision in the store. Each gateway polls the revision every
`snapshot.poll_interval_ms` (two seconds by default, never less than 100 ms). When it has moved,
the gateway loads the resources into a snapshot, builds a new runtime from it — models bound to
their opened credentials, caller keys indexed by hash, guardrails compiled, routes and policies
resolved — and swaps it in atomically. A request in flight keeps the runtime it started with.

The runtime reports what it could not resolve in `runtime.warnings` of `/status/config` and in the
log, one line per resource:

- a provider key whose secret is missing or cannot be opened, which includes the case of no master
  key;
- a model whose provider key is not available — the model is skipped;
- a model that names an unavailable guardrail is skipped. An unavailable cache policy disables caching for that model.
- a plugin that cannot be built is skipped, along with guardrails requiring it and models requiring those guardrails.
- a caller key with an invalid expiry or an unresolved limit policy is skipped.
- a routing model with an unavailable target generates a warning.

Revocation and configuration changes take effect after a successful reload. If the store
is unavailable, the gateway keeps its last loaded revision. Paid budget reservations fail with
HTTP 503, and batch ownership checks require the database. Caller key expiry
is checked on each lookup against the node clock even during an outage. Keep clocks synchronized.

## The master key

`KALGATEWAY_MASTER_KEY` is 32 bytes of hex — 64 characters. It seals provider secrets with
AES-256-GCM before they are written to the database, and opens them when the runtime is built. The
key never reaches the database, and the database alone is not enough to read a provider secret.

- Without the key, the control API answers `503 master_key_missing` to a provider-key write, and
  every existing provider key is skipped at load time, so no model can be called.
- Losing the key means the provider keys have to be created again. There is no recovery path.
- Changing the key is not a command. Set the new value, then send each provider key again with
  `POST /admin/v1/provider-keys` under the same name: the sealed secret is replaced. Do this for
  every provider key before the next reload, or the ones you missed are skipped until you do.

Keep the key out of the configuration file and the repository; an environment variable or a secret
store is the place for it.

## Control identities

Use [named control tokens](policies.md#individual-control-identities) for role checks and
attributable changes. `KALGATEWAY_ADMIN_TOKEN` remains an optional full-access credential.
Restart the gateway to rotate credentials. Console sessions using revoked tokens are signed
out on their next request.

## The store

The database holds everything that is not in the bootstrap file:

| Table | Contents |
|---|---|
| `meta` | `schema_version` and the current `revision`. |
| `resources` | Every resource, one row per kind and name, with its spec as JSON. |
| `changelog` | One row per configuration write: revision, resource, operation, actor, time. |
| `api_keys` | Caller keys as SHA-256 hashes, with a prefix, allowed models, expiry and revocation. |
| `api_key_limits` | The limit policy each caller key is bound to. |
| `api_key_mcp_servers` | The MCP servers each caller key may reach; no rows denies access. |
| `api_key_a2a_agents` | The A2A agents each caller key may reach; no rows denies access. |
| `provider_keys` | Sealed upstream credentials. |
| `usage_daily` | Compacted usage by day, caller, model and status. |
| `limit_windows` | Persistent request and token windows when enabled. |
| `usage_events` | Recorded inference tokens, cost, status, latency and errors. |
| `budget_usage` | Daily spend and open reservations by budget name, in USD nanos. |
| `batch_objects` | Caller ownership of provider job, input and result IDs with the model binding. |

Migrations are applied in order at startup. Each runs in one transaction and is safe to replay, so
an interrupted upgrade can be retried. `/status/config` reports the schema version.

A local database file and a remote database hold the same tables and go through the same
migrations. A `libsql://`, `http://` or `https://` URL needs `store.auth_token` and is reached over
the Hrana protocol, where every statement is a round trip. A replica target is not implemented and
is refused.

### The remote client

The gateway speaks the Hrana protocol to a remote database itself, over `reqwest` and the same
current rustls its upstream calls use. libsql's own remote client is not built: it pins `hyper`
0.14, `rustls` 0.22 and `h2` 0.3, a stack with open advisories and no patched release that
satisfies its requirements. A local database file still goes through libsql.

- Opening a remote store talks to nothing; the first statement does, so a gateway can start
  against a database that is not up yet.
- One statement is one round trip, with a 30-second timeout. A database that cannot be reached
  fails the statement and is counted in `kalgateway_store_healthy`, not the process.
- A transaction runs on one stream and holds it until it commits or rolls back, as a single
  local connection does. A migration runs its statements in one transaction.

### Backups

Back up the optional journal directory too. The local database includes the sealed provider
secrets — which are useless without the master key — and the caller-key hashes. The gateway ships
no backup command: stop the gateway and copy the file. A copy taken while it is running can miss
the last writes. With a remote database, backups are whatever the database itself provides; the
gateway adds none.

### Usage growth

Raw events remain until you configure [retention and daily summaries](policies.md#usage-delivery-and-retention). Enabling retention deletes older detail permanently.

## Usage events

The default writer batches up to `usage.batch_size` events and flushes every
`usage.flush_interval_ms`. The memory queue holds 4,096 events. If `usage.dropped`
rises during a brief burst, try a small [queue wait](configuration.md#usage-batching)
and measure its effect on p99. The default wait is zero. A longer wait cannot fix
a store that is consistently slower than incoming traffic.

Check `usage.written` and `usage.dropped` in authenticated `/admin/v1/status`.
Failed memory-only writes also count as drops. For recovery after a crash or a
store outage, use the [disk journal](policies.md#usage-delivery-and-retention)
and monitor pending events and disk space.

## Shutdown

On `SIGINT` or `SIGTERM` the gateway stops accepting connections, lets the listeners finish, writes
whatever is still in the usage queue and waits for that write to reach the store, then flushes the
OpenTelemetry exporters. A store that cannot be reached therefore delays shutdown until the
statement times out. Abrupt termination loses pending memory-only events. Journaled events replay on restart.

## Several gateways

More than one gateway can run against one remote database. Each one polls the same revision and
rebuilds its own runtime, so a change written through any gateway's control API is live on all of
them within the poll interval, and a caller key created on one gateway authenticates on the next.
Sharing one local file between processes is not a deployment the gateway supports; use a remote
database. The primary stores [daily spending totals](budgets.md) and batch ownership for all gateways.
The following state stays per process.

- minute windows are local unless [persistent limits](policies.md#rate-windows) are enabled,
- routing weights and cooldowns are kept per process, so distribution is even in aggregate rather
  than exact per request;
- the cache is per process, so a call cached on one gateway is a miss on the next;
- usage events are written by whichever gateway served the call, and all of them land in the same
  table.

## Tuning

| Setting | Effect |
|---|---|
| `snapshot.poll_interval_ms` | How quickly a configuration change becomes live. Each poll is one cheap query. |
| `usage.batch_size` | Events per write. Larger batches mean fewer writes and more to lose on a crash. |
| `usage.flush_interval_ms` | The longest an event waits before it is written. |
| `telemetry.otlp` | Turns on trace and log export; without it the gateway only writes to stdout. |

The listeners are the other lever: only the proxy should face clients, and the control and metrics
listeners belong on loopback or a private network.
