"""Check the release order of a mutable object immediately before deployment."""

import json
import os
from pathlib import Path
import re
import sys
import xml.etree.ElementTree as ET

from update_site import release_order


def object_order(key, path):
    if key.endswith(".xml"):
        # Sparkle reads the full version even when a previous deployment
        # stopped after writing the feed but before moving the channel pointer.
        feed = ET.parse(path)
        version = feed.findtext("channel/item/{http://www.andymatuschak.org/xml-namespaces/sparkle}version")
        if not version or not re.fullmatch(r"[0-9]+(?:\.[0-9]+){3}", version):
            raise ValueError("invalid appcast version")
        return tuple(map(int, version.split(".")))

    pointer = json.loads(Path(path).read_bytes())
    if not isinstance(pointer, dict):
        raise ValueError("invalid pointer")
    if key.startswith("android/"):
        # Android compares version codes, including across changes of version name.
        code = pointer.get("version_code")
        if type(code) is not int or code <= 0:
            raise ValueError("invalid APK version code")
        return (code,)

    version = pointer.get("version")
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("invalid desktop version")
    build = pointer.get("build")
    if key.startswith("clients/"):
        # The downloads bucket records the full version in build.
        if not isinstance(build, str) or not re.fullmatch(re.escape(version) + r"\.[0-9]+", build):
            raise ValueError("invalid download build")
        build = int(build.rsplit(".", 1)[1])
    if type(build) is not int or build <= 0:
        raise ValueError("invalid desktop build")
    return release_order({"version": version, "build": build})


if __name__ == "__main__":
    key, candidate, current = sys.argv[1:]
    try:
        new = object_order(key, candidate)
        live = object_order(key, current)
    except (OSError, ValueError, ET.ParseError) as error:
        sys.exit(f"{key}: cannot compare deployment versions: {error}")
    if new < live and os.environ.get("ALLOW_DOWNGRADE") != "true":
        sys.exit(f"{key}: {'.'.join(map(str, new))} is older than {'.'.join(map(str, live))}")
