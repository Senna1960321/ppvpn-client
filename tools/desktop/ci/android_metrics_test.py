"""Exercise the emulator measurements with API 34 shell output."""

from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "apps/flutter/e2e"))
import android_metrics as metrics


class AndroidMetrics(unittest.TestCase):
    def setUp(self):
        files = TemporaryDirectory()
        self.addCleanup(files.cleanup)
        self.apk = Path(files.name) / "app-apk-release.apk"
        self.apk.write_bytes(b"release")
        self.starts = iter([900, 320, 220, 280])
        self.memory = iter([45000, 45800, 44400])
        self.launch_state = "COLD"
        self.focus = f"  mCurrentFocus=Window{{abc u0 {metrics.PACKAGE}/MainActivity}}"
        self.original_stay_on = "0"
        self.installed = ""
        self.calls = []
        self.enterContext(patch.object(metrics, "adb", self.adb))
        self.enterContext(patch.object(metrics.time, "sleep"))

    def adb(self, *args):
        self.calls.append(args)
        if args[:2] == ("shell", "pm"):
            return self.installed
        if args[:4] == ("shell", "settings", "get", "global"):
            return self.original_stay_on
        if args[:2] in (("shell", "settings"), ("shell", "svc"), ("shell", "wm")):
            return ""
        if args[0] in ("install", "uninstall"):
            return "Success"
        if args[:3] == ("shell", "am", "start"):
            self.assertIn("-S", args)
            self.assertIn("-W", args)
            return (f"Status: ok\nLaunchState: {self.launch_state}\nActivity: {metrics.ACTIVITY}\n"
                    f"TotalTime: {next(self.starts)}\nWaitTime: 999\nComplete")
        if args == ("shell", "pidof", "-s", metrics.PACKAGE):
            return "412"
        if args == ("shell", "dumpsys", "window", "displays"):
            return self.focus if isinstance(self.focus, str) else next(self.focus)
        if args == ("shell", "dumpsys", "meminfo", "412"):
            return f" TOTAL PSS: {next(self.memory)}    TOTAL RSS: 123456    TOTAL SWAP PSS: 0"
        if args[:2] == ("shell", "getprop"):
            return "fixture"
        self.fail(f"Unexpected adb command {args}")

    def test_reports_release_bytes_and_medians_excluding_the_first_launch(self):
        result = metrics.measure(self.apk)
        self.assertEqual(result["apk_bytes"], 7)
        self.assertEqual(result["cold_start_ms"], [320, 220, 280])
        self.assertEqual(result["median_cold_start_ms"], 280)
        self.assertEqual(result["foreground_idle_pss_kib"], [45000, 45800, 44400])
        self.assertEqual(result["median_foreground_idle_pss_kib"], 45000)
        self.assertEqual(self.calls[-1], ("uninstall", metrics.PACKAGE))

    def test_transient_system_window_is_allowed_and_power_setting_is_restored(self):
        self.original_stay_on = "null"
        # The app loses focus during the first idle interval. Start a new
        # interval once its window is foreground again.
        self.focus = iter([self.focus, "mCurrentFocus=null", self.focus, self.focus] +
                          [self.focus] * 4)
        self.assertEqual(len(metrics.measure(self.apk)["foreground_idle_pss_kib"]), 3)
        self.assertIn(("shell", "wm", "dismiss-keyguard"), self.calls)
        self.assertIn(("shell", "settings", "delete", "global", "stay_on_while_plugged_in"),
                      self.calls)

    def test_hot_launch_and_background_app_fail_and_clean_up(self):
        for launch, focus, expected in [("HOT", self.focus, "cold launch"),
                                         ("COLD", "mCurrentFocus=null", "foreground")]:
            with self.subTest(launch=launch):
                self.calls.clear()
                self.launch_state, self.focus = launch, focus
                with self.assertRaisesRegex(ValueError, expected):
                    metrics.measure(self.apk)
                self.assertEqual(self.calls[-1], ("uninstall", metrics.PACKAGE))
                self.assertIn(("shell", "settings", "put", "global",
                               "stay_on_while_plugged_in", "0"), self.calls)

    def test_preinstalled_app_is_left_alone(self):
        self.installed = f"package:{metrics.PACKAGE}"
        with self.assertRaisesRegex(ValueError, "clean emulator"):
            metrics.measure(self.apk)
        self.assertEqual(self.calls, [("shell", "pm", "list", "packages", metrics.PACKAGE)])
