"""Isolate client TCP setup, first request and reused connections in a synchronized burst."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import json
import math
from pathlib import Path
import tempfile
import time

import run


def group(job):
    port, headers, workers, calls = job

    def client(_):
        try:
            run._warm_barrier.wait(timeout=60)
            begin = time.perf_counter()
            conn = run.connect(port, timeout=30)
            connected = time.perf_counter()
            try:
                samples = [run._checked_call(conn, headers) for _ in range(calls)]
                return connected - begin, [row[0] for row in samples], samples[-1][1]
            finally:
                conn.close()
        except Exception:
            run._warm_barrier.abort()
            raise

    with ThreadPoolExecutor(max_workers=workers) as threads:
        return list(threads.map(client, range(workers)))


def burst(port, headers, workers=256, calls=20):
    ctx = run.load_context()
    n = run.split_processes(workers)
    clock = ctx.RawValue("d", 0)
    barrier = ctx.Barrier(workers, action=partial(run._start_clock, clock))
    with ctx.Pool(n, initializer=run._warm_init, initargs=(barrier, clock)) as pool:
        groups = pool.map(group, [(port, headers, workers // n, calls)] * n)
    clients = [c for batch in groups for c in batch]
    seconds = max(c[2] for c in clients) - clock.value
    run.require(len(clients) == workers and all(len(c[1]) == calls for c in clients),
                "incomplete burst")
    return dict(wall_s=seconds, rps=workers * calls / seconds,
                connect=run.summarize([c[0] for c in clients]),
                first=run.summarize([c[1][0] for c in clients]),
                reused=run.summarize([v for c in clients for v in c[1][1:]]),
                requests=run.summarize([v for c in clients for v in c[1]]))


class Gateway(run.KalGateway):
    def run_args(self):
        args = super().run_args()
        if self.override:
            args[-1:] = ["-v", self.override + ":/etc/kalgateway/bench.json:ro",
                         self.image, "--config", "/etc/kalgateway/bench.json"]
        return args


def status(expected=0):
    deadline = time.monotonic() + 10
    while True:
        counters, written = read_status()
        if written >= expected:
            return counters, written
        run.require(time.monotonic() < deadline, f"usage writer stalled at {written}/{expected}")
        time.sleep(.05)


def read_status():
    code, state = run.admin("GET", "/admin/v1/status")
    run.require(code == 200, "missing gateway counters")
    proxy = state["proxy"]
    run.require(state["usage"]["recording"] and not state["usage"]["dropped"]
                and not proxy["access_logs_dropped"] and not proxy["overloaded"]
                and not proxy["upstreams"]["refused"], f"loss during burst: usage={state['usage']} proxy={proxy}")
    return proxy["upstreams"], state["usage"]["written"]


def measure(port, headers, warm):
    return run.measure_warm(port, headers, 256, 10) if warm else burst(port, headers)


def internal_probe(gateway, headers, warm):
    # Resolve the target before starting the clock. Use the same functions
    # inside the private Docker network without the host port forwarder.
    host = gateway.container if gateway else run.UPSTREAM_CONTAINER
    port = gateway.container_port if gateway else 8000
    code = """
import burst, functools, json, run, socket, sys
run.connect = functools.partial(run.connect, host=socket.gethostbyname(sys.argv[1]))
print(json.dumps(burst.measure(int(sys.argv[2]), json.loads(sys.argv[3]), sys.argv[4] == 'warm')))
"""
    return json.loads(run.docker(
        "run", "--rm", "--network", run.NETWORK, "-v", run.BENCH + ":/bench:ro",
        "-w", "/bench", run.UPSTREAM_IMAGE, "python3", "-c", code, host, str(port),
        json.dumps(headers), "warm" if warm else "burst").stdout)


def probe(gateway, repeats, warm, internal):
    if gateway:
        headers, port = gateway.prepare(), gateway.port
    else:
        headers, port = {"Content-Type": "application/json"}, run.UPSTREAM_PORT

    def test(timed):
        return internal_probe(gateway, headers, timed) if internal else measure(port, headers, timed)

    rows = []
    total = 0
    for _ in range(repeats):
        if gateway:
            run.cold_start(gateway, headers)
        before, written = status(1) if isinstance(gateway, Gateway) else ({}, 0)
        row = test(False)
        if before:
            after, total = status(written + row["requests"]["count"])
            row["usage_written"] = total - written
            run.require(row["usage_written"] == row["requests"]["count"], "unexpected usage total")
            row["admission"] = {k: after[k] - before[k] for k in
                                ("queued", "wait_us", "observations", "response_us") if k in after}
        print(gateway.key if gateway else "direct", round(row["rps"]), "rps",
              "TCP/first/reused max ms", *(row[k]["max_ms"] for k in ("connect", "first", "reused")),
              row.get("admission", {}), flush=True)
        rows.append(row)
    result = {"bursts": rows}
    if warm:
        result["warm"] = test(True)
        print("warm", result["warm"], flush=True)
        if isinstance(gateway, Gateway):
            expected = result["warm"]["count"] + 3 * 256
            _, final = status(total + expected)
            run.require(final - total == expected, "unexpected warm usage total")
            result["warm"]["usage_written"] = final - total
    if gateway:
        result["image_id"] = run.docker("inspect", "--format", "{{.Image}}", gateway.container).stdout.strip()
        run.docker("rm", "-f", gateway.container)
    return result


def validate(data):
    workers, calls = data["workers"], data["calls"]
    count = workers * calls
    repeats = len(data["direct"]["bursts"])
    run.require(repeats > 0 and workers == 256 and calls == 20, "unexpected burst workload")
    def check_times(stats, name):
        times = [stats[k] for k in ("min_ms", "median_ms", "p95_ms", "p99_ms", "max_ms")]
        run.require(all(math.isfinite(t) and t >= 0 for t in times) and times == sorted(times),
                    f"invalid {name} latency")

    for label in ("direct", "kalgateway", "bifrost") if "bifrost" in data else ("direct", "kalgateway"):
        target = data[label]
        run.require(len(target["bursts"]) == repeats, "missing burst")
        for row in target["bursts"]:
            run.require(row["wall_s"] > 0 and abs(row["rps"] * row["wall_s"] - count) < .001,
                        "invalid burst rate")
            for key, expected in (("connect", workers), ("first", workers),
                                  ("reused", count - workers), ("requests", count)):
                stats = row[key]
                check_times(stats, key)
                run.require(stats["count"] == expected, f"invalid {key} measurement")
            if label == "kalgateway":
                run.require(row["usage_written"] == count, "incomplete usage")
                if data["tuning"].get("upstreams", {}).get("bench-upstream"):
                    run.require(row["admission"].get("observations") == count, "missing observations")
        if "warm" in data["direct"]:
            warm = target["warm"]
            check_times(warm, "warm")
            run.require(warm["workers"] == workers and warm["min_calls_per_worker"] > 0
                        and warm["count"] >= workers * warm["min_calls_per_worker"]
                        and warm["wall_s"] >= 10 and
                        abs(warm["throughput_rps"] * warm["wall_s"] - warm["count"])
                        <= .0005 * warm["throughput_rps"] + .05 * warm["wall_s"] + .001,
                        "incomplete warm run")
            if label == "kalgateway":
                run.require(warm["usage_written"] == warm["count"] + run.WARM_CALLS * workers,
                            "incomplete warm usage")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--rust-image")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--tuning", type=json.loads, default={})
    parser.add_argument("--internal", action="store_true")
    parser.add_argument("--queue-wait-ms", type=int)
    parser.add_argument("--warm", action="store_true")
    parser.add_argument("--bifrost", action="store_true")
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if args.out.resolve() in {p.resolve() for p in Path(run.BENCH).glob("*.json")}:
        parser.error("use a separate output file for burst probes")
    if args.repeats < 1 or not isinstance(args.tuning, dict) or "addr" in args.tuning:
        parser.error("use positive repeats and a proxy settings object without addr")
    kal = Gateway()
    kal.image = args.image
    targets = [kal] + ([run.Bifrost()] if args.bifrost else [])
    with tempfile.TemporaryDirectory(dir=run.REPO) as tmp, run.network(targets):
        kal.override = None
        if args.tuning or args.queue_wait_ms is not None:
            config = {"store": {"url": "file:/var/lib/kalgateway/kalgateway.db"},
                      "proxy": dict(args.tuning, addr="0.0.0.0:8000"), "control": {"addr": "0.0.0.0:8001"}}
            if args.queue_wait_ms is not None:
                config["usage"] = {"queue_wait_ms": args.queue_wait_ms}
            path = Path(tmp, "bench.json")
            path.write_text(json.dumps(config))
            kal.override = str(path)
        run.start_upstream(args.rust_image)
        data = dict(machine=run.machine(), tuning=args.tuning, internal=args.internal,
                    queue_wait_ms=args.queue_wait_ms, workers=256, calls=20,
                    upstream="rust" if args.rust_image else "python",
                    upstream_image_id=run.docker("inspect", "--format", "{{.Image}}",
                                                 run.UPSTREAM_CONTAINER).stdout.strip())
        for gateway in [None, *targets]:
            data[gateway.key if gateway else "direct"] = probe(gateway, args.repeats, args.warm, args.internal)
        validate(data)
        args.out.write_text(json.dumps(data, indent=2) + "\n")


if __name__ == "__main__":
    main()
