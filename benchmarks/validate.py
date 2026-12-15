#!/usr/bin/env python3
"""Check saved benchmark summaries against their declared workload, offline."""

import argparse
import json
import math
from pathlib import Path


def validate(report):
    params = report["parameters"]
    errors = []

    def check(ok, message):
        if not ok:
            errors.append(f"{name} {message}")

    def clean(row, label):
        fields = ["reconnects"]
        if label.startswith("sweep") or label == "sustained":
            fields += ["failures", "connect_retries"]
        # Older reports did not instrument these passes.
        if "image_built" not in report and label in ("phases", "warmup", "sustained"):
            fields.remove("reconnects")
        for field in fields:
            check(row.get(field) == 0, f"{label} nonzero or missing {field}")
        check("aborted" not in row, f"{label} aborted")

    def sample(row, label, expected):
        if label != "warm":
            clean(row, label)
        check(row["count"] == expected and expected > 0, f"{label} count")
        times = [row.get(key, -1) for key in ("min_ms", "median_ms", "p95_ms", "p99_ms", "max_ms")]
        check(all(math.isfinite(t) and t >= 0 for t in times) and times == sorted(times),
              f"{label} latency percentiles")

    def rate(row, label, seconds, count):
        # Wall time is rounded to milliseconds and throughput to tenths.
        rps = row["throughput_rps"]
        check(seconds > 0 and count > 0 and rps > 0 and
              abs(rps * seconds - count) <= 0.0005 * rps + 0.05 * seconds + 0.001,
              f"{label} inconsistent throughput")

    def check_load(load):
        clean(load, "sustained")
        check(load["workers"] == params["sustained_workers"] and
              load["seconds"] >= params["sustained_seconds"], "sustained workload")
        check(load["memory_samples"] > 0 and load["memory_peak_mib"] is not None and
              load["cpu_mean_pct"] is not None, "missing container stats")
        rate(load, "sustained", load["seconds"], load["requests"])

    targets = set(report["gateways"])
    full = {"kalgateway", "bifrost", "litellm", "portkey"}
    if targets not in ({"kalgateway"}, full) or set(report.get("targets", targets)) != targets:
        errors.append("incomplete or unexpected gateway set")
    if report.get("edge") and (targets != {"kalgateway"} or params["sweep_workers"] != [1, 4, 8]):
        errors.append("unexpected edge workload")
    if report.get("mode") == "warm":
        if targets != full or report.get("edge") or report.get("monitor"):
            errors.append("warm comparison requires all four default gateways")
        if (params["levels"] != [8, 64, 256] or params["seconds"] != 10 or
                params["warmup_per_client"] != 3 or params["load_processes_max"] != 8):
            errors.append("unexpected warm workload")
        for name, target in [("upstream", report["upstream"]), *report["gateways"].items()]:
            check([r["workers"] for r in target["warm"]] == params["levels"], "warm levels")
            for row in target["warm"]:
                sample(row, "warm", row["count"])
                check(row["wall_s"] >= params["seconds"] and row["processes"] == 8 and
                      0 < row["min_calls_per_worker"] * row["workers"] <= row["count"],
                      "missing clients or incomplete duration")
                rate(row, "warm", row["wall_s"], row["count"])
            if name == "kalgateway":
                usage, proxy = target["usage_at_end"], target["proxy_at_end"]
                check(proxy["profile"] == "balanced" and proxy["access_log_every"] == 100 and
                      proxy["max_in_flight"] is None and proxy["upstreams"]["limit"] == 0,
                      "unexpected warm proxy settings")
                check(usage["recording"] and usage["dropped"] == 0, "warm usage loss")
                check(proxy["overloaded"] == 0 and proxy["access_logs_dropped"] == 0,
                      "overload or access log loss")
        return errors
    for name, target in [("upstream", report["upstream"]), *report["gateways"].items()]:
        sample(target["sequential"], "sequential", params["sequential_requests"])
        sample(target["sequential_new_connection"], "new connection", params["new_connection_requests"])
        clean(target["phases"], "phases")
        check(target["phases"]["count"] == params["phase_requests"], "phase count")
        for key, size in (("request_1kb", 1024), ("request_32kb", 32768),
                          ("request_512kb", 524288), ("response_256kb", 262144)):
            row = target["payloads"][key]
            sample(row, key, params["payload_requests"])
            field = "response_bytes" if key.startswith("response") else "body_bytes"
            check(row[field] >= size, f"{key} too small")
        check([row["workers"] for row in target["sweep"]] == params["sweep_workers"], "sweep levels")
        for row in target["sweep"]:
            workers = row["workers"]
            n = max(params["sweep_min_per_connection"], params["sweep_requests"] // workers)
            label = f"sweep at {workers}"
            check(row["requests_per_worker"] == n, f"{label} workload")
            sample(row, label, n * workers)
            rate(row, label, row["wall_s"], row["count"])
        if name == "upstream":
            if "targets" in report or "sustained" in target:
                check_load(target["sustained"])
            continue
        if report.get("monitor"):
            check(report.get("edge") and target.get("monitoring_at_end") ==
                  {"scope": True, "watch": True, "window_minutes": 5}, "monitoring disabled or misconfigured")
        if report.get("edge"):
            edge = target["proxy_at_end"]
            check(edge["max_in_flight"] == 8 and edge["max_body_bytes"] == 1048576 and
                  edge["read_timeout_ms"] == 60000 and edge["overloaded"] == 0, "edge limits")
        if name == "kalgateway" or "usage_at_end" in target:
            check(target["usage_at_end"]["recording"] and target["usage_at_end"]["dropped"] == 0,
                  "usage disabled or events dropped")
        curve = target["warmup_curve"]
        clean(curve, "warmup")
        check(len(curve["calls"]) == params["warmup_curve_calls"], "warmup count")
        check_load(target["sustained"])
    return errors


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path)
    failed = False
    for path in parser.parse_args().files:
        try:
            report = json.loads(path.read_text())
            issues = validate(report)
        except (ValueError, KeyError, TypeError, OSError, ZeroDivisionError) as exc:
            issues = [f"invalid report: {exc}"]
        failed |= bool(issues)
        print(path, " | ".join(issues) if issues else "recorded checks passed")
    raise SystemExit(int(failed))
