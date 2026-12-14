"""Run the real site uploader against a fake S3 bucket; no network is used."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("upload-site.sh")
APK = "android/stable/0.4.0/1234/PPVPN-0.4.0-1234-android.apk"
FEED = "android/stable/latest.json"
POINTER = "desktop/channels/stable.json"
SITE_VERSION = b'{"version":"0.4.0","build":1234}'
APK_VERSION = b'{"version":"0.4.0","version_code":1234}'
APPCAST = "desktop/stable/appcast-macos-arm64.xml"
AWS = r'''#!/usr/bin/env python3
import hashlib, json, os, pathlib, shutil, sys
args = sys.argv[1:]
assert args[:2] == ["s3api", "--endpoint-url"], args
operation, args = args[3], args[4:]
options, positional = {}, []
while args:
    if args[0] == "--no-paginate":
        options[args[0]], args = True, args[1:]
    elif args[0].startswith("--"):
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
    if options.get("--output") == "json":
        bad_key = os.environ.get("FAKE_SITE_BAD_LINUX_KEY")
        if bad_key:
            names = [bad_key, *names]
        page_size = int(os.environ.get("FAKE_SITE_PAGE_SIZE", "1000"))
        start = int(options.get("--continuation-token", "0"))
        page = names[start:start + page_size]
        truncated = start + page_size < len(names)
        payload = {
            "IsTruncated": truncated,
            "KeyCount": len(page),
            "MaxKeys": page_size,
            "Name": options["--bucket"],
            "Prefix": options["--prefix"],
        }
        if page:
            payload["Contents"] = [{"Key": name, "Size": 1} for name in page]
        if truncated:
            payload["NextContinuationToken"] = str(start + page_size)
        print(json.dumps(payload))
    else:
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
elif operation == "delete-object":
    target = objects / key
    if target.exists():
        target.unlink()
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
        for relative, data in ((APK, b"verified APK bytes"), (FEED, APK_VERSION),
                               (POINTER, SITE_VERSION)):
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

    def test_stale_site_artifact_stops_before_writing_or_cleanup(self):
        self.existing(b'{"version":"0.10.0","build":1}', key=POINTER)
        self.existing(b"old", key="linux/stable/latest.json")
        for args in ((), ("--check",)):
            result = self.run_script(*args, ALLOW_DOWNGRADE="false")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("older", result.stderr)
            self.assertEqual(self.calls("put-object"), [])
            self.assertEqual(self.calls("delete-object"), [])

        result = self.run_script(ALLOW_DOWNGRADE="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bucket / "objects" / POINTER).read_bytes(), SITE_VERSION)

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
        (self.site / POINTER).write_bytes(b'{"version":"0.4.0","build":1235}')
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
        self.existing(SITE_VERSION, key=POINTER)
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

    def test_upload_purges_paginated_linux_objects_and_preserves_desktop_and_android(self):
        linux_keys = [
            "linux/apt/dists/stable/Release",
            "linux/apt/pool/main/p/ppvpn/ppvpn_0.7.7_amd64.deb",
            "linux/ppvpn-archive-keyring.deb",
            "linux/ppvpn-release.rpm",
            "linux/rpm/repodata/repomd.xml",
            "linux/stable/latest.json",
        ]
        kept_historical = [
            "android/stable/0.3.9/1200/PPVPN-0.3.9-1200-android.apk",
            "desktop/stable/0.7.7/380/PPVPN-0.7.7-macos-arm64.dmg",
        ]
        self.existing(SITE_VERSION, key=POINTER)
        for key in (*linux_keys, *kept_historical):
            self.existing(f"legacy {key}".encode(), key=key)

        result = self.run_script(FAKE_SITE_PAGE_SIZE="2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([d["--key"] for d in self.calls("delete-object")], linux_keys)
        linux_lists = [c for c in self.calls("list-objects-v2") if c["--prefix"] == "linux/"]
        self.assertEqual([c.get("--continuation-token") for c in linux_lists], [None, "2", "4"])
        self.assertTrue(all(c.get("--no-paginate") is True for c in linux_lists))
        self.assertEqual(self.bucket_keys(), sorted([APK, FEED, POINTER, *kept_historical]))
        self.assertEqual((self.bucket / "objects" / POINTER).read_bytes(), SITE_VERSION)
        for key in kept_historical:
            self.assertEqual((self.bucket / "objects" / key).read_bytes(), f"legacy {key}".encode())
        self.assertIn("deleted 6 retired linux/ objects", result.stdout)

    def test_upload_with_empty_linux_prefix_is_idempotent(self):
        self.existing(SITE_VERSION, key=POINTER)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls("delete-object"), [])
        self.assertIn("deleted 0 retired linux/ objects", result.stdout)

    def test_check_and_plan_do_not_delete_linux_objects(self):
        linux_keys = ["linux/apt/dists/stable/Release", "linux/rpm/repodata/repomd.xml"]
        self.existing(SITE_VERSION, key=POINTER)
        for key in linux_keys:
            self.existing(f"existing {key}".encode(), key=key)

        plan = self.run_script("--plan", AWS_ACCESS_KEY_ID="", AWS_SECRET_ACCESS_KEY="")
        self.assertEqual(plan.returncode, 0, plan.stderr)
        self.assertEqual(self.calls("list-objects-v2"), [])
        self.assertEqual(self.calls("delete-object"), [])

        check = self.run_script("--check", FAKE_SITE_PAGE_SIZE="1")
        self.assertEqual(check.returncode, 0, check.stderr)
        self.assertIn("would overwrite  " + POINTER, check.stdout)
        self.assertIn("would delete 2 retired linux/ objects", check.stdout)
        self.assertIn("check only: wrote nothing", check.stdout)
        self.assertEqual(self.calls("put-object"), [])
        self.assertEqual(self.calls("delete-object"), [])
        self.assertEqual(self.bucket_keys(), sorted([*linux_keys, POINTER]))

    def test_non_linux_key_in_linux_listing_aborts_without_deleting(self):
        for bad_key in (POINTER, "linux"):
            with self.subTest(bad_key=bad_key):
                log = self.bucket / "calls.jsonl"
                if log.exists():
                    log.unlink()
                self.existing(SITE_VERSION, key=POINTER)
                self.existing(b"legacy linux pointer", key="linux/stable/latest.json")
                result = self.run_script(FAKE_SITE_BAD_LINUX_KEY=bad_key)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"refusing to delete non-linux key: {bad_key}", result.stderr)
                self.assertEqual(self.calls("delete-object"), [])
                self.assertTrue((self.bucket / "objects" / POINTER).exists())


if __name__ == "__main__":
    unittest.main()
