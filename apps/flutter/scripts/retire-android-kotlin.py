#!/usr/bin/env python3
"""Retire unchanged Kotlin files previously copied from the Android overlay."""

import hashlib
import json
from pathlib import Path
import sys
import tempfile


def sync():
    manifest = Path("android/.ppvpn-kotlin.json")
    previous = json.loads(manifest.read_text(encoding="utf-8")) if manifest.is_file() else {}
    if not isinstance(previous, dict):
        sys.exit(f"{manifest}: expected a map of previously copied Kotlin sources")

    current = {}
    # Only examine our generated app packages. Never take a deletion path
    # from the manifest or follow a link into another source tree.
    for flavor in ("main", "apk", "play"):
        package = Path(f"android/app/src/{flavor}/kotlin/com/peakpassvpn/ppvpn")
        for path in package.rglob("*.kt"):
            if path.is_symlink() or any(p.is_symlink() for p in path.parents) or not path.is_file():
                continue
            overlay = Path("runner") / path
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            if overlay.is_file():
                if digest != hashlib.sha256(overlay.read_bytes()).hexdigest():
                    sys.exit(f"{path} differs from the runner overlay after copying")
                current[str(path)] = digest
            elif previous.get(str(path)) == digest:
                path.unlink()
            else:
                print(f"keeping untracked or locally modified Kotlin source {path}", file=sys.stderr)

    with tempfile.NamedTemporaryFile("w", dir=manifest.parent, delete=False, encoding="utf-8") as out:
        json.dump(current, out, sort_keys=True, indent=2)
        out.write("\n")
    Path(out.name).replace(manifest)


if __name__ == "__main__":
    sync()
