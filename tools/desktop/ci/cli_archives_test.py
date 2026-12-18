"""Run the release workflow's collection step on downloaded artifact fixtures."""

import os
from pathlib import Path
import subprocess
import sys
import tarfile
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


class CliPacking(unittest.TestCase):
    def test_retry_keeps_both_previous_archives_until_both_are_verified(self):
        script = (WORKFLOW.parents[2] / "tools/cli/build-release.sh").read_text()
        # Use real tar and gzip, injecting a write or listing failure only
        # at the chosen point. No build, signing or network access.
        shell = """
set -euo pipefail
work=$PWD/work bin=$PWD/fixture symbols=$PWD/ppvpn.debug name_version=1.0.0 platform=fixture
git() { echo 1700000000; }
gzip() {
    if [ "$failure" = first ] || { [ "$failure" = second ] && [ -e started ]; }; then
        cat >/dev/null
        printf truncated
        return 42
    fi
    touch started
    command gzip "$@"
}
tar() {
    if [ "$failure" = verify ] && [ "$1" = -tzvf ] && [[ $2 == *.symbols.tar.gz ]]; then
        return 43
    fi
    command tar "$@"
}
""" + script[script.index("# pack <directory"):]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "crates/cli").mkdir(parents=True)
            (root / "crates/cli/README.md").write_text("readme")
            (root / "LICENSE").write_text("license")
            (root / "fixture").write_bytes(b"binary")
            (root / "ppvpn.debug").write_bytes(b"symbols")
            out = root / "dist/cli"

            def pack(failure):
                (root / "work").mkdir(exist_ok=True)
                (root / "started").unlink(missing_ok=True)
                env = {**os.environ, "TMPDIR": tmp, "failure": failure,
                       "os": "macos" if sys.platform == "darwin" else "linux"}
                return subprocess.run(["bash", "-c", shell], cwd=tmp, env=env, capture_output=True, text=True)

            def files():
                return {p.name: p.read_bytes() for p in out.iterdir() if p.is_file()}

            for failure in ("first", "second", "verify"):
                with self.subTest(failure=failure):
                    self.assertEqual(pack(failure).returncode, 43 if failure == "verify" else 42)
                    self.assertEqual(list(out.iterdir()), [])
            result = pack("")
            self.assertEqual(result.returncode, 0, result.stderr)
            previous = files()
            name = "ppvpn-cli-1.0.0-fixture"
            self.assertEqual(set(previous), {name + ".tar.gz", name + ".symbols.tar.gz"})
            (root / "fixture").write_bytes(b"new binary")
            (root / "ppvpn.debug").write_bytes(b"new symbols")
            for failure in ("first", "second", "verify"):
                with self.subTest(retry=failure):
                    self.assertEqual(pack(failure).returncode, 43 if failure == "verify" else 42)
                    self.assertEqual(files(), previous)
                    self.assertEqual(len(list(out.iterdir())), 2)
            result = pack("")
            self.assertEqual(result.returncode, 0, result.stderr)
            for suffix, member, contents in (("", "ppvpn", b"new binary"), (".symbols", "ppvpn.debug", b"new symbols")):
                with tarfile.open(out / (name + suffix + ".tar.gz")) as archive:
                    self.assertEqual(archive.extractfile(name + suffix + "/" + member).read(), contents)
