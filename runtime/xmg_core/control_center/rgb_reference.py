# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Modular volatile-only ITE 8291 RGB reference backend (offline only).

No hidraw/USB/device access is implemented here; transports are injected.
Strict device identification and capability discovery are required. NVRAM
save is never available. Only the 0x09 brightness levels physically exercised
on the reference XMG (0 and 8, existing-colour brightness) are marked
physically verified; all other brightness levels, effects/colors and row/
per-key operations are protocol-only/unverified and require separate review.
"""
from __future__ import annotations

from dataclasses import dataclass
import threading
import weakref
from typing import Any, Protocol

from xmg_core import ite_protocol as proto


class RgbError(RuntimeError):
    code = "rgb_reference_error"


class RgbUnsupportedDevice(RgbError):
    code = "unsupported_device"


class RgbUnverifiedOperation(RgbError):
    code = "unverified_operation_requires_experimental_ack"


class RgbNvramSaveProhibited(RgbError):
    code = "nvram_save_prohibited"


class RgbBrightnessVerificationError(RgbError):
    code = "brightness_readback_not_verified"


class RgbBusyError(RgbError):
    code = "rgb_device_busy"


class RgbProtocolError(RgbError):
    code = "rgb_protocol_framing_error"


class RgbOwnershipGuardRequired(RgbError):
    code = "explicit_shared_ownership_guard_required"


class RgbOwnershipGuard:
    """In-process exclusive adapter ownership; never detaches kernel drivers.

    Hold ownership across an entire multi-exchange operation (observe/write/
    rollback sequence), not per exchange.  Share one guard per physical
    transport/device; backends constructed around the same transport reuse a
    shared guard automatically.
    """
    def __init__(self) -> None:
        import threading
        self._lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._owner: str | None = None
        self.kernel_driver_detach_attempted = False

    def acquire(self, owner: str = "rgb-service") -> None:
        if not self._lock.acquire(blocking=False):
            raise RgbBusyError("another RGB owner is active")
        with self._state_lock:
            self._owner = owner

    def release(self, owner: str = "rgb-service") -> None:
        with self._state_lock:
            if self._owner != owner:
                raise RgbError("ownership release by non-owner")
            self._owner = None
            self._lock.release()

    def exclusive(self, owner: str = "rgb-reference-operation"):
        import contextlib
        @contextlib.contextmanager
        def cm():
            self.acquire(owner)
            try:
                yield self
            finally:
                # Release errors must propagate, never be silently swallowed.
                self.release(owner)
        return cm()

    @property
    def owner(self) -> str | None:
        with self._state_lock:
            return self._owner

    def __enter__(self):
        self.acquire("rgb-service")
        return self

    def __exit__(self, exc_type, exc, tb):
        self.release("rgb-service")
        return False


_GUARD_REGISTRY_LOCK = threading.Lock()
_GUARD_REGISTRY = weakref.WeakKeyDictionary()


def shared_guard_for(transport: Any) -> RgbOwnershipGuard:
    """Return a shared guard keyed by stable physical device key.

    Transports may implement ``ownership_key()`` returning the underlying
    device object/stable weakrefable identity (hidraw adapter does this). If no
    weakrefable key is available, construction fails closed and the caller must
    pass one explicit shared RgbOwnershipGuard. This is in-process exclusion
    only, not cross-process/daemon ownership.
    """
    key_fn = getattr(transport, "ownership_key", None)
    key = key_fn() if callable(key_fn) else transport
    with _GUARD_REGISTRY_LOCK:
        try:
            weakref.ref(key)
            guard = _GUARD_REGISTRY.get(key)
            if guard is None:
                guard = RgbOwnershipGuard()
                _GUARD_REGISTRY[key] = guard
            return guard
        except TypeError as exc:
            raise RgbOwnershipGuardRequired(
                "transport has no weakrefable device key; pass explicit shared guard") from exc


@dataclass
class RgbDesiredState:
    """Volatile desired state; never persisted or automatically applied."""
    brightness: int | None = None
    color_slot: int | None = None
    rgb: tuple[int, int, int] | None = None
    effect: str | None = None
    persistence_requested: bool = False

    def validate(self) -> "RgbDesiredState":
        if self.persistence_requested:
            raise RgbNvramSaveProhibited("persistent RGB desired state is prohibited")
        if self.brightness is not None and self.brightness not in proto.VERIFIED_BRIGHTNESS_VALUES:
            raise RgbUnverifiedOperation("only brightness 0/8 physically exercised")
        if self.effect is not None and self.effect != "static":
            raise RgbUnverifiedOperation("only static effect code is modeled")
        if self.color_slot is not None and not (1 <= self.color_slot <= 8):
            raise ValueError("color slot must be 1..8")
        if self.rgb is not None:
            if (not isinstance(self.rgb, tuple) or len(self.rgb) != 3
                    or any(type(v) is not int or not (0 <= v <= 255) for v in self.rgb)):
                raise ValueError("rgb triplet 0..255 required")
        return self


@dataclass(frozen=True)
class RgbDeviceIdentity:
    vendor_id: int
    product_id: int
    usage_page: int
    feature_report_len: int
    data_report_len: int
    numbered_reports: bool = False
    separate_feature_data_reports: bool = True


REFERENCE_IDENTITY = RgbDeviceIdentity(
    vendor_id=proto.ITE_USB_VID, product_id=proto.LOCAL_TARGET_PID,
    usage_page=proto.EXPECTED_USAGE_PAGE,
    feature_report_len=proto.FEATURE_REPORT_LEN,
    data_report_len=proto.DATA_REPORT_LEN,
)


def validate_identity(identity: Any) -> RgbDeviceIdentity:
    if not isinstance(identity, RgbDeviceIdentity):
        raise RgbUnsupportedDevice("device identity unavailable")
    if (identity.vendor_id, identity.product_id) != (proto.ITE_USB_VID, proto.LOCAL_TARGET_PID):
        raise RgbUnsupportedDevice(
            f"USB ID {identity.vendor_id:04x}:{identity.product_id:04x} not reference 048d:600b")
    if identity.usage_page != proto.EXPECTED_USAGE_PAGE:
        raise RgbUnsupportedDevice("unexpected HID usage page")
    if identity.feature_report_len != proto.FEATURE_REPORT_LEN:
        raise RgbUnsupportedDevice("unexpected feature report length")
    if identity.data_report_len != proto.DATA_REPORT_LEN:
        raise RgbUnsupportedDevice("unexpected data report length")
    if identity.numbered_reports:
        raise RgbUnsupportedDevice("numbered HID reports are not accepted")
    if not identity.separate_feature_data_reports:
        raise RgbUnsupportedDevice("separate feature and data reports are required")
    return identity


class RgbTransport(Protocol):
    def device_identity(self) -> RgbDeviceIdentity: ...
    def exchange_feature(self, payload: bytes) -> bytes: ...


class MockRgbTransport:
    """Offline mock transport with explicit call log and scripted responses."""
    def __init__(self, identity: RgbDeviceIdentity | None = REFERENCE_IDENTITY,
                 response: bytes | None = None,
                 responses: list[bytes] | None = None,
                 fail_on_call: int | None = None) -> None:
        self.identity = identity
        self.response = bytes([
            proto.CMD_GET_EFFECT, 0x01, 0x01, 0x00, 0x08, 0x00, 0x00, 0x00]) \
            if response is None else bytes(response)
        self.responses = list(responses) if responses is not None else None
        self.fail_on_call = fail_on_call
        self.calls: list[bytes] = []

    def device_identity(self) -> RgbDeviceIdentity:
        if self.identity is None:
            raise RgbUnsupportedDevice("no HID descriptor identity")
        return self.identity

    def exchange_feature(self, payload: bytes) -> bytes:
        if len(payload) != proto.FEATURE_REPORT_LEN:
            raise ValueError("feature payload must be 8 bytes")
        self.calls.append(bytes(payload))
        if self.fail_on_call is not None and len(self.calls) == self.fail_on_call:
            raise OSError("injected HID feature exchange error")
        if self.responses is not None:
            if not self.responses:
                raise OSError("scripted response queue exhausted")
            return self.responses.pop(0)
        return self.response


class RgbReferenceBackend:
    """Capability-gated volatile reference backend; no persistence/NVRAM."""

    def __init__(self, transport: RgbTransport,
                 ownership_guard: RgbOwnershipGuard | None = None) -> None:
        self._transport = transport
        self._identity = validate_identity(transport.device_identity())
        self._guard = ownership_guard or shared_guard_for(transport)
        self.desired = RgbDesiredState()

    def _check_identity_unlocked(self) -> None:
        current = validate_identity(self._transport.device_identity())
        if current != self._identity:
            raise RgbUnsupportedDevice("device identity changed since open")

    def capabilities(self) -> dict[str, Any]:
        return {
            "device": {"vendor_id": f"0x{self._identity.vendor_id:04x}",
                       "product_id": f"0x{self._identity.product_id:04x}",
                       "usage_page": f"0x{self._identity.usage_page:04x}",
                       "feature_report_len": self._identity.feature_report_len,
                       "data_report_len": self._identity.data_report_len},
            "supported_volatile_operations": {
                "observe_0x88": {"encoding": "protocol_verified_offline",
                                 "read_only": True},
                "set_brightness_0x09": {
                    "encoding": "protocol_verified_offline",
                    "physically_exercised_values": list(proto.VERIFIED_BRIGHTNESS_VALUES),
                    "reconstructed_unverified_values": [v for v in proto.RECONSTRUCTED_BRIGHTNESS_VALUES
                                                       if v not in proto.VERIFIED_BRIGHTNESS_VALUES],
                    "other_values_allowed": False},
                "static_effect_0x08": {
                    "encoding": "protocol_only_unverified",
                    "requires_experimental_ack": True,
                    "save_to_nvram_allowed": False},
                "color_slot_0x14": {
                    "encoding": "protocol_only_unverified",
                    "physical_color_limits_verified": False},
                "per_key_rows_0x12_0x16": {
                    "encoding": "protocol_only_unverified",
                    "backend_write_enabled": False},
            },
            "nvram_save_supported": False,
            "persistent_configuration_supported": False,
            "effect_names_known": sorted(proto.ITE_EFFECTS),
            "effect_codes_known": sorted(proto.ITE_EFFECTS.values()),
            "supported_effects": ["static"],
            "protocol_only_unverified_effects": sorted(set(proto.ITE_EFFECTS) - {"static", "unknown"}),
            "transport_mode": "injected_hid_feature_report_reference_no_kernel_detach",
            "kernel_driver_detach_supported": False,
            "automatic_suspend_resume_restore_enabled": False,
            "physical_verification_status": "brightness_0_8_only_existing_colour",
        }

    def _feature_unlocked(self, payload: bytes) -> bytes:
        if len(payload) != proto.FEATURE_REPORT_LEN:
            raise RgbProtocolError("feature payload must be exactly 8 bytes")
        raw = self._transport.exchange_feature(payload)
        if not isinstance(raw, (bytes, bytearray)):
            raise RgbProtocolError("transport returned non-bytes feature response")
        raw = bytes(raw)
        if len(raw) != proto.FEATURE_REPORT_LEN:
            raise RgbProtocolError(
                f"feature response must be exactly 8-byte payload, got {len(raw)}")
        return raw

    def _observe_unlocked(self) -> dict[str, Any]:
        payload = proto.encode_get_effect()
        raw = self._feature_unlocked(payload)
        if raw[0] != proto.CMD_GET_EFFECT:
            raise RgbProtocolError(
                f"observe response opcode 0x{raw[0]:02x} != 0x{proto.CMD_GET_EFFECT:02x}")
        decoded = proto.decode_effect_state(raw)
        return {"ok": True, "payload_hex": payload.hex(),
                "response_hex": raw.hex(),
                "response_framing": "raw_8_byte_payload_no_hidraw_report_id",
                "decoded": decoded,
                "mapping_status": "opcode echo 0x88 and exact 8-byte framing validated; byte4 brightness consistent"}

    def observe(self) -> dict[str, Any]:
        with self._guard.exclusive():
            self._check_identity_unlocked()
            return self._observe_unlocked()

    def set_brightness_verified(self, brightness: int, *,
                                require_before: int | None = None,
                                rollback_target: int | None = None,
                                allowed_before_values: tuple[int, ...] = proto.VERIFIED_BRIGHTNESS_VALUES,
                                allowed_original_values: tuple[int, ...] = proto.VERIFIED_BRIGHTNESS_VALUES,
                                allowed_target_values: tuple[int, ...] | None = None) -> dict[str, Any]:
        """Set physically write-verified brightness (0/8 default).

        ``allowed_before_values``/``allowed_original_values`` allow the reviewed
        Stage B0 runner to accept the observed original raw36 and roll back to
        it; transports still enforce the exact per-stage frame whitelist.
        """
        allowed_targets = (proto.VERIFIED_BRIGHTNESS_VALUES if allowed_target_values is None
                           else tuple(allowed_target_values))
        if type(brightness) is not int or brightness not in allowed_targets:
            raise RgbUnverifiedOperation(
                "brightness target not in reviewed stage allowed target values")
        if type(require_before) is not None and require_before is not None:
            if type(require_before) is not int or require_before not in allowed_before_values:
                raise RgbUnverifiedOperation("require_before value not allowed for stage")
        if rollback_target is not None and (type(rollback_target) is not int
                                            or rollback_target not in allowed_original_values):
            raise RgbUnverifiedOperation("rollback_target value not allowed for stage")
        payload = proto.encode_set_brightness(brightness)
        with self._guard.exclusive():
            self._check_identity_unlocked()
            before = self._observe_unlocked()
            before_b = before["decoded"].get("brightness")
            if require_before is not None and before_b != require_before:
                raise RgbBrightnessVerificationError(
                    f"pre-write brightness {before_b!r} != required {require_before}; no write")
            rollback_goal = rollback_target if rollback_target is not None else before_b
            try:
                raw = self._feature_unlocked(payload)
            except Exception as exc:
                rollback = self._rollback_brightness_unlocked(rollback_goal, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"brightness write failed; rollback_to={rollback_goal} rollback={rollback}") from exc
            try:
                after = self._observe_unlocked()
            except Exception as exc:
                rollback = self._rollback_brightness_unlocked(rollback_goal, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"post-write observe failed; rollback_to={rollback_goal} rollback={rollback}") from exc
            after_b = after["decoded"].get("brightness")
            if after_b != brightness:
                rollback = self._rollback_brightness_unlocked(rollback_goal, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"brightness readback {after_b!r} != requested {brightness}; "
                    f"rollback_to={rollback_goal} rollback={rollback}")
            return {"ok": True, "volatile": True, "nvram_saved": False,
                    "payload_hex": payload.hex(), "brightness_requested": brightness,
                    "before": before_b, "after": after_b,
                    "before_response_hex": before["response_hex"],
                    "after_response_hex": after["response_hex"],
                    "rollback_target": rollback_goal, "rollback_performed": False,
                    "response_hex": raw.hex()}

    def restore_original_brightness_verified(self, original: int, *,
                                             require_before: int | None = None,
                                             allowed_original_values: tuple[int, ...] = (0, 8, 36),
                                             allowed_before_values: tuple[int, ...] = proto.VERIFIED_BRIGHTNESS_VALUES) -> dict[str, Any]:
        """Restore an observed original brightness (Stage B0 allows raw36).

        Only the transport's reviewed Stage B0 profile permits the raw36 frame;
        Stage A transports reject it before ioctl. Restoration still verifies
        pre-state, post-readback and rolls back only to ``original``.
        """
        if type(original) is not int or original not in allowed_original_values:
            raise RgbUnverifiedOperation("original brightness not allowed for stage")
        if require_before is not None and (type(require_before) is not int
                                           or require_before not in tuple(allowed_before_values)):
            raise RgbUnverifiedOperation("require_before value not allowed for stage")
        payload = proto.encode_set_brightness(original)
        with self._guard.exclusive():
            self._check_identity_unlocked()
            before = self._observe_unlocked()
            before_b = before["decoded"].get("brightness")
            if require_before is not None and before_b != require_before:
                raise RgbBrightnessVerificationError(
                    f"pre-write brightness {before_b!r} != required {require_before}; no write")
            try:
                raw = self._feature_unlocked(payload)
            except Exception as exc:
                rollback = self._rollback_brightness_unlocked(original, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"restore write failed; rollback_to={original} rollback={rollback}") from exc
            try:
                after = self._observe_unlocked()
            except Exception as exc:
                rollback = self._rollback_brightness_unlocked(original, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"post-restore observe failed; rollback_to={original} rollback={rollback}") from exc
            after_b = after["decoded"].get("brightness")
            if after_b != original:
                rollback = self._rollback_brightness_unlocked(original, allowed_original_values)
                raise RgbBrightnessVerificationError(
                    f"restore readback {after_b!r} != original {original}; rollback={rollback}")
            return {"ok": True, "volatile": True, "nvram_saved": False,
                    "payload_hex": payload.hex(), "brightness_requested": original,
                    "before": before_b, "after": after_b,
                    "before_response_hex": before["response_hex"],
                    "after_response_hex": after["response_hex"],
                    "rollback_target": original, "rollback_performed": False,
                    "response_hex": raw.hex()}

    def _rollback_brightness_unlocked(self, previous: Any,
                                      allowed_values: tuple[int, ...] = proto.VERIFIED_BRIGHTNESS_VALUES) -> str:
        if type(previous) is not int or previous not in allowed_values:
            return "not_attempted_unknown_previous_value"
        try:
            self._feature_unlocked(proto.encode_set_brightness(previous))
        except Exception:
            return "write_failed"
        try:
            state = self._observe_unlocked()
        except Exception:
            return "write_attempted_readback_failed"
        return ("verified" if state["decoded"].get("brightness") == previous
                else "readback_mismatch")

    def build_static_effect_payload(self, *, effect: str = "static",
                                    brightness: int = 8, speed: int = 0,
                                    color_num: int = 0,
                                    power_on: bool = True) -> bytes:
        if effect not in ("static",):
            raise RgbUnverifiedOperation("only static effect code is modeled")
        if brightness not in proto.RECONSTRUCTED_BRIGHTNESS_VALUES:
            raise ValueError("brightness is not a known brightness value")
        # save is hard-wired False: this backend can never persist to NVRAM.
        return proto.encode_set_effect(
            proto.ITE_EFFECTS[effect], speed, brightness,
            power_on=power_on, color_num=color_num, save=False)

    def apply_static_effect_unverified(self, *, brightness: int = 8,
                                       speed: int = 0,
                                       experimental_ack: bool) -> dict[str, Any]:
        if experimental_ack is not True:
            raise RgbUnverifiedOperation(
                "static effect/color writes are protocol-only unverified; explicit ack required")
        if brightness not in proto.RECONSTRUCTED_BRIGHTNESS_VALUES:
            raise ValueError("unsupported brightness")
        if brightness not in proto.VERIFIED_BRIGHTNESS_VALUES:
            raise RgbUnverifiedOperation(
                "only brightness 0/8 is physically exercised; other static levels unverified")
        payload = self.build_static_effect_payload(brightness=brightness, speed=speed)
        with self._guard.exclusive():
            self._check_identity_unlocked()
            raw = self._feature_unlocked(payload)
        return {"ok": True, "volatile": True, "nvram_saved": False,
                "physical_verification": "unverified_static_effect_encoding",
                "payload_hex": payload.hex(), "response_hex": raw.hex()}

    @staticmethod
    def build_color_payload(color_num: int, red: int, green: int, blue: int) -> bytes:
        return proto.encode_set_color(color_num, red, green, blue)

    @staticmethod
    def build_row_payload(colors) -> bytes:
        return proto.encode_row_payload(colors)

    def set_desired_state(self, state: RgbDesiredState) -> dict[str, Any]:
        if not isinstance(state, RgbDesiredState):
            raise ValueError("RgbDesiredState required")
        state.validate()
        self.desired = RgbDesiredState(
            brightness=state.brightness, color_slot=state.color_slot,
            rgb=state.rgb, effect=state.effect,
            persistence_requested=state.persistence_requested)
        return {"desired_recorded": True, "applied": False,
                "persistent": False, "nvram_saved": False,
                "code": "volatile_desired_only_not_applied"}

    def apply_static_color_unverified(self, *, color_slot: int,
                                      red: int, green: int, blue: int,
                                      experimental_ack: bool) -> dict[str, Any]:
        if experimental_ack is not True:
            raise RgbUnverifiedOperation(
                "static color writes are protocol-only unverified; explicit ack required")
        payload = self.build_color_payload(color_slot, red, green, blue)
        with self._guard.exclusive():
            self._check_identity_unlocked()
            raw = self._feature_unlocked(payload)
        return {"ok": True, "volatile": True, "nvram_saved": False,
                "physical_verification": "unverified_color_slot_encoding",
                "payload_hex": payload.hex(),
                "readback_verification": "not_available_for_color_slot",
                "response_hex": raw.hex()}

    def on_suspend(self) -> dict[str, Any]:
        return {"state": "suspended", "volatile_state_presumed_lost": True,
                "automatic_restore_enabled": False, "writes_performed": 0}

    def on_resume(self, observed_brightness: int | None = None,
                  observed_color_slot: int | None = None,
                  observed_rgb: tuple[int, int, int] | None = None,
                  observed_effect: str | None = None) -> dict[str, Any]:
        mismatches = []
        if self.desired.brightness is not None and observed_brightness != self.desired.brightness:
            mismatches.append("brightness")
        if self.desired.color_slot is not None and observed_color_slot != self.desired.color_slot:
            mismatches.append("color_slot")
        if self.desired.rgb is not None and observed_rgb != self.desired.rgb:
            mismatches.append("rgb")
        if self.desired.effect is not None and observed_effect != self.desired.effect:
            mismatches.append("effect")
        return {"state": "resumed", "writes_performed": 0,
                "automatic_restore_enabled": False,
                "desired_state_reapplication_required": bool(mismatches),
                "mismatched_desired_fields": mismatches,
                "policy": "no_automatic_hid_write_until_separately_qualified"}

    @staticmethod
    def save_to_nvram(*args, **kwargs):
        raise RgbNvramSaveProhibited("NVRAM save is prohibited in this project")
