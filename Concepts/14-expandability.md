# 14. Expandability

## What does "expandable" mean for a gateway?

That adding a provider, a resource kind, a policy or a protocol surface does not mean rewriting the
request path, the control plane or the store. A gateway that grows by copy-pasting a handler per
provider becomes impossible to reason about; one that grows through a seam stays the same size in
the places that matter.

KalGateway is built around a small number of seams. Each one is a place where a new thing is added by
implementing something narrow, and the rest of the system does not change.

## What are the seams?

| Seam | Where it lives | What adding one touches |
|---|---|---|
| **A provider adapter** | `kalgateway-provider`: the `Adapter` trait, and `adapter_for(provider)` | A struct implementing `supports` and `send`, a `Provider` variant in the core, a match arm, tests |
| **A resource kind** | `kalgateway-core` `ResourceKind` and its typed spec; `kalgateway-runtime` loader; `kalgateway-admin` `validate_spec` | An enum variant and its wire name, a spec struct with validation, a loader, an admin arm, a console page |
| **A gateway surface** | `kalgateway-proxy`: `relay.rs` holds the shared pieces, `mcp.rs` and `a2a.rs` are the two surfaces | A module with routes, using the shared authenticate, limit, header and respond helpers |
| **A guardrail matcher or action** | `kalgateway-core` enum, `kalgateway-guard` compiler | An enum variant, a compile arm, tests |
| **A guardrail engine** | `kalgateway-plugins`: one adapter per engine | A spec variant with its fields, an HTTP client, and the fail-closed error mapping |
| **A routing strategy** | `kalgateway-core` `RoutingStrategy`, `kalgateway-router` `select` | An enum variant and a branch; failover, cooldown and retry are untouched |
| **A limit or cache policy** | `kalgateway-limits`, `kalgateway-cache` | A small crate behind a narrow interface the proxy already calls |

[Extending](../docs/extending.md) is the step-by-step version of this table, with the files and the
tests each addition needs.

## What invariants hold the seams together?

A seam is only useful if the things on either side of it stay true. These are the rules a new
component is expected to keep:

1. **Load configuration into memory.** Reserve database access for operations that need durable state,
   including budget enforcement and batch ownership.
2. **A spec is validated when it is written.** The control API refuses a broken configuration, so
   the request path never meets one. Unknown fields are rejected, not ignored.
3. **Anything that cannot be resolved at load time is skipped with a warning**, and the rest of the
   configuration still loads. A missing provider key must not take the gateway down.
4. **Secrets are named, not stored.** A spec names an environment variable; the value is read when
   the call is made, and a missing variable fails the call.
5. **Policy fails closed.** An engine that cannot answer is an error. A refusal inside a relayed
   message looks like the upstream's own answer, so nothing retries.
6. **Relay unless a policy needs the whole answer.** Only a `tools/list` and a buffered completion
   are read before the client sees them.
7. **One writer, one revision.** Every configuration change goes through the control API, bumps a
   revision and lands in the changelog. Nothing else writes configuration.
8. **Choose where state lives.** Routing measurements, cooldowns and cache entries stay local.
   Budgets and optional persistent minute limits use the primary store across replicas.

## What does adding a thing actually cost?

Roughly, for the common cases:

- **A provider adapter**: one file in `kalgateway-provider`, one variant in `kalgateway-core`, one match
  arm, unit tests for the translation, and a line in the provider table in
  [Proxy](../docs/proxy.md). The proxy does not change.
- **A resource kind**: the enum and spec in `kalgateway-core`, a loader in `kalgateway-runtime`, an arm
  in `kalgateway-admin`'s `validate_spec`, a console page in `console/src/kinds.ts`, a docs section in
  [Resources](../docs/resources.md), and tests at the store, runtime and server level. The store
  needs no migration: every kind lives in one `resources` table with its spec as JSON.
- **A routing strategy**: a variant and a branch, plus a test that the order is what it claims. The
  failover loop, the cooldown and the retry rules are untouched.
- **A guardrail engine**: a spec variant, an HTTP client that maps the engine's answer to one of
  three outcomes — nothing to report, different text, refusal — and the shared error handling that
  makes it fail closed. The guardrail that names it does not change.

## What is deliberately hard to extend?

Some things would break an invariant, and the design resists them on purpose:

- **Reading the database on the request path.** It would make every request depend on the control
  plane's availability.
- **Shared mutable state across requests**, beyond the small per-process maps that already exist.
- **Translating between protocol revisions.** A relay that guesses is worse than a relay that
  refuses.
- **Blocking a request on the control plane** — for example a synchronous "is this key still valid?"
  call.
- **Buffering a stream to apply a policy**, which trades away the first-token latency and
  cancellation the caller asked for.

## Why is it arranged as fifteen crates?

Because the seams are crates. `kalgateway-router`, `kalgateway-limits`, `kalgateway-cache` and
`kalgateway-guard` are small enough to read in one sitting and have no dependency on the proxy; the
proxy depends on their interfaces, not their internals. A change to the cache cannot quietly alter
routing, and a test for the router does not have to build a server. The cost is more manifests and
more names; the benefit is that "where does this live?" has an answer.

Next: back to the [index](README.md), or on to [Integration](../docs/integration.md) and
[Extending](../docs/extending.md).
