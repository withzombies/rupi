"""Counter fixtures and a private loopback server. No inference."""

import json
import runpy
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

SCRIPT = Path(__file__).with_name("swarm-rate")
report = runpy.run_path(str(SCRIPT))["report"]


def sample(ts, tokens, prefill=0, active=0):
    return dict(
        ts=ts,
        decode_tokens_total=tokens,
        prefill_tokens_total=prefill,
        requests_active=active,
        requests_queued=0,
    )


class Rates(unittest.TestCase):
    def test_busy_windows_report_coverage_and_ignore_short_tails(self):
        rows = [sample(t, min(t, 60) * 400, active=24) for t in range(0, 90, 10)]
        info = report(rows, 400)["busy_minutes"]
        self.assertEqual(info["windows"], 3)
        self.assertEqual(info["at_90_percent"], 1)
        self.assertEqual(info["at_target"], 1)
        self.assertAlmostEqual(info["median_tps"], 333.333, places=3)
        rows = [sample(t, 500 * t, active=23) for t in range(100)]
        info = report(rows, 400)["busy_minutes"]
        self.assertEqual(info["windows"], 0)
        self.assertIsNone(info["median_tps"])

    def test_minute_rates_count_fast_small_teams_too(self):
        rows = [sample(t, 405*t, active=6) for t in range(81)]
        info = report(rows, 400)
        self.assertEqual(info["busy_minutes"]["windows"], 0)
        self.assertEqual(info["rolling_minutes"]["windows"], 3)
        self.assertEqual(info["rolling_minutes"]["at_target"], 3)
        self.assertEqual(info["rolling_minutes"]["median_tps"], 405)
        self.assertEqual(report(rows[:60], 400)["rolling_minutes"]["windows"], 0)

    def test_concurrency_rates_use_elapsed_time_and_separate_transitions(self):
        rows = [
            sample(0, 0, active=2), sample(1, 400, active=2),
            sample(4, 1000, 501, 2), sample(5, 1100, 501, 7),
            sample(7, 1100, 501, 7), sample(8, 1600, 501, 7),
        ]
        rates = report(rows, 400)["by_active_requests"]
        self.assertEqual(rates["2"]["tps"], 250)
        self.assertEqual(rates["2"]["decode_only_tps"], 400)
        self.assertEqual(rates["2"]["prefill"], 501)
        self.assertEqual(rates["transition"]["seconds"], 1)
        self.assertEqual(rates["7"]["seconds"], 3)
        self.assertEqual(rates["7"]["tps"], 166.667)
        self.assertEqual(rates["7"]["decode_only_tps"], 500)
        self.assertEqual(sum(d["tokens"] for d in rates.values()), 1600)

    def test_short_peak_cannot_pass_a_minute(self):
        rows = [sample(0, 800), sample(10, 5800, 0, 30), sample(12, 6000)]
        info = report(rows, 400)
        self.assertEqual(info["best_10s"]["tokens"], 5000)
        self.assertIsNone(info["best_60s"])
        self.assertEqual(info["sample_seconds_at_target"], 10)
        self.assertEqual(info["whole"]["tokens"], 5200)

    def test_actual_deltas_and_occupancy_in_an_irregular_minute(self):
        rows = [
            sample(1, 900),
            sample(10, 900, 150, 28),
            sample(20, 4900, 150, 32),
            sample(71, 25300, 390, 30),
            sample(80, 25400, 500),
            sample(85, 25400, 500),
        ]
        info = report({"metrics": rows, "summary": {"out": 24499, "sec": 84}}, 400)
        peak = info["best_60s"]
        self.assertEqual(peak["seconds"], 61)
        self.assertEqual(peak["offset"], 9)
        self.assertEqual(peak["tokens"], 24400)
        self.assertEqual(peak["prefill"], 240)
        self.assertEqual(peak["tps"], 400)
        self.assertEqual(peak["min_active"], 28)
        self.assertAlmostEqual(peak["mean_active"], (30 * 10 + 31 * 51) / 61, places=3)
        self.assertFalse(info["provider_matches_server"])
        self.assertEqual(
            info["seconds_by_activity"],
            {
                "idle": 5,
                "prefill_only": 9,
                "decode_only": 10,
                "mixed": 60,
                "waiting": 0,
            },
        )
        self.assertEqual(info["sample_seconds_at_target"], 61)

    def test_fail_closed_on_missing_samples_or_reset_counters(self):
        for rows in (
            [],
            [sample(0, 0)],
            [sample(0, 0), sample(0, 1)],
            [sample(1, 2), sample(2, 1)],
            [sample(1, 2, 5), sample(2, 3, 1)],
            [sample(1, 0), {"ts": 2}],
            [sample(0, 0), sample(float("nan"), 1)],
        ):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                report(rows, 400)

    def test_intervals_with_requests_but_no_token_increments_are_not_idle(self):
        rows = [sample(0, 1, active=2), sample(1, 1), sample(4, 1)]
        detail = report(rows, 400)["seconds_by_activity"]
        self.assertEqual(detail["waiting"], 1)
        self.assertEqual(detail["idle"], 3)

    def test_recorder_retains_only_counters_and_preserves_child_exit(self):
        class Server(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                self.send_response(200 if self.path == "/metrics" else 404)
                self.end_headers()
                self.wfile.write(
                    b"superalloy_decode_tokens_total 5\n"
                    b"superalloy_prefill_tokens_total 450\n"
                    b"superalloy_requests_active 0\n"
                    b"superalloy_requests_queued 0\n"
                    b"other_metric 10\n"
                )

        with (
            tempfile.TemporaryDirectory() as temp,
            HTTPServer(("127.0.0.1", 0), Server) as server,
        ):
            path = Path(temp) / "metrics.json"
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                result = subprocess.run(
                    [
                        sys.executable,
                        SCRIPT,
                        "--record",
                        "--port",
                        str(server.server_port),
                        path,
                        "--",
                        sys.executable,
                        "-c",
                        "raise SystemExit(7)",
                    ],
                    capture_output=True,
                    timeout=10,
                )
            finally:
                server.shutdown()
                thread.join()
            self.assertEqual(result.returncode, 7, result.stderr)
            data = json.loads(path.read_text())
            self.assertGreaterEqual(len(data), 2)
            for row in data:
                self.assertEqual(set(row), set(sample(0, 0)))
            self.assertEqual(report(data, 400)["whole"]["tokens"], 0)


if __name__ == "__main__":
    unittest.main()
