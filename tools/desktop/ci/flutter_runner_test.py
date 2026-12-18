"""Run the platform template step with Flutter's preserve-existing-file behavior."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


BUILD = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/ci-build.sh"


class FlutterRunner(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.app = Path(tmp.name) / "existing app"
        for path in ("lib", "test", "runner/android", "ios", "build"):
            (self.app / path).mkdir(parents=True)
        self.kept = ("lib/main.dart", "pubspec.lock", "pubspec.yaml", "test/local.dart",
                     "ios/Runner", "build/cache")
        for name in self.kept:
            (self.app / name).write_text(name)
        (self.app / "runner/android/Activity.kt").write_text("overlay")
        build = BUILD.read_text()
        start = build.index('if [ "$os" != checks ]; then')
        end = build.index("flutter pub get --enforce-lockfile", start)
        self.prepare = build[start:end]
        flutter = Path(tmp.name) / "flutter"
        flutter.write_text("""#!/usr/bin/env bash
set -eu
[ "$1" = create ]
mkdir -p "${!#}"
cd "${!#}"
echo template > pubspec.lock
[ "$FAIL" = no ] || exit 1
mkdir -p android test
[ -e android/gradle ] || echo original > android/gradle
echo sample > test/widget_test.dart
touch .metadata
""")
        flutter.chmod(0o755)
        self.env = {**os.environ, "PATH": tmp.name + os.pathsep + os.environ["PATH"],
                    "app": str(self.app), "os": "android", "FAIL": "no"}

    def prepare_runner(self):
        return subprocess.run(["bash", "-euc", self.prepare], cwd=self.app, env=self.env)

    def test_second_build_reapplies_the_overlay_to_a_fresh_template(self):
        self.prepare_runner().check_returncode()
        gradle = self.app / "android/gradle"
        gradle.write_text("edited on the first build")
        self.prepare_runner().check_returncode()
        self.assertEqual(gradle.read_text().strip(), "original")
        self.assertEqual((self.app / "android/Activity.kt").read_text(), "overlay")
        self.assertFalse((self.app / "test/widget_test.dart").exists())
        for name in self.kept:
            self.assertEqual((self.app / name).read_text(), name)

    def test_failed_creation_leaves_the_app_untouched(self):
        self.env["FAIL"] = "yes"
        self.assertNotEqual(self.prepare_runner().returncode, 0)
        self.assertFalse((self.app / "android").exists())
        for name in self.kept:
            self.assertEqual((self.app / name).read_text(), name)
