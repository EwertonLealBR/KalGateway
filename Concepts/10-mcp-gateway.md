# 10. MCP gateways

## What is MCP?

The Model Context Protocol: a way for a model application to talk to servers that expose tools,
prompts and resources. The application — the client — sends JSON-RPC messages such as `tools/list`
and `tools/call`; the server answers, sometimes with a stream of events. It is how a model gets to
do things rather than only say things.

## Why put a gateway in front of an MCP server?

For the same reason a gateway sits in front of a model: the server has no idea who is calling it.
Without a gateway, every client that can reach the server can call every tool it exposes, with no
caller identity, no limit, no record and no way to say "this client may search but not delete".

A gateway adds:

- **A caller key**, the same bearer token the model endpoints use.
- **An access list** per key: which servers it may reach at all.
- **A tool allowlist** per server: which tools may be listed and called.
- **An origin check** for browser clients.
- **A request limit** per key and per server.
- **A record**: a span and a counter per call.

## Relay or translate?

KalGateway relays. The client's message, its headers and the server's answer travel through unchanged,
so the protocol revision the client speaks is the revision the server sees. A client that speaks the
current stateless revision reaches a server that speaks it; a client that speaks an older revision —
`initialize`, `Mcp-Session-Id`, a `GET` stream, a `DELETE` to end the session — reaches a server that
speaks that one. The gateway does not convert between them, because a conversion it guesses at is
worse than a refusal.

## What is checked on every call?

1. **The caller key.** No key or an unknown key: `401`.
2. **The name.** An unknown server is `404`; one the key may not reach is `403`.
3. **The request limit**, per key and per server, when the key carries a limit policy. `429` with
   `Retry-After`, and nothing reaches the server. `tokens_per_minute` never refuses a gateway call,
   because a gateway call reports no tokens.
4. **The browser origin.** A request that carries an `Origin` header must name an origin in the
   server's `allowed_origins`; an empty list refuses every such request. A client that is not a
   browser sends no `Origin` and is not affected.

These refusals are the gateway's own and carry its JSON error object, not a JSON-RPC envelope.

## How does the tool allowlist behave?

When a server names `allowed_tools`:

- A `tools/call` for any other tool is refused **before it reaches the server**, with `200` and the
  JSON-RPC error `-32602`, `Unknown tool: <name>` — the answer a server gives for a tool it does not
  have. A client cannot tell a tool the gateway withholds from a tool the server never had, and
  nothing is retried.
- A `tools/list` answer loses the tools that are not on the list. A JSON answer is filtered in
  place; an event-stream answer is read in full, its `data:` payloads are rewritten frame by frame,
  and every other line is kept as it was. A listing is the only answer the gateway reads before the
  client does, and it is bounded by the server's `timeout_ms`.
- A batch that contains one refused call is refused as a whole.

## What about the headers that mirror the body?

The current revision lets a client mirror the method and the tool name into `Mcp-Method` and
`Mcp-Name` so an intermediary can enforce policy without reading the body. KalGateway enforces its
policy on the body, so a header that disagrees with it is refused with `400` and the MCP error
`-32020 HeaderMismatch`; a value wrapped in `=?base64?…?=` is decoded before it is compared. A
header that is absent is left alone.

## What is relayed, and what is not?

Relayed: the body, the client's headers — `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name`,
`Mcp-Param-*`, `Mcp-Session-Id`, `Last-Event-ID` — and the upstream's status, headers and body. A
`text/event-stream` answer is relayed chunk by chunk, `X-Accel-Buffering: no` is passed on, and a
client that goes away closes the upstream stream, which is how the current revision cancels a
request.

Not forwarded: the headers that describe the hop, `Host` and `Content-Length`, and the three the
gateway decides on itself — `Authorization` (the caller's key is not the upstream's credential),
`Origin` (the gateway has checked it) and `Cookie`.

## How does the gateway authenticate to the server?

With its own credential, never the caller's. `auth_token_env` names an environment variable holding
a bearer token, read when the call is made; nothing secret is stored. A variable that is not set, or
is empty, refuses the call with `502` rather than calling the server without a credential.

## What is not implemented?

- Translating between protocol revisions, in either direction.
- Caching a `tools/list` answer.
- Allowlists for prompts and resources; only tools are filtered.
- Per-tool limits or per-tool metrics.
- Any upstream authentication other than a bearer token from an environment variable.

Next: [A2A gateways](11-a2a-gateway.md).
