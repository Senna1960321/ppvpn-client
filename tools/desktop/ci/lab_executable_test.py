"""Exercise only the artifact handoff in the Linux system-test driver."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]


class LabExecutable(unittest.TestCase):
    def run_driver(self, work, messages):
        # No network, host tools or privileges. Record the arguments that
        # would be passed to each of the six runners.
        for name, command in {
            "cargo": 'printf "%s\\n" "$MESSAGES"',
            "go": "exit 0",
            "tcpdump": "exit 0",
            "sudo": 'printf "%s\\n" "$6" >> "$RUNNER_TEMP/calls"',
        }.items():
            stub = work / name
            stub.write_text("#!/bin/sh\n" + command + "\n")
            stub.chmod(0o755)
        return subprocess.run(
            ["bash", "tools/test-system-linux.sh", "network-change"], cwd=ROOT,
            env={**os.environ, "PATH": str(work) + os.pathsep + os.environ["PATH"],
                 "MESSAGES": "\n".join(map(json.dumps, messages)), "RUNNER_TEMP": str(work)},
            text=True, capture_output=True,
        )

    def test_every_runner_gets_the_current_executable(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            binary = work / "custom output" / "ppvpn-core-lab"
            binary.parent.mkdir()
            binary.touch(mode=0o755)
            result = self.run_driver(work, [
                {"reason": "compiler-artifact", "target": {"name": "other"}, "executable": "other"},
                {"reason": "compiler-artifact", "target": {"name": "ppvpn-core-lab"},
                 "executable": str(binary)},
                {"reason": "build-finished", "success": True},
            ])
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((work / "calls").read_text().splitlines(), [str(binary)] * 6)

    def test_missing_artifact_stops_before_the_first_runner(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            result = self.run_driver(work, [{"reason": "build-finished", "success": True}])
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((work / "calls").exists())
