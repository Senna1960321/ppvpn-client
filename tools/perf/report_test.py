"""Regression checks for report.py compare, using measured median values."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class EmptyReport(unittest.TestCase):
    def test_unmeasured_engine_does_not_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            def run(*args):
                return subprocess.run([sys.executable, str(Path(__file__).resolve().with_name("report.py")), *args],
                                      cwd=tmp, text=True, capture_output=True)

            log = Path(tmp) / "run.log"
            log.write_text('PERF {"profile": "tierb", "engine": "go", "idle_cpu_pct": 0.1}\n')
            args = ("collect", "--sha", "abcdef0", "--engine")
            measured = run(*args, "go", log)
            self.assertEqual(measured.returncode, 0, measured.stderr)
            (Path(tmp) / "go.json").write_text(measured.stdout)
            empty = dict(schema=1, sha="abcdef0", engine="rust", metrics={})
            (Path(tmp) / "empty.json").write_text(json.dumps(empty))
            for command in [(*args, "rust", log), ("check", "empty.json"),
                            ("compare", "empty.json", "--baseline", "go.json")]:
                with self.subTest(command=command):
                    result = run(*command)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("no metrics", result.stderr)
            sized = run(*args, "rust", "--size", f"binary={log}")
            self.assertEqual(sized.returncode, 0, sized.stderr)
            self.assertIn("size.binary.size_bytes", json.loads(sized.stdout)["metrics"])


class Compare(unittest.TestCase):
    def compare(self, old, new, *, against="baseline"):
        with tempfile.TemporaryDirectory() as tmp:
            def data(name, rows):
                metrics = {k: {"median": v, "rounds": [v]} for k, v in rows.items()}
                path = Path(tmp) / name
                path.write_text(json.dumps(dict(schema=1, sha="abcdef0", engine="rust", metrics=metrics)))
                return path
            result = subprocess.run(
                [sys.executable, str(Path(__file__).with_name("report.py")), "compare",
                 data("new", new), "--" + against, data("old", old)], text=True, capture_output=True,
            )
            self.assertEqual(result.stderr, "")
            return result

    def test_inclusive_throughput_and_latency_limits(self):
        throughput = "tierb.test.tput8_mbit"
        latency = "tierb.test.connect_p50_us"
        old = {throughput: 100, latency: 100}
        at_limit = self.compare(old, {throughput: 95, latency: 110})
        self.assertEqual(at_limit.returncode, 0, at_limit.stdout)
        over = self.compare(old, {throughput: 94.9, latency: 111})
        self.assertEqual(over.returncode, 1)
        for metric in old:
            self.assertIn(f"- {metric}:", over.stdout)

    def test_main_size_limit(self):
        size = "size.cli.size_bytes"
        for amount, code in [(1020, 0), (1021, 1)]:
            result = self.compare({size: 1000}, {size: amount}, against="main")
            self.assertEqual(result.returncode, code, result.stdout)

    def test_zero_idle_cpu_is_a_measurement(self):
        idle = "tierb.test.idle_cpu_pct"
        self.assertEqual(self.compare({}, {idle: 1}).returncode, 0)
        self.assertEqual(self.compare({idle: 0}, {idle: 0}).returncode, 0)
        increase = self.compare({idle: 0}, {idle: 0.1})
        self.assertEqual(increase.returncode, 1, increase.stdout)
        self.assertIn(f"- {idle}:", increase.stdout)


if __name__ == "__main__":
    unittest.main()
