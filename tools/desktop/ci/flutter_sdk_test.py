"""Run the pinned Flutter installer with an existing SDK and no network."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/install-flutter.sh"


class FlutterSDK(unittest.TestCase):
    def run_cached(self, reported):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk = root / "SDK path"
            flutter = sdk / "flutter/bin/flutter"
            flutter.parent.mkdir(parents=True)
            flutter.write_text('#!/bin/sh\n[ "$1" = --version ] || exit 9\nprintf "%s\\n" "$REPORT"\n')
            flutter.chmod(0o755)
            path = root / "github_path"
            path.write_text("existing-entry\n")
            # Keep Git changes local to this fixture. Never download an SDK.
            (root / "curl").write_text("#!/bin/sh\nexit 23\n")
            (root / "curl").chmod(0o755)
            env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ["PATH"],
                       GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GITHUB_PATH=str(path),
                       REPORT=reported)
            result = subprocess.run(["bash", SCRIPT, sdk], capture_output=True, text=True, env=env)
            entries = path.read_text().splitlines()
            self.assertTrue(flutter.is_file())
            return result, entries, str(flutter.parent)

    def test_matching_sdk_is_added_to_path(self):
        version = self.pin()
        result, entries, expected = self.run_cached(f"Flutter assets will be downloaded locally.\nFlutter {version} • channel stable\r\nTools • Dart")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(entries, ["existing-entry", expected])

    @staticmethod
    def pin():
        return next(line.split("=", 1)[1] for line in SCRIPT.read_text().splitlines()
                    if line.startswith("version="))

    def test_wrong_or_unknown_version_never_reaches_path(self):
        pin = self.pin()
        for report in ("Flutter 3.19.1 • channel stable", f"Flutter {pin}0 • channel stable",
                       f"Flutter {pin}-beta • channel beta", "No version"):
            with self.subTest(report=report):
                result, entries, _ = self.run_cached(report)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(pin, result.stderr)
                self.assertEqual(entries, ["existing-entry"])

    def test_retry_after_partial_extraction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sdk = root / "SDK path"
            sdk.mkdir()
            marker = sdk / "unrelated"
            marker.write_text("keep")
            path = root / "github_path"
            path.touch()
            calls = root / "calls"

            def tool(name, body):
                program = root / name
                program.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
                program.chmod(0o755)

            # Local substitutes for an SDK archive and an interrupted extractor.
            tool("uname", '[ "$1" = -m ] && echo x86_64 || echo Linux')
            tool("curl", '''while [ "$1" != -o ]; do shift; done
echo fixture > "$2"
echo fetch >> "$CALLS"''')
            tool("sha256sum", "cat >/dev/null")
            tool("tar", r'''while [ "$1" != -C ]; do shift; done
mkdir -p "$2/flutter/bin"
printf '#!/bin/sh\necho Flutter %s\n' "$PIN" > "$2/flutter/bin/flutter"
chmod +x "$2/flutter/bin/flutter"
[ "$FAIL" = no ] || exit 23
echo done > "$2/flutter/complete"''')

            def install(fail):
                env = dict(os.environ, PATH=tmp + os.pathsep + os.environ["PATH"],
                           GIT_CONFIG_GLOBAL=str(root / "gitconfig"), GITHUB_PATH=str(path),
                           TMPDIR=tmp, PIN=self.pin(), CALLS=str(calls), FAIL=fail)
                return subprocess.run(["bash", SCRIPT, sdk], env=env, capture_output=True, text=True)

            self.assertEqual(install("yes").returncode, 23)
            self.assertFalse((sdk / "flutter/bin/flutter").exists())
            self.assertEqual(list(root.rglob("sdk")), [])
            self.assertEqual(path.read_text(), "")
            for _ in range(2):
                result = install("no")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue((sdk / "flutter/complete").exists())
            self.assertEqual(calls.read_text().splitlines(), ["fetch", "fetch"])
            self.assertEqual(marker.read_text(), "keep")
