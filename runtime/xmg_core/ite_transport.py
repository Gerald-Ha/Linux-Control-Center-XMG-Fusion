# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Reusable Linux hidraw transport for the experimentally verified ITE 8291
status query (T1, opcode 0x88) and guarded feature commands.

Linux hidraw userspace buffers always include a leading report-number byte:
for this unnumbered ITE device (048d:600b, descriptor: no Report IDs, 8-byte
feature payload, 64-byte input/output payloads), the feature payload is 8
bytes and the hidraw ioctl buffer is 9 bytes ``[0x00] + payload``.

T1 was approved and executed successfully on the physical XMG FUSION E24:
  - SET_FEATURE return length 9, GET_FEATURE return length 9
  - raw reply 008800010300080000 -> payload 8800010300080000
  - physical keyboard backlight was off; brightness field 0 consistent
  - complete field mapping remains partial/unverified

This module performs no I/O at import time.  Active functions open the hidraw
node only when explicitly called; the CLI keeps them disabled by default.
"""

from __future__ import annotations

import fcntl
import os
import stat
from pathlib import Path
from typing import Optional

from .hid_sysfs import scan_ite_devices
from .ite_protocol import (
    CMD_GET_EFFECT,
    EXPECTED_USAGE_PAGE,
    FEATURE_REPORT_LEN,
    HIDRAW_FEATURE_BUFFER_LEN,
    ITE_USB_VID,
    LOCAL_TARGET_PID,
    MAX_BRIGHTNESS,
    UNNUMBERED_REPORT_ID,
    decode_effect_state,
    decode_hidraw_feature_response,
    encode_get_effect,
    encode_hidraw_feature,
    encode_set_brightness,
)

GET_EFFECT_PAYLOAD = encode_get_effect()
# Linux hidraw userspace buffer: [report_id=0] + 8-byte feature payload.
GET_EFFECT_REQUEST = encode_hidraw_feature(GET_EFFECT_PAYLOAD)


def _ioc(dir_: int, type_: int, nr: int, size: int) -> int:
    return (dir_ << 30) | (size << 16) | (type_ << 8) | nr


# From linux/hidraw.h: both SFEATURE and GFEATURE use _IOWR('H', nr, len).
def HIDIOCSFEATURE(length: int) -> int:
    return _ioc(3, ord("H"), 0x06, length)


def HIDIOCGFEATURE(length: int) -> int:
    return _ioc(3, ord("H"), 0x07, length)


def preflight(dev_node: str, sysfs_root: Path = Path("/sys")) -> tuple[bool, list[str], dict]:
    """Validate local sysfs descriptor/layout without opening hidraw."""
    notes: list[str] = []
    ok = True
    try:
        node_stat = os.stat(dev_node)
    except OSError as exc:
        return False, [f"cannot stat {dev_node}: {exc}"], {}

    if not stat.S_ISCHR(node_stat.st_mode):
        ok = False
        notes.append(f"{dev_node} is not a character device")
    node_name = Path(dev_node).name

    devices = scan_ite_devices(Path(sysfs_root))
    match = next((d for d in devices if d.hidraw == node_name), None)
    if match is None:
        return False, notes + [f"no ITE 048d:600b sysfs device owns {node_name}"], {}

    if match.usb_vid != ITE_USB_VID or match.usb_pid != LOCAL_TARGET_PID:
        ok = False
        notes.append(
            f"unexpected USB ID {match.usb_vid}:{match.usb_pid}, expected "
            f"{ITE_USB_VID:04x}:{LOCAL_TARGET_PID:04x}"
        )

    summary = match.report_summary
    if summary is None:
        return False, notes + ["report descriptor could not be parsed"], {}

    if summary.usage_page != EXPECTED_USAGE_PAGE:
        ok = False
        notes.append(f"unexpected usage page 0x{summary.usage_page or 0:04x}")
    if summary.report_ids:
        ok = False
        notes.append(f"numbered reports present {summary.report_ids}; framing differs")
    if summary.feature_bytes != [FEATURE_REPORT_LEN]:
        ok = False
        notes.append(f"unexpected feature payload sizes {summary.feature_bytes}")
    if summary.input_bytes != [64] or summary.output_bytes != [64]:
        ok = False
        notes.append(
            f"unexpected input/output report sizes {summary.input_bytes}/{summary.output_bytes}"
        )

    info = {
        "hidraw": dev_node,
        "hid_id": match.hid_id,
        "name": match.name,
        "hid_phys": match.hid_phys,
        "usb_id": f"{match.usb_vid:04x}:{match.usb_pid:04x}",
        "usage_page": summary.usage_page,
        "report_ids": summary.report_ids,
        "input_bytes": summary.input_bytes,
        "output_bytes": summary.output_bytes,
        "feature_payload_bytes": summary.feature_bytes,
        "hidraw_buffer_bytes": HIDRAW_FEATURE_BUFFER_LEN,
        "payload_hex": GET_EFFECT_PAYLOAD.hex(),
        "userspace_buffer_hex": GET_EFFECT_REQUEST.hex(),
        "hidio_csfeature_9": hex(HIDIOCSFEATURE(HIDRAW_FEATURE_BUFFER_LEN)),
        "hidio_cgfeature_9": hex(HIDIOCGFEATURE(HIDRAW_FEATURE_BUFFER_LEN)),
    }
    return ok, notes, info


def _exchange_fd(fd: int, payload: bytes, read_response: bool):
    if len(payload) != FEATURE_REPORT_LEN:
        raise ValueError(f"feature payload must be {FEATURE_REPORT_LEN} bytes")
    request = bytearray(encode_hidraw_feature(payload))
    sret = fcntl.ioctl(fd, HIDIOCSFEATURE(HIDRAW_FEATURE_BUFFER_LEN), request)
    if not isinstance(sret, int) or sret != HIDRAW_FEATURE_BUFFER_LEN:
        raise OSError(
            f"HIDIOCSFEATURE returned length {sret!r}, expected {HIDRAW_FEATURE_BUFFER_LEN}"
        )
    if not read_response:
        return None, None, sret, None
    response = bytearray([UNNUMBERED_REPORT_ID] + [0] * FEATURE_REPORT_LEN)
    gret = fcntl.ioctl(fd, HIDIOCGFEATURE(HIDRAW_FEATURE_BUFFER_LEN), response)
    if not isinstance(gret, int) or gret != HIDRAW_FEATURE_BUFFER_LEN:
        raise OSError(
            f"HIDIOCGFEATURE returned length {gret!r}, expected {HIDRAW_FEATURE_BUFFER_LEN}"
        )
    raw = bytes(response)
    resp_payload = decode_hidraw_feature_response(raw)
    return raw, resp_payload, sret, gret


def execute_feature(dev_node: str, payload: bytes, *, read_response: bool = True):
    """Open hidraw, send one 9-byte feature buffer, optionally read one 9-byte reply."""
    fd = os.open(dev_node, os.O_RDWR | os.O_CLOEXEC)
    try:
        return _exchange_fd(fd, payload, read_response)
    finally:
        os.close(fd)


def execute_get_effect(dev_node: str):
    """Verified T1 status query: one 0x88 feature request + one response."""
    return execute_feature(dev_node, GET_EFFECT_PAYLOAD, read_response=True)


def query_lighting_state(dev_node: str, sysfs_root: Path = Path("/sys"), *, do_preflight: bool = True) -> dict:
    """Run preflight + verified 0x88 status query and return raw + partial decode."""
    notes: list[str] = []
    info: dict = {}
    if do_preflight:
        ok, notes, info = preflight(dev_node, sysfs_root)
        if not ok:
            raise ValueError("preflight failed: " + "; ".join(notes))
    raw, payload, sret, gret = execute_get_effect(dev_node)
    decoded = decode_effect_state(payload)
    return {
        "preflight": info,
        "preflight_notes": notes,
        "raw_hidraw_buffer_hex": raw.hex(),
        "response_payload_hex": payload.hex(),
        "sfeature_return_len": sret,
        "gfeature_return_len": gret,
        "decoded": decoded,
    }


def set_brightness_payload(brightness: int) -> bytes:
    """Return the 8-byte 0x09 set-brightness feature payload."""
    return encode_set_brightness(brightness)


def send_brightness(dev_node: str, brightness: int, sysfs_root: Path = Path("/sys"), *, do_preflight: bool = True) -> dict:
    """Send one 0x09 brightness SET feature payload (no GET, no save flag)."""
    if not 0 <= int(brightness) <= MAX_BRIGHTNESS:
        raise ValueError(f"brightness must be 0..{MAX_BRIGHTNESS}")
    notes: list[str] = []
    info: dict = {}
    if do_preflight:
        ok, notes, info = preflight(dev_node, sysfs_root)
        if not ok:
            raise ValueError("preflight failed: " + "; ".join(notes))
    payload = set_brightness_payload(int(brightness))
    buffer_hex = encode_hidraw_feature(payload).hex()
    _, _, sret, _ = execute_feature(dev_node, payload, read_response=False)
    return {
        "preflight": info,
        "preflight_notes": notes,
        "payload_hex": payload.hex(),
        "userspace_buffer_hex": buffer_hex,
        "sfeature_return_len": sret,
    }
