"""Run the macOS Flutter bundle preflight without resolving or signing anything."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/package-macos.sh"


class MacOSBundle(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.app = Path(tmp.name) / "release candidate/PPVPN.app"
        binary = self.app / "Contents/MacOS/PPVPN"
        binary.parent.mkdir(parents=True)
        binary.touch(mode=0o755)
        script = SCRIPT.read_text()
        script = script[:script.index("swift package --package-path")]
        # The same script tests run on Linux, where PlistBuddy is unavailable.
        self.preflight = """read_plist() {
  case "$2" in
    "Print :CFBundleIdentifier") echo com.peakpassvpn.ppvpn.desktop ;;
    "Print :CFBundleShortVersionString") echo "$SHORT" ;;
    "Print :CFBundleVersion") echo "$FULL" ;;
    *) return 1 ;;
  esac
}
""" + script.replace("/usr/libexec/PlistBuddy", "read_plist")

    def check(self, short, full, arch="arm64", **release):
        env = dict(os.environ, SHORT=short, FULL=full)
        for name in ("PPVPN_VERSION", "PPVPN_BUILD_NUMBER"):
            env.pop(name, None)
        env.update(release)
        return subprocess.run(["bash", "-c", self.preflight, SCRIPT, self.app, arch],
                              env=env, capture_output=True, text=True)

    def test_release_rejects_a_stale_version_or_build_before_packaging(self):
        for arch in ("arm64", "x86_64"):
            for short, full, field in (("0.7.9", "0.7.9.301", "PPVPN_VERSION"),
                                       ("0.8.0", "0.8.0.300", "PPVPN_BUILD_NUMBER"),
                                       ("0.8.0", "0.7.9.301", "PPVPN_BUILD_NUMBER")):
                with self.subTest(arch=arch, short=short, full=full):
                    result = self.check(short, full, arch, PPVPN_VERSION="0.8.0", PPVPN_BUILD_NUMBER="301")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(field, result.stderr)

    def test_each_explicit_input_is_checked_independently(self):
        for release in (dict(PPVPN_VERSION="0.7.9"), dict(PPVPN_BUILD_NUMBER="300")):
            with self.subTest(release=release):
                self.assertNotEqual(self.check("0.8.0", "0.8.0.301", **release).returncode, 0)

    def test_matching_release_and_standalone_builds_are_accepted(self):
        for release in (dict(PPVPN_VERSION="0.8.0", PPVPN_BUILD_NUMBER="301"), {},
                        dict(PPVPN_VERSION="0.8.0"), dict(PPVPN_BUILD_NUMBER="301")):
            with self.subTest(release=release):
                result = self.check("0.8.0", "0.8.0.301", **release)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.check("0.8.0", "0.8.0.0", PPVPN_BUILD_NUMBER="0").returncode, 0)
