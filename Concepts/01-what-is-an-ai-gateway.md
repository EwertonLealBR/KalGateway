# 1. What an AI gateway is

## What is an AI gateway?

A reverse proxy for model traffic. Applications send it the request they would have sent to a model
provider, and it decides where that request really goes, under what policy, and what is written
down about it afterwards. The application keeps one endpoint, one credential and one request shape;
the gateway holds the credentials for every upstream, the rules about who may use what, and the
record of what was used.

## What does it sit between?

Between the callers — applications, agents, developer tools, browsers — and the upstreams: model
providers, Model Context Protocol servers and Agent2Agent agents. A gateway can front all three
kinds, because what it adds is mostly the same for each: a caller key, an access list, a limit, a
record.

## Why not call the providers directly?

Calling them directly is fine for one application and one provider. It stops being fine when the
number of applications, providers and policies grows:

- **Credentials spread.** Every application holds every provider key. Rotating one means touching
  every application; leaking one means the attacker has the provider account.
- **Policy has nowhere to live.** Which application may use which model, how much of it, and what
  may be sent is decided inside each application, so it is only as consistent as the code that
  happens to be there.
- **There is no record.** Cost and usage are whatever the provider's invoice says, and a call made
  by a deprecated service still bills.
- **Upstreams differ.** One speaks the OpenAI shape, another the Anthropic shape, a third is an
  agent with its own protocol. Every application would carry that translation.
- **Failure has no plan.** When a provider rate-limits or goes down, each application improvises.

A gateway answers all five in one place: it holds the upstream credentials, enforces the policy on
every call, records every call that cost anything, presents one shape to clients, and decides what
to do when a target fails.

## What does a gateway do on one call?

1. **Authenticate** the caller.
2. **Resolve** the name the caller asked for into one or more upstream targets.
3. **Apply policy**: access lists, limits, content rules, caching.
4. **Relay** the call to the target and the answer back, without changing the bytes it does not
   need to change.
5. **Record** what happened: tokens, cost, status, latency.

## How is an AI gateway different from an ordinary API gateway?

The mechanics are the same — authenticate, route, limit, observe — but three things are specific to
model traffic and change the design:

- **The answer is a stream.** A chat completion arrives as server-sent events over seconds. A
  gateway that buffers the answer before passing it on adds latency to the first token and loses the
  stream when the client goes away. Relay is the default; buffering is the exception, and it is only
  done when a policy needs to read the whole answer.
- **The unit of cost is the token, not the request.** Two calls that look identical to a request
  counter can differ by a factor of a thousand in price. Limits, records and prices are in tokens.
- **The content matters.** Prompts and answers are text that can carry personal data, secrets or
  instructions the operator does not want forwarded. A gateway is the one place that sees both
  sides of every call.

## What are the two planes, and why do they matter?

The **control plane** writes configuration: who the callers are, what the models are called, what
the policies are. The **request plane** serves calls. Each gateway loads configuration into memory and swaps it atomically on a revision change.
Ordinary inference can keep using the last loaded revision during a store outage. Paid requests
with a budget need a successful reservation. Batch jobs require a durable ownership check.

## What must an AI gateway never do?

- Store a caller key or an upstream secret so that a database dump is enough to use them.
- Buffer a stream it was asked to relay, or hold a client's answer after the client has gone.
- Report tokens or cost the upstream did not report.
- Fail open on a policy the operator asked for. An engine that cannot answer is an error, not a pass.
- Let a caller reach an upstream around the gateway's own key and limits — for example by handing
  back an endpoint that points at the upstream instead of at the gateway.
- Translate between protocol revisions it does not understand. A relay that guesses is worse than a
  relay that refuses.

## What does KalGateway do today?

- **Three listeners.** The proxy on 8000 for clients, the control API on 8001 behind
  `KALGATEWAY_ADMIN_TOKEN`, and metrics on 9100. The control listener does not start without an admin
  token; the metrics listener is unauthenticated and warns when it is bound to anything but
  loopback.
- **Client protocols.** OpenAI and Anthropic APIs, [native provider endpoints](../docs/provider-compatibility.md), MCP and A2A.
- **[Spending budgets](../docs/budgets.md).** Daily, weekly and monthly limits for devices, users, agents and teams.
- **Caller keys.** Sent as a bearer token, hashed with SHA-256, and stored as a hash with a
  twelve-character prefix. The plaintext is returned once.
- **Upstream secrets.** Sealed with AES-256-GCM under `KALGATEWAY_MASTER_KEY` before they reach the
  database. A secret for an MCP server, an A2A agent or a guardrail engine is never stored at all:
  the spec names an environment variable, read when the call is made.
- **An immutable runtime.** Built per revision and swapped atomically; a request in flight keeps the
  runtime it started with.
- **A record per call.** Tokens, cost, status, latency and error, queued off the request path and
  written in batches.
- **Two planes, one store.** A local database file or a remote Turso database, opened the same way,
  with the same migrations and the same revision polling.

## What does KalGateway not do?

- Semantic routing, ensembles, or routing by latency or cost.
- A standalone team directory and multi-tenant roles.
- A read replica of a remote database: the store refuses a replica target.
- Exporting metrics over OTLP. Traces and logs are exported; metrics are scraped.
- OpenAI moderation and general file management.

Next: [Routing and load balancing](02-routing-and-load-balancing.md).
