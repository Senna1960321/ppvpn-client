"""Run the pinned Flutter installer with an existing SDK and no network."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/install-flutter.sh"


class FlutterSDK(unittest.TestCase):
    def run_cached(self, reported):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk = root / "SDK path"
            flutter = sdk / "flutter/bin/flutter"
            flutter.parent.mkdir(parents=True)
            flutter.write_text('#!/bin/sh\n[ "$1" = --version ] || exit 9\nprintf "%s\\n" "$REPORT"\n')
            flutter.chmod(0o755)
            path = root / "github_path"
            path.write_text("existing-entry\n")
            # Keep Git changes local to this fixture. Never download an SDK.
            (root / "curl").write_text("#!/bin/sh\nexit 23\n")
            (root / "curl").chmod(0o755)
            env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ["PATH"],
                       GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GITHUB_PATH=str(path),
                       REPORT=reported)
            result = subprocess.run(["bash", SCRIPT, sdk], capture_output=True, text=True, env=env)
            entries = path.read_text().splitlines()
            self.assertTrue(flutter.is_file())
            return result, entries, str(flutter.parent)

    def test_matching_sdk_is_added_to_path(self):
        version = self.pin()
        result, entries, expected = self.run_cached(f"Flutter assets will be downloaded locally.\nFlutter {version} • channel stable\r\nTools • Dart")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(entries, ["existing-entry", expected])

    @staticmethod
    def pin():
        return next(line.split("=", 1)[1] for line in SCRIPT.read_text().splitlines()
                    if line.startswith("version="))

    def test_wrong_or_unknown_version_never_reaches_path(self):
        pin = self.pin()
        for report in ("Flutter 3.19.1 • channel stable", f"Flutter {pin}0 • channel stable",
                       f"Flutter {pin}-beta • channel beta", "No version"):
            with self.subTest(report=report):
                result, entries, _ = self.run_cached(report)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(pin, result.stderr)
                self.assertEqual(entries, ["existing-entry"])
