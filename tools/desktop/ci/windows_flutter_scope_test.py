"""Exercise the CI change detector for Windows-only Flutter build inputs."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
WINDOWS = "tools/desktop/windows/"


class WindowsFlutterScope(unittest.TestCase):
    def test_flutter_and_mobile_scopes(self):
        with tempfile.TemporaryDirectory() as directory:
            gh = Path(directory) / "gh"
            gh.write_text('#!/bin/sh\nprintf "%s\\n" "$CHANGED_FILES"\n')
            gh.chmod(0o755)
            env = {**os.environ, "PATH": directory + os.pathsep + os.environ["PATH"],
                   "GITHUB_EVENT_NAME": "pull_request", "PR_BASE_SHA": "base",
                   "GITHUB_REPOSITORY": "fixture/repo", "GITHUB_SHA": "head"}
            shared = "apps/flutter/pubspec.yaml"
            helper = WINDOWS + "build-winsparkle.ps1"
            cases = [
                ([helper], "windows"),
                ([WINDOWS + "winsparkle-0.9.2-fullscreen.patch"], "windows"),
                ([WINDOWS + "update_fullscreen.h"], "windows"),
                ([WINDOWS + "window-manager-hidden-layout.cmake"], "windows"),
                ([WINDOWS + "prepare-client-upgrade-qa.ps1"], "none"),
                ([WINDOWS + "README.md"], "none"),
                ([shared], "all"),
                ([shared, helper], "all"),
            ]
            for files, expected in cases:
                for runner in ("Windows", "Linux", "macOS", ""):
                    with self.subTest(files=files, runner=runner):
                        # Non-matrix callers use the classifier without a runner.
                        command = [str(ROOT / "tools/ci-changes.sh")] + ([runner] if runner else [])
                        output = subprocess.check_output(command, text=True,
                                                         env={**env, "CHANGED_FILES": "\n".join(files)})
                        scope = dict(line.split("=", 1) for line in output.splitlines())
                        flutter = expected == "all" or (expected == "windows" and runner == "Windows")
                        self.assertEqual(scope["flutter"], "true" if flutter else "false")
                        self.assertEqual(scope["android"], "true" if expected == "all" else "false")
                        self.assertEqual(scope["tunnel"], "false")


if __name__ == "__main__":
    unittest.main()
