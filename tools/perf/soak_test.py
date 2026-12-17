"""Run one short soak cycle with local fixtures and no engine or network."""

import csv
import io
from pathlib import Path
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import soak


class Soak(unittest.TestCase):
    def cycle(self, fault=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        args = SimpleNamespace(engine="test=fixture", out=tmp.name, fakenode="fixture",
                               engine_cpus=None, node_cpus=None, sample_seconds=30,
                               cycle_seconds=60, apply_seconds=60, hours=1 / 3600)
        node = Mock(stdout=io.StringIO('{"certificate":"fixture"}\n'))
        engine = Mock()
        engine.process.poll.return_value = None
        engine.call.side_effect = lambda op, body=None: body["node_id"] if op == "get-local-proxy-credential" else None
        sampled = threading.Event()

        def sample(_):
            sampled.set()
            if fault == "sampler":
                raise OSError("sampler interrupted")
            return {"fds": 5}

        def load(_, credential, *args, **kwargs):
            self.assertTrue(sampled.wait(3))
            if fault == "worker" and credential == "ss":
                raise RuntimeError("worker interrupted")
            return {"connections": 3, "failed_connections": 1}

        with patch.object(soak.measure, "netem_namespace", return_value=None), \
                patch.object(soak.subprocess, "Popen", return_value=node), \
                patch.object(soak.measure, "Engine", return_value=engine), \
                patch.object(soak.measure, "profile", return_value={}), \
                patch.object(soak.measure, "loadgen", side_effect=load), \
                patch.object(soak, "sample", side_effect=sample):
            if fault:
                with self.assertRaisesRegex((RuntimeError, OSError), f"{fault} interrupted"):
                    soak.run(args)
            else:
                soak.run(args)
        engine.stop.assert_called_once()
        node.wait.assert_called_once()
        status = (root / "status").read_text().strip()
        if fault:
            self.assertEqual(status, f"FAILED {fault} interrupted")
        else:
            self.assertEqual(status, "OK")
            with (root / "loads.csv").open() as stream:
                rows = list(csv.DictReader(stream))
            self.assertEqual(len(rows), 6)
            self.assertEqual(sum(int(row["failed"]) for row in rows), 6)

    def test_load_worker_error(self):
        self.cycle("worker")

    def test_sampling_error(self):
        self.cycle("sampler")

    def test_measured_failures_still_count(self):
        self.cycle()
