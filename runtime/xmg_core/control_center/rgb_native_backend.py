# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Native Linux RGB reference backend (volatile writes; no NVRAM).

Uses the authoritative protocol in rgb_native_protocol.py and an injected
transport (MockNativeRgbTransport for offline tests or LinuxHidrawNativeDevice
for the reviewed hardware session).
"""
from __future__ import annotations

from dataclasses import dataclass, field
import datetime
import hashlib
from typing import Any, Iterable, Mapping

from xmg_core.control_center import rgb_native_protocol as proto
from xmg_core.control_center.rgb_native_profiles import RgbNativeProfile
from xmg_core.control_center.rgb_reference import (
    RgbOwnershipGuard, shared_guard_for, validate_identity,
)

RGB = tuple[int, int, int]


class NativeRgbOperationError(RuntimeError):
    code = "rgb_native_operation_failed"

    def __init__(self, message: str, *, operation: str, steps: list[dict[str, Any]],
                 cause: BaseException | None = None) -> None:
        super().__init__(message)
        self.operation = operation
        self.steps = steps
        self.cause = cause


def _utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds")


def _norm_rgb(rgb: Iterable[int]) -> RGB:
    vals = tuple(rgb)
    if len(vals) != 3 or any(type(v) is not int or not 0 <= v <= 255 for v in vals):
        raise proto.RgbProtocolError("RGB must be three integers 0..255")
    return vals  # type: ignore[return-value]


class RgbNativeBackend:
    """Protocol-complete native RGB backend.

    The backend owns no thread or timer; callers may invoke operations
    sequentially or through the privileged service.  Unexpected visual colours
    are observations, never protocol errors and never terminate a session.
    """

    def __init__(self, transport: Any, *, ownership_guard: RgbOwnershipGuard | None = None,
                 history_limit: int = 5000) -> None:
        self.transport = transport
        self._guard = ownership_guard or shared_guard_for(transport)
        self._identity = validate_identity(self.transport.device_identity())
        self.history: list[dict[str, Any]] = []
        self.history_limit = history_limit
        self.last_effect: str | None = None
        self.last_config: dict[str, Any] | None = None
        self.last_usermode: dict[str, Any] | None = None
        self.firmware_response: bytes | None = None
        self.initialized = False

    # --- capability / description -----------------------------------------

    def capabilities(self) -> dict[str, Any]:
        effects = []
        for key, spec in proto.EFFECT_SPECS.items():
            effects.append({
                "key": key, "ui_label": spec.ui_label_de, "mqtt_name": spec.mqtt_name,
                "wire_codes": list(spec.wire_codes), "color_slots": spec.color_slots,
                "speed_supported": spec.speed_supported,
                "direction_kind": spec.direction_kind,
                "fixed_palette": [list(c) for c in spec.fixed_palette] if spec.fixed_palette else None,
                "param5": spec.param5, "notes": spec.notes,
            })
        return {
            "implementation": "xmg-native-rgb-reference-v2",
            "device": {
                "vendor_id": f"0x{proto.ITE_USB_VID:04x}",
                "product_id": f"0x{proto.ITE_USB_PID:04x}",
                "usage_page": f"0x{proto.ITE_USAGE_PAGE:04x}",
                "interface": proto.ITE_INTERFACE_NUMBER,
                "feature_payload_len": proto.FEATURE_PAYLOAD_LEN,
                "output_payload_len": proto.OUTPUT_PAYLOAD_LEN,
                "hidraw_feature_buffer_len": proto.HIDRAW_FEATURE_BUFFER_LEN,
                "hidraw_output_buffer_len": proto.HIDRAW_OUTPUT_BUFFER_LEN,
                "interrupt_out_endpoint": f"0x{proto.INTERRUPT_OUT_ENDPOINT:02x}",
            },
            "effects": effects,
            "feature_command_transport": "SET_REPORT-only for init/brightness/commit/colour/effect/UserMode/audio-level; GET_REPORT only after probe 0x80",
            "brightness_levels": list(proto.BRIGHTNESS_LEVELS),
            "speed_levels": list(proto.SPEED_LEVELS),
            "wave_directions": dict(proto.WAVE_DIRECTIONS),
            "reactive_modes": dict(proto.REACTIVE_MODES),
            "usermode": {
                "logical_slots": proto.USERMODE_LOGICAL_SLOTS,
                "physical_key_count": proto.PHYSICAL_KEY_COUNT,
                "physical_key_ids": list(proto.PHYSICAL_KEY_IDS),
                "unmapped_logical_ids": list(proto.UNMAPPED_LOGICAL_IDS),
                "known_physical_key_names": {str(k): v for k, v in proto.KNOWN_PHYSICAL_KEY_NAMES.items()},
                "entry_format": "[00,R,G,B]",
                "buffer_len": proto.USERMODE_BUFFER_LEN,
                "padding_slots": list(proto.USERMODE_PADDING_SLOTS),
                "slot_formula": "slot = (id % 21) * 6 + (5 - id // 21)",
                "colour_substitutions": {
                    ",".join(str(v) for v in k): list(v)
                    for k, v in proto.USERMODE_COLOR_SUBSTITUTIONS.items()
                },
                "substitution_scope": "UserMode/per-key path only; exact input values only",
                "corrected_white_preset_e24": list(proto.CORRECTED_WHITE_PRESET),
                "corrected_white_preset_scope": "optional hardware-specific visual preset for tested E24; not universal calibration",
            },
            "music": {
                "effect_codes": [0x22, 0x33],
                "row_index_command": "26 00 RR 00 00 00 00 00 (RR=0..5) + 64-byte planar row payload",
                "row_payload_layout": "byte0 pad 0x00; bytes1..21 blue; bytes22..42 green; bytes43..63 red; 21 columns",
                "row_index_transport": "SET_REPORT (HIDIOCSFEATURE) only, no following GET_REPORT; matches verified Windows capture",
                "row_count": 6,
                "row_columns": 21,
                "row_orientation_verified_e24": proto.ROW_ORIENTATION_VERIFIED_E24,
                "windows_visualization_algorithm_recovered": False,
                "host_visualization": "Linux RMS-driven row renderer using verified row protocol; implementation choice, not recovered Windows algorithm",
                "frame_rate_hz_default": 20.0,
            },
            "inactivity_timer": {
                "off_command": proto.encode_brightness(0).hex(),
                "host_side_configurable": True,
                "firmware_timer_protocol_recovered": False,
            },
            "profiles": {"software_side_only": True, "firmware_nvram_save_supported": False},
            "nvram_save_supported": False,
            "firmware_persistence_supported": False,
        }

    # --- transaction helpers ----------------------------------------------

    def _record(self, result: dict[str, Any]) -> dict[str, Any]:
        result.setdefault("timestamp_utc", _utc())
        self.history.append(result)
        if len(self.history) > self.history_limit:
            del self.history[:len(self.history) - self.history_limit]
        return result

    def _feature_step(self, steps: list[dict[str, Any]], payload: bytes, description: str) -> bytes:
        """SET_REPORT followed by GET_REPORT (only probe 0x80 uses this path)."""
        entry: dict[str, Any] = {
            "kind": "feature_exchange",
            "description": description,
            "wire_request_hex": payload.hex(),
            "linux_hidraw_request_buffer_hex": proto.encode_hidraw_feature_buffer(payload).hex(),
            "wire_request_len": len(payload),
            "linux_hidraw_request_len": proto.HIDRAW_FEATURE_BUFFER_LEN,
        }
        steps.append(entry)
        try:
            response = bytes(self.transport.exchange_feature(payload))
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            raise
        if len(response) != proto.FEATURE_PAYLOAD_LEN:
            entry["error"] = f"invalid response length {len(response)}"
            raise proto.RgbProtocolError("feature response must be exactly 8 bytes")
        entry["wire_response_hex"] = response.hex()
        entry["linux_hidraw_response_buffer_hex"] = proto.encode_hidraw_feature_buffer(response).hex()
        return response

    def _feature_write_step(self, steps: list[dict[str, Any]], payload: bytes,
                            description: str) -> None:
        """SET_REPORT-only Feature write matching verified Windows commands.

        Windows usbmon shows only HIDIOCGFEATURE/GET_REPORT for the 0x80
        firmware probe; init, brightness, commit, colour, effect and 0x26
        audio-level writes are SET_REPORT only (no following GET).
        """
        entry: dict[str, Any] = {
            "kind": "feature_write_only",
            "description": description,
            "wire_request_hex": payload.hex(),
            "linux_hidraw_request_buffer_hex": proto.encode_hidraw_feature_buffer(payload).hex(),
            "wire_request_len": len(payload),
            "linux_hidraw_request_len": proto.HIDRAW_FEATURE_BUFFER_LEN,
            "get_report_sent": False,
        }
        steps.append(entry)
        try:
            writer = getattr(self.transport, "write_feature", None)
            if writer is None:
                raise proto.RgbProtocolError(
                    "transport lacks SET_REPORT-only write_feature for 0x26 stream")
            writer(payload)
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            raise

    def _output_step(self, steps: list[dict[str, Any]], payload: bytes, description: str) -> None:
        entry: dict[str, Any] = {
            "kind": "interrupt_out",
            "description": description,
            "wire_output_hex": payload.hex(),
            "wire_output_len": len(payload),
            "linux_hidraw_output_buffer_hex": proto.encode_hidraw_output_buffer(payload).hex(),
            "linux_hidraw_output_len": proto.HIDRAW_OUTPUT_BUFFER_LEN,
        }
        steps.append(entry)
        try:
            self.transport.write_output(payload)
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            raise

    def _fail(self, operation: str, requested: dict[str, Any], steps: list[dict[str, Any]],
              exc: BaseException) -> NativeRgbOperationError:
        result = self._record({
            "ok": False, "operation": operation, "requested": requested, "steps": steps,
            "error": f"{type(exc).__name__}: {exc}", "volatile": True,
            "nvram_saved": False, "hardware_error": not isinstance(exc, proto.RgbProtocolError),
        })
        return NativeRgbOperationError(result["error"], operation=operation,
                                       steps=steps, cause=exc)

    # --- probe / initialization -------------------------------------------

    def probe_firmware(self) -> dict[str, Any]:
        steps: list[dict[str, Any]] = []
        try:
            with self._guard.exclusive():
                resp = self._feature_step(steps, proto.encode_probe(), "firmware probe 0x80")
        except Exception as exc:
            raise self._fail("probe_firmware", {}, steps, exc) from exc
        ok = resp[0] == proto.CMD_PROBE_FW
        self.firmware_response = resp
        result = self._record({
            "ok": bool(ok), "operation": "probe_firmware", "steps": steps,
            "response_hex": resp.hex(), "expected_response_hex": proto.FIRMWARE_PROBE_RESPONSE_HEX,
            "matches_captured_e24_response": resp == proto.FIRMWARE_PROBE_RESPONSE,
            "volatile": True, "nvram_saved": False,
        })
        return result

    def initialize_sequence(self, *, brightness: int = proto.BRIGHTNESS_DEFAULT) -> dict[str, Any]:
        """Captured Windows startup sequence up to the first commit.

        0x80 probe -> 0x1A init -> 0x09 brightness -> 0x12 commit -> zero OUT.
        """
        if brightness not in proto.BRIGHTNESS_LEVELS:
            raise proto.RgbProtocolError("invalid brightness")
        steps: list[dict[str, Any]] = []
        try:
            with self._guard.exclusive():
                resp = self._feature_step(steps, proto.encode_probe(), "firmware probe 0x80")
                if resp[0] != proto.CMD_PROBE_FW:
                    raise proto.RgbProtocolError("unexpected probe response opcode")
                self.firmware_response = resp
                self._feature_write_step(steps, proto.encode_init(), "init 0x1A")
                self._feature_write_step(steps, proto.encode_brightness(brightness), "brightness 0x09")
                self._feature_write_step(steps, proto.encode_commit_normal(), "commit 0x12 normal")
                self._output_step(steps, proto.ZERO_OUTPUT_PAYLOAD, "64-byte zero trigger")
                self.initialized = True
        except Exception as exc:
            raise self._fail("initialize_sequence", {"brightness": brightness}, steps, exc) from exc
        return self._record({
            "ok": True, "operation": "initialize_sequence", "brightness": brightness,
            "steps": steps, "volatile": True, "nvram_saved": False,
        })

    # --- normal effects ---------------------------------------------------

    def _normalize_colors(self, effect: str, colors: Iterable[Iterable[int]] | None) -> list[RGB]:
        spec = proto.EFFECT_SPECS[effect]
        if spec.fixed_palette is not None:
            return list(spec.fixed_palette)
        if spec.key == "music":
            return []
        provided = [_norm_rgb(c) for c in (colors or [])]
        if not provided:
            provided = [(0, 0, 0)]
        if len(provided) > spec.color_slots:
            raise proto.RgbProtocolError(
                f"effect {effect!r} supports at most {spec.color_slots} colour slots")
        while len(provided) < spec.color_slots:
            provided.append((0, 0, 0))
        return provided

    def _validate_effect_parameters(self, effect: str, brightness: int,
                                    speed_code: int, direction_or_mode: int) -> None:
        spec = proto.EFFECT_SPECS[effect]
        if brightness not in proto.BRIGHTNESS_LEVELS:
            raise proto.RgbProtocolError("invalid brightness")
        if speed_code not in proto.SPEED_LEVELS:
            raise proto.RgbProtocolError("invalid speed code")
        if type(direction_or_mode) is not int:
            raise proto.RgbProtocolError("direction/mode must be integer byte")
        if spec.direction_kind == "wave":
            if direction_or_mode not in proto.WAVE_DIRECTION_BY_BYTE:
                raise proto.RgbProtocolError("Wave direction must be 1..4")
        elif spec.direction_kind == "reactive":
            if direction_or_mode not in (0, 1):
                raise proto.RgbProtocolError("mode must be 0 or 1")
        elif spec.direction_kind == "music":
            if direction_or_mode != 0:
                raise proto.RgbProtocolError("Music direction/mode not captured; only 0 supported")
        else:
            if direction_or_mode != 0:
                raise proto.RgbProtocolError(f"effect {effect!r} does not support direction/mode byte")

    def apply_effect(self, effect: str, *, colors: Iterable[Iterable[int]] | None = None,
                     brightness: int = proto.BRIGHTNESS_DEFAULT,
                     speed_code: int = proto.SPEED_DEFAULT,
                     direction_or_mode: int = 0,
                     force_commit: bool | None = None) -> dict[str, Any]:
        effect = proto.normalize_mqtt_effect_name(effect)
        if effect == "usermode":
            raise proto.RgbProtocolError("use apply_usermode() for UserMode/per-key data")
        self._validate_effect_parameters(effect, brightness, speed_code, direction_or_mode)
        spec = proto.EFFECT_SPECS[effect]
        requested_colors = [_norm_rgb(c) for c in (colors or [])]
        transmitted_colors = self._normalize_colors(effect, colors)
        commit_needed = force_commit if force_commit is not None else (self.last_effect != effect)
        steps: list[dict[str, Any]] = []
        requested = {
            "effect": effect, "ui_label": spec.ui_label_de, "mqtt_name": spec.mqtt_name,
            "colors_requested_rgb": [list(c) for c in requested_colors],
            "colors_transmitted_rgb": [list(c) for c in transmitted_colors],
            "brightness": brightness, "speed_code": speed_code,
            "direction_or_mode": direction_or_mode,
            "rainbow_override_applied": spec.fixed_palette is not None and bool(requested_colors),
        }
        try:
            with self._guard.exclusive():
                if commit_needed:
                    self._feature_write_step(steps, proto.encode_commit_normal(), "commit 0x12 normal apply")
                    self._output_step(steps, proto.ZERO_OUTPUT_PAYLOAD, "64-byte zero trigger")
                for idx, rgb in enumerate(transmitted_colors, start=1):
                    self._feature_write_step(steps, proto.encode_color_slot(idx, rgb),
                                             f"colour slot {idx} RGB {rgb}")
                for frame in proto.encode_effect_frames(
                        effect, brightness=brightness, speed_code=speed_code,
                        direction_or_mode=direction_or_mode):
                    self._feature_write_step(steps, frame, f"effect frame {spec.mqtt_name}")
        except Exception as exc:
            raise self._fail("apply_effect", requested, steps, exc) from exc
        self.last_effect = effect
        self.last_config = {
            "effect": effect, "colors": transmitted_colors, "colors_requested": requested_colors,
            "brightness": brightness, "speed_code": speed_code,
            "direction_or_mode": direction_or_mode,
        }
        self.last_usermode = None
        return self._record({
            "ok": True, "operation": "apply_effect", "requested": requested,
            "steps": steps, "volatile": True, "nvram_saved": False,
            "commit_sent": commit_needed,
            "feature_frames": [s["wire_request_hex"] for s in steps
                               if s.get("kind") in ("feature_exchange", "feature_write_only")],
            "output_packets": [s["wire_output_hex"] for s in steps if s["kind"] == "interrupt_out"],
        })

    # --- UserMode / per-key ----------------------------------------------

    def apply_usermode(self, colors: Mapping[int, Iterable[int]] | Iterable[Iterable[int]] | None = None,
                       *, brightness: int = 50, apply_usermode_lut: bool = True) -> dict[str, Any]:
        if brightness not in proto.BRIGHTNESS_LEVELS:
            raise proto.RgbProtocolError("invalid brightness")
        # Normalise requested values and remember whether any exact LUT input was used.
        applied_substitutions: list[dict[str, Any]] = []
        if colors is None:
            req_map: dict[int, RGB] = {}
        elif isinstance(colors, Mapping):
            req_map = {int(k): _norm_rgb(v) for k, v in colors.items()}
        else:
            seq = list(colors)
            if len(seq) > proto.USERMODE_LOGICAL_SLOTS:
                raise proto.RgbProtocolError("at most 126 logical colours")
            req_map = {i: _norm_rgb(v) for i, v in enumerate(seq)}
        for key, rgb in sorted(req_map.items()):
            if not 0 <= key < proto.USERMODE_LOGICAL_SLOTS:
                raise proto.RgbProtocolError("logical ID must be 0..125")
            if apply_usermode_lut and rgb in proto.USERMODE_COLOR_SUBSTITUTIONS:
                applied_substitutions.append({
                    "logical_id": key, "input_rgb": list(rgb),
                    "transmitted_rgb": list(proto.USERMODE_COLOR_SUBSTITUTIONS[rgb]),
                })
        buf = proto.encode_usermode_buffer(req_map, apply_substitutions=apply_usermode_lut)
        packets = proto.split_interrupt_output_packets(buf)
        steps: list[dict[str, Any]] = []
        requested = {
            "effect": "usermode", "brightness": brightness,
            "apply_usermode_lut": bool(apply_usermode_lut),
            "requested_keys": {str(k): list(v) for k, v in sorted(req_map.items())},
            "unmapped_logical_ids_with_colour": sorted(
                k for k, v in req_map.items()
                if proto.is_unmapped_logical_id(k) and any(v)),
            "substitutions_applied": applied_substitutions,
        }
        try:
            with self._guard.exclusive():
                self._feature_write_step(steps, proto.encode_usermode_activation(brightness),
                                         "UserMode activation 08 02 33")
                self._feature_write_step(steps, proto.encode_commit_usermode(),
                                         "UserMode commit 12 00 00 08")
                for idx, pkt in enumerate(packets):
                    self._output_step(steps, pkt, f"UserMode interrupt OUT packet {idx + 1}/8")
        except Exception as exc:
            raise self._fail("apply_usermode", requested, steps, exc) from exc
        self.last_effect = "usermode"
        self.last_usermode = {"colors": req_map, "brightness": brightness,
                              "apply_usermode_lut": apply_usermode_lut}
        self.last_config = None
        return self._record({
            "ok": True, "operation": "apply_usermode", "requested": requested,
            "steps": steps, "volatile": True, "nvram_saved": False,
            "buffer_len": len(buf), "buffer_sha256": hashlib.sha256(buf).hexdigest(),
            "buffer_hex": buf.hex(),
            "output_packet_lengths": [len(p) for p in packets],
            "feature_frames": [s["wire_request_hex"] for s in steps
                               if s.get("kind") in ("feature_exchange", "feature_write_only")],
            "output_packets_sha256": [hashlib.sha256(p).hexdigest() for p in packets],
        })

    # --- brightness / off -------------------------------------------------

    def send_brightness_command(self, brightness: int) -> dict[str, Any]:
        payload = proto.encode_brightness(brightness)
        steps: list[dict[str, Any]] = []
        try:
            with self._guard.exclusive():
                self._feature_write_step(steps, payload, "brightness 0x09")
        except Exception as exc:
            raise self._fail("send_brightness_command", {"brightness": brightness}, steps, exc) from exc
        return self._record({"ok": True, "operation": "send_brightness_command",
                             "brightness": brightness, "steps": steps, "volatile": True,
                             "nvram_saved": False})

    def turn_off(self) -> dict[str, Any]:
        """Inactivity/timer off command captured from Windows: 09 02 00."""
        res = self.send_brightness_command(0)
        res["operation"] = "turn_off"
        res["off_command"] = proto.encode_brightness(0).hex()
        return res

    def set_brightness(self, brightness: int) -> dict[str, Any]:
        if brightness not in proto.BRIGHTNESS_LEVELS:
            raise proto.RgbProtocolError("invalid brightness")
        if brightness == 0:
            return self.turn_off()
        if self.last_effect == "usermode" and self.last_usermode:
            return self.apply_usermode(self.last_usermode["colors"], brightness=brightness,
                                       apply_usermode_lut=self.last_usermode["apply_usermode_lut"])
        if self.last_effect and self.last_effect != "usermode" and self.last_config:
            cfg = self.last_config
            return self.apply_effect(self.last_effect, colors=cfg["colors_requested"],
                                     brightness=brightness, speed_code=cfg["speed_code"],
                                     direction_or_mode=cfg["direction_or_mode"],
                                     force_commit=False)
        return self.send_brightness_command(brightness)

    # --- music row protocol -----------------------------------------------

    def send_music_row(self, row_index: int, row_payload: bytes) -> dict[str, Any]:
        """Select logical row RR (0..5) with 0x26 and send its 64-byte planar pixels."""
        index_payload = proto.encode_row_index_26(row_index)
        payload = bytes(row_payload)
        pixels = proto.decode_row_payload(payload)  # validates len 64 + pad + layout
        steps: list[dict[str, Any]] = []
        try:
            with self._guard.exclusive():
                # Verified Windows capture submits SET_REPORT only for 0x26 RR,
                # followed immediately by the 64-byte planar row OUT payload.
                self._feature_write_step(steps, index_payload,
                                         f"music row index {row_index} (SET only)")
                self._output_step(steps, payload,
                                  f"music row {row_index} 64-byte planar RGB payload")
        except Exception as exc:
            raise self._fail("send_music_row", {"row_index": row_index,
                                                "row_payload_hex": payload.hex()},
                             steps, exc) from exc
        return self._record({"ok": True, "operation": "send_music_row",
                             "row_index": row_index, "row_payload_hex": payload.hex(),
                             "row_pixels_rgb": [list(p) for p in pixels],
                             "steps": steps, "volatile": True,
                             "nvram_saved": False,
                             "get_report_sent": False})

    # --- profiles ---------------------------------------------------------

    def apply_profile(self, profile: RgbNativeProfile) -> dict[str, Any]:
        profile.validate()
        if profile.effect == "usermode":
            return self.apply_usermode(profile.usermode_colors, brightness=profile.brightness,
                                       apply_usermode_lut=profile.apply_usermode_lut)
        return self.apply_effect(profile.effect, colors=profile.colors,
                                 brightness=profile.brightness, speed_code=profile.speed_code,
                                 direction_or_mode=profile.direction_or_mode)

    def current_profile(self, name: str = "current") -> RgbNativeProfile:
        if self.last_effect == "usermode" and self.last_usermode:
            return RgbNativeProfile(
                name=name, effect="usermode", brightness=self.last_usermode["brightness"],
                usermode_colors=dict(self.last_usermode["colors"]),
                apply_usermode_lut=self.last_usermode["apply_usermode_lut"],
            ).validate()
        if self.last_effect and self.last_config:
            cfg = self.last_config
            return RgbNativeProfile(
                name=name, effect=self.last_effect,
                colors=list(cfg["colors_requested"] or cfg["colors"]),
                brightness=cfg["brightness"], speed_code=cfg["speed_code"],
                direction_or_mode=cfg["direction_or_mode"],
            ).validate()
        return RgbNativeProfile(name=name).validate()
