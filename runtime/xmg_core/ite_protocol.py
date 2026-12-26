# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Pure protocol codec for the ITE 8291 (048d:600b) RGB keyboard controller.

Everything here is side-effect free: no hidraw/USB I/O is performed.  The
layouts are reconstructed from:

* the on-device HID report descriptor (64-byte IN, 64-byte OUT, 8-byte
  feature report, usage page 0xFF03);
* method names/constants in the XMG Control Center GCUService.exe
  (``HID_Set_Effect_Type_08H`` etc., ``Translate_ITE_*`` IL);
* public open-source implementations for the same ITE 8291 controller
  (TUXEDO ``tuxedo-drivers`` ``ite_8291.c`` and ``v4n6/itectl``).

Compatibility with the XMG E24's exact firmware is *not* assumed for writes;
active commands require separate approval and hardware verification.
"""

from __future__ import annotations

from typing import Iterable, Optional, Sequence

from .models import HidReportSummary

# --- device identification -------------------------------------------------

ITE_USB_VID = 0x048D
ITE_KNOWN_PIDS = (0x600B, 0x600A, 0x6004, 0xCE00)
LOCAL_TARGET_PID = 0x600B

# HID report constants (from the local sysfs report descriptor).
EXPECTED_USAGE_PAGE = 0xFF03
UNNUMBERED_REPORT_ID = 0x00
FEATURE_REPORT_LEN = 8   # HID feature report payload length (descriptor: 8 bytes x 8 bits)
CONTROL_REPORT_LEN = FEATURE_REPORT_LEN  # legacy alias
DATA_REPORT_LEN = 64     # HID input/output report payload length (descriptor: 64 bytes)
ROW_PAYLOAD_LEN = 64     # output report payload: 1 zero pad + 21*3 planar colour bytes
HIDRAW_REPORT_ID_BYTES = 1
# Linux hidraw userspace buffers require a leading report-ID byte even for
# unnumbered reports (set to 0). ioctl len / read-write count include it.
HIDRAW_FEATURE_BUFFER_LEN = FEATURE_REPORT_LEN + HIDRAW_REPORT_ID_BYTES  # 9
HIDRAW_OUTPUT_BUFFER_LEN = DATA_REPORT_LEN + HIDRAW_REPORT_ID_BYTES      # 65
# Historical name: 65-byte row buffer including the leading report-ID byte.
ROW_DATA_LEN = HIDRAW_OUTPUT_BUFFER_LEN

# --- command opcodes (match GCUService method-name suffixes) ---------------

CMD_SET_EFFECT = 0x08
CMD_SET_BRIGHTNESS = 0x09
CMD_ANNOUNCE_CHUNKS = 0x12
CMD_SET_COLOR = 0x14
CMD_SET_ROW_INDEX = 0x16
CMD_SET_TIMEOUT = 0x1A
CMD_SET_ROW_INDEX_26 = 0x26
CMD_GET_FIRMWARE_VERSION = 0x80
CMD_GET_EFFECT = 0x88

# Set-params constants from the reference implementation.
POWER_OFF = 0x01
POWER_ON = 0x02
MODE_USER_PER_KEY = 0x33
SAVE_TO_NVRAM = 0x01
NO_SAVE = 0x00

# Wire-level effect codes from GCUService LightingModel.ITE_SPEC / HIDKeyboard.
ITE_EFFECTS: dict[str, int] = {
    "static": 1,
    "breathing": 2,
    "wave": 3,
    "reactive": 4,
    "rainbow": 5,
    "ripple": 6,
    "nomo": 8,
    "marquee": 9,
    "raindrop": 10,
    "stack": 12,
    "impact": 13,
    "aurora": 14,
    "neon": 15,
    "spark": 17,
    "flash": 18,
    "mix": 19,
    "gaming": 21,
    "ripple_o": 22,
    "alphabet": 23,
    "star_spark": 24,
    "star_hitting": 25,
    "thinking": 33,
    "music": 34,
    "battery_percent": 35,
    "user_mode": 51,
    "colorful_wave": 52,
    "unknown": 255,
}

# GCUService real-IL translators (LM_ITE_RGB / HIDKeyboard).
# UI level index 0..4 -> wire brightness (0..50), speed (0..10), direction.
UI_LIGHT_TO_WIRE = {0: 0, 1: 8, 2: 22, 3: 36, 4: 50}
UI_SPEED_TO_WIRE = {0: 10, 1: 7, 2: 5, 3: 3, 4: 1}
# Input 1..7 -> direction byte; GCUService IL switch fallthrough returns 1
# for any other input (including 0).  Direction value itself is unverified.
UI_DIRECTION_TO_WIRE = {1: 0, 2: 1, 3: 2, 4: 3, 5: 4, 6: 1, 7: 3}


def translate_direction(value: int) -> int:
    """GCUService Translate_ITE_DirectionValue behavior (fallback = 1)."""
    return UI_DIRECTION_TO_WIRE.get(value, 1)
MAX_BRIGHTNESS = 50
MAX_SPEED = 10
# T5a physically verified 0x09 brightness values (existing-colour brightness only).
VERIFIED_BRIGHTNESS_VALUES = (0, 8)
# Reconstructed UI brightness levels (UI index 0..4 -> wire values).
RECONSTRUCTED_BRIGHTNESS_VALUES = (0, 8, 22, 36, 50)
ROWS = 6
COLUMNS = 21


def _check_int(name: str, value: int, lo: int, hi: int) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise ValueError(f"{name} must be an integer")
    if not lo <= value <= hi:
        raise ValueError(f"{name} must be in [{lo}, {hi}], got {value}")
    return value


def __post_init_placeholder() -> None:  # pragma: no cover - documentation only
    pass


# --- Linux hidraw framing helpers ------------------------------------------

def encode_hidraw_feature(payload: bytes) -> bytes:
    """Wrap an 8-byte HID feature payload in a 9-byte Linux hidraw buffer.

    Per Documentation/hid/hidraw.rst and drivers/hid/hidraw.c, the first
    userspace buffer byte is the HID report number (0 for unnumbered reports)
    and the report data starts at byte 1. The buffer length passed to
    HIDIOCSFEATURE/HIDIOCGFEATURE must therefore be payload length + 1.
    """
    payload = bytes(payload)
    if len(payload) != FEATURE_REPORT_LEN:
        raise ValueError(
            f"feature payload must be {FEATURE_REPORT_LEN} bytes, got {len(payload)}"
        )
    return bytes([UNNUMBERED_REPORT_ID]) + payload


def decode_hidraw_feature_response(raw: bytes, report_id: int = UNNUMBERED_REPORT_ID) -> bytes:
    """Strip the leading hidraw report-ID byte from a 9-byte feature reply.

    ``hidraw_get_report`` + ``usbhid_get_raw_report`` return the report number
    in byte 0 (0 for unnumbered reports) followed by the 8-byte report payload
    in bytes 1..8.
    """
    raw = bytes(raw)
    if len(raw) != HIDRAW_FEATURE_BUFFER_LEN:
        raise ValueError(
            f"hidraw feature buffer must be {HIDRAW_FEATURE_BUFFER_LEN} bytes "
            f"(1 report-ID + {FEATURE_REPORT_LEN} payload), got {len(raw)}"
        )
    if raw[0] != report_id:
        raise ValueError(
            f"hidraw report-ID byte is 0x{raw[0]:02x}, expected 0x{report_id:02x}"
        )
    return raw[1:]


# --- report builders (8-byte feature payloads; wrap with encode_hidraw_feature for hidraw)

def encode_set_effect(
    effect: int,
    speed: int,
    brightness: int,
    *,
    power_on: bool = True,
    color_num: int = 0,
    behaviour: int = 0,
    save: bool = False,
) -> bytes:
    """Encode the reference ``Set params`` control report.

    ``08 [power] [effect] [speed] [brightness] [color_num] [behaviour] [save]``
    """
    _check_int("effect", effect, 0, 255)
    _check_int("speed", speed, 0, MAX_SPEED)
    _check_int("brightness", brightness, 0, MAX_BRIGHTNESS)
    _check_int("color_num", color_num, 0, 8)
    _check_int("behaviour", behaviour, 0, 255)
    return bytes([
        CMD_SET_EFFECT,
        POWER_ON if power_on else POWER_OFF,
        effect,
        speed,
        brightness,
        color_num,
        behaviour,
        SAVE_TO_NVRAM if save else NO_SAVE,
    ])


def encode_set_brightness(brightness: int) -> bytes:
    """``09 02 [brightness] 00 00 00 00 00``."""
    _check_int("brightness", brightness, 0, MAX_BRIGHTNESS)
    return bytes([CMD_SET_BRIGHTNESS, 0x02, brightness, 0, 0, 0, 0, 0])


def encode_set_color(color_num: int, red: int, green: int, blue: int) -> bytes:
    """``14 00 [color_num] [red] [green] [blue] 00 00`` (color_num 1..8)."""
    _check_int("color_num", color_num, 1, 8)
    for name, value in (("red", red), ("green", green), ("blue", blue)):
        _check_int(name, value, 0, 255)
    return bytes([CMD_SET_COLOR, 0x00, color_num, red, green, blue, 0, 0])


def encode_announce_chunks(num_chunks: int) -> bytes:
    """``12 00 00 [num_chunks] 00 00 00 00`` (reference uses 8 for per-key)."""
    _check_int("num_chunks", num_chunks, 1, 255)
    return bytes([CMD_ANNOUNCE_CHUNKS, 0x00, 0x00, num_chunks, 0, 0, 0, 0])


def encode_announce_row(row: int) -> bytes:
    """``16 00 [row] 00 00 00 00 00`` (row 0..5)."""
    _check_int("row", row, 0, ROWS - 1)
    return bytes([CMD_SET_ROW_INDEX, 0x00, row, 0, 0, 0, 0, 0])


def encode_get_effect() -> bytes:
    """``88`` request payload (8-byte HID feature payload; wrap for hidraw)."""
    return bytes([CMD_GET_EFFECT, 0, 0, 0, 0, 0, 0, 0])


def encode_get_firmware_version() -> bytes:
    """``80`` request; response layout is not documented by local evidence."""
    return bytes([CMD_GET_FIRMWARE_VERSION, 0, 0, 0, 0, 0, 0, 0])


def encode_set_welcome_timeout(on: bool) -> bytes:
    """``1A`` timeout pieces as used by the TUXEDO reference driver's zones path.

    Kept for documentation/tests; the exact meaning of bytes 2..4 has not been
    verified on XMG firmware.
    """
    if on:
        return bytes([CMD_SET_TIMEOUT, 0x00, 0x01, 0x04, 0x00, 0x00, 0x00, 0x01])
    return bytes([CMD_SET_TIMEOUT, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01])


# --- per-key row data ------------------------------------------------------

def encode_row_payload(colors: Iterable[tuple[int, int, int]]) -> bytes:
    """Encode the 64-byte HID output report payload for one row (mode 0x33).

    Layout: one zero byte, then 21 blue, 21 green and 21 red intensities
    (B/G/R planar order, columns 0..20). Fewer than 21 colours are
    zero-padded; more than 21 is an error. This 64-byte payload matches the
    descriptor's 64-byte output report; the two-zero-byte form in public
    references includes the leading output-report ID byte.
    """
    colour_list = list(colors)
    if len(colour_list) > COLUMNS:
        raise ValueError(f"at most {COLUMNS} colours per row, got {len(colour_list)}")
    blue: list[int] = []
    green: list[int] = []
    red: list[int] = []
    for item in colour_list:
        if len(item) != 3:
            raise ValueError("each colour must be an (r, g, b) tuple")
        r, g, b = item
        for name, value in (("red", r), ("green", g), ("blue", b)):
            _check_int(name, value, 0, 255)
        red.append(r)
        green.append(g)
        blue.append(b)
    padding = [0] * (COLUMNS - len(colour_list))
    out = [0x00] + blue + padding + green + padding + red + padding
    if len(out) != ROW_PAYLOAD_LEN:
        raise AssertionError(f"row payload length {len(out)} != {ROW_PAYLOAD_LEN}")
    return bytes(out)


def encode_row_report(colors: Iterable[tuple[int, int, int]]) -> bytes:
    """Encode a 65-byte Linux hidraw output buffer for one row.

    Byte 0 is the report-ID byte (0, unnumbered) required by hidraw write() /
    HIDIOCSOUTPUT; bytes 1..64 are the 64-byte HID output report payload from
    :func:`encode_row_payload`. On the wire usbhid strips byte 0 for unnumbered
    reports and sends the 64-byte payload on the interrupt OUT endpoint.
    """
    return bytes([UNNUMBERED_REPORT_ID]) + encode_row_payload(colors)


# --- response decoding -----------------------------------------------------

def decode_effect_state(response: bytes) -> dict:
    """Decode the 8-byte payload response to ``CMD_GET_EFFECT`` (0x88).

    T1 experimentally verified on the physical XMG FUSION E24 (2026-12-18):
    raw hidraw reply ``008800010300080000`` → 8-byte payload
    ``8800010300080000`` while the keyboard backlight was physically off.
    Payload byte 4 was ``0x00`` (consistent with brightness 0 / off), but
    payload byte 1 was ``0x00`` whereas public ITE references describe byte 1
    as power state with ``0x01`` = off. Therefore the complete field mapping
    is NOT validated: ``power_on`` is returned as ``None`` until further
    controlled tests establish byte 1 semantics; bytes beyond brightness and
    opcode echo are reported raw only.
    """
    if len(response) < FEATURE_REPORT_LEN:
        raise ValueError(f"expected at least {FEATURE_REPORT_LEN} bytes, got {len(response)}")
    payload = bytes(response[:FEATURE_REPORT_LEN])
    return {
        "power_on": None,
        "power_state_raw": payload[1],
        "brightness": payload[4],
        "brightness_raw": payload[4],
        "effect_raw": payload[2],
        "unknown_bytes_hex": payload[3:].hex(),
        "raw_hex": payload.hex(),
        "mapping_status": "partial: byte0 opcode echo, byte4 brightness consistent with observation; byte1/2/3/5-7 semantics unverified",
    }


def decode_firmware_version(response: bytes) -> dict:
    """Return raw bytes; the response format is not yet verified."""
    if len(response) < CONTROL_REPORT_LEN:
        raise ValueError(f"expected at least {CONTROL_REPORT_LEN} bytes, got {len(response)}")
    return {"raw_hex": bytes(response[:CONTROL_REPORT_LEN]).hex()}


# --- HID report descriptor parser ------------------------------------------

def _read_item_value(data: bytes, pos: int, size: int) -> int:
    value = 0
    for i in range(size):
        value |= data[pos + i] << (8 * i)
    return value


def parse_report_descriptor(data: bytes) -> HidReportSummary:
    """Parse the subset of HID items needed to summarise reports.

    Supports short items (global/local/main) and ignores long items.  This is
    sufficient for the ITE descriptor (and common vendor descriptors) without
    external libraries.
    """
    summary = HidReportSummary()
    pos = 0
    n = len(data)
    usage_page: Optional[int] = None
    report_size = 0
    report_count = 0
    report_id = 0
    local_usages: list[int] = []
    local_usage: Optional[int] = None

    while pos < n:
        prefix = data[pos]
        pos += 1
        if prefix == 0xFE:  # long item
            if pos + 2 > n:
                break
            long_size = data[pos]
            pos += 2 + long_size
            continue
        size_code = prefix & 0x03
        size = 4 if size_code == 3 else size_code
        item_type = (prefix >> 2) & 0x03
        tag = (prefix >> 4) & 0x0F
        if pos + size > n:
            break
        value = _read_item_value(data, pos, size)
        pos += size

        if item_type == 1:  # Global
            if tag == 0x0:  # Usage Page
                usage_page = value
            elif tag == 0x7:  # Report Size
                report_size = value
            elif tag == 0x8:  # Report ID
                report_id = value
                if value not in summary.report_ids:
                    summary.report_ids.append(value)
            elif tag == 0x9:  # Report Count
                report_count = value
        elif item_type == 2:  # Local
            if tag == 0x0:  # Usage
                local_usage = value
                local_usages.append(value)
        elif item_type == 0:  # Main
            if tag == 0xA and summary.usage is None and local_usages:  # Collection
                summary.usage = local_usages[-1]
                if summary.usage_page is None:
                    summary.usage_page = usage_page
            if tag in (0x8, 0x9, 0xB):  # Input, Output, Feature
                bits = report_size * report_count
                if bits % 8 == 0:
                    nbytes = bits // 8
                    if tag == 0x8:
                        summary.input_bytes.append(nbytes)
                    elif tag == 0x9:
                        summary.output_bytes.append(nbytes)
                    else:
                        summary.feature_bytes.append(nbytes)
                    if summary.usage_page is None:
                        summary.usage_page = usage_page
                    if summary.usage is None and local_usages:
                        summary.usage = local_usages[-1]
            # End Collection (0xC) or Collection (0xA) or other main items
            local_usages = []
            local_usage = None
    if summary.usage_page is None:
        summary.usage_page = usage_page
    if summary.usage is None:
        summary.usage = local_usage
    return summary


def is_reference_ite_id(vendor_id: Optional[int], product_id: Optional[int]) -> bool:
    """Whether an ID is covered by the public TUXEDO/OpenRGB ITE driver tables.

    This is only a hint for diagnostics; it does not assert XMG compatibility.
    """
    return vendor_id == ITE_USB_VID and product_id in ITE_KNOWN_PIDS
