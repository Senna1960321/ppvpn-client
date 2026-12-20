"""Check actual profile applications with no processes, network or wall-clock wait."""

from argparse import Namespace
import itertools
import tempfile
import unittest
from unittest.mock import patch

import soak


class ProfileChanges(unittest.TestCase):
    def test_every_scheduled_apply_changes_the_routing_rules(self):
        with tempfile.TemporaryDirectory() as out, \
                patch.object(soak.measure, "netem_namespace", return_value=None), \
                patch.object(soak.subprocess, "Popen") as node, \
                patch.object(soak.measure, "Engine") as engine, \
                patch.object(soak, "loads", return_value={}), \
                patch.object(soak, "sampler"), patch.object(soak, "time") as clock:
            node.return_value.stdout.readline.return_value = '{"ss_port":1,"anytls_port":2,"certificate":"test"}'
            engine.return_value.process.poll.return_value = None
            clock.monotonic.side_effect = itertools.count()
            soak.run(Namespace(engine="test=fixture", out=out, node_cpus=None, fakenode="fixture",
                               engine_cpus=None, sample_seconds=1, cycle_seconds=1, hours=0.01, apply_seconds=1))
            profiles = [call.args[1]["profile"] for call in engine.return_value.call.call_args_list
                        if call.args[0] == "apply-profile"]
            self.assertGreaterEqual(len(profiles), 3)
            for previous, current in zip(profiles, profiles[1:]):
                self.assertNotEqual(previous["routing"]["rules"], current["routing"]["rules"],
                                    current["revision"])
