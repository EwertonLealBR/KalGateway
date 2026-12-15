#!/usr/bin/env python3
"""Prove the KalGateway deployment: the image on its own, and the compose topology.

Two parts, in one run:

  acceptance  One gateway on a local database file, in containers started for
              the test: the unprivileged user, the three listeners, what
              happens without an admin token or a master key, a broken
              bootstrap file, an oversized body, a restart on the same volume,
              `migrate`, the usage flush on SIGTERM and an upgrade from an
              older schema.

  topology    docker-compose.yml as it ships: one libSQL database, two gateways
              and a TLS proxy. A key written through one gateway works on the
              other, a change is live on both within the poll interval, usage
              written by one is readable through the other, a revocation
              reaches both, and the proxy serves the gateway over HTTPS
              without exposing the control or metrics listeners.

The dependencies are real images and nothing is skipped: without the gateway
image, the libSQL server image and the Caddy image the run fails. The stand-in
upstream in the compose file's `test` profile plays the model provider, the
MCP server and the A2A agent; it stands in for nothing else.

    python3 scripts/deploy-tests.py [--image kalgateway:smoke] [--pull] [--keep]

Exit status 0 means every check passed. Standard library only.
"""

import argparse
import json
import os
import secrets
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
COMPOSE_FILE = os.path.join(REPO, "docker-compose.yml")
# Teardown must never target a stopped self-hosted stack or its volumes.
PROJECT = "kalgateway-check-" + secrets.token_hex(6)

DB_IMAGE = "ghcr.io/tursodatabase/libsql-server:latest"
TLS_IMAGE = "caddy:2-alpine"
UPSTREAM_IMAGE = "python:3.13-slim"

# The topology, as docker-compose.yml publishes it.
A_PROXY = "http://127.0.0.1:18000"
A_CONTROL = "http://127.0.0.1:18001"
A_METRICS = "http://127.0.0.1:19100"
B_PROXY = "http://127.0.0.1:18002"
B_CONTROL = "http://127.0.0.1:18003"
B_METRICS = "http://127.0.0.1:19101"
TLS = "https://localhost:18443"
TLS_PORT = 18443
UPSTREAM = "http://127.0.0.1:18080"

# The acceptance containers, one at a time on the same ports.
ACCEPT_PROXY = "http://127.0.0.1:18200"
ACCEPT_CONTROL = "http://127.0.0.1:18201"
ACCEPT_METRICS = "http://127.0.0.1:19200"
ACCEPT_PORTS = ["18200:8000", "18201:8001", "19200:9100"]

HOST_PORTS = [
    18000, 18001, 19100,
    18002, 18003, 19101,
    TLS_PORT, 18080,
    18200, 18201, 19200,
]

# Test credentials. Throwaway values for a local run, not secrets.
MASTER_KEY = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
ADMIN_TOKEN = "deploy-admin-token"
OLD_KEY = "kalgateway-schema-2-key"

# An upstream nothing listens on, so a model call fails and is still recorded.
DEAD_UPSTREAM = "http://127.0.0.1:9/v1"

ACCEPT_CONTAINERS = [
    "kalgateway-deploy-accept-plain",
    "kalgateway-deploy-accept-admin",
    "kalgateway-deploy-accept-nokey",
    "kalgateway-deploy-accept-flush",
    "kalgateway-deploy-accept-upgrade",
]
ACCEPT_VOLUMES = [
    "kalgateway-deploy-accept-admin",
    "kalgateway-deploy-accept-flush",
    "kalgateway-deploy-accept-upgrade",
]

IMAGE = "kalgateway:smoke"


def docker(*args, check=True, stdin=None):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, input=stdin)
    if check and result.returncode != 0:
        raise SystemExit(
            "docker " + " ".join(args) + " failed:\n" + result.stdout + result.stderr
        )
    return result


def compose(*args, check=True):
    env = dict(os.environ)
    env["KALGATEWAY_MASTER_KEY"] = MASTER_KEY
    env["KALGATEWAY_ADMIN_TOKEN"] = ADMIN_TOKEN
    env["KALGATEWAY_IMAGE"] = IMAGE
    result = subprocess.run(
        ["docker", "compose", "-p", PROJECT, "--file", COMPOSE_FILE, "--profile", "test", *args],
        cwd=REPO,
        env=env,
        capture_output=True,
        text=True,
    )
    if check and result.returncode != 0:
        raise SystemExit(
            "docker compose " + " ".join(args) + " failed:\n" + result.stdout + result.stderr
        )
    return result


def logs(name):
    result = docker("logs", name, check=False)
    return result.stdout + result.stderr


def lower_headers(headers):
    """Header names in lower case: HTTP/2 and hyper send them that way."""
    return {name.lower(): value for name, value in headers.items()}


def call(method, url, body=None, headers=None, token=None, context=None, timeout=60):
    if isinstance(body, (bytes, bytearray)):
        data = bytes(body)
    elif body is not None:
        data = json.dumps(body).encode()
    else:
        data = None
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    if token:
        request.add_header("Authorization", "Bearer " + token)
    for name, value in (headers or {}).items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=timeout, context=context) as response:
            return response.status, lower_headers(response.headers), response.read().decode(errors="replace")
    except urllib.error.HTTPError as err:
        return err.code, lower_headers(err.headers), err.read().decode(errors="replace")
    except OSError as err:
        # Nothing is listening, or the connection was dropped or refused. Report
        # "no answer" (status 0) so a check can fail instead of the run crashing.
        return 0, {}, "no answer: " + str(err)


def as_json(text):
    try:
        return json.loads(text)
    except ValueError:
        return None


def admin(base, method, path, body=None, token=ADMIN_TOKEN):
    status, _, text = call(method, base + path, body, token=token)
    return status, as_json(text)


def status_doc(metrics_base):
    return as_json(call("GET", metrics_base + "/status/config")[2]) or {}


def wait_for(description, probe, timeout=90.0, interval=0.5):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = probe()
        if last:
            return last
        time.sleep(interval)
    raise SystemExit("timed out waiting for " + description + " (last: " + repr(last) + ")")


def models_listed(proxy, key):
    status, _, text = call("GET", proxy + "/v1/models", token=key)
    if status != 200:
        return None
    return sorted(item.get("id") for item in (as_json(text) or {}).get("data", []))


def usage_events(control, limit=20):
    status, body = admin(control, "GET", "/admin/v1/usage?limit=" + str(limit))
    if status != 200:
        return None
    return (body or {}).get("data", [])


def request_counter(metrics_base):
    """The sum of every kalgateway_requests_total sample."""
    status, _, text = call("GET", metrics_base + "/metrics")
    if status != 200:
        return 0.0
    total = 0.0
    for line in text.splitlines():
        if line.startswith("kalgateway_requests_total{"):
            try:
                total += float(line.rsplit(" ", 1)[1])
            except ValueError:
                pass
    return total


class Checks:
    def __init__(self):
        self.passed = 0
        self.failed = 0

    def section(self, title):
        print()
        print("== " + title)

    def check(self, name, ok, detail=""):
        if ok:
            self.passed += 1
            print("PASS  " + name)
        else:
            self.failed += 1
            print("FAIL  " + name + ("  -- " + detail if detail else ""))
        return ok


def port_busy(port):
    with socket.socket() as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            probe.bind(("127.0.0.1", port))
        except OSError:
            return True
    return False


def preflight(pull):
    if shutil.which("docker") is None:
        raise SystemExit("docker is not on PATH")
    if compose("version", check=False).returncode != 0:
        raise SystemExit("docker compose is not available")

    missing = [
        name
        for name in (IMAGE, DB_IMAGE, TLS_IMAGE, UPSTREAM_IMAGE)
        if docker("image", "inspect", name, check=False).returncode != 0
    ]
    if missing and pull:
        for name in missing:
            # The gateway image is built from this repository, not pulled.
            if name != IMAGE:
                docker("pull", name)
        missing = [
            name
            for name in (IMAGE, DB_IMAGE, TLS_IMAGE, UPSTREAM_IMAGE)
            if docker("image", "inspect", name, check=False).returncode != 0
        ]
    if missing:
        lines = ["these images are missing and the run does not stand in for them:"]
        for name in missing:
            if name == IMAGE:
                lines.append("  " + name + "   docker build -t " + name + " .")
            else:
                lines.append("  " + name + "   docker pull " + name)
        if not pull:
            lines.append("or rerun with --pull")
        raise SystemExit("\n".join(lines))

    busy = [str(port) for port in HOST_PORTS if port_busy(port)]
    if busy:
        raise SystemExit("these ports are already in use: " + ", ".join(busy))

    for kind, names in (("container", ACCEPT_CONTAINERS), ("volume", ACCEPT_VOLUMES)):
        for name in names:
            if docker(kind, "inspect", name, check=False).returncode == 0:
                raise SystemExit(f"test {kind} already exists: {name}")


def start_gateway(name, volume=None, env=(), config=False):
    args = ["run", "-d", "--name", name]
    if volume:
        args += ["-v", volume + ":/var/lib/kalgateway"]
    for mapping in ACCEPT_PORTS:
        args += ["-p", "127.0.0.1:" + mapping]
    for item in env:
        args += ["-e", item]
    args.append(IMAGE)
    if config:
        args += ["--config", "/var/lib/kalgateway/test.yaml"]
    docker(*args)
    wait_for(
        name + " to be ready",
        lambda: call("GET", ACCEPT_PROXY + "/readyz")[0] == 200,
        timeout=60,
    )


def write_config(volume, text):
    """Put a bootstrap file in the volume the gateway will open."""
    docker(
        "run", "--rm", "-i",
        "-v", volume + ":/var/lib/kalgateway",
        "--entrypoint", "sh", IMAGE,
        "-c", "cat > /var/lib/kalgateway/test.yaml",
        stdin=text,
    )


def stop_gateway(checks, name, label):
    docker("stop", "-t", "20", name)
    state = docker(
        "inspect", "--format", "{{.State.ExitCode}} {{.State.OOMKilled}}", name
    ).stdout.strip()
    exit_code, oom = state.split(" ")
    text = logs(name)
    checks.check(
        label + ": SIGTERM stops the gateway with exit code 0",
        exit_code == "0" and oom == "false",
        state,
    )
    checks.check(
        label + ": the shutdown is logged",
        "shutdown signal received" in text and "kalgateway stopped" in text,
        text[-300:],
    )


def remove_container(name):
    docker("rm", "-f", name, check=False)


def run_oneshot(config_text, args="--config /var/lib/kalgateway/test.yaml"):
    """Run the gateway once with a bootstrap file written inside the container."""
    script = (
        "cat > /var/lib/kalgateway/test.yaml <<'KALGATEWAY_CONFIG'\n"
        + config_text
        + "\nKALGATEWAY_CONFIG\nexec kalgateway "
        + args
    )
    return subprocess.run(
        ["docker", "run", "--rm", "--entrypoint", "sh", IMAGE, "-c", script],
        capture_output=True,
        text=True,
    )


def provision(checks, control, label, model, base_url, surfaces=False):
    """A provider key, a model, optionally the gateway surfaces, and a caller key."""
    status, body = admin(
        control,
        "POST",
        "/admin/v1/provider-keys",
        {
            "name": label + "-pk",
            "provider": "openai_compatible",
            "base_url": base_url,
            "api_key": "sk-test",
        },
    )
    checks.check(label + ": a provider key is created", status == 201, json.dumps(body))

    status, body = admin(
        control,
        "POST",
        "/admin/v1/resources/model",
        {
            "name": model,
            "spec": {
                "provider_key": label + "-pk",
                "upstream_model": "up-model",
                "pricing": {"input_micros_per_1k": 150, "output_micros_per_1k": 600},
            },
        },
    )
    checks.check(label + ": a model is created", status == 201, json.dumps(body))

    allowed_mcp = []
    allowed_a2a = []
    if surfaces:
        root = base_url.rsplit("/v1", 1)[0]
        status, body = admin(
            control,
            "POST",
            "/admin/v1/resources/mcp_server",
            {
                "name": "search",
                "spec": {"url": root + "/mcp", "allowed_tools": ["search"]},
            },
        )
        checks.check(label + ": an MCP server is created", status == 201, json.dumps(body))
        status, body = admin(
            control,
            "POST",
            "/admin/v1/resources/a2a_agent",
            {"name": "support", "spec": {"url": root + "/rpc"}},
        )
        checks.check(label + ": an A2A agent is created", status == 201, json.dumps(body))
        allowed_mcp = ["search"]
        allowed_a2a = ["support"]

    status, body = admin(
        control,
        "POST",
        "/admin/v1/api-keys",
        {
            "name": label + "-caller",
            "allowed_models": ["*"],
            "allowed_mcp_servers": allowed_mcp,
            "allowed_a2a_agents": allowed_a2a,
        },
    )
    checks.check(label + ": a caller key is created", status == 201, json.dumps(body))
    return (body or {}).get("key", "")


def chat(proxy, key, model, context=None):
    return call(
        "POST",
        proxy + "/v1/chat/completions",
        {"model": model, "messages": [{"role": "user", "content": "hello"}]},
        token=key,
        context=context,
    )


SEED_SCHEMA_2 = """
import hashlib
import json
import os
import pathlib
import sqlite3

key = os.environ["OLD_KEY"]
stamp = "2026-01-01T00:00:00.000Z"
db = sqlite3.connect("/var/lib/kalgateway/kalgateway.db")
for name in ("0001_init.sql", "0002_usage_and_limits.sql"):
    db.executescript(pathlib.Path("/migrations", name).read_text())
db.execute("UPDATE meta SET value = '2' WHERE key = 'schema_version'")
db.execute("UPDATE meta SET value = '1' WHERE key = 'revision'")
db.execute(
    "INSERT INTO api_keys (id, name, key_hash, key_prefix, allowed_models, created_at) "
    "VALUES (?, ?, ?, ?, ?, ?)",
    (
        "01J" + "0" * 23,
        "from-schema-2",
        hashlib.sha256(key.encode()).hexdigest(),
        key[:12],
        "[]",
        stamp,
    ),
)
db.execute(
    "INSERT INTO resources (id, kind, name, spec, revision, created_at, updated_at) "
    "VALUES (?, ?, ?, ?, ?, ?, ?)",
    (
        "01J" + "0" * 22 + "1",
        "limit_policy",
        "from-schema-2",
        json.dumps({"requests_per_minute": 60}),
        1,
        stamp,
        stamp,
    ),
)
db.execute(
    "INSERT INTO usage_events (id, at, request_id, api_key_id, model_id, provider, "
    "upstream_model, input_tokens, output_tokens, cached_tokens, cost_micros, status, "
    "latency_ms, error) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    (
        "01J" + "0" * 22 + "2",
        stamp,
        "old-request",
        None,
        "old-model",
        "openai_compatible",
        "old-upstream",
        7,
        3,
        None,
        2,
        "200",
        12,
        None,
    ),
)
db.commit()
db.close()
"""


def seed_schema_2(volume):
    """A database at schema 2, built from the repository's own migrations."""
    # Create the volume from the image first, so the gateway's user owns it.
    docker("run", "--rm", "-v", volume + ":/var/lib/kalgateway", "--entrypoint", "sh", IMAGE, "-c", "true")
    result = subprocess.run(
        [
            "docker", "run", "--rm",
            "-v", volume + ":/var/lib/kalgateway",
            "-v", os.path.join(REPO, "migrations") + ":/migrations:ro",
            "-e", "OLD_KEY=" + OLD_KEY,
            "--user", "10001:10001",
            UPSTREAM_IMAGE, "python3", "-c", SEED_SCHEMA_2,
        ],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise SystemExit("seeding the schema 2 database failed:\n" + result.stdout + result.stderr)


def acceptance(checks):
    checks.section("the image")

    uid = docker("run", "--rm", "--entrypoint", "id", IMAGE, "-u").stdout.strip()
    checks.check("the image runs as uid 10001", uid == "10001", uid)

    version = docker("run", "--rm", IMAGE, "--version").stdout.strip()
    checks.check("the binary answers --version", version.startswith("kalgateway "), version)

    checks.section("a gateway with no admin token and no master key")
    name = "kalgateway-deploy-accept-plain"
    start_gateway(name)
    try:
        status, _, text = call("GET", ACCEPT_PROXY + "/livez")
        checks.check("the proxy listener answers /livez", status == 200 and text.strip() == "ok", text)
        status, _, text = call("GET", ACCEPT_PROXY + "/")
        checks.check("the proxy listener names the service", status == 200 and text.startswith("kalgateway "), text)
        status, _, text = call("GET", ACCEPT_METRICS + "/metrics")
        checks.check(
            "the metrics listener exports Prometheus text",
            status == 200 and "kalgateway_build_info" in text,
            text[:200],
        )
        status, _, _ = call("GET", ACCEPT_METRICS + "/status/ready")
        checks.check("the metrics listener answers /status/ready", status == 200, str(status))
        doc = status_doc(ACCEPT_METRICS)
        store = doc.get("store", {})
        checks.check(
            "the status document reports a ready gateway on schema 6",
            doc.get("ready") is True and store.get("healthy") is True and store.get("schema_version") == 6,
            json.dumps(store),
        )
        status, _, _ = call("GET", ACCEPT_CONTROL + "/livez")
        checks.check("the control listener does not start", status == 0, str(status))
        checks.check(
            "the gateway says the control API is disabled",
            "the control API is disabled because no control credentials are set" in logs(name),
        )
        stop_gateway(checks, name, "no admin token")
    finally:
        remove_container(name)

    checks.section("a gateway with an admin token and a master key")
    name = "kalgateway-deploy-accept-admin"
    volume = "kalgateway-deploy-accept-admin"
    env = ["KALGATEWAY_MASTER_KEY=" + MASTER_KEY, "KALGATEWAY_ADMIN_TOKEN=" + ADMIN_TOKEN]
    start_gateway(name, volume=volume, env=env)
    key = ""
    try:
        status, _, _ = call("GET", ACCEPT_CONTROL + "/livez")
        checks.check("the control listener answers /livez without a token", status == 200, str(status))
        status, _, _ = call("GET", ACCEPT_CONTROL + "/admin/v1/resources?kind=model")
        checks.check("the control API refuses a call with no token", status == 401, str(status))
        status, _, _ = call("GET", ACCEPT_CONTROL + "/admin/v1/resources?kind=model", token="wrong")
        checks.check("the control API refuses a wrong token", status == 401, str(status))
        status, _ = admin(ACCEPT_CONTROL, "GET", "/admin/v1/resources?kind=model")
        checks.check("the control API answers with the admin token", status == 200, str(status))

        key = provision(checks, ACCEPT_CONTROL, "acceptance", "dead-model", DEAD_UPSTREAM)
        wait_for(
            "the new configuration to load",
            lambda: models_listed(ACCEPT_PROXY, key) == ["dead-model"],
            timeout=30,
        )
        checks.check("the model is listed for the caller key", True)

        status, _, text = chat(ACCEPT_PROXY, key, "dead-model")
        checks.check("a call to an unreachable upstream answers 502", status == 502, text[:200])

        events = wait_for(
            "the failed call to be recorded",
            lambda: [event for event in (usage_events(ACCEPT_CONTROL) or []) if event.get("model") == "dead-model"],
            timeout=30,
        )
        checks.check(
            "the failed call is recorded as a usage event",
            events[0].get("status") == "error",
            json.dumps(events[0]),
        )

        oversized = b'{"model":"dead-model","messages":[{"role":"user","content":"' + b"x" * (17 * 1024 * 1024) + b'"}]}'
        status, _, text = call("POST", ACCEPT_PROXY + "/v1/chat/completions", oversized, token=key)
        checks.check("a body over 16 MiB is refused with 413", status == 413, str(status) + " " + text[:120])

        stop_gateway(checks, name, "admin token")
    finally:
        remove_container(name)

    checks.section("the same database, after the container is replaced")
    start_gateway(name, volume=volume, env=env)
    try:
        checks.check(
            "the caller key still authenticates",
            models_listed(ACCEPT_PROXY, key) == ["dead-model"],
            str(models_listed(ACCEPT_PROXY, key)),
        )
        events = usage_events(ACCEPT_CONTROL) or []
        checks.check(
            "the usage event is still there",
            any(event.get("model") == "dead-model" for event in events),
            json.dumps(events[:2]),
        )
        doc = status_doc(ACCEPT_METRICS)
        checks.check(
            "the schema version is still 6",
            doc.get("store", {}).get("schema_version") == 6,
            json.dumps(doc.get("store")),
        )
    finally:
        stop_gateway(checks, name, "replacement")
        remove_container(name)

    checks.section("migrate")
    for attempt in (1, 2):
        result = docker(
            "run", "--rm",
            "-v", volume + ":/var/lib/kalgateway",
            IMAGE, "--config", "/etc/kalgateway/kalgateway.yaml", "migrate",
            check=False,
        )
        checks.check(
            "migrate exits 0 on run " + str(attempt),
            result.returncode == 0,
            result.stdout + result.stderr,
        )
    start_gateway(name, volume=volume, env=env)
    try:
        doc = status_doc(ACCEPT_METRICS)
        checks.check(
            "the schema version is unchanged and the data is kept",
            doc.get("store", {}).get("schema_version") == 6
            and models_listed(ACCEPT_PROXY, key) == ["dead-model"]
            and any(event.get("model") == "dead-model" for event in (usage_events(ACCEPT_CONTROL) or [])),
            json.dumps(doc.get("store")),
        )
    finally:
        remove_container(name)

    checks.section("a gateway with an admin token and no master key")
    name = "kalgateway-deploy-accept-nokey"
    start_gateway(name, env=["KALGATEWAY_ADMIN_TOKEN=" + ADMIN_TOKEN])
    try:
        status, body = admin(
            ACCEPT_CONTROL,
            "POST",
            "/admin/v1/provider-keys",
            {"name": "pk", "provider": "openai_compatible", "base_url": DEAD_UPSTREAM, "api_key": "sk-test"},
        )
        checks.check(
            "a provider key is refused with master_key_missing",
            status == 503 and (body or {}).get("error", {}).get("code") == "master_key_missing",
            str(status) + " " + json.dumps(body),
        )
        checks.check(
            "the gateway says the secrets stay sealed",
            "provider secrets stay sealed" in logs(name),
        )
        stop_gateway(checks, name, "no master key")
    finally:
        remove_container(name)

    checks.section("the usage queue on SIGTERM")
    name = "kalgateway-deploy-accept-flush"
    volume = "kalgateway-deploy-accept-flush"
    write_config(
        volume,
        "\n".join(
            [
                "log_level: info",
                "store:",
                '  url: "file:/var/lib/kalgateway/kalgateway.db"',
                "proxy:",
                '  addr: "0.0.0.0:8000"',
                "control:",
                '  addr: "0.0.0.0:8001"',
                "metrics:",
                '  addr: "0.0.0.0:9100"',
                "usage:",
                "  batch_size: 500",
                "  flush_interval_ms: 600000",
            ]
        ),
    )
    start_gateway(name, volume=volume, env=env, config=True)
    try:
        key = provision(checks, ACCEPT_CONTROL, "flush", "queued-model", DEAD_UPSTREAM)
        wait_for(
            "the new configuration to load",
            lambda: models_listed(ACCEPT_PROXY, key) == ["queued-model"],
            timeout=30,
        )
        status, _, _ = chat(ACCEPT_PROXY, key, "queued-model")
        checks.check("the call is made", status == 502, str(status))
        doc = status_doc(ACCEPT_METRICS)
        checks.check(
            "the event is still queued, not written",
            doc.get("usage", {}).get("recording") is True and doc.get("usage", {}).get("written") == 0,
            json.dumps(doc.get("usage")),
        )
        events = usage_events(ACCEPT_CONTROL) or []
        checks.check(
            "the event has not reached the store yet",
            not any(event.get("model") == "queued-model" for event in events),
            json.dumps(events[:2]),
        )
        stop_gateway(checks, name, "queued usage")
    finally:
        remove_container(name)

    start_gateway(name, volume=volume, env=env)
    try:
        events = usage_events(ACCEPT_CONTROL) or []
        checks.check(
            "the queued event was written at shutdown",
            any(event.get("model") == "queued-model" for event in events),
            json.dumps(events[:2]),
        )
    finally:
        remove_container(name)

    checks.section("a bootstrap file that is wrong")
    result = run_oneshot(
        "\n".join(
            [
                "log_level: info",
                "store:",
                '  url: "file:/var/lib/kalgateway/kalgateway.db"',
                "nope: true",
            ]
        )
    )
    out = result.stdout + result.stderr
    checks.check(
        "an unknown key stops the process with exit code 1",
        result.returncode == 1 and "unknown field" in out and "nope" in out,
        str(result.returncode) + " " + out[:200],
    )

    result = run_oneshot(
        "\n".join(
            [
                "store:",
                '  url: "file:/var/lib/kalgateway/kalgateway.db"',
                "telemetry:",
                "  otlp:",
                '    endpoint: "collector:4317"',
            ]
        )
    )
    out = result.stdout + result.stderr
    checks.check(
        "a malformed OTLP endpoint stops the process with exit code 1",
        result.returncode == 1
        and "telemetry.otlp.endpoint must start with http:// or https://" in out,
        str(result.returncode) + " " + out[:200],
    )

    result = run_oneshot("\n".join(["store:", '  url: "http://db:8080"']))
    out = result.stdout + result.stderr
    checks.check(
        "a remote store without a token stops the process with exit code 1",
        result.returncode == 1 and "store.auth_token is required for a remote store" in out,
        str(result.returncode) + " " + out[:200],
    )

    checks.section("an upgrade from schema 2")
    name = "kalgateway-deploy-accept-upgrade"
    volume = "kalgateway-deploy-accept-upgrade"
    seed_schema_2(volume)
    start_gateway(name, volume=volume, env=env)
    try:
        doc = status_doc(ACCEPT_METRICS)
        checks.check(
            "the database is migrated to schema 6",
            doc.get("store", {}).get("schema_version") == 6,
            json.dumps(doc.get("store")),
        )
        checks.check(
            "a caller key written at schema 2 authenticates",
            models_listed(ACCEPT_PROXY, OLD_KEY) == [],
            str(models_listed(ACCEPT_PROXY, OLD_KEY)),
        )
        status, body = admin(ACCEPT_CONTROL, "GET", "/admin/v1/api-keys")
        old = body["data"][0]
        checks.check("legacy unrestricted grants are explicit", status == 200 and
                     all(old[field] == ["*"] for field in ("allowed_models", "allowed_mcp_servers",
                                                            "allowed_a2a_agents")), str(old["name"]))
        status, body = admin(ACCEPT_CONTROL, "GET", "/admin/v1/resources?kind=limit_policy")
        names = [item.get("name") for item in (body or {}).get("data", [])]
        checks.check(
            "a resource written at schema 2 is still there",
            status == 200 and "from-schema-2" in names,
            json.dumps(names),
        )
        events = usage_events(ACCEPT_CONTROL) or []
        checks.check(
            "a usage event written at schema 2 is still there",
            any(event.get("model") == "old-model" for event in events),
            json.dumps(events[:2]),
        )
        status, body = admin(
            ACCEPT_CONTROL,
            "POST",
            "/admin/v1/resources/mcp_server",
            {"name": "search", "spec": {"url": "http://127.0.0.1:9/mcp"}},
        )
        checks.check("a resource of a kind added by migration 3 is created", status == 201, json.dumps(body))
        status, body = admin(
            ACCEPT_CONTROL,
            "POST",
            "/admin/v1/api-keys",
            {"name": "after-upgrade", "allowed_models": [], "allowed_mcp_servers": ["search"], "allowed_a2a_agents": []},
        )
        checks.check(
            "a caller key bound to an MCP server is created",
            status == 201,
            str(status) + " " + json.dumps(body),
        )
        stop_gateway(checks, name, "upgrade")
    finally:
        remove_container(name)


def service_container(service):
    result = compose("ps", "-q", service, check=False)
    ids = result.stdout.strip().splitlines()
    if not ids:
        return None
    return ids[0]


def service_health(service):
    container = service_container(service)
    if container is None:
        return "absent"
    return docker(
        "inspect", "--format", "{{.State.Health.Status}}", container, check=False
    ).stdout.strip()


def service_running(service):
    container = service_container(service)
    if container is None:
        return "absent"
    return docker(
        "inspect", "--format", "{{.State.Status}}", container, check=False
    ).stdout.strip()


def caddy_root():
    """Caddy's own root certificate, so the driver can verify the chain."""
    path = os.path.join(tempfile.mkdtemp(prefix="kalgateway-deploy-"), "root.crt")
    deadline = time.time() + 60
    result = None
    while time.time() < deadline:
        result = compose("cp", "tls:/data/caddy/pki/authorities/local/root.crt", path, check=False)
        if result.returncode == 0 and os.path.exists(path) and os.path.getsize(path) > 0:
            return path
        time.sleep(1)
    raise SystemExit(
        "the TLS proxy never published a root certificate:\n"
        + (result.stdout + result.stderr if result else "")
    )


def topology(checks):
    checks.section("the compose topology")
    compose("up", "-d", "--wait")

    for service in ("db", "gateway-a", "gateway-b"):
        checks.check(service + " is healthy", service_health(service) == "healthy", service_health(service))
    checks.check(
        "the TLS proxy is running",
        service_running("tls") == "running",
        service_running("tls"),
    )
    status, _, _ = call("GET", UPSTREAM + "/health")
    checks.check("the stand-in upstream answers", status == 200, str(status))

    for label, metrics in (("gateway A", A_METRICS), ("gateway B", B_METRICS)):
        doc = status_doc(metrics)
        store = doc.get("store", {})
        checks.check(
            label + " reports a healthy store on schema 6",
            doc.get("ready") is True and store.get("healthy") is True and store.get("schema_version") == 6,
            json.dumps(store),
        )

    checks.section("two gateways on one database")
    key = provision(checks, A_CONTROL, "topology", "shared-model", "http://upstream:8000/v1", surfaces=True)

    started = time.time()
    wait_for("the key to work on gateway A", lambda: models_listed(A_PROXY, key) == ["shared-model"], timeout=30)
    wait_for("the key to work on gateway B", lambda: models_listed(B_PROXY, key) == ["shared-model"], timeout=30)
    elapsed = time.time() - started
    checks.check(
        "a key created on gateway A works on gateway B within " + str(round(elapsed, 1)) + "s",
        models_listed(A_PROXY, key) == ["shared-model"]
        and models_listed(B_PROXY, key) == ["shared-model"],
        str(models_listed(B_PROXY, key)),
    )

    status, body = admin(
        A_CONTROL,
        "POST",
        "/admin/v1/resources/model",
        {
            "name": "second-model",
            "spec": {"provider_key": "topology-pk", "upstream_model": "up-model-2"},
        },
    )
    checks.check("a second model is created on gateway A", status == 201, json.dumps(body))

    started = time.time()
    wait_for(
        "the second model to reach gateway B",
        lambda: models_listed(B_PROXY, key) == ["second-model", "shared-model"],
        timeout=30,
    )
    elapsed = time.time() - started
    checks.check(
        "a change written on gateway A is live on gateway B within " + str(round(elapsed, 1)) + "s",
        elapsed < 15 and models_listed(B_PROXY, key) == ["second-model", "shared-model"],
        str(models_listed(B_PROXY, key)),
    )

    status, _, text = chat(A_PROXY, key, "shared-model")
    body = as_json(text) or {}
    checks.check(
        "a chat completion through gateway A comes back",
        status == 200
        and body.get("choices", [{}])[0].get("message", {}).get("content") == "hello from the stand-in",
        text[:200],
    )

    events = wait_for(
        "the usage event to be readable through gateway B",
        lambda: [event for event in (usage_events(B_CONTROL) or []) if event.get("model") == "shared-model"],
        timeout=30,
    )
    first = events[0]
    checks.check(
        "usage written by gateway A is readable through gateway B",
        first.get("input_tokens") == 10 and first.get("output_tokens") == 5 and first.get("cost_micros") == 4,
        json.dumps(first),
    )

    status, _, text = call(
        "POST",
        B_PROXY + "/mcp/search",
        {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
        headers={"Mcp-Method": "tools/list", "Accept": "application/json, text/event-stream"},
        token=key,
    )
    tools = (as_json(text) or {}).get("result", {}).get("tools", [])
    checks.check(
        "gateway B serves the MCP surface with the key from gateway A",
        status == 200 and [item.get("name") for item in tools] == ["search"],
        text[:200],
    )

    checks.section("the TLS proxy")
    root = caddy_root()
    context = ssl.create_default_context(cafile=root)

    status, _, text = call("GET", TLS + "/v1/models", token=key, context=context)
    checks.check(
        "an HTTPS call verified against Caddy's root certificate answers",
        status == 200 and "shared-model" in text,
        str(status) + " " + text[:200],
    )

    status, _, text = call("GET", TLS + "/v1/models", token=key)
    checks.check(
        "a client that does not trust the certificate is refused",
        status == 0 and "CERTIFICATE_VERIFY_FAILED" in text,
        str(status) + " " + text[:160],
    )

    status, _, text = chat(TLS, key, "shared-model", context=context)
    checks.check(
        "a chat completion over HTTPS comes back",
        status == 200 and "hello from the stand-in" in text,
        str(status) + " " + text[:200],
    )

    status, headers, text = call(
        "POST",
        TLS + "/a2a/support",
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "SendStreamingMessage",
            "params": {"message": {"messageId": "m-1", "role": "ROLE_USER", "parts": []}},
        },
        headers={"A2A-Version": "1.0"},
        token=key,
        context=context,
    )
    checks.check(
        "an A2A stream over HTTPS reaches the client as an event stream",
        status == 200
        and headers.get("content-type", "").startswith("text/event-stream")
        and text.count("data:") == 2,
        str(status) + " " + text[:200],
    )

    status, _, text = call(
        "GET", TLS + "/a2a/support/.well-known/agent-card.json", token=key, context=context
    )
    interfaces = (as_json(text) or {}).get("supportedInterfaces", [])
    checks.check(
        "the card names the gateway over HTTPS",
        status == 200
        and len(interfaces) == 1
        and interfaces[0].get("url") == "https://localhost:18443/a2a/support",
        text[:300],
    )

    for path, label in (
        ("/admin/v1/status", "the control API"),
        ("/admin/v1/resources?kind=model", "the control API's resource list"),
        ("/metrics", "the metrics listener"),
        ("/status/config", "the status document"),
    ):
        status, _, _ = call("GET", TLS + path, token=ADMIN_TOKEN, context=context)
        checks.check(label + " is not reachable through the proxy", status == 404, str(status))

    status, _, _ = call("GET", "http://127.0.0.1:" + str(TLS_PORT) + "/readyz")
    checks.check("plain HTTP to the TLS port is not served", status != 200, str(status))

    before_a, before_b = request_counter(A_METRICS), request_counter(B_METRICS)
    for _ in range(8):
        call("GET", TLS + "/v1/models", token=key, context=context)
    after_a, after_b = request_counter(A_METRICS), request_counter(B_METRICS)
    checks.check(
        "the proxy spreads calls over both gateways",
        after_a > before_a and after_b > before_b,
        "A " + str(before_a) + " -> " + str(after_a) + ", B " + str(before_b) + " -> " + str(after_b),
    )

    checks.section("shared minute limits")
    for field, cap in (("requests_per_minute", 1), ("tokens_per_minute", 1)):
        status, _ = admin(A_CONTROL, "POST", "/admin/v1/resources/limit_policy",
                          {"name": field, "spec": {field: cap}})
        checks.check("create " + field, status == 201, str(status))
        status, limited = admin(A_CONTROL, "POST", "/admin/v1/api-keys", {
            "name": field, "allowed_models": ["shared-model"], "limit_policy": field,
        })
        checks.check("issue a key for " + field, status == 201, str(status))
        for proxy in (A_PROXY, B_PROXY):
            wait_for("limited key on " + proxy,
                     lambda: models_listed(proxy, limited["key"]) == ["shared-model"], timeout=30)
        # Keep both requests inside the same UTC minute.
        if time.time() % 60 > 55:
            time.sleep(61 - time.time() % 60)
        status, _, text = chat(A_PROXY, limited["key"], "shared-model")
        checks.check("gateway A admits a call for " + field, status == 200, text[:160])
        status, _, text = chat(B_PROXY, limited["key"], "shared-model")
        checks.check("gateway B enforces " + field, status == 429 and "rate_limit_exceeded" in text,
                     str(status) + " " + text[:160])

    checks.section("shared team budget")
    status, body = admin(A_CONTROL, "GET", "/admin/v1/api-keys")
    entries = [item for item in (body or {}).get("data", []) if item.get("name") == "topology-caller"]
    key_id = entries[0]["id"] if entries else ""
    status, body = admin(
        A_CONTROL, "POST", "/admin/v1/resources/model",
        {"name": "metered", "spec": {
            "provider_key": "topology-pk", "upstream_model": "up-model",
            "pricing": {"input_micros_per_1k": 0, "output_micros_per_1k": 1000},
        }},
    )
    checks.check("a metered model is created", status == 201, str(status))
    status, budget = admin(
        A_CONTROL, "POST", "/admin/v1/resources/budget",
        {"name": "shift", "spec": {"scope": "team", "caller_key_ids": [key_id], "daily_micros": 6}},
    )
    checks.check("a shared team budget is created", status == 201, str(status))
    for metrics in (A_METRICS, B_METRICS):
        wait_for(
            "budget revision on " + metrics,
            lambda: status_doc(metrics).get("runtime", {}).get("revision", 0) >= budget["revision"],
            timeout=30,
        )
    bounded = {"model": "metered", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 6}
    status, _, text = call("POST", A_PROXY + "/v1/chat/completions", bounded, token=key)
    checks.check("gateway A reserves the remaining allowance", status == 200, text[:200])
    status, totals = admin(B_CONTROL, "GET", "/admin/v1/budgets")
    checks.check(
        "gateway B sees the five reported output tokens after settlement",
        status == 200 and totals["data"][0]["spent_nanos"]["daily"] == 5000,
        str(totals)[:200],
    )
    status, _, text = call("POST", B_PROXY + "/v1/chat/completions", bounded, token=key)
    checks.check("gateway B rejects another reservation", status == 429 and "budget_exceeded" in text, text[:200])

    checks.section("a revocation reaches both gateways")
    status, _ = admin(A_CONTROL, "DELETE", "/admin/v1/api-keys/" + key_id)
    checks.check("the caller key is revoked on gateway A", status == 204, str(status))

    started = time.time()
    wait_for(
        "the revocation to reach gateway A",
        lambda: models_listed(A_PROXY, key) is None,
        timeout=30,
    )
    wait_for(
        "the revocation to reach gateway B",
        lambda: models_listed(B_PROXY, key) is None,
        timeout=30,
    )
    elapsed = time.time() - started
    checks.check(
        "the revoked key stops working on both gateways within " + str(round(elapsed, 1)) + "s",
        models_listed(A_PROXY, key) is None and models_listed(B_PROXY, key) is None,
        str(models_listed(A_PROXY, key)) + " " + str(models_listed(B_PROXY, key)),
    )


def teardown(keep):
    if keep:
        print()
        print("Test project retained. To remove its containers and test volumes, run")
        print(f"KALGATEWAY_MASTER_KEY={MASTER_KEY} KALGATEWAY_ADMIN_TOKEN={ADMIN_TOKEN} "
              f"docker compose -p {PROJECT} --profile test down --volumes")
    else:
        compose("down", "--volumes", "--remove-orphans", check=False)
    for name in ACCEPT_CONTAINERS:
        docker("rm", "-f", name, check=False)
    for volume in ACCEPT_VOLUMES:
        docker("volume", "rm", volume, check=False)


def main():
    global IMAGE
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", default="kalgateway:smoke")
    parser.add_argument("--pull", action="store_true", help="pull the images that are missing")
    parser.add_argument("--keep", action="store_true", help="leave the topology running")
    args = parser.parse_args()
    IMAGE = args.image

    checks = Checks()
    preflight(args.pull)
    try:
        acceptance(checks)
        topology(checks)
    finally:
        teardown(args.keep)

    print()
    if checks.failed:
        print(str(checks.failed) + " check(s) failed, " + str(checks.passed) + " passed")
        return 1
    print("every check passed (" + str(checks.passed) + ")")
    return 0


if __name__ == "__main__":
    sys.exit(main())
