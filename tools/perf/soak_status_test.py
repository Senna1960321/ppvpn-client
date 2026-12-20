"""A stopped long run must not report a successful verdict."""

from argparse import Namespace
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import soak


class SoakStatus(unittest.TestCase):
    def test_restart_and_interrupt_never_expose_success(self):
        with tempfile.TemporaryDirectory() as out, \
                patch.object(soak.measure, "netem_namespace", return_value=None), \
                patch.object(soak.subprocess, "Popen") as node, \
                patch.object(soak.measure, "Engine") as engine:
            node.return_value.stdout.readline.return_value = '{"certificate":"fixture"}'
            status = Path(out, "status")
            status.write_text("OK\n")
            observed = []

            def interrupt(*args, **kwargs):
                observed.append(status.read_text().strip() if status.exists() else "running")
                raise KeyboardInterrupt

            engine.return_value.call.side_effect = interrupt
            with patch.object(soak.measure, "profile", return_value={}), self.assertRaises(KeyboardInterrupt):
                soak.run(Namespace(engine="test=fixture", out=out, node_cpus=None, fakenode="fixture",
                                   engine_cpus=None, sample_seconds=1))
            self.assertEqual((observed, status.read_text().strip()), (["running"], "FAILED KeyboardInterrupt"))
            engine.return_value.stop.assert_called_once()
            node.return_value.terminate.assert_called_once()
