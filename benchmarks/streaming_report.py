"""Regenerate the local streaming and buffered control measurements."""
import argparse
from collections import Counter
import json
import math
from statistics import median

from concurrency_report import HERE, LABELS, validate as validate_buffered

START = "<!-- streaming:start -->"
END = "<!-- streaming:end -->"
LEVELS = [8, 64, 256]


def validate(stream, buffered, startup):
    validate_buffered(buffered)
    if not stream["complete"] or stream["levels"] != LEVELS or stream["workloads"] != ["stream"]:
        raise ValueError("incomplete stream run")
    if buffered["levels"] != LEVELS or buffered["workloads"] != ["chat"]:
        raise ValueError("missing buffered control")
    if (stream["chunks"], stream["first_chunk_ms"], stream["chunk_delay_ms"], stream["delay_ms"]) != (32, 40, 10, 0):
        raise ValueError("unexpected fixture")
    for key in ["cpus", "machine", "log_level", "shared_tuning", "tuning"]:
        if stream[key] != buffered[key]:
            raise ValueError("mismatched environments")
    hashes = buffered["sha256"]
    if (stream["sha256"] != {k: hashes[k] for k in ("driver", "candidate")} or
            startup["sha256"] != {k: hashes[k] for k in ("baseline", "candidate")}):
        raise ValueError("different binaries")
    if len(startup["ready_ms"]) != 30 or any(
            not 0 < pair[k] < 10000 for pair in startup["ready_ms"] for k in ("baseline", "candidate")):
        raise ValueError("invalid readiness check")
    expected = Counter((clients, build, i) for clients in LEVELS for build in ("direct", "candidate")
                       for i in range(1, stream["repeats"] + 1))
    if not expected or Counter((r["workers"], r["build"], r["repeat"]) for r in stream["rows"]) != expected:
        raise ValueError("unpaired samples")
    for row in stream["rows"]:
        if row["workload"] != "stream" or row["failed"] != row["errors"] + row["refused"] or row["failed"]:
            raise ValueError("failed streams")
        loss = None if row["build"] == "direct" else 0
        if row["dropped"] != loss or row["access_logs_dropped"] != loss:
            raise ValueError("lost events")
        if (row["ok"] <= 0 or row["elapsed_s"] < stream["seconds"] or
                not math.isclose(row["ok"] / row["elapsed_s"], row["rps"])):
            raise ValueError("invalid sample")
        previous = (0, 0)
        for rank in (50, 95, 99):
            first, total = row[f"ttft_p{rank}_us"], row[f"p{rank}_us"]
            if not (previous[0] <= first <= total and previous[1] <= total <= row["max_us"]
                    and math.isfinite(total)):
                raise ValueError("inconsistent percentiles")
            previous = first, total


def load():
    return [json.loads((HERE / "streaming" / (name + ".json")).read_text())
            for name in ("ttft", "buffered", "startup")]


def tables(stream, buffered, startup):
    validate(stream, buffered, startup)
    lines = [START, f"Streaming · {stream['repeats']} pairs × {stream['seconds']} seconds per path",
             "", "| Clients | Path | First p50 | p95 | p99 | Total p50 | p95 | p99 | rps | Failed | Usage drops |",
             "|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"]
    for n in LEVELS:
        for build, label in (("candidate", "KalGateway"), ("direct", "Direct")):
            rows = [r for r in stream["rows"] if r["workers"] == n and r["build"] == build]
            values = [median(r[f"{prefix}p{p}_us"] for r in rows) / 1000
                      for prefix in ("ttft_", "") for p in (50, 95, 99)]
            times = " | ".join(f"{v:.2f}" for v in values)
            drops = "—" if build == "direct" else sum(r["dropped"] for r in rows)
            lines.append(f"| {n} | {label} | {times} | {median(r['rps'] for r in rows):.1f} | "
                         f"{sum(r['failed'] for r in rows)} | {drops} |")
    lines.extend(["", f"Buffered control · {buffered['repeats']} pairs × {buffered['seconds']} seconds per build",
                  "", "| Clients | v0.1.0 rps | Candidate rps | Paired rps | Paired p99 | Paired CPU | Regressions over 5% |",
                  "|---:|---:|---:|---:|---:|---:|---|"])
    for case in buffered["comparison"]:
        n, d = case["workers"], case["paired_delta_pct"]
        rates = [median(r["rps"] for r in buffered["rows"] if r["workers"] == n and r["build"] == name)
                 for name in ("baseline", "candidate")]
        flags = ", ".join(f"{LABELS[k]} {d[k]:+.2f}%" for k in case["review"]) or "—"
        lines.append(f"| {n} | {rates[0]:,.0f} | {rates[1]:,.0f} | {d['rps']:+.2f}% | "
                     f"{d['p99_us']:+.2f}% | {d['cpu_us']:+.2f}% | {flags} |")
    pairs = startup["ready_ms"]
    delta = 100 * (median(p["candidate"] / p["baseline"] for p in pairs) - 1)
    lines.extend(["", f"Startup follow-up · Median time to readiness was {median(p['baseline'] for p in pairs):.2f} ms "
                  f"for v0.1.0 and {median(p['candidate'] for p in pairs):.2f} ms for the candidate "
                  f"({delta:+.2f}% median paired change).", END])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    path = HERE.parent / "benchmarks_results.md"
    before = path.read_text()
    after = before[:before.index(START)] + tables(*load()) + before[before.index(END) + len(END):]
    if args.check:
        if after != before:
            raise SystemExit("Regenerate with python3 benchmarks/streaming_report.py")
    else:
        path.write_text(after)
