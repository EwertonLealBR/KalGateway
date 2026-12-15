# Architecture

![KalGateway request path and control plane](architecture.svg)

The control API writes configuration to the database. Request handlers read the immutable
runtime, swapped atomically when the store revision changes. Two operations require
synchronous storage on the proxy path. Paid calls under a [budget](budgets.md) reserve
against a shared ledger, and [batch operations](provider-compatibility.md) verify ownership.

## Crates

| Crate | Responsibility |
|---|---|
| `kalgateway-core` | The resource model, the typed spec of every kind with its validation and defaults, the snapshot, identifiers, pricing, errors. |
| `kalgateway-crypto` | SHA-256 hashing of caller keys; AES-256-GCM sealing of provider secrets under the master key. |
| `kalgateway-store` | The `KalStore` contract and its implementation — a local database file through libSQL, a remote database over the Hrana protocol — with migrations, revisions, changelog, credentials and usage events. |
| `kalgateway-runtime` | The resolved configuration at one revision — models bound to opened credentials, routes, compiled guardrails, cache and limit policies, caller keys by hash — behind a lock-free handle. |
| `kalgateway-router` | Target order for routing models: [six strategies](policies.md#routing-strategies), cooldowns and retryable statuses. |
| `kalgateway-limits` | Fixed one-minute request and token windows per caller key and model. |
| `kalgateway-usage` | Token parsing for provider wire formats, a stream tap that reads usage without changing the bytes, and the batched writer. |
| `kalgateway-guard` | Compiled guardrails: keyword, regular-expression and personal-data matchers, block and redact actions, and the text they look at. |
| `kalgateway-plugins` | The HTTP clients for guardrail engines that run outside the gateway: LLM Guard, Llama Firewall, Presidio and NeMo Guardrails. |
| `kalgateway-cache` | The exact-match response cache with TTL, scope and a size bound. |
| `kalgateway-provider` | OpenAI and Anthropic translation, Azure key authentication, native Google, Bedrock and Ollama protocols. |
| `kalgateway-proxy` | The client-facing handlers: authentication, resolution, limits, guardrails, cache, failover, relay, usage capture, error shapes — and the MCP and A2A gateways in `relay`, `mcp` and `a2a`. |
| `kalgateway-admin` | The control API: authorization, spec validation, writes, listings. |
| `kalgateway-obs` | The metrics registry and the tracing setup with OpenTelemetry export. |
| `kalgateway-server` | The bootstrap file, the wiring, the revision poller, the embedded console and the `kalgateway` binary. |

## The request path

A call arrives on the proxy listener and is handled by `kalgateway-proxy`:

1. **Load the runtime.** One atomic load of the current `Runtime`; the handler holds it for the whole
   request, so a reload in the middle cannot change what this request sees.
2. **Authenticate.** The bearer token — or `x-api-key` on `/v1/messages` — is hashed by
   `kalgateway-crypto` and looked up among the caller keys.
3. **Resolve.** The `model` field is matched against the models and the routes. `kalgateway-router`
   turns a route into an ordered list of targets.
4. **Check limits.** Apply a local key and model window or consult the shared primary.
5. **Choose a target.** Run input rules and plugins, then check the cache. On a miss,
   acquire any configured provider slot before reserving budgets. With a bounded
   queue, waiters receive slots in arrival order. Cancellation frees a place.
   The adapter translates the request if necessary and uses the provider key’s
   dedicated HTTP pool when configured. An eligible failure can advance
   to the next target. Direct OpenAI-compatible requests without content policies,
   caching or budgets can rewrite just the model field without building a JSON tree.
6. **Return the answer.** Enforce the buffered response limit, extract usage, settle
   reservations and inspect output. Models with output checks refuse streams.
   Streaming requests retain capacity until completion or disconnect.
7. **Record usage.** The memory queue batches events for storage. With a journal,
   concurrent requests can share a disk sync before the writer delivers the events.
   [Usage delivery](policies.md#usage-delivery-and-retention) documents failure handling.

## The control path

1. A write arrives on the control listener. `kalgateway-admin` checks the authenticated role and validates
   the spec with the typed model in `kalgateway-core`, including references to other resources.
2. A provider secret is sealed by `kalgateway-crypto` before it is handed to the store. A caller key
   is generated, shown once, and only its hash is stored.
3. `kalgateway-store` writes in a transaction that bumps `meta.revision` and appends to the
   changelog. Usage writes do neither.
4. The poller in `kalgateway-server` sees the new revision, loads the resources into a snapshot, and
   asks `kalgateway-runtime` to build a new runtime. Resources that cannot be resolved are skipped
   with a warning. Invalid budgets abort the reload and leave the previous snapshot active.
5. The new runtime is swapped in. Every listener sees it at once.

## What lives in the process

| State | Owner | Lifetime |
|---|---|---|
| Loaded snapshot and runtime | `kalgateway-core`, `kalgateway-runtime` | Replaced on every revision change. |
| Target weights and cooldowns | `kalgateway-router` | Until the process exits. |
| Limit windows | `kalgateway-limits` | One minute each. Optionally persisted by `kalgateway-store`. |
| Cached answers | `kalgateway-cache` | Until the TTL or the size bound evicts them. |
| Provider slots and queues | `kalgateway-proxy` | Per configured provider key on this process. Aliases share the limit. |
| Queued usage events | `kalgateway-usage` | 4,096 events in memory by default. An optional disk journal retains pending events until commit. |
| Metrics | `kalgateway-obs` | Since start. |

## Secrets

- A caller key is never stored. The database holds its SHA-256 hash and a twelve-character prefix;
  the runtime indexes keys by that hash.
- A provider secret is sealed with AES-256-GCM under `KALGATEWAY_MASTER_KEY` — a fresh nonce each
  time, base64 of nonce followed by ciphertext — and opened only when the runtime is built.
- The master key and the admin token are environment variables and appear in no table.

## Dependencies

The workspace uses axum and tokio for the listeners, reqwest with rustls for upstream calls, the
libSQL client for a local database file and reqwest for a remote one, serde and serde_yaml_ng for JSON and the bootstrap file, clap for the
command line, arc-swap for the runtime handle, regex for guardrails, sha2 and aes-gcm for secrets,
prometheus-client for metrics, and the OpenTelemetry SDK, OTLP exporter and tracing bridge for
telemetry. The licences of everything in the tree are checked by `cargo deny`; see `deny.toml`.

## Build and tests

The [quickstart](quickstart.md#build-and-run) builds the embedded console and server.
Run these checks from the repository root before submitting a change.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
bash scripts/brand-lint.sh
(cd console && npm test)
```

The server tests exercise real listeners against temporary stores and local providers.
See [deployment tests](deployment-tests.md) for container and multi-node checks and
[benchmark commands](../benchmarks/README.md) for performance measurements.

## Not built yet

- A replica store target — a local read replica of a remote primary. A remote database over the
  Hrana protocol is opened, migrated and polled like a local file; a replica is refused.
- Exporting metrics over OTLP.
- A standalone directory for teams. The remaining inactive resource kinds are `team`,
  `observability_exporter` and `oidc_provider`.
- Translating between MCP revisions or between A2A card versions, and the gRPC and HTTP+JSON A2A
  bindings; [MCP and A2A gateways](gateways.md) lists the rest.
- Semantic routing, ensembles and multi-tenant roles.
