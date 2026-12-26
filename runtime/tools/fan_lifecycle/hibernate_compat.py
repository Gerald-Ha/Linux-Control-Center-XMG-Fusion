#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Phase 39G — Read-only hibernation compatibility probe and setup planning.

This module never writes sysfs/proc/EFI/swap/config and never triggers
hibernate/suspend/reboot. It is usable by the productive fan service (root),
the optional privileged setup helper and the future Rust/GPUI Control Center.

Classification states (stable schema for UI):
  available
  technically_possible_not_configured
  insufficient_swap
  missing_resume_configuration
  system_blocked
  unknown_or_unsupported

Safety model:
- Existing hibernate images/internal resume state are treated as immutable:
  setup/removal helpers must refuse while EFI HibernateLocation, non-zero
  /sys/power/resume, or resume= cmdline configuration is present.
- The optional setup helper never runs automatically and never overwrites an
  existing target/config. Existing /swap.img is preserved.
- All creation of swap files requires explicit user consent and root helper.
"""
from __future__ import annotations
from dataclasses import dataclass
import datetime
import errno
import glob
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable

SCHEMA_PROBE = "xmg-hibernate-readonly-probe-v1"
SCHEMA_CAPABILITY = "xmg-hibernate-capability-v1"
SCHEMA_PLAN = "xmg-hibernate-setup-plan-v1"
SCHEMA_UI = "xmg-hibernate-ui-state-v1"

# Fixed systemd EFI vendor GUID, independent of machine identity.
HIBERNATE_LOCATION_GUID = "8cf2644b-4b0b-428f-9387-6d876050dc67"
HIBERNATE_LOCATION_GLOB = f"/sys/firmware/efi/efivars/HibernateLocation-{HIBERNATE_LOCATION_GUID}"
DEFAULT_HIBERNATE_SWAP_PATH = "/swap.hibernate"
DEFAULT_HIBERNATE_SWAP_SIZE_BYTES = 48 * 1024 ** 3
GIB = 1024 ** 3
# Smallest technically valid managed swap size (whole GiB); independent of
# machine RAM/disk. The recommendation and upper bound are dynamic.
MIN_HIBERNATE_SWAP_SIZE_BYTES = 1 * GIB
SWAP_HEADROOM_RATIO = 0.98  # matches systemd 259 hibernate-util.c threshold
RECOMMENDED_RAM_FRACTION = 0.40
SWAP_FS_RESERVE_BYTES = 16 * 1024 ** 3
FSTAB_OPTIONS = "sw"
DRACUT_CONF = "/etc/dracut.conf.d/99-xmg-hibernate.conf"
DRACUT_MODULE_LINE = 'force_add_dracutmodules+=" resume "'
def recommended_hibernate_swap_size_bytes(mem_total_bytes: int, image_size_bytes: int) -> int:
    """Dynamic recommendation in whole GiB.

    Retains the existing traceable inputs: the larger of the kernel's
    /sys/power/image_size and 40% of physical RAM, rounded up to whole GiB.
    The former fixed 48 GiB floor is only a fallback when both inputs are
    unknown, so 8..128 GiB machines receive proportional recommendations.
    """
    fraction = int(math.ceil(max(0, mem_total_bytes) * RECOMMENDED_RAM_FRACTION))
    base = max(max(0, image_size_bytes), fraction)
    if base <= 0:
        base = DEFAULT_HIBERNATE_SWAP_SIZE_BYTES
    gib = int(math.ceil(base / GIB))
    return max(MIN_HIBERNATE_SWAP_SIZE_BYTES, gib * GIB)


def physical_ram_cap_bytes(mem_total_bytes: int) -> int:
    """100% of OS-detected physical RAM, rounded up to whole GiB."""
    total = max(0, int(mem_total_bytes))
    if total <= 0:
        return 0
    return int(math.ceil(total / GIB)) * GIB


def setup_size_limits(mem_total_bytes: int, free_bytes: int,
                      recommended_raw: int) -> tuple[int, int, int, int]:
    """Dynamic (minimum, maximum, recommended_clamped, recommended_raw) in bytes.

    Maximum = min(ceil(physical RAM), free SSD space - 16 GiB OS reserve),
    both in whole GiB. The RAM cap prevents absurd sizes on large disks.
    If even 1 GiB cannot fit, maximum=0 and setup is blocked.
    """
    free = max(0, int(free_bytes))
    disk_maximum = max(0, (free - SWAP_FS_RESERVE_BYTES) // GIB) * GIB
    ram_cap = physical_ram_cap_bytes(mem_total_bytes)
    maximum = min(ram_cap, disk_maximum)
    minimum = MIN_HIBERNATE_SWAP_SIZE_BYTES
    if maximum >= minimum:
        recommended = max(minimum, min(int(recommended_raw), maximum))
    else:
        recommended = int(recommended_raw)
    return minimum, maximum, recommended, int(recommended_raw)


STATUS_CODES = (
    "available",
    "technically_possible_not_configured",
    "insufficient_swap",
    "missing_resume_configuration",
    "system_blocked",
    "unknown_or_unsupported",
)
_INITRAMFS_CACHE: dict[tuple[Any, ...], dict[str, Any]] = {}


def _cached_initramfs(path: str, runner: Callable[..., Any] | None = None) -> dict[str, Any]:
    if runner is not None:
        return _probe_initramfs(path, runner=runner)
    try:
        st = os.stat(path)
        key = (path, st.st_mtime_ns, st.st_size)
    except OSError:
        key = (path, -1, -1)
    cached = _INITRAMFS_CACHE.get(key)
    if cached is not None:
        return dict(cached)
    res = _probe_initramfs(path, runner=None)
    _INITRAMFS_CACHE.clear()
    _INITRAMFS_CACHE[key] = dict(res)
    return res


def utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def _read_text(path: str, default: str = "") -> str:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except Exception:
        return default


def _parse_meminfo(text: str) -> dict[str, int]:
    out: dict[str, int] = {}
    for line in text.splitlines():
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        parts = v.strip().split()
        if parts and parts[0].isdigit():
            out[k.strip()] = int(parts[0])
    return out


def _parse_swaps(text: str) -> list[dict[str, Any]]:
    swaps: list[dict[str, Any]] = []
    for line in text.splitlines()[1:]:
        parts = line.split()
        if len(parts) < 5:
            continue
        path, typ, size_s, used_s, pri_s = parts[:5]
        try:
            size_kib = int(size_s)
            used_kib = int(used_s)
            priority = int(pri_s)
        except ValueError:
            continue
        entry: dict[str, Any] = {
            "path": path,
            "type": typ,
            "size_kib": size_kib,
            "used_kib": used_kib,
            "priority": priority,
            "is_swapfile": typ == "file",
            "size_bytes": size_kib * 1024,
            "available_kib": max(0, size_kib - used_kib),
        }
        if typ == "file":
            try:
                st = os.stat(path)
                entry["backing_dev_major"] = os.major(st.st_dev)
                entry["backing_dev_minor"] = os.minor(st.st_dev)
                entry["backing_devno"] = f"{os.major(st.st_dev)}:{os.minor(st.st_dev)}"
            except OSError as exc:
                entry["stat_error"] = str(exc)
        swaps.append(entry)
    return swaps


def _parse_resume_devno(raw: str) -> tuple[int, int] | None:
    m = re.match(r"^\s*(\d+):(\d+)\s*$", raw or "")
    if not m:
        return None
    return int(m.group(1)), int(m.group(2))


def _parse_cmdline(text: str) -> dict[str, Any]:
    tokens = text.split()
    resume = None
    resume_offset = None
    noresume = False
    for tok in tokens:
        if tok == "noresume":
            noresume = True
        elif tok.startswith("resume="):
            resume = tok.split("=", 1)[1]
        elif tok.startswith("resume_offset="):
            try:
                resume_offset = int(tok.split("=", 1)[1], 10)
            except ValueError:
                resume_offset = -1
    return {"tokens": tokens, "resume": resume, "resume_offset": resume_offset, "noresume": noresume}


def _parse_sleep_conf_texts(main_text: str, dir_files: list[list[tuple[str, str | None]]]) -> tuple[bool | None, str | None]:
    """Pure sleep.conf precedence parser.
    dir_files: lowest -> highest precedence directories; each contains
    (filename, text) sorted by filename. text None means /dev/null mask.
    Same filename in higher precedence replaces lower; masks hide lower files.
    Different filenames are applied in sorted filename order after main."""
    masked: set[str] = set()
    chosen: dict[str, tuple[str, str]] = {}
    for files in dir_files:
        for name, text in files:
            if text is None:
                chosen.pop(name, None); masked.add(name); continue
            if name in masked:
                continue
            chosen[name] = (name, text)
    value: bool | None = None
    source: str | None = None
    entries: list[tuple[str, str]] = [("main", main_text)] if main_text else []
    entries += [chosen[k] for k in sorted(chosen)]
    for label, text in entries:
        section = None
        for line in text.splitlines():
            st = line.strip()
            if st.startswith("[") and st.endswith("]"):
                section = st[1:-1].strip(); continue
            if section != "Sleep" or "=" not in st or st.startswith(("#", ";")):
                continue
            k, v = st.split("=", 1)
            if k.strip().lower() == "allowhibernation":
                vv = v.strip().lower()
                if vv in ("yes", "true", "1", "on"):
                    value, source = True, label
                elif vv in ("no", "false", "0", "off"):
                    value, source = False, label
    return value, source


def _parse_sleep_allow_hibernation() -> tuple[bool | None, str | None]:
    """Read-only parse of systemd sleep.conf precedence (no ExecStart).
    Precedence low -> high: /usr/lib, /usr/local/lib, /run, /etc drop-in dirs;
    same-name drop-ins override lower precedence; /dev/null symlink masks a name."""
    main_path = Path("/etc/systemd/sleep.conf")
    main_text = ""
    try:
        if main_path.exists():
            main_text = main_path.read_text(encoding="utf-8", errors="replace")
    except Exception:
        main_text = ""
    dirs_low_to_high = ["/usr/lib/systemd/sleep.conf.d", "/usr/local/lib/systemd/sleep.conf.d",
                        "/run/systemd/sleep.conf.d", "/etc/systemd/sleep.conf.d"]
    dir_files: list[list[tuple[str, str | None]]] = []
    for d in dirs_low_to_high:
        entries: list[tuple[str, str | None]] = []
        p = Path(d)
        try:
            files = sorted(p.glob("*.conf")) if p.is_dir() else []
        except Exception:
            files = []
        for f in files:
            try:
                if f.is_symlink() and os.readlink(f) == "/dev/null":
                    entries.append((f.name, None))
                else:
                    entries.append((f.name, f.read_text(encoding="utf-8", errors="replace")))
            except Exception:
                continue
        dir_files.append(entries)
    return _parse_sleep_conf_texts(main_text, dir_files)

def _probe_initramfs(path: str, runner: Callable[..., Any] | None = None) -> dict[str, Any]:
    """Inspect initramfs with lsinitramfs (read-only). Returns None fields if unknown."""
    out: dict[str, Any] = {
        "path": path, "exists": Path(path).exists(), "probe_error": None,
        "resume_generator_present": None,
        "hibernate_resume_binary_present": None,
        "hibernate_resume_service_present": None,
        "resume_config_entry_present": False,
        "generator_and_binary_ready": False,
    }
    if not out["exists"]:
        out["probe_error"] = "initramfs_not_found"
        return out
    binary = shutil.which("lsinitramfs") or "/usr/bin/lsinitramfs"
    if not Path(binary).exists():
        out["probe_error"] = "lsinitramfs_unavailable"
        return out
    try:
        if runner is None:
            r = subprocess.run([binary, path], capture_output=True, text=True, timeout=20)
        else:
            r = runner([binary, path])
        if getattr(r, "returncode", 1) != 0:
            out["probe_error"] = f"lsinitramfs_rc_{getattr(r, 'returncode', -1)}"
            return out
        lines = (getattr(r, "stdout", "") or "").splitlines()
        norm = {ln.strip().lstrip("./") for ln in lines}
        gen = any("systemd-hibernate-resume-generator" in ln for ln in norm)
        binp = any(ln.endswith("systemd-hibernate-resume") or ln.endswith("/systemd-hibernate-resume") for ln in norm)
        svc = any("systemd-hibernate-resume.service" in ln for ln in norm)
        resume_conf = any(re.search(r"cmdline\.d/.*resume", ln) for ln in norm)
        out.update({"resume_generator_present": gen, "hibernate_resume_binary_present": binp,
                    "hibernate_resume_service_present": svc,
                    "resume_config_entry_present": resume_conf,
                    "generator_and_binary_ready": bool(gen and binp and svc)})
    except Exception as exc:
        out["probe_error"] = repr(exc)
    return out


def _probe_logind_can_hibernate(runner: Callable[..., Any] | None = None) -> str | None:
    busctl = shutil.which("busctl") or "/usr/bin/busctl"
    if not Path(busctl).exists():
        return None
    argv = [busctl, "call", "org.freedesktop.login1", "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager", "CanHibernate"]
    try:
        r = runner(argv) if runner else subprocess.run(argv, capture_output=True, text=True, timeout=4)
        if getattr(r, "returncode", 1) != 0:
            return None
        m = re.search(r'\"(yes|no|na|challenge)\"', getattr(r, "stdout", "") or "")
        return m.group(1) if m else None
    except Exception:
        return None


def _detect_encrypted_root() -> bool:
    try:
        source = None
        for line in Path("/proc/mounts").read_text().splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[1] == "/":
                source = parts[0]
                break
        root_dm = bool(source and (source.startswith("/dev/mapper/") or source.startswith("/dev/dm-")))
        if not root_dm:
            return False
        for uuid_path in glob.glob("/sys/block/dm-*/dm/uuid"):
            try:
                val = Path(uuid_path).read_text().strip()
            except Exception:
                continue
            if val.startswith("CRYPT-LUKS"):
                return True
    except Exception:
        pass
    return False


def _systemd_info(runner: Callable[..., Any] | None = None) -> dict[str, Any]:
    version = None
    systemctl = shutil.which("systemctl") or "/usr/bin/systemctl"
    try:
        argv = [systemctl, "--version"]
        r = runner(argv) if runner else subprocess.run(argv, capture_output=True, text=True, timeout=4)
        if getattr(r, "returncode", 1) == 0:
            first = (getattr(r, "stdout", "") or "").splitlines()[0] if getattr(r, "stdout", "") else ""
            version = first.strip()
    except Exception:
        pass
    return {
        "version": version,
        "hibernate_resume_binary": Path("/usr/lib/systemd/systemd-hibernate-resume").is_file(),
        "hibernate_resume_generator": Path("/usr/lib/systemd/system-generators/systemd-hibernate-resume-generator").is_file(),
        "hibernate_resume_service": Path("/usr/lib/systemd/system/systemd-hibernate-resume.service").is_file(),
        "sleep_allow_hibernation": _parse_sleep_allow_hibernation()[0],
        "sleep_allow_hibernation_source": _parse_sleep_allow_hibernation()[1],
    }


def _select_swap_for_hibernation(swaps: list[dict[str, Any]], resume_devno: tuple[int, int] | None) -> tuple[dict[str, Any] | None, str]:
    """Select the swap used for hibernation classification.

    The dedicated managed /swap.hibernate is preferred when active so a lower
    automatic negative priority (desired for normal memory pressure) does not
    make classification look at the smaller regular swap instead. Existing
    regular swaps and their priorities are never modified.
    """
    usable = [
        s for s in swaps
        if s.get("type") in ("file", "partition")
        and not str(s.get("path", "")).startswith("/dev/zram")
    ]
    key = lambda s: (
        s.get("path") == DEFAULT_HIBERNATE_SWAP_PATH,
        s.get("priority", -10**9),
        s.get("available_kib", 0),
    )
    if resume_devno and resume_devno != (0, 0):
        matches = [
            s for s in usable
            if s.get("backing_devno") == f"{resume_devno[0]}:{resume_devno[1]}"
        ]
        if matches:
            return max(matches, key=key), (
                "matched_sys_power_resume_dedicated_then_priority_then_most_free"
            )
        return None, "resume_device_not_active_swap"
    if usable:
        return max(usable, key=key), "dedicated_hibernate_swap_then_priority_then_most_free"
    return None, "none"


def _boot_time_epoch() -> float | None:
    """Read the kernel boot timestamp from /proc/stat (read-only)."""
    try:
        for line in Path("/proc/stat").read_text(encoding="utf-8").splitlines():
            if line.startswith("btime "):
                return float(line.split()[1])
    except Exception:
        pass
    return None


def collect_readonly_probe(*, initramfs_path: str | None = None,
                           runner: Callable[..., Any] | None = None,
                           include_logind: bool = False) -> dict[str, Any]:
    """Collect read-only hibernation facts. Performs no writes and no sleep actions."""
    uname = os.uname()
    sys_state = _read_text("/sys/power/state").strip()
    sys_disk = _read_text("/sys/power/disk").strip()
    try:
        image_size = int(_read_text("/sys/power/image_size", "0").strip() or "0")
    except ValueError:
        image_size = 0
    sys_resume = _read_text("/sys/power/resume").strip()
    try:
        sys_resume_offset = int(_read_text("/sys/power/resume_offset", "0").strip() or "0")
    except ValueError:
        sys_resume_offset = 0
    cmdline_text = _read_text("/proc/cmdline").strip()
    cmdline = _parse_cmdline(cmdline_text)
    meminfo = _parse_meminfo(_read_text("/proc/meminfo"))
    swaps = _parse_swaps(_read_text("/proc/swaps"))
    lock_text = _read_text("/sys/kernel/security/lockdown").strip()
    lockdown_mode = "none"
    m = re.search(r"\[([^\]]+)\]", lock_text)
    if m:
        lockdown_mode = m.group(1)
    efi_dir = Path("/sys/firmware/efi").exists()
    efivarfs_rw = False
    for line in _read_text("/proc/mounts").splitlines():
        p = line.split()
        if len(p) >= 4 and p[1] == "/sys/firmware/efi/efivars":
            efivarfs_rw = "rw" in p[3].split(",")
            break
    hibernate_location_present = False
    for p in glob.glob(HIBERNATE_LOCATION_GLOB):
        if os.path.exists(p):
            hibernate_location_present = True
            break
    if initramfs_path is None:
        release_path = f"/boot/initrd.img-{uname.release}"
        initramfs_path = release_path if Path(release_path).exists() else "/boot/initrd.img"
    initramfs = _cached_initramfs(initramfs_path, runner=runner)
    initramfs = dict(initramfs)
    boot_time_epoch = _boot_time_epoch()
    initramfs_mtime = None
    initramfs_size = None
    try:
        st = os.stat(initramfs_path)
        initramfs_mtime = st.st_mtime
        initramfs_size = st.st_size
    except OSError:
        pass
    initramfs.update({
        "mtime_epoch": initramfs_mtime,
        "size_bytes": initramfs_size,
        "boot_time_epoch": boot_time_epoch,
        "generated_after_boot": bool(
            initramfs.get("exists") and boot_time_epoch is not None
            and initramfs_mtime is not None and initramfs_mtime > boot_time_epoch + 1.0
        ),
    })
    systemd = _systemd_info(runner=runner)
    # Select swap for hibernation analysis: explicit /sys/power/resume match
    # if present, otherwise prefer active dedicated /swap.hibernate (even when
    # its automatic negative priority is lower than regular system swap).
    resume_devno = _parse_resume_devno(sys_resume)
    selected, selection_reason = _select_swap_for_hibernation(swaps, resume_devno)
    mem_total_bytes = meminfo.get("MemTotal", 0) * 1024
    active_anon_kib = meminfo.get("Active(anon)", 0)
    active_anon_bytes = active_anon_kib * 1024
    min_recommended = max(image_size, int(math.ceil(mem_total_bytes * RECOMMENDED_RAM_FRACTION)))
    if min_recommended <= 0:
        min_recommended = DEFAULT_HIBERNATE_SWAP_SIZE_BYTES
    recommended_raw = recommended_hibernate_swap_size_bytes(mem_total_bytes, image_size)
    # /swap.hibernate is created at the filesystem root; query the target
    # parent explicitly so the displayed free space matches apply_setup().
    target_parent = os.path.dirname(DEFAULT_HIBERNATE_SWAP_PATH) or "/"
    try:
        stv = os.statvfs(target_parent)
        free_bytes = stv.f_bavail * stv.f_frsize
    except Exception:
        free_bytes = 0
    ram_cap_bytes = physical_ram_cap_bytes(mem_total_bytes)
    disk_max_bytes = max(0, (free_bytes - SWAP_FS_RESERVE_BYTES) // GIB) * GIB
    min_allowed, max_allowed, recommended_size, _ = setup_size_limits(
        mem_total_bytes, free_bytes, recommended_raw
    )
    selected_available_bytes = selected.get("available_kib", 0) * 1024 if selected else 0
    systemd_space_ok = bool(selected and selected_available_bytes > 0 and
                            active_anon_kib <= selected.get("available_kib", 0) * SWAP_HEADROOM_RATIO)
    # Headroom: advisory when the selected swap is the dedicated managed
    # /swap.hibernate file (user-selected size may intentionally be smaller
    # than the recommendation); for existing system swap it still guides setup.
    headroom_ok = bool(selected and selected.get("size_bytes", 0) >= min_recommended)
    hibernate_location_present = bool(glob.glob(HIBERNATE_LOCATION_GLOB))
    # /sys/power/resume is set by systemd-sleep before every hibernate and stays
    # visible after resume in the restored kernel state; it is runtime resume
    # configuration, NOT proof of a pending hibernate image. Only the EFI
    # HibernateLocation variable marks a staged/stale hibernate boot state.
    sys_power_resume_configured = bool(resume_devno and resume_devno != (0, 0))
    pending_state = bool(hibernate_location_present)
    logind_can = _probe_logind_can_hibernate(runner=runner) if include_logind else None
    target_swap_path_exists = Path(DEFAULT_HIBERNATE_SWAP_PATH).exists() or any(
        s.get("path") == DEFAULT_HIBERNATE_SWAP_PATH for s in swaps)
    probe: dict[str, Any] = {
        "schema": SCHEMA_PROBE,
        "collected_utc": utc(),
        "uname_release": uname.release,
        "sys_power": {
            "state": sys_state,
            "disk": sys_disk,
            "image_size_bytes": image_size,
            "resume": sys_resume,
            "resume_offset": sys_resume_offset,
        },
        "kernel": {
            "hibernation_supported": ("disk" in sys_state.split()) and bool(sys_disk),
            "state_tokens": sys_state.split(),
            "disk_tokens": sys_disk.replace("[", " ").replace("]", " ").split(),
        },
        "efi": {
            "efi_boot": efi_dir,
            "efivarfs_rw": efivarfs_rw,
            "hibernate_location_present": hibernate_location_present,
            "hibernate_location_glob": HIBERNATE_LOCATION_GLOB,
        },
        "lockdown": {"raw": lock_text, "mode": lockdown_mode},
        "cmdline": {
            "raw": cmdline_text,
            "resume": cmdline["resume"],
            "resume_offset": cmdline["resume_offset"],
            "noresume": cmdline["noresume"],
        },
        "systemd": systemd,
        "initramfs": initramfs,
        "memory": {
            "mem_total_kib": meminfo.get("MemTotal", 0),
            "active_anon_kib": active_anon_kib,
            "mem_total_bytes": mem_total_bytes,
            "active_anon_bytes": active_anon_bytes,
        },
        "swaps": swaps,
        "selected_swap": selected,
        "swap_selection_reason": selection_reason,
        "swap_space": {
            "systemd_active_anon_ok": systemd_space_ok,
            "headroom_ok": headroom_ok,
            "min_recommended_bytes": min_recommended,
            "recommended_size_bytes": recommended_size,
            "recommended_unclamped_size_bytes": recommended_raw,
            "minimum_size_bytes": min_allowed,
            "maximum_size_bytes": max_allowed,
            "ram_cap_bytes": ram_cap_bytes,
            "disk_maximum_size_bytes": disk_max_bytes,
            "selected_available_bytes": selected_available_bytes,
        },
        "disk": {
            "root_target": "/",
            "free_bytes": free_bytes,
            "encrypted_root_detected": _detect_encrypted_root(),
            "required_space_bytes": recommended_size,
            "minimum_space_bytes": min_allowed,
            "maximum_space_bytes": max_allowed,
        },
        "pending_image_or_resume_state": pending_state,
        "sys_power_resume_configured": sys_power_resume_configured,
        "sys_power_resume_configured_devno": (f"{resume_devno[0]}:{resume_devno[1]}" if sys_power_resume_configured else None),
        "target_swap_path_exists": target_swap_path_exists,
        "logind_can_hibernate": logind_can,
        "probe_errors": [],
    }
    return probe


def classify_hibernate_compatibility(probe: dict[str, Any]) -> dict[str, Any]:
    """Pure deterministic classification of a read-only probe result."""
    issues: list[str] = []
    details: list[str] = []
    kernel_ok = bool(probe.get("kernel", {}).get("hibernation_supported"))
    if not kernel_ok:
        issues.append("kernel_hibernation_not_supported")
    if "disk" not in probe.get("kernel", {}).get("state_tokens", []):
        issues.append("sys_power_state_without_disk")
    sleep_allow = probe.get("systemd", {}).get("sleep_allow_hibernation")
    if sleep_allow is False:
        issues.append("systemd_sleep_hibernation_disabled")
    if probe.get("cmdline", {}).get("noresume"):
        issues.append("kernel_cmdline_noresume")
    lockdown_mode = probe.get("lockdown", {}).get("mode", "none")
    if lockdown_mode in ("integrity", "confidentiality"):
        issues.append(f"kernel_lockdown_{lockdown_mode}_blocks_hibernation")
    # Systemd/EFI resume mechanism readiness
    systemd_info = probe.get("systemd", {})
    efi = probe.get("efi", {})
    initramfs = probe.get("initramfs", {})
    binaries_ok = bool(systemd_info.get("hibernate_resume_binary") and
                       systemd_info.get("hibernate_resume_generator") and
                       systemd_info.get("hibernate_resume_service"))
    if not binaries_ok:
        issues.append("systemd_hibernate_resume_tools_missing")
    initrd_ready = bool(initramfs.get("generator_and_binary_ready"))
    if initramfs.get("probe_error"):
        issues.append(f"initramfs_resume_probe_failed:{initramfs.get('probe_error')}")
    if not initrd_ready:
        issues.append("initramfs_missing_hibernate_resume")
    cmdline_resume = probe.get("cmdline", {}).get("resume")
    sys_resume = probe.get("sys_power", {}).get("resume", "0:0")
    sys_resume_devno = _parse_resume_devno(sys_resume)
    runtime_resume_configured = bool(sys_resume_devno and sys_resume_devno != (0, 0))
    resume_configured = bool(cmdline_resume or runtime_resume_configured)
    explicit_boot_resume_config = bool(cmdline_resume)
    efi_mechanism_ready = bool(efi.get("efi_boot") and efi.get("efivarfs_rw") and binaries_ok and initrd_ready)
    if not efi.get("efi_boot") and not resume_configured:
        issues.append("not_efi_boot_and_no_resume_cmdline")
    if efi.get("efi_boot") and not efi.get("efivarfs_rw"):
        issues.append("efivarfs_not_writable")
    offset_missing = False
    if explicit_boot_resume_config:
        # explicit kernel cmdline resume path must have matching active swap and offset for swapfile
        selected = probe.get("selected_swap")
        if not selected:
            issues.append("resume_device_not_active_swap")
        if selected and selected.get("is_swapfile"):
            ro = probe.get("cmdline", {}).get("resume_offset")
            if ro is None:
                ro = probe.get("sys_power", {}).get("resume_offset", 0)
            if not ro or ro <= 0:
                offset_missing = True
                issues.append("missing_resume_offset_for_swapfile")
        resume_path_ready = bool(selected and initrd_ready and binaries_ok and not offset_missing)
    elif resume_configured:
        # Runtime /sys/power/resume set by systemd-sleep before hibernate or by
        # a previous resume: validate matching active swap, but the installed
        # EFI HibernateLocation + initramfs mechanism is also ready for future
        # hibernate cycles.
        selected = probe.get("selected_swap")
        if not selected:
            issues.append("resume_device_not_active_swap")
        if selected and selected.get("is_swapfile"):
            ro = probe.get("sys_power", {}).get("resume_offset", 0)
            if not ro or ro <= 0:
                offset_missing = True
                issues.append("missing_resume_offset_for_swapfile")
        resume_path_ready = bool((efi_mechanism_ready and selected and not offset_missing) or
                                 (selected and initrd_ready and binaries_ok and not offset_missing))
    else:
        resume_path_ready = efi_mechanism_ready
    if not resume_path_ready:
        issues.append("missing_resume_configuration")
    # swap checks
    selected = probe.get("selected_swap")
    swap_space = probe.get("swap_space", {})
    dedicated_selected = bool(selected and selected.get("path") == DEFAULT_HIBERNATE_SWAP_PATH)
    recommended_for_warning = int(swap_space.get("recommended_size_bytes") or 0)
    swap_below_recommended = bool(selected and recommended_for_warning > 0 and
                                  selected.get("size_bytes", 0) < recommended_for_warning)
    if not selected:
        issues.append("no_suitable_active_swap")
    else:
        if not swap_space.get("systemd_active_anon_ok") and not dedicated_selected:
            issues.append("insufficient_swap_for_active_anonymous_memory")
        if not swap_space.get("headroom_ok"):
            if dedicated_selected:
                details.append(
                    f"selected dedicated swap {selected.get('path')} size {selected.get('size_bytes')} "
                    f"below recommended {recommended_for_warning}; hibernate may fail under high memory usage"
                )
            else:
                issues.append("swap_below_recommended_hibernation_headroom")
                details.append(f"selected swap {selected.get('path')} size {selected.get('size_bytes')} < recommended min {swap_space.get('min_recommended_bytes')}")
    # Pending existing image/resume state is not a usability blocker for resume, but a safety warning.
    if probe.get("pending_image_or_resume_state"):
        details.append("pending_hibernate_image_or_resume_state_present_must_not_modify_swap")
    # Root block: kernel unsupported, sleep disabled, lockdown, noresume
    hard_block = any(i.startswith(("kernel_hibernation_not_supported", "sys_power_state_without_disk",
                                   "systemd_sleep_hibernation_disabled", "kernel_cmdline_noresume",
                                   "kernel_lockdown_")) for i in issues)
    unknown = not probe or probe.get("schema") != SCHEMA_PROBE or any(
        i.startswith("initramfs_resume_probe_failed") for i in issues)
    desktop_setup_capable = bool(efi.get("efi_boot") and efi.get("efivarfs_rw") and binaries_ok)
    disk = probe.get("disk", {})
    free_disk_bytes = int(disk.get("free_bytes", 0) or 0)
    min_setup_size = int(swap_space.get("minimum_size_bytes") or MIN_HIBERNATE_SWAP_SIZE_BYTES)
    max_setup_size = swap_space.get("maximum_size_bytes")
    if max_setup_size is None:
        mem_total_bytes = int((probe.get("memory") or {}).get("mem_total_bytes") or 0)
        ram_cap = physical_ram_cap_bytes(mem_total_bytes)
        disk_max = max(0, (free_disk_bytes - SWAP_FS_RESERVE_BYTES) // GIB) * GIB
        max_setup_size = min(ram_cap, disk_max)
    max_setup_size = int(max_setup_size)
    disk_space_sufficient = bool(
        max_setup_size >= min_setup_size
        and free_disk_bytes >= min_setup_size + SWAP_FS_RESERVE_BYTES
    )
    setup_blockers: list[str] = []
    if hard_block:
        for issue in issues:
            if issue.startswith(("kernel_hibernation_not_supported", "sys_power_state_without_disk",
                                  "systemd_sleep_hibernation_disabled", "kernel_cmdline_noresume",
                                  "kernel_lockdown_")):
                setup_blockers.append(f"hard_block:{issue}")
        if not any(b.startswith("hard_block:") for b in setup_blockers):
            setup_blockers.append("hard_block:system_blocked")
    # Product safety requirement: never offer/apply hibernate swap setup on a
    # root where encryption was not detected (no unencrypted RAM snapshots).
    if not probe.get("disk", {}).get("encrypted_root_detected", False):
        setup_blockers.append("root_encryption_not_detected")
    if probe.get("pending_image_or_resume_state"):
        setup_blockers.append("hibernate_image_or_resume_state_present")
    if explicit_boot_resume_config:
        setup_blockers.append("existing_resume_configuration_present")
    if runtime_resume_configured and not (probe.get("pending_image_or_resume_state")):
        # Normal after systemd-sleep configured runtime resume; not a pending image.
        details.append("runtime_sys_power_resume_configured_normal_after_hibernate_configuration")
    if not desktop_setup_capable:
        setup_blockers.append("efi_hibernate_location_mechanism_not_available")
    if not disk_space_sufficient:
        setup_blockers.append("insufficient_disk_space_for_dedicated_swap_file")
    target_path = DEFAULT_HIBERNATE_SWAP_PATH
    target_exists_pure = bool(probe.get("target_swap_path_exists", False)) or any(
        s.get("path") == target_path for s in probe.get("swaps", []))
    if target_exists_pure:
        setup_blockers.append("target_swapfile_already_exists")
    if runtime_resume_configured and not (status_available_pre := (not hard_block and selected and swap_space.get("systemd_active_anon_ok") and swap_space.get("headroom_ok") and resume_path_ready and not unknown)):
        setup_blockers.append("runtime_sys_power_resume_configured_review_reboot_required")
    setup_possible = (not hard_block and desktop_setup_capable and disk_space_sufficient and
                      bool(probe.get("disk", {}).get("encrypted_root_detected", False)) and
                      not probe.get("pending_image_or_resume_state") and
                      not explicit_boot_resume_config and
                      not runtime_resume_configured and
                      "target_swapfile_already_exists" not in setup_blockers)
    # Primary status
    if unknown:
        status = "unknown_or_unsupported"
    elif hard_block:
        status = "system_blocked"
    elif not selected or (not dedicated_selected and (not swap_space.get("systemd_active_anon_ok") or not swap_space.get("headroom_ok"))):
        status = "insufficient_swap"
    elif not resume_path_ready:
        status = "missing_resume_configuration"
    else:
        status = "available"
    # A truly unconfigured system (no active swap and no resume) is "technically possible"
    if status == "insufficient_swap" and selected is None and setup_possible and not resume_configured:
        status = "technically_possible_not_configured"
    available = status == "available"
    restart_required = bool(initrd_ready and initramfs.get("generated_after_boot"))
    return {
        "schema": SCHEMA_CAPABILITY,
        "recorded_utc": utc(),
        "status_code": status,
        "available": available,
        "restart_required": restart_required,
        "restart_required_reason": ("initramfs_regenerated_after_boot" if restart_required else None),
        "logind_can_hibernate": probe.get("logind_can_hibernate"),
        "issues": sorted(set(issues)),
        "details": details,
        "setup_possible": bool(setup_possible and not available),
        "setup_needed": not available,
        "setup_blockers": sorted(set(setup_blockers)),
        "setup_requires_explicit_user_consent": True,
        "automatic_setup_during_install_forbidden": True,
        "pending_image_or_resume_state_present": bool(probe.get("pending_image_or_resume_state")),
        "kernel_hibernation_supported": kernel_ok,
        "systemd_hibernate_resume_tools_ok": binaries_ok,
        "efi_hibernate_location_mechanism_ready": efi_mechanism_ready,
        "initramfs_resume_ready": initrd_ready,
        "swap_selected": ({"path": selected.get("path"), "type": selected.get("type"),
                           "size_bytes": selected.get("size_bytes"),
                           "used_kib": selected.get("used_kib"),
                           "available_bytes": selected.get("available_kib", 0) * 1024,
                           "priority": selected.get("priority")} if selected else None),
        "swap_selection_reason": probe.get("swap_selection_reason"),
        "swap_systemd_active_anon_ok": bool(swap_space.get("systemd_active_anon_ok")),
        "swap_recommended_headroom_ok": bool(swap_space.get("headroom_ok")),
        "swap_selected_below_recommended": swap_below_recommended,
        "recommended_min_swap_bytes": swap_space.get("min_recommended_bytes"),
        "recommended_hibernate_swap_size_bytes": swap_space.get("recommended_size_bytes"),
        "minimum_swap_size_bytes": min_setup_size,
        "maximum_swap_size_bytes": max_setup_size,
        "existing_system_swap_bytes": sum(
            int(sw.get("size_bytes", 0) or 0)
            for sw in probe.get("swaps", [])
            if sw.get("path") != DEFAULT_HIBERNATE_SWAP_PATH
        ),
        "disk_free_bytes": disk.get("free_bytes"),
        "probe": probe,
    }


def build_setup_plan(probe: dict[str, Any], capability: dict[str, Any] | None = None,
                     *, target_path: str = DEFAULT_HIBERNATE_SWAP_PATH,
                     size_bytes: int | None = None) -> dict[str, Any] | None:
    """Read-only product setup preview. Never performs any change.

    The recommendation is advisory; any whole-GiB size between the dynamic
    minimum (1 GiB) and dynamic maximum (free disk minus the OS reserve) is
    accepted. Sizes below the recommendation are allowed with a warning.
    """
    if capability is None:
        capability = classify_hibernate_compatibility(probe)
    if capability.get("available"):
        return None
    swap_space = probe.get("swap_space") or {}
    recommended = int(swap_space.get("recommended_size_bytes") or DEFAULT_HIBERNATE_SWAP_SIZE_BYTES)
    disk = probe.get("disk", {})
    free_bytes = int(disk.get("free_bytes", 0) or 0)
    minimum = int(swap_space.get("minimum_size_bytes") or MIN_HIBERNATE_SWAP_SIZE_BYTES)
    maximum = swap_space.get("maximum_size_bytes")
    if maximum is None:
        mem_total_bytes = int((probe.get("memory") or {}).get("mem_total_bytes") or 0)
        ram_cap = physical_ram_cap_bytes(mem_total_bytes)
        disk_max = max(0, (free_bytes - SWAP_FS_RESERVE_BYTES) // GIB) * GIB
        maximum = min(ram_cap, disk_max)
    maximum = int(maximum)
    blockers: list[str] = list(capability.get("setup_blockers", []))
    warnings: list[str] = []
    requested = recommended if size_bytes is None else size_bytes
    size_valid = type(requested) is int and requested > 0
    chosen = int(requested) if size_valid else 0
    if not size_valid:
        blockers.append("invalid_size_bytes")
    else:
        if chosen % GIB != 0:
            blockers.append("requested_size_not_gib_multiple")
        if chosen < minimum:
            blockers.append("requested_size_below_minimum")
        if chosen > maximum:
            blockers.append("requested_size_above_maximum")
        if free_bytes < chosen + SWAP_FS_RESERVE_BYTES:
            blockers.append("insufficient_free_space_with_reserve")
    below_recommended = bool(size_valid and chosen < recommended)
    if below_recommended:
        warnings.append("selected_size_below_recommended")
    target_exists = (bool(probe.get("target_swap_path_exists", False)) if target_path == DEFAULT_HIBERNATE_SWAP_PATH else False) or any(s.get("path") == target_path for s in probe.get("swaps", []))
    if target_path != DEFAULT_HIBERNATE_SWAP_PATH:
        blockers.append("non_default_target_path_requires_explicit_review")
    if target_exists and "target_swapfile_already_exists" not in blockers:
        blockers.append("target_swapfile_already_exists")
    if probe.get("pending_image_or_resume_state"):
        blockers.extend(["do_not_modify_swap_while_hibernate_image_or_resume_state_present"])
    if not probe.get("disk", {}).get("encrypted_root_detected", False):
        blockers.append("root_encryption_not_detected")
    blockers = sorted(set(blockers))
    safe = bool(not blockers and capability.get("setup_possible", False))
    fstab_line = f"{target_path} none swap {FSTAB_OPTIONS} 0 0"
    return {
        "schema": SCHEMA_PLAN,
        "created_utc": utc(),
        "target_path": target_path,
        "requested_size_bytes": int(requested) if size_valid else None,
        "required_space_bytes": chosen,
        "required_space_gib": round(chosen / GIB, 2),
        "recommended_size_bytes": recommended,
        "recommended_size_gib": round(recommended / GIB, 2),
        "minimum_size_bytes": minimum,
        "maximum_size_bytes": maximum,
        "below_recommended": below_recommended,
        "warnings": warnings,
        "free_bytes_before": free_bytes,
        "expected_free_bytes_after": max(0, free_bytes - chosen),
        "fs_reserve_bytes": SWAP_FS_RESERVE_BYTES,
        "encrypted_storage_required": True,
        "encrypted_root_detected": bool(probe.get("disk", {}).get("encrypted_root_detected", False)),
        "existing_swap_preserved": True,
        "existing_hibernate_configuration_preserved": True,
        "planned_changes": [
            {"kind": "create_swapfile", "path": target_path, "size_bytes": chosen,
             "filesystem": "ext4 on LUKS2/LVM root (existing encrypted storage)",
             "mode": "0600 root:root", "overwrite_existing": False,
             "commands": [f"fallocate -l {chosen} {target_path}", f"mkswap {target_path}"]},
            {"kind": "fstab_append", "path": "/etc/fstab", "line": fstab_line,
             "priority": "automatic_negative_kernel_assigned", "existing_lines_preserved": True},
            {"kind": "dracut_config_create", "path": DRACUT_CONF,
             "content": DRACUT_MODULE_LINE, "overwrite_existing": False,
             "purpose": "include systemd-hibernate-resume-generator/binary/service in initramfs"},
            {"kind": "initramfs_regenerate", "command": f"update-initramfs -u -k {os.uname().release}",
             "backup_required": True, "bootloader_cmdline_change": False},
            {"kind": "activate_swap", "command": f"systemctl daemon-reload && systemctl start swap.hibernate.swap",
             "fallback_command": f"swapon {target_path}", "priority": "automatic_negative_kernel_assigned"},
        ],
        "boot_impact": "Initramfs wird neu erzeugt und enthält das resume-Modul; GRUB/Kernel-Cmdline, LUKS/LVM/Partitionen und Dateisystemlayout bleiben unverändert. Beim Hibernate schreibt systemd die EFI-Variable HibernateLocation und Resume-Konfiguration; beim Booten entsperrt das Initramfs LUKS/LVM und setzt den Resume fort.",
        "rollback": {
            "requires_safe_state_check": True,
            "refuse_if_hibernate_image_or_resume_state_present": True,
            "steps": [
                "Verify no EFI HibernateLocation variable and /sys/power/resume is 0:0 before rollback",
                f"swapoff {target_path} (only if active)",
                "Restore /etc/fstab from root-owned backup",
                f"Remove {DRACUT_CONF} only if it matches the owned marker",
                "Restore original initrd from root-owned backup",
                "systemctl daemon-reload; verify fstab/initrd hashes and that only previous swap remains active",
                f"Remove {target_path} only after confirming it is not active and no hibernate image/resume state exists",
            ],
        },
        "safe_to_apply": safe,
        "blockers": blockers,
        "requires_explicit_user_consent": True,
        "never_apply_automatically": True,
        "setup_must_not_destroy_existing_hibernate_image": True,
        "remove_own_artifacts_only_after_safe_check": True,
        "notes": [
            "No graphical/automatic activation is performed by this module.",
            "Existing /swap.img and existing working hibernate configurations are never overwritten.",
            "Hibernate settings/last profile stay in ordinary persistent config files; no custom fan config is stored in initramfs, EFI or hibernation partition.",
            "Profile restart after resume is deliberately decoupled: firmware automatic remains until fresh hardware verification and delayed service-side reapply.",
        ],
    }


def read_hibernate_capability(*, include_logind: bool = False,
                              runner: Callable[..., Any] | None = None) -> dict[str, Any]:
    """Fail-closed read-only capability summary for service/status consumers."""
    try:
        probe = collect_readonly_probe(runner=runner, include_logind=include_logind)
        cap = classify_hibernate_compatibility(probe)
        if not cap.get("available"):
            cap["setup_plan"] = build_setup_plan(probe, cap)
        # Keep status payload compact; full probe details are available via CLI --json.
        cap.pop("probe", None)
        return cap
    except Exception as exc:
        return {
            "schema": SCHEMA_CAPABILITY,
            "recorded_utc": utc(),
            "status_code": "unknown_or_unsupported",
            "available": False,
            "issues": ["hibernate_capability_probe_failed"],
            "details": [repr(exc)],
            "setup_possible": False,
            "setup_needed": True,
            "setup_blockers": ["probe_failed"],
            "setup_requires_explicit_user_consent": True,
            "automatic_setup_during_install_forbidden": True,
            "pending_image_or_resume_state_present": False,
            "probe_error": repr(exc),
        }


def project_hibernate_ui_state(status_or_capability: dict[str, Any]) -> dict[str, Any]:
    """Pure Rust/GPUI projection of hibernate capability/status. No I/O."""
    cap = status_or_capability
    if isinstance(status_or_capability, dict) and isinstance(status_or_capability.get("hibernate_capability"), dict):
        cap = status_or_capability["hibernate_capability"]
    if not isinstance(cap, dict) or cap.get("schema") != SCHEMA_CAPABILITY:
        return {
            "schema": SCHEMA_UI,
            "state_code": "unknown_or_unsupported",
            "available": False,
            "display_title": "Hibernate-Status unbekannt",
            "display_message": "Hibernate-Kompatibilität konnte nicht ermittelt werden.",
            "issues": ["unknown_or_unsupported"],
            "setup": None,
            "delayed_profile_restore": _delayed_policy_view(),
        }
    code = cap.get("status_code")
    if code not in STATUS_CODES:
        code = "unknown_or_unsupported"
    messages = {
        "available": ("Hibernate verfügbar", "Reguläres Hibernate ist auf diesem System verfügbar und eingerichtet."),
        "technically_possible_not_configured": ("Hibernate möglich, aber nicht eingerichtet", "Die Voraussetzungen sind technisch vorhanden; eine Einrichtung benötigt ausdrückliche Benutzerzustimmung."),
        "insufficient_swap": ("Unzureichender Swap-Speicher", "Der aktive Hibernate-Swapbereich ist für sicheres Hibernate nicht ausreichend oder nicht ausreichend dimensioniert."),
        "missing_resume_configuration": ("Resume-Konfiguration fehlt", "Hibernate-Image/Resume ist im Initramfs oder System nicht vollständig eingerichtet."),
        "system_blocked": ("Systemseitig blockiert", "Kernel-, Sicherheits- oder Systemkonfiguration blockiert Hibernate."),
        "unknown_or_unsupported": ("Hibernate nicht unterstützt oder unbekannt", "Der Systemzustand konnte nicht belastbar klassifiziert werden."),
    }
    title, msg = messages[code]
    setup_view = None
    probe = cap.get("probe") if isinstance(cap.get("probe"), dict) else None
    plan = cap.get("setup_plan") if isinstance(cap.get("setup_plan"), dict) else None
    if plan is None and probe is not None and not cap.get("available"):
        try:
            plan = build_setup_plan(probe, cap)
        except Exception:
            plan = None
    if plan:
        setup_view = {
            "offered": bool(cap.get("setup_needed")),
            "requires_user_consent": True,
            "never_automatic": True,
            "safe_to_apply": bool(plan.get("safe_to_apply")),
            "blockers": plan.get("blockers", []),
            "required_space_bytes": plan.get("required_space_bytes"),
            "required_space_gib": plan.get("required_space_gib"),
            "target_path": plan.get("target_path"),
            "planned_changes": plan.get("planned_changes", []),
            "boot_impact": plan.get("boot_impact"),
            "rollback": plan.get("rollback"),
            "existing_swap_preserved": True,
            "existing_hibernate_configuration_preserved": True,
            "must_not_destroy_hibernate_image": True,
            "remove_artifacts_only_after_safe_check": True,
        }
    return {
        "schema": SCHEMA_UI,
        "state_code": code,
        "available": bool(cap.get("available")),
        "display_title": title,
        "display_message": msg,
        "issues": list(cap.get("issues", [])),
        "swap": cap.get("swap_selected"),
        "swap_systemd_ok": cap.get("swap_systemd_active_anon_ok"),
        "swap_recommended_headroom_ok": cap.get("swap_recommended_headroom_ok"),
        "recommended_min_swap_bytes": cap.get("recommended_min_swap_bytes"),
        "recommended_hibernate_swap_size_bytes": cap.get("recommended_hibernate_swap_size_bytes"),
        "pending_image_or_resume_state_present": bool(cap.get("pending_image_or_resume_state_present")),
        "setup": setup_view,
        "delayed_profile_restore": _delayed_policy_view(),
    }


def _delayed_policy_view() -> dict[str, Any]:
    return {
        "firmware_automatic_until_profile_restored": True,
        "os_hibernate_resume_separate_from_fan_profile_restore": True,
        "fresh_hardware_verification_required_before_custom_activation": True,
        "new_session_and_lease_required": True,
        "no_custom_activation_in_initramfs_or_early_kernel_or_pm_notifier": True,
        "settings_in_ordinary_persistent_files": True,
        "no_reapply_when_setting_disabled_or_firmware_automatic_chosen": True,
        "no_automatic_double_activation": True,
        "prefer_event_driven_no_extra_background_process": True,
        "kernel_watchdog_and_thermal_safety_remain_active": True,
    }


def summarize_for_cli(probe: dict[str, Any], capability: dict[str, Any] | None = None) -> dict[str, Any]:
    cap = capability or classify_hibernate_compatibility(probe)
    return {
        "probe_summary": {
            "uname_release": probe.get("uname_release"),
            "kernel_hibernation_supported": probe.get("kernel", {}).get("hibernation_supported"),
            "sys_power_state": probe.get("sys_power", {}).get("state"),
            "sys_power_resume": probe.get("sys_power", {}).get("resume"),
            "sys_power_resume_configured": probe.get("sys_power_resume_configured"),
            "resume_offset": probe.get("sys_power", {}).get("resume_offset"),
            "efi_boot": probe.get("efi", {}).get("efi_boot"),
            "efivarfs_rw": probe.get("efi", {}).get("efivarfs_rw"),
            "lockdown": probe.get("lockdown", {}).get("mode"),
            "systemd_version": probe.get("systemd", {}).get("version"),
            "initramfs_resume_ready": cap.get("initramfs_resume_ready"),
            "selected_swap": cap.get("swap_selected"),
            "active_anon_kib": probe.get("memory", {}).get("active_anon_kib"),
            "image_size_bytes": probe.get("sys_power", {}).get("image_size_bytes"),
            "disk_free_bytes": probe.get("disk", {}).get("free_bytes"),
            "encrypted_root_detected": probe.get("disk", {}).get("encrypted_root_detected"),
            "pending_image_or_resume_state": probe.get("pending_image_or_resume_state"),
        },
        "capability": {k: v for k, v in cap.items() if k != "probe"},
    }


def main(argv: list[str] | None = None) -> int:
    import argparse
    ap = argparse.ArgumentParser(description="Read-only XMG hibernate compatibility probe")
    ap.add_argument("--json", action="store_true", help="full JSON probe + capability")
    ap.add_argument("--include-logind", action="store_true")
    a = ap.parse_args(argv)
    probe = collect_readonly_probe(include_logind=a.include_logind)
    cap = classify_hibernate_compatibility(probe)
    if a.json:
        print(json.dumps({"probe": probe, "capability": cap}, indent=2, sort_keys=True))
    else:
        print(json.dumps(summarize_for_cli(probe, cap), indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
