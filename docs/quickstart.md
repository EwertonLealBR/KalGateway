# Quickstart

## What you need

- A Rust toolchain. The version is pinned in `rust-toolchain.toml`.
- Node.js 24 and npm, if you want the console.
- An API key for at least one upstream provider.

## Build and run

For a container installation, follow the [single-node guide](edge.md). For a source build,
run these commands from the repository root. Skip the first command for a headless gateway.
Generate credentials once for a new store and save them in a secret manager. Reuse the
same master key on restart. Keep the proxy on a trusted network or bind it to loopback.

```bash
(cd console && npm ci && npm run build)
export KALGATEWAY_MASTER_KEY=$(openssl rand -hex 32)
export KALGATEWAY_ADMIN_TOKEN=$(openssl rand -hex 32)
cargo build --release --locked -p kalgateway-server --bin kalgateway
./target/release/kalgateway --config kalgateway.yaml
```

`kalgateway.yaml` in the repository root is a working example: a local database file and the three
listeners on their default ports. The gateway applies pending store migrations at startup and then
listens on:

| Listener | Default | What it serves |
|---|---|---|
| proxy | `0.0.0.0:8000` | `/v1/...`, `/livez`, `/readyz` |
| control | `127.0.0.1:8001` | `/admin/v1/...` and `/console` |
| metrics | `127.0.0.1:9100` | `/metrics`, `/status/config`, `/status/ready` |

The control listener starts with `KALGATEWAY_ADMIN_TOKEN` or [personal identities](policies.md). Without `KALGATEWAY_MASTER_KEY`
the gateway starts, but provider secrets stay sealed, so no model can be called.

## Create a model and call it

In a second shell, load the same admin token from your secret manager. Replace the
upstream key placeholder with a provider credential. For other providers, see
[provider compatibility](provider-compatibility.md).

```bash
# an upstream credential; the secret is sealed with AES-256-GCM under the master key
curl -X POST localhost:8001/admin/v1/provider-keys \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"openai-main","provider":"openai","api_key":"sk-..."}'

# a client-facing name bound to an upstream model
curl -X POST localhost:8001/admin/v1/resources/model \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"my-model","spec":{"provider_key":"openai-main","upstream_model":"gpt-4o-mini"}}'

# a caller key; the plaintext comes back once and only its hash is stored
curl -X POST localhost:8001/admin/v1/api-keys \
  -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"dev","allowed_models":["my-model"]}'
```

Save the returned caller key now. Replace `ki_...` below with that value after the
configuration reloads, normally within two seconds.

```bash
curl localhost:8000/v1/chat/completions \
  -H "Authorization: Bearer ki_..." -H 'Content-Type: application/json' \
  -d '{"model":"my-model","messages":[{"role":"user","content":"hello"}]}'
```

## See it working

- `curl localhost:9100/status/config` reports the loaded revision, what is in the runtime and any
  configuration warnings.
- `curl "localhost:8001/admin/v1/usage?limit=20" -H "Authorization: Bearer $KALGATEWAY_ADMIN_TOKEN"`
  lists the calls that were made.
- The console at `http://127.0.0.1:8001/console` shows the same data in a browser. It has to be built
  into the binary first; see [Console](console.md).

## Next

- [Configuration](configuration.md) for every setting and environment variable.
- [Resources](resources.md) for what a model, route, guardrail or cache policy may contain.
- [Proxy](proxy.md) for what happens to a request between the client and the upstream.
