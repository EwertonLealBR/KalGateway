#!/usr/bin/env python3
"""Run the website launcher from an empty directory against the public GitHub build."""

import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile

SCRIPT = Path(__file__).with_name("start.sh").read_bytes()


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def docker(*args, check=True):
    return subprocess.run(["docker", *args], check=check, text=True, capture_output=True).stdout.strip()


def main(home):
    name = "kg-start-test-" + secrets.token_hex(6)
    keys = home / f".{name}.env"
    with socket.socket() as a, socket.socket() as b:
        for sock in (a, b):
            sock.bind(("127.0.0.1", 0))
        proxy, control = a.getsockname()[1], b.getsockname()[1]
    env = dict(os.environ, HOME=str(home), KALGATEWAY_NAME=name,
               DOCKER_CONFIG=os.environ.get("DOCKER_CONFIG", str(Path.home() / ".docker")),
               KALGATEWAY_PROXY_PORT=str(proxy), KALGATEWAY_CONTROL_PORT=str(control))

    def launch(error=None):
        result = subprocess.run(["bash"], input=SCRIPT, cwd=home, env=env, capture_output=True)
        if error:
            require(result.returncode != 0 and error in result.stderr, "missing refusal")
            return
        require(result.returncode == 0, "launcher failed: " + result.stderr[-500:].decode())
        for line in keys.read_bytes().splitlines():
            require(line.split(b"=", 1)[1] not in result.stdout + result.stderr, "credential in output")
        for url in (f"http://127.0.0.1:{proxy}/v1", f"http://127.0.0.1:{control}/console/"):
            require(url.encode() in result.stdout, "wrong address in startup message")

    def status(token=None):
        conn = http.client.HTTPConnection("127.0.0.1", control, timeout=5)
        try:
            headers = {"Authorization": "Bearer " + token} if token else {}
            conn.request("GET", "/admin/v1/status", headers=headers)
            response = conn.getresponse()
            require(response.status == (200 if token else 401), "incorrect control authentication")
            if token:
                require(json.load(response)["store"]["healthy"], "unhealthy store")
        finally:
            conn.close()

    try:
        launch()
        require(keys.stat().st_mode & 0o777 == 0o600, "unsafe file permissions")
        original = keys.read_bytes()
        token = dict(line.split("=", 1) for line in keys.read_text().splitlines())["KALGATEWAY_ADMIN_TOKEN"]
        status()
        status(token)
        container = docker("inspect", "-f", "{{.Id}}", name)
        launch()
        docker("stop", name)
        launch()
        require(docker("inspect", "-f", "{{.Id}}", name) == container, "replaced existing container")
        require(keys.read_bytes() == original, "credentials changed on restart")
        status(token)
        docker("rm", "-f", name)
        keys.unlink()
        launch(b"Restore")
        require(not keys.exists(), "regenerated key for existing data")
        keys.write_bytes(original)
        launch()
        status(token)
        print("PASS fresh start, repeat, restart, credential protection and recreation")
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", name + "-data", check=False)
        docker("image", "rm", name + ":local", check=False)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        main(Path(tmp))
