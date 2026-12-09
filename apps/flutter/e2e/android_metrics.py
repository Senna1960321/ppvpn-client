"""Measure the release APK on the CI emulator before the debug smoke tests."""

import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import sys
import time


PACKAGE = "com.peakpassvpn.ppvpn"
ACTIVITY = PACKAGE + "/.MainActivity"
IDLE_SECONDS = 10


def adb(*args):
    return subprocess.check_output(["adb", "-e", *args], text=True, timeout=60).strip()


def cold_start_ms():
    output = adb("shell", "am", "start", "-S", "-W", "-a", "android.intent.action.MAIN",
                 "-c", "android.intent.category.LAUNCHER", "-n", ACTIVITY)
    fields = dict(line.split(": ", 1) for line in output.splitlines() if ": " in line)
    if (fields.get("Status") != "ok" or fields.get("LaunchState") != "COLD"
            or fields.get("Activity") != ACTIVITY or not fields.get("TotalTime", "").isdigit()):
        raise ValueError(f"Expected a cold launch of {ACTIVITY}:\n{output}")
    return int(fields["TotalTime"])


def idle_pss_kib():
    pid = adb("shell", "pidof", "-s", PACKAGE)
    time.sleep(IDLE_SECONDS)
    if not pid.isdecimal() or adb("shell", "pidof", "-s", PACKAGE) != pid:
        raise ValueError("UI process changed while waiting for it to settle")
    windows = adb("shell", "dumpsys", "window", "displays")
    if not any("mCurrentFocus=Window{" in line and PACKAGE + "/" in line
               for line in windows.splitlines()):
        raise ValueError("App does not have a foreground window")
    memory = adb("shell", "dumpsys", "meminfo", pid)
    total = re.search(r"^\s*TOTAL PSS:\s*(\d+)\b", memory, re.MULTILINE)
    if not total or int(total[1]) == 0:
        raise ValueError("Missing main-process TOTAL PSS in dumpsys meminfo")
    return int(total[1])


def measure(apk):
    apk_bytes = apk.stat().st_size
    if not apk_bytes:
        raise ValueError("Empty APK")
    installed = adb("shell", "pm", "list", "packages", PACKAGE).splitlines()
    if f"package:{PACKAGE}" in installed:
        raise ValueError("Use a clean emulator without the app installed")
    adb("install", str(apk))
    try:
        # Exclude first-install setup. Keep account and tunnel state at their defaults.
        cold_start_ms()
        time.sleep(IDLE_SECONDS)
        startup, pss = [], []
        for _ in range(3):
            startup.append(cold_start_ms())
            pss.append(idle_pss_kib())
        return {
            "commit": os.environ.get("GITHUB_SHA"),
            "build_fingerprint": adb("shell", "getprop", "ro.build.fingerprint"),
            "abi": adb("shell", "getprop", "ro.product.cpu.abi"),
            "apk": apk.name, "apk_bytes": apk_bytes, "idle_seconds": IDLE_SECONDS,
            "cold_start_ms": startup, "median_cold_start_ms": median(startup),
            "foreground_idle_pss_kib": pss, "median_foreground_idle_pss_kib": median(pss),
        }
    finally:
        # The smoke tests install their own debug APK and expect fresh app data.
        adb("uninstall", PACKAGE)


if __name__ == "__main__":
    report = Path(__file__).resolve().parents[1] / "build/android-app-metrics.json"
    report.unlink(missing_ok=True)
    result = measure(Path(sys.argv[1]))
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as output:
            print("### Android release APK · emulator\n", file=output)
            print("| Metric | Result |\n| --- | ---: |", file=output)
            print(f"| Process-cold Activity start (median) | {result['median_cold_start_ms']} ms |",
                  file=output)
            print(f"| Foreground idle UI process PSS (median) | "
                  f"{result['median_foreground_idle_pss_kib']} KiB |", file=output)
            print(f"| APK size | {result['apk_bytes']} bytes |", file=output)
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps(result, indent=2) + "\n")
