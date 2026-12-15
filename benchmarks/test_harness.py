#!/usr/bin/env python3
"""Unit tests for the benchmark harness.

They cover the parts of benchmarks/run.py that turn measurements into reported
numbers, and the stand-in upstream in benchmarks/upstream.py, which is started
for real on a loopback port. Nothing here starts Docker or a gateway.

    python3 -m unittest discover -s benchmarks -p 'test_*.py' -v
"""

import http.client
import json
import os
import socket
import sys
import threading
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import burst  # noqa: E402
import run as harness  # noqa: E402
import report as presentation  # noqa: E402
import upstream  # noqa: E402

HEADERS = {"Content-Type": "application/json"}


class LocalUpstream:
    """The stand-in upstream, listening on a loopback port for one test class."""

    def __init__(self, handler=upstream.Handler):
        self.server = upstream.Server(("127.0.0.1", 0), handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


class HangUpHandler(upstream.Handler):
    """Answers, then closes the connection, as a gateway that does not keep
    connections alive does."""

    def respond(self, status, raw):
        super().respond(status, raw)
        self.close_connection = True


class FailingHandler(upstream.Handler):
    """An upstream that refuses every call, as a broken gateway would."""

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        self.respond(503, b'{"error": "unavailable"}')


class ReportTests(unittest.TestCase):
    def test_relative_table_uses_litellm_and_rewards_lower_latency_and_higher_rates(self):
        report = presentation.load_record("results.json")
        warm = presentation.load_record("warm.json")
        for name, value in (("kalgateway", 1), ("bifrost", 4), ("portkey", 8), ("litellm", 2)):
            report["gateways"][name]["sequential"]["median_ms"] = value
            warm["gateways"][name]["warm"][0]["throughput_rps"] = value
        lines = presentation.relative_table(report, warm).splitlines()
        self.assertEqual(lines[0], "| Metric | KalGateway | Bifrost | Portkey | LiteLLM |")
        self.assertIn("| Median latency | **2.0×**<br>(1.000 ms) | 0.50×<br>(4.000 ms) | "
                      "0.25×<br>(8.000 ms) | 1×<br>(2.000 ms) |", lines)
        self.assertIn("| 8 clients | 0.50×<br>(1.0 rps) | 2.0×<br>(4.0 rps) | "
                      "**4.0×**<br>(8.0 rps) | 1×<br>(2.0 rps) |", lines)
        self.assertEqual(sum(line.count("<br>(") for line in lines), 16 * 4)

    def test_burst_docker_checks_use_the_same_candidate(self):
        comparison = presentation.load_record("results.json")
        for name in ("internal", "host", "host-competition"):
            with self.subTest(name=name):
                with open(os.path.join(HERE, "burst", f"{name}.json")) as handle:
                    record = json.load(handle)
                self.assertEqual("bifrost" in record, name == "host-competition")
                presentation.verify_probe(comparison, record, name == "internal")
                with self.assertRaisesRegex(ValueError, "network or fixture"):
                    presentation.verify_probe(comparison, record, name != "internal")
                for target in ("kalgateway", "bifrost"):
                    if target in record:
                        original = record[target]["image_id"]
                        record[target]["image_id"] = "different"
                        with self.assertRaisesRegex(ValueError, f"mixed gateway images for {target}"):
                            presentation.verify_probe(comparison, record, name == "internal")
                        record[target]["image_id"] = original

    def test_burst_report_rejects_missing_usage_or_bad_timing(self):
        with open(os.path.join(HERE, "burst", "internal.json")) as handle:
            record = json.load(handle)
        burst.validate(record)
        warm = record["direct"]["warm"]
        saved = warm["p99_ms"]
        warm["p99_ms"] = float("inf")
        with self.assertRaisesRegex(SystemExit, "invalid warm latency"):
            burst.validate(record)
        warm["p99_ms"] = saved
        record["kalgateway"]["warm"]["usage_written"] -= 1
        with self.assertRaisesRegex(SystemExit, "incomplete warm usage"):
            burst.validate(record)
        record["direct"]["bursts"][0]["rps"] *= 2
        with self.assertRaisesRegex(SystemExit, "invalid burst rate"):
            burst.validate(record)

    def test_warm_run_requires_active_clients_and_consistent_rate(self):
        data = presentation.load_record("warm.json")
        row = data["gateways"]["portkey"]["warm"][2]
        row["min_calls_per_worker"] = 0
        row["throughput_rps"] *= 2
        errors = harness.validate(data)
        self.assertTrue(any("missing clients" in e for e in errors))
        self.assertTrue(any("inconsistent throughput" in e for e in errors))

    def test_comparison_rejects_mixed_images(self):
        suite = [presentation.load_record(filename) for filename in
                 ("results.json", "warm.json", "edge-control.json", "edge-watch.json")]
        presentation.verify_suite(*suite)
        suite[1]["gateways"]["bifrost"]["image_id"] = "different"
        with self.assertRaisesRegex(ValueError, "mixed Docker image IDs"):
            presentation.verify_suite(*suite)

    def test_edge_run_uses_the_node_config_and_cpu_and_memory_limits(self):
        args = harness.KalGateway(edge=True).run_args()
        self.assertEqual(args[args.index("--cpus") + 1], "1")
        self.assertEqual(args[args.index("--memory") + 1], "256m")
        self.assertEqual(args[-2:], ["--config", "/etc/kalgateway/edge.yaml"])
        self.assertNotIn("--memory", harness.KalGateway().run_args())

    def test_monitoring_is_explicit_and_proven_by_status(self):
        args = harness.KalGateway(edge=True, monitor=True).run_args()
        self.assertTrue(any(a.startswith("KALGATEWAY_SCOPE_TOKEN=") for a in args))
        with open(os.path.join(HERE, "edge-control.json")) as handle:
            report = json.load(handle)
        report["monitor"] = True
        self.assertTrue(harness.validate(report))
        report["gateways"]["kalgateway"]["monitoring_at_end"] = {
            "scope": True, "watch": True, "window_minutes": 5,
        }
        self.assertEqual(harness.validate(report), [])

    def test_probe_rejects_a_success_status_with_the_wrong_answer(self):
        conn = mock.Mock()
        conn.getresponse.return_value.status = 200
        conn.getresponse.return_value.read.return_value = upstream.ANSWER
        with mock.patch.object(harness, "connect", return_value=conn):
            with self.assertRaisesRegex(SystemExit, "unexpected completion"):
                harness.answer_bytes(1, HEADERS, harness.PAYLOADS["response_256kb"])
        conn.close.assert_called_once()


    def test_incomplete_or_inconsistent_passes_cannot_be_reported_as_clean(self):
        with open(os.path.join(HERE, "results.json")) as handle:
            report = json.load(handle)
        self.assertEqual(harness.validate(report), [])
        gateway = report["gateways"]["kalgateway"]
        gateway["sweep"][0]["count"] -= 1
        gateway["sustained"]["throughput_rps"] *= 2
        gateway["payloads"]["response_256kb"]["response_bytes"] = 256
        gateway["sequential"]["p99_ms"] = 0
        gateway["sustained"]["failures"] = 1
        self.assertGreaterEqual(len(harness.validate(report)), 5)


class StatisticsTests(unittest.TestCase):
    def test_percentile_picks_the_nearest_rank(self):
        ordered = [1.0, 2.0, 3.0, 4.0]
        self.assertEqual(harness.percentile(ordered, 25), 1.0)
        self.assertEqual(harness.percentile(ordered, 50), 2.0)
        self.assertEqual(harness.percentile(ordered, 100), 4.0)

    def test_percentile_of_a_hundred_samples(self):
        ordered = [float(n) for n in range(1, 101)]
        self.assertEqual(harness.percentile(ordered, 95), 95.0)
        self.assertEqual(harness.percentile(ordered, 99), 99.0)

    def test_percentile_clamps_and_survives_an_empty_list(self):
        self.assertEqual(harness.percentile([], 99), 0.0)
        self.assertEqual(harness.percentile([7.0], 99), 7.0)
        self.assertEqual(harness.percentile([1.0, 2.0], 0), 1.0)
        self.assertEqual(harness.percentile([1.0, 2.0], 150), 2.0)

    def test_summarize_reports_the_figures_the_write_up_uses(self):
        result = harness.summarize([0.003, 0.001, 0.002])
        self.assertEqual(result["count"], 3)
        self.assertEqual(result["median_ms"], 2.0)
        self.assertEqual(result["p95_ms"], 3.0)
        self.assertEqual(result["p99_ms"], 3.0)
        self.assertEqual(result["mean_ms"], 2.0)
        self.assertEqual(result["min_ms"], 1.0)
        self.assertEqual(result["max_ms"], 3.0)
        self.assertEqual(result["tail_ratio"], 1.5)

    def test_summarize_of_nothing_is_only_a_count(self):
        self.assertEqual(harness.summarize([]), {"count": 0})

    def test_tail_ratio_is_unknown_when_the_median_is_zero(self):
        self.assertIsNone(harness.summarize([0.0, 0.0])["tail_ratio"])


class PayloadTests(unittest.TestCase):
    def test_prompt_body_is_an_openai_chat_request(self):
        body = json.loads(harness.prompt_body("hello"))
        self.assertEqual(body["model"], "bench-model")
        self.assertEqual(body["messages"], [{"role": "user", "content": "hello"}])

    def test_the_request_payloads_are_the_sizes_the_write_up_claims(self):
        for name in ("request_1kb", "request_32kb", "request_512kb"):
            self.assertGreater(len(harness.PAYLOADS[name]), 1024, name)
        self.assertLess(len(harness.PAYLOADS["request_512kb"]), 600 * 1024)

    def test_the_large_response_payload_is_a_small_request_with_the_marker(self):
        # The pass is named after the answer it asks for, not the request it
        # sends: the request is tiny and the upstream pads the answer.
        body = harness.PAYLOADS["response_256kb"]
        self.assertIn(harness.LARGE_RESPONSE_MARKER, body.decode())
        self.assertLess(len(body), 1024)

    def test_the_large_response_size_comes_from_the_upstream(self):
        # run.py mounts upstream.py into a container, so the marker and the
        # size are defined there and imported here; they must not drift apart.
        self.assertIs(harness.LARGE_RESPONSE_MARKER, upstream.LARGE_RESPONSE_MARKER)
        self.assertIs(harness.LARGE_RESPONSE_BYTES, upstream.LARGE_RESPONSE_BYTES)
        self.assertEqual(harness.LARGE_RESPONSE_BYTES, 256 * 1024)

    def test_the_master_key_is_32_bytes_of_hex(self):
        self.assertEqual(len(harness.MASTER_KEY), 64)
        int(harness.MASTER_KEY, 16)

    def test_the_fixed_ports_do_not_collide(self):
        ports = [harness.UPSTREAM_PORT, harness.CONTROL_PORT]
        self.assertEqual(len(set(ports)), len(ports))


class ProcessSplitTests(unittest.TestCase):
    def test_the_work_is_spread_over_at_most_eight_processes(self):
        self.assertEqual(harness.split_processes(1), 1)
        self.assertEqual(harness.split_processes(4), 4)
        self.assertEqual(harness.split_processes(7), 7)
        self.assertEqual(harness.split_processes(12), 6)
        self.assertEqual(harness.split_processes(16), 8)
        self.assertEqual(harness.split_processes(64), 8)
        self.assertEqual(harness.split_processes(256), 8)

    def test_every_sweep_level_divides_exactly(self):
        for workers in harness.SWEEP_WORKERS:
            processes = harness.split_processes(workers)
            self.assertEqual(workers % processes, 0, workers)
            self.assertLessEqual(processes, harness.MAX_PROCESSES)


class ParseTests(unittest.TestCase):
    def test_binary_units(self):
        self.assertEqual(harness.parse_size("3.4MiB"), 3.4)
        self.assertEqual(harness.parse_size("816.0MiB"), 816.0)
        self.assertEqual(harness.parse_size("2.4GiB"), 2457.6)
        self.assertEqual(harness.parse_size("512KiB"), 0.5)
        self.assertEqual(harness.parse_size("1048576B"), 1.0)

    def test_decimal_units(self):
        # Docker's stats read in binary units, but a decimal reading must not
        # be three orders of magnitude out.
        self.assertEqual(harness.parse_size("2.5GB"), 2384.2)
        self.assertEqual(harness.parse_size("500MB"), 476.8)
        self.assertEqual(harness.parse_size("100000kB"), 95.4)
        self.assertEqual(harness.parse_size("1000B"), 0.0)

    def test_an_unreadable_reading_is_none(self):
        self.assertIsNone(harness.parse_size(""))
        self.assertIsNone(harness.parse_size("12.5"))
        self.assertIsNone(harness.parse_size("12 apples"))
        self.assertIsNone(harness.parse_size("many MiB"))

    def test_percent(self):
        self.assertEqual(harness.parse_percent("0.80%"), 0.8)
        self.assertEqual(harness.parse_percent(" 12.34% "), 12.3)
        self.assertIsNone(harness.parse_percent("--"))


class StatsSampleTests(unittest.TestCase):
    def test_a_reading_is_split_into_memory_and_cpu(self):
        finished = mock.Mock(returncode=0, stdout="3.4MiB / 7.6GiB|0.80%\n", stderr="")
        with mock.patch.object(harness, "docker", return_value=finished) as docker:
            memory, cpu = harness.stats_sample("kalgateway-bench")
        self.assertEqual((memory, cpu), (3.4, 0.8))
        self.assertEqual(docker.call_args.args[:2], ("stats", "--no-stream"))

    def test_an_unreadable_reading_is_two_nones(self):
        finished = mock.Mock(returncode=1, stdout="", stderr="no such container")
        with mock.patch.object(harness, "docker", return_value=finished):
            self.assertEqual(harness.stats_sample("gone"), (None, None))

    def test_the_rest_pass_takes_the_peak_memory_and_the_mean_cpu(self):
        readings = [(3.4, 0.8), (3.5, 1.2), (3.4, 1.0)]
        with mock.patch.object(harness, "stats_sample", side_effect=readings), mock.patch.object(
            harness.time, "sleep"
        ) as sleep:
            result = harness.rest_sample("kalgateway-bench")
        self.assertEqual(result["memory_mib"], 3.5)
        self.assertEqual(result["cpu_pct"], 1.0)
        self.assertEqual(result["samples"], 3)
        self.assertEqual(sleep.call_count, harness.REST_SAMPLES - 1)


class LevelTests(unittest.TestCase):
    def test_level_finds_a_sweep_entry_or_reports_none(self):
        entry = {
            "sweep": [
                {"workers": 1, "throughput_rps": 10.0},
                {"workers": 16, "throughput_rps": 20.0},
            ]
        }
        self.assertEqual(harness.level(entry, 16)["throughput_rps"], 20.0)
        self.assertIsNone(harness.level(entry, 64))


class UpstreamTests(unittest.TestCase):
    """The stand-in upstream, running for real on a loopback port."""

    @classmethod
    def setUpClass(cls):
        cls.upstream = LocalUpstream()
        cls.port = cls.upstream.port

    @classmethod
    def tearDownClass(cls):
        cls.upstream.stop()

    def call(self, method, path, body=None, conn=None):
        own = conn is None
        if own:
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        conn.request(method, path, body=body, headers=HEADERS if body else {})
        response = conn.getresponse()
        raw = response.read()
        if own:
            conn.close()
        return response.status, raw

    def test_health(self):
        status, raw = self.call("GET", "/health")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"ok": True})

    def test_a_chat_completion_is_the_fixed_answer(self):
        status, raw = self.call("POST", harness.PATH, harness.BODY)
        self.assertEqual(status, 200)
        answer = json.loads(raw)
        self.assertEqual(answer["object"], "chat.completion")
        self.assertEqual(answer["model"], "bench-model")
        self.assertEqual(answer["choices"][0]["message"]["content"], "ok")
        self.assertEqual(answer["usage"]["total_tokens"], 15)

    def test_the_large_response_payload_is_answered_with_a_large_body(self):
        status, raw = self.call("POST", harness.PATH, harness.PAYLOADS["response_256kb"])
        self.assertEqual(status, 200)
        self.assertGreaterEqual(len(raw), upstream.LARGE_RESPONSE_BYTES)
        answer = json.loads(raw)
        self.assertEqual(
            len(answer["choices"][0]["message"]["content"]), upstream.LARGE_RESPONSE_BYTES
        )

    def test_an_ordinary_payload_is_not_padded(self):
        # The marker must not leak into the other passes: a 512 KB request is
        # still answered with the small fixed body.
        for name in ("request_1kb", "request_32kb", "request_512kb"):
            status, raw = self.call("POST", harness.PATH, harness.PAYLOADS[name])
            self.assertEqual(status, 200, name)
            self.assertLess(len(raw), 1024, name)

    def test_an_unknown_path_is_404(self):
        self.assertEqual(self.call("GET", "/nope")[0], 404)
        self.assertEqual(self.call("POST", "/v1/embeddings", b"{}")[0], 404)

    def test_a_connection_is_reused_after_a_large_body(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            first = self.call("POST", harness.PATH, harness.PAYLOADS["request_512kb"], conn=conn)
            second = self.call("POST", harness.PATH, harness.BODY, conn=conn)
        finally:
            conn.close()
        self.assertEqual(first[0], 200)
        self.assertEqual(second[0], 200)

    def test_the_server_is_built_for_a_burst_of_connections(self):
        self.assertTrue(upstream.Handler.disable_nagle_algorithm)
        self.assertEqual(upstream.Handler.protocol_version, "HTTP/1.1")
        self.assertEqual(upstream.Server.request_queue_size, 1024)
        self.assertTrue(upstream.Server.daemon_threads)


class ClientTests(unittest.TestCase):
    """The load client against the stand-in upstream."""

    @classmethod
    def setUpClass(cls):
        cls.upstream = LocalUpstream()
        cls.port = cls.upstream.port

    @classmethod
    def tearDownClass(cls):
        cls.upstream.stop()

    def test_connect_turns_nagle_off(self):
        conn = harness.connect(self.port, timeout=5)
        try:
            # Darwin reports an enabled option as a non-zero bit rather than 1.
            self.assertNotEqual(
                conn.sock.getsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY), 0
            )
        finally:
            conn.close()

    def test_the_same_option_reads_zero_when_nagle_is_left_on(self):
        conn = harness.connect(self.port, timeout=5)
        try:
            conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 0)
            self.assertEqual(conn.sock.getsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY), 0)
        finally:
            conn.close()

    def test_one_call_answers_200_and_is_timed(self):
        conn = harness.connect(self.port, timeout=5)
        try:
            status, elapsed, reconnected = harness.request(
                conn, harness.PATH, HEADERS, harness.BODY
            )
        finally:
            conn.close()
        self.assertEqual(status, 200)
        self.assertFalse(reconnected)
        self.assertGreater(elapsed, 0.0)

    def test_a_call_that_fails_once_is_retried_and_counted(self):
        conn = harness.connect(self.port, timeout=5)
        real = harness.call_once
        attempts = []

        def flaky(connection, path, headers, body):
            attempts.append(1)
            if len(attempts) == 1:
                raise http.client.RemoteDisconnected("the peer hung up")
            return real(connection, path, headers, body)

        try:
            with mock.patch.object(harness, "call_once", side_effect=flaky):
                status, _, reconnected = harness.request(
                    conn, harness.PATH, HEADERS, harness.BODY
                )
        finally:
            conn.close()
        self.assertEqual(status, 200)
        self.assertTrue(reconnected)
        self.assertEqual(len(attempts), 2)

    def test_the_answer_size_is_recorded_for_a_payload(self):
        self.assertLess(harness.answer_bytes(self.port, HEADERS, harness.BODY), 1024)
        self.assertGreaterEqual(
            harness.answer_bytes(self.port, HEADERS, harness.PAYLOADS["response_256kb"]),
            upstream.LARGE_RESPONSE_BYTES,
        )

    def test_a_sequential_pass_counts_only_the_measured_calls(self):
        result = harness.measure_sequential(self.port, HEADERS, count=5, warmup=3)
        self.assertEqual(result["count"], 5)
        self.assertEqual(result["reconnects"], 0)
        self.assertEqual(result["body_bytes"], len(harness.BODY))
        self.assertGreater(result["median_ms"], 0.0)
        self.assertGreaterEqual(result["p99_ms"], result["median_ms"])

    def test_a_new_connection_pass_opens_a_connection_per_call(self):
        result = harness.measure_sequential(
            self.port, HEADERS, count=5, warmup=2, new_connection=True
        )
        self.assertEqual(result["count"], 5)
        self.assertEqual(result["reconnects"], 0)

    def test_the_phase_pass_separates_headers_from_the_body(self):
        result = harness.measure_phases(self.port, HEADERS, count=5)
        self.assertEqual(result["count"], 5)
        self.assertLessEqual(result["headers_median_ms"], result["complete_median_ms"])
        self.assertGreaterEqual(result["body_median_ms"], 0.0)

    def test_the_warmup_curve_records_every_call(self):
        result = harness.measure_warmup_curve(self.port, HEADERS, count=12)
        self.assertEqual(len(result["calls"]), 12)
        self.assertEqual(result["first_ms"], result["calls"][0])
        self.assertEqual(result["tenth_ms"], result["calls"][9])
        self.assertEqual(result["last_ms"], result["calls"][-1])
        self.assertGreater(result["median_last_10_ms"], 0.0)

    def test_the_concurrent_pass_spreads_the_workers_over_processes(self):
        result = harness.measure_concurrent(self.port, HEADERS, workers=4, per_worker=3)
        self.assertEqual(result["workers"], 4)
        self.assertEqual(result["processes"], harness.split_processes(4))
        self.assertEqual(result["count"], 12)
        self.assertEqual(result["failures"], 0)
        self.assertGreater(result["throughput_rps"], 0.0)

    def test_synchronized_burst_counts_setup_first_and_reused_calls(self):
        result = burst.burst(self.port, HEADERS, workers=4, calls=3)
        self.assertEqual(result["connect"]["count"], 4)
        self.assertEqual(result["first"]["count"], 4)
        self.assertEqual(result["reused"]["count"], 8)
        self.assertEqual(result["requests"]["count"], 12)
        self.assertAlmostEqual(result["rps"] * result["wall_s"], 12)

    def test_usage_must_drain_and_record_loss_is_rejected(self):
        with mock.patch.object(burst, "read_status", side_effect=[({}, 2), ({}, 5)]):
            self.assertEqual(burst.status(5), ({}, 5))
        data = {"usage": {"recording": True, "dropped": 1}, "proxy": {}}
        with mock.patch.object(harness, "admin", return_value=(200, data)):
            with self.assertRaisesRegex(SystemExit, "loss during burst"):
                burst.status()

    def test_warm_clients_all_contribute_after_the_barrier(self):
        result = harness.measure_warm(self.port, HEADERS, workers=4, seconds=0.2)
        self.assertEqual(result["workers"], 4)
        self.assertGreaterEqual(result["wall_s"], 0.2)
        self.assertGreater(result["min_calls_per_worker"], 0)
        self.assertGreaterEqual(result["count"], 4 * result["min_calls_per_worker"])
        self.assertLessEqual(result["median_ms"], result["p99_ms"])

    def test_warm_client_rejects_wrong_content(self):
        conn = mock.Mock()
        response = conn.getresponse.return_value
        response.status = 200
        response.will_close = False
        response.read.return_value = b'{"choices":[{"message":{"content":"bad"}}]}'
        with self.assertRaisesRegex(RuntimeError, "incorrect completion"):
            harness._checked_call(conn, HEADERS)

    def test_the_sustained_pass_reports_cpu_per_request(self):
        with mock.patch.object(harness, "stats_sample", return_value=(15.8, 2.0)):
            result = harness.measure_sustained_load(
                self.port, HEADERS, "kalgateway-bench", workers=2, seconds=0.5
            )
        self.assertEqual(result["workers"], 2)
        self.assertGreater(result["requests"], 0)
        self.assertEqual(result["failures"], 0)
        self.assertEqual(result["memory_peak_mib"], 15.8)
        self.assertEqual(result["cpu_mean_pct"], 2.0)
        self.assertGreater(result["memory_samples"], 0)
        self.assertIsNotNone(result["cpu_ms_per_request"])


class ConnectFailureTests(unittest.TestCase):
    """A reset while a listen backlog overflows must cost a request, not the run."""

    def run_worker(self, connect):
        # Spawned interpreters do not inherit a parent's mocked socket factory.
        with mock.patch.object(harness, "connect", side_effect=connect):
            return harness._load_process((self.port, HEADERS, 1, 1, harness.BODY))

    @classmethod
    def setUpClass(cls):
        cls.upstream = LocalUpstream()
        cls.port = cls.upstream.port

    @classmethod
    def tearDownClass(cls):
        cls.upstream.stop()

    def test_a_transient_reset_is_retried(self):
        real = harness.connect
        calls = {"n": 0}

        def flaky(port, timeout=60):
            calls["n"] += 1
            if calls["n"] == 1:
                raise ConnectionResetError("connection reset by peer")
            return real(port, timeout=timeout)

        latencies, failures, _, retries = self.run_worker(flaky)
        self.assertEqual(len(failures), 0)
        self.assertEqual(len(latencies), 1)
        # A retry that succeeds is recorded, so the level is not read as clean.
        self.assertEqual(len(retries), 1)

    def test_a_worker_that_cannot_connect_counts_a_failure(self):
        real = harness.connect
        calls = {"n": 0}

        def always_reset(port, timeout=60):
            calls["n"] += 1
            if calls["n"] <= 2:
                raise ConnectionResetError("connection reset by peer")
            return real(port, timeout=timeout)

        latencies, failures, _, retries = self.run_worker(always_reset)
        self.assertEqual(len(failures), 1)
        self.assertEqual(len(latencies), 0)
        self.assertEqual(len(retries), 1)


class ReconnectTests(unittest.TestCase):
    """A gateway that hangs up after every answer must be reconnected, and the
    reconnects belong in the result."""

    @classmethod
    def setUpClass(cls):
        cls.upstream = LocalUpstream(HangUpHandler)
        cls.port = cls.upstream.port

    @classmethod
    def tearDownClass(cls):
        cls.upstream.stop()

    def test_warm_pass_rejects_a_closed_connection(self):
        with self.assertRaisesRegex(RuntimeError, "connection closed"):
            harness.measure_warm(self.port, HEADERS, workers=1, seconds=0.1)

    def test_sustained_load_counts_reconnects(self):
        with mock.patch.object(harness, "stats_sample", return_value=(10.0, 0.0)):
            result = harness.measure_sustained_load(self.port, HEADERS, "test", 1, 0.25)
        self.assertGreater(result["requests"], 1)
        self.assertEqual(result["reconnects"], result["requests"] - 1)
        self.assertEqual(result["cpu_ms_per_request"], 0.0)

    def test_a_gateway_that_hangs_up_is_reconnected_and_counted(self):
        result = harness.measure_sequential(self.port, HEADERS, count=3, warmup=0)
        self.assertEqual(result["count"], 3)
        self.assertEqual(result["reconnects"], 2)


class RefusalTests(unittest.TestCase):
    """A gateway that answers 503 must be reported, not silently measured."""

    @classmethod
    def setUpClass(cls):
        cls.upstream = LocalUpstream(FailingHandler)
        cls.port = cls.upstream.port

    @classmethod
    def tearDownClass(cls):
        cls.upstream.stop()

    def test_a_refusal_stops_a_strict_pass(self):
        with self.assertRaises(SystemExit) as caught:
            harness.measure_sequential(self.port, HEADERS, count=3, warmup=0)
        self.assertIn("503", str(caught.exception))

    def test_a_pass_that_is_not_strict_reports_the_refusal(self):
        result = harness.measure_sequential(
            self.port, HEADERS, count=3, warmup=0, strict=False
        )
        self.assertEqual(result["count"], 0)
        self.assertIn("503", result["aborted"])
        self.assertEqual(result["statuses"], {"503": 1})


class GatewayTests(unittest.TestCase):
    """The gateway definitions, without starting anything."""

    def gateways(self):
        return [
            harness.KalGateway(),
            harness.LiteLLM(),
            harness.Portkey(),
            harness.Bifrost(),
        ]

    def test_every_gateway_has_its_own_port_container_and_key(self):
        gateways = self.gateways()
        ports = [g.port for g in gateways] + [harness.UPSTREAM_PORT, harness.CONTROL_PORT]
        self.assertEqual(len(set(ports)), len(ports))
        containers = [g.container for g in gateways] + [harness.UPSTREAM_CONTAINER]
        self.assertEqual(len(set(containers)), len(containers))
        keys = [g.key for g in gateways]
        self.assertEqual(len(set(keys)), len(keys))

    def test_bifrost_sends_its_virtual_key(self):
        headers = harness.Bifrost().headers()
        self.assertEqual(headers["x-bf-vk"], harness.BIFROST_VIRTUAL_KEY)
        self.assertEqual(headers["Content-Type"], "application/json")

    def test_the_bifrost_config_matches_the_harness(self):
        with open(os.path.join(HERE, "gateways", "bifrost.json")) as handle:
            config = json.load(handle)
        provider = config["providers"]["bench"]
        # The stand-in upstream is a container on a private network, and
        # Bifrost refuses both a base URL with a path and a private address
        # unless the config says so.
        self.assertEqual(
            provider["network_config"]["base_url"],
            "http://" + harness.UPSTREAM_CONTAINER + ":8000",
        )
        self.assertTrue(provider["network_config"]["allow_private_network"])
        self.assertEqual(
            provider["custom_provider_config"]["base_provider_type"], "openai"
        )
        key = config["governance"]["virtual_keys"][0]
        self.assertEqual(key["value"], harness.BIFROST_VIRTUAL_KEY)
        self.assertTrue(harness.BIFROST_VIRTUAL_KEY.startswith("sk-bf-"))
        self.assertEqual(key["provider_configs"][0]["provider"], "bench")


if __name__ == "__main__":
    unittest.main()
