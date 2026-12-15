"""The desktop integration test builds the fixture from the test Go module."""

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
                (fixture, "desktop"),
                ("test/go.mod", "desktop"),
                ("test/go.sum", "desktop"),
                ("test/fakenode/README.md", "none"),
                ("test/perf/fakenode/main.go", "none"),
                ("apps/flutter/lib/main.dart\n" + fixture, "all"),
            ]
            for files, expected in cases:
                for runner in ("Windows", "macOS", "Linux", ""):
                    with self.subTest(files=files, runner=runner):
                        output = subprocess.check_output(
                            [str(ROOT / "tools/ci-changes.sh")], text=True,
                            env={**env, "RUNNER_OS": runner, "CHANGED_FILES": files},
                        )
                        scope = dict(line.split("=", 1) for line in output.splitlines())
                        desktop = expected == "desktop" and runner in ("Windows", "macOS")
                        self.assertEqual(scope["flutter"], "true" if desktop or expected == "all" else "false")
                        self.assertEqual(scope["android"], "true" if expected == "all" else "false")
                        self.assertEqual(scope["tunnel"], "false")
                        self.assertEqual(scope["macpkg"], "false")
