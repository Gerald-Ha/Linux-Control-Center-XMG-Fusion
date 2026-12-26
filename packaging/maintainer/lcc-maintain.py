#!/usr/bin/python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Maintainer-script logic for the linux-control-center-xmg Debian package.

All privileged hardware operations go through the qualified lifecycle service
socket or the reviewed hibernate rollback module. No raw EC/HID access and no
forced module unload/uninstall path is implemented here.
"""
from __future__ import annotations

import glob
import json
import os
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import time
from pathlib import Path

PACKAGE_NAME = "linux-control-center-xmg"
PACKAGE_VERSION = "@VERSION@"
DKMS_VERSION = "@DKMS_VERSION@"
LIBDIR = Path("/usr/lib/linux-control-center-xmg")
FAN_UNIT = "xmg-fan-lifecycle.service"
SLEEP_UNIT = "xmg-fan-lifecycle-sleep.service"
RGB_UNIT = "lcc-rgb-bundle.service"
FAN_MODULE = "xmg_fan_lifecycle"
BATTERY_MODULE = "xmg_battery_lifecycle"
SERVICE_SOCKET = "/run/xmg-fan-lifecycle/control.sock"
FAN_STATUS = Path("/sys/kernel/xmg_fan_lifecycle/status")
BATTERY_STATUS = Path("/sys/kernel/xmg_battery_lifecycle/status")
FAN_CONTROL = Path("/sys/kernel/xmg_fan_lifecycle/control")
BATTERY_CONTROL = Path("/sys/kernel/xmg_battery_lifecycle/control")
RGB_MARKER = Path("/etc/lcc/rgb-hardware-session-authorized")
RGB_SETUP = LIBDIR / "lcc-rgb-bundle-setup.py"
POSTINSTALL_VERIFY = LIBDIR / "lcc-postinstall-verify.py"
HIBERNATE_RECORD = Path("/var/lib/xmg-fan-lifecycle/hibernate-setup/managed_installation.json")
DKMS_TREE = Path("/var/lib/dkms")
LCC_GUI_EXECUTABLE = Path("/usr/bin/lcc")
DMI_EXPECTED = {
    "sys_vendor": "SchenkerTechnologiesGmbH",
    "product_name": "XMG FUSION (E24)",
    "product_sku": "XFU15E24",
    "board_vendor": "NB02",
    "board_name": "GM5IXxA",
    "bios_version": "N.1.07A08",
    "bios_date": "11/06/2024",
}
AUTOMATIC_FAN_STATES = {"loaded_automatic", "recovered_automatic"}


class MaintainerError(RuntimeError):
    pass


def log(message: str) -> None:
    print(f"linux-control-center-xmg: {message}", flush=True)


def warn(message: str) -> None:
    print(f"linux-control-center-xmg: WARNING: {message}", file=sys.stderr, flush=True)


def run(argv: list[str], timeout: float = 120.0) -> subprocess.CompletedProcess:
    return subprocess.run(
        argv,
        stdin=subprocess.DEVNULL,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def run_checked(argv: list[str], *, timeout: float = 120.0, what: str = "") -> str:
    try:
        res = run(argv, timeout=timeout)
    except FileNotFoundError as exc:
        raise MaintainerError(f"{what or argv[0]}: command not found ({exc})") from exc
    except subprocess.TimeoutExpired as exc:
        raise MaintainerError(f"{what or ' '.join(argv)}: timed out after {timeout:.0f}s") from exc
    if res.returncode != 0:
        out = ((res.stdout or "") + "\n" + (res.stderr or "")).strip()
        if len(out) > 4000:
            out = out[-4000:]
        raise MaintainerError(
            f"{what or ' '.join(argv)} failed (rc={res.returncode})"
            + (f":\n{out}" if out else "")
        )
    return (res.stdout or "").strip()


def parse_kv(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in (text or "").splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


def is_true(value) -> bool:
    return str(value).strip().lower() in {"1", "true", "yes", "on"}


def read_status(path: Path) -> dict[str, str]:
    try:
        return parse_kv(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise MaintainerError(f"cannot read {path}: {exc}") from exc


def module_loaded(name: str) -> bool:
    try:
        return Path(f"/sys/module/{name}").exists()
    except OSError:
        return False


def unit_active(unit: str) -> bool:
    if shutil.which("systemctl") is None:
        return False
    res = run(["systemctl", "is-active", "--quiet", unit], timeout=15.0)
    return res.returncode == 0


def systemctl(*args: str, check: bool = True, timeout: float = 60.0) -> str:
    if check:
        return run_checked(["systemctl", *args], timeout=timeout, what=f"systemctl {' '.join(args)}")
    res = run(["systemctl", *args], timeout=timeout)
    return (res.stdout or "").strip()


def service_send(req: dict, timeout: float = 25.0) -> dict:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    try:
        s.connect(SERVICE_SOCKET)
        s.sendall((json.dumps(req, separators=(",", ":")) + "\n").encode())
        chunks = bytearray()
        while True:
            b = s.recv(65536)
            if not b:
                break
            chunks.extend(b)
            if b"\n" in b:
                break
        text = chunks.decode("utf-8", "replace").strip()
        if not text:
            raise MaintainerError("lifecycle service returned an empty response")
        try:
            out = json.loads(text)
        except Exception as exc:
            raise MaintainerError(f"lifecycle service returned non-JSON: {type(exc).__name__}") from exc
        if not isinstance(out, dict):
            raise MaintainerError("lifecycle service returned a non-object response")
        return out
    except MaintainerError:
        raise
    except Exception as exc:
        raise MaintainerError(f"lifecycle service unreachable: {exc!r}") from exc
    finally:
        s.close()


def secure_boot_enabled() -> bool:
    try:
        for path in glob.glob("/sys/firmware/efi/efivars/SecureBoot-*"):
            data = Path(path).read_bytes()
            if len(data) >= 5 and data[4] == 1:
                return True
    except OSError:
        pass
    return False


def hardware_dmi_matches() -> tuple[bool, str]:
    mismatches = []
    for name, expected in DMI_EXPECTED.items():
        p = Path("/sys/class/dmi/id") / name
        try:
            actual = p.read_text(encoding="utf-8").strip()
        except OSError:
            mismatches.append(f"{name}: unavailable")
            continue
        if actual != expected:
            mismatches.append(f"{name}: {actual!r} != {expected!r}")
    return (not mismatches, "; ".join(mismatches))


def dkms_lines() -> list[str]:
    if shutil.which("dkms") is None:
        return []
    res = run(["dkms", "status"], timeout=30.0)
    return [l.strip() for l in (res.stdout or "").splitlines() if l.strip()]


def dkms_versions() -> list[str]:
    """Return package versions from `dkms status` in all line formats.

    Normal: `linux-control-center-xmg/0.1.0, 7.0.0-48-generic, x86_64: installed`
    Broken: `linux-control-center-xmg/0.1.0: broken`
    """
    versions: list[str] = []
    prefix = PACKAGE_NAME + "/"
    pattern = re.compile(r"^" + re.escape(prefix) + r"([^,:\s]+)")
    for line in dkms_lines():
        m = pattern.match(line)
        if not m:
            continue
        ver = m.group(1).strip()
        if ver and ver not in versions:
            versions.append(ver)
    return versions


def remove_previous_dkms_version(ver: str) -> None:
    """Remove one old DKMS registration; purge stale broken trees safely.

    When upgrading to a new upstream version, dpkg may remove the old
    /usr/src/linux-control-center-xmg-<old> directory before the new postinst
    runs. DKMS then marks the old registration as `broken` and refuses normal
    `dkms remove` (rc=4). The package owns only its own DKMS tree, so a broken
    registration for this exact validated version is removed after confirming
    neither lifecycle module is loaded.
    """
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.+:~_-]*", ver) or ".." in ver:
        raise MaintainerError(f"refusing unsafe DKMS version identifier: {ver!r}")
    res = run(
        ["dkms", "remove", "-m", PACKAGE_NAME, "-v", ver, "--all"],
        timeout=180.0,
    )
    if res.returncode == 0:
        log(f"removed DKMS registration {PACKAGE_NAME}/{ver}")
        return
    out = ((res.stdout or "") + "\n" + (res.stderr or "")).strip()
    if "broken" not in out.lower():
        raise MaintainerError(
            f"dkms remove {ver} failed (rc={res.returncode})"
            + (f":\n{out[-4000:]}" if out else "")
        )
    for name in (FAN_MODULE, BATTERY_MODULE):
        if module_loaded(name):
            raise MaintainerError(
                f"cannot purge broken DKMS registration {PACKAGE_NAME}/{ver} "
                f"while kernel module {name} is loaded"
            )
    dkms_root = DKMS_TREE / PACKAGE_NAME
    tree = dkms_root / ver
    removed: list[str] = []
    if dkms_root.is_dir() and not dkms_root.is_symlink():
        for child in list(dkms_root.iterdir()):
            if not child.is_symlink():
                continue
            try:
                target = os.readlink(child)
            except OSError:
                continue
            if (
                target == ver
                or target.startswith(ver + "/")
                or f"/{PACKAGE_NAME}/{ver}/" in target
            ):
                child.unlink()
                removed.append(str(child))
    if tree.is_symlink():
        raise MaintainerError(f"refusing symlinked DKMS tree path: {tree}")
    if tree.is_dir():
        shutil.rmtree(tree)
        removed.append(str(tree))
    if not removed:
        raise MaintainerError(
            f"broken DKMS registration {PACKAGE_NAME}/{ver} could not be located for safe cleanup"
        )
    if dkms_root.is_dir():
        try:
            dkms_root.rmdir()
        except OSError:
            pass
    log(
        f"purged broken stale DKMS registration {PACKAGE_NAME}/{ver}: "
        + ", ".join(removed)
    )


def modinfo_path(module: str) -> str | None:
    if shutil.which("modinfo") is None:
        return None
    res = run(["modinfo", "-n", module], timeout=15.0)
    if res.returncode != 0:
        return None
    return (res.stdout or "").strip() or None


def package_module_path_ok(path: str | None) -> bool:
    if not path:
        return False
    try:
        rp = str(Path(path).resolve())
    except OSError:
        rp = path
    return "/updates/dkms/" in rp


def legacy_conflicts() -> list[str]:
    paths: list[Path] = [
        Path("/etc/systemd/system/xmg-fan-lifecycle.service"),
        Path("/etc/systemd/system/xmg-fan-lifecycle-sleep.service"),
        Path("/etc/systemd/system/lcc-rgb-bundle.service"),
        Path("/etc/modules-load.d/xmg-fan-lifecycle.conf"),
        Path("/etc/modules-load.d/xmg-battery-lifecycle.conf"),
        Path("/usr/local/libexec/lcc"),
        Path("/usr/local/libexec/xmg-fan-lifecycle"),
    ]
    kver = os.uname().release
    for name in (FAN_MODULE, BATTERY_MODULE):
        paths.append(Path(f"/lib/modules/{kver}/extra/{name}.ko"))
        paths.append(Path(f"/usr/lib/modules/{kver}/extra/{name}.ko"))
    found = [str(p) for p in paths if p.exists() or p.is_symlink()]
    for name in (FAN_MODULE, BATTERY_MODULE):
        p = modinfo_path(name)
        if p and not package_module_path_ok(p):
            found.append(f"conflicting module resolution for {name}: {p}")
    return found


def kver_headers_ok() -> tuple[bool, str]:
    kver = os.uname().release
    build = Path(f"/lib/modules/{kver}/build")
    if not (build / "Makefile").is_file():
        return False, (
            f"kernel headers for running kernel {kver} are missing ({build}/Makefile). "
            f"Install linux-headers-{kver} (or the matching linux-headers metapackage) and retry."
        )
    return True, ""


def ensure_rgb_bundle_and_marker() -> None:
    if not RGB_SETUP.is_file() or RGB_SETUP.is_symlink():
        raise MaintainerError(f"RGB bundle setup helper missing: {RGB_SETUP}")
    run_checked(
        ["/usr/bin/python3", "-I", str(RGB_SETUP)],
        timeout=30.0,
        what="seed RGB protected bundle",
    )
    for d, mode in ((Path("/etc/lcc"), 0o700), (Path("/var/lib/lcc"), 0o700)):
        if d.exists() or d.is_symlink():
            st = os.lstat(d)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0:
                raise MaintainerError(f"unsafe directory {d}")
        else:
            d.mkdir(mode=mode)
        os.chown(d, 0, 0)
        os.chmod(d, mode)
    if RGB_MARKER.exists() or RGB_MARKER.is_symlink():
        st = os.lstat(RGB_MARKER)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            raise MaintainerError(f"unsafe RGB authorization marker: {RGB_MARKER}")
    else:
        # Package installation is the owner's explicit authorization for the
        # qualified RGB helper; the GUI still requires an explicit Apply click.
        fd = os.open(str(RGB_MARKER), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        os.close(fd)
    os.chown(RGB_MARKER, 0, 0)
    os.chmod(RGB_MARKER, 0o600)


def postinst_dkms() -> None:
    kver = os.uname().release
    ok, msg = kver_headers_ok()
    if not ok:
        raise MaintainerError(msg)
    if shutil.which("dkms") is None:
        raise MaintainerError("dkms is not installed; cannot build kernel modules for the running kernel")
    # Refuse to rebuild over modules loaded from a non-package path. Modules
    # loaded from the package's own DKMS location are allowed for configure retries.
    for name in (FAN_MODULE, BATTERY_MODULE):
        p = modinfo_path(name)
        if module_loaded(name) and p and not package_module_path_ok(p):
            raise MaintainerError(
                f"conflicting loaded module {name} from {p}; stop the old manual installation before retry"
            )
    for old_ver in dkms_versions():
        log(f"removing previous DKMS registration {PACKAGE_NAME}/{old_ver}")
        remove_previous_dkms_version(old_ver)
    log(f"registering DKMS source {PACKAGE_NAME}/{DKMS_VERSION}")
    run_checked(
        ["dkms", "add", "-m", PACKAGE_NAME, "-v", DKMS_VERSION],
        timeout=60.0,
        what="dkms add",
    )
    try:
        log(f"building kernel modules for {kver}")
        run_checked(
            ["dkms", "build", "-m", PACKAGE_NAME, "-v", DKMS_VERSION, "-k", kver],
            timeout=900.0,
            what=f"dkms build for {kver}",
        )
        log(f"installing kernel modules for {kver}")
        run_checked(
            ["dkms", "install", "-m", PACKAGE_NAME, "-v", DKMS_VERSION, "-k", kver],
            timeout=300.0,
            what=f"dkms install for {kver}",
        )
    except Exception:
        # Leave no half-registered DKMS entry, but keep the source tree intact
        # for diagnostics and a retry.
        run(["dkms", "remove", "-m", PACKAGE_NAME, "-v", DKMS_VERSION, "--all"], timeout=180.0)
        raise
    status = "\n".join(dkms_lines())
    if f"{PACKAGE_NAME}/{DKMS_VERSION}" not in status or "installed" not in status:
        raise MaintainerError(f"DKMS did not report an installed module:\n{status}")
    for name in (FAN_MODULE, BATTERY_MODULE):
        p = modinfo_path(name)
        if not package_module_path_ok(p):
            raise MaintainerError(f"module {name} did not resolve to the DKMS install location (got {p!r})")
    run_checked(["depmod", "-a", kver], timeout=60.0, what="depmod")


def load_modules() -> list[str]:
    loaded_now: list[str] = []
    for name in (FAN_MODULE, BATTERY_MODULE):
        if module_loaded(name):
            p = modinfo_path(name)
            if not package_module_path_ok(p):
                raise MaintainerError(f"refusing to reuse conflicting loaded module {name} from {p!r}")
            continue
        res = run(["modprobe", name], timeout=60.0)
        if res.returncode != 0:
            out = ((res.stdout or "") + "\n" + (res.stderr or "")).strip()
            hint = ""
            if secure_boot_enabled():
                hint = (
                    " Secure Boot is enabled: the module must be signed with an enrolled MOK key. "
                    "Secure Boot was not disabled; enroll/configure a MOK signing key or disable "
                    "Secure Boot manually in firmware if you accept the security implications."
                )
            raise MaintainerError(
                f"modprobe {name} failed (rc={res.returncode}){hint}"
                + (f": {out}" if out else "")
            )
        if not module_loaded(name):
            raise MaintainerError(f"modprobe {name} returned success but /sys/module/{name} is missing")
        loaded_now.append(name)
    for name in (FAN_MODULE, BATTERY_MODULE):
        p = modinfo_path(name)
        if not package_module_path_ok(p):
            raise MaintainerError(f"loaded module {name} resolves outside DKMS: {p!r}")
    return loaded_now


def migrate_autostart_entry_text(text: str) -> tuple[str, bool]:
    """Upgrade a legacy LCC XDG autostart entry to the dedicated autostart
    mode without touching unrelated entries. Only the exact legacy
    `Exec=lcc` line is changed; the result starts in the tray when enabled."""
    changed = False
    out = []
    for line in text.splitlines(keepends=True):
        stripped = line.rstrip("\r\n")
        if stripped.strip() == "Exec=lcc":
            newline = line[len(stripped):]
            out.append("Exec=lcc --autostart" + newline)
            changed = True
        else:
            out.append(line)
    return "".join(out), changed


def migrate_user_autostart_entries(home_root: Path = Path("/home")) -> int:
    """Conservatively update existing per-user LCC autostart entries on package
    upgrade. Symlinks/non-regular files are never followed or rewritten."""
    migrated = 0
    try:
        homes = sorted(home_root.iterdir())
    except OSError:
        return 0
    for home in homes:
        path = home / ".config" / "autostart" / "linux-control-center-xmg.desktop"
        try:
            st = os.lstat(path)
            if not stat.S_ISREG(st.st_mode):
                continue
            text = path.read_text(encoding="utf-8")
        except OSError:
            continue
        new_text, changed = migrate_autostart_entry_text(text)
        if not changed:
            continue
        tmp = path.with_name(path.name + ".upgrade.tmp")
        try:
            tmp.write_text(new_text, encoding="utf-8")
            os.chmod(tmp, stat.S_IMODE(st.st_mode))
            os.chown(tmp, st.st_uid, st.st_gid)
            os.replace(tmp, path)
            migrated += 1
            log(f"updated existing autostart entry for {home.name} to tray-aware autostart mode")
        except OSError as exc:
            warn(f"could not update autostart entry for {home.name}: {exc}")
            try:
                tmp.unlink(missing_ok=True)
            except OSError:
                pass
    return migrated


MODULE_AUTOLOAD_CONFS = ("xmg-fan-lifecycle.conf", "xmg-battery-lifecycle.conf")


def set_module_autoload_masked(masked: bool) -> None:
    """On experimental/unknown hardware, mask fan/battery module autoload so
    systemd-modules-load never attempts incompatible EC modules at boot."""
    base = Path("/etc/modules-load.d")
    if masked:
        base.mkdir(mode=0o755, parents=True, exist_ok=True)
        for name in MODULE_AUTOLOAD_CONFS:
            path = base / name
            if path.is_symlink():
                if os.readlink(path) == "/dev/null":
                    continue
                raise MaintainerError(f"unsafe existing module mask: {path}")
            if path.exists():
                st = os.lstat(path)
                if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
                    raise MaintainerError(f"unsafe existing autoload config: {path}")
                raise MaintainerError(
                    f"manual modules-load config present: {path}; refusing to override"
                )
            path.symlink_to("/dev/null")
    else:
        for name in MODULE_AUTOLOAD_CONFS:
            path = base / name
            if path.is_symlink() and os.readlink(path) == "/dev/null":
                path.unlink()
            elif path.exists():
                raise MaintainerError(f"unexpected manual autoload config exists: {path}")


def postinst_configure() -> None:
    if os.geteuid() != 0:
        raise MaintainerError("postinst must run as root")
    log("configuring Linux Control Center for XMG")
    conflicts = legacy_conflicts()
    if conflicts:
        raise MaintainerError(
            "conflicting manually deployed components were found; archive/remove them before installing:\n  "
            + "\n  ".join(conflicts)
        )
    matches, detail = hardware_dmi_matches()
    verified_reference = bool(matches)
    # Clean up an instance started from an older package version whose prerm
    # predates graceful GUI shutdown (e.g. upgrade from <= 2.0.0-5).
    terminate_lcc_gui_processes()
    migrate_user_autostart_entries()
    ensure_rgb_bundle_and_marker()
    if verified_reference:
        set_module_autoload_masked(False)
        if module_loaded(FAN_MODULE) or module_loaded(BATTERY_MODULE):
            # Recovery path for an upgrade/configure whose prerm could not
            # finish (for example the old package's in-memory fault_mode made
            # restore refuse). DKMS cannot safely purge a broken previous
            # registration while its modules are loaded. Reuse the same
            # fail-closed drain/verification/non-forced unload path before
            # rebuilding and loading the new modules.
            log("lifecycle kernel modules still loaded; restoring and unloading before DKMS configure")
            drain_hardware_and_modules()
        postinst_dkms()
        newly_loaded = load_modules()
    else:
        log("hardware fingerprint is not the verified XMG FUSION (E24) reference: "
            f"installing in experimental compatibility mode ({detail})")
        log("no EC/fan/battery kernel module build, autoload activation or service activation on this hardware")
        newly_loaded = []
    try:
        systemctl("daemon-reload")
        if verified_reference:
            systemctl("enable", FAN_UNIT, SLEEP_UNIT, RGB_UNIT)
        else:
            set_module_autoload_masked(True)
            for unit in (FAN_UNIT, SLEEP_UNIT):
                if unit_active(unit):
                    systemctl("stop", unit, check=False, timeout=40.0)
                systemctl("disable", unit, check=False, timeout=20.0)
            systemctl("enable", RGB_UNIT)
        # The RGB bundle was already seeded by ensure_rgb_bundle_and_marker().
        # Do not invoke the boot-time --restore-saved path during package
        # install/upgrade: lighting is restored only on an actual boot (or an
        # explicit systemctl start of the unit), never as an upgrade side effect.
        # On experimental/unknown hardware the helper refuses automatic RGB
        # restore without same-boot root experimental consent anyway.
        if verified_reference:
            if not unit_active(FAN_UNIT):
                systemctl("start", FAN_UNIT)
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline and not unit_active(FAN_UNIT):
                time.sleep(0.25)
            if not unit_active(FAN_UNIT):
                raise MaintainerError(f"{FAN_UNIT} did not become active after installation")
        for tool, args in (
            ("update-desktop-database", ["/usr/share/applications"]),
            ("gtk-update-icon-cache", ["-q", "-t", "/usr/share/icons/hicolor"]),
        ):
            if shutil.which(tool):
                res = run([tool, *args], timeout=30.0)
                if res.returncode != 0:
                    warn(f"{tool} returned rc={res.returncode}; desktop caches may refresh on next login")
        if not POSTINSTALL_VERIFY.is_file():
            raise MaintainerError(f"post-install verifier missing: {POSTINSTALL_VERIFY}")
        verify_env = dict(os.environ)
        verify_env["LCC_COMPAT_MODE"] = "verified" if verified_reference else "experimental"
        res = subprocess.run(["/usr/bin/python3", "-I", str(POSTINSTALL_VERIFY)],
                             stdin=subprocess.DEVNULL, text=True, capture_output=True,
                             timeout=90.0, env=verify_env)
        if res.stdout:
            print(res.stdout.rstrip(), flush=True)
        if res.returncode != 0:
            if res.stderr:
                print(res.stderr.rstrip(), file=sys.stderr, flush=True)
            raise MaintainerError(f"post-install verification failed (rc={res.returncode})")
    except Exception:
        # A broken service initialization must be visible to apt/dpkg and must
        # not leave enabled units that fail at every boot. Do not force-unload.
        for unit in (FAN_UNIT, SLEEP_UNIT, RGB_UNIT):
            try:
                if unit_active(unit):
                    systemctl("stop", unit, check=False, timeout=35.0)
                systemctl("disable", unit, check=False, timeout=20.0)
            except Exception:
                pass
        try:
            systemctl("daemon-reload", check=False)
        except Exception:
            pass
        raise
    log("installation and post-install verification completed")


def fan_status_safe(st: dict[str, str]) -> bool:
    state = st.get("state", "")
    return (
        state in AUTOMATIC_FAN_STATES
        and is_true(st.get("hardware_auto_verified"))
        and not is_true(st.get("session_active"))
        and not is_true(st.get("lease_armed"))
        and not is_true(st.get("module_ref_held"))
        and not is_true(st.get("boost_active"))
        and is_true(st.get("boost_consistent"))
        and not is_true(st.get("fault_requires_review"))
        and not (st.get("active_profile") or "").strip()
    )


def battery_status_safe(st: dict[str, str]) -> bool:
    return (
        st.get("mode") == "IDLE"
        and not is_true(st.get("module_ref_held"))
        and (st.get("desired_bits", "0x00").lower() in {"0", "0x0", "0x00"})
    )


def drain_hardware_and_modules() -> None:
    kver = os.uname().release
    fan_loaded = module_loaded(FAN_MODULE)
    battery_loaded = module_loaded(BATTERY_MODULE)
    # Stop the sleep hook first so it cannot fire while the main service transitions.
    if unit_active(SLEEP_UNIT):
        log("stopping fan sleep hook")
        systemctl("stop", SLEEP_UNIT, timeout=40.0)
    if unit_active(FAN_UNIT):
        log("draining active fan/battery hardware transactions")
        # Explicit boost disable if active; service is the sole qualified path.
        if fan_loaded:
            st = read_status(FAN_STATUS)
            if is_true(st.get("boost_active")):
                res = service_send({"cmd": "fan-boost-set", "enabled": False})
                if not res.get("ok"):
                    raise MaintainerError(f"Fan Boost could not be disabled before removal: {res.get('error')}")
        # Restore firmware automatic while retaining the user's boot target.
        res = service_send({"cmd": "restore-for-maintenance"})
        if not res.get("ok"):
            err = res.get("error") or res.get("last_code") or "unknown"
            # A service process can remain in its in-memory fault_mode after a
            # boot verification refusal even when the kernel has since been
            # freshly verified automatic (for example by the kernel PM path
            # after suspend/resume). In that case the service refuses the
            # no-op restore, but sysfs proves hardware is already safe
            # automatic with no custom/fault/boost/ref. Continue the safe
            # service stop and module unload only in that verified safe state;
            # any custom, fault, boost or held-ref state still fails closed.
            try:
                st_now = read_status(FAN_STATUS)
            except MaintainerError:
                st_now = {}
            if fan_status_safe(st_now):
                log(
                    "lifecycle service refused restore "
                    f"({err}), but kernel status is already verified Firmware Automatic; "
                    "continuing safe service stop and module unload"
                )
            else:
                raise MaintainerError(
                    "custom fan control could not be restored to Firmware Automatic: " + err
                )
        # Restore battery to High Capacity/default and release any module reference.
        if battery_loaded:
            bst = read_status(BATTERY_STATUS)
            if not battery_status_safe(bst):
                res = service_send({"cmd": "battery-restore-default"})
                if not res.get("ok"):
                    raise MaintainerError(
                        "battery charging profile could not be restored to default: "
                        f"{res.get('error') or 'unknown'}"
                    )
        log("stopping lifecycle service (its SIGTERM handler restores automatic control)")
        systemctl("stop", FAN_UNIT, timeout=40.0)
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and unit_active(FAN_UNIT):
            time.sleep(0.2)
        if unit_active(FAN_UNIT):
            raise MaintainerError(f"{FAN_UNIT} is still active; refusing to unload modules")
    # Verify hardware is safely automatic before unloading either module.
    if fan_loaded:
        if not FAN_STATUS.is_file():
            raise MaintainerError("fan status disappeared before module unload")
        st = read_status(FAN_STATUS)
        if not fan_status_safe(st):
            raise MaintainerError(
                "fan hardware is not in verified Firmware Automatic state; refusing to unload module "
                f"(state={st.get('state')}, boost_active={st.get('boost_active')}, "
                f"session_active={st.get('session_active')}, fault={st.get('fault_requires_review')})"
            )
    if battery_loaded:
        if not BATTERY_STATUS.is_file():
            raise MaintainerError("battery status disappeared before module unload")
        bst = read_status(BATTERY_STATUS)
        if not battery_status_safe(bst):
            raise MaintainerError(
                "battery module is not IDLE (safe default); refusing to unload "
                f"(mode={bst.get('mode')}, module_ref_held={bst.get('module_ref_held')}, "
                f"desired_bits={bst.get('desired_bits')})"
            )
    # Plain non-forced rmmod only; forced module removal is never used. Fail closed on EBUSY.
    for name in (BATTERY_MODULE, FAN_MODULE):
        if not module_loaded(name):
            continue
        log(f"unloading {name} (non-forced)")
        try:
            run_checked(["rmmod", name], timeout=30.0, what=f"rmmod {name}")
        except MaintainerError as exc:
            raise MaintainerError(
                f"{exc}; module remains loaded and package removal/upgrade is refused"
            ) from exc
        if module_loaded(name):
            raise MaintainerError(f"{name} is still loaded after rmmod; refusing to continue")
    # Ensure no stale module file from an old manual deployment survives in
    # the package's resolution path; never delete foreign modules.
    log("kernel modules unloaded safely")


def pid_alive(pid: int, proc_root: Path | None = None) -> bool:
    """True for an existing non-zombie process."""
    root = proc_root or Path("/proc")
    stat_path = root / str(pid) / "stat"
    try:
        text = stat_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    try:
        tail = text.rsplit(")", 1)[1].strip()
        state = tail.split()[0]
    except (IndexError, ValueError):
        return True
    return state != "Z"


def lcc_gui_pids(proc_root: Path | None = None) -> list[int]:
    """Exact executable match for the installed LCC GUI, including a running
    process whose old binary was replaced by dpkg (exe suffix ' (deleted)')."""
    root = proc_root or Path("/proc")
    expected = str(LCC_GUI_EXECUTABLE)
    pids: list[int] = []
    try:
        entries = list(root.iterdir())
    except OSError:
        return []
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        if pid == os.getpid():
            continue
        try:
            exe = os.readlink(entry / "exe")
        except OSError:
            continue
        if exe.endswith(" (deleted)"):
            exe = exe[: -len(" (deleted)")]
        if exe == expected:
            pids.append(pid)
    return sorted(pids)


def terminate_lcc_gui_processes(timeout: float = 8.0) -> None:
    """Gracefully stop running installed LCC GUI instances before upgrade/remove.

    Uses SIGTERM only (handled by the new GUI's graceful shutdown path or
    default termination for legacy binaries); no forced kill and no broad
    process-name matching. Fails closed if an instance cannot be stopped.
    """
    targets = lcc_gui_pids()
    if not targets:
        return
    log(f"stopping running Linux Control Center GUI process(es) gracefully: {targets}")
    for pid in targets:
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            continue
        except OSError as exc:
            raise MaintainerError(
                f"could not signal running LCC GUI process {pid}: {exc}"
            ) from exc
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        alive = [pid for pid in targets if pid_alive(pid)]
        if not alive:
            break
        time.sleep(0.1)
    remaining = lcc_gui_pids()
    if remaining:
        raise MaintainerError(
            "running Linux Control Center GUI process(es) did not exit safely after SIGTERM: "
            f"{remaining}; upgrade/removal aborted (no forced kill)"
        )


def terminate_lcc_helper_sessions() -> None:
    """End idle/active root helper sessions belonging to this installation."""
    targets: list[int] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        if pid == os.getpid():
            continue
        try:
            raw = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        parts = [p.decode("utf-8", "replace") for p in raw.split(b"\x00") if p]
        cmd = " ".join(parts)
        is_helper = (
            str(LIBDIR / "lcc-helper.py") in parts or str(LIBDIR / "lcc-helper.py") in cmd
        ) and ("--session" in parts or "--once" in parts or len(parts) <= 5)
        is_rgb_backend = any("/run/xmg-rgb-native/protected/rgb_native_privileged_backend.py" in p for p in parts)
        if is_helper or is_rgb_backend:
            targets.append(pid)
    if not targets:
        return
    log(f"ending {len(targets)} LCC helper/backend process(es)")
    for pid in targets:
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        except OSError as exc:
            raise MaintainerError(f"could not signal LCC helper process {pid}: {exc}") from exc
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline:
        alive = [p for p in targets if pid_alive(p)]
        if not alive:
            return
        time.sleep(0.1)
    alive = [p for p in targets if pid_alive(p)]
    if alive:
        raise MaintainerError(
            f"LCC helper processes did not exit safely after SIGTERM: {alive} "
            "(no forced kill; upgrade/removal aborted)"
        )


def rollback_managed_hibernate() -> None:
    if not HIBERNATE_RECORD.is_file() or HIBERNATE_RECORD.is_symlink():
        extras = []
        if Path("/swap.hibernate").exists():
            extras.append("/swap.hibernate")
        if Path("/etc/dracut.conf.d/99-xmg-hibernate.conf").exists():
            extras.append("/etc/dracut.conf.d/99-xmg-hibernate.conf")
        if extras:
            warn(
                "hibernate artifacts exist without an LCC-managed installation record; "
                "they are preserved untouched: " + ", ".join(extras)
            )
        else:
            log("no LCC-managed hibernate configuration detected; existing swap is untouched")
        return
    try:
        lib = str(LIBDIR)
        if lib not in sys.path:
            sys.path.insert(0, lib)
        import xmg_hibernate_setup  # type: ignore
    except Exception as exc:
        warn(f"LCC-managed hibernate configuration detected but rollback helper is unavailable: {exc!r}; preserved untouched")
        return
    try:
        rec = json.loads(HIBERNATE_RECORD.read_text(encoding="utf-8"))
        target = rec.get("target_path", "/swap.hibernate")
        token = f"ROLLBACK XMG HIBERNATE SWAP {target}"
        res = xmg_hibernate_setup.rollback_setup(confirm=token)
    except Exception as exc:
        warn(f"managed hibernate rollback could not run ({exc!r}); configuration and active swap were not touched")
        return
    if res.get("ok"):
        log("removed LCC-managed hibernate setup safely (existing /swap.img untouched)")
    else:
        warn(
            "LCC-managed hibernate setup was preserved because safe rollback was refused: "
            f"{res.get('reason') or res.get('error') or 'unknown'} "
            "(active swap, pending hibernate state and foreign resume config are never deleted)"
        )


def disable_and_remove_dkms() -> None:
    kver = os.uname().release
    if shutil.which("dkms") is not None:
        for ver in dkms_versions():
            remove_previous_dkms_version(ver)
    else:
        for name in (FAN_MODULE, BATTERY_MODULE):
            for base in (Path(f"/lib/modules/{kver}/updates/dkms"), Path(f"/usr/lib/modules/{kver}/updates/dkms")):
                p = base / f"{name}.ko"
                if p.is_file() or p.is_symlink():
                    p.unlink()
        run(["depmod", "-a", kver], timeout=60.0)
    run(["depmod", "-a", kver], timeout=60.0)


def prerm(action: str) -> None:
    if os.geteuid() != 0:
        raise MaintainerError("prerm must run as root")
    if action in ("failed-upgrade", "abort-upgrade"):
        return
    if action not in ("remove", "upgrade", "deconfigure"):
        return
    log(f"preparing package {action}: ending hardware control safely")
    drain_hardware_and_modules()
    terminate_lcc_helper_sessions()
    terminate_lcc_gui_processes()
    if action == "remove":
        rollback_managed_hibernate()
        for unit in (SLEEP_UNIT, FAN_UNIT, RGB_UNIT):
            systemctl("disable", unit, check=False, timeout=30.0)
        disable_and_remove_dkms()
        log("services disabled, DKMS modules removed; user profiles/configs preserved")
    else:
        # Remove the old DKMS registration while its /usr/src tree still
        # exists (before dpkg unpacks the new upstream version). This prevents
        # stale `broken` registrations when the source directory path changes.
        for ver in dkms_versions():
            log(f"removing previous DKMS registration before upgrade {PACKAGE_NAME}/{ver}")
            remove_previous_dkms_version(ver)
        log("upgrade preparation complete; services remain enabled for the new package")


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        sys.stderr.write("usage: lcc-maintain.py <postinst-configure|prerm> [action]\n")
        return 2
    try:
        if argv[1] == "postinst-configure":
            postinst_configure()
        elif argv[1] == "prerm":
            if len(argv) < 3:
                raise MaintainerError("prerm action missing")
            prerm(argv[2])
        else:
            raise MaintainerError(f"unknown command: {argv[1]}")
    except MaintainerError as exc:
        print(f"linux-control-center-xmg: ERROR: {exc}", file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
