# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Authoritative native ITE 8291 RGB protocol for XMG FUSION E24.

Derived directly from real Windows Control Center / GCUService USB captures
on XMG FUSION E24 hardware.

Separation:
* USB wire payloads: 8-byte HID Feature payloads, 64-byte interrupt OUT payloads.
* Linux hidraw buffers: one leading report-ID 0 byte: 9-byte Feature buffer,
  65-byte Output buffer.

All functions are pure/side-effect free.  No hardware I/O happens here.
"""
from __future__ import annotations

from dataclasses import dataclass
from typing import Iterable, Mapping, Sequence

# --- device identity -------------------------------------------------------

ITE_USB_VID = 0x048D
ITE_USB_PID = 0x600B
ITE_USAGE_PAGE = 0xFF03
ITE_INTERFACE_NUMBER = 1
FEATURE_PAYLOAD_LEN = 8
OUTPUT_PAYLOAD_LEN = 64
HIDRAW_REPORT_ID = 0x00
HIDRAW_FEATURE_BUFFER_LEN = 1 + FEATURE_PAYLOAD_LEN   # 9
HIDRAW_OUTPUT_BUFFER_LEN = 1 + OUTPUT_PAYLOAD_LEN     # 65
INTERRUPT_OUT_ENDPOINT = 0x02
INTERRUPT_IN_ENDPOINT = 0x81

# Feature opcodes observed in E24 Windows USB captures. For another keyboard
# controller, verify these together with interface identity, report sizes, and
# key mapping before enabling the backend.

CMD_EFFECT = 0x08
CMD_BRIGHTNESS = 0x09
CMD_COMMIT = 0x12
CMD_COLOR = 0x14
CMD_INIT = 0x1A
CMD_ROW_INDEX_26 = 0x26
CMD_PROBE_FW = 0x80
CMD_OBSERVE = 0x88

# Real E24 firmware response to GET_REPORT Feature 0x80 (captured).
FIRMWARE_PROBE_RESPONSE_HEX = "8022030000000000"
FIRMWARE_PROBE_RESPONSE = bytes.fromhex(FIRMWARE_PROBE_RESPONSE_HEX)

# --- brightness / speed / direction ---------------------------------------

BRIGHTNESS_LEVELS = (0, 8, 22, 36, 50)          # UI level -> wire raw value
BRIGHTNESS_LEVEL_INDEX = {value: index for index, value in enumerate(BRIGHTNESS_LEVELS)}
# UI slider positions left -> right captured in effect byte 3.
# The numeric wire byte runs opposite to the user-facing speed: code 10 is the
# slowest slider position, code 1 is the fastest (100 %).
SPEED_LEVELS = (10, 7, 5, 3, 1)
SPEED_SLIDER_INDEX = {value: index for index, value in enumerate(SPEED_LEVELS)}
SPEED_PERCENT_BY_CODE = {10: 20, 7: 40, 5: 60, 3: 80, 1: 100}
SPEED_CODE_BY_PERCENT = {v: k for k, v in SPEED_PERCENT_BY_CODE.items()}
SPEED_DEFAULT = 3
BRIGHTNESS_DEFAULT = 36


def speed_label(code: int) -> str:
    """User-facing speed label (percentage, 100 % = fastest wire code 1)."""
    if code not in SPEED_PERCENT_BY_CODE:
        raise RgbProtocolError(f"speed_code must be one of {SPEED_LEVELS}")
    return f"{SPEED_PERCENT_BY_CODE[code]} %"

# Wave/arrow direction byte 6 values.  Owner confirmed arrows determine direction.
WAVE_DIRECTIONS = {"right": 1, "left": 2, "up": 3, "down": 4}
WAVE_DIRECTION_BY_BYTE = {value: name for name, value in WAVE_DIRECTIONS.items()}
# Reactive X/hand mode byte at index 6 (captured X=0, hand=1).
REACTIVE_MODES = {"none": 0, "hand": 1}
ROW_INDICES = (0, 1, 2, 3, 4, 5)
ROW_COLUMNS = 21
ROW_PAYLOAD_LEN = 64
# Owner-verified physical orientation on E24 (2026-12-21):
# logical row 0 is the physical bottom row; row 5 is the physical top row;
# logical column 0 is leftmost; column 20 is rightmost.
ROW_ORIENTATION_VERIFIED_E24 = "row0=bottom, row5=top; column0=left, column20=right"

# --- effect specification --------------------------------------------------

@dataclass(frozen=True)
class EffectSpec:
    key: str
    ui_label_de: str
    mqtt_name: str
    wire_codes: tuple[int, ...]
    color_slots: int
    speed_supported: bool
    direction_kind: str          # "none", "wave", "reactive", "music"
    param5: int = 0x08           # zero-based byte 5, independent of direction
    fixed_palette: tuple[tuple[int, int, int], ...] | None = None
    notes: str = ""


EFFECT_SPECS: dict[str, EffectSpec] = {
    "single": EffectSpec("single", "Einfarbig", "Single", (0x01,), 1, False, "none",
                         notes="One colour slot; captured frames keep byte 5 = 0x08."),
    "breathing": EffectSpec("breathing", "Atmen", "Breathing", (0x02,), 7, True, "none",
                            notes="Seven UI colour swatches; multi-colour random cycling when not filled."),
    "wave": EffectSpec("wave", "Welle", "Wave", (0x03,), 7, True, "wave",
                       notes="Direction byte 6: 1=right, 2=left, 3=up, 4=down."),
    "reactive": EffectSpec("reactive", "Reaktiv", "Reactive", (0x04,), 7, True, "reactive",
                           notes="Mode byte 6: 0=X/none, 1=hand."),
    "rainbow": EffectSpec("rainbow", "Regenbogen", "Rainbow", (0x05,), 7, True, "none",
                          fixed_palette=((255, 0, 0), (255, 165, 0), (255, 255, 0),
                                         (0, 255, 0), (0, 255, 255), (0, 0, 255), (139, 0, 255)),
                          notes="GCU overrides requested colours with fixed 7-stop palette."),
    "ripple": EffectSpec("ripple", "Druckwelle", "Ripple", (0x06,), 7, True, "reactive",
                         notes="UI exposes X/hand byte 6; only 0 captured in repeat run."),
    "raindrop": EffectSpec("raindrop", "Regentropfen", "Raindrop", (0x0A,), 7, True, "none",
                           notes="X only in UI."),
    "marquee": EffectSpec("marquee", "Schlange", "Marquee", (0x09,), 7, True, "none",
                          notes=""),
    "spark": EffectSpec("spark", "Feuerwerk", "Spark", (0x11,), 7, True, "reactive",
                        notes="UI exposes X/hand byte 6."),
    "aurora": EffectSpec("aurora", "Linien", "Aurora", (0x0E,), 7, True, "reactive",
                         notes="UI exposes X/hand byte 6."),
    "music": EffectSpec("music", "Musik", "Music", (0x22, 0x33), 0, False, "music",
                        param5=0x00,
                        notes="Two effect frames 0x22 then 0x33; after activation host sends row index 0x26 RR (RR=0..5) followed by a 64-byte planar 21-pixel row payload."),
    "gaming": EffectSpec("gaming", "Spiel", "Gaming", (0x15,), 4, False, "none",
                         notes="Four colour slots; speed control disabled in UI."),
    "usermode": EffectSpec("usermode", "Benutzerdefiniert", "UserMode", (0x33,), 126, False, "none",
                           param5=0x00,
                           notes="Per-key 8x64-byte OUT buffer; activation frame 08 02 33 00 BB 00 00 00."),
}
EFFECT_BY_WIRE_CODE: dict[int, EffectSpec] = {}
for _spec in EFFECT_SPECS.values():
    for _code in _spec.wire_codes:
        EFFECT_BY_WIRE_CODE.setdefault(_code, _spec)

# Compatibility alias for existing callers.
EFFECTS = EFFECT_SPECS

# --- UserMode buffer / mapping / colour substitution ----------------------

USERMODE_ROWS = 6
USERMODE_COLUMNS = 21
USERMODE_LOGICAL_SLOTS = USERMODE_ROWS * USERMODE_COLUMNS   # 126
USERMODE_BUFFER_ENTRIES = 128
USERMODE_BUFFER_LEN = USERMODE_BUFFER_ENTRIES * 4           # 512
USERMODE_PADDING_SLOTS = (126, 127)
# On-device lighting tests confirmed 14 physical IDs above 101. The other
# 10 logical positions are unmapped. Slots 126 and 127 are zero padding.
NEWLY_CONFIRMED_PHYSICAL_KEY_IDS = (
    102, 105, 107, 108, 109, 112, 115, 117, 118, 119, 120, 121, 122, 123,
)
PHYSICAL_KEY_IDS = tuple(range(102)) + NEWLY_CONFIRMED_PHYSICAL_KEY_IDS
PHYSICAL_KEY_COUNT = len(PHYSICAL_KEY_IDS)
_PHYSICAL_KEY_ID_SET = frozenset(PHYSICAL_KEY_IDS)
UNMAPPED_LOGICAL_IDS = tuple(k for k in range(USERMODE_LOGICAL_SLOTS)
                             if k not in _PHYSICAL_KEY_ID_SET)
# Control Center clicks confirmed the top row (IDs 0–13). The physical
# mapping identified ID 105 as the leftmost Ctrl. ID 117 was also reported
# as left Ctrl, so its right-Ctrl label is tentative. The mapping tool can
# override these labels.
KNOWN_PHYSICAL_KEY_NAMES = {
    0: 'Esc', 1: 'F1', 2: 'F2',
    3: 'F3', 4: 'F4', 5: 'F5',
    6: 'F6', 7: 'F7', 8: 'F8',
    9: 'F9', 10: 'F10', 11: 'F11',
    12: 'F12', 13: 'Druck', 14: 'Einfg/Rollen',
    15: 'Entf', 16: 'Pos1', 17: 'ENDE',
    18: 'Bild Up / Pause', 19: 'Bild Down / UNTBR', 20: 'keine funktion',
    21: 'Taste "^"', 22: 'Taste 1 / !', 23: 'Taste 2 / "',
    24: 'Taste 3 / §', 25: 'Taste 4 / $', 26: 'Taste 5 / %',
    27: 'Taste 6 / &', 28: 'Taste 7 / /', 29: 'Taste 8 / (',
    30: 'Taste 9 / )', 31: 'Taste 0 / =', 32: 'Taste ß / ?',
    33: 'Taste ´ / `', 34: 'keine funktion', 35: 'Taste Backspace',
    36: 'zahlenblock taste NUM', 37: 'zahlenblock taste /', 38: 'zahlenblock taste *',
    39: 'zahlenblock taste -', 40: 'keine funktion', 41: 'keine funktion',
    42: 'Tabulator', 43: 'keine funktion', 44: 'Q',
    45: 'W', 46: 'E', 47: 'R',
    48: 'T', 49: 'Z', 50: 'U',
    51: 'I', 52: 'O', 53: 'P',
    54: 'Ü', 55: '+ / * / ~', 56: 'Große Enter Taste',
    57: 'zahlenblock taste 7', 58: 'zahlenblock taste 8', 59: 'zahlenblock taste 9',
    60: 'zahlenblock taste +', 61: 'keine funktion', 62: 'keine funktion',
    63: 'Caps Lock', 64: 'keine funktion', 65: 'A',
    66: 'S', 67: 'D', 68: 'F',
    69: 'G', 70: 'H', 71: 'J',
    72: 'K', 73: 'L', 74: 'Ö',
    75: 'Ä', 76: '#', 77: 'keine funktion',
    78: 'zahlenblock taste 4', 79: 'zahlenblock taste 5', 80: 'zahlenblock taste 6',
    81: 'keine funktion', 82: 'keine funktion', 83: 'keine funktion',
    84: 'keine funktion', 85: 'Linke Shift Taste', 86: '< / > / |',
    87: 'Y', 88: 'X', 89: 'C',
    90: 'V', 91: 'B', 92: 'N',
    93: 'M', 94: ', / ;', 95: '. / :',
    96: '- / _', 97: 'keine funktion', 98: 'Rechte Shift Taste',
    99: 'zahlenblock taste 1', 100: 'zahlenblock taste 2', 101: 'zahlenblock taste 3',
    102: 'Enter (klein)', 105: 'Strg links', 107: 'Fn',
    108: 'Win', 109: 'Alt links', 112: 'Leertaste',
    115: 'AltGr', 117: 'Strg rechts', 118: '←',
    119: '↑', 120: '→', 121: 'Num 0',
    122: 'Num ,/Entf', 123: '↓',
}

# Exact-input substitutions observed only in the UserMode/per-key path.
USERMODE_COLOR_SUBSTITUTIONS: dict[tuple[int, int, int], tuple[int, int, int]] = {
    (255, 255, 255): (125, 255, 185),   # 00 7d ff b9
    (255, 165, 0): (255, 125, 0),       # 00 ff 7d 00
    (255, 255, 0): (210, 255, 0),       # 00 d2 ff 00
    (0, 255, 255): (0, 130, 255),       # 00 00 82 ff
    (0, 0, 255): (0, 20, 255),          # 00 00 14 ff
}
CORRECTED_WHITE_PRESET = (155, 255, 140)   # optional E24-specific visual preset, not a universal algorithm


class RgbProtocolError(ValueError):
    code = "rgb_native_protocol_error"


def _check_rgb(rgb: Iterable[int]) -> tuple[int, int, int]:
    vals = tuple(rgb)
    if len(vals) != 3 or any(type(v) is not int or not 0 <= v <= 255 for v in vals):
        raise RgbProtocolError("RGB must be three integers 0..255")
    return vals  # type: ignore[return-value]


def _check_byte(name: str, value: int) -> int:
    if type(value) is not int or not 0 <= value <= 255:
        raise RgbProtocolError(f"{name} must be an integer 0..255")
    return value


def normalize_mqtt_effect_name(name: str) -> str:
    lowered = str(name).strip().lower()
    for key, spec in EFFECT_SPECS.items():
        if lowered in (key, spec.mqtt_name.lower(), spec.ui_label_de.lower()):
            return key
    aliases = {"static": "single", "raindrops": "raindrop", "snake": "marquee",
               "firework": "spark", "lines": "aurora", "game": "gaming",
               "user mode": "usermode", "manual": "usermode"}
    if lowered in aliases:
        return aliases[lowered]
    raise RgbProtocolError(f"unknown effect {name!r}")


# --- pure frame / buffer encoders -----------------------------------------

def encode_feature(payload: bytes) -> bytes:
    payload = bytes(payload)
    if len(payload) != FEATURE_PAYLOAD_LEN:
        raise RgbProtocolError("feature payload must be exactly 8 bytes")
    return payload


def encode_hidraw_feature_buffer(payload: bytes) -> bytes:
    """Linux hidraw Feature buffer: report-ID 0 + 8-byte payload (9 bytes)."""
    return bytes([HIDRAW_REPORT_ID]) + encode_feature(payload)


def decode_hidraw_feature_response(frame: bytes) -> bytes:
    frame = bytes(frame)
    if len(frame) != HIDRAW_FEATURE_BUFFER_LEN or frame[0] != HIDRAW_REPORT_ID:
        raise RgbProtocolError("hidraw feature response must be 9 bytes with report ID 0")
    return frame[1:]


def encode_hidraw_output_buffer(payload: bytes) -> bytes:
    """Linux hidraw Output buffer: report-ID 0 + 64-byte USB wire payload (65 bytes)."""
    payload = bytes(payload)
    if len(payload) != OUTPUT_PAYLOAD_LEN:
        raise RgbProtocolError("output payload must be exactly 64 bytes")
    return bytes([HIDRAW_REPORT_ID]) + payload


def encode_probe() -> bytes:
    return bytes([CMD_PROBE_FW, 0, 0, 0, 0, 0, 0, 0])


def encode_init() -> bytes:
    return bytes.fromhex("1a00010400000001")


def encode_observe() -> bytes:
    return bytes([CMD_OBSERVE, 0, 0, 0, 0, 0, 0, 0])


def encode_brightness(brightness: int) -> bytes:
    if brightness not in BRIGHTNESS_LEVELS:
        raise RgbProtocolError(f"brightness must be one of {BRIGHTNESS_LEVELS}")
    return bytes([CMD_BRIGHTNESS, 0x02, brightness, 0, 0, 0, 0, 0])


def encode_commit_normal() -> bytes:
    return bytes.fromhex("1200030000000000")


def encode_commit_usermode() -> bytes:
    return bytes.fromhex("1200000800000000")


def encode_color_slot(slot: int, rgb: Iterable[int]) -> bytes:
    if type(slot) is not int or not 1 <= slot <= 8:
        raise RgbProtocolError("colour slot must be 1..8")
    r, g, b = _check_rgb(rgb)
    return bytes([CMD_COLOR, 0x00, slot, r, g, b, 0, 0])


def encode_effect_frame(effect_code: int, speed_code: int, brightness: int,
                        direction_or_mode: int = 0, param5: int = 0x08) -> bytes:
    """``08 02 EE SS BB PP DD 00``.

    PP is byte index 5 (additional parameter, 0x08 in captured normal effects)
    and DD is byte index 6 (direction/mode).  They are independent.
    """
    _check_byte("effect_code", effect_code)
    # Captured Music (0x22/0x33) and UserMode activation frames carry speed byte 0;
    # ordinary effect frames use one of the five slider codes.
    if speed_code not in SPEED_LEVELS and not (speed_code == 0 and effect_code in (0x22, 0x33)):
        raise RgbProtocolError(f"speed_code must be one of {SPEED_LEVELS}")
    if brightness not in BRIGHTNESS_LEVELS:
        raise RgbProtocolError(f"brightness must be one of {BRIGHTNESS_LEVELS}")
    _check_byte("direction_or_mode", direction_or_mode)
    _check_byte("param5", param5)
    return bytes([CMD_EFFECT, 0x02, effect_code, speed_code, brightness,
                  param5, direction_or_mode, 0x00])


def encode_wave_frame(brightness: int, speed_code: int, direction: int | str) -> bytes:
    if isinstance(direction, str):
        if direction not in WAVE_DIRECTIONS:
            raise RgbProtocolError(f"unknown direction {direction!r}")
        direction = WAVE_DIRECTIONS[direction]
    if direction not in WAVE_DIRECTION_BY_BYTE:
        raise RgbProtocolError("wave direction byte must be 1..4")
    # Byte 5 is the captured additional parameter 0x08, never overwritten.
    return encode_effect_frame(0x03, speed_code, brightness, direction_or_mode=direction, param5=0x08)


def encode_effect_frames(effect: str, *, brightness: int, speed_code: int = SPEED_DEFAULT,
                         direction_or_mode: int = 0) -> tuple[bytes, ...]:
    spec = EFFECT_SPECS[normalize_mqtt_effect_name(effect)]
    if spec.key == "music":
        return (
            encode_effect_frame(0x22, 0, brightness, 0, 0),
            encode_effect_frame(0x33, 0, brightness, 0, 0),
        )
    if spec.key == "usermode":
        return (encode_effect_frame(0x33, 0, brightness, 0, 0),)
    return (encode_effect_frame(spec.wire_codes[0], speed_code, brightness,
                                direction_or_mode=direction_or_mode, param5=spec.param5),)


def encode_usermode_activation(brightness: int) -> bytes:
    return encode_effect_frame(0x33, 0, brightness, 0, 0)


def encode_text_timeout(on: bool) -> bytes:  # documented legacy name; exact semantics inferred
    return encode_init() if on else bytes.fromhex("1a00000000000001")


def encode_row_index_26(row_index: int) -> bytes:
    """``26 00 RR 00 00 00 00 00``: select logical row RR (0..5).

    The immediately following 64-byte interrupt OUT carries planar row pixels.
    This replaces the earlier, disproven scalar-audio-level interpretation.
    """
    if type(row_index) is not int or row_index not in ROW_INDICES:
        raise RgbProtocolError("row index must be one of 0..5")
    return bytes([CMD_ROW_INDEX_26, 0x00, row_index, 0, 0, 0, 0, 0])


def encode_row_payload(pixels: Sequence[Iterable[int]]) -> bytes:
    """Encode 21 RGB pixels into the captured 64-byte planar row payload.

    Layout verified from Windows binary usbmon capture: byte 0 = 0x00 pad,
    bytes 1..21 = 21 blue values, bytes 22..42 = 21 green values,
    bytes 43..63 = 21 red values.
    """
    seq = list(pixels)
    if len(seq) != ROW_COLUMNS:
        raise RgbProtocolError("row payload requires exactly 21 RGB pixels")
    out = bytearray(ROW_PAYLOAD_LEN)
    out[0] = 0x00
    for col, rgb in enumerate(seq):
        r, g, b = _check_rgb(rgb)
        out[1 + col] = b
        out[22 + col] = g
        out[43 + col] = r
    return bytes(out)


def decode_row_payload(payload: bytes) -> tuple[tuple[int, int, int], ...]:
    """Decode a 64-byte planar 21-pixel row payload into RGB pixels."""
    buf = bytes(payload)
    if len(buf) != ROW_PAYLOAD_LEN:
        raise RgbProtocolError("row payload must be exactly 64 bytes")
    if buf[0] != 0x00:
        raise RgbProtocolError("row payload pad byte must be 0x00")
    return tuple((buf[43 + col], buf[22 + col], buf[1 + col])
                 for col in range(ROW_COLUMNS))


def encode_music_row_frame(rows: Sequence[Sequence[Iterable[int]]]) -> tuple[tuple[int, bytes], ...]:
    """Encode a complete 6x21 logical frame as six (row_index, payload64) pairs."""
    seq = list(rows)
    if len(seq) != len(ROW_INDICES):
        raise RgbProtocolError("music frame requires exactly 6 rows")
    return tuple((idx, encode_row_payload(row)) for idx, row in enumerate(seq))


# Golden vectors derived directly from the successful Windows Music stream
# (first six black row packets, then rows 0..5 with red pixel patterns).
WINDOWS_MUSIC_ROW_GOLDEN = {
    "first_zero_rows": (
        {'row_index': 0, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
        {'row_index': 1, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
        {'row_index': 2, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
        {'row_index': 3, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
        {'row_index': 4, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
        {'row_index': 5, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000'},
    ),
    "first_nonzero_red_rows": (
        {'row_index': 0, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffffffffffffffffffffffffffffffffffff'},
        {'row_index': 1, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffffffffffffffffffffffffffffffffff00'},
        {'row_index': 2, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffffffffffffffffffffffffffffffffff00'},
        {'row_index': 3, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffffffffffffffffffffffffffffffffff00'},
        {'row_index': 4, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffff00000000000000'},
        {'row_index': 5, 'payload_hex': '00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ffffffffff00000000000000'},
    ),
}


ZERO_OUTPUT_PAYLOAD = bytes(OUTPUT_PAYLOAD_LEN)


def usermode_slot_for_id(key_id: int) -> int:
    """Logical ID 0..125 -> 4-byte entry index 0..125 in the 128-slot buffer."""
    if type(key_id) is not int or not 0 <= key_id < USERMODE_LOGICAL_SLOTS:
        raise RgbProtocolError("UserMode logical ID must be 0..125")
    row, col = divmod(key_id, USERMODE_COLUMNS)
    return col * USERMODE_ROWS + (USERMODE_ROWS - 1 - row)


def is_physical_key_id(key_id: int) -> bool:
    return type(key_id) is int and key_id in PHYSICAL_KEY_IDS


def is_unmapped_logical_id(key_id: int) -> bool:
    return type(key_id) is int and key_id in UNMAPPED_LOGICAL_IDS


def substitute_usermode_rgb(rgb: Iterable[int]) -> tuple[int, int, int]:
    value = _check_rgb(rgb)
    return USERMODE_COLOR_SUBSTITUTIONS.get(value, value)


def encode_usermode_buffer(colors: Mapping[int, Iterable[int]] | Sequence[Iterable[int]],
                           *, apply_substitutions: bool = True) -> bytes:
    """Build the complete 512-byte UserMode interrupt OUT buffer.

    ``colors`` may be a mapping logical_id -> (r,g,b) or a 126-entry sequence
    indexed by logical ID.  Unspecified entries are black (00 00 00 00).
    Slot 126/127 are always 8 zero padding bytes.  Entry layout is
    ``[00, R, G, B]`` and the logical-to-slot mapping is column-major.
    """
    entries = [[0, 0, 0] for _ in range(USERMODE_LOGICAL_SLOTS)]
    if isinstance(colors, Mapping):
        for key, rgb in colors.items():
            if type(key) is not int or not 0 <= key < USERMODE_LOGICAL_SLOTS:
                raise RgbProtocolError("logical ID must be 0..125")
            entries[key] = list(substitute_usermode_rgb(rgb) if apply_substitutions else _check_rgb(rgb))
    else:
        seq = list(colors)
        if len(seq) > USERMODE_LOGICAL_SLOTS:
            raise RgbProtocolError("at most 126 logical colours")
        for idx, rgb in enumerate(seq):
            entries[idx] = list(substitute_usermode_rgb(rgb) if apply_substitutions else _check_rgb(rgb))
    out = bytearray(USERMODE_BUFFER_LEN)
    for key_id, (r, g, b) in enumerate(entries):
        slot = usermode_slot_for_id(key_id)
        off = slot * 4
        out[off:off + 4] = bytes([0x00, r, g, b])
    return bytes(out)


def split_interrupt_output_packets(buffer512: bytes) -> tuple[bytes, ...]:
    buffer512 = bytes(buffer512)
    if len(buffer512) != USERMODE_BUFFER_LEN:
        raise RgbProtocolError("UserMode buffer must be exactly 512 bytes")
    return tuple(buffer512[i * 64:(i + 1) * 64] for i in range(8))


def decode_usermode_buffer(buffer512: bytes) -> dict[int, tuple[int, int, int]]:
    buffer512 = bytes(buffer512)
    if len(buffer512) != USERMODE_BUFFER_LEN:
        raise RgbProtocolError("UserMode buffer must be 512 bytes")
    result: dict[int, tuple[int, int, int]] = {}
    for key_id in range(USERMODE_LOGICAL_SLOTS):
        slot = usermode_slot_for_id(key_id)
        off = slot * 4
        result[key_id] = (buffer512[off + 1], buffer512[off + 2], buffer512[off + 3])
    return result


def encode_rainbow_colors() -> tuple[tuple[int, int, int], ...]:
    return EFFECT_SPECS["rainbow"].fixed_palette or ()


# --- golden vectors captured from real Windows transactions ----------------

GOLDEN_VECTORS = {
    "feature": {
        "probe_request": "8000000000000000",
        "probe_get_response": FIRMWARE_PROBE_RESPONSE_HEX,
        "init": "1a00010400000001",
        "brightness_50": "0902320000000000",
        "brightness_36": "0902240000000000",
        "brightness_off": "0902000000000000",
        "commit_normal": "1200030000000000",
        "commit_usermode": "1200000800000000",
        "observe_request": "8800000000000000",
    },
    "static_white_single_light4": ["1200030000000000", "00" * 64,
                                    "140001ffffff0000", "0802010332080000"],
    "normal_effect_frames_light4_speed3_red": {
        "ripple": "0802060332080000",
        "raindrop": "08020a0332080000",
        "marquee": "0802090332080000",
        "spark": "0802110332080000",
        "aurora": "08020e0332080000",
        "gaming": "0802150332080000",
    },
    "music_frames_light4": ["0802220032000000", "0802330032000000"],
    "row_index_frames": ["2600000000000000", "2600010000000000", "2600020000000000",
                            "2600030000000000", "2600040000000000", "2600050000000000"],
    "wave_direction_frames_light4_speed3": {
        "right": "0802030332080100",
        "left": "0802030332080200",
        "up": "0802030332080300",
        "down": "0802030332080400",
    },
    "wave_speed_frames_light4_direction_right": [
        "0802030a32080100", "0802030732080100", "0802030532080100",
        "0802030332080100", "0802030132080100",
    ],
    "rainbow_fixed_colors": ["ff0000", "ffa500", "ffff00", "00ff00", "00ffff", "0000ff", "8b00ff"],
    "usermode_all_white_light4": {
        "activation": "0802330032000000",
        "commit": "1200000800000000",
        "entry_hex": "007dffb9",
        "packets": 8,
        "packet_len": 64,
        "padding_last8": "0000000000000000",
    },
    "usermode_intermediate_slider": {
        "10": [198, 154, 0], "11": [0, 129, 82], "12": [114, 106, 0], "13": [0, 59, 224],
    },
    "usermode_substitution_inputs_outputs": {
        "255,255,255": "7dffb9",
        "255,165,0": "ff7d00",
        "255,255,0": "d2ff00",
        "0,255,255": "0082ff",
        "0,0,255": "0014ff",
    },
    "colour_slot_direct": {
        "red": "140001ff00000000",
        "green": "14000100ff000000",
        "blue": "1400010000ff0000",
        "white": "140001ffffff0000",
        "intermediate_10_20_30": "1400010a141e0000",
    },
}
