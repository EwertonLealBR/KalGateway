#!/usr/bin/env python3
"""Run KalGateway in a container and prove it works end to end.

Builds nothing: it expects an image (default kalgateway:smoke, see the Dockerfile).
It starts the gateway and a stand-in upstream on one Docker network, provisions
a model, an MCP server, an A2A agent and a caller key through the control API,
then asserts on what comes back and on what the upstream was actually sent.

    python3 scripts/docker-smoke.py [--image kalgateway:smoke] [--keep]

Exit status 0 means every check passed. Standard library only.
"""

import argparse
import json
import os
import secrets
import subprocess
import sys
import time
import urllib.error
import urllib.request

PROJECT = "kalgateway-smoke-" + secrets.token_hex(6)
NETWORK = PROJECT + "-net"
UPSTREAM = PROJECT + "-upstreams"
GATEWAY = PROJECT + "-gateway"

PROXY = "http://127.0.0.1:18000"
CONTROL = "http://127.0.0.1:18001"
METRICS = "http://127.0.0.1:19100"
UPSTREAM_URL = "http://127.0.0.1:18080"

MASTER_KEY = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
ADMIN_TOKEN = "smoke-admin-token"
UPSTREAM_TOKEN = "upstream-secret"

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], capture_output=True, text=True)
    if check and result.returncode != 0:
        raise SystemExit(
            "docker " + " ".join(args) + " failed:\n" + result.stdout + result.stderr
        )
    return result


def lower_headers(headers):
    """Header names in lower case.

    HTTP/2 and hyper send header names in lower case, so a driver that looks
    for "Content-Type" would miss them.
    """
    return {name.lower(): value for name, value in headers.items()}


def call(method, url, body=None, headers=None, token=None):
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    if token:
        request.add_header("Authorization", "Bearer " + token)
    for name, value in (headers or {}).items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, lower_headers(response.headers), response.read().decode()
    except urllib.error.HTTPError as err:
        return err.code, lower_headers(err.headers), err.read().decode()
    except OSError:
        # Nothing is listening yet, or the published port was accepted and then
        # dropped while the container was still starting. Report "no answer"
        # (status 0) so the caller can retry or fail a check instead of crashing.
        return 0, {}, ""


def wait_for(description, probe, timeout=60.0, interval=0.5):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = probe()
        if last:
            return last
        time.sleep(interval)
    raise SystemExit("timed out waiting for " + description + " (last: " + repr(last) + ")")


def upstream_seen():
    """The requests the stand-in upstream recorded, once it answers."""
    return wait_for(
        "the upstream request record",
        lambda: as_json(call("GET", UPSTREAM_URL + "/seen")[2]),
        timeout=15,
    )


def as_json(text):
    try:
        return json.loads(text)
    except ValueError:
        return None


class Checks:
    def __init__(self):
        self.failed = 0

    def check(self, name, ok, detail=""):
        if ok:
            print("PASS  " + name)
        else:
            self.failed += 1
            print("FAIL  " + name + ("  -- " + detail if detail else ""))
        return ok


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", default="kalgateway:smoke")
    parser.add_argument("--keep", action="store_true", help="leave the containers running")
    args = parser.parse_args()

    checks = Checks()
    if args.keep:
        print(f"Keeping gateway {GATEWAY}, upstream {UPSTREAM} and network {NETWORK}")
    try:
        docker("network", "create", NETWORK)
        docker(
            "run", "-d", "--name", UPSTREAM, "--network", NETWORK,
            "-p", "127.0.0.1:18080:8000",
            "-v", os.path.join(REPO, "scripts", "smoke", "upstreams.py") + ":/app/upstreams.py:ro",
            "python:3.13-slim", "python3", "/app/upstreams.py",
        )
        docker(
            "run", "-d", "--name", GATEWAY, "--network", NETWORK,
            "-p", "127.0.0.1:18000:8000",
            "-p", "127.0.0.1:18001:8001",
            "-p", "127.0.0.1:19100:9100",
            "-e", "KALGATEWAY_MASTER_KEY=" + MASTER_KEY,
            "-e", "KALGATEWAY_ADMIN_TOKEN=" + ADMIN_TOKEN,
            "-e", "MCP_TOKEN=" + UPSTREAM_TOKEN,
            args.image,
        )

        wait_for(
            "the stand-in upstream",
            lambda: call("GET", UPSTREAM_URL + "/health")[0] == 200,
        )
        wait_for("the gateway to be ready", lambda: call("GET", PROXY + "/readyz")[0] == 200)
        checks.check("the gateway answers /readyz", True)

        def admin(method, path, body=None):
            status, _, text = call(method, CONTROL + path, body, token=ADMIN_TOKEN)
            return status, as_json(text)

        status, body = admin(
            "POST",
            "/admin/v1/provider-keys",
            {
                "name": "pk",
                "provider": "openai_compatible",
                "base_url": "http://" + UPSTREAM + ":8000/v1",
                "api_key": "sk-upstream",
            },
        )
        checks.check("a provider key is created", status == 201, json.dumps(body))

        status, body = admin(
            "POST",
            "/admin/v1/resources/model",
            {
                "name": "my-model",
                "spec": {
                    "provider_key": "pk",
                    "upstream_model": "up-model",
                    "pricing": {"input_micros_per_1k": 150, "output_micros_per_1k": 600},
                },
            },
        )
        checks.check("a model is created", status == 201, json.dumps(body))

        status, body = admin(
            "POST",
            "/admin/v1/resources/mcp_server",
            {
                "name": "search",
                "spec": {
                    "url": "http://" + UPSTREAM + ":8000/mcp",
                    "auth_token_env": "MCP_TOKEN",
                    "allowed_tools": ["search"],
                    "allowed_origins": ["https://app.example"],
                },
            },
        )
        checks.check("an MCP server is created", status == 201, json.dumps(body))

        status, body = admin(
            "POST",
            "/admin/v1/resources/mcp_server",
            {"name": "other", "spec": {"url": "http://" + UPSTREAM + ":8000/mcp"}},
        )
        checks.check("a second MCP server is created", status == 201, json.dumps(body))

        status, body = admin(
            "POST",
            "/admin/v1/resources/a2a_agent",
            {"name": "support", "spec": {"url": "http://" + UPSTREAM + ":8000/rpc"}},
        )
        checks.check("an A2A agent is created", status == 201, json.dumps(body))

        status, body = admin(
            "POST",
            "/admin/v1/api-keys",
            {
                "name": "dev",
                "allowed_models": ["my-model"],
                "allowed_mcp_servers": ["search"],
                "allowed_a2a_agents": ["support"],
            },
        )
        checks.check("a caller key is created", status == 201, json.dumps(body))
        key = (body or {}).get("key", "")

        def models_listed():
            status, _, text = call("GET", PROXY + "/v1/models", token=key)
            data = (as_json(text) or {}).get("data", [])
            return [item["id"] for item in data] if status == 200 else None

        wait_for("the new configuration to load", lambda: models_listed() == ["my-model"], timeout=30)
        checks.check("the model is listed for the key", True)

        status, _, text = call("GET", PROXY + "/v1/models")
        checks.check("a call without a key is refused", status == 401, str(status))

        status, _, text = call(
            "POST",
            PROXY + "/v1/chat/completions",
            {"model": "my-model", "messages": [{"role": "user", "content": "hello"}]},
            token=key,
        )
        body = as_json(text) or {}
        checks.check(
            "a chat completion comes back",
            status == 200
            and body.get("choices", [{}])[0].get("message", {}).get("content")
            == "hello from the stand-in",
            text[:300],
        )
        checks.check(
            "the upstream model name was used",
            body.get("model") == "up-model",
            str(body.get("model")),
        )

        def usage_recorded():
            status, body = admin("GET", "/admin/v1/usage?limit=5")
            data = (body or {}).get("data", [])
            return data if status == 200 and data else None

        events = wait_for("the usage event", usage_recorded, timeout=20)
        first = events[0]
        checks.check(
            "the call is recorded as a usage event with tokens and cost",
            first.get("model") == "my-model"
            and first.get("input_tokens") == 10
            and first.get("output_tokens") == 5
            and first.get("cost_micros") == 4,
            json.dumps(first),
        )

        status, _, text = call(
            "POST",
            PROXY + "/mcp/search",
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
            headers={"Mcp-Method": "tools/list", "Accept": "application/json, text/event-stream"},
            token=key,
        )
        body = as_json(text) or {}
        tools = body.get("result", {}).get("tools", [])
        checks.check(
            "an MCP listing keeps only the allowed tools",
            status == 200 and [item.get("name") for item in tools] == ["search"],
            text[:300],
        )

        seen = upstream_seen()
        forwarded = seen[-1]
        checks.check(
            "the gateway sends its own upstream credential",
            forwarded.get("authorization") == "Bearer " + UPSTREAM_TOKEN,
            str(forwarded.get("authorization")),
        )
        checks.check(
            "the client's protocol headers are relayed",
            forwarded.get("mcp_method") == "tools/list",
            str(forwarded.get("mcp_method")),
        )

        count_before = len(seen)
        status, _, text = call(
            "POST",
            PROXY + "/mcp/search",
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "delete_everything"},
            },
            token=key,
        )
        body = as_json(text) or {}
        checks.check(
            "a tool that is not allowed is refused like an unknown tool",
            status == 200 and body.get("error", {}).get("code") == -32602,
            text[:300],
        )
        after = upstream_seen()
        checks.check(
            "the refused call never reached the server",
            len(after) == count_before,
            str(len(after)) + " vs " + str(count_before),
        )

        status, headers, text = call(
            "POST",
            PROXY + "/mcp/search",
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "search", "arguments": {}},
            },
            headers={"Origin": "https://evil.example"},
            token=key,
        )
        checks.check("a browser origin that is not allowed is refused", status == 403, str(status))

        status, headers, text = call(
            "POST",
            PROXY + "/mcp/other",
            {"jsonrpc": "2.0", "id": 4, "method": "tools/list"},
            token=key,
        )
        checks.check("a server the key may not reach is refused", status == 403, str(status))

        status, headers, text = call(
            "POST",
            PROXY + "/mcp/missing",
            {"jsonrpc": "2.0", "id": 5, "method": "tools/list"},
            token=key,
        )
        checks.check(
            "a server that does not exist is refused",
            status == 404
            and (as_json(text) or {}).get("error", {}).get("code") == "not_found",
            text[:200],
        )

        status, headers, text = call(
            "POST",
            PROXY + "/mcp/search",
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "search", "arguments": {}},
            },
            token=key,
        )
        checks.check(
            "an allowed tool call is relayed",
            status == 200 and "found 3 results" in text,
            text[:300],
        )

        status, headers, text = call(
            "POST",
            PROXY + "/a2a/support",
            {
                "jsonrpc": "2.0",
                "id": 6,
                "method": "SendStreamingMessage",
                "params": {"message": {"messageId": "m-1", "role": "ROLE_USER", "parts": []}},
            },
            headers={"A2A-Version": "1.0"},
            token=key,
        )
        checks.check(
            "an A2A stream reaches the client as an event stream",
            status == 200
            and headers.get("content-type", "").startswith("text/event-stream")
            and text.count("data:") == 2,
            text[:300],
        )
        seen = upstream_seen()
        checks.check(
            "the A2A version header is relayed and the caller key is not",
            seen[-1].get("a2a_version") == "1.0" and seen[-1].get("authorization") is None,
            json.dumps(seen[-1]),
        )

        status, headers, text = call(
            "GET", PROXY + "/a2a/support/.well-known/agent-card.json", token=key
        )
        card = as_json(text) or {}
        interfaces = card.get("supportedInterfaces", [])
        checks.check(
            "the card points at the gateway, keeps only JSON-RPC and drops signatures",
            status == 200
            and len(interfaces) == 1
            and interfaces[0].get("url") == "http://127.0.0.1:18000/a2a/support"
            and "signatures" not in card,
            text[:400],
        )

        status, _, text = call("GET", METRICS + "/metrics")
        checks.check(
            "the gateway metrics are exported",
            status == 200
            and "kalgateway_requests_total" in text
            and "kalgateway_gateway_requests_total" in text
            and 'surface="mcp"' in text,
            text[:200],
        )

        status, _, text = call("GET", METRICS + "/status/config")
        status_doc = as_json(text) or {}
        checks.check(
            "the status document reports a ready gateway on schema version 6",
            status == 200
            and status_doc.get("ready") is True
            and status_doc.get("store", {}).get("schema_version") == 6,
            text[:300],
        )

        status, headers, text = call("GET", CONTROL + "/console")
        checks.check(
            "the console is served from the image",
            status == 200 and headers.get("content-type", "").startswith("text/html"),
            str(status),
        )
    finally:
        if not args.keep:
            docker("rm", "-f", GATEWAY, UPSTREAM, check=False)
            docker("network", "rm", NETWORK, check=False)

    print()
    if checks.failed:
        print(str(checks.failed) + " check(s) failed")
        return 1
    print("every check passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
