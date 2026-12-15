# Self-hosting on one edge node

Use [compose.edge.yml](../compose.edge.yml) for a single gateway with its own database.
It runs without an external database, collector or model download. For a shared store and
two gateway processes behind TLS, use the [multi-node deployment](deployment-tests.md).

## First start

From the repository root, create credentials once in a private shell. The exclusive write
protects an existing file from being overwritten. Save the master key separately from the
database. Losing it means re-entering every provider credential.

```sh
(
  set -euC
  umask 077
  master=$(openssl rand -hex 32)
  admin=$(openssl rand -hex 32)
  printf 'KALGATEWAY_MASTER_KEY=%s\nKALGATEWAY_ADMIN_TOKEN=%s\n' "$master" "$admin" > .env.edge
)
```

Use the same file on subsequent starts. Exported shell variables override Compose env files,
so clear any old credentials from earlier experiments first.

```sh
unset KALGATEWAY_MASTER_KEY KALGATEWAY_ADMIN_TOKEN
docker compose --env-file .env.edge -f compose.edge.yml up -d --build --wait
curl -fsS http://127.0.0.1:8000/readyz
```

Open [the console](http://127.0.0.1:8001/console/) and use the admin token from
`.env.edge`. Both credentials are visible to Docker administrators. Restrict Docker access.
The container runs as UID 10001 with a read-only root filesystem, dropped capabilities, a
16 MiB temporary filesystem, a persistent data volume and rotating logs.

For a small machine, build on another host of the same architecture with
`docker build -t kalgateway:edge .`. Transfer the image using `docker save` and
`docker load`, copy the Compose file and `deploy/edge.yaml` with their relative paths
intact, then use `--no-build` in place of `--build`. Create the keys on the deployment host.

## Monitor the node

[Enable Scope or Watch](scope-and-watch.md#enable-local-monitoring) with a custom
`KALGATEWAY_EDGE_CONFIG` file. The default edge profile leaves both off. Watch can
evaluate local rules with no network access or model key. For disconnected operation,
omit its optional explanation endpoint.

## Connect a local model

1. Under **Provider keys**, create an OpenAI-compatible provider named `local`. For a model
   server on the host, use a URL such as `http://host.docker.internal:11434/v1`. The server must
   accept traffic from the Docker bridge. Inside a container, `127.0.0.1` points back to the
   container. Restrict the model port to the gateway. Use a real upstream key when required.
   For a server that ignores bearer authentication, use a non-secret placeholder such as `local`.
2. Under **Models**, add `device-chat` with the spec below. Replace the model ID with one
   already installed on the model server.

   ```json
   {"provider_key":"local","upstream_model":"your-installed-model-id"}
   ```

3. Under **Limits**, choose a request and token policy suitable for one device. Under
   **Caller keys**, create a separate key per device, select `device-chat` and the policy,
   and save the returned key once. Empty lists deny access. [Named grants](policies.md) are preferred.
   On a dedicated device gateway, leave unused MCP and A2A services unconfigured.
4. After the next configuration poll, test with the device's caller key in `DEVICE_KEY`.

```sh
curl -fsS http://127.0.0.1:8000/v1/chat/completions \
  -H "Authorization: Bearer $DEVICE_KEY" -H 'Content-Type: application/json' \
  -d '{"model":"device-chat","messages":[{"role":"user","content":"Reply with OK"}]}'
```

For disconnected operation, keep the database, inference server, model weights and any required
guardrail plugins reachable on the local network. Test with the WAN unplugged, including a cold
restart. A priority route with a cloud backup can send the same prompt off-site. Enable one only
when the data policy permits that transfer. There is no durable queue for failed model calls.

## Network and resource limits

All published ports default to host loopback. Prefer a TLS reverse proxy or a private VPN
for devices. To bind only the proxy to a specific private IPv4 address, set
`KALGATEWAY_PROXY_BIND` in `.env.edge`. Plain HTTP exposes bearer keys on an untrusted link.
Keep control and metrics on loopback and use an SSH tunnel for administration. Containers
on this Compose network can reach all three listeners. Keep unrelated workloads off it.

[The edge configuration](../deploy/edge.yaml) selects the [edge profile](configuration.md#concurrency-and-connection-pools).
It uses up to two runtime workers and keeps at most eight idle connections per host for
30 seconds. It starts with eight concurrent requests,
a 1 MiB request limit, a 4 MiB buffered answer limit and a 60-second upstream read timeout. A 256 MiB container limit
is a starting point. Change it through `KALGATEWAY_MEMORY`. Tune the YAML and recreate
the container after changes. Slow first tokens may need a longer timeout.

- Retry a busy `503` or a policy `429` with the indicated delay plus jitter. Reduce a `413`
  payload before retrying. Avoid automatically replaying calls with side effects.
- If devices reconnect together, measure [connection setup and queueing](../Concepts/13-benchmarks.md#which-test-models-a-reconnect-storm)
  separately. Start with a short [provider queue](configuration.md#protect-a-slow-upstream)
  only if the local model can catch up before callers time out. Each waiting call
  holds a request body and one of the eight gateway slots.
- Set client upload and idle deadlines at the reverse proxy. An incomplete upload or a
  long-lived stream can occupy a slot. Readiness remains available when all slots are in use.
- Buffered upstream responses, JSON expansion and cached answers can use substantially more
  memory than request bytes. Set conservative response and cache policies and monitor the
  container under real payloads. A hard memory limit can terminate the process.
- Check **Overview** for overloads, configuration warnings and dropped usage. Usage flushes
  after 100 events or five seconds. Abrupt power loss can lose memory-only events. Set [a journal and retention](policies.md#usage-delivery-and-retention) to persist usage and bound history. Monitor disk
  space separately because usage history grows independently of Docker log rotation.

## Backup and verification

Stop the gateway for a consistent copy of the whole data directory, including any SQLite
sidecar files. Keep the backup private, encrypted and off the node. Preserve the original
master key separately.

```sh
umask 077
backup=$(mktemp -d)
docker compose --env-file .env.edge -f compose.edge.yml stop gateway
docker compose --env-file .env.edge -f compose.edge.yml cp gateway:/var/lib/kalgateway/. "$backup/"
docker compose --env-file .env.edge -f compose.edge.yml start gateway
printf 'Backup directory %s\n' "$backup"
```

Keep the named volume when upgrading. `down --volumes` deletes the local database.
Test restores in an isolated project with an empty volume and the original master key.
Make the restored files writable by UID 10001 before starting the gateway.

Run `python3 scripts/edge-smoke.py --image kalgateway:edge` against a built image to test
a separate, disposable Compose project. It checks the console, authentication, body limit,
local inference relay, shutdown flush, credential persistence, named control identities, the usage journal and persistent rate checks across recreation.
See [benchmark validation](../benchmarks_results.md#scope-and-watch-on-one-cpu) for the constrained container run.
