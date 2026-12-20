"""Use the device build and selection commands with Flutter export outcomes."""

import os
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
import zipfile


SCRIPT = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/ci-build.sh"


class IpaExport(unittest.TestCase):
    def test_only_the_current_export_is_selected(self):
        build = SCRIPT.read_text()
        start = build.index('if [ "$os" = android ]; then\n  # versionCode')
        end = build.index("      # The Runner that ships", start)
        step = build[start:end] + '      echo "$bundle"\n    fi ;;\nesac\n'
        for count in (0, 1, 2):
            with self.subTest(exports=count), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                out = root / "build/ios/ipa"
                out.mkdir(parents=True)
                (out / "older.ipa").write_bytes(b"old")
                (out / "notes").write_text("keep")
                flutter = root / "flutter"
                # Flutter reports a successful archive even if IPA export failed.
                flutter.write_text("""#!/bin/sh
set -eu
test "$2" = ipa
mkdir -p build/ios/ipa
if [ "$COUNT" -ge 1 ]; then echo fresh > 'build/ios/ipa/current build.ipa'; fi
if [ "$COUNT" -ge 2 ]; then echo extra > build/ios/ipa/second.ipa; fi
""")
                flutter.chmod(0o755)
                env = dict(PATH=directory + os.pathsep + os.environ["PATH"], os="ios", IOS_SDK="device",
                           IOS_EXPORT_OPTIONS="fixture.plist", COUNT=str(count), version="0.7.8", build="27")
                result = subprocess.run(["bash", "-euc", step], cwd=root, env=env, capture_output=True, text=True)
                if count == 1:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), "build/ios/ipa/current build.ipa")
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("IPA", result.stderr)
                self.assertEqual((out / "notes").read_text(), "keep")

    def test_exported_app_and_extension_must_match_the_job(self):
        build = SCRIPT.read_text()
        start = build.index("      # The Runner that ships")
        end = build.index("\n    else", start)
        script = 'bundle=$1 version=0.8.1 build=27\n' + build[start:end]
        app = "Payload/Runner.app"
        tunnel = app + "/PlugIns/PacketTunnel.appex"
        identifier = "com.peakpassvpn.ppvpn"
        cases = [(None, None)]
        for bundle in (app, tunnel):
            for field in ("CFBundleVersion", "CFBundleShortVersionString", "CFBundleIdentifier"):
                cases.append((bundle, field))
        for changed, field in cases:
            with self.subTest(bundle=changed, field=field), tempfile.TemporaryDirectory() as directory:
                ipa = Path(directory) / "current build.ipa"
                (ipa.parent / "build/ios").mkdir(parents=True)
                with zipfile.ZipFile(ipa, "w") as archive:
                    for path, name, suffix in ((app, "Runner", ""), (tunnel, "PacketTunnel", ".tunnel")):
                        info = dict(CFBundleVersion="27", CFBundleShortVersionString="0.8.1",
                                    CFBundleIdentifier=identifier + suffix)
                        if path == changed:
                            info[field] = "26"
                        archive.writestr(path + "/" + name, b"fixture")
                        archive.writestr(path + "/Info.plist", plistlib.dumps(info, fmt=plistlib.FMT_BINARY))
                result = subprocess.run(["bash", "-euc", script, "test", ipa], cwd=directory,
                                        capture_output=True, text=True)
                if changed:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(field, result.stderr)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
