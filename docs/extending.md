# Extending

How to add something to KalGateway without breaking what is already there. The reasoning behind the
shape is in [Expandability](../Concepts/14-expandability.md); this page is the mechanics: which
files, which tests, which docs.

## Orientation

Fifteen crates, two paths. The **control path** writes configuration to the store; the **request
path** reads configuration from an immutable in-memory runtime. A change belongs to
whichever path owns the thing you are changing.

| Crate | What you change it for |
|---|---|
| `kalgateway-core` | Resource kinds, typed specs and their validation, the provider enum, pricing |
| `kalgateway-store` | The store contract, migrations, credentials, usage events |
| `kalgateway-runtime` | What a loaded configuration resolves to; loaders and warnings |
| `kalgateway-router` | Target order, failover, cooldowns |
| `kalgateway-limits` | Request and token windows |
| `kalgateway-cache` | The exact-match cache |
| `kalgateway-guard` | Compiled guardrail rules |
| `kalgateway-plugins` | Clients for guardrail engines |
| `kalgateway-provider` | Upstream adapters and translation |
| `kalgateway-proxy` | Client-facing handlers, including the MCP and A2A gateways |
| `kalgateway-admin` | The control API |
| `kalgateway-obs` | Metrics and tracing |
| `kalgateway-server` | The bootstrap file, wiring, poller, console, the binary |

The rules a change has to keep, in one list:

1. Keep configuration lookups in memory. Budget reservations and batch ownership require storage.
2. A spec is validated when it is written; unknown fields are rejected.
3. Unresolved resources normally produce warnings. An invalid budget must abort the reload.
4. Seal provider credentials. Reference plugin and relay secrets by environment variable.
5. Policy fails closed.
6. Relay unless a policy needs the whole answer.
7. Configuration is written only through the control API, which bumps the revision.
8. Per-process state stays per process.

## 1. Adding a provider adapter

An adapter translates a request or preserves its native wire format. See [the provider matrix](provider-compatibility.md).

1. **`crates/kalgateway-core/src/provider.rs`** — add a variant to `Provider` with its
   `#[serde(rename = "…")]`, an entry in `ALL`, an arm in `as_str` and an arm in
   `default_base_url` (an empty string means the provider key must set `base_url`). `FromStr` and
   the serde names follow from `ALL`.
2. **`crates/kalgateway-provider/src/lib.rs`** — implement `Adapter`:

   ~~~rust
   #[async_trait]
   pub trait Adapter: Send + Sync {
       fn supports(&self, endpoint: Endpoint) -> bool;

       async fn send(
           &self,
           client: &Client,
           target: &Target,
           endpoint: Endpoint,
           body: &Value,
           stream: bool,
       ) -> Result<UpstreamBody, UpstreamError>;

       // A client that speaks the Anthropic Messages shape; has a default.
       async fn send_anthropic(&self, client: &Client, target: &Target, endpoint: Endpoint,
                              body: &Value, stream: bool) -> Result<UpstreamBody, UpstreamError>;
   }
   ~~~

   Return `UpstreamBody::Passthrough(response)` to relay the upstream answer unchanged, or
   `UpstreamBody::Translated { status, content_type, stream }` for a body you produced. Use
   `UpstreamError::Unsupported(provider, endpoint.label())` for an endpoint you cannot serve —
   `supports` returning false makes the proxy answer `501` before any upstream call —
   `Translate` for a request you cannot translate, which the proxy returns as `400` without a
   retry, and `Transport` for a failure to reach the upstream, which fails over.
3. Register it in `adapter_for(provider)`.
4. If the wire shape differs, put the translation in its own module, as `anthropic.rs` does, and
   unit-test both directions and the event stream.
5. **Docs** — the provider table in [Provider compatibility](provider-compatibility.md), the `provider_key` fields in
   [Resources](resources.md).
6. **Tests** — unit tests beside the adapter, and an end-to-end test in
   `crates/kalgateway-server/tests` against a stand-in upstream.

## 2. Adding a resource kind

1. **`crates/kalgateway-core/src/resource.rs`** — a variant in `ResourceKind`, an entry in `ALL` and
   an arm in `as_str`. Parsing, the wire name and the snapshot counts follow from `ALL`.
2. **`crates/kalgateway-core/src/spec.rs`** — a typed spec with `#[serde(deny_unknown_fields)]`, its
   defaults, a `validate()`, and constants for its limits beside the existing ones.
3. **`crates/kalgateway-runtime/src/lib.rs`** — a loader and a resolved struct. A resource that cannot
   be resolved becomes a warning in `runtime.warnings`; it does not fail the load.
4. **`crates/kalgateway-admin/src/lib.rs`** — an arm in `validate_spec`, so the control API refuses a
   broken spec at write time.
5. **The store needs no migration.** Every kind lives in one `resources` table with its spec as
   JSON. The exception is a kind that needs per-caller-key access lists, as the MCP and A2A gateways
   do: that is a side table, a new file in `migrations/`, an entry in
   `crates/kalgateway-store/src/migrations.rs`, fields on `NewApiKey` and `ApiKeyRecord`, and an
   `allows_*` method on the caller key.
6. **Console** — a page in `console/src/kinds.ts` and a navigation entry in
   `console/src/App.tsx`.
7. **Docs** — a section in [Resources](resources.md) and the kinds list in
   [Control API](control-api.md).
8. **Tests** — the store round trip, the runtime load and its warnings, and the control API plus the
   request path in `crates/kalgateway-server/tests`.

`provider_key` and `api_key` are dedicated kinds with their own endpoints; a new kind uses the
generic `/admin/v1/resources/{kind}` routes.

## 3. Adding a routing strategy

A variant in `RoutingStrategy` in `crates/kalgateway-core/src/spec.rs`, and a branch in `select` in
`crates/kalgateway-router/src/lib.rs`. Keep the property that makes the current code correct: state
advances once per request, for the target that request will use first, so ordering the rest of the
plan cannot make one request count as several. The failover loop, the cooldown and the retry rules in
the proxy do not change. Add a test that asserts the order, and update
[Resources](resources.md).

## 4. Adding a guardrail matcher or action

A variant in `GuardrailMatcher` or `GuardrailAction` in `crates/kalgateway-core/src/spec.rs`, the
`needs_pattern()` answer, and an arm in `CompiledRule::compile` in `crates/kalgateway-guard/src/lib.rs`.
A built-in matcher is a constant regular expression; a compiled expression keeps the 1 MiB size limit.
Add tests for a match, a non-match and a redaction, and update [Resources](resources.md).

## 5. Adding a guardrail engine

1. A variant in `GuardrailPluginSpec` — the enum is internally tagged by `engine` — with its own
   fields and validation.
2. A client in `crates/kalgateway-plugins/src/lib.rs` that builds the request, reads the answer, and
   maps it to one of the three outcomes the proxy understands: nothing to report, different text, or
   a refusal. Anything else is an error.
3. Do not add a retry, and do not make an answer you cannot parse a pass: the shared error mapping
   already treats a timeout, a failed connection, a non-2xx status, an unreadable answer, a missing
   token variable and a string over 64 KiB as errors, and `on_error` decides what happens.
4. Tests in `crates/kalgateway-plugins/tests/engines.rs`, and a section in
   [Guardrail plugins](plugins.md).

## 6. Adding a gateway surface

A new protocol the gateway fronts — a third kind beside MCP and A2A — is a module in
`crates/kalgateway-proxy/src` that uses the shared pieces in `relay.rs`: authentication, the request
limit, header forwarding, the static headers of the spec, the upstream credential, `send`,
`relay`, `respond`, `collect` and the metric counter. Register the routes in
`kalgateway_proxy::router`.

If callers need a per-key access list for it, that is a side table and a migration, as described
under resource kinds. Give it a span and a surface label on `kalgateway_gateway_requests`.

Keep the two rules that make the existing gateways safe: relay rather than translate, and answer a
refusal inside a relayed message in the upstream's own error shape, so no client retries. Refusals
the gateway makes before relaying — no key, no access, no such resource, over the limit — use the
gateway's error object. `crates/kalgateway-server/tests/gateways.rs` is the pattern to copy for the
end-to-end test.

## 7. Adding a metric or a span

A metric is a label struct and a registered family in `crates/kalgateway-obs/src/lib.rs`, incremented
inline on the request path and documented in [Observability](observability.md). A span is a
`tracing::info_span!` whose fields are filled in as they become known, so a span that ends early
still carries what was established.

## 8. Changing the store

Add a file to `migrations/` and register it in `crates/kalgateway-store/src/migrations.rs`. Every
migration must be safe to replay: the SQL runs in one transaction and the recorded version is written
afterwards. Update the schema version the tests assert on, and the tables in
[Operations](operations.md).

## 9. The gate

Every change has to pass all of it:

~~~bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
bash scripts/brand-lint.sh
cd console && npm run build
~~~

`--all-targets` means the benchmarks are linted too. Two more when the change warrants them:

~~~bash
python3 scripts/docker-smoke.py --image kalgateway:smoke     # anything a container runs
cargo bench --workspace                                     # anything on the request path
~~~

## 10. What a reviewer will check

- No secret in the store: an environment variable name, read at call time.
- Unknown fields rejected, not ignored.
- A policy that cannot be evaluated fails closed.
- Ordinary inference without budgets keeps its configuration lookups in memory.
- A stream is relayed, not buffered, unless a policy needs the whole answer.
- Per-process state has not quietly become shared state.
- The docs describe what the code does, and say plainly what it does not do.
- No reference to the upstream product anywhere in the tree; `scripts/brand-lint.sh` enforces it.

Back to [Integration](integration.md), or to the concept pages in
[Concepts/](../Concepts/README.md).
