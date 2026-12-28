#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Privileged RGB hardware helper using a JSON-line protocol.

Runs from the root-owned bundle at /run/xmg-rgb-native/protected.
Started once via pkexec by the unprivileged GUI.

Only high-level commands validated by the native backend are accepted.
Raw HID frames, shell commands and caller-supplied device paths are
not supported.

The controller (048d:600b) is identified through sysfs and protected
by an exclusive cross-process lock.

No NVRAM or firmware writes, USB resets, driver detachment or EC access.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import sys

HERE = Path(__file__).resolve().parent
BUNDLE_DIR = Path("/run/xmg-rgb-native/protected")
BUNDLE_FILES = {
    "rgb_native_privileged_backend.py",
    "xmg_core/__init__.py",
    "xmg_core/models.py",
    "xmg_core/ite_protocol.py",
    "xmg_core/hid_sysfs.py",
    "xmg_core/ite_transport.py",
    "xmg_core/control_center/__init__.py",
    "xmg_core/control_center/rgb_reference.py",
    "xmg_core/control_center/rgb_native_protocol.py",
    "xmg_core/control_center/rgb_native_transport.py",
    "xmg_core/control_center/rgb_native_profiles.py",
    "xmg_core/control_center/rgb_native_backend.py",
    "xmg_core/control_center/rgb_native_service.py",
}


class BundleVerificationError(RuntimeError):
    pass


def _verify_bundle_checks() -> None:
    if os.geteuid() != 0:
        raise BundleVerificationError("privileged RGB helper must run as root")
    if not sys.flags.isolated:
        raise BundleVerificationError("privileged RGB helper requires /usr/bin/python3 -I")
    if HERE != BUNDLE_DIR:
        raise BundleVerificationError("privileged RGB helper must run from root-owned bundle path")
    sys.dont_write_bytecode = True
    st = os.lstat(HERE)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o700:
        raise BundleVerificationError("unsafe bundle directory")
    for sub in ("xmg_core", "xmg_core/control_center"):
        sst = os.lstat(HERE / sub)
        if stat.S_ISLNK(sst.st_mode) or not stat.S_ISDIR(sst.st_mode) or sst.st_uid != 0 or stat.S_IMODE(sst.st_mode) != 0o700:
            raise BundleVerificationError("unsafe bundle subdirectory")
    mp = HERE / "manifest.json"
    mst = os.lstat(mp)
    if stat.S_ISLNK(mst.st_mode) or not stat.S_ISREG(mst.st_mode) or mst.st_uid != 0 or stat.S_IMODE(mst.st_mode) != 0o600:
        raise BundleVerificationError("unsafe bundle manifest")
    manifest = json.loads(mp.read_text(encoding="utf-8"))
    files = manifest.get("files")
    if not isinstance(files, dict) or set(files) != BUNDLE_FILES:
        raise BundleVerificationError("bundle manifest file set mismatch")
    seen = set()
    for root, dirs, names in os.walk(HERE):
        for d in dirs:
            if d == "__pycache__":
                raise BundleVerificationError("unreviewed pycache present")
            dp = Path(root) / d
            dst = os.lstat(dp)
            if stat.S_ISLNK(dst.st_mode) or not stat.S_ISDIR(dst.st_mode) or dst.st_uid != 0 or stat.S_IMODE(dst.st_mode) != 0o700:
                raise BundleVerificationError("unsafe bundle dir")
        for name in names:
            fp = Path(root) / name
            rel = str(fp.relative_to(HERE))
            if rel == "manifest.json":
                continue
            if rel not in BUNDLE_FILES:
                raise BundleVerificationError(f"unreviewed bundle file: {rel}")
            fst = os.lstat(fp)
            if stat.S_ISLNK(fst.st_mode) or not stat.S_ISREG(fst.st_mode) or fst.st_uid != 0 or stat.S_IMODE(fst.st_mode) != 0o600:
                raise BundleVerificationError(f"unsafe bundle file: {rel}")
            if hashlib.sha256(fp.read_bytes()).hexdigest() != files[rel]:
                raise BundleVerificationError(f"bundle hash mismatch: {rel}")
            seen.add(rel)
    if seen != BUNDLE_FILES:
        raise BundleVerificationError("bundle incomplete")
    roots = {os.path.realpath(sys.prefix), os.path.realpath(sys.base_prefix)}
    bundle_real = os.path.realpath(BUNDLE_DIR)
    exact_here = str(HERE)
    for p in sys.path:
        if not p:
            raise BundleVerificationError("empty import path")
        rp = os.path.realpath(p)
        is_verified_bundle_entry = (p == exact_here and rp == bundle_real)
        if not is_verified_bundle_entry and not any(rp == r or rp.startswith(r + os.sep) for r in roots):
            raise BundleVerificationError(f"non-system import path: {rp}")
        probe = rp
        while not os.path.exists(probe):
            parent = os.path.dirname(probe)
            if parent == probe:
                raise BundleVerificationError("unreadable import ancestry")
            probe = parent
        pst = os.stat(probe)
        if pst.st_uid != 0 or (pst.st_mode & (stat.S_IWGRP | stat.S_IWOTH)):
            raise BundleVerificationError(f"unsafe import path: {probe}")
    sys.path[:] = [str(HERE)] + [p for p in sys.path if p and p != str(HERE)]
    os.chdir(str(HERE))


def _emit_error(code: str, detail: str) -> int:
    sys.stdout.write(json.dumps({"ok": False, "event": "error", "code": code,
                                 "detail": detail}) + "\n")
    sys.stdout.flush()
    return 2


def build_server_for_transport(transport, *, limits=None):
    """Importable helper used by offline tests; no root/hardware access here."""
    from xmg_core.control_center.rgb_native_backend import RgbNativeBackend
    from xmg_core.control_center.rgb_native_service import (
        NativeRgbLineProtocolServer, NativeRgbServiceLimits,
    )
    backend = RgbNativeBackend(transport)
    lim = limits or NativeRgbServiceLimits(
        max_session_seconds=1800.0, max_commands=100000, max_feature_frames=100000,
        max_output_packets=100000, max_errors=200)
    return NativeRgbLineProtocolServer(backend, limits=lim)


def observe_brightness(transport) -> int:
    from xmg_core.control_center.rgb_native_protocol import (
        BRIGHTNESS_LEVELS, CMD_OBSERVE, encode_observe,
    )
    response = transport.exchange_feature(encode_observe())
    if len(response) != 8 or response[0] != CMD_OBSERVE or response[4] not in BRIGHTNESS_LEVELS:
        raise ValueError("unrecognized ITE brightness reply")
    return response[4]


def main(argv: list[str] | None = None) -> int:
    try:
        _verify_bundle_checks()
    except Exception as exc:
        return _emit_error("runtime_verification_failed", f"{type(exc).__name__}: {exc}")
    parser = argparse.ArgumentParser(description="Privileged XMG native RGB JSON-line helper")
    parser.add_argument("--authorized-hardware-session", action="store_true",
                        help="explicit owner-authorized live RGB session flag")
    parser.add_argument("--observe-brightness", action="store_true",
                        help="read the current brightness with a single ITE status query")
    parser.add_argument("--timeout-s", type=float, default=2.0)
    args = parser.parse_args(argv)
    if not args.authorized_hardware_session:
        return _emit_error("authorization_required", "--authorized-hardware-session missing")
    try:
        from xmg_core.control_center.rgb_native_transport import LinuxHidrawNativeDevice
        device = LinuxHidrawNativeDevice(
            dev_node=None, sysfs_root=Path("/sys"),
            hardware_execution_authorized=True, timeout_s=args.timeout_s)
    except Exception as exc:
        return _emit_error("device_preflight_failed", f"{type(exc).__name__}: {exc}")
    try:
        with device:
            if args.observe_brightness:
                print(json.dumps({"ok": True, "brightness": observe_brightness(device)}))
                return 0
            server = build_server_for_transport(device)
            summary = server.serve(sys.stdin, sys.stdout)
        sys.stdout.write(json.dumps({"ok": True, "event": "session_ended",
                                     "summary": summary}, separators=(",", ":")) + "\n")
        sys.stdout.flush()
        return 0
    except Exception as exc:
        return _emit_error("session_failed", f"{type(exc).__name__}: {exc}")


if __name__ == "__main__":
    raise SystemExit(main())
