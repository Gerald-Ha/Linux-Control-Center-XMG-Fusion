# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Read-only HID sysfs enumeration helpers (no hidraw I/O)."""

from __future__ import annotations

import os
from pathlib import Path
from typing import Optional

from .ite_protocol import (
    ITE_USB_VID,
    LOCAL_TARGET_PID,
    is_reference_ite_id,
    parse_report_descriptor,
)
from .models import IteDeviceInfo


def _read_text(path: Path) -> Optional[str]:
    try:
        return path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None


def _read_bytes(path: Path) -> Optional[bytes]:
    try:
        return path.read_bytes()
    except OSError:
        return None


def _parse_hid_id(value: str) -> tuple[Optional[int], Optional[int], Optional[int]]:
    """Parse ``HID_ID=bus:vid:pid`` hex triplets."""
    parts = value.strip().split(":")
    if len(parts) != 3:
        return None, None, None
    try:
        return int(parts[0], 16), int(parts[1], 16), int(parts[2], 16)
    except ValueError:
        return None, None, None


def _parse_uevent(text: str) -> dict[str, str]:
    result: dict[str, str] = {}
    for line in text.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            result[k.strip()] = v.strip()
    return result


def _find_hidraw(device_dir: Path) -> Optional[str]:
    hidraw_dir = device_dir / "hidraw"
    if hidraw_dir.is_dir():
        try:
            entries = sorted(p.name for p in hidraw_dir.iterdir() if p.name.startswith("hidraw"))
            if entries:
                return entries[0]
        except OSError:
            pass
    return None


def scan_ite_devices(sysfs_root: Path = Path("/sys")) -> list[IteDeviceInfo]:
    """Enumerate HID devices that look like an ITE 8291 RGB keyboard.

    Detection uses only sysfs metadata and the report descriptor file.  No
    hidraw node is opened and no HID command is sent.
    """
    devices: list[IteDeviceInfo] = []
    hid_root = Path(sysfs_root) / "bus" / "hid" / "devices"
    if not hid_root.is_dir():
        return devices
    try:
        entries = sorted(hid_root.iterdir(), key=lambda p: p.name)
    except OSError:
        return devices

    for entry in entries:
        if not entry.is_dir():
            continue
        uevent = _read_text(entry / "uevent")
        if not uevent:
            continue
        props = _parse_uevent(uevent)
        bus, vid, pid = _parse_hid_id(props.get("HID_ID", ""))
        if vid != ITE_USB_VID or pid not in (LOCAL_TARGET_PID, 0x600A, 0x6004, 0xCE00):
            continue

        raw_desc = _read_bytes(entry / "report_descriptor")
        summary = None
        desc_hex = None
        if raw_desc:
            desc_hex = raw_desc.hex()
            try:
                summary = parse_report_descriptor(raw_desc)
            except Exception:
                summary = None

        notes: list[str] = []
        if pid == LOCAL_TARGET_PID:
            notes.append("USB ID 048d:600b matches the device present on the XMG FUSION E24")
        if is_reference_ite_id(vid, pid):
            notes.append("ID is listed by public TUXEDO/OpenRGB ITE 8291 driver tables (hint only, not a compatibility proof)")
        if summary is not None and summary.usage_page is not None:
            if summary.usage_page != 0xFF03:
                notes.append(f"unexpected usage page 0x{summary.usage_page:04x} (expected 0xFF03)")
        notes.append("Active feature-report commands (0x80/0x88/0x08/...) are disabled pending explicit approval")

        devices.append(IteDeviceInfo(
            hid_id=entry.name,
            name=props.get("HID_NAME", "ITE HID device"),
            hid_phys=props.get("HID_PHYS"),
            driver=props.get("DRIVER"),
            usb_vid=vid,
            usb_pid=pid,
            hidraw=_find_hidraw(entry),
            report_descriptor_hex=desc_hex,
            report_summary=summary,
            reference_driver_match=is_reference_ite_id(vid, pid),
            notes=notes,
        ))
    return devices
