# MCP and A2A gateways

KalGateway fronts two kinds of upstream besides model providers: Model Context Protocol servers and
Agent2Agent agents. Both are relayed rather than re-implemented: the client sends its message to the
gateway, the gateway checks who is calling and what they may reach, and the message and the answer
travel on unchanged. What the gateway adds is the caller key, the per-key access list, the request
limit, a tool allowlist for MCP and a rewritten agent card for A2A.

Both kinds are resources in the store, described in [Resources](resources.md): `mcp_server` and
`a2a_agent`.

## What is checked on every call

1. **The caller key.** The same bearer token as the model endpoints. No key, or an unknown key:
   `401`.
2. **The name.** An unknown server or agent is `404`; one the key may not reach is `403`.
3. **The request limit.** When the key carries a limit policy, `requests_per_minute` is checked
   per key and per server or agent. A refusal is `429` with `Retry-After` and never reaches the
   upstream. `tokens_per_minute` never refuses a gateway call, because a gateway call reports no
   tokens.
4. **The browser origin, for MCP.** A request that carries an `Origin` header must name an origin
   in the server's `allowed_origins`; an empty list refuses every such request with `403`. A client
   that is not a browser sends no `Origin` and is not affected.

These refusals are the gateway's own and carry its JSON error object, not a JSON-RPC envelope:

```json
{ "error": { "message": "the MCP server search does not exist", "type": "invalid_request_error", "param": null, "code": "not_found" } }
```

## MCP

| Method | Path | Notes |
|---|---|---|
| POST | `/mcp/{server}` | The JSON-RPC message, or a batch a pre-2025-11-25 client sends. |
| GET | `/mcp/{server}` | The standalone stream a legacy session opens. |
| DELETE | `/mcp/{server}` | Session teardown. |

`POST` carries one JSON-RPC request or notification, as the current revision requires, or an array
of them, as older revisions allowed. The body must be JSON; anything else is `400` with the
JSON-RPC parse error `-32700`. A notification is answered with the upstream's `202` and no body.

### What is relayed

Everything else is passed through as it is: the body, the client's headers — including
`MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name`, `Mcp-Param-*`, `Mcp-Session-Id` and
`Last-Event-ID` — and the upstream's status, headers and body. The headers the gateway does not
forward are the ones that describe the hop (`Connection`, `Keep-Alive`, `Transfer-Encoding`,
`Upgrade`, `TE`, `Trailer`, `Proxy-*`), `Host` and `Content-Length`, and the three the gateway
decides on itself: `Authorization` (the caller's key is not the upstream's credential), `Origin`
(the gateway has checked it) and `Cookie`.

A `text/event-stream` answer is relayed chunk by chunk, so events reach the client as the server
produces them, `X-Accel-Buffering: no` is passed on, and a client that goes away closes the
upstream stream, which is how the current revision says a request is cancelled.

### The tool allowlist

When a server names `allowed_tools`, two things happen:

- A `tools/call` for any other tool is refused before it reaches the server, with `200` and the
  JSON-RPC error `-32602`, `Unknown tool: <name>` — the answer a server gives for a tool it does
  not have. A client cannot tell a tool the gateway withholds from a tool the server never had, and
  nothing is retried.
- A `tools/list` answer loses the tools that are not on the list. A JSON answer is filtered in
  place; an event-stream answer is read in full, its `data:` payloads are rewritten frame by frame
  and every other line is kept as it was. A listing is the only answer the gateway reads before the
  client does; it is bounded by the server's `timeout_ms`.

A batch that contains one refused call is refused as a whole.

### Headers that mirror the body

The current revision lets a client mirror the method and the tool name into `Mcp-Method` and
`Mcp-Name` so an intermediary can enforce policy without reading the body. The gateway enforces its
policy on the body, so a header that disagrees with it is refused with `400` and the MCP error
`-32020 HeaderMismatch`. A value wrapped in `=?base64?…?=` is decoded before it is compared, as
the revision requires. A header that is absent is left alone: the gateway does not add the headers
a client of the current revision must send.

### Protocol revisions

The gateway does not translate between revisions. A client that speaks the current stateless
revision reaches a server that speaks it; a client that speaks an older revision — `initialize`,
`Mcp-Session-Id`, a GET stream, a DELETE to end the session — reaches a server that speaks that
one. A modern client pointed at a legacy server, or the reverse, fails at the server, not at the
gateway.

## A2A

| Method | Path | Notes |
|---|---|---|
| POST | `/a2a/{agent}` | The JSON-RPC binding. |
| GET | `/a2a/{agent}/.well-known/agent-card.json` | The agent's card, pointing at the gateway. |

### The card

The gateway reads the agent's card on every request — from `card_url`, or from
`/.well-known/agent-card.json` on the endpoint's own origin — and serves it with the endpoint
rewritten to itself:

- A 1.0 card lists `supportedInterfaces`; each entry with `protocolBinding: JSONRPC` gets the
  gateway's URL, and entries with any other binding are dropped.
- A 0.3 card names one `url`, which becomes the gateway's URL; `additionalInterfaces` keep only
  their JSON-RPC entries, and `preferredTransport` becomes `JSONRPC`.
- `signatures` are dropped. A signature covers the endpoint it names, so a rewritten card cannot
  carry one that still verifies.

An interface the gateway cannot relay would let a client reach the agent around the gateway's key
and limits, which is why only JSON-RPC is kept. A card with no JSON-RPC interface, or one that is
not JSON, is refused with `502`. The answer carries `Cache-Control: no-store`: the card is fetched
per request and never stored.

The gateway builds its own URL from the request: `X-Forwarded-Proto` and `X-Forwarded-Host` when a
proxy in front of the gateway sets them, otherwise `Host` with an `http` scheme. Behind TLS, put
the gateway behind a proxy that sets the forwarded headers. A request that carries neither a usable
`Host` nor `X-Forwarded-Host` is refused with `400 invalid_host`.

### The JSON-RPC binding

The body must be a JSON-RPC object with a `method`; anything else is `400` with `-32700` or
`-32600`. The message is then relayed as it is, with the client's headers — including
`A2A-Version` and `A2A-Extensions` — and the agent's answer streamed back, JSON or
`text/event-stream`. Task ids, context ids and message ids are the agent's and pass through
untouched.

## Credentials for the upstream

Neither kind stores a secret. `auth_token_env` names an environment variable holding the bearer
token the gateway sends upstream in `Authorization`, read when the call is made. A variable that
is not set, or is empty, refuses the call with `502` rather than calling the upstream without a
credential. `headers` in the spec are sent on every call; they cannot set the credential, framing
or MCP headers the gateway owns.

## Access lists

A caller key carries `allowed_mcp_servers` and `allowed_a2a_agents`, each a list of resource names.
An empty or omitted list denies the category. A sole `["*"]` grants all. The same rule applies to `allowed_models` and `allowed_tools`. The gateway checks the caller’s server or agent grant on every call, including the agent card.

## Telemetry

| Surface | Span | Fields |
|---|---|---|
| MCP | `kalgateway.mcp` | `server`, `method`, `caller_id`, `status` |
| A2A | `kalgateway.a2a` | `agent`, `method`, `caller_id`, `status` |
| A2A card | `kalgateway.a2a_card` | `agent`, `caller_id`, `status` |

Calls are counted in `kalgateway_gateway_requests` by `surface` (`mcp`, `a2a` or `a2a_card`), name
and status. A gateway call is not a usage event: it reports no tokens and has no price, so it does
not appear in `/admin/v1/usage` and adds nothing to a key's token window.

## Not in this cut

- Translating between protocol revisions, in either direction.
- The gRPC and HTTP+JSON A2A bindings, and the push-notification webhook.
- Caching a card, or a `tools/list` answer.
- Allowlists for prompts and resources; only tools are filtered.
- Per-tool limits or per-tool metrics.
- Any upstream authentication other than a bearer token from an environment variable.
