"""Exercise the two Android staging scripts with reused ABI directories."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
ABIS = {"arm64-v8a": "aarch64-linux-android", "x86_64": "x86_64-linux-android"}
RUNTIME = "libc++_shared.so"


class AndroidLibraries(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.app = self.root / "apps/flutter"
        self.app.mkdir(parents=True)
        self.host = self.app / "build/tunnel-android"
        self.jni = self.app / "android/app/src/main/jniLibs"
        script = Path("crates/tunnel-host/scripts/build-android.sh")
        (self.root / script.parent).mkdir(parents=True)
        shutil.copy2(ROOT / script, self.root / script)
        (self.root / "tools/desktop").mkdir(parents=True)
        for helper in (ROOT / "tools/desktop").glob("*.sh"):
            shutil.copy2(helper, self.root / "tools/desktop")

        # Supply the build outputs directly. readelf prints each fixture's
        # dependency list, strip copies it, nm reports the required exports.
        ndk = self.root / "ndk"
        self.tools = ndk / "toolchains/llvm/prebuilt/linux-x86_64"
        self.write_tool("cargo", """if [ "$1" = metadata ]; then
    printf '{"target_directory":"%s/target"}' "$root"
fi""")
        self.write_tool("rustup", "exit 0")
        self.write_tool("llvm-strip", 'cp "$4" "$3"')
        self.write_tool("llvm-readelf", 'test "$1" = -d; cat "$2"')
        self.write_tool("llvm-nm", """echo " T JNI_OnLoad"
for name in settings start stop networkChanged sleep wake version; do
    echo " T Java_com_peakpassvpn_ppvpn_tunnel_TunnelHost_$name"
done""")
        (self.tools.parent / "darwin-x86_64").symlink_to(self.tools)
        self.env = dict(os.environ, root=str(self.root), app=str(self.app), os="android",
                        target_dir=str(self.root / "target"), ANDROID_NDK_HOME=str(ndk),
                        PPVPN_TUNNEL_ANDROID="",
                        PATH=str(self.tools / "bin") + os.pathsep + os.environ["PATH"])
        build = (ROOT / "apps/flutter/scripts/ci-build.sh").read_text()
        start = build.index('if [ "$os" = android ]; then\n  # The bridge')
        end = build.index('elif [ "$os" = ios ]; then', start)
        self.stage = build[start:end] + "fi\n"

    def write_tool(self, name, body):
        path = self.tools / "bin" / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text("#!/bin/bash\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    def build(self, version, bridge, host):
        for triple in ABIS.values():
            for path, text in [
                (self.tools / "sysroot/usr/lib" / triple / RUNTIME, version),
                (self.root / "target" / triple / "release/libppvpn_flutter.so", bridge),
                (self.root / "target" / triple / "mobile/libppvpn_tunnel.so", host),
            ]:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
        result = subprocess.run(["bash", "-euc", self.stage], cwd=self.app, env=self.env,
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_rebuild_changes_which_libraries_need_the_runtime(self):
        self.build("old", "", RUNTIME)
        for abi in ABIS:
            self.assertEqual((self.jni / abi / RUNTIME).read_text(), "old")
        self.build("current", RUNTIME, "")
        for abi in ABIS:
            self.assertEqual((self.jni / abi / RUNTIME).read_text(), "current")
            self.assertFalse((self.host / abi / RUNTIME).exists())
        self.build("none", "", "")
        for abi in ABIS:
            self.assertFalse((self.jni / abi / RUNTIME).exists())
        self.build("both", RUNTIME, RUNTIME)
        for abi in ABIS:
            self.assertEqual((self.jni / abi / RUNTIME).read_text(), "both")

    def test_rebuild_drops_obsolete_jni_libraries_left_by_the_old_wildcard_copy(self):
        self.build("first", "", "")
        self.env["PPVPN_TUNNEL_ANDROID"] = str(self.host)
        for abi in ABIS:
            extra = self.host / abi / "libretired.so"
            extra.write_text("previous host")
            # Older ci-build.sh copied every *.so from the prebuilt host.
            shutil.copy2(extra, self.jni / abi)
            (self.jni / abi / "keep.txt").write_text("non-library")
        self.build("second", RUNTIME, "")
        for abi in ABIS:
            self.assertEqual({p.name for p in (self.jni / abi).glob("*.so")},
                             {"libppvpn_flutter.so", "libppvpn_tunnel.so", RUNTIME})
            self.assertEqual((self.host / abi / "libretired.so").read_text(), "previous host")
            self.assertEqual((self.jni / abi / "keep.txt").read_text(), "non-library")

    def test_prebuilt_input_cannot_be_the_staging_directory(self):
        self.build("first", "", "original")
        self.env["PPVPN_TUNNEL_ANDROID"] = str(self.jni)
        result = subprocess.run(["bash", "-euc", self.stage], cwd=self.app, env=self.env,
                                text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("prebuilt host and generated jniLibs must be separate", result.stderr)
        for abi in ABIS:
            self.assertEqual((self.jni / abi / "libppvpn_tunnel.so").read_text(), "original")

    def test_prebuilt_host_does_not_overwrite_the_bridge_or_its_runtime(self):
        self.build("first", "", "")
        self.env["PPVPN_TUNNEL_ANDROID"] = str(self.host)
        for abi in ABIS:
            (self.host / abi / RUNTIME).write_text("leftover")
            (self.host / abi / "libppvpn_flutter.so").write_text("leftover")
        self.build("current", RUNTIME, "")
        for abi in ABIS:
            self.assertEqual((self.jni / abi / RUNTIME).read_text(), "current")
            self.assertEqual((self.jni / abi / "libppvpn_flutter.so").read_text(), RUNTIME)
            self.assertEqual((self.host / abi / RUNTIME).read_text(), "leftover")
