"""Exercise the macOS CLI's symbol checks without Xcode or a signing identity."""

from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[2] / "cli/build-release.sh"


class MacCliSymbols(unittest.TestCase):
    def check_symbols(self, fault, *arches):
        script = SCRIPT.read_text()
        start = script.index('symbols=$work/ppvpn.dSYM')
        end = script.index("# The desktop app's Developer ID", start)
        setup = """
set -euo pipefail
fault=$1
shift
archs=("$@")
work=. bin=ppvpn
fail() { echo "$*" >&2; exit 1; }
dsymutil() {
    echo "warning: no debug symbols in executable"
    if [[ $fault == partial ]]; then echo 'failed writing dSYM' >&2; return 1; fi
}
strip() { :; }
nm() {
    if [[ $3 == */DWARF/ppvpn ]]; then
        echo 'ppvpn_cli8commands3run'
    elif [[ $2 == x86_64 && $fault == unstripped ]]; then
        echo 'ppvpn_cli8commands3run'
    elif [[ $fault == unreadable ]]; then
        return 1
    fi
}
"""
        with tempfile.TemporaryDirectory() as directory:
            return subprocess.run(["bash", "-c", setup + script[start:end], "test", fault, *arches],
                                  cwd=directory, capture_output=True, text=True)

    def test_rejects_partial_symbol_processing(self):
        for fault in ("partial", "unstripped", "unreadable"):
            with self.subTest(fault=fault):
                result = self.check_symbols(fault, "arm64", "x86_64")
                self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_expected_dsym_warning_is_not_an_error(self):
        for arches in (("arm64",), ("arm64", "x86_64")):
            with self.subTest(arches=arches):
                run = self.check_symbols("ok", *arches)
                self.assertEqual(run.returncode, 0, run.stderr)
