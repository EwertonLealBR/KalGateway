"""Validate native paired runs and regenerate the native section of the benchmark report."""
import argparse
from collections import Counter
import json
import math
from pathlib import Path
from statistics import median

from concurrency import compare

HERE = Path(__file__).resolve().parent
START = "<!-- paired:start -->"
END = "<!-- paired:end -->"
LABELS = {"ready_ms": "startup", "rest_kib": "idle RSS", "peak_kib": "peak RSS",
          "cpu_us": "CPU", "rps": "rps", "p50_us": "p50", "p95_us": "p95",
          "p99_us": "p99", "p999_us": "p99.9"}


def validate(report):
    if not report.get("complete"):
        raise ValueError("incomplete run")
    rows = report["rows"]
    expected = Counter((workload, workers, i, build)
                       for workload in report["workloads"] for workers in report["levels"]
                       for i in range(1, report["repeats"] + 1)
                       for build in ("baseline", "candidate"))
    actual = Counter((r["workload"], r["workers"], r["repeat"], r["build"]) for r in rows)
    if not rows or actual != expected:
        raise ValueError("missing or extra samples")
    for row in rows:
        if any(row[k] != 0 for k in ("refused", "errors", "dropped", "access_logs_dropped")):
            raise ValueError("errors or loss in timed sample")
        if row["ok"] <= 0 or row["elapsed_s"] < report["seconds"]:
            raise ValueError("invalid duration or response count")
        if not math.isclose(row["rps"], row["ok"] / row["elapsed_s"], rel_tol=1e-9):
            raise ValueError("incorrect throughput")
        latencies = [row[k] for k in ("p50_us", "p95_us", "p99_us", "p999_us", "max_us")]
        if latencies != sorted(latencies) or row["peak_kib"] < row["rest_kib"]:
            raise ValueError("inconsistent latency or RSS")
        if not all(math.isfinite(row[k]) and row[k] >= 0 for k in LABELS):
            raise ValueError("invalid metric")
    if compare(rows) != report["comparison"]:
        raise ValueError("paired deltas or review flags do not match")


def tables(paths):
    throughput = [
        "| Workload | Clients | Pairs × seconds | Reference rps | Release rps | Paired rps | Reference p99 | Release p99 | Paired p99 |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    detail = [
        "| Workload | Clients | p50 | p95 | p99.9 | CPU µs/call | Paired CPU | Peak MiB | Review above 5% |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    records = []
    builds = None
    for path in paths:
        report = json.loads(path.read_text())
        validate(report)
        if builds and builds != report["sha256"]:
            raise ValueError("binaries changed across published samples")
        builds = report["sha256"]
        for case in report["comparison"]:
            workload, level = case["workload"], case["workers"]
            records.append((workload != "chat", workload, level, path, report, case))
    if not records:
        raise ValueError("no paired runs")
    for _, workload, level, path, report, case in sorted(records):
        rows = [r for r in report["rows"] if r["workload"] == workload and r["workers"] == level]

        def value(metric, build="candidate"):
            return median(r[metric] for r in rows if r["build"] == build)

        label = {"queued": "16 provider slots", "default": "No provider cap",
                 "budget": "Agent and team budgets"}.get(path.stem, workload)
        link = f"[{label}](benchmarks/{path.relative_to(HERE).as_posix()})"
        delta = case["paired_delta_pct"]
        throughput.append(
            f"| {link} | {level:,} | {report['repeats']} × {report['seconds']} | {value('rps', 'baseline'):,.0f} | "
            f"{value('rps'):,.0f} | {delta['rps']:+.1f}% | {value('p99_us', 'baseline')/1000:.3f} | "
            f"{value('p99_us')/1000:.3f} | {delta['p99_us']:+.1f}% |")
        review = ", ".join(LABELS[k] for k in case["review"]) or "—"
        detail.append(
            f"| {label} | {level:,} | {value('p50_us')/1000:.3f} | {value('p95_us')/1000:.3f} | "
            f"{value('p999_us')/1000:.3f} | {value('cpu_us'):.1f} | {delta['cpu_us']:+.1f}% | "
            f"{value('peak_kib')/1024:.1f} | {review} |")
    caption = "Release latency in milliseconds, process CPU per call and sampled peak resident memory"
    return "\n".join([START, *throughput, "", caption, "", *detail, END])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    path = HERE.parent / "benchmarks_results.md"
    before = path.read_text()
    section = tables(sorted((HERE / "concurrency").glob("*.json")))
    after = before[:before.index(START)] + section + before[before.index(END) + len(END):]
    if args.check:
        if after != before:
            raise SystemExit("Run python3 benchmarks/concurrency_report.py to update the tables")
    else:
        path.write_text(after)


if __name__ == "__main__":
    main()
