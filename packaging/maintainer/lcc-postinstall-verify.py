#!/usr/bin/python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Automatic post-install verification for linux-control-center-xmg.

Read-only: inspects package files, permissions, DKMS/module resolution,
services, sysfs hardware state, helper and desktop integration. Exits non-zero
if any required check fails; nothing is hidden or auto-repaired here.
"""
from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
from pathlib import Path

PACKAGE_NAME = "linux-control-center-xmg"
DKMS_VERSION = "@DKMS_VERSION@"
LIBDIR = Path("/usr/lib/linux-control-center-xmg")
FAN_UNIT = "xmg-fan-lifecycle.service"
SLEEP_UNIT = "xmg-fan-lifecycle-sleep.service"
RGB_UNIT = "lcc-rgb-bundle.service"
FAN_STATUS = Path("/sys/kernel/xmg_fan_lifecycle/status")
BATTERY_STATUS = Path("/sys/kernel/xmg_battery_lifecycle/status")


class Report:
    def __init__(self) -> None:
        self.failures: list[str] = []
        self.passed = 0

    def check(self, condition: bool, label: str, detail: str = "") -> None:
        if condition:
            self.passed += 1
            print(f"PASS: {label}", flush=True)
        else:
            self.failures.append(label + (f" — {detail}" if detail else ""))
            print(f"FAIL: {label}" + (f" — {detail}" if detail else ""), flush=True)


def run(argv: list[str], timeout: float = 30.0) -> subprocess.CompletedProcess:
    return subprocess.run(argv, stdin=subprocess.DEVNULL, text=True, capture_output=True, timeout=timeout)


def kv(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


def is_true(v: str | None) -> bool:
    return str(v or "").strip().lower() in {"1", "true", "yes"}


def root_owned(path: Path, mode: int | None = None) -> bool:
    try:
        st = os.lstat(path)
    except OSError:
        return False
    if stat.S_ISLNK(st.st_mode) or st.st_uid != 0:
        return False
    if mode is not None and stat.S_IMODE(st.st_mode) != mode:
        return False
    return True


def verify_hardware_state(r: Report, fs: dict, bs: dict,
                          lifecycle: dict | None = None) -> None:
    r.check(fs.get("fault_requires_review") == "0", "fan kernel fault_requires_review=0",
            fs.get("fault_requires_review", ""))
    r.check(fs.get("boost_active") == "0" and fs.get("boost_consistent") == "1",
            "Fan Boost inactive and consistent")
    active = fs.get("state") == "controlled_active"
    if active:
        lifecycle = lifecycle or {}
        boot = lifecycle.get("boot_restore") or {}
        owner = lifecycle.get("service") or {}
        profile = fs.get("active_profile")
        r.check(lifecycle.get("ok") is True and boot.get("valid") is True and
                boot.get("enabled") is True and bool(profile) and
                boot.get("profile_id") == profile == owner.get("active_profile") and
                owner.get("session_token_present") is True,
                "active fan profile matches the authorized boot target", profile or "")
        remaining = fs.get("lease_remaining_ms", "")
        r.check(fs.get("session_active") == "1" and fs.get("lease_armed") == "1" and
                fs.get("module_ref_held") == "1" and remaining.isdecimal() and int(remaining) > 0,
                "active fan session has a live kernel lease")
    else:
        r.check(fs.get("state") in {"loaded_automatic", "recovered_automatic"},
                "fan kernel in Firmware Automatic state", fs.get("state", ""))
        r.check(is_true(fs.get("hardware_auto_verified")), "fan hardware automatic verified")
        r.check(fs.get("session_active") == "0" and fs.get("lease_armed") == "0" and
                fs.get("module_ref_held") == "0",
                "no active fan session, lease or module reference")
        r.check(fs.get("active_profile", "") == "", "no active custom fan profile")

    idle_battery = bs.get("mode") == "IDLE" and bs.get("module_ref_held") == "0"
    foreign_battery = (active and bs.get("mode") == "FOREIGN_ACTIVE" and
                       bs.get("module_ref_held") == "1")
    r.check((idle_battery or foreign_battery) and bs.get("last_error") == "0",
            "battery state matches fan ownership", bs.get("mode", ""))
    default_bits = {"0", "0x0", "0x00"}
    r.check(bs.get("desired_bits", "").lower() in default_bits and
            bs.get("committed_profile_bits", "").lower() in default_bits,
            "battery default profile selected and confirmed")


def main() -> int:
    r = Report()
    compat_mode = os.environ.get("LCC_COMPAT_MODE", "verified")
    experimental_mode = compat_mode == "experimental"
    kver = os.uname().release
    if os.geteuid() != 0:
        print("FAIL: verifier must run as root", flush=True)
        return 1

    # Package payload and permissions.
    for path, mode in (
        (Path("/usr/bin/lcc"), 0o755),
        (LIBDIR / "lcc-helper.py", 0o755),
        (LIBDIR / "xmg_fan_service.py", 0o755),
        (LIBDIR / "xmg_fanctl.py", 0o755),
        (LIBDIR / "xmg_batteryctl.py", 0o755),
        (LIBDIR / "profile_store.py", 0o644),
        (LIBDIR / "power_profiles.py", 0o644),
        (LIBDIR / "battery_product.py", 0o644),
        (LIBDIR / "known_profiles_20261221.json", 0o644),
        (LIBDIR / "v3_python/xmg_core/control_center/turbo.py", 0o644),
        (LIBDIR / "lcc-maintain.py", 0o755),
        (LIBDIR / "lcc-rgb-bundle-setup.py", 0o755),
        (Path("/usr/src") / f"{PACKAGE_NAME}-{DKMS_VERSION}" / "dkms.conf", 0o644),
    ):
        r.check(root_owned(path, mode), f"package file and permissions: {path}")

    # Runtime state directories and RGB authorization marker.
    r.check(root_owned(Path("/etc/lcc"), 0o700), "/etc/lcc is root-only 0700")
    r.check(root_owned(Path("/var/lib/lcc"), 0o700), "/var/lib/lcc is root-only 0700")
    marker = Path("/etc/lcc/rgb-hardware-session-authorized")
    r.check(root_owned(marker, 0o600), "RGB owner authorization marker is root-only 0600")
    rgb_bundle = Path("/run/xmg-rgb-native/protected")
    r.check(root_owned(rgb_bundle, 0o700), "seeded RGB bundle directory is root-only 0700")
    r.check(
        root_owned(rgb_bundle / "manifest.json", 0o600)
        and (rgb_bundle / "rgb_native_privileged_backend.py").is_file(),
        "seeded RGB bundle manifest and backend present",
    )
    src_manifest = LIBDIR / "rgb-native-source" / "manifest.json"
    r.check(root_owned(LIBDIR / "rgb-native-source", 0o700) and src_manifest.is_file(),
            "package RGB source bundle present root-only")

    # Helper/binary smoke checks (no hardware I/O, no display needed).
    try:
        ver = run(["/usr/bin/lcc", "--version"], timeout=20.0)
        r.check(ver.returncode == 0 and "lcc " in (ver.stdout or ""), "lcc --version executes",
                (ver.stderr or ver.stdout or "").strip()[:300])
    except Exception as exc:
        r.check(False, "lcc --version executes", repr(exc))
    r.check((LIBDIR / "lcc-helper.py").read_text(encoding="utf-8").find(str(LIBDIR)) >= 0,
            "helper references installed libexec path")

    if experimental_mode:
        # Experimental/unknown hardware: no incompatible kernel modules/services
        # may be activated. Autoload is masked fail-closed.
        for conf in ("xmg-fan-lifecycle.conf", "xmg-battery-lifecycle.conf"):
            p = Path("/etc/modules-load.d", conf)
            r.check(p.is_symlink() and os.readlink(p) == "/dev/null",
                    f"boot autoload masked for experimental hardware: {conf}")
        for mod in ("xmg_fan_lifecycle", "xmg_battery_lifecycle"):
            r.check(not Path(f"/sys/module/{mod}").exists(),
                    f"{mod} not auto-loaded on experimental hardware")
        sc = shutil.which("systemctl")
        if sc:
            for unit in (FAN_UNIT, SLEEP_UNIT):
                enabled = run([sc, "is-enabled", "--quiet", unit], timeout=15.0).returncode == 0
                r.check(not enabled, f"{unit} disabled on experimental hardware")
            enabled = run([sc, "is-enabled", "--quiet", RGB_UNIT], timeout=15.0).returncode == 0
            r.check(enabled, f"{RGB_UNIT} enabled (userspace RGB only)")
        else:
            r.check(False, "systemctl available")
    else:
        # DKMS and modules.
        dkms = shutil.which("dkms")
        if dkms:
            res = run(["dkms", "status"], timeout=30.0)
            lines = (res.stdout or "")
            r.check(
                f"{PACKAGE_NAME}/{DKMS_VERSION}" in lines and "installed" in lines,
                "DKMS module installed for running kernel",
                lines.strip()[:400],
            )
        else:
            r.check(False, "dkms command available")
        for mod in ("xmg_fan_lifecycle", "xmg_battery_lifecycle"):
            mi = shutil.which("modinfo")
            if mi:
                res = run([mi, "-n", mod], timeout=20.0)
                p = (res.stdout or "").strip()
                r.check(res.returncode == 0 and "/updates/dkms/" in str(Path(p).resolve()) if p else False,
                        f"{mod} resolves to DKMS location", p[:300])
            r.check(Path(f"/sys/module/{mod}").exists(), f"{mod} is loaded")
        for conf in ("xmg-fan-lifecycle.conf", "xmg-battery-lifecycle.conf"):
            r.check(Path("/usr/lib/modules-load.d", conf).is_file(), f"boot autoload config present: {conf}")

        # Services.
        sc = shutil.which("systemctl")
        if sc:
            for unit, want_active, want_enabled in (
                (FAN_UNIT, True, True),
                (SLEEP_UNIT, False, True),
                (RGB_UNIT, False, True),
            ):
                active = run([sc, "is-active", "--quiet", unit], timeout=15.0).returncode == 0
                enabled = run([sc, "is-enabled", "--quiet", unit], timeout=15.0).returncode == 0
                if want_active:
                    r.check(active, f"{unit} active")
                r.check(enabled, f"{unit} enabled")
            sock = Path("/run/xmg-fan-lifecycle/control.sock")
            r.check(sock.exists() and root_owned(sock), "fan lifecycle socket present root-only")
            rgb_sock = Path("/run/xmg-fan-lifecycle/rgb-inactivity.sock")
            r.check(rgb_sock.exists() and root_owned(rgb_sock),
                    "narrow RGB inactivity socket present root-owned/admin-group")
        else:
            r.check(False, "systemctl available")

        # The service can restore an explicitly enabled boot profile on start.
        try:
            fs = kv(FAN_STATUS)
            lifecycle = None
            if fs.get("state") == "controlled_active":
                res = run([str(LIBDIR / "xmg_fanctl.py"), "status"], timeout=15.0)
                if res.returncode == 0:
                    lifecycle = json.loads(res.stdout)
                fs = kv(FAN_STATUS)
            verify_hardware_state(r, fs, kv(BATTERY_STATUS), lifecycle)
        except Exception as exc:
            r.check(False, "fan and battery startup status readable", repr(exc))

    # Desktop integration and icons.
    desktop = Path("/usr/share/applications/linux-control-center-xmg.desktop")
    r.check(desktop.is_file(), "desktop entry installed")
    if desktop.is_file():
        text = desktop.read_text(encoding="utf-8")
        r.check("Exec=lcc\n" in text, "desktop Exec=lcc")
        r.check("Icon=linux-control-center-xmg\n" in text, "desktop Icon matches application ID")
        r.check("StartupWMClass=linux-control-center-xmg\n" in text, "desktop StartupWMClass matches application ID")
    dfv = shutil.which("desktop-file-validate")
    if dfv and desktop.is_file():
        res = run([dfv, str(desktop)], timeout=20.0)
        r.check(res.returncode == 0, "desktop-file-validate passes", (res.stderr or "").strip()[:400])
    for size in (16, 24, 32, 48, 64, 128, 256):
        p = Path(f"/usr/share/icons/hicolor/{size}x{size}/apps/linux-control-center-xmg.png")
        r.check(p.is_file() and p.stat().st_size > 0, f"icon PNG {size}x{size} installed")
    r.check(
        Path("/usr/share/icons/hicolor/scalable/apps/linux-control-center-xmg.svg").is_file(),
        "scalable application icon installed",
    )
    r.check(
        Path("/usr/share/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg").is_file(),
        "symbolic tray icon installed",
    )
    r.check(Path("/usr/share/polkit-1/rules.d/50-linux-control-center-xmg.rules").is_file(),
            "polkit rule installed")
    r.check(Path("/usr/lib/udev/rules.d/70-linux-control-center-xmg.rules").is_file(),
            "udev hardening rule installed")
    r.check(Path("/usr/share/doc/linux-control-center-xmg/README.md").is_file(),
            "documentation installed")

    # Ownership sanity: no package config shadowing in /etc systemd/modules-load.
    for legacy in (
        "/etc/systemd/system/xmg-fan-lifecycle.service",
        "/etc/systemd/system/xmg-fan-lifecycle-sleep.service",
        "/etc/systemd/system/lcc-rgb-bundle.service",
    ):
        r.check(not Path(legacy).exists(), f"no shadowing legacy config: {legacy}")
    for conf in ("xmg-fan-lifecycle.conf", "xmg-battery-lifecycle.conf"):
        p = Path("/etc/modules-load.d", conf)
        if experimental_mode:
            r.check(p.is_symlink() and os.readlink(p) == "/dev/null",
                    f"experimental autoload mask verified: {p}")
        else:
            r.check(not p.exists(), f"no shadowing legacy config: {p}")

    print(f"post-install verification: {r.passed} passed, {len(r.failures)} failed", flush=True)
    if r.failures:
        for f in r.failures:
            print(f"  - {f}", file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
