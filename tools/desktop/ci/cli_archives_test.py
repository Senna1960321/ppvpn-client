"""Run the release workflow's collection step on downloaded artifact fixtures."""

from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest


WORKFLOW = Path(__file__).resolve().parents[3] / ".github/workflows/release.yml"
VERSION = "0.7.12"
ARCHIVES = [f"ppvpn-cli-{VERSION}-{platform}{suffix}.tar.gz"
            for platform in ("linux-x86_64", "linux-aarch64", "macos-universal")
            for suffix in ("", ".symbols")]


class CliArchives(unittest.TestCase):
    def collect(self, missing=None, empty=None, extra=None):
        step = WORKFLOW.read_text().split("      - name: Collect\n", 1)[1]
        block = step.split("        run: |\n", 1)[1]
        lines = []
        for line in block.splitlines():
            if line.strip() and not line.startswith("          "):
                break
            lines.append(line)
        script = textwrap.dedent("\n".join(lines))
        self.assertTrue(script.strip(), "Missing collection step")
        with tempfile.TemporaryDirectory() as directory:
            assets = Path(directory, "artifacts", "downloads")
            assets.mkdir(parents=True)
            for name in [*ARCHIVES, "release-meta-windows-x64.json", "PPVPN-0.7.12-311-android.apk"]:
                if name != missing:
                    (assets / name).write_bytes(b"" if empty == name else b"fixture")
            if extra:
                (assets / extra).write_bytes(b"older release")
            return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", script], cwd=directory,
                                  env={"TAG": f"v{VERSION}"}, capture_output=True, text=True)

    def test_all_three_archive_pairs(self):
        result = self.collect()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_each_archive_is_required_and_nonempty(self):
        for name in ARCHIVES:
            for problem in ("missing", "empty"):
                with self.subTest(name=name, problem=problem):
                    result = self.collect(**{problem: name})
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(name, result.stderr)

    def test_extra_archive_from_another_version(self):
        result = self.collect(extra="ppvpn-cli-0.7.11-linux-x86_64.tar.gz")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected CLI", result.stderr)
