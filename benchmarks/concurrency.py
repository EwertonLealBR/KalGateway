"""Compare release binaries over warm, fixed-duration loopback HTTP calls."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import secrets
import signal
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.request


@contextmanager
def process(command, **kwargs):
    with subprocess.Popen(command, **kwargs) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.send_signal(signal.SIGTERM)
                try:
                    child.wait(15)
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise


def ports():
    with socket.socket() as a, socket.socket() as b, socket.socket() as c:
        for sock in (a, b, c):
            sock.bind(("127.0.0.1", 0))
        return [f"127.0.0.1:{sock.getsockname()[1]}" for sock in (a, b, c)]


def ps(pid):
    rss, clock = subprocess.check_output(
        ["ps", "-o", "rss=,time=", "-p", str(pid)], text=True).split()
    duration = 0
    for part in clock.split(":"):
        duration = duration * 60 + float(part)
    return int(rss), duration


def sample(args, upstream, build, workers, workload):
    load_args = [str(workers), str(args.seconds), "--workload", workload, "--chunks", str(args.chunks)]
    if build == "direct":
        command = [args.driver, "load", f"http://{upstream}/v1/chat/completions", *load_args]
        result = json.loads(subprocess.check_output(command, timeout=args.seconds + 130,
                            env=dict(os.environ, BENCH_CALLER_KEY="")))
        result.update(build=build, workload=workload, dropped=None, access_logs_dropped=None)
        return result
    with tempfile.TemporaryDirectory(prefix="kal-perf-") as tmp:
        proxy, control, metrics = ports()
        admin = secrets.token_hex(32)
        config = {"store": {"url": "file:" + tmp + "/bench.db"},
                  "proxy": {"addr": proxy}, "control": {"addr": control},
                  "metrics": {"addr": metrics}, "snapshot": {"poll_interval_ms": 100},
                  "log_level": args.log_level}
        if workload == "journal":
            config["usage"] = {"journal_dir": tmp + "/journal"}
        if workload == "limits":
            config["proxy"]["persistent_limits"] = True
        if args.shared_tuning:
            config["proxy"].update(args.shared_tuning)
        if build == "candidate" and args.tuning:
            config["proxy"].update(args.tuning)
        path = Path(tmp, "bench.yaml")
        path.write_text(json.dumps(config))
        env = dict(os.environ, KALGATEWAY_ADMIN_TOKEN=admin,
                   KALGATEWAY_MASTER_KEY=secrets.token_hex(32))
        env.pop("KALGATEWAY_LOG", None)
        start = time.monotonic()
        with process([getattr(args, build), "--config", path], stdout=subprocess.DEVNULL,
                     env=env) as gateway:
            def api(route, data=None):
                req = urllib.request.Request(
                    "http://" + control + "/admin/v1/" + route,
                    data=None if data is None else json.dumps(data).encode(),
                    headers={"Authorization": "Bearer " + admin, "Content-Type": "application/json"})
                with urllib.request.urlopen(req, timeout=5) as response:
                    return json.load(response)

            while True:
                try:
                    if api("status")["ready"]:
                        break
                except OSError:
                    pass
                if gateway.poll() is not None or time.monotonic() - start > 10:
                    raise RuntimeError("gateway failed to start")
                time.sleep(.005)
            ready_ms = 1000 * (time.monotonic() - start)
            api("provider-keys", {"name": "loop", "provider": "openai_compatible",
                                  "base_url": f"http://{upstream}/v1", "api_key": "test-only"})
            guardrails = []
            if workload == "guardrail":
                rule = {"name": "sensitive", "matcher": "keyword", "pattern": "secret", "action": "block"}
                api("resources/guardrail", {"name": "scan", "spec": {"input": [rule], "output": [rule]}})
                guardrails.append("scan")
            api("resources/model", {"name": "bench", "spec": {"provider_key": "loop", "guardrails": guardrails,
                "upstream_model": "local", "pricing": {"input_micros_per_1k": 1, "output_micros_per_1k": 2}}})
            caller = {"name": "client", "allowed_models": ["bench"]}
            if workload == "limits":
                api("resources/limit_policy", {"name": "limit", "spec": {
                    "requests_per_minute": 100000000, "tokens_per_minute": 1000000000}})
                caller["limit_policy"] = "limit"
            key = api("api-keys", caller)
            if workload == "budget":
                for scope in ("agent", "team"):
                    api("resources/budget", {"name": scope, "spec": {"scope": scope,
                        "caller_key_ids": [key["id"]], "daily_micros": 1000000000}})
            deadline = time.monotonic() + 15
            while True:
                status = api("status")
                if status["runtime"]["caller_keys"] and status["runtime"]["revision"] == api("changes")["revision"]:
                    break
                if time.monotonic() > deadline:
                    raise RuntimeError("configuration not loaded")
                time.sleep(.02)
            rest, cpu = ps(gateway.pid)
            peak = rest
            command = [args.driver, "load", f"http://{proxy}/v1/chat/completions", *load_args]
            with process(command, stdout=subprocess.PIPE, text=True,
                         env=dict(os.environ, BENCH_CALLER_KEY=key["key"])) as load:
                deadline = time.monotonic() + args.seconds + 130
                while load.poll() is None:
                    if time.monotonic() > deadline:
                        raise TimeoutError("load timed out")
                    peak = max(peak, ps(gateway.pid)[0])
                    time.sleep(.2)
                if load.returncode:
                    raise RuntimeError("load failed")
                result = json.loads(load.stdout.read())
            used = ps(gateway.pid)[1] - cpu
            status = api("status")
            usage = status["usage"]
            result["access_logs_dropped"] = status["proxy"].get("access_logs_dropped", 0)
            result.update(build=build, workload=workload, ready_ms=ready_ms,
                          rest_kib=rest, peak_kib=peak, dropped=usage["dropped"],
                          cpu_us=used * 1e6 / (result["ok"] + 3 * workers))
        if gateway.returncode:
            raise RuntimeError("gateway did not exit cleanly")
        return result


def compare(rows):
    groups = {}
    for row in rows:
        groups.setdefault((row["workload"], row["workers"]), {}).setdefault(row["build"], []).append(row)
    summary = []
    for (workload, workers), cases in groups.items():
        if not all(name in cases for name in ("baseline", "candidate")):
            continue
        changes = {}
        for metric in ("rps", "p50_us", "p95_us", "p99_us", "p999_us", "cpu_us", "rest_kib", "peak_kib", "ready_ms"):
            ratios = [c[metric] / b[metric] for b, c in zip(cases["baseline"], cases["candidate"])
                      if b[metric] > 0]
            if ratios:
                changes[metric] = round(100 * (statistics.median(ratios) - 1), 2)
        flags = [k for k, v in changes.items() if (v < -5 if k == "rps" else v > 5)]
        summary.append(dict(workload=workload, workers=workers, paired_delta_pct=changes, review=flags))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", default="target/release/examples/concurrency")
    parser.add_argument("--baseline")
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--levels", type=int, nargs="+", default=[1, 8, 16, 32, 64, 128, 256, 512, 1024])
    parser.add_argument("--workloads", nargs="+", default=["chat"],
                        choices=["chat", "large", "stream", "budget", "limits", "journal", "guardrail"])
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--delay-ms", type=int, default=0)
    parser.add_argument("--direct", action="store_true", help="include the fixture without a gateway")
    parser.add_argument("--chunks", type=int, default=32)
    parser.add_argument("--first-chunk-ms", type=int, default=40)
    parser.add_argument("--chunk-delay-ms", type=int, default=10)
    parser.add_argument("--cooldown", type=float, default=0,
                        help="seconds between samples for hosts with a small ephemeral port range")
    parser.add_argument("--log-level", default="info")
    parser.add_argument("--shared-tuning", type=json.loads, help="proxy settings used by both builds")
    parser.add_argument("--tuning", type=json.loads, help="candidate proxy settings as JSON")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--strict", action="store_true", help="fail for median paired regressions above 5%")
    args = parser.parse_args()
    if min(args.seconds, args.repeats, *args.levels) <= 0 or max(args.levels) > 4096:
        parser.error("use positive durations, repeats and 1–4096 workers")
    if args.delay_ms < 0 or args.cooldown < 0:
        parser.error("delay and cooldown must be nonnegative")
    if not 1 <= args.chunks <= 10000 or min(args.first_chunk_ms, args.chunk_delay_ms) < 0:
        parser.error("use 1–10000 chunks and nonnegative stream delays")
    if args.direct and args.workloads != ["stream"]:
        parser.error("--direct requires --workloads stream")
    if args.strict and not args.baseline:
        parser.error("--strict requires a baseline")
    for tuning in (args.tuning, args.shared_tuning):
        if tuning is not None and not isinstance(tuning, dict):
            parser.error("provide proxy settings as a JSON object")
        if tuning and "addr" in tuning:
            parser.error("the benchmark binds only to loopback")
    order = ["baseline", "candidate"] if args.baseline else ["candidate"]
    rows = []
    report = {"machine": platform.platform(), "seconds": args.seconds, "delay_ms": args.delay_ms,
              "log_level": args.log_level, "tuning": args.tuning, "shared_tuning": args.shared_tuning, "rows": rows,
              "cooldown": args.cooldown, "repeats": args.repeats, "levels": args.levels,
              "workloads": args.workloads, "complete": False,
              "sha256": {k: hashlib.sha256(Path(getattr(args, k)).read_bytes()).hexdigest()
                         for k in order + ["driver"]}}
    if args.direct:
        order.insert(0, "direct")
    report.update(chunks=args.chunks, first_chunk_ms=args.first_chunk_ms,
                  chunk_delay_ms=args.chunk_delay_ms, cpus=os.cpu_count())
    with process([args.driver, "upstream", "--delay-ms", str(args.delay_ms),
                  "--chunks", str(args.chunks), "--first-chunk-ms", str(args.first_chunk_ms),
                  "--chunk-delay-ms", str(args.chunk_delay_ms)],
                 stdout=subprocess.PIPE, text=True) as backend:
        upstream = backend.stdout.readline().strip()
        for workload in args.workloads:
            for level in args.levels:
                for i in range(args.repeats):
                    for build in (order if i % 2 == 0 else order[::-1]):
                        if rows and args.cooldown:
                            time.sleep(args.cooldown)
                        result = sample(args, upstream, build, level, workload)
                        rows.append(dict(result, repeat=i+1))
                        print(workload, level, i+1, build, round(result["rps"]), "rps",
                              result["p99_us"], "us p99", result["dropped"], "dropped", flush=True)
                        report["comparison"] = compare(rows)
                        args.output.write_text(json.dumps(report, indent=2) + "\n")
    if any(r["errors"] or r["refused"] or r["dropped"] or r["access_logs_dropped"] for r in rows):
        raise SystemExit("invalid runs: errors, refusals, dropped usage or access logs")
    report["complete"] = True
    args.output.write_text(json.dumps(report, indent=2) + "\n")
    if args.strict and any(case["review"] for case in report["comparison"]):
        raise SystemExit("performance regression requires review")


if __name__ == "__main__":
    main()
