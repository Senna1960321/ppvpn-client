"""Exercise the macOS release staging step with a reused dist/macos."""

from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "tools/desktop/ci/build-macos-native.sh"


class MacOSStaging(unittest.TestCase):
    def stage(self, platform, missing=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        dist = root / "dist/macos"
        dist.mkdir(parents=True)
        staging = root / "staged files"
        staging.mkdir()
        for arch in ("macos-arm64", "macos-x64"):
            (dist / f"release-meta-{arch}.json").write_text("{}")
            for version in ("0.7.9", "0.7.10"):
                for kind in ("dmg", "pkg"):
                    if arch == platform and version == "0.7.10" and kind == missing:
                        continue
                    (dist / f"PPVPN-{version}-{arch}.{kind}").write_text(version)

        # Use the production block after the bundle and feed checks. The
        # runner's PlistBuddy reads the packaged app's short version.
        script = SCRIPT.read_text()
        start = script.index("\n", script.index('[[ "$feed" == "$expected" ]]'))
        end = script.index("\ndone", start)
        stage = script[start:end].replace("/usr/libexec/PlistBuddy", "read_plist")
        shell = """set -euo pipefail
platform=$1
staging_dir=$2
app="build/PPVPN.app"
read_plist() {
    test "$2" = "Print CFBundleShortVersionString" || return 1
    test "$3" = "$app/Contents/Info.plist" || return 1
    echo 0.7.10
}
"""
        result = subprocess.run(["bash", "-c", shell + stage, "stage", platform, staging],
                                cwd=root, capture_output=True, text=True)
        return result, staging, dist

    def test_only_the_packaged_version_and_arch_are_staged(self):
        for arch in ("macos-arm64", "macos-x64"):
            with self.subTest(arch=arch):
                result, staging, dist = self.stage(arch)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual({p.name for p in staging.iterdir()}, {
                    f"PPVPN-0.7.10-{arch}.dmg", f"PPVPN-0.7.10-{arch}.pkg",
                    f"release-meta-{arch}.json",
                })
                self.assertTrue((dist / f"PPVPN-0.7.9-{arch}.dmg").exists())

    def test_an_older_package_cannot_fill_in_for_a_missing_current_one(self):
        for kind in ("dmg", "pkg"):
            with self.subTest(kind=kind):
                result, staging, _ = self.stage("macos-arm64", missing=kind)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(list(staging.glob("PPVPN-0.7.9-*")))
