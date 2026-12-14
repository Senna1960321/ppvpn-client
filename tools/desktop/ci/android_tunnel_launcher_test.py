"""Run the Android tunnel test launcher against a local Flutter SDK fixture."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[3] / "apps/flutter"
LAUNCHER = "scripts/test-android-tunnel.sh"


class FlutterEmbedding(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        self.app = root / "app"
        for path in (LAUNCHER, "runner/android/app/src/main/kotlin/com/peakpassvpn/ppvpn/TunnelService.kt",
                     "runner/android/app/src/main/kotlin/com/peakpassvpn/ppvpn/VpnPlugin.kt",
                     "checks/android-tunnel/TunnelHost.kt", "checks/android-tunnel/TunnelServiceTest.kt"):
            (self.app / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(APP / path, self.app / path)
        wrapper = self.app / "android/gradlew"
        wrapper.parent.mkdir()
        wrapper.write_text('#!/bin/sh\necho "$PPVPN_TEST_FLUTTER_JAR" > "$RECEIVED"\n')
        wrapper.chmod(0o755)
        self.received = root / "received"
        self.sdk = root / "Flutter SDK/bin"
        self.sdk.mkdir(parents=True)
        flutter = self.sdk / "flutter"
        flutter.write_text("#!/bin/sh\nexit 0\n")
        flutter.chmod(0o755)
        self.jar = self.sdk / "cache/artifacts/engine/android-arm64/flutter.jar"
        self.links = root / "links"
        self.links.mkdir()
        (self.links / "flutter").symlink_to("current")
        (self.links / "current").symlink_to("../Flutter SDK/bin/flutter")

    def launch(self, directory):
        env = dict(os.environ, PATH=str(directory) + os.pathsep + os.environ["PATH"],
                   RECEIVED=str(self.received))
        return subprocess.run(["bash", self.app / LAUNCHER], env=env, capture_output=True, text=True)

    def test_direct_and_symlinked_launchers_use_the_same_embedding(self):
        self.jar.parent.mkdir(parents=True)
        self.jar.touch()
        for directory in (self.sdk, self.links):
            with self.subTest(directory=directory):
                self.received.unlink(missing_ok=True)
                result = self.launch(directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.received.read_text().strip(), str(self.jar))

    def test_missing_embedding_stops_before_gradle(self):
        result = self.launch(self.links)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(self.jar), result.stderr)
        self.assertIn("flutter precache --android", result.stderr)
        self.assertFalse(self.received.exists())
