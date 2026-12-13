"""Exercise the native app staging paths with stale default Cargo outputs."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
SERVICE = "tools/desktop/build-service.sh"


class NativeOutputs(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.target = self.root / "configured output"
        (self.root / "tools/desktop").mkdir(parents=True)
        for script in (ROOT / "tools/desktop").glob("*.sh"):
            shutil.copy2(script, self.root / "tools/desktop")
        cargo = self.root / "cargo"
        cargo.write_text("""#!/bin/sh
set -eu
test "$PWD" = "$root"
case "$1" in
  metadata) printf '{"target_directory":"%s"}\\n' "$root/configured output" ;;
  build) ;;
  *) exit 1 ;;
esac
""")
        cargo.chmod(0o755)
        self.env = dict(os.environ, root=str(self.root), PATH=f"{self.root}:{os.environ['PATH']}")

    def outputs(self, artifact):
        for directory, marker in (("target", "old"), (self.target, "current")):
            file = self.root / directory / artifact
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(marker)

    def test_service_helpers(self):
        for platform, triple, suffix in (
            ("macos-arm64", "aarch64-apple-darwin", ""),
            ("windows", "x86_64-pc-windows-msvc", ".exe"),
        ):
            with self.subTest(platform=platform):
                helpers = ("ppvpn-service", "ppvpn-service-install", "ppvpn-service-uninstall")
                for name in helpers:
                    self.outputs(f"{triple}/service/{name}{suffix}")
                subprocess.run(["bash", self.root / SERVICE, platform], cwd=self.root / "tools",
                               env=self.env, check=True, stdout=subprocess.DEVNULL)
                for name in helpers:
                    staged = self.root / "build/binaries" / f"{name}-{triple}{suffix}"
                    self.assertEqual(staged.read_text(), "current")

    def test_missing_new_helper_does_not_fall_back_to_target(self):
        triple = "aarch64-apple-darwin"
        artifact = f"{triple}/service/ppvpn-service"
        self.outputs(artifact)
        (self.target / artifact).unlink()
        result = subprocess.run(["bash", self.root / SERVICE, "macos-arm64"], env=self.env,
                                capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(self.target / artifact).encode(), result.stderr)
        self.assertFalse((self.root / f"build/binaries/ppvpn-service-{triple}").exists())

    def test_macos_flutter_bridge(self):
        self.outputs("aarch64-apple-darwin/release/libppvpn_flutter.dylib")
        script = (ROOT / "apps/flutter/scripts/ci-build.sh").read_text()
        start = script.index('if [ "$os" = checks ]; then\n  exit 0')
        end = script.index('if [ "$os" = android ]; then\n  # versionCode', start)
        stage = script[start:end] + 'cat "$lib/libppvpn_flutter.dylib"\n'
        result = subprocess.check_output(["bash", "-euc", stage], cwd=self.root / "tools",
                                         env=dict(self.env, os="macos", MACOS_ARCHS="arm64"))
        self.assertEqual(result, b"current")
