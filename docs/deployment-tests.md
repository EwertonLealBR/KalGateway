# Deployment tests

Run `python3 scripts/start-smoke.py` to test the [website launcher](../scripts/start.sh)
in an empty directory with temporary credentials and ports. It builds from public
GitHub, checks console authentication and restart behavior, then verifies that a
missing master key prevents reuse of an existing volume. It removes its test resources.

Use the same gateway image for the three checks below. They use disposable credentials and
local provider fixtures. No paid provider calls are required.

| Test | Coverage |
|---|---|
| `scripts/docker-smoke.py` | Chat, caller authentication, model rewriting, usage, MCP tool permissions and A2A streaming |
| `scripts/edge-smoke.py` | [Single-node deployment](edge.md#backup-and-verification), persistence through container replacement, journal, limits, Scope and Watch |
| `scripts/deploy-tests.py` | Acceptance on a file database and a [two-gateway deployment](#what-the-topology-part-asserts) behind TLS with a shared libSQL primary |

Run `bash scripts/check.sh --docker` locally to build the checkout and run the
launcher, container and edge smoke tests against that image. The full deployment test requires the actual
gateway, libSQL and Caddy images. The `upstream` service in the Compose test
profile acts as the model provider, MCP server and A2A agent.

## Running it

```bash
docker build -t kalgateway:smoke .                              # the gateway image
docker pull ghcr.io/tursodatabase/libsql-server:latest       # the database
docker pull caddy:2-alpine                                    # the TLS proxy
python3 scripts/docker-smoke.py --image kalgateway:smoke
python3 scripts/edge-smoke.py --image kalgateway:smoke
python3 scripts/deploy-tests.py --image kalgateway:smoke
```

| Deployment test flag | Effect |
|---|---|
| `--image NAME` | The gateway image to test; `kalgateway:smoke` by default. |
| `--pull` | Pull the images that are missing instead of failing. |
| `--keep` | Leave the topology running after the run. |

The deployment test needs ports 18000 to 18003, 18080, 18200, 18201, 18443, 19100, 19101 and 19200 free, and it
refuses to overwrite existing acceptance containers or volumes. Each test uses a separate Compose
project so teardown leaves a stopped deployment and its database intact. With `--keep`, use the
project-specific cleanup command printed by the driver.

Exit status 0 means every check passed. The credentials in the driver are throwaway values for a
local run, not secrets.

## What the acceptance part asserts

| Area | What is checked |
|---|---|
| The image | It runs as uid 10001, and `kalgateway --version` answers. |
| The listeners | The proxy answers `/livez`, `/readyz` and `/`; the metrics listener answers `/metrics`, `/status/ready` and `/status/config`, and the status document reports a ready gateway, a healthy store and schema version 6. |
| No control credentials | The control listener does not start, and the gateway logs that the control API is disabled. |
| No master key | A provider-key write answers `503 master_key_missing`, and the gateway logs that the secrets stay sealed. |
| The control API | `/livez` answers without a token; a call with no token and with a wrong token is refused with 401; the admin token is accepted. |
| A call | A model call to an upstream nothing listens on answers 502 and is recorded as a usage event with status `error`. |
| The body limit | A body over 16 MiB is refused with 413. |
| Shutdown | `SIGTERM` exits with code 0, the container was not OOM-killed, and the log carries `shutdown signal received` and `kalgateway stopped`. |
| Persistence | After the container is replaced on the same volume, the caller key still authenticates, the usage event is still listed and the schema version is still 6. |
| `migrate` | It exits 0 twice on a database already at schema 6, and leaves the schema and the rows alone. |
| The usage queue | With `usage.flush_interval_ms` set to ten minutes, an event is still queued when the gateway stops — `usage.written` is 0 and the store does not have it yet — and it is in the database once the gateway has stopped. |
| A wrong bootstrap file | An unknown key, a malformed OTLP endpoint and a remote store without a token each stop the process with exit code 1 and a message that says why. |
| An upgrade | A database built at schema 2 from `migrations/0001_init.sql` and `migrations/0002_usage_and_limits.sql` is migrated to 6. A caller key, a limit policy and a usage event written at schema 2 are still there and still usable, and the tables migration 3 adds accept writes. Unrestricted legacy grants become explicit wildcards. |

## What the topology part asserts

| Area | What is checked |
|---|---|
| The stack | `db`, `gateway-a` and `gateway-b` report healthy, the TLS proxy is running, the stand-in upstream answers, and both gateways report a healthy store on schema version 6. |
| One database, two gateways | A caller key created through gateway A authenticates on gateway B. A model created on A is listed on B within the poll interval. Usage written by A is readable through B's control API. B serves the MCP surface with A's key. A limited call on A exhausts the same request or token window on B. After A reserves six USD micros and settles five, B sees the spend and refuses another six-micro reservation. A key revoked on A stops working on both. |
| The TLS proxy | An HTTPS call verified against Caddy's own root certificate answers, and a client that does not trust it is refused. A chat completion and an A2A event stream come back over HTTPS. The agent card names `https://localhost:18443/a2a/support`. The control API, the metrics listener and the status document answer 404 through the proxy. Plain HTTP to the TLS port is not served. Calls are spread over both gateways. |

## The compose file as a deployment

`docker-compose.yml` is the topology the tests drive, and it runs on its own:

```bash
export KALGATEWAY_MASTER_KEY=$(openssl rand -hex 32)
export KALGATEWAY_ADMIN_TOKEN=$(openssl rand -hex 32)
docker compose up -d
```

| Service | Image | What it does |
|---|---|---|
| `db` | `ghcr.io/tursodatabase/libsql-server:latest` | The database every gateway shares. |
| `gateway-a`, `gateway-b` | `${KALGATEWAY_IMAGE:-kalgateway:smoke}` | Two gateways on that database, reading `deploy/gateway.yaml`. |
| `tls` | `caddy:2-alpine` | Terminates TLS in front of both gateways and routes only the proxy listener. |
| `upstream` | `python:3.13-slim` | The tests' stand-in provider, MCP server and A2A agent. It is in the `test` profile, so `docker compose up` does not start it. |

Both gateways take the same `KALGATEWAY_MASTER_KEY`: a secret sealed by one is opened by the next.
`gateway-b` waits for `gateway-a` to be healthy, so one gateway brings the schema up to date and
the second finds nothing to do instead of racing it. `deploy/Caddyfile` uses `tls internal`, which
issues a certificate from a certificate authority Caddy keeps in the `caddy-data` volume, so the
deployment needs no public DNS.

The published ports are loopback-only and are there for operating the stack from this machine. On a
real network, publish the proxy port and leave the control and metrics listeners inside the compose
network; replace `tls internal` with a real certificate; and give the database an auth token in
`deploy/gateway.yaml` instead of the placeholder the unauthenticated local server ignores.

## Related pages

- [Operations](operations.md) — startup, hot reload, the store, several gateways, shutdown
- [Integration](integration.md) — deploying the gateway and putting a proxy in front of it
- [Configuration](configuration.md) — the bootstrap file and the environment variables
