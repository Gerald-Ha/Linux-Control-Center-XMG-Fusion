# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Privileged hardware helper boundary for Turbo control (offline-testable).

This is the only module that maps to the exact verified sysfs file. In
production it must run in a root-owned, installed helper/service; the
unprivileged ControlCenterService receives only a typed client exposing
status()/set_enabled(bool), never a backend/controller or raw write method.
No automatic write occurs on import or startup. Path access rejects symlinks
and non-regular files; only the exact no_turbo file is writable.
"""
from __future__ import annotations

import os
from pathlib import Path
import re
import stat
from typing import Any

NO_TURBO_REL = Path("sys/devices/system/cpu/intel_pstate/no_turbo")
PSTATE_DIR_REL = Path("sys/devices/system/cpu/intel_pstate")
PLATFORM_PROFILE_REL = Path("sys/firmware/acpi/platform_profile")
# Canonical real directory (sys/class/dmi/id is a kernel symlink to this path).
DMI_DIR_REL = Path("sys/devices/virtual/dmi/id")
DMI_FINGERPRINT_FIELDS = ("product_name", "product_sku", "board_vendor",
                          "board_name", "bios_version", "bios_date",
                          "ec_firmware_release", "sys_vendor")
_CPU_ROOT_REL = Path("sys/devices/system/cpu")
_CPUFREQ_TARGET_RE = re.compile(r"^\.\./cpufreq/policy[0-9]+$")


def _safe_path(root: Path, rel: Path) -> Path:
    """Reject symlink components and non-directory parents under root."""
    root = Path(root)
    try:
        rst = os.lstat(root)
    except OSError as exc:
        raise OSError(f"backend root unavailable: {exc}") from exc
    if stat.S_ISLNK(rst.st_mode) or not stat.S_ISDIR(rst.st_mode):
        raise OSError("backend root unsafe (symlink/non-directory)")
    cur = root
    parts = rel.parts
    for i, part in enumerate(parts):
        cur = cur / part
        try:
            st = os.lstat(cur)
        except FileNotFoundError:
            return cur
        except OSError as exc:
            raise OSError(f"unsafe path component: {exc}") from exc
        if stat.S_ISLNK(st.st_mode):
            raise OSError("unsafe symlink path component")
        if i < len(parts) - 1 and not stat.S_ISDIR(st.st_mode):
            raise OSError("unsafe non-directory path component")
    return cur


def _read_text_safe(path: Path) -> str:
    fd = os.open(str(path), os.O_RDONLY | os.O_NOFOLLOW)
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise OSError("not a regular file")
        with os.fdopen(fd, "r") as f:
            fd = -1
            return f.read()
    finally:
        if fd >= 0:
            os.close(fd)


class FilesystemTurboBackend:
    def __init__(self, root: str | Path = "/") -> None:
        self._root = Path(root)

    def _p(self, rel: Path) -> Path:
        return _safe_path(self._root, rel)

    def read_no_turbo(self) -> str:
        return _read_text_safe(self._p(NO_TURBO_REL)).strip()

    def write_no_turbo(self, value: str) -> None:
        if value not in ("0", "1"):
            raise ValueError("invalid no_turbo value")
        path = self._p(NO_TURBO_REL)
        try:
            st = os.lstat(path)
        except OSError as exc:
            raise OSError("no_turbo path unavailable") from exc
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            raise OSError("no_turbo path unsafe")
        fd = os.open(str(path), os.O_WRONLY | os.O_NOFOLLOW)
        try:
            os.write(fd, (value + "\n").encode())
        finally:
            os.close(fd)

    def read_intel_pstate_status(self) -> str | None:
        try:
            return _read_text_safe(self._p(PSTATE_DIR_REL / "status")).strip()
        except FileNotFoundError:
            return None

    def read_hardware_fingerprint(self) -> dict[str, Any]:
        """Read-only exact DMI/BIOS fingerprint; missing/unsafe fails closed."""
        values: dict[str, str] = {}
        try:
            dmi = self._p(DMI_DIR_REL)
            for field in DMI_FINGERPRINT_FIELDS:
                values[field] = _read_text_safe(dmi / field).strip()
        except OSError as exc:
            return {"available": False, "values": values,
                    "error": type(exc).__name__}
        return {"available": True, "values": values, "error": None}

    def _cpufreq_policy_dir(self, cpu_name: str) -> Path:
        """Resolve verified kernel cpufreq layout without following arbitrary symlinks.

        Modern sysfs exposes cpuN/cpufreq as a relative symlink to
        ../cpufreq/policyN. Only that exact expected pattern is accepted;
        the resolved canonical directory and all parents must be real
        non-symlink directories under the backend root.
        """
        rel_cpu = _CPU_ROOT_REL / cpu_name
        link_path = self._root / rel_cpu / "cpufreq"
        st = os.lstat(link_path)
        if stat.S_ISLNK(st.st_mode):
            target = os.readlink(link_path)
            if not _CPUFREQ_TARGET_RE.match(target):
                raise OSError("unsupported cpufreq symlink target")
            rel = Path(os.path.normpath(str(rel_cpu / target)))
            expected_parent = _CPU_ROOT_REL / "cpufreq"
            if rel.parent != expected_parent or not rel.name.startswith("policy"):
                raise OSError("cpufreq symlink escaped canonical policy directory")
            return _safe_path(self._root, rel)
        if stat.S_ISDIR(st.st_mode):
            return _safe_path(self._root, rel_cpu / "cpufreq")
        raise OSError("cpufreq path not directory")

    def snapshot_cpu_settings(self) -> dict[str, Any]:
        """Capture unrelated CPU settings; missing/unreadable recorded explicitly."""
        out: dict[str, Any] = {}
        def record_path(key: str, path: Path, *, unchecked: bool = False) -> None:
            try:
                p = path if unchecked else self._p(path)
                val = _read_text_safe(p).strip()
                out[key] = {"value": val, "error": None}
            except FileNotFoundError:
                out[key] = {"value": None, "error": "missing"}
            except OSError as exc:
                out[key] = {"value": None, "error": f"{type(exc).__name__}"}
        for name in ("max_perf_pct", "min_perf_pct", "hwp_dynamic_boost", "status"):
            record_path(f"intel_pstate.{name}", PSTATE_DIR_REL / name)
        try:
            cpu_root = self._p(_CPU_ROOT_REL)
        except OSError:
            cpu_root = None
        try:
            cpus = (sorted(cpu_root.glob("cpu[0-9]*"),
                           key=lambda p: int(p.name[3:]))
                    if cpu_root is not None else [])
        except OSError:
            cpus = []
        cpu_fields = ((Path("scaling_governor"), "governor"),
                      (Path("energy_performance_preference"), "epp"),
                      (Path("scaling_max_freq"), "scaling_max_freq"),
                      (Path("scaling_min_freq"), "scaling_min_freq"))
        for cpu_dir in cpus:
            try:
                cf_dir = self._cpufreq_policy_dir(cpu_dir.name)
                cf_error = None
            except FileNotFoundError:
                cf_dir = None
                cf_error = "missing"
            except OSError as exc:
                cf_dir = None
                cf_error = f"{type(exc).__name__}"
            for rel, key in cpu_fields:
                out_key = f"{cpu_dir.name}.{key}"
                if cf_dir is None:
                    out[out_key] = {"value": None, "error": cf_error}
                else:
                    record_path(out_key, cf_dir / rel, unchecked=True)
        record_path("platform_profile", PLATFORM_PROFILE_REL)
        return out


class PrivilegedTurboHelper:
    """Privileged transaction endpoint; no arbitrary path/method access."""
    METHODS = frozenset(("status", "set_enabled"))

    def __init__(self, backend: FilesystemTurboBackend, controller) -> None:
        self._backend = backend
        self._controller = controller

    def status(self) -> dict[str, Any]:
        return self._controller.observe()

    def set_enabled(self, enabled: bool) -> dict[str, Any]:
        if type(enabled) is not bool:
            raise ValueError("enabled must be bool")
        return self._controller.set_enabled(enabled)

    def dispatch(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        if method not in self.METHODS:
            raise ValueError(f"method not allowed: {method!r}")
        if params is None:
            params = {}
        if not isinstance(params, dict):
            raise ValueError("params must be an object")
        if method == "status":
            if params:
                raise ValueError("status takes no parameters")
            return self.status()
        if set(params) - {"enabled"}:
            raise ValueError("unexpected parameters")
        return self.set_enabled(params.get("enabled"))


class LocalPrivilegedTurboClient:
    """Typed client handed to unprivileged service (tests/local IPC stand-in).

    Exposes only status()/set_enabled(); no backend/controller/raw write
    methods. Production uses an authenticated IPC proxy with the same surface.
    """
    __slots__ = ("_status_fn", "_set_fn")

    def __init__(self, helper: PrivilegedTurboHelper) -> None:
        if not isinstance(helper, PrivilegedTurboHelper):
            raise TypeError("helper required")
        # Retain callable endpoints rather than a helper/backend/controller
        # attribute reachable by traversing client attributes.
        self._status_fn = helper.status
        self._set_fn = helper.set_enabled

    def status(self) -> dict[str, Any]:
        return self._status_fn()

    def set_enabled(self, enabled: bool) -> dict[str, Any]:
        if type(enabled) is not bool:
            raise ValueError("enabled must be bool")
        return self._set_fn(enabled)
