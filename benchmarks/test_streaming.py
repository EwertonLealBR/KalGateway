import unittest

from streaming_report import load, validate


class StreamingReport(unittest.TestCase):
    def test_published_data(self):
        validate(*load())

    def test_reject_misleading_data(self):
        for change in ({"ttft_p50_us": 99999999}, {"ttft_p95_us": -1}, {"rps": 1},
                       {"failed": 1}, {"errors": 1}, {"repeat": 99}):
            with self.subTest(change=change):
                stream, control, startup = load()
                stream["rows"][0].update(change)
                with self.assertRaises(ValueError):
                    validate(stream, control, startup)

    def test_reject_mismatched_control(self):
        stream, control, startup = load()
        control["sha256"]["driver"] = "different"
        with self.assertRaises(ValueError):
            validate(stream, control, startup)
