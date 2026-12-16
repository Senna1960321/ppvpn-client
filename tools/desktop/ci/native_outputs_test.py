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
    def test_windows_agent_uses_the_build_executable(self):
        source = (ROOT / "apps/flutter/scripts/package-windows.ps1").read_text()
        native = source[source.index("function Invoke-Native"):source.index("function Get-Sha256")]
        select = source[source.index("if ($PushAgent) {"):source.index("# --- 4. stage")]
        script = self.root / "select.ps1"
        script.write_text('''$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3
$repo = $env:root
$PushAgent = $env:provided
$cargoTargetDir = Join-Path $repo "configured output"
''' + native + select + 'Get-Content -LiteralPath $agentExe\n')
        name = "ppvpn-push-agent.exe"
        old = self.target / "release" / name
        old.parent.mkdir(parents=True)
        old.write_text("old")
        self.outputs(f"native-triple/release/{name}")
        exe = self.target / "native-triple/release" / name
        artifact = json.dumps({"reason": "compiler-artifact", "target": {"name": "ppvpn-push-agent"},
                               "executable": str(exe)})
        done = json.dumps({"reason": "build-finished", "success": True})

        def run(messages, provided=""):
            return subprocess.run(["pwsh", "-NoProfile", "-File", script], capture_output=True, text=True,
                                  env=dict(self.env, messages=messages, provided=provided))

        for result in (run(artifact + "\n" + done), run(done, str(exe))):
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines()[-1], "current")
        for messages in (done, artifact + "\n" + artifact):
            self.assertNotEqual(run(messages).returncode, 0)
