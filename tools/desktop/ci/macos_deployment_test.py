"""Run the release slice loop without Xcode and verify its Cargo environment."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]


class MacOSDeployment(unittest.TestCase):
    def test_flutter_release_slices_pin_macos_minimum(self):
        script = (ROOT / "apps/flutter/scripts/ci-build.sh").read_text()
        start = script.index('elif [ "$os" = macos ] && [ -n "${MACOS_ARCHS:-}" ]; then')
        end = script.index("\nelse\n", start)
        with tempfile.TemporaryDirectory() as root:
            # Stop at Cargo. No installed toolchain, SDK or Mach-O inputs needed.
            stub = Path(root, "cargo")
            stub.write_text(
                '#!/bin/bash\n'
                'printf "%s %s\\n" "${!#}" "${MACOSX_DEPLOYMENT_TARGET:-unset}"\n'
                'mkdir -p "$target_dir/${!#}/release"\n'
                'touch "$target_dir/${!#}/release/libppvpn_flutter.dylib"\n'
            )
            stub.chmod(0o755)
            for arch, triple, inherited in (
                ("arm64", "aarch64-apple-darwin", "14.0"),
                ("x86_64", "x86_64-apple-darwin", ""),
            ):
                with self.subTest(arch=arch):
                    env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", root=root,
                               target_dir=f"{root}/target", os="macos", MACOS_ARCHS=arch)
                    env.pop("MACOSX_DEPLOYMENT_TARGET", None)
                    if inherited:
                        env["MACOSX_DEPLOYMENT_TARGET"] = inherited
                    run = subprocess.run(
                        ["bash", "-euc", "if false; then :; " + script[start:end] + "\nfi\n"],
                        env=env, text=True, capture_output=True, check=True,
                    )
                    self.assertEqual(run.stdout.splitlines(), [f"{triple} 13.0"])
