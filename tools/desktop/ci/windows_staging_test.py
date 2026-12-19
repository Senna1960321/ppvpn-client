"""Run the Windows packager's staging step against local Flutter bundle fixtures."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


PACKAGE = Path(__file__).resolve().parents[3] / "apps/flutter/scripts/package-windows.ps1"
FILES = ("ppvpn.exe", "flutter_windows.dll", "ppvpn_flutter.dll", "data/icudtl.dat",
         "data/app.so", "data/flutter_assets/icons [1]/icon.png")


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell is needed for the Windows packager")
class WindowsStaging(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.bundle = self.root / "Release [A]"
        self.write_bundle(self.bundle, "selected")
        script = PACKAGE.read_text()
        start = script.index("# --- 4. stage")
        end = script.index("foreach ($bin in $serviceBins)", start)
        self.step = self.root / "stage.ps1"
        self.step.write_text('''$ErrorActionPreference = "Stop"
Set-StrictMode -Version 3
$Bundle = $env:BUNDLE_DIR
$work = $env:WORK_DIR
$stage = Join-Path $work "app"
$OutDir = Join-Path $work "out"
''' + script[start:end])

    def write_bundle(self, directory, content):
        for name in (*FILES, "debug [1].pdb"):
            path = directory / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)

    def stage(self, work):
        result = subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", self.step],
                                env=dict(os.environ, BUNDLE_DIR=str(self.bundle), WORK_DIR=str(work)),
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in FILES:
            self.assertEqual((work / "app" / name).read_text(), "selected")
        self.assertFalse((work / "app/debug [1].pdb").exists())
        self.assertTrue((self.bundle / "debug [1].pdb").is_file())

    def test_literal_bundle_when_a_wildcard_would_copy_a_different_build(self):
        self.write_bundle(self.root / "Release A", "unrelated")
        self.stage(self.root / "work")

    def test_literal_bundle_with_no_matching_sibling(self):
        self.stage(self.root / "work")

    def test_only_the_chosen_work_directory_is_refreshed(self):
        self.bundle = self.bundle.rename(self.root / "current")
        work, sibling = self.root / "staging [A]", self.root / "staging A"
        for directory in (work, sibling):
            (directory / "app").mkdir(parents=True)
            (directory / "app/old.txt").write_text("previous")
        self.stage(work)
        self.assertFalse((work / "app/old.txt").exists())
        self.assertEqual((sibling / "app/old.txt").read_text(), "previous")
