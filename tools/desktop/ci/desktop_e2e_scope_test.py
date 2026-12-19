"""Desktop integration and the memory harness build fixtures from the same Go module."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]


class DesktopFixtureScope(unittest.TestCase):
    def test_changed_inputs_select_the_consumers(self):
        with tempfile.TemporaryDirectory() as directory:
            gh = Path(directory) / "gh"
            gh.write_text('#!/bin/sh\nprintf "%s\\n" "$CHANGED_FILES"\n')
            gh.chmod(0o755)
            env = {**os.environ, "PATH": directory + os.pathsep + os.environ["PATH"],
                   "GITHUB_EVENT_NAME": "pull_request", "PR_BASE_SHA": "base",
                   "GITHUB_REPOSITORY": "fixture/repo", "GITHUB_SHA": "head"}
            fixture = "test/fakenode/main.go"
            cases = [
                (fixture, "desktop", False),
                ("test/go.mod", "desktop", True),
                ("test/go.sum", "desktop", True),
                ("test/fakenode/README.md", "none", False),
                ("test/perf/fakenode/main.go", "none", True),
                ("apps/flutter/lib/main.dart\n" + fixture, "all", False),
            ]
            for files, expected, memory in cases:
                for runner in ("Windows", "macOS", "Linux", ""):
                    with self.subTest(files=files, runner=runner):
                        output = subprocess.check_output(
                            [str(ROOT / "tools/ci-changes.sh")], text=True,
                            env={**env, "RUNNER_OS": runner, "CHANGED_FILES": files},
                        )
                        scope = dict(line.split("=", 1) for line in output.splitlines())
                        self.assertEqual(scope["memory"], "true" if memory else "false")
                        desktop = expected == "desktop" and runner in ("Windows", "macOS")
                        self.assertEqual(scope["flutter"], "true" if desktop or expected == "all" else "false")
                        self.assertEqual(scope["android"], "true" if expected == "all" else "false")
                        self.assertEqual(scope["tunnel"], "false")
                        self.assertEqual(scope["macpkg"], "false")
