"""Exercise the desktop E2E launcher offline with two different bridge builds."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[3]


class DesktopBridge(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="desktop e2e ")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.script = self.root / "apps/flutter/e2e/run.sh"
        self.script.parent.mkdir(parents=True)
        shutil.copy2(ROOT / "apps/flutter/e2e/run.sh", self.script)
        (self.root / "test").mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.command("uname", 'echo "$HOST_NAME"')
        self.command("go", """while [ "$1" != -o ]; do shift; done
cat > "$2" <<'SCRIPT'
#!/bin/sh
echo ready
echo 'conn 127.0.0.1:18080'
SCRIPT
chmod +x "$2"
""")
        self.command("python3", """if [ "$1" = --version ]; then exit 0; fi
while [ "$1" != --log ]; do shift; done
touch "$2"
echo ready""")
        self.command("flutter", 'cat "$PPVPN_FLUTTER_LIB" > "$RESULT"')

    def command(self, name, text):
        program = self.bin / name
        program.write_text("#!/bin/sh\nset -eu\n" + text + "\n")
        program.chmod(0o755)

    def launch(self, host, *args):
        record = self.root / "selected"
        record.unlink(missing_ok=True)
        result = subprocess.run(
            ["bash", str(self.script), *args], cwd=self.root,
            env={**os.environ, "PATH": str(self.bin) + os.pathsep + os.environ["PATH"],
                 "TMPDIR": str(self.root), "RESULT": str(record), "HOST_NAME": host},
            capture_output=True, text=True, timeout=10,
        )
        return result, record

    def test_uses_the_packaged_library(self):
        for host, default, relative in [
            ("Darwin", "macos/Build/Products/Release/PPVPN.app", "Contents/Frameworks/libppvpn_flutter.dylib"),
            ("MINGW64_NT", "windows/x64/runner/Release", "ppvpn_flutter.dll"),
        ]:
            with self.subTest(host=host):
                old = self.root / "target/release" / Path(relative).name
                old.parent.mkdir(parents=True, exist_ok=True)
                old.write_text("stale")
                result, record = self.launch(host)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("run ci-build.sh first", result.stderr)
                self.assertFalse(record.exists())

                for location, args in [(f"apps/flutter/build/{default}", []), ("custom app", ["custom app"])]:
                    bridge = self.root / location / relative
                    bridge.parent.mkdir(parents=True, exist_ok=True)
                    bridge.write_text(location)
                    result, record = self.launch(host, *args)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(record.read_text(), location)
