"""Run the CI scope script with local GitHub compare responses."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / "ci-changes.sh"


def renamed(source, destination):
    return {"status": "renamed", "previous_filename": source, "filename": destination}


class RenameScope(unittest.TestCase):
    def selected(self, files, event="pull_request"):
        with tempfile.TemporaryDirectory() as directory:
            # Exercise the actual --jq expression, not a list of paths chosen by the test.
            gh = Path(directory) / "gh"
            gh.write_text('#!/bin/sh\n[ "$1" = api ] && [ "$3" = --jq ] || exit 1\nexec jq -r "$4"\n')
            gh.chmod(0o755)
            env = {**os.environ, "PATH": directory + os.pathsep + os.environ["PATH"],
                   "GITHUB_EVENT_NAME": event, "PR_BASE_SHA": "base", "PUSH_BEFORE": "base",
                   "GITHUB_REPOSITORY": "fixture/repo", "GITHUB_SHA": "head"}
            output = subprocess.check_output(["bash", str(SCRIPT)], env=env, text=True,
                                             input=json.dumps({"files": files}))
            return {line.split("=")[0] for line in output.splitlines() if line.endswith("=true")}

    def test_move_out_of_flutter_still_builds_the_app(self):
        font = "apps/flutter/assets/fonts/JetBrainsMono-Regular.ttf"
        for event in ("pull_request", "push"):
            with self.subTest(event=event):
                self.assertEqual(self.selected([renamed(font, "docs/font.ttf")], event),
                                 {"flutter", "android"})

    def test_both_affected_jobs_run(self):
        move = renamed("crates/tunnel-host/src/lib.rs", "apps/flutter/rust/src/lib.rs")
        self.assertEqual(self.selected([move]), {"code", "tunnel", "flutter", "android"})

    def test_ordinary_changes_keep_their_scope(self):
        self.assertEqual(self.selected([{"status": "modified", "filename": "docs/logo.png"}]), set())
        self.assertEqual(self.selected([renamed("docs/logo.png", "apps/flutter/assets/brand/logo.png")]),
                         {"flutter", "android"})

    def test_flutter_scripts_select_script_checks_without_workspace_builds(self):
        for script in ("ci-build.sh", "install-flutter.sh", "android-distribution.py"):
            path = "apps/flutter/scripts/" + script
            for change in ({"filename": path}, renamed(path, "docs/example")):
                with self.subTest(change=change):
                    self.assertEqual(self.selected([change]),
                                     {"flutter", "android", "macpkg", "flutter_scripts"})
        self.assertEqual(self.selected([{"filename": "apps/flutter/lib/main.dart"}]),
                         {"flutter", "android"})

    def test_compare_limit_counts_files_before_expanding_renames(self):
        moves = [renamed(f"docs/{i}.md", f"docs/archive/{i}.md") for i in range(300)]
        self.assertEqual(self.selected(moves[:-1]), set())
        self.assertEqual(self.selected(moves),
                         {"code", "flutter", "android", "deps", "lock", "memory", "tunnel", "macpkg", "flutter_scripts"})
