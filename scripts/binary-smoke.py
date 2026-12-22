"""Validate the extracted archive on the native host without Docker."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request


def check(archive):
    digest = Path(str(archive) + ".sha256").read_text().split()[0]
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise SystemExit("checksum mismatch")
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run(["tar", "-xzf", archive, "-C", folder], check=True)
        home = Path(folder) / archive.name.removesuffix(".tar.gz")
        binary = home / "kalgateway"
        version = subprocess.check_output([binary, "--version"], text=True).strip()
        if version != "kalgateway " + archive.name.split("-")[1][1:]:
            raise SystemExit("version mismatch")
        config = home / "kalgateway.yaml"
        data = config.read_text()
        with socket.socket() as a, socket.socket() as b, socket.socket() as c:
            for sock, default in zip((a, b, c), (8000, 8001, 9100)):
                sock.bind(("127.0.0.1", 0))
                data = data.replace(f"127.0.0.1:{default}", f"127.0.0.1:{sock.getsockname()[1]}")
            api, control = [f"http://127.0.0.1:{s.getsockname()[1]}" for s in (a, b)]
        config.write_text(data)
        token = secrets.token_hex(32)
        env = dict(os.environ, KALGATEWAY_ADMIN_TOKEN=token, KALGATEWAY_MASTER_KEY=secrets.token_hex(32))
        with subprocess.Popen([binary], cwd=home, env=env, stdout=subprocess.DEVNULL) as server:
            try:
                for _ in range(150):
                    try:
                        with urllib.request.urlopen(api + "/readyz", timeout=2):
                            break
                    except OSError:
                        if server.poll() is not None:
                            raise SystemExit("gateway exited")
                        time.sleep(.1)
                else:
                    raise SystemExit("readiness timeout")
                with urllib.request.urlopen(control + "/console/", timeout=5) as response:
                    if b"/console/assets/" not in response.read():
                        raise SystemExit("missing embedded console")
                login = urllib.request.Request(control + "/admin/v1/status")
                try:
                    urllib.request.urlopen(login, timeout=5)
                    raise SystemExit("anonymous login accepted")
                except urllib.error.HTTPError as error:
                    if error.code != 401:
                        raise
                login.add_header("Authorization", "Bearer " + token)
                with urllib.request.urlopen(login, timeout=5) as response:
                    status = json.load(response)
                    if not status["ready"] or status["identity"]["role"] != "admin":
                        raise SystemExit("console login failed")
            finally:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()
                    raise
    print("PASS", version, "checksum, version, readiness, embedded console, login")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
