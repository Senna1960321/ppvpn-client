"""Run the platform template step with Flutter's preserve-existing-file behavior."""

import os
from pathlib import Path
import shutil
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
        shutil.copytree(BUILD.parent, self.app / "scripts")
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

    def test_removed_and_renamed_kotlin_sources_leave_the_compilation_tree(self):
        paths = [Path(f"android/app/src/{flavor}/kotlin/com/peakpassvpn/ppvpn/nested/Old.kt")
                 for flavor in ("main", "apk", "play")]
        for relative in paths:
            old = self.app / "runner" / relative
            old.parent.mkdir(parents=True)
            old.write_text("class Old")
        self.prepare_runner().check_returncode()
        for relative in paths:
            old = self.app / "runner" / relative
            self.assertTrue((self.app / relative).exists())
            old.unlink()
        renamed = paths[-1].with_name("Current.kt")
        (self.app / "runner" / renamed).write_text("class Current")
        self.prepare_runner().check_returncode()
        for relative in paths:
            self.assertFalse((self.app / relative).exists())
        self.assertEqual((self.app / renamed).read_text(), "class Current")

    def test_cleanup_preserves_untracked_files_and_locally_modified_retired_sources(self):
        base = Path("android/app/src/main/kotlin/com/peakpassvpn/ppvpn")
        generated, overlay = self.app / base, self.app / "runner" / base
        generated.mkdir(parents=True)
        overlay.mkdir(parents=True)
        local = generated / "Local.kt"
        local.write_text("untracked")
        (overlay / "Old.kt").write_text("class Old")
        self.prepare_runner().check_returncode()
        (generated / "Old.kt").write_text("local edits")
        (overlay / "Old.kt").unlink()
        self.prepare_runner().check_returncode()
        self.assertEqual((generated / "Old.kt").read_text(), "local edits")
        self.assertEqual(local.read_text(), "untracked")

    def test_replacing_a_generated_source_with_a_link_does_not_retire_it(self):
        relative = Path("android/app/src/main/kotlin/com/peakpassvpn/ppvpn/Old.kt")
        source, generated = self.app / "runner" / relative, self.app / relative
        source.parent.mkdir(parents=True)
        source.write_text("class Old")
        self.prepare_runner().check_returncode()
        local = self.app / "owned.kt"
        source.rename(local)
        generated.unlink()
        generated.symlink_to(local)
        self.prepare_runner().check_returncode()
        self.assertTrue(generated.is_symlink())
        self.assertEqual(local.read_text(), "class Old")

    def test_failed_template_creation_does_not_retire_any_previous_files(self):
        source = self.app / "runner/android/app/src/main/kotlin/com/peakpassvpn/ppvpn/Old.kt"
        source.parent.mkdir(parents=True)
        source.write_text("class Old")
        self.prepare_runner().check_returncode()
        generated = self.app / source.relative_to(self.app / "runner")
        source.unlink()
        self.env["FAIL"] = "yes"
        self.assertNotEqual(self.prepare_runner().returncode, 0)
        self.assertEqual(generated.read_text(), "class Old")
        self.env["FAIL"] = "no"
        self.prepare_runner().check_returncode()
        self.assertFalse(generated.exists())

    def test_failed_creation_leaves_the_app_untouched(self):
        self.env["FAIL"] = "yes"
        self.assertNotEqual(self.prepare_runner().returncode, 0)
        self.assertFalse((self.app / "android").exists())
        for name in self.kept:
            self.assertEqual((self.app / name).read_text(), name)
