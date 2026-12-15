# 11. A2A gateways

## What is A2A?

Agent2Agent: a protocol for one agent to ask another agent to do something. The calling side sends
JSON-RPC — `SendMessage`, or `SendStreamingMessage` for a stream of updates — and the agent answers
with a task, its status and its artefacts. Task ids, context ids and message ids belong to the agent
and mean something to it.

## What is an agent card?

The agent's description of itself: its name, its version, its capabilities, its skills, and — the
part that matters to a gateway — the interfaces where it can be reached. A client reads the card to
learn what an agent can do and where to call it.

## Why does a gateway rewrite the card?

Because a card that points at the agent points the client **around** the gateway. The client would
then talk to the agent directly, with no caller key, no access list and no limit. So the gateway
serves the card with its own endpoint in place of the agent's:

- A **1.0 card** lists `supportedInterfaces`; each entry with `protocolBinding: JSONRPC` gets the
  gateway's URL, and entries with any other binding are dropped.
- A **0.3 card** names one `url`, which becomes the gateway's URL; `additionalInterfaces` keep only
  their JSON-RPC entries, and `preferredTransport` becomes `JSONRPC`.
- `signatures` are dropped. A signature covers the endpoint it names, so a rewritten card cannot
  carry one that still verifies.

An interface the gateway cannot relay would let a client reach the agent around the gateway's key
and limits, which is why only JSON-RPC is kept. A card with no JSON-RPC interface, or one that is
not JSON, is refused with `502`. The answer carries `Cache-Control: no-store`: the card is fetched
per request and never stored.

The gateway builds its own URL from the request — `X-Forwarded-Proto` and `X-Forwarded-Host` when a
proxy in front sets them, otherwise `Host` with an `http` scheme. Behind TLS, put the gateway behind
a proxy that sets the forwarded headers.

## What is checked on a call?

The same four checks as the MCP gateway: the caller key (`401`), the name (`404` unknown, `403` not
allowed), the request limit per key and per agent (`429` with `Retry-After`, before anything reaches
the agent), and the access list — which is checked on the card as well, because the card is a route
like any other.

## What is relayed?

The body must be a JSON-RPC object with a `method`; anything else is `400` with `-32700` or
`-32600`. After that the message is relayed as it is, with the client's headers — including
`A2A-Version` and `A2A-Extensions` — and the agent's answer streamed back, JSON or
`text/event-stream`. Task ids, context ids and message ids pass through untouched.

## How does the gateway authenticate to the agent?

As with MCP: `auth_token_env` names an environment variable holding a bearer token, read when the
call is made, never stored. A variable that is not set refuses the call with `502`. `headers` in the
spec are sent on every call, including the card request, and cannot set the headers the gateway
owns.

## What is recorded?

`kalgateway.a2a` and `kalgateway.a2a_card` spans, and `kalgateway_gateway_requests` by surface
(`a2a` or `a2a_card`), name and status. An A2A call is not a usage event: it reports no tokens and
has no price.

## What is not implemented?

- The gRPC and HTTP+JSON bindings, and the push-notification webhook.
- Translating between card versions.
- Caching a card.
- Per-skill limits or per-skill metrics.
- Any upstream authentication other than a bearer token from an environment variable.

Next: [Why Rust](12-why-rust.md).
