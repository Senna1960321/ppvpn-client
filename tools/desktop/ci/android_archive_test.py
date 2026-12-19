"""Run the final native library check on APK and App Bundle ZIP fixtures."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import zipfile


SCRIPT = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/ci-build.sh"


class AndroidArchive(unittest.TestCase):
    def test_exact_library_entries_and_per_abi_runtime(self):
        script = SCRIPT.read_text()
        start = script.index("    # Both libraries for both ABIs")
        end = script.index("    # AABs use JAR", start)
        for prefix in ("", "base/"):
            with tempfile.TemporaryDirectory() as root:
                runtime = Path(root, "android/app/src/main/jniLibs/arm64-v8a/libc++_shared.so")
                runtime.parent.mkdir(parents=True)
                runtime.touch()
                expected = {f"{prefix}lib/{abi}/libppvpn_{name}.so"
                            for abi in ("arm64-v8a", "x86_64") for name in ("flutter", "tunnel")}
                expected.add(prefix + "lib/arm64-v8a/libc++_shared.so")
                target = prefix + "lib/x86_64/libppvpn_tunnel.so"
                for missing, substitute in (
                    (None, None),
                    (target, "assets/" + target),
                    (target, target + ".old"),
                    (prefix + "lib/arm64-v8a/libc++_shared.so", prefix + "lib/x86_64/libc++_shared.so"),
                ):
                    with self.subTest(prefix=prefix, substitute=substitute):
                        bundle = Path(root, "fixture.aab" if prefix else "fixture.apk")
                        with zipfile.ZipFile(bundle, "w") as z:
                            for name in expected:
                                z.writestr(substitute if name == missing else name, b"fixture")
                        run = subprocess.run(["bash", "-euc", script[start:end]], cwd=root,
                                             env=dict(os.environ, bundle=str(bundle), inner=prefix),
                                             text=True, capture_output=True)
                        if missing:
                            self.assertNotEqual(run.returncode, 0)
                            self.assertIn(missing, run.stderr)
                        else:
                            self.assertEqual(run.returncode, 0, run.stderr)
