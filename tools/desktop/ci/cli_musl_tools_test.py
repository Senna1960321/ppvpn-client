"""Exercise release binutils selection without a cross compiler."""

from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / "cli/build-release.sh"


class CliMuslTools(unittest.TestCase):
    def run_selection(self, target, tags):
        # Run the actual post-build section through tool lookup. The checked
        # out Sail scripts and all installed versions belong to this fixture.
        script = SCRIPT.read_text()
        start = script.index('bash "$sail/scripts/cross.sh"')
        end = script.index('symbols=$work/ppvpn.debug', start)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "sail/scripts"
            scripts.mkdir(parents=True)
            (scripts / "cross.sh").write_text("MUSL_CROSS_TAG=20260823\n")
            cache = root / "cross cache"
            for tag in tags:
                tools = cache / f"musl-{tag}" / target / "bin"
                tools.mkdir(parents=True)
                for tool in ("objcopy", "nm"):
                    (tools / f"{target}-{tool}").touch(mode=0o755)
            shell = 'set -eu\nfail() { echo "$*" >&2; exit 1; }\n' \
                    'sail=$1 SAIL_CROSS_DIR=$2 target=$3\n' + script[start:end] + 'echo "$tools"\n'
            return subprocess.run(["bash", "-c", shell, "test", root / "sail", cache, target],
                                  text=True, capture_output=True)

    def test_multiple_versions_use_the_build_toolchain(self):
        for target in ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"):
            with self.subTest(target=target):
                run = self.run_selection(target, ["20250101", "20260823", "20270101"])
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertTrue(run.stdout.strip().endswith(f"/musl-20260823/{target}/bin"))

    def test_missing_pinned_version_does_not_use_another_install(self):
        run = self.run_selection("aarch64-unknown-linux-musl", ["20250101"])
        self.assertNotEqual(run.returncode, 0)
