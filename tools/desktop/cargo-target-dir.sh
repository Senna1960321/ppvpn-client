#!/usr/bin/env bash
# Ask Cargo from the same workspace root as the build, so relative paths
# and .cargo/config.toml have the same meaning even when called from Flutter.
set -euo pipefail
cd "$(dirname "$0")/../.."
python=python3
if [ "${OS:-}" = Windows_NT ]; then python=python; fi
cargo metadata --locked --no-deps --format-version 1 | "$python" -c '
import json, sys
from pathlib import Path
target = Path(json.load(sys.stdin)["target_directory"])
if not target.is_absolute():
    sys.exit("expected an absolute Cargo target_directory")
sys.stdout.write(target.as_posix())
'
