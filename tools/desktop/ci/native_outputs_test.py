"""Exercise the native app staging paths with stale default Cargo outputs."""

import json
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
  build)
    if [ -n "${messages:-}" ]; then
      case "$*" in *--message-format=json-render-diagnostics*) printf '%s' "$messages" ;; esac
    fi ;;
  *) exit 1 ;;
esac
""")
        cargo.chmod(0o755)
        # Windows Python writes CRLF. Command substitution strips only LF.
        python = self.root / "python"
        python.write_text("""#!/bin/sh
set -eu
test "$1" = -c
code=$2
shift 2
exec python3 -c "import sys; sys.stdout.reconfigure(newline=chr(13)+chr(10))
$code" "$@"
""")
        python.chmod(0o755)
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

    def bridge(self, platform, **env):
        script = (ROOT / "apps/flutter/scripts/ci-build.sh").read_text()
        start = script.index('if [ "$os" = checks ]; then\n  exit 0')
        end = script.index('if [ "$os" = android ]; then\n  # versionCode', start)
        name = "ppvpn_flutter.dll" if platform == "windows" else "libppvpn_flutter.dylib"
        stage = script[start:end] + f'cat "$lib/{name}"\n'
        return subprocess.run(["bash", "-euo", "pipefail", "-c", stage], cwd=self.root / "tools",
                              env={**self.env, "os": platform, "MACOS_ARCHS": "", **env}, capture_output=True)

    def test_macos_flutter_bridge(self):
        self.outputs("aarch64-apple-darwin/release/libppvpn_flutter.dylib")
        result = self.bridge("macos", MACOS_ARCHS="arm64")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"current")

    def test_host_bridge_follows_only_the_artifact_reported_by_cargo(self):
        for platform, name in (("windows", "ppvpn_flutter.dll"), ("macos", "libppvpn_flutter.dylib")):
            with self.subTest(platform=platform):
                old = self.target / "release" / name
                old.parent.mkdir(parents=True, exist_ok=True)
                old.write_text("old")
                self.outputs(f"native-triple/release/{name}")
                current = self.target / "native-triple/release" / name
                artifact = json.dumps({"reason": "compiler-artifact", "target": {"name": "ppvpn_flutter"},
                                       "filenames": [str(current), str(current.with_suffix(".rlib"))]})
                done = json.dumps({"reason": "build-finished", "success": True})
                result = self.bridge(platform, messages=artifact + "\n" + done)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, b"current")
                for messages in (done, artifact + "\n" + artifact):
                    self.assertNotEqual(self.bridge(platform, messages=messages).returncode, 0)

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is needed for the Windows packager")
    def test_windows_packager_validates_sparse_msix_inputs(self):
        source = (ROOT / "apps/flutter/scripts/package-windows.ps1").read_text()
        self.assertNotIn("ppvpn-push-agent.exe", source)
        select = source[source.index("# --- 3. External-Location Sparse MSIX inputs"):source.index("# --- 4. stage")]
        script = self.root / "sparse.ps1"
        script.write_text('''$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3
$PushAgent = $env:provided
$signing = ($env:signing -eq "1")
$Channel = $env:channel
$TestSparseMsix = ($env:test_sparse -eq "1")
''' + select + 'Write-Output "$msixIdentityName|$msixPublisher|$msixPublisherDisplayName"\n')

        def run(**extra):
            env = dict(self.env, provided="", signing="0", channel="", test_sparse="0",
                       PPVPN_WINDOWS_MSIX_IDENTITY_NAME="", PPVPN_WINDOWS_MSIX_PUBLISHER="",
                       PPVPN_WINDOWS_MSIX_PUBLISHER_DISPLAY_NAME="")
            env.update(extra)
            return subprocess.run(["pwsh", "-NoProfile", "-File", script], capture_output=True, text=True, env=env)

        ok_default = run()
        self.assertEqual(ok_default.returncode, 0, ok_default.stderr)
        self.assertEqual(ok_default.stdout.splitlines()[-1], "||PeakPass Labs LLC")

        ok_test = run(test_sparse="1")
        self.assertEqual(ok_test.returncode, 0, ok_test.stderr)
        self.assertEqual(ok_test.stdout.splitlines()[-1],
                         "PeakPassLabs.PPVPN.CITest|CN=PPVPN CI Sparse Test|PPVPN CI Sparse Test")

        ok_prod = run(signing="1", channel="stable",
                      PPVPN_WINDOWS_MSIX_IDENTITY_NAME="PeakPassLabsLLC.PPVPN",
                      PPVPN_WINDOWS_MSIX_PUBLISHER="CN=PeakPass Labs LLC")
        self.assertEqual(ok_prod.returncode, 0, ok_prod.stderr)
        self.assertEqual(ok_prod.stdout.splitlines()[-1],
                         "PeakPassLabsLLC.PPVPN|CN=PeakPass Labs LLC|PeakPass Labs LLC")

        for bad in (
            {"test_sparse": "1", "signing": "1"},
            {"test_sparse": "1", "channel": "stable"},
            {"PPVPN_WINDOWS_MSIX_IDENTITY_NAME": "PeakPassLabsLLC.PPVPN"},
            {"PPVPN_WINDOWS_MSIX_PUBLISHER": "CN=PeakPass Labs LLC"},
        ):
            self.assertNotEqual(run(**bad).returncode, 0, f"expected failure for {bad}")
