#!/usr/bin/env python3
"""Compare KalGateway, LiteLLM, Portkey and Bifrost on performance, in containers.

All four gateways run on one Docker network in front of the same stand-in
upstream, and are driven by the same client with the same request body. What
is measured is each gateway's own work: the upstream answers instantly, so
no provider latency is in these numbers.

    python3 benchmarks/run.py [--no-build] [--keep] [--out benchmarks/results.json]

Standard library only. Exit status 0 means every measurement was taken.
"""

import argparse
from contextlib import contextmanager
import hashlib
import http.client
import json
import math
import multiprocessing
import os
import platform
import shutil
import socket
import statistics
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from upstream import LARGE_RESPONSE_BYTES, LARGE_RESPONSE_MARKER
from validate import validate

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BENCH = os.path.join(REPO, "benchmarks")

NETWORK = "kalgateway-bench-net"
UPSTREAM_CONTAINER = "kalgateway-bench-upstream"
UPSTREAM_PORT = 18080
UPSTREAM_IMAGE = "python:3.13-slim"

PATH = "/v1/chat/completions"

def prompt_body(text):
    return json.dumps(
        {"model": "bench-model", "messages": [{"role": "user", "content": text}]}
    ).encode()


BODY = prompt_body("hello")
PAYLOADS = {
    "request_1kb": prompt_body("x" * 1024),
    "request_32kb": prompt_body("x" * (32 * 1024)),
    "request_512kb": prompt_body("x" * (512 * 1024)),
    "response_256kb": prompt_body(LARGE_RESPONSE_MARKER),
}

WARMUP = 50
SEQUENTIAL = 500
NEW_CONNECTION_REQUESTS = 250
PHASE_REQUESTS = 200
PHASE_WARMUP = 20
PAYLOAD_REQUESTS = 200
PAYLOAD_WARMUP = 20
WARMUP_CURVE = 50

# The concurrency sweep holds about the same number of requests at every level,
# with a floor per connection so a high level still runs long enough to be
# more than connection setup.
SWEEP_WORKERS = (1, 4, 16, 64, 256)
SWEEP_REQUESTS = 2000
SWEEP_MIN_PER_CONNECTION = 20
# One Python process cannot drive hundreds of connections: the interpreter lock
# becomes the bottleneck. The load is spread over processes instead.
MAX_PROCESSES = 8

# The loaded pass holds a steady load for a fixed time rather than a fixed
# request count, so every gateway carries it for the same duration.
MEMORY_WORKERS = 8
LOAD_SECONDS = 10.0
REST_SAMPLES = 3
REST_GAP_SECONDS = 1.0

MASTER_KEY = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
ADMIN_TOKEN = "bench-admin-token"
CONTROL_PORT = 18001
# Bifrost rejects a virtual key whose value does not carry its own prefix and
# generates a different one instead, so the value is fixed here and in
# benchmarks/gateways/bifrost.json.
BIFROST_VIRTUAL_KEY = "sk-bf-bench-vk"


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], capture_output=True, text=True)
    if check and result.returncode != 0:
        raise SystemExit(
            "docker " + " ".join(args) + " failed:\n" + result.stdout + result.stderr
        )
    return result


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def call_once(conn, path, headers, body):
    """One request on an open connection. Returns the status and the seconds it took."""
    start = time.perf_counter()
    conn.request("POST", path, body=body, headers=headers)
    response = conn.getresponse()
    response.read()
    return response.status, time.perf_counter() - start


def connect(port, timeout=60, host="127.0.0.1"):
    """A connection with Nagle off.

    The client writes headers and body separately. With Nagle on, the body
    waits for the peer's delayed acknowledgement, which adds tens of
    milliseconds that belong to the client, not to the gateway.
    """
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    conn.connect()
    conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return conn


def request(conn, path, headers, body):
    """One request on an open connection, reconnecting once if the server hung up.

    Returns the status, total seconds including a retry, and whether a
    reconnect was needed. Reconnects are counted and reported: a gateway that
    closes connections is paying for that, and the number belongs in the result.
    """
    start = time.perf_counter()
    # http.client also reconnects silently after an explicit Connection: close.
    reconnect = conn.sock is None
    try:
        if reconnect:
            conn.connect()
        status, elapsed = call_once(conn, path, headers, body)
        if not reconnect:
            return status, elapsed, False
    except (http.client.HTTPException, OSError):
        conn.close()
        conn.connect()
        status, _ = call_once(conn, path, headers, body)
    return status, time.perf_counter() - start, True


def answer_bytes(port, headers, body):
    """How many bytes one answer to this body carries.

    The payload passes are named after the request they send, so the size of
    the answer is recorded with them: a pass that claims a large response has
    to show that it received one.
    """
    conn = connect(port, timeout=120)
    try:
        conn.request("POST", PATH, body=body, headers=headers)
        response = conn.getresponse()
        raw = response.read()
        require(response.status == 200, "a payload probe answered " + str(response.status))
        try:
            content = json.loads(raw)["choices"][0]["message"]["content"]
        except (ValueError, KeyError, IndexError, TypeError):
            raise SystemExit("payload probe did not return a chat completion")
        expected = "x" * LARGE_RESPONSE_BYTES if body == PAYLOADS["response_256kb"] else "ok"
        require(content == expected, "payload probe returned unexpected completion content")
        return len(raw)
    finally:
        conn.close()


def percentile(ordered, p):
    if not ordered:
        return 0.0
    index = max(0, min(len(ordered) - 1, math.ceil(p / 100 * len(ordered)) - 1))
    return ordered[index]


def summarize(latencies):
    ordered = sorted(latencies)
    if not ordered:
        return {"count": 0}
    median = statistics.median(ordered)
    p99 = percentile(ordered, 99)
    return {
        "count": len(ordered),
        "median_ms": round(median * 1000, 3),
        "p95_ms": round(percentile(ordered, 95) * 1000, 3),
        "p99_ms": round(p99 * 1000, 3),
        "tail_ratio": round(p99 / median, 2) if median > 0 else None,
        "mean_ms": round(statistics.fmean(ordered) * 1000, 3),
        "min_ms": round(ordered[0] * 1000, 3),
        "max_ms": round(ordered[-1] * 1000, 3),
    }


def measure_sequential(
    port, headers, count, body=BODY, warmup=WARMUP, strict=True, new_connection=False
):
    """One request at a time.

    With new_connection the client opens a connection per request, which
    isolates connection setup from the gateway's per-request work. With
    strict off, a refusal ends the pass and is reported instead of stopping
    the run.
    """
    statuses = {}
    latencies = []
    reconnects = 0
    shared = None if new_connection else connect(port, timeout=120)
    try:
        for phase, total in (("warm-up", warmup), ("measured", count)):
            for _ in range(total):
                if new_connection:
                    # The connect is part of the cost this pass exists to
                    # measure, so it is inside the timed span.
                    started = time.perf_counter()
                    conn = connect(port, timeout=120)
                    try:
                        status, _, reconnected = request(conn, PATH, headers, body)
                    finally:
                        conn.close()
                    elapsed = time.perf_counter() - started
                else:
                    status, elapsed, reconnected = request(shared, PATH, headers, body)
                if status != 200:
                    statuses[str(status)] = statuses.get(str(status), 0) + 1
                    message = "a %s call answered %s" % (phase, status)
                    if strict:
                        raise SystemExit(message)
                    return {
                        "count": len(latencies),
                        "aborted": message,
                        "statuses": statuses,
                        "body_bytes": len(body),
                    }
                reconnects += 1 if reconnected else 0
                if phase == "measured":
                    latencies.append(elapsed)
    finally:
        if shared is not None:
            shared.close()

    result = summarize(latencies)
    result["reconnects"] = reconnects
    result["body_bytes"] = len(body)
    return result


def measure_phases(port, headers, count):
    """When the response headers arrive, against when the body is complete."""
    conn = connect(port, timeout=120)
    try:
        reconnects = 0
        for _ in range(PHASE_WARMUP):
            status, _, retried = request(conn, PATH, headers, BODY)
            reconnects += retried
            require(status == 200, "a warm-up call answered " + str(status))
        header_times = []
        total_times = []
        for _ in range(count):
            reconnects += conn.sock is None
            start = time.perf_counter()
            conn.request("POST", PATH, body=BODY, headers=headers)
            response = conn.getresponse()
            headers_done = time.perf_counter() - start
            response.read()
            total = time.perf_counter() - start
            require(response.status == 200, "a measured call answered " + str(response.status))
            header_times.append(headers_done)
            total_times.append(total)
    finally:
        conn.close()

    return {
        "count": count,
        "reconnects": reconnects,
        "headers_median_ms": round(statistics.median(header_times) * 1000, 3),
        "complete_median_ms": round(statistics.median(total_times) * 1000, 3),
        "body_median_ms": round(
            statistics.median(t - h for t, h in zip(total_times, header_times)) * 1000, 3
        ),
    }


def measure_warmup_curve(port, headers, count):
    """Every one of the first calls after a cold start, recorded separately."""
    conn = connect(port, timeout=120)
    try:
        latencies = []
        reconnects = 0
        for _ in range(count):
            status, elapsed, retried = request(conn, PATH, headers, BODY)
            reconnects += retried
            require(status == 200, "a warm-up-curve call answered " + str(status))
            latencies.append(elapsed)
    finally:
        conn.close()

    tail = latencies[-10:]
    return {
        "reconnects": reconnects,
        "calls": [round(value * 1000, 3) for value in latencies],
        "first_ms": round(latencies[0] * 1000, 3),
        "tenth_ms": round(latencies[min(9, len(latencies) - 1)] * 1000, 3),
        "last_ms": round(latencies[-1] * 1000, 3),
        "median_last_10_ms": round(statistics.median(tail) * 1000, 3),
    }


def open_connection(port, lock, failures, retries, attempts=2):
    """A connection for one load worker, or None with the reason recorded.

    Hundreds of connections can overflow a listen backlog, and the reset that
    follows is transient: it costs one retry, and only a second failure is
    counted. It must never end the run, which would throw away every pass
    measured before it. A retry that succeeds is recorded in `retries`, so a
    level that needed one cannot be read as a clean pass.
    """
    for attempt in range(attempts):
        try:
            conn = connect(port, timeout=120)
        except OSError as err:
            if attempt == attempts - 1:
                with lock:
                    failures.append(str(err))
                return None
            with lock:
                retries.append(str(err))
            time.sleep(0.05)
        else:
            return conn
    return None


def _load_process(job):
    """One load process: a few connections, each running its own requests."""
    port, headers, connections, per_connection, body = job
    latencies = []
    failures = []
    reconnects = []
    retries = []
    lock = threading.Lock()

    def worker():
        conn = open_connection(port, lock, failures, retries)
        if conn is None:
            return
        local = []
        for _ in range(per_connection):
            try:
                status, elapsed, reconnected = request(conn, PATH, headers, body)
            except (http.client.HTTPException, OSError) as err:
                with lock:
                    failures.append(str(err))
                continue
            if status != 200:
                with lock:
                    failures.append(str(status))
                continue
            if reconnected:
                with lock:
                    reconnects.append(1)
            local.append(elapsed)
        conn.close()
        with lock:
            latencies.extend(local)

    with ThreadPoolExecutor(max_workers=connections) as pool:
        for _ in pool.map(lambda _: worker(), range(connections)):
            pass
    return latencies, failures, reconnects, retries


def load_context():
    methods = multiprocessing.get_all_start_methods()
    # Forking a threaded host can leave locks held by vanished threads.
    if threading.active_count() == 1 and "fork" in methods:
        return multiprocessing.get_context("fork")
    return multiprocessing.get_context("spawn")


def split_processes(workers):
    """The most processes that divide the worker count, up to the cap."""
    for count in range(min(MAX_PROCESSES, workers), 0, -1):
        if workers % count == 0:
            return count
    return 1


def measure_concurrent(port, headers, workers, per_worker, body=BODY):
    latencies = []
    failures = []
    reconnects = []
    retries = []

    processes = split_processes(workers)
    connections = workers // processes
    jobs = [(port, headers, connections, per_worker, body)] * processes

    start = time.perf_counter()
    with load_context().Pool(processes) as pool:
        outputs = pool.map(_load_process, jobs)
    wall = time.perf_counter() - start

    for part_latencies, part_failures, part_reconnects, part_retries in outputs:
        latencies.extend(part_latencies)
        failures.extend(part_failures)
        reconnects.extend(part_reconnects)
        retries.extend(part_retries)

    result = summarize(latencies)
    result["workers"] = workers
    result["processes"] = processes
    result["requests_per_worker"] = per_worker
    result["wall_s"] = round(wall, 3)
    result["throughput_rps"] = round(len(latencies) / wall, 1) if wall > 0 else 0.0
    result["failures"] = len(failures)
    result["reconnects"] = len(reconnects)
    result["connect_retries"] = len(retries)
    return result


def sweep(port, headers, levels_to_run):
    levels = []
    for workers in levels_to_run:
        per_connection = max(SWEEP_MIN_PER_CONNECTION, SWEEP_REQUESTS // workers)
        levels.append(measure_concurrent(port, headers, workers, per_connection))
    return levels


def parse_size(text):
    """Docker's memory figures, as MiB."""
    text = text.strip()
    for unit, factor in (
        ("GiB", 1024.0),
        ("MiB", 1.0),
        ("KiB", 1.0 / 1024),
        ("GB", 1e9 / 1048576),
        ("MB", 1e6 / 1048576),
        ("kB", 1e3 / 1048576),
        ("B", 1.0 / 1048576),
    ):
        if text.endswith(unit):
            try:
                return round(float(text[: -len(unit)]) * factor, 1)
            except ValueError:
                return None
    return None


def parse_percent(text):
    text = text.strip().rstrip("%")
    try:
        return round(float(text), 1)
    except ValueError:
        return None


def stats_sample(container):
    """Memory in MiB and CPU in percent, from one docker stats reading."""
    out = docker(
        "stats", "--no-stream", "--format", "{{.MemUsage}}|{{.CPUPerc}}", container,
        check=False,
    ).stdout.strip()
    if "|" not in out:
        return None, None
    memory, cpu = out.split("|", 1)
    return parse_size(memory.split("/")[0]), parse_percent(cpu)


def rest_sample(container):
    """Memory and CPU of a process that is up but idle."""
    memory = []
    cpu = []
    for index in range(REST_SAMPLES):
        if index:
            time.sleep(REST_GAP_SECONDS)
        mem_value, cpu_value = stats_sample(container)
        if mem_value is not None:
            memory.append(mem_value)
        if cpu_value is not None:
            cpu.append(cpu_value)
    return {
        "memory_mib": max(memory) if memory else None,
        "cpu_pct": round(statistics.fmean(cpu), 1) if cpu else None,
        "samples": len(memory),
    }


def measure_sustained_load(port, headers, container, workers, seconds):
    """Hold a steady load for a fixed time and record peak memory and CPU.

    Memory and CPU are sampled by a separate thread while the workers run.
    This pass is kept apart from the latency passes so that sampling cannot
    disturb them.
    """
    stop = threading.Event()
    memory = []
    cpu = []
    counts = []
    reconnects = []
    failures = []
    retries = []
    lock = threading.Lock()

    def sampler():
        while not stop.is_set():
            mem_value, cpu_value = stats_sample(container)
            if mem_value is not None:
                memory.append(mem_value)
            if cpu_value is not None:
                cpu.append(cpu_value)
            time.sleep(0.25)

    def worker():
        conn = open_connection(port, lock, failures, retries)
        if conn is None:
            return
        done = 0
        reopens = 0
        while not stop.is_set():
            try:
                status, _, retried = request(conn, PATH, headers, BODY)
                reopens += retried
            except (http.client.HTTPException, OSError) as err:
                with lock:
                    failures.append(str(err))
                continue
            if status != 200:
                with lock:
                    failures.append(str(status))
                continue
            done += 1
        conn.close()
        with lock:
            counts.append(done)
            reconnects.append(reopens)

    sampler_thread = threading.Thread(target=sampler, daemon=True)
    sampler_thread.start()
    start = time.perf_counter()
    threads = [threading.Thread(target=worker) for _ in range(workers)]
    for thread in threads:
        thread.start()
    time.sleep(seconds)
    stop.set()
    for thread in threads:
        thread.join()
    wall = time.perf_counter() - start
    sampler_thread.join()

    total = sum(counts)
    cpu_mean = statistics.fmean(cpu) if cpu else None
    # Docker reports CPU as a percentage of one core, so the mean over the
    # window is CPU-seconds per second.
    cpu_seconds = cpu_mean / 100 * wall if cpu_mean is not None else None
    return {
        "workers": workers,
        "seconds": round(wall, 3),
        "requests": total,
        "reconnects": sum(reconnects),
        "throughput_rps": round(total / wall, 1) if wall > 0 else 0.0,
        "failures": len(failures),
        "connect_retries": len(retries),
        "memory_peak_mib": max(memory) if memory else None,
        "memory_samples": len(memory),
        "cpu_mean_pct": round(cpu_mean, 1) if cpu_mean is not None else None,
        "cpu_peak_pct": max(cpu) if cpu else None,
        "cpu_seconds": round(cpu_seconds, 2) if cpu_seconds is not None else None,
        "cpu_ms_per_request": (
            round(cpu_seconds * 1000 / total, 3) if cpu_seconds is not None and total else None
        ),
    }


def image_size_bytes(image):
    out = docker(
        "image", "inspect", image, "--format", "{{.Size}}", check=False
    ).stdout.strip()
    return int(out) if out.isdigit() else None


def app_size_bytes(container, command):
    out = docker("exec", container, "sh", "-c", command, check=False).stdout.strip()
    for line in out.splitlines():
        parts = line.split()
        if parts and parts[0].isdigit():
            return int(parts[0])
    return None


def start_container(gateway):
    docker(
        "run", "-d",
        "--name", gateway.container,
        "--network", NETWORK,
        "-p", "127.0.0.1:%d:%d" % (gateway.port, gateway.container_port),
        *gateway.run_args(),
    )


def cold_start(gateway, headers):
    """A fresh container to its first successful call.

    Returns the seconds from starting the container to that call, and the
    seconds the call itself took.
    """
    docker("rm", "-f", gateway.container, check=False)
    start = time.perf_counter()
    start_container(gateway)
    deadline = start + 300
    while time.perf_counter() < deadline:
        try:
            conn = connect(gateway.port, timeout=5)
            status, elapsed = call_once(conn, PATH, headers, BODY)
            conn.close()
            if status == 200:
                return {
                    "cold_start_s": round(time.perf_counter() - start, 3),
                    "first_call_ms": round(elapsed * 1000, 3),
                }
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.05)
    raise SystemExit(gateway.label + " never answered a call")


def admin(method, path, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", CONTROL_PORT, timeout=30)
    payload = json.dumps(body).encode() if body is not None else None
    headers = {"Authorization": "Bearer " + ADMIN_TOKEN}
    if payload is not None:
        headers["Content-Type"] = "application/json"
    conn.request(method, path, body=payload, headers=headers)
    response = conn.getresponse()
    text = response.read().decode()
    conn.close()
    try:
        return response.status, json.loads(text) if text else None
    except ValueError:
        return response.status, None


def wait_for(description, probe, timeout=120.0, interval=0.25):
    """Poll until the probe reports ready. A probe that cannot connect is not ready."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            value = probe()
        except (OSError, http.client.HTTPException):
            value = None
        if value:
            return value
        time.sleep(interval)
    raise SystemExit("timed out waiting for " + description)


def require_running(container):
    """Fail with the container's logs if it did not stay up."""
    time.sleep(1.0)
    state = docker(
        "inspect", "-f", "{{.State.Status}}", container, check=False
    ).stdout.strip()
    if state == "running":
        return
    logs = docker("logs", container, check=False)
    raise SystemExit(
        container + " is " + (state or "missing") + ", not running:\n"
        + logs.stdout[-2000:] + logs.stderr[-2000:]
    )


def measure_target(port, headers, container=None, levels=SWEEP_WORKERS):
    """Every pass that does not need a container's own lifecycle."""
    entry = {
        "sequential": measure_sequential(port, headers, SEQUENTIAL),
        "sequential_new_connection": measure_sequential(
            port, headers, NEW_CONNECTION_REQUESTS, new_connection=True
        ),
        "phases": measure_phases(port, headers, PHASE_REQUESTS),
        "payloads": {
            name: dict(
                measure_sequential(
                    port, headers, PAYLOAD_REQUESTS, body=body,
                    warmup=PAYLOAD_WARMUP, strict=False,
                ),
                response_bytes=answer_bytes(port, headers, body),
            )
            for name, body in PAYLOADS.items()
        },
    }
    if container:
        entry["sustained"] = measure_sustained_load(
            port, headers, container, MEMORY_WORKERS, LOAD_SECONDS
        )
        entry["memory_loaded_mib"] = entry["sustained"]["memory_peak_mib"]
    # The sweep runs last: hundreds of connections leave a gateway in a state
    # that would disturb the latency passes.
    entry["sweep"] = sweep(port, headers, levels)
    return entry


class Gateway:
    key = ""
    label = ""
    image = ""
    container = ""
    port = 0
    container_port = 0

    def run_args(self):
        return [self.image]

    def headers(self):
        raise NotImplementedError

    def prepare(self):
        """Leave the configuration in place and return the headers a call needs."""
        return self.headers()

    def version(self):
        return ""

    def app_size_command(self):
        return None

    def app_size_label(self):
        return ""


class KalGateway(Gateway):
    key = "kalgateway"
    label = "KalGateway"
    image = "kalgateway:bench"
    container = "kalgateway-bench-gw"
    port = 18000
    container_port = 8000
    volume = "kalgateway-bench-data"
    caller_key = ""

    def __init__(self, edge=False, monitor=False):
        self.edge = edge
        self.monitor = monitor
        self.config = Path(REPO) / "deploy" / "edge.yaml"

    def prepare_monitor(self):
        # The runner owns the network before this scratch config is written.
        text = self.config.read_text() + "\nscope: {enabled: true}\nwatch: {enabled: true}\n"
        self.config = Path(REPO) / "target" / "benchmark-monitor.yaml"
        self.config.parent.mkdir(exist_ok=True)
        self.config.write_text(text)

    def run_args(self):
        args = [
            "-p", "127.0.0.1:%d:8001" % CONTROL_PORT,
            "-v", self.volume + ":/var/lib/kalgateway",
            "-e", "KALGATEWAY_MASTER_KEY=" + MASTER_KEY,
            "-e", "KALGATEWAY_ADMIN_TOKEN=" + ADMIN_TOKEN,
        ]
        if self.monitor:
            args.extend(["-e", "KALGATEWAY_SCOPE_TOKEN=scope-bench-local-only"])
        if self.edge:
            args.extend([
                "--cpus", "1", "--memory", "256m", "--memory-swap", "256m",
                "--read-only", "--tmpfs", "/tmp:size=16m,noexec,nosuid,nodev",
                "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "-v", str(self.config) + ":/etc/kalgateway/edge.yaml:ro",
                self.image, "--config", "/etc/kalgateway/edge.yaml",
            ])
        else:
            args.append(self.image)
        return args

    def prepare(self):
        # The configuration lives in the database on the volume, so it is
        # written once here and survives the restart the cold start measures.
        start_container(self)
        require_running(self.container)
        wait_for(
            "the control API",
            lambda: admin("GET", "/livez")[0] == 200,
        )
        status, _ = admin(
            "POST",
            "/admin/v1/provider-keys",
            {
                "name": "bench-upstream",
                "provider": "openai_compatible",
                "base_url": "http://" + UPSTREAM_CONTAINER + ":8000/v1",
                "api_key": "sk-bench",
            },
        )
        require(status == 201, "the provider key was refused: " + str(status))
        status, _ = admin(
            "POST",
            "/admin/v1/resources/model",
            {
                "name": "bench-model",
                "spec": {"provider_key": "bench-upstream", "upstream_model": "bench-model"},
            },
        )
        require(status == 201, "the model was refused: " + str(status))
        status, body = admin(
            "POST", "/admin/v1/api-keys", {"name": "bench", "allowed_models": ["bench-model"]}
        )
        require(status == 201 and body, "the caller key was refused: " + str(status))
        self.caller_key = body["key"]

        def models_listed():
            conn = connect(self.port, timeout=10)
            conn.request(
                "GET", "/v1/models", headers={"Authorization": "Bearer " + self.caller_key}
            )
            response = conn.getresponse()
            text = response.read().decode()
            conn.close()
            if response.status != 200:
                return None
            data = json.loads(text).get("data", [])
            return [item["id"] for item in data]

        wait_for("the model to load", lambda: models_listed() == ["bench-model"], timeout=60)
        docker("rm", "-f", self.container, check=False)
        return self.headers()

    def headers(self):
        return {
            "Content-Type": "application/json",
            "Authorization": "Bearer " + self.caller_key,
        }

    def version(self):
        out = docker("run", "--rm", self.image, "--version", check=False).stdout.strip()
        return out or "unknown"

    def app_size_command(self):
        return "du -sb /usr/local/bin/kalgateway"

    def app_size_label(self):
        return "/usr/local/bin/kalgateway"


class LiteLLM(Gateway):
    key = "litellm"
    label = "LiteLLM"
    image = "ghcr.io/berriai/litellm:main-latest"
    container = "kalgateway-bench-litellm"
    port = 14000
    container_port = 4000

    def run_args(self):
        return [
            "-v", os.path.join(BENCH, "gateways", "litellm.yaml") + ":/app/config.yaml:ro",
            "-e", "LITELLM_MASTER_KEY=sk-bench-master",
            "-e", "LITELLM_LOCAL_MODEL_COST_MAP=True",
            "-e", "DISABLE_SCHEMA_UPDATE=true",
            self.image,
            "--config", "/app/config.yaml",
            "--port", "4000",
        ]

    def headers(self):
        return {
            "Content-Type": "application/json",
            "Authorization": "Bearer sk-bench-master",
        }

    def version(self):
        out = docker(
            "image", "inspect", self.image, "--format", "{{json .Config.Env}}", check=False
        ).stdout
        try:
            for entry in json.loads(out):
                if entry.startswith("LITELLM_RELEASE_TAG="):
                    return entry.split("=", 1)[1]
        except ValueError:
            pass
        return "unknown"

    def app_size_command(self):
        return (
            "p=$(/app/.venv/bin/python -c \"import litellm,os;print(os.path.dirname(litellm.__file__))\"); "
            "du -sb \"$p\""
        )

    def app_size_label(self):
        return "the litellm package in /app/.venv"


class Portkey(Gateway):
    key = "portkey"
    label = "Portkey"
    image = "portkeyai/gateway:latest"
    container = "kalgateway-bench-portkey"
    port = 18787
    container_port = 8787

    def headers(self):
        return {
            "Content-Type": "application/json",
            "x-portkey-provider": "openai",
            "x-portkey-api-key": "sk-bench",
            "x-portkey-custom-host": "http://" + UPSTREAM_CONTAINER + ":8000/v1",
        }

    def version(self):
        out = docker(
            "run", "--rm", "--entrypoint", "sh", self.image, "-c",
            "grep -m1 '\"version\"' /app/package.json",
            check=False,
        ).stdout.strip()
        try:
            return json.loads("{" + out.rstrip(",") + "}")["version"]
        except (ValueError, KeyError):
            return out or "unknown"

    def app_size_command(self):
        return "du -sb /app"

    def app_size_label(self):
        return "/app (the built gateway and its node_modules)"


class Bifrost(Gateway):
    key = "bifrost"
    label = "Bifrost"
    image = "maximhq/bifrost:latest"
    container = "kalgateway-bench-bifrost"
    port = 18888
    container_port = 8080
    # Bifrost keeps config.db and logs.db beside its config.json, so the app
    # directory is a scratch directory rebuilt from the checked-in config.
    app_dir = os.path.join(REPO, "target", "bifrost-bench")

    def run_args(self):
        return ["-v", self.app_dir + ":/app/data", self.image]

    def prepare(self):
        docker("rm", "-f", self.container, check=False)
        shutil.rmtree(self.app_dir, ignore_errors=True)
        os.makedirs(self.app_dir)
        config = os.path.join(self.app_dir, "config.json")
        shutil.copyfile(os.path.join(BENCH, "gateways", "bifrost.json"), config)
        # The container runs as uid 1000 and writes its databases here.
        os.chmod(self.app_dir, 0o777)
        os.chmod(config, 0o666)
        start_container(self)
        require_running(self.container)
        headers = self.headers()

        def answers():
            conn = connect(self.port, timeout=10)
            try:
                status, _, _ = request(conn, PATH, headers, BODY)
                return status == 200
            finally:
                conn.close()

        # The first start downloads a pricing datasheet, so it is slower than
        # the cold start that follows it.
        wait_for("the first Bifrost call", answers, timeout=300)
        self.reported_version = self.read_version()
        docker("rm", "-f", self.container, check=False)
        return headers

    def headers(self):
        return {
            "Content-Type": "application/json",
            "x-bf-vk": BIFROST_VIRTUAL_KEY,
        }

    def read_version(self):
        """The version the running gateway reports, with the image digest.

        The binary has no version flag, and the image carries no label, so the
        digest is what pins the build that was measured.
        """
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request("GET", "/api/version")
            response = conn.getresponse()
            raw = response.read().decode()
            reported = json.loads(raw) if response.status == 200 else "unknown"
        except (OSError, http.client.HTTPException, ValueError):
            reported = "unknown"
        finally:
            conn.close()
        out = docker(
            "image", "inspect", self.image, "--format", "{{json .RepoDigests}}", check=False
        ).stdout.strip()
        try:
            digests = json.loads(out)
        except ValueError:
            digests = []
        digest = digests[0].split("@")[-1][:19] if digests else "unknown"
        return "%s (%s)" % (reported, digest)

    def version(self):
        return getattr(self, "reported_version", None) or self.read_version()

    def app_size_command(self):
        return "du -sb /app/main"

    def app_size_label(self):
        return "/app/main"


def machine():
    cpu = platform.processor()
    if platform.system() == "Darwin":
        cpu = subprocess.run(
            ["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True
        ).stdout.strip()
    return {
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu": cpu or "unknown",
        "cpus": os.cpu_count(),
        "docker": docker(
            "version", "--format", "{{.Server.Version}}", check=False
        ).stdout.strip(),
        "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
    }


def tree():
    """Fingerprint local build inputs even for an uncommitted release tree."""
    root = Path(REPO)
    paths = [root / name for name in ("Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore")]
    for directory in ("crates", "migrations", "console"):
        for folder, subdirs, files in os.walk(root / directory):
            subdirs[:] = [d for d in subdirs if d not in ("dist", "node_modules", "target")]
            paths.extend(Path(folder) / f for f in files if f != ".DS_Store" and not f.startswith(".env"))
    digest = hashlib.sha256()
    for path in sorted(paths):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return {"build_inputs_sha256": digest.hexdigest()}


def level(entry, workers):
    for item in entry["sweep"]:
        if item["workers"] == workers:
            return item
    return None


# The cold sweep above includes client setup. In this pass every worker owns a
# verified open connection before any of the timed requests can begin.
WARM_LEVELS = (8, 64, 256)
WARM_CALLS = 3


def _start_clock(clock):
    clock.value = time.perf_counter()


def _warm_init(barrier, clock):
    global _warm_barrier, _warm_clock
    _warm_barrier, _warm_clock = barrier, clock


def _checked_call(conn, headers):
    if conn.sock is None:
        raise RuntimeError("warm connection closed")
    start = time.perf_counter()
    try:
        conn.request("POST", PATH, body=BODY, headers=headers)
        response = conn.getresponse()
        raw = response.read()
    except (OSError, http.client.HTTPException) as error:
        raise RuntimeError(f"warm connection closed or failed: {error}") from error
    finished = time.perf_counter()
    if response.status != 200:
        raise RuntimeError(f"warm workload returned HTTP {response.status}")
    if conn.sock is None or response.will_close:
        raise RuntimeError("warm connection closed")
    try:
        content = json.loads(raw)["choices"][0]["message"]["content"]
    except (ValueError, KeyError, IndexError, TypeError) as exc:
        raise RuntimeError("invalid chat completion") from exc
    if content != "ok":
        raise RuntimeError("incorrect completion content")
    return finished - start, finished


def _warm_process(job):
    port, headers, connections, seconds = job

    def worker(_):
        try:
            conn = connect(port, timeout=120)
            try:
                for _ in range(WARM_CALLS):
                    _checked_call(conn, headers)
                _warm_barrier.wait(timeout=180)
                deadline = _warm_clock.value + seconds
                times = []
                while time.perf_counter() < deadline:
                    elapsed, finished = _checked_call(conn, headers)
                    times.append(elapsed)
                if not times:
                    raise RuntimeError("client missed measurement window")
                return times, finished
            finally:
                conn.close()
        except Exception:
            _warm_barrier.abort()
            raise

    with ThreadPoolExecutor(max_workers=connections) as pool:
        return list(pool.map(worker, range(connections)))


def measure_warm(port, headers, workers, seconds):
    from functools import partial
    processes = split_processes(workers)
    ctx = load_context()
    clock = ctx.RawValue("d", 0)
    barrier = ctx.Barrier(workers, action=partial(_start_clock, clock))
    jobs = [(port, headers, workers // processes, seconds)] * processes
    with ctx.Pool(processes, initializer=_warm_init, initargs=(barrier, clock)) as pool:
        outputs = pool.map(_warm_process, jobs)
    clients = [part for process in outputs for part in process]
    wall = max(seconds, max(end for _, end in clients) - clock.value)
    times = [elapsed for batch, _ in clients for elapsed in batch]
    row = summarize(times)
    row.update(workers=workers, processes=processes, wall_s=round(wall, 3),
               throughput_rps=round(len(times) / wall, 1),
               min_calls_per_worker=min(len(batch) for batch, _ in clients))
    return row


def warm_comparison(results, gateways, output):
    results["mode"] = "warm"
    results["parameters"] = {
        "levels": list(WARM_LEVELS), "seconds": LOAD_SECONDS, "warmup_per_client": WARM_CALLS,
        "load_processes_max": MAX_PROCESSES, "request": json.loads(BODY),
    }
    for gateway in [None, *gateways]:
        if gateway is None:
            label, port = "upstream", UPSTREAM_PORT
            headers = {"Content-Type": "application/json"}
            target = results["upstream"]
        else:
            label, port = gateway.key, gateway.port
            headers = gateway.prepare()
            cold_start(gateway, headers)
            target = results["gateways"][label] = {
                "image": gateway.image,
                "image_id": docker("inspect", "--format", "{{.Image}}", gateway.container).stdout.strip(),
            }
        target["warm"] = []
        for workers in WARM_LEVELS:
            print(f"warm {label} at {workers} clients …", flush=True)
            row = measure_warm(port, headers, workers, LOAD_SECONDS)
            target["warm"].append(row)
            print(f"  {row['throughput_rps']} rps, p99 {row['p99_ms']} ms", flush=True)
        if isinstance(gateway, KalGateway):
            status, current = admin("GET", "/admin/v1/status")
            require(status == 200, "could not read KalGateway counters")
            target.update(usage_at_end=current["usage"], proxy_at_end=current["proxy"])
        if gateway is not None:
            docker("rm", "-f", gateway.container)
    issues = validate(results)
    require(not issues, "\n".join(issues))
    Path(output).write_text(json.dumps(results, indent=2, sort_keys=True) + "\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--kalgateway-image", default="kalgateway:bench")
    parser.add_argument("--edge", action="store_true", help="just KalGateway with deploy/edge.yaml, 1 CPU and 256 MiB")
    parser.add_argument("--monitor", action="store_true", help="enable local Scope and Watch on an --edge run")
    parser.add_argument("--kalgateway-only", action="store_true", help="measure just the upstream and KalGateway")
    parser.add_argument("--no-build", action="store_true", help="use the image as it is")
    parser.add_argument("--warm-only", action="store_true", help="time all gateways on pre-established connections")
    parser.add_argument("--keep", action="store_true", help="leave the containers running")
    parser.add_argument("--out", default=os.path.join(BENCH, "results.json"))
    args = parser.parse_args()

    levels = (1, 4, 8) if args.edge else SWEEP_WORKERS
    if args.warm_only and (args.edge or args.kalgateway_only or
                           os.path.abspath(args.out) == os.path.join(BENCH, "results.json")):
        parser.error("--warm-only requires all targets and a separate --out file")
    if args.monitor and not args.edge:
        parser.error("--monitor requires --edge")
    gateways = [KalGateway(edge=args.edge, monitor=args.monitor)]
    if not (args.kalgateway_only or args.edge):
        gateways.extend([LiteLLM(), Portkey(), Bifrost()])
    elif os.path.abspath(args.out) == os.path.join(BENCH, "results.json"):
        parser.error("use --out for a KalGateway-only run to preserve the comparison")
    gateways[0].image = args.kalgateway_image

    if not args.no_build:
        print("building " + args.kalgateway_image + " …", flush=True)
        docker("build", "-t", args.kalgateway_image, REPO)

    with network(gateways, args.keep):
        if args.monitor:
            gateways[0].prepare_monitor()
        run_comparison(gateways, levels, args)


@contextmanager
def network(gateways, keep=False):
    # Never reuse or remove a live deployment, a retained run or its database.
    for container in [UPSTREAM_CONTAINER, *(g.container for g in gateways)]:
        require(docker("container", "inspect", container, check=False).returncode != 0,
                "benchmark container already exists: " + container)
    require(docker("volume", "inspect", KalGateway.volume, check=False).returncode != 0,
            "benchmark volume already exists: " + KalGateway.volume)
    docker("network", "create", NETWORK)
    try:
        yield
    finally:
        if not keep:
            for gateway in gateways:
                docker("rm", "-f", gateway.container, check=False)
            docker("rm", "-f", UPSTREAM_CONTAINER, check=False)
            docker("network", "rm", NETWORK, check=False)
            docker("volume", "rm", "-f", KalGateway.volume, check=False)


def start_upstream(rust_image=None):
    from upstream import ANSWER
    command = (["-e", "BENCH_ANSWER=" + ANSWER.decode(), rust_image] if rust_image else
               ["-v", os.path.join(BENCH, "upstream.py") + ":/app/upstream.py:ro",
                UPSTREAM_IMAGE, "python3", "/app/upstream.py"])
    docker(
        "run", "-d",
        "--name", UPSTREAM_CONTAINER,
        "--network", NETWORK,
        "-p", "127.0.0.1:%d:8000" % UPSTREAM_PORT,
        *command,
    )

    def upstream_healthy():
        try:
            conn = http.client.HTTPConnection("127.0.0.1", UPSTREAM_PORT, timeout=5)
            conn.request("GET", "/health")
            response = conn.getresponse()
            response.read()
            conn.close()
            return response.status == 200
        except OSError:
            return False

    wait_for("the stand-in upstream", upstream_healthy)


def run_comparison(gateways, levels, args):
    start_upstream()
    # The response-size pass is only worth recording if the upstream really
    # answers it with a large body. Fail here rather than write a record that
    # claims a size it never measured.
    require(
        answer_bytes(
            UPSTREAM_PORT, {"Content-Type": "application/json"}, PAYLOADS["response_256kb"]
        )
        >= LARGE_RESPONSE_BYTES,
        "the stand-in upstream answered the large-response payload with fewer than %d bytes"
        % LARGE_RESPONSE_BYTES,
    )

    results = {
        "machine": machine(),
        "tree": tree(),
        "image_built": not args.no_build,
        "edge": args.edge,
        "monitor": args.monitor,
        "targets": [gateway.key for gateway in gateways],
        "harness_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "upstream_image_id": docker("image", "inspect", UPSTREAM_IMAGE, "--format", "{{.Id}}").stdout.strip(),
        "parameters": {
            "warmup": WARMUP,
            "sequential_requests": SEQUENTIAL,
            "new_connection_requests": NEW_CONNECTION_REQUESTS,
            "phase_requests": PHASE_REQUESTS,
            "payload_requests": PAYLOAD_REQUESTS,
            "warmup_curve_calls": WARMUP_CURVE,
            "sweep_workers": list(levels),
            "sweep_requests": SWEEP_REQUESTS,
            "sweep_min_per_connection": SWEEP_MIN_PER_CONNECTION,
            "load_processes_max": MAX_PROCESSES,
            "sustained_workers": MEMORY_WORKERS,
            "sustained_seconds": LOAD_SECONDS,
            "request": json.loads(BODY),
        },
        "upstream": {},
        "gateways": {},
    }

    if args.warm_only:
        return warm_comparison(results, gateways, args.out)

    print("measuring the stand-in upstream on its own …", flush=True)
    direct = {"Content-Type": "application/json"}
    results["upstream"] = measure_target(UPSTREAM_PORT, direct, UPSTREAM_CONTAINER, levels)

    for gateway in gateways:
        print("measuring " + gateway.label + " …", flush=True)
        headers = gateway.prepare()
        entry = {
            "image": gateway.image,
            "version": gateway.version(),
            "image_bytes": image_size_bytes(gateway.image),
        }
        cold = cold_start(gateway, headers)
        entry["image_id"] = docker("inspect", "--format", "{{.Image}}", gateway.container).stdout.strip()
        entry["cold_start_s"] = cold["cold_start_s"]
        entry["first_call_ms"] = cold["first_call_ms"]
        # The first calls after a start are the warm-up curve; they come
        # before anything else touches the process.
        entry["warmup_curve"] = measure_warmup_curve(
            gateway.port, headers, WARMUP_CURVE
        )
        # Let the process settle before reading its resting figures.
        time.sleep(2)
        rest = rest_sample(gateway.container)
        entry["memory_rest_mib"] = rest["memory_mib"]
        entry["cpu_rest_pct"] = rest["cpu_pct"]
        entry.update(measure_target(gateway.port, headers, gateway.container, levels))
        if isinstance(gateway, KalGateway):
            status, current = admin("GET", "/admin/v1/status")
            require(status == 200, "could not read usage counters")
            entry["usage_at_end"] = current["usage"]
            if args.monitor:
                entry["monitoring_at_end"] = current.get("monitoring")
            if args.edge:
                entry["proxy_at_end"] = current["proxy"]
                require(current["proxy"]["max_in_flight"] == 8, "unexpected edge settings")
        command = gateway.app_size_command()
        entry["app_bytes"] = app_size_bytes(gateway.container, command) if command else None
        entry["app_measured"] = gateway.app_size_label()
        results["gateways"][gateway.key] = entry
        docker("rm", "-f", gateway.container, check=False)

    with open(args.out, "w") as handle:
        json.dump(results, handle, indent=2, sort_keys=True)
        handle.write("\n")

    print()
    print("wrote " + args.out)
    print()

    rows = [("upstream", results["upstream"])]
    rows += [(gateway.label, results["gateways"][gateway.key]) for gateway in gateways]

    summary_workers = 8 if args.edge else 16
    header = "%-10s %10s %10s %10s %10s %12s %10s %10s" % (
        "gateway", "median ms", "p95 ms", "p99 ms", "rps@" + str(summary_workers), "cold start s",
        "rest MiB", "load MiB",
    )
    print(header)
    print("-" * len(header))
    for label, entry in rows:
        sample = level(entry, summary_workers) or {}
        print(
            "%-10s %10.3f %10.3f %10.3f %10.1f %12s %10s %10s"
            % (
                label,
                entry["sequential"]["median_ms"],
                entry["sequential"]["p95_ms"],
                entry["sequential"]["p99_ms"],
                sample.get("throughput_rps", 0.0),
                entry.get("cold_start_s", "-"),
                entry.get("memory_rest_mib", "-"),
                entry.get("memory_loaded_mib", "-"),
            )
        )

    print()
    print("throughput by concurrency (requests per second)")
    header = "%-10s" % "gateway" + "".join("%12d" % w for w in levels)
    print(header)
    print("-" * len(header))
    for label, entry in rows:
        line = "%-10s" % label
        for workers in levels:
            item = level(entry, workers)
            line += "%12.1f" % item["throughput_rps"] if item else "%12s" % "-"
        print(line)

    issues = validate(results)
    if issues:
        raise SystemExit("benchmark checks failed:\n" + "\n".join(issues))


if __name__ == "__main__":
    main()
