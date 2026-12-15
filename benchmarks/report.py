#!/usr/bin/env python3
"""Refresh or check the measured tables. Interpretations require manual review."""

import argparse
import json
from pathlib import Path
from statistics import median

import burst

from validate import validate

ROOT = Path(__file__).resolve().parent.parent
NAMES = ["KalGateway", "LiteLLM", "Portkey", "Bifrost", "Upstream alone"]


def table(targets, rows):
    lines = ["| Metric | " + " | ".join(NAMES) + " |", "|---|" + "---:|" * len(NAMES)]
    for label, path, unit, digits in rows:
        values = []
        for target in targets:
            value = target
            for key in path.split("."):
                if isinstance(value, list):
                    value = value[int(key)]
                else:
                    value = value.get(key) if value else None
            values.append(value)
        gateways = [v for v in values[:-1] if v is not None]
        best = (max if unit == " rps" else min)(gateways)
        cells = []
        for index, value in enumerate(values):
            if value is None:
                cells.append("—")
                continue
            cell = f"{value:,.{digits}f}{unit}"
            if index < len(gateways) and value == best and unit != " bytes":
                cell = f"**{cell}**"
            cells.append(cell)
        lines.append("| " + label + " | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def load_record(filename):
    report = json.loads((ROOT / "benchmarks" / filename).read_text())
    errors = validate(report)
    if errors:
        raise SystemExit(filename + "\n" + "\n".join(errors))
    return report


def verify_suite(report, warm, control, watch):
    if (report.get("edge") or report.get("mode") == "warm" or
            set(report["gateways"]) != set(warm["gateways"]) or warm.get("mode") != "warm"):
        raise ValueError("expected a full comparison and a warm competition run")
    for sample in (warm, control, watch):
        if (sample["upstream_image_id"] != report["upstream_image_id"] or
                sample["parameters"]["request"] != report["parameters"]["request"] or
                sample["tree"] != report["tree"] or
                any(sample["machine"][field] != report["machine"][field]
                    for field in ("platform", "machine", "cpu", "cpus", "docker"))):
            raise ValueError("machine, build inputs, request or upstream changed between runs")
        for name, gateway in sample["gateways"].items():
            if gateway["image_id"] != report["gateways"][name]["image_id"]:
                raise ValueError(f"mixed Docker image IDs for {name}")
    for sample, enabled in ((control, False), (watch, True)):
        proxy = sample["gateways"]["kalgateway"]["proxy_at_end"]
        if (not sample["edge"] or sample["monitor"] != enabled or
                proxy.get("profile") != "edge"):
            raise ValueError("expected matching edge runs with monitoring off and on")


def edge_table(control, watch):
    lines = [
        "| Configuration | Median | p95 | p99 | Sustained at 8 | Idle memory | Sampled peak |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for label, name, record in [("Both off", "control", control), ("Scope and Watch on", "watch", watch)]:
        gateway = record["gateways"]["kalgateway"]
        latency, load = gateway["sequential"], gateway["sustained"]
        lines.append(
            f"| [{label}](benchmarks/edge-{name}.json) | {latency['median_ms']:.3f} ms | "
            f"{latency['p95_ms']:.3f} ms | {latency['p99_ms']:.3f} ms | "
            f"{load['throughput_rps']:,.0f} rps | {gateway['memory_rest_mib']:.1f} MiB | "
            f"{load['memory_peak_mib']:.1f} MiB |")
    return "\n".join(lines)


def relative_table(report, warm):
    names = ("KalGateway", "Bifrost", "Portkey", "LiteLLM")
    lines = ["| Metric | " + " | ".join(names) + " |", "|---|" + "---:|" * len(names)]

    def group(title):
        lines.append(f"| **{title}** |" + " |" * len(names))

    def row(label, source, metric, unit="ms"):
        values = [metric(source["gateways"][name.lower()]) for name in names]
        if any(value <= 0 for value in values):
            raise ValueError(f"relative comparison requires positive values for {label}")
        baseline = values[names.index("LiteLLM")]
        ratios = [v / baseline if unit == "rps" else baseline / v for v in values]
        best = max(ratios)
        precision = {"ms": 3, "s": 3, "MiB": 1, "rps": 1}[unit]
        cells = []
        for name, ratio, value in zip(names, ratios, values):
            digits = 2 if ratio < 1 else 1
            cell = "1×" if name == "LiteLLM" else f"{ratio:.{digits}f}×"
            if ratio == best:
                cell = f"**{cell}**"
            cells.append(f"{cell}<br>({value:,.{precision}f} {unit})")
        lines.append("| " + label + " | " + " | ".join(cells) + " |")

    group("Response speed")
    for stat in ("median", "p95", "p99"):
        label = "Median" if stat == "median" else stat
        row(f"{label} latency", report, lambda g: g["sequential"][f"{stat}_ms"])
    row("Cold start", report, lambda g: g["cold_start_s"], "s")
    row("256 KiB response", report, lambda g: g["payloads"]["response_256kb"]["median_ms"])

    for title, metric, unit in (("Sustained throughput", "throughput_rps", "rps"),
                               ("Tail latency under load (p99)", "p99_ms", "ms")):
        group(title)
        for i, clients in enumerate(warm["parameters"]["levels"]):
            row(f"{clients} clients", warm, lambda g: g["warm"][i][metric], unit)

    group("Resource efficiency")
    row("Idle memory", report, lambda g: g["memory_rest_mib"], "MiB")
    row("Loaded memory", report, lambda g: g["sustained"]["memory_peak_mib"], "MiB")
    row("CPU per request", report, lambda g: g["sustained"]["cpu_ms_per_request"])

    group("Burst throughput")
    for i, clients in enumerate(report["parameters"]["sweep_workers"]):
        if clients in (64, 256):
            row(f"{clients} connections", report, lambda g: g["sweep"][i]["throughput_rps"], "rps")
    return "\n".join(lines)


def sections(report, warm, control, watch):
    verify_suite(report, warm, control, watch)
    def ordered(record):
        return [record["gateways"][k.lower()] for k in NAMES[:-1]] + [record["upstream"]]

    targets = [dict(base, warm=timed["warm"]) for base, timed in zip(ordered(report), ordered(warm))]
    levels = report["parameters"]["sweep_workers"]
    assert levels == [1, 4, 16, 64, 256] and report["parameters"]["sustained_workers"] == 8
    rows = [
        ("Median latency", "sequential.median_ms", " ms", 3),
        ("p95 latency", "sequential.p95_ms", " ms", 3),
        ("p99 latency", "sequential.p99_ms", " ms", 3),
        ("Cold start", "cold_start_s", " s", 3),
        ("Memory at rest", "memory_rest_mib", " MiB", 1),
        ("Sampled peak under load", "sustained.memory_peak_mib", " MiB", 1),
        ("CPU per request", "sustained.cpu_ms_per_request", " ms", 3),
        ("Sustained, 8 connections", "sustained.throughput_rps", " rps", 0),
        ("256 KiB response, median", "payloads.response_256kb.median_ms", " ms", 3),
        ("64 warm connections, 10 s", "warm.1.throughput_rps", " rps", 0),
        ("64 warm connections, p99", "warm.1.p99_ms", " ms", 3),
        ("256 warm connections, 10 s", "warm.2.throughput_rps", " rps", 0),
        ("256 warm connections, p99", "warm.2.p99_ms", " ms", 3),
        ("64 new connections, burst p99", "sweep.3.p99_ms", " ms", 3),
        ("256 new connections, burst rate", "sweep.4.throughput_rps", " rps", 0),
    ]
    sequential = [
        ("Sequential median", "sequential.median_ms", " ms", 3),
        ("Sequential p95", "sequential.p95_ms", " ms", 3),
        ("Sequential p99", "sequential.p99_ms", " ms", 3),
        ("Slowest of 500", "sequential.max_ms", " ms", 3),
        ("Cold start", "cold_start_s", " s", 3),
        ("Memory at rest", "memory_rest_mib", " MiB", 1),
        ("Sampled peak at 8 clients", "sustained.memory_peak_mib", " MiB", 1),
        ("CPU per request", "sustained.cpu_ms_per_request", " ms", 3),
        ("Throughput at 8 clients", "sustained.throughput_rps", " rps", 0),
    ]
    startup = [
        ("First successful call", "first_call_ms", " ms", 3),
        ("Next call", "warmup_curve.first_ms", " ms", 3),
        ("Tenth warm-up call", "warmup_curve.tenth_ms", " ms", 3),
        ("Last 10 warm-ups, median", "warmup_curve.median_last_10_ms", " ms", 3),
        ("New connection, median", "sequential_new_connection.median_ms", " ms", 3),
        ("Headers, median", "phases.headers_median_ms", " ms", 3),
        ("Body complete, median", "phases.complete_median_ms", " ms", 3),
        ("p99 / median", "sequential.tail_ratio", "×", 2),
    ]
    payloads = []
    for key, label in [("request_1kb", "1 KiB prompt"), ("request_32kb", "32 KiB prompt"),
                       ("request_512kb", "512 KiB prompt"), ("response_256kb", "256 KiB response")]:
        for stat in ("median", "p99"):
            payloads.append((f"{label}, {stat}", f"payloads.{key}.{stat}_ms", " ms", 3))
    payloads.append(("Large response with JSON", "payloads.response_256kb.response_bytes", " bytes", 0))
    sweep = []
    for i, n in enumerate(levels):
        label = f"{n} connection" + ("s" if n > 1 else "")
        sweep.extend([(label, f"sweep.{i}.throughput_rps", " rps", 0),
                      (label + ", p99", f"sweep.{i}.p99_ms", " ms", 3)])
    warmed = []
    for i, count in enumerate(warm["parameters"]["levels"]):
        warmed.append((f"{count} clients, throughput", f"warm.{i}.throughput_rps", " rps", 0))
        for metric in ("median", "p95", "p99"):
            warmed.append((f"{count} clients, {metric}", f"warm.{i}.{metric}_ms", " ms", 3))
    builds = ["| Gateway | Version | Docker image ID (prefix) | Image size |", "|---|---|---|---:|"]
    for name, g in zip(NAMES, targets[:-1]):
        version = g["version"].split(" (sha256:")[0]
        builds.append(f"| {name} | {version} | `{g['image_id'][:19]}` | {g['image_bytes']/2**20:,.1f} MiB |")
    return {"relative": relative_table(report, warm),
            "comparison": table(targets, rows), "startup": table(targets, startup),
            "sequential": table(targets, sequential),
            "warm": table(targets, warmed), "edge": edge_table(control, watch),
            "payloads": table(targets, payloads), "sweep": table(targets, sweep),
            "builds": "\n".join(builds)}


def verify_probe(report, data, internal):
    burst.validate(data)
    if data["internal"] != internal or data["upstream"] != ("rust" if internal else "python"):
        raise ValueError("burst probe network or fixture does not match its label")
    if not internal and (data["upstream_image_id"] != report["upstream_image_id"]
                         or data["tuning"] or data["queue_wait_ms"] is not None):
        raise ValueError("host burst must use the comparison fixture and default settings")
    if any(data["machine"][key] != report["machine"][key]
           for key in ("platform", "machine", "cpu", "cpus", "docker")):
        raise ValueError("burst probe machine differs from comparison")
    for target in ("kalgateway", "bifrost"):
        if target in data and data[target]["image_id"] != report["gateways"][target]["image_id"]:
            raise ValueError(f"mixed gateway images for {target} in burst reports")


def burst_sections(report):
    folder = ROOT / "benchmarks" / "burst"
    docker = ["| Path | Bursts | Burst rps | Slowest request | Warm rps | Warm p99 |",
              "|---|---:|---:|---:|---:|---:|"]
    phases = ["| Path | TCP connect p99 | First call p99 | Reused connection p99 |",
              "|---|---:|---:|---:|"]
    for label, file in (("Host 1", "host"), ("Host 2", "host-competition"),
                        ("Docker network", "internal")):
        data = json.loads((folder / f"{file}.json").read_text())
        verify_probe(report, data, file == "internal")
        targets = [("direct", "direct"), ("kalgateway", "KalGateway")]
        if "bifrost" in data:
            targets.append(("bifrost", "Bifrost"))
        for target, name in targets:
            rows, warm = data[target]["bursts"], data[target]["warm"]
            docker.append(f"| [{label}](benchmarks/burst/{file}.json), {name} | {len(rows)} | "
                          f"{median(r['rps'] for r in rows):,.0f} | "
                          f"{max(r['requests']['max_ms'] for r in rows):,.3f} ms | "
                          f"{warm['throughput_rps']:,.0f} | {warm['p99_ms']:.3f} ms |")
            timings = [median(r[key]["p99_ms"] for r in rows) for key in ("connect", "first", "reused")]
            phases.append(f"| {label}, {name} | " + " | ".join(f"{t:.3f} ms" for t in timings) + " |")
    caption = ("The next table gives the median of each burst’s p99. The first call starts "
               "after TCP setup. The other 19 calls reuse the connection. These percentiles "
               "describe different requests and cannot be added.")
    return {"bursts": "\n".join([*docker, "", caption, "", *phases])}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    report = load_record("results.json")
    blocks = sections(report, load_record("warm.json"), load_record("edge-control.json"),
                      load_record("edge-watch.json"))
    blocks.update(burst_sections(report))
    for name in ("README.md", "benchmarks_results.md"):
        path = ROOT / name
        original = text = path.read_text()
        for key, block in blocks.items():
            if (name == "README.md") != (key == "comparison"):
                continue
            start, end = f"<!-- {key}:start -->", f"<!-- {key}:end -->"
            left = text.index(start) + len(start)
            text = text[:left] + "\n" + block + "\n" + text[text.index(end, left):]
        if args.check and text != original:
            raise SystemExit(f"Stale tables in {name}. Run python3 benchmarks/report.py")
        if not args.check:
            path.write_text(text)


if __name__ == "__main__":
    main()
