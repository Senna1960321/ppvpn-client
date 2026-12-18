"""Replay the simulator job's scope call for tunnel inputs."""

import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]


class IosAppScope(unittest.TestCase):
    def test_ios_app_inputs(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        job = workflow.split("\n  ios:\n", 1)[1]
        scope = job.split("run: tools/ci-changes.sh", 1)[1].split(">>", 1)[0]
        args = shlex.split(scope)
        with tempfile.TemporaryDirectory() as directory:
            gh = Path(directory) / "gh"
            gh.write_text('#!/bin/sh\necho "$CHANGED"\n')
            gh.chmod(0o755)
            env = dict(PATH=directory + os.pathsep + os.environ["PATH"], GITHUB_EVENT_NAME="pull_request",
                       PR_BASE_SHA="base", GITHUB_REPOSITORY="test/test", GITHUB_SHA="head", RUNNER_OS="macOS")
            for path, ios, desktop in (
                ("crates/tunnel-host/include/ppvpn_tunnel.h", True, False),
                ("crates/tunnel-host/scripts/build-xcframework.sh", True, False),
                ("crates/tunnel-host/scripts/build-android.sh", False, False),
                ("crates/tunnel-host/src/lib.rs", False, False),
                ("apps/flutter/runner/ios/PacketTunnel/Tunnel.exports", True, True),
            ):
                for caller, expected in ((args, ios), (["macOS"], desktop), (["Windows"], desktop)):
                    with self.subTest(path=path, caller=caller):
                        output = subprocess.check_output(
                            [ROOT / "tools/ci-changes.sh", *caller], text=True, env=dict(env, CHANGED=path))
                        flags = dict(line.split("=", 1) for line in output.splitlines())
                        self.assertEqual(flags["flutter"], str(expected).lower())
                        self.assertEqual(flags["android"], "true")
