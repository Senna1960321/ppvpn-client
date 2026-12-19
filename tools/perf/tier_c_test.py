"""Use loadgen's JSON and exit contract without a network namespace."""

import json
import subprocess
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import measure


FAILED = dict(bytes_sent=0, bytes_received=0, connections=0, failed_connections=1,
              stalled_connections=0, elapsed_ms=0)


def process(row, code=1):
    return subprocess.CalledProcessError(code, ["loadgen"], output=json.dumps(row))


class TierC(unittest.TestCase):
    def setUp(self):
        self.args = SimpleNamespace(loadgen="loadgen", load_cpus=None, c_load_seconds=1, idle_seconds=0)
        self.ports = {"sink_port": 1, "ss_port": 2, "anytls_port": 3}

    @patch.object(measure, "Engine")
    @patch.object(measure.subprocess, "run")
    def test_failed_loads_are_counted_without_latency_samples(self, run, engine):
        engine.return_value.call.return_value = dict(listen="localhost", port=1, username="", password="")
        run.side_effect = [process(dict(FAILED, failed_connections=n)) for n in (1, 8, 10) * 2]
        row = measure.measure_tier_c(self.args, ".", self.ports, {}, "rust", "engine", "loss")
        for node in measure.PROFILE_NODES:
            key = f"loss.{node}"
            self.assertEqual(row[f"{key}.connect_failed"], 10)
            self.assertEqual(row[f"{key}.stream_failed"], 9)
            self.assertEqual(row[f"{key}.tput8_mbit"], 0)
            self.assertNotIn(f"{key}.connect_p50_us", row)
            self.assertNotIn(f"{key}.rtt_p99_us", row)
        engine.return_value.stop.assert_called_once()

    @patch.object(measure.subprocess, "run")
    def test_strict_and_soak_loads_still_propagate_command_failure(self, run):
        run.side_effect = process(FAILED)
        for failures_ok in (False, True):
            with self.assertRaises(subprocess.CalledProcessError):
                measure.loadgen(self.args, None, self.ports, "stream", failures_ok=failures_ok)

    @patch.object(measure, "Engine")
    @patch.object(measure.subprocess, "run")
    def test_command_failure_is_not_a_measurement(self, run, engine):
        engine.return_value.call.return_value = dict(listen="localhost", port=1, username="", password="")
        for error in (process(FAILED, 2), process({"failed_connections": 1}),
                      process(dict(FAILED, connections=1)), process(dict(FAILED, failed_connections=0)),
                      subprocess.CalledProcessError(1, ["loadgen"], output="bad record")):
            with self.subTest(error=error), self.assertRaises(subprocess.CalledProcessError):
                run.side_effect = error
                measure.measure_tier_c(self.args, ".", self.ports, {}, "rust", "engine", "loss")


if __name__ == "__main__":
    unittest.main()
