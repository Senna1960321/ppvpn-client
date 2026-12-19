"""Run the real site uploader against a fake S3 bucket; no network is used."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import android_release
import update_site as site
from update_site_test import DOWNLOAD, FILES, SITE, package_name, release


SCRIPT = Path(__file__).with_name("upload-site.sh")
APK = "android/stable/0.4.0/1234/PPVPN-0.4.0-1234-android.apk"
FEED = "android/stable/latest.json"
POINTER = "desktop/channels/stable.json"
APPCAST = "desktop/stable/appcast-macos-arm64.xml"
AWS = r'''#!/usr/bin/env python3
import hashlib, json, os, pathlib, shutil, sys
args = sys.argv[1:]
assert args[:2] == ["s3api", "--endpoint-url"], args
operation, args = args[3], args[4:]
options, positional = {}, []
while args:
    if args[0].startswith("--"):
        options[args[0]], args = args[1], args[2:]
    else:
        positional.append(args.pop(0))
root = pathlib.Path(os.environ["FAKE_SITE_BUCKET"])
with (root / "calls.jsonl").open("a") as log:
    log.write(json.dumps({"operation": operation, **options}) + "\n")
objects = root / "objects"
key = options.get("--key", "")
if operation == "list-objects-v2":
    if os.environ.get("FAKE_SITE_LIST_DENY") == options["--prefix"]:
        sys.exit("Listing forbidden")
    names = sorted(str(p.relative_to(objects)) for p in objects.rglob("*")
                   if p.is_file() and str(p.relative_to(objects)).startswith(options["--prefix"]))
    print("\t".join(names) or "None")
elif operation == "head-bucket":
    pass
elif operation == "head-object":
    print(hashlib.sha256((objects / key).read_bytes()).hexdigest())
elif operation == "get-object":
    shutil.copyfile(objects / key, positional[0])
elif operation == "put-object":
    dest = objects / key
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(options["--body"], dest)
else:
    sys.exit("Unexpected S3 operation: " + operation)
'''


def appcast(version):
    return (f'<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">'
            f'<channel><item><sparkle:version>{version}</sparkle:version></item></channel></rss>').encode()


class UploadSite(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.site, self.bucket, bins = root / "site", root / "bucket", root / "bin"
        for path in (self.site, self.bucket / "objects", bins):
            path.mkdir(parents=True)
        self.assets = root / "assets"
        self.assets.mkdir()
        release(self.assets, packages="signed")
        desktop = site.build_pointer(site.load_release(self.assets), "v0.4.0", "stable", DOWNLOAD, SITE)
        self.pointer = json.dumps(desktop).encode()
        apk = b"verified APK bytes"
        android = dict(schema=1, distribution="apk", package=android_release.PACKAGE, version="0.4.0",
                       version_code=1234, length=len(apk), sha256=hashlib.sha256(apk).hexdigest(),
                       signer_sha256="ab" * 32, file=Path(APK).name, url=f"{SITE}/{APK}")
        for relative, data in ((APK, apk), (FEED, json.dumps(android).encode()), (POINTER, self.pointer)):
            path = self.site / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        (bins / "aws").write_text(AWS)
        (bins / "aws").chmod(0o755)
        self.env = {**os.environ, "PATH": f"{bins}:{os.environ['PATH']}", "FAKE_SITE_BUCKET": str(self.bucket),
                    "R2_ACCOUNT_ID": "0" * 32, "R2_BUCKET": "site", "AWS_ACCESS_KEY_ID": "fixture-id",
                    "AWS_SECRET_ACCESS_KEY": "fixture-key", "AWS_DEFAULT_REGION": "auto"}

    def run_script(self, *args, **env):
        return subprocess.run(["bash", str(SCRIPT), *args, str(self.site)],
                              env={**self.env, **env}, text=True, capture_output=True)

    def calls(self, operation):
        log = self.bucket / "calls.jsonl"
        return [c for c in map(json.loads, log.read_text().splitlines()) if c["operation"] == operation] if log.exists() else []

    def existing(self, body, key=APK):
        path = self.bucket / "objects" / key
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
        return path

    def bucket_keys(self):
        objects = self.bucket / "objects"
        return sorted(str(p.relative_to(objects)) for p in objects.rglob("*") if p.is_file())

    def test_plan_puts_immutable_apk_before_mutable_pointers_without_credentials(self):
        result = self.run_script("--plan", AWS_ACCESS_KEY_ID="", AWS_SECRET_ACCESS_KEY="")
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertTrue(lines[0].startswith("1  public, max-age=31536000, immutable"))
        self.assertTrue(lines[0].endswith(APK))
        self.assertTrue(all(line.startswith("6  no-cache") for line in lines[1:]))
        self.assertEqual(self.calls("put-object"), [])

    def test_upload_orders_apk_before_feed_and_sets_apk_content_type(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        puts = self.calls("put-object")
        self.assertEqual([p["--key"] for p in puts], [APK, FEED, POINTER])
        self.assertEqual(puts[0]["--content-type"], "application/vnd.android.package-archive")
        self.assertEqual(puts[0]["--cache-control"], "public, max-age=31536000, immutable")
        self.assertTrue(all(p["--cache-control"] == "no-cache" for p in puts[1:]))

    def test_stale_site_artifact_stops_before_writing(self):
        self.existing(b'{"version":"0.10.0","build":1}', key=POINTER)
        for args in ((), ("--check",)):
            result = self.run_script(*args, ALLOW_DOWNGRADE="false")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("older", result.stderr)
            self.assertEqual(self.calls("put-object"), [])
            self.assertEqual(self.calls("delete-object"), [])

        result = self.run_script(ALLOW_DOWNGRADE="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bucket / "objects" / POINTER).read_bytes(), self.pointer)

    def test_partial_upload_can_leave_a_newer_appcast_without_a_pointer(self):
        feed = self.site / APPCAST
        feed.parent.mkdir(parents=True)
        feed.write_bytes(appcast("0.4.0.1234"))
        self.existing(appcast("0.4.0.1235"), key=APPCAST)
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(APPCAST, result.stderr)
        self.assertEqual(self.calls("put-object"), [])

        feed.write_bytes(appcast("0.4.0.1235"))
        (self.site / POINTER).write_text(json.dumps(dict(json.loads(self.pointer), build=1235)))
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_retry_cannot_rewind_a_newer_retired_dev_feed(self):
        # A partial upload can update dev before stable and the channel pointer.
        retired = "desktop/dev/appcast-macos-arm64.xml"
        old, new = appcast("0.4.0.1234"), appcast("0.4.0.1235")
        for key in (APPCAST, retired):
            path = self.site / key
            path.parent.mkdir(parents=True)
            path.write_bytes(old)
        self.existing(self.pointer, key=POINTER)
        self.existing(old, key=APPCAST)
        live = self.existing(new, key=retired)

        for args in (("--check",), ()):
            with self.subTest(args=args):
                result = self.run_script(*args, ALLOW_DOWNGRADE="false")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(retired, result.stderr)
                self.assertEqual(self.calls("put-object"), [])
                self.assertEqual(self.calls("delete-object"), [])
                self.assertEqual(live.read_bytes(), new)

        result = self.run_script(ALLOW_DOWNGRADE="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(live.read_bytes(), old)

    def test_apk_pointer_checked_only_when_the_release_contains_one(self):
        apk = self.existing(b'{"version":"0.4.0","version_code":1235}', key=FEED)
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(FEED, result.stderr)
        self.assertEqual(self.calls("put-object"), [])

        (self.site / APK).unlink()
        (self.site / FEED).unlink()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(apk.read_text())["version_code"], 1235)

    def build_desktop_site(self):
        (self.site / FEED).unlink()
        (self.site / APK).unlink()
        site.build(self.assets, "v0.4.0", "stable", DOWNLOAD, SITE, self.site, installers_on_site=True)

    def test_missing_local_installer_stops_every_mode_before_bucket_access(self):
        self.build_desktop_site()
        for name in (FILES["windows-x64"], FILES["macos-x64"], package_name("macos-arm64")):
            package = next(self.site.rglob(name))
            content = package.read_bytes()
            package.unlink()
            for args in (("--plan",), ("--check",), ()):
                with self.subTest(name=name, args=args):
                    result = self.run_script(*args, ALLOW_DOWNGRADE="true")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(name, result.stderr)
                    self.assertEqual(self.calls("list-objects-v2"), [])
                    self.assertEqual(self.calls("put-object"), [])
            package.write_bytes(content)

        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(POINTER, self.bucket_keys())

    def test_same_size_damage_to_a_new_package_stops_upload(self):
        self.build_desktop_site()
        package = next(self.site.rglob(package_name("macos-arm64")))
        package.write_bytes(b"x" * package.stat().st_size)
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(package.name, result.stderr)
        self.assertEqual(self.calls("put-object"), [])

    def test_local_apk_must_be_intact_and_in_the_upload_plan(self):
        path = self.site / APK
        data = path.read_bytes()
        for state in ("short", "missing", "symlink"):
            with self.subTest(state=state):
                if state == "short":
                    path.write_bytes(data[:-1])
                elif state == "missing":
                    path.unlink()
                else:
                    original = self.assets / path.name
                    original.write_bytes(data)
                    path.symlink_to(original)
                result = self.run_script()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(path.name, result.stderr)
                self.assertEqual(self.calls("put-object"), [])

    def test_unreadable_live_pointer_stops_upload(self):
        self.existing(b"bad json", key=POINTER)
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(POINTER, result.stderr)
        self.assertEqual(self.calls("put-object"), [])

    def test_existing_apk_with_different_bytes_refuses_all_uploads(self):
        path = self.existing(b"different APK already published")
        for args in ((), ("--check",)):
            with self.subTest(args=args):
                result = self.run_script(*args)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("immutable file is never replaced", result.stderr)
                self.assertEqual(self.calls("put-object"), [])
                self.assertEqual(path.read_bytes(), b"different APK already published")

    def test_existing_identical_apk_is_kept(self):
        self.existing((self.site / APK).read_bytes())
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([p["--key"] for p in self.calls("put-object")], [FEED, POINTER])
        self.assertIn("keep    " + APK, result.stdout)

    def test_failed_android_listing_refuses_uploads_even_when_bucket_is_readable(self):
        result = self.run_script(FAKE_SITE_LIST_DENY="android/")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("android/", result.stderr)
        self.assertEqual(self.calls("put-object"), [])

    def test_upload_preserves_historical_desktop_and_android_objects(self):
        kept_historical = [
            "android/stable/0.3.9/1200/PPVPN-0.3.9-1200-android.apk",
            "desktop/stable/0.7.7/380/PPVPN-0.7.7-macos-arm64.dmg",
        ]
        self.existing(self.pointer, key=POINTER)
        for key in kept_historical:
            self.existing(f"legacy {key}".encode(), key=key)

        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls("delete-object"), [])
        self.assertEqual(self.bucket_keys(), sorted([APK, FEED, POINTER, *kept_historical]))
        self.assertEqual((self.bucket / "objects" / POINTER).read_bytes(), self.pointer)
        for key in kept_historical:
            self.assertEqual((self.bucket / "objects" / key).read_bytes(), f"legacy {key}".encode())
        self.assertIn("uploaded 3 files to site, kept 0 already there", result.stdout)

    def test_check_and_plan_write_nothing(self):
        self.existing(self.pointer, key=POINTER)

        plan = self.run_script("--plan", AWS_ACCESS_KEY_ID="", AWS_SECRET_ACCESS_KEY="")
        self.assertEqual(plan.returncode, 0, plan.stderr)
        self.assertEqual(self.calls("list-objects-v2"), [])
        self.assertEqual(self.calls("put-object"), [])

        check = self.run_script("--check")
        self.assertEqual(check.returncode, 0, check.stderr)
        self.assertIn("would overwrite  " + POINTER, check.stdout)
        self.assertIn("check only: wrote nothing", check.stdout)
        self.assertEqual(self.calls("put-object"), [])
        self.assertEqual(self.calls("delete-object"), [])
        self.assertEqual(self.bucket_keys(), [POINTER])


if __name__ == "__main__":
    unittest.main()
