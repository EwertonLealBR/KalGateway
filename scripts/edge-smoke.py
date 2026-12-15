#!/usr/bin/env python3
"""Exercise the real single-node Compose file in a disposable project."""

import argparse
import http.client
import json
import os
from pathlib import Path
import secrets
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", default="kalgateway:edge")
    args = parser.parse_args()
    project = "kg-edge-test-" + secrets.token_hex(6)
    token = secrets.token_hex(32)
    scope_token = secrets.token_hex(32)
    viewer_token = secrets.token_hex(32)
    base_config = ROOT / "deploy/edge.yaml"
    monitor_config = ROOT / "target" / (project + ".yaml")
    monitor_config.parent.mkdir(exist_ok=True)
    env = dict(os.environ, KALGATEWAY_SCOPE_TOKEN=scope_token, KALGATEWAY_WATCH_API_KEY="",
               KALGATEWAY_EDGE_CONFIG=str(base_config), KALGATEWAY_MASTER_KEY=secrets.token_hex(32),
               KALGATEWAY_ADMIN_TOKEN=token, KALGATEWAY_IMAGE=args.image,
               KALGATEWAY_PROXY_BIND="127.0.0.1", KALGATEWAY_MEMORY="256m",
               KALGATEWAY_PROXY_PORT="0", KALGATEWAY_CONTROL_PORT="0", KALGATEWAY_METRICS_PORT="0")

    def docker(*args, check=True):
        return subprocess.run(["docker", *args], cwd=ROOT, env=env, check=check,
                              text=True, stdout=subprocess.PIPE).stdout.strip()

    def compose(*args, check=True):
        return docker("compose", "--env-file", os.devnull, "-p", project, "-f",
                      "compose.edge.yml", *args, check=check)

    def start():
        compose("up", "--no-build", "--force-recreate", "--wait", "--wait-timeout", "60")
        ports = [compose("port", "gateway", str(p)) for p in (8000, 8001, 9100)]
        require(all(p.startswith("127.0.0.1:") for p in ports), "unexpected port exposure")
        return ports

    def call(addr, path, expected, body=None, key=None):
        conn = http.client.HTTPConnection(addr, timeout=10)
        try:
            headers = {"Content-Type": "application/json"}
            if key:
                headers["Authorization"] = "Bearer " + key
            conn.request("POST" if body else "GET", path,
                         json.dumps(body).encode() if body else None, headers)
            response = conn.getresponse()
            raw = response.read()
            require(response.status == expected, f"{path} returned {response.status}, expected {expected}")
            return raw
        finally:
            conn.close()

    upstream = project + "-upstream"
    try:
        proxy, control, metrics = start()
        docker("run", "--rm", "-d", "--name", upstream, "--network", project + "_default",
               "-v", str(ROOT / "scripts/smoke/upstreams.py") + ":/app/upstreams.py:ro",
               "python:3.13-slim", "python3", "/app/upstreams.py")
        call(control, "/admin/v1/status", 401)
        call(control, "/admin/v1/monitor", 404, key=token)
        call(control, "/scope/mcp", 404, {"method": "ping"}, scope_token)
        require(b"KalGateway console" in call(control, "/console/", 200), "missing console")
        limits = json.loads(call(metrics, "/status/config", 200))["proxy"]
        require(limits["max_in_flight"] == 8 and limits["read_timeout_ms"] == 60000, "edge limits")
        call(control, "/admin/v1/provider-keys", 201, {
            "name": "local", "provider": "openai_compatible",
            "base_url": f"http://{upstream}:8000/v1", "api_key": "local-only",
        }, token)
        call(control, "/admin/v1/resources/model", 201, {
            "name": "device", "spec": {"provider_key": "local", "upstream_model": "local-model"},
        }, token)
        call(control, "/admin/v1/resources/limit_policy", 201, {
            "name": "sensor-limit", "spec": {"requests_per_minute": 1},
        }, token)
        key = json.loads(call(control, "/admin/v1/api-keys", 201, {
            "name": "sensor", "allowed_models": ["device"], "limit_policy": "sensor-limit",
        }, token))["key"]
        deadline = time.monotonic() + 15
        while not json.loads(call(control, "/admin/v1/status", 200, key=token))["runtime"]["caller_keys"]:
            require(time.monotonic() < deadline, "configuration did not load")
            time.sleep(0.2)
        path = "/v1/chat/completions"
        call(proxy, path, 413, {"input": "x" * limits["max_body_bytes"]}, key)
        chat = {"model": "device", "messages": [{"role": "user", "content": "hello"}]}
        for phase in ("initial start", "container recreation"):
            if phase == "container recreation" and time.time() % 60 > 55:
                time.sleep(61 - time.time() % 60)
            reply = json.loads(call(proxy, path, 200, chat, key))
            require(reply["model"] == "local-model", "incorrect model")
            print("PASS", phase, flush=True)
            if phase == "initial start":
                env.update(KALGATEWAY_ADMIN_TOKEN="", KALGATEWAY_CONTROL_ADMIN=token,
                           KALGATEWAY_CONTROL_VIEWER=viewer_token)
                config = base_config.read_text().replace("  # persistent_limits:", "  persistent_limits:")
                for key_name in ("identities", "  alex", "  sam", "journal_dir", "retention_days", "summary_days"):
                    config = config.replace("  # " + key_name + ":", "  " + key_name + ":")
                monitor_config.write_text(config +
                    "\nscope: {enabled: true, node: smoke}\nwatch: {enabled: true}\n")
                env["KALGATEWAY_EDGE_CONFIG"] = str(monitor_config)
                proxy, control, metrics = start()
        status = json.loads(call(control, "/admin/v1/status", 200, key=viewer_token))
        require(status["identity"]["role"] == "viewer", "individual viewer")
        require(status["proxy"]["persistent_limits"] and status["usage"]["journal_pending"] is not None,
                "persistent windows and journal")
        call(control, "/admin/v1/api-keys", 403, {"name": "denied"}, viewer_token)
        call(control, "/admin/v1/usage/daily", 200, key=viewer_token)
        call(proxy, path, 429, chat, key)
        print("PASS personal access, journal, persistent limits and daily reports")
        rpc = {"jsonrpc": "2.0", "method": "tools/call", "id": 1,
               "params": {"name": "gateway_summary"}}
        call(control, "/scope/mcp", 401, rpc, token)
        call(control, "/admin/v1/monitor", 401, key=scope_token)
        scope = json.loads(call(control, "/scope/mcp", 200, rpc, scope_token))
        require(scope["result"]["structuredContent"]["node"] == "smoke", "Scope summary")
        report = json.loads(call(control, "/admin/v1/monitor", 200, key=token))
        require(report["features"]["watch"] and not report["incidents"], "Watch startup")
        print("PASS optional Scope and Watch, separate credentials and empty history")
        history = json.loads(call(control, "/admin/v1/usage?limit=10", 200, key=token))
        require(history["data"], "usage missing after shutdown")
        print("PASS loopback ports, admin auth, console, request limit, local routing and persistence")
    finally:
        monitor_config.unlink(missing_ok=True)
        docker("rm", "-f", upstream, check=False)
        compose("down", "--volumes", check=False)


if __name__ == "__main__":
    main()
