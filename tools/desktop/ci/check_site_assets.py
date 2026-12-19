"""Verify the installers in the downloaded site artifact before publishing its pointers."""

import json
from pathlib import Path
import sys

import android_release
import update_site as site


def check_assets(root, plan):
    # A symlink can pass is_file() but is not included by the uploader's find -type f.
    immutable = {key for key, tier in plan.items() if tier == "1"}

    def check(relative, entry, prefix=""):
        url = entry.get(prefix + "url")
        if not isinstance(url, str) or not url.endswith("/" + relative):
            raise ValueError(f"{relative}: unexpected site download URL")
        if relative not in immutable or not (root / relative).is_file():
            raise ValueError(f"{relative}: installer missing from the upload plan")
        site.check_file(root, "site", relative, entry[prefix + "length"], entry[prefix + "sha256"])

    desktop = json.loads((root / "desktop/channels/stable.json").read_text(encoding="utf-8"))
    site.check_pointer(desktop, "stable")
    for entry in desktop["platforms"].values():
        for prefix in ("", "install_"):
            if prefix + "file" not in entry:
                continue
            name = entry[prefix + "file"]
            # Without --installers-on-site, build_pointer uses download-base/<tag>/<file>.
            if entry[prefix + "url"].endswith(f"/{desktop['tag']}/{name}"):
                continue
            check(site.installer_path("stable", desktop["version"], desktop["build"], name), entry, prefix)

    feed = "android/stable/latest.json"
    if feed in plan:
        apk = json.loads((root / feed).read_text(encoding="utf-8"))
        if not isinstance(apk, dict):
            raise ValueError(f"{feed}: expected APK metadata")
        android_release.validate(apk)
        check(f"android/stable/{apk['version']}/{apk['version_code']}/{apk['file']}", apk)


if __name__ == "__main__":
    try:
        upload = {key: tier for tier, key in (line.rstrip("\n").split("\t") for line in sys.stdin)}
        check_assets(Path(sys.argv[1]), upload)
    except (OSError, ValueError, site.Refused) as error:
        sys.exit(f"upload-site: {error}")
