"""Exercise the helper copy step without requiring a macOS build host."""

from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]
HELPERS = ("ppvpn-service", "ppvpn-service-install", "ppvpn-service-uninstall")
UNIVERSAL = "universal-apple-darwin"


class MacOSServiceHelpers(unittest.TestCase):
    def setUp(self):
        package = (ROOT / "apps/flutter/scripts/package-macos.sh").read_text()
        start = package.index("for bin in ppvpn-service ")
        end = package.index("\ndone", start) + len("\ndone")
        self.copy_step = 'set -euo pipefail\nbins=$1 contents=$2 triple=$3\n' + package[start:end]
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.bins = Path(tmp.name) / "service binaries"
        self.contents = Path(tmp.name) / "PPVPN.app/Contents"
        self.bins.mkdir()
        (self.contents / "MacOS").mkdir(parents=True)

    def stage(self, target, build):
        for helper in HELPERS:
            (self.bins / f"{helper}-{target}").write_text(f"{build} {helper}")

    def check_bundle(self, target, expected):
        subprocess.run(["bash", "-c", self.copy_step, "package", self.bins, self.contents, target],
                       check=True)
        for helper in HELPERS:
            self.assertEqual((self.contents / "MacOS" / helper).read_text(), f"{expected} {helper}")

    def test_single_arch_rebuild_after_universal_build(self):
        self.stage(UNIVERSAL, "old")
        for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
            with self.subTest(target=target):
                self.stage(target, "new-" + target)
                self.check_bundle(target, "new-" + target)

    def test_universal_fallback_ignores_the_other_architecture(self):
        self.stage(UNIVERSAL, "both")
        self.check_bundle("aarch64-apple-darwin", "both")
        self.stage("aarch64-apple-darwin", "arm")
        self.check_bundle("x86_64-apple-darwin", "both")

    def test_release_job_stages_just_one_architecture(self):
        self.stage("aarch64-apple-darwin", "arm")
        self.check_bundle("aarch64-apple-darwin", "arm")
