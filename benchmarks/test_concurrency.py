"""Regression gates for the paired loopback runner."""
import unittest

from concurrency import compare


def row(build, rps, latency):
    return dict(workload="chat", workers=64, build=build, rps=rps,
                p50_us=latency, p95_us=latency, p99_us=latency, p999_us=latency,
                rest_kib=1, peak_kib=1, cpu_us=1, ready_ms=1)


class PairedBenchmark(unittest.TestCase):
    def test_alternating_order_preserves_pairs_and_flags_tail_regressions(self):
        data = [row("baseline", 100, 100), row("candidate", 110, 107),
                row("candidate", 220, 214), row("baseline", 200, 200),
                row("baseline", 50, 50), row("candidate", 5, 25)]
        case, = compare(data)
        self.assertEqual(case["paired_delta_pct"]["rps"], 10)
        self.assertEqual(case["paired_delta_pct"]["p99_us"], 7)
        self.assertIn("p99_us", case["review"])
        self.assertNotIn("rps", case["review"])

    def test_threshold_and_incomplete_pairs(self):
        self.assertEqual(compare([row("candidate", 10, 3)]), [])
        baseline = row("baseline", 100, 100)
        case, = compare([baseline, row("candidate", 95, 105)])
        self.assertEqual(case["review"], [])
        case, = compare([baseline, row("candidate", 94, 100)])
        self.assertEqual(case["review"], ["rps"])


class RecordedData(unittest.TestCase):
    def setUp(self):
        import json
        from pathlib import Path
        from concurrency_report import validate

        self.validate = validate
        record = Path(__file__).with_name("concurrency") / "default.json"
        self.report = json.loads(record.read_text())

    def test_burst_pairs_compare_the_same_binaries_with_matching_policies(self):
        import json
        from pathlib import Path

        folder = Path(__file__).with_name("concurrency")
        names = ("default", "queued", "budget")
        reports = {name: json.loads((folder / f"{name}.json").read_text()) for name in names}
        for report in reports.values():
            self.validate(report)
            self.assertIsNone(report["tuning"])
            self.assertEqual(reports["default"]["sha256"], report["sha256"])
        for name in names:
            self.assertEqual(reports[name]["workloads"], ["budget" if name == "budget" else "chat"])
            self.assertEqual(reports[name]["levels"], [8 if name == "budget" else 256])
            self.assertEqual(reports[name]["machine"], reports["default"]["machine"])
        self.assertIsNone(reports["default"]["shared_tuning"])
        self.assertIsNone(reports["budget"]["shared_tuning"])
        gate = reports["queued"]["shared_tuning"]["upstreams"]["loop"]
        self.assertEqual((gate["min"], gate["initial"], gate["max"]), (16, 16, 16))

    def test_archived_pairs_are_complete(self):
        self.validate(self.report)
        self.report["rows"].pop()
        with self.assertRaisesRegex(ValueError, "missing"):
            self.validate(self.report)

    def test_refusals_and_usage_loss_invalidate_the_comparison(self):
        for counter in ("refused", "errors", "dropped", "access_logs_dropped"):
            self.report["rows"][0][counter] = 1
            with self.assertRaisesRegex(ValueError, "loss"):
                self.validate(self.report)
            self.report["rows"][0][counter] = 0

    def test_metrics_are_recalculated(self):
        self.report["rows"][0]["rps"] *= 2
        with self.assertRaisesRegex(ValueError, "throughput"):
            self.validate(self.report)
