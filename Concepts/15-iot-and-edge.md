# 15. KalGateway at the edge

The [single-node guide](../docs/edge.md) covers installation, device access, local
model servers and backup. The [validation report](../benchmarks_results.md#scope-and-watch-on-one-cpu) includes
a container run with one CPU and a 256 MiB memory limit.

## What does an edge deployment look like?

A box near the data — a plant gateway, a vehicle, a store, a base station — running KalGateway and
serving the devices next to it. The devices call the box with a caller key; the box holds the
upstream credentials, applies policy, records what was used, and talks to the model providers
over whatever link it has. The control API and the console stay on the box or on a management
network: a device needs the proxy port and nothing else.

That is the same gateway as anywhere else, with two things making it edge-shaped: the box is
small and may be hard to reach, and the link to the provider is metered, intermittent or both.

## Why not let the device call the provider directly?

One device and one provider is fine. A fleet is not, and the reasons are the ones in
[What an AI gateway is](01-what-is-an-ai-gateway.md), sharpened by the number of devices:

- **The provider key would be on every device.** A device is the part of the system most likely
  to be stolen, sold on, or left in a drawer. One leaked key is the whole provider account.
- **Rotation would mean touching every device.** With a gateway, a caller key is revoked through
  the control API and stops working at the next reload.
- **Policy would live in firmware.** Which device may use which model, how much of it, and what
  may be sent would be decided by whatever code shipped on each device, on whatever release
  cycle that device has.
- **Nothing would be recorded centrally.** Cost would be whatever the invoice says, and a device
  running an old build would keep billing.
- **Failure would have no plan.** A device that gets a 429 has nowhere to go; a routing model
  has another target.

## What does a device get?

- **One endpoint and one credential.** A caller key, sent as a bearer token, with an access list
  naming the models, MCP servers and A2A agents it may reach, and optionally a limit policy.
- **One request shape.** The OpenAI endpoints and the Anthropic Messages endpoint, plus
  `/mcp/{server}` and `/a2a/{agent}` for the two gateway kinds. A device that speaks one of them
  does not learn a second.
- **No upstream secret, ever.** The device holds a key that KalGateway recognises; the provider
  account stays on the box.
- **A refusal it can act on.** `429` with `Retry-After` for a limit, `403` for a guardrail, `502`
  for an upstream that could not be reached — each one a decision the gateway made, not a
  timeout the device has to guess about.

## What does it cost to run there?

- **One binary, no runtime, no services alongside it.** The image is a `debian:bookworm-slim` with
  that binary and a CA bundle: 155 MB, of which the binary is about 12 MB. There is no language
  runtime to install, no garbage collector to tune and no sidecar to keep alive.
- **No database server.** `store.url` can be a local file, and it goes through the same
  migrations, revisions and tables as a remote database.
- **A bootstrap file that says almost nothing.** It holds the store and the three listener
  addresses. Every model, key and policy lives in the store, so the configuration that matters is
  managed centrally and the file on the box rarely changes.
- **Memory safety on untrusted input.** The proxy parses JSON, headers and URLs from devices on
  every request; the workspace contains no `unsafe` code.

What is not measured: KalGateway has not been run on constrained hardware in this repository, so
there is no memory or CPU figure for an embedded target. The sizes above are the image and the
binary, and the process is a server with three listeners.

## What happens when the link is bad?

Four decisions in the design keep a poor link from becoming an outage:

1. **Configuration stays in memory.** Ordinary inference keeps using the previous revision during
   a store outage. Budgeted calls and persistent rate checks require the primary. Use a local store for a
   disconnected gateway with an independent spending cap.
2. **The default usage writer batches in memory.** A [local journal](../docs/policies.md) adds disk syncs and outage recovery. Events are queued and written in batches; a full
   queue drops events and counts them rather than slowing a request. Losing a usage record on a
   bad link costs money you cannot see; blocking a call costs the thing the device is for.
3. **Telemetry export never blocks a request either.** Traces and logs go out in batches, so a
   collector that is down is not a reason to fail a call.
4. **A failing target is routed around.** A target that answers 408, 429 or 5xx, or fails at the
   transport level, is put in cooldown and the next target is tried. A 4xx the upstream rejects is
   passed straight back, because retrying it would only spend the link twice.

The cache is the other half of a metered link: a call is cached under the caller, the endpoint,
the model and the request body, so a device that asks the same question twice costs the upstream
nothing the second time. A hit is not a usage event and carries `x-kalgateway-cache: hit`.

For WAN outages, run a separate OpenAI-compatible inference server on the LAN and use
a file store. If every configured provider is unreachable and the cache misses, the call
fails with `502`. KalGateway does not bundle model weights or run inference.

## What if the box is stolen?

- **Caller keys are hashes.** SHA-256, with a twelve-character prefix; the plaintext is returned
  once, at creation.
- **Provider secrets are sealed.** AES-256-GCM under `KALGATEWAY_MASTER_KEY`, which is an
  environment variable and appears in no table and in no configuration file. The database file
  alone does not yield an upstream credential.
- **MCP, A2A and guardrail-engine tokens are never stored at all.** A spec names an environment
  variable; the value is read when the call is made.
- **A device holds a caller key, not the account.** Revoking it is one control-API call.

The argument is about the database and about the devices. A running process still has the master
key in its environment, so a box that is taken while it runs is a different problem from a disk
that is taken afterwards.

## How does a fleet work?

Several gateways can share one remote Turso database. Each polls the revision — two seconds by
default — and rebuilds its own runtime, so a change written through any control API is live on
all of them within the poll interval, and a caller key created on one authenticates on the next.

Persistent minute limits can use the shared primary. Local state includes routing weights, cooldowns
and the cache. Gateways sharing a primary also share spending totals for named budgets. Usage events all land in the same table. A local file store is for one gateway; sharing
a file between processes is not a deployment the gateway supports, and a read replica of a remote
database is refused.

## What does KalGateway not do at the edge?

- **No local inference, no offline mode.** It fronts providers, MCP servers and A2A agents; it
  does not run a model.
- **No offline credit or per-tenant roles.** A device needs a reachable ledger to spend
  against a [shared team budget](../docs/budgets.md).
- **No semantic routing.** [Routing](02-routing-and-load-balancing.md) can use health, latency, cost or active load.
- **No metrics over OTLP.** Traces and logs are exported; metrics are scraped from the metrics
  listener, which is unauthenticated and belongs on loopback or a private network.
- **Output checks require buffering.** A model with output rules or plugins refuses streams.
- **No client library.** Devices speak HTTP to the proxy; there is no SDK in this repository.
- **Capacity limits.** The [proxy settings](../docs/configuration.md#proxy-capacity) let
  operators lower the 16 MiB body default, cap simultaneous requests and set a read timeout.
  A busy gateway sends `503` with `Retry-After`. The upstream connect timeout is ten seconds.

## Is any of this measured?

The [Criterion runs](13-benchmarks.md) exercise individual request paths.
[Container validation](../benchmarks_results.md#scope-and-watch-on-one-cpu) covers sequential and concurrent
requests with a synthetic upstream. Neither measures a production device, a real model,
or a deployment over a metered link.

Next, explore [practical use cases](16-use-cases.md).
