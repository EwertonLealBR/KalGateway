"""Repeat process-to-ready measurements with a fresh store and finer polling."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import tempfile
import time
import urllib.request

from concurrency import ports, process


def sample(binary):
    with tempfile.TemporaryDirectory() as tmp:
        proxy, control, metrics = ports()
        path = Path(tmp, "bench.yaml")
        path.write_text(json.dumps({"store": {"url": "file:" + tmp + "/bench.db"},
                                    "proxy": {"addr": proxy}, "control": {"addr": control},
                                    "metrics": {"addr": metrics}, "log_level": "info",
                                    "snapshot": {"poll_interval_ms": 100}}))
        admin = secrets.token_hex(32)
        env = dict(os.environ, KALGATEWAY_ADMIN_TOKEN=admin, KALGATEWAY_MASTER_KEY=secrets.token_hex(32))
        env.pop("KALGATEWAY_LOG", None)
        req = urllib.request.Request("http://" + control + "/admin/v1/status",
                                     headers={"Authorization": "Bearer " + admin})
        with open(os.devnull, "wb") as sink:
            start = time.monotonic()
            with process([binary, "--config", path], stdout=sink, env=env) as gateway:
                while gateway.poll() is None and time.monotonic() - start < 10:
                    try:
                        with urllib.request.urlopen(req, timeout=5) as response:
                            if json.load(response)["ready"]:
                                return 1000 * (time.monotonic() - start)
                    except OSError:
                        pass
                    time.sleep(.001)
                raise RuntimeError("gateway did not become ready")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    order = ["baseline", "candidate"]
    hashes = {k: hashlib.sha256(getattr(args, k).read_bytes()).hexdigest() for k in order}
    pairs = [{k: sample(getattr(args, k)) for k in (order if i % 2 == 0 else order[::-1])}
             for i in range(30)]
    args.output.write_text(json.dumps({"sha256": hashes, "ready_ms": pairs}, indent=2) + "\n")
