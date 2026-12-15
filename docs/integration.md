# Connect applications and tools

Start with a [running gateway and caller key](quickstart.md). Check the
[provider matrix](provider-compatibility.md) for supported endpoints and credentials.
The examples use the model alias from the quickstart.

## Client applications

**Base URL** `http://<gateway>:8000`, or `https://<your-proxy>/` if you terminate TLS in front.
**Credential** a caller key, sent as `Authorization: Bearer ki_…`. On `/v1/messages` the key may
also be sent in `x-api-key`, which wins when both are present.
**Model name** whatever you called the model or routing model. `GET /v1/models` lists the names the
key may use.

### An OpenAI client

Point the SDK at the gateway's `/v1` and give it a caller key:

~~~python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8000/v1", api_key="ki_...")
answer = client.chat.completions.create(
    model="my-model",
    messages=[{"role": "user", "content": "hello"}],
)
~~~

### An Anthropic client

`/v1/messages` serves the Anthropic Messages shape. Set the base URL to the gateway's root and the
key as the API key; the request is turned into an OpenAI chat request internally and the answer is
turned back, so the client never sees the difference:

~~~python
from anthropic import Anthropic

client = Anthropic(base_url="http://127.0.0.1:8000", api_key="ki_...")
message = client.messages.create(
    model="my-model",
    max_tokens=1024,
    messages=[{"role": "user", "content": "hello"}],
)
~~~

### Streaming

Ask for `"stream": true` and read the events as they arrive. The gateway relays them chunk by chunk;
it does not buffer. Closing the connection closes the upstream stream, which is how a client cancels.
A model with output rules or plugins refuses streams. Set `stream` to false.

### Retries and deadlines

Set a client deadline for the entire operation. A gateway read timeout only limits
inactivity. For rate or capacity refusals, honor `Retry-After` and add jitter.
A spending refusal needs a new allowance or a period reset. Avoid replaying calls
with side effects. See the [proxy error reference](proxy.md) for other failures.

## An MCP server

Declare the server, give the gateway its credential through the environment, and point the client at
the gateway:

~~~bash
curl -X POST localhost:8001/admin/v1/resources/mcp_server \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"search","spec":{"url":"https://mcp.example.com/mcp","auth_token_env":"SEARCH_MCP_TOKEN","allowed_tools":["search"],"allowed_origins":["https://app.example"],"timeout_ms":30000}}'
~~~

- `auth_token_env` names an environment variable **in the gateway process**, read when the call is
  made. Nothing secret is stored. A variable that is not set refuses the call with `502` rather than
  calling the server without a credential.
- `allowed_tools` defaults to no tools. Use `["*"]` to allow all. A disallowed `tools/call` is
  refused before it reaches the server — with `200` and the JSON-RPC error `-32602`, the answer a
  server gives for a tool it does not have — and `tools/list` loses the tools that are not allowed.
- `allowed_origins` empty refuses every request that carries an `Origin` header, which is the right
  default for a server only non-browser clients should reach.

The client posts to `http://<gateway>:8000/mcp/search` with the caller key; `GET` and `DELETE` on the
same path are relayed for the sessions older clients open. The protocol revision travels through
unchanged in both directions. A refusal by the gateway itself (`401`, `403`, `404`, `429`, `502`)
comes as the gateway's JSON error object; a refusal inside a relayed message comes as a JSON-RPC
error, so nothing retries. [MCP and A2A gateways](gateways.md) has the details.

## An A2A agent

~~~bash
curl -X POST localhost:8001/admin/v1/resources/a2a_agent \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"support","spec":{"url":"https://agent.example.com/rpc","auth_token_env":"SUPPORT_AGENT_TOKEN"}}'
~~~

- The client posts JSON-RPC to `/a2a/support` and reads the card at
  `/a2a/support/.well-known/agent-card.json`. The card is fetched per request and served with the
  gateway's own endpoint in place of the agent's; only JSON-RPC interfaces are kept and `signatures`
  are dropped.
- The card needs a usable `Host` or `X-Forwarded-Host` header to name the gateway; a request with
  neither is refused with `400 invalid_host`. Behind TLS, terminate in a proxy that sets
  `X-Forwarded-Proto` and `X-Forwarded-Host`.
- The gRPC and HTTP+JSON bindings are not relayed. An agent that only offers them cannot be fronted.

## Connect the deployment

Use the [single-node deployment](edge.md) or [shared-store deployment](deployment-tests.md).
Terminate TLS at the reverse proxy. Set trusted forwarded headers when serving A2A
cards. Keep control and metrics on a private network.

- [Configure a guardrail engine](plugins.md) and decide how to handle an unavailable engine.
- [Configure metrics and OTLP](observability.md) and check for lost usage events.
- [Set readiness probes and plan backups](operations.md) before routing traffic.

## Deployment checklist

- [ ] The master key and control credentials come from the environment or a secret store
- [ ] The control and metrics listeners are not on the public network
- [ ] A provider key exists for each upstream, and each model names one
- [ ] Each caller key names the models, MCP servers and A2A agents it may reach, and a limit policy
- [ ] Every `auth_token_env` variable is set **in the gateway process**
- [ ] A browser-facing MCP server has its `allowed_origins` filled in
- [ ] An agent behind TLS sits behind a proxy that sets the forwarded headers
- [ ] `/readyz` is wired to the orchestrator's readiness probe
- [ ] Prometheus scrapes `/metrics` and an OTLP endpoint is configured if you want traces
- [ ] You have run `python3 scripts/docker-smoke.py` against the image you are about to deploy
