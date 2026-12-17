"""Check the device archive using the file layout a recipient downloads."""

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


WORKFLOW = Path(__file__).resolve().parents[3] / ".github/workflows/ios-device-check.yml"


class DeviceArtifact(unittest.TestCase):
    def test_manifest_uses_the_downloaded_artifact_root(self):
        workflow = WORKFLOW.read_text()
        command = next(line.strip() for line in workflow.splitlines() if "SHA256SUMS" in line)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            upload = root / "device-check"
            upload.mkdir()
            (upload / "Runner.app.zip").write_bytes(b"archive fixture")
            subprocess.run(["bash", "-euc", command], cwd=root, check=True)
            download = root / "downloaded build"
            shutil.move(upload, download)

            def verify():
                return subprocess.run(["shasum", "-a", "256", "-c", "SHA256SUMS"],
                                      cwd=download, text=True, capture_output=True)

            valid = verify()
            self.assertEqual(valid.returncode, 0, valid.stderr)
            (download / "Runner.app.zip").write_bytes(b"changed")
            self.assertNotEqual(verify().returncode, 0)
