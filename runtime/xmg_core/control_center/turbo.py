# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""CPU Turbo enable/disable privileged transaction controller.

Unprivileged service/API code uses a typed TurboClient (status/set_enabled);
it never receives a backend or raw write method. The full transaction
(capability check, global operation lock, before snapshot, write, readback,
after snapshot, desired-save) executes inside the privileged helper side.
No automatic CPU configuration change occurs on startup/shutdown.
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
import math
import re
from typing import Any, Protocol

from xmg_core.battery_op_lock import operation_lock, OPERATION_LOCK_FILE
from .settings import DesiredSettingsError

NO_TURBO_TARGET_ENABLED = "0"
NO_TURBO_TARGET_DISABLED = "1"


class TurboControlError(RuntimeError):
    code = "turbo_error"

    def __init__(self, message: str, *, wrote: bool = False,
                 hardware_may_have_changed: bool = False,
                 observed_after_raw: str | None = None) -> None:
        super().__init__(message)
        self.wrote = bool(wrote)
        self.hardware_may_have_changed = bool(hardware_may_have_changed or wrote)
        self.observed_after_raw = observed_after_raw


class TurboCapabilityError(TurboControlError):
    code = "capability_unavailable"


class TurboOperationLockedError(TurboControlError):
    code = "operation_lock_unavailable"


class TurboReadError(TurboControlError):
    code = "hardware_read_error"


class TurboWriteError(TurboControlError):
    code = "hardware_write_error"


class TurboPrivilegeError(TurboWriteError):
    code = "privilege_denied"


class TurboVerificationError(TurboControlError):
    code = "readback_verification_failed"


class TurboConfigInvariantError(TurboControlError):
    code = "unrelated_cpu_configuration_changed"


class TurboBackend(Protocol):
    def read_no_turbo(self) -> str: ...
    def write_no_turbo(self, value: str) -> None: ...
    def snapshot_cpu_settings(self) -> dict[str, Any]: ...
    def read_intel_pstate_status(self) -> str | None: ...


class TurboClient(Protocol):
    """Typed unprivileged boundary exposed to ControlCenterService/GUI."""
    def status(self) -> dict[str, Any]: ...
    def set_enabled(self, enabled: bool) -> dict[str, Any]: ...


@dataclass(frozen=True)
class TurboCapability:
    supported: bool
    reason: str | None
    interface: str = "linux:intel_pstate/no_turbo"
    read_only: bool = False
    write_requires_privileged_helper: bool = True


def _parse_no_turbo(raw: Any) -> int | None:
    if not isinstance(raw, str):
        return None
    s = raw.strip()
    if s not in ("0", "1"):
        return None
    return int(s)


_CPU_MAX_FREQ_KEY_RE = re.compile(r"^cpu(?:0|[1-9][0-9]*)\.scaling_max_freq$")
_CPU_SETTING_KEY_RE = re.compile(
    r"^cpu(?:0|[1-9][0-9]*)\.(?:governor|epp|scaling_max_freq|scaling_min_freq)$")
_STATIC_SETTING_KEYS = frozenset({
    "intel_pstate.max_perf_pct", "intel_pstate.min_perf_pct",
    "intel_pstate.hwp_dynamic_boost", "intel_pstate.status",
    "platform_profile",
})
SUPPORTED_HARDWARE_FINGERPRINTS = frozenset({
    ("XMG FUSION (E24)", "XFU15E24", "NB02", "GM5IXxA", "N.1.07A08",
     "11/06/2024", "1.23", "SchenkerTechnologiesGmbH"),
})
_FINGERPRINT_FIELDS = ("product_name", "product_sku", "board_vendor",
                       "board_name", "bios_version", "bios_date",
                       "ec_firmware_release", "sys_vendor")


def _valid_snapshot_key(key: Any) -> bool:
    if not isinstance(key, str):
        return False
    if key in _STATIC_SETTING_KEYS:
        return True
    return _CPU_SETTING_KEY_RE.match(key) is not None


def _valid_snapshot_entry(entry: Any) -> bool:
    if not isinstance(entry, dict) or set(entry) != {"value", "error"}:
        return False
    val, err = entry.get("value"), entry.get("error")
    if val is not None and not isinstance(val, str):
        return False
    if err is not None and not isinstance(err, str):
        return False
    return True


_REQUIRED_STATIC_KEYS = frozenset({
    "intel_pstate.max_perf_pct", "intel_pstate.min_perf_pct",
    "intel_pstate.hwp_dynamic_boost", "intel_pstate.status",
})
_REQUIRED_CPU_SUFFIXES = ("governor", "epp", "scaling_max_freq", "scaling_min_freq")


def _validate_snapshot_schema(snap: Any) -> str | None:
    if not isinstance(snap, dict) or not snap:
        return "invalid_snapshot"
    if not all(_valid_snapshot_key(k) and _valid_snapshot_entry(v)
               for k, v in snap.items()):
        return "invalid_snapshot_schema"
    if not _REQUIRED_STATIC_KEYS.issubset(snap):
        return "invalid_snapshot_missing_static_field"
    cpu_ids = set()
    for key, entry in snap.items():
        if key == "platform_profile":
            if entry.get("error") is not None:
                if entry.get("error") != "missing":
                    return "invalid_snapshot_platform_profile_error"
                continue
            val = entry.get("value")
            if not isinstance(val, str) or not val:
                return "invalid_snapshot_platform_profile_value"
            continue
        if entry.get("error") is not None:
            return "invalid_snapshot_unreadable_required_field"
        val = entry.get("value")
        if not isinstance(val, str) or not val:
            return "invalid_snapshot_invalid_required_value"
        m = re.match(r"^(cpu(?:0|[1-9][0-9]*))\.(governor|epp|scaling_max_freq|scaling_min_freq)$", key)
        if m:
            cpu_ids.add(m.group(1))
    if not cpu_ids:
        return "invalid_snapshot_missing_cpu_fields"
    for cpu in cpu_ids:
        for suffix in _REQUIRED_CPU_SUFFIXES:
            if f"{cpu}.{suffix}" not in snap:
                return "invalid_snapshot_incomplete_cpu_fields"
    return None


def validate_snapshot_schema(snapshot: Any) -> str | None:
    """Public read-only schema/completeness check for CPU snapshots."""
    return _validate_snapshot_schema(snapshot)


def _snapshot_entry_int(entry: Any) -> int | None:
    if not _valid_snapshot_entry(entry) or entry.get("error") is not None:
        return None
    val = entry.get("value")
    if not isinstance(val, str) or not val or not val.isascii() or not val.isdigit():
        return None
    return int(val, 10)


def _fingerprint_tuple(raw: Any) -> tuple[str, ...] | None:
    if not isinstance(raw, dict) or raw.get("available") is not True:
        return None
    vals = raw.get("values")
    if not isinstance(vals, dict):
        return None
    out = []
    for field in _FINGERPRINT_FIELDS:
        v = vals.get(field)
        if not isinstance(v, str) or not v.strip():
            return None
        out.append(v.strip())
    return tuple(out)


def classify_snapshot_changes(before: dict[str, Any],
                              after: dict[str, Any], *,
                              no_turbo_changed: bool,
                              requested_enabled: bool) -> dict[str, Any]:
    """Classify CPU-setting snapshot delta without weakening invariants.

    Only ``*.scaling_max_freq`` may legitimately be recomputed by intel_pstate
    as a consequence of an actual no_turbo transition, and only in the
    direction consistent with enabling (>=) or disabling (<=) Turbo. Every
    other field, and every change when no write occurred, remains a strict
    invariant violation. Unknown/unparseable values never qualify.
    """
    if not isinstance(before, dict) or not isinstance(after, dict):
        return {"ok": False, "reason": "invalid_snapshot"}
    schema_err = _validate_snapshot_schema(before)
    if schema_err:
        return {"ok": False, "reason": schema_err}
    schema_err = _validate_snapshot_schema(after)
    if schema_err:
        return {"ok": False, "reason": schema_err}
    if set(before) != set(after):
        return {"ok": False, "reason": "snapshot_field_set_changed"}
    owned_changes: list[str] = []
    derived_changes: list[dict[str, Any]] = []
    for key in sorted(before):
        if before[key] == after[key]:
            continue
        if no_turbo_changed and _CPU_MAX_FREQ_KEY_RE.match(key):
            old = _snapshot_entry_int(before[key])
            new = _snapshot_entry_int(after[key])
            if old is not None and new is not None and new != old:
                direction_ok = (new >= old) if requested_enabled else (new <= old)
                if direction_ok:
                    derived_changes.append({"key": key, "before": old, "after": new,
                                            "classification": "kernel_derived_scaling_max_freq"})
                    continue
        owned_changes.append(key)
    return {"ok": not owned_changes, "reason": (None if not owned_changes
                                               else "unrelated_cpu_settings_changed"),
            "owned_changes": owned_changes,
            "kernel_derived_changes": derived_changes}


class TurboOperationSession:
    """Holds the global hardware-operation lock across multiple Turbo steps.

    Used by the bounded physical validation runner so disable, observation
    and restoration occur under one lock acquisition. Public service calls
    keep using TurboController.set_enabled (which acquires and releases its
    own lock for a single transaction).
    """
    def __init__(self, controller: "TurboController", lock_cm) -> None:
        self._controller = controller
        self._lock_cm = lock_cm
        self._closed = False
        self._entered = False

    def __enter__(self) -> "TurboOperationSession":
        if self._entered:
            raise TurboControlError("operation session already entered")
        self._entered = True
        try:
            acquired = self._lock_cm.__enter__()
        except Exception as exc:
            self._closed = True
            raise TurboOperationLockedError(
                f"cannot acquire operation lock: {type(exc).__name__}") from exc
        if acquired is not True:
            self._closed = True
            try:
                self._lock_cm.__exit__(None, None, None)
            except Exception:
                pass
            raise TurboOperationLockedError(
                "another hardware operation/experiment holds global lock")
        return self

    def set_enabled(self, enabled: bool, *, actor: str = "user") -> dict[str, Any]:
        if self._closed or not self._entered:
            raise TurboControlError("operation session is not active")
        if type(enabled) is not bool:
            raise ValueError("enabled must be bool")
        try:
            return self._controller._do_transaction(enabled, actor)
        except TurboControlError:
            raise
        except Exception as exc:
            raise TurboControlError(
                f"unexpected Turbo transaction failure: {type(exc).__name__}",
                hardware_may_have_changed=True) from exc

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        try:
            self._lock_cm.__exit__(None, None, None)
        except BaseException:
            pass

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


class TurboController:
    def __init__(self, backend: TurboBackend, desired_store,
                 *, lock_path: str = OPERATION_LOCK_FILE,
                 lock_timeout_s: float = 2.0,
                 allow_nondefault_lock: bool = False) -> None:
        if str(lock_path) != OPERATION_LOCK_FILE and not allow_nondefault_lock:
            raise ValueError("non-default operation lock path requires allow_nondefault_lock=True (tests only)")
        self._backend = backend
        self._desired_store = desired_store
        self._lock_path = str(lock_path)
        self._lock_timeout_s = float(lock_timeout_s)
        if not math.isfinite(self._lock_timeout_s) or self._lock_timeout_s < 0:
            raise ValueError("lock_timeout_s must be finite >= 0")
        self.write_attempts = 0

    def _read_raw(self) -> str:
        try:
            raw = self._backend.read_no_turbo()
        except PermissionError as exc:
            raise TurboReadError("cannot read no_turbo: permission denied") from exc
        except OSError as exc:
            raise TurboReadError("cannot read no_turbo: I/O error") from exc
        except Exception as exc:
            raise TurboReadError(
                f"cannot read no_turbo: {type(exc).__name__}") from exc
        if not isinstance(raw, str):
            raise TurboReadError("backend returned non-string no_turbo value")
        return raw

    def _capabilities_locked(self) -> TurboCapability:
        fp_reader = getattr(self._backend, "read_hardware_fingerprint", None)
        if not callable(fp_reader):
            return TurboCapability(False, "hardware fingerprint unavailable")
        try:
            fp_raw = fp_reader()
        except Exception:
            return TurboCapability(False, "hardware fingerprint unavailable")
        fp = _fingerprint_tuple(fp_raw)
        if fp is None:
            return TurboCapability(False, "hardware fingerprint incomplete/unavailable")
        if fp not in SUPPORTED_HARDWARE_FINGERPRINTS:
            return TurboCapability(False, "hardware fingerprint not in verified capability matrix")
        try:
            raw = self._read_raw()
        except TurboControlError as exc:
            return TurboCapability(False, str(exc))
        val = _parse_no_turbo(raw)
        if val is None:
            return TurboCapability(False, f"unsupported no_turbo value: {raw!r}")
        try:
            status = self._backend.read_intel_pstate_status()
        except Exception:
            return TurboCapability(False, "intel_pstate status unavailable")
        if not isinstance(status, str) or status.strip() != "active":
            return TurboCapability(False, f"intel_pstate not active: {status!r}")
        return TurboCapability(True, None)

    def _observe_locked(self) -> dict[str, Any]:
        cap = self._capabilities_locked()
        raw = None
        observed_enabled = None
        error = None
        if cap.supported:
            try:
                raw = self._read_raw()
                v = _parse_no_turbo(raw)
                observed_enabled = None if v is None else (v == 0)
            except TurboControlError as exc:
                error = str(exc)
        try:
            desired = self._desired_store.get_module("turbo")
        except DesiredSettingsError:
            desired = {"error": "desired_settings_unavailable"}
        desired_enabled = (desired.get("desired_enabled")
                           if isinstance(desired, dict) else None)
        return {
            "capability": asdict(cap),
            "observed": {
                "no_turbo_raw": raw,
                "turbo_enabled": observed_enabled,
                "turbo_disabled": (None if observed_enabled is None
                                   else not observed_enabled),
                "error": error,
            },
            "desired": desired,
            "desired_matches_observed": (
                None if observed_enabled is None or not isinstance(desired_enabled, bool)
                else desired_enabled == observed_enabled),
            "automatic_apply_on_startup": False,
        }

    def capabilities(self) -> TurboCapability:
        # Read-only; no write, no lock required. Start-up uses this read path.
        return self._capabilities_locked()

    def observe(self) -> dict[str, Any]:
        return self._observe_locked()

    def startup(self) -> dict[str, Any]:
        return self.observe()

    def shutdown(self) -> dict[str, Any]:
        return {"automatic_cpu_change_performed": False}

    def desired_turbo(self) -> dict[str, Any] | None:
        return self._desired_store.get_module("turbo")

    def _capabilities_for_transaction(self) -> None:
        cap = self._capabilities_locked()
        if not cap.supported:
            raise TurboCapabilityError(cap.reason or "Turbo control unavailable")

    def _do_transaction(self, enabled: bool, actor: str) -> dict[str, Any]:
        self._capabilities_for_transaction()
        before_raw = self._read_raw()
        before_v = _parse_no_turbo(before_raw)
        if before_v is None:
            raise TurboReadError(f"unexpected no_turbo value {before_raw!r}")
        before_enabled = (before_v == 0)
        try:
            cfg_before = self._backend.snapshot_cpu_settings()
        except Exception as exc:
            # Before any write attempt: hardware is unchanged regardless of
            # exception type; do not misreport hardware_may_have_changed.
            raise TurboReadError(
                f"cannot snapshot CPU settings before write: {type(exc).__name__}") from exc
        schema_err = validate_snapshot_schema(cfg_before)
        if schema_err:
            raise TurboReadError(
                f"CPU settings snapshot incomplete before write: {schema_err}")
        wrote = False
        target_raw = (NO_TURBO_TARGET_ENABLED if enabled
                      else NO_TURBO_TARGET_DISABLED)
        if before_enabled != enabled:
            self.write_attempts += 1
            try:
                self._backend.write_no_turbo(target_raw)
            except PermissionError as exc:
                raise TurboPrivilegeError(
                    "privileged helper denied no_turbo write") from exc
            except Exception as exc:
                # A write syscall may fail partially/after hardware change;
                # never imply hardware was unchanged.
                raise TurboWriteError(
                    f"no_turbo write failed: {type(exc).__name__}",
                    wrote=False, hardware_may_have_changed=True) from exc
            wrote = True
        # From here on hardware may already have changed; never misclassify a
        # verification/store failure as a pre-write lock/capability failure.
        try:
            after_raw = self._read_raw()
        except TurboControlError as exc:
            raise TurboVerificationError(
                f"readback after write failed: {exc}",
                wrote=wrote, hardware_may_have_changed=wrote,
                observed_after_raw=None) from exc
        try:
            after_v = _parse_no_turbo(after_raw)
            if after_v is None or (after_v == 0) != enabled:
                raise TurboVerificationError(
                    f"readback mismatch: requested enabled={enabled}, "
                    f"observed raw={after_raw!r}",
                    wrote=wrote, hardware_may_have_changed=wrote,
                    observed_after_raw=after_raw)
            try:
                cfg_after = self._backend.snapshot_cpu_settings()
            except Exception as exc:
                raise TurboVerificationError(
                    "cannot snapshot CPU settings after write/check",
                    wrote=wrote, hardware_may_have_changed=wrote,
                    observed_after_raw=after_raw) from exc
            delta = classify_snapshot_changes(
                cfg_before, cfg_after, no_turbo_changed=(before_enabled != enabled),
                requested_enabled=enabled)
            if not delta["ok"]:
                raise TurboConfigInvariantError(
                    "unrelated CPU/governor/EPP/profile settings changed during request"
                    + (f" ({','.join(delta.get('owned_changes', []))})"
                       if delta.get("owned_changes") else ""),
                    wrote=wrote, hardware_may_have_changed=wrote,
                    observed_after_raw=after_raw)
            desired_value = {"desired_enabled": enabled, "last_actor": str(actor)}
            try:
                self._desired_store.set_module("turbo", desired_value)
            except Exception as exc:
                raise TurboControlError(
                    ("desired store failed after hardware was written/verified"
                     if wrote else
                     "desired store failed; hardware was already at requested target"),
                    wrote=wrote, hardware_may_have_changed=wrote,
                    observed_after_raw=after_raw) from exc
            return {
                "ok": True,
                "changed": wrote,
                "wrote": wrote,
                "hardware_may_have_changed": wrote,
                "requested_enabled": enabled,
                "observed_before_raw": before_raw,
                "observed_after_raw": after_raw,
                "observed_enabled": enabled,
                "unrelated_cpu_settings_preserved": True,
                "snapshot_verification": {
                    "strict_policy": "owned_fields_exact",
                    "kernel_derived_changes": delta["kernel_derived_changes"],
                },
                "desired_saved": desired_value,
                "ec_ownership_involved": False,
            }
        except TurboControlError:
            raise
        except Exception as exc:
            raise TurboControlError(
                f"unexpected failure after write/verification: {type(exc).__name__}",
                wrote=wrote, hardware_may_have_changed=wrote) from exc

    def operation_session(self, *, timeout_s: float | None = None) -> TurboOperationSession:
        """Create a single-lock session for a bounded multi-step transaction."""
        timeout = self._lock_timeout_s if timeout_s is None else float(timeout_s)
        if not math.isfinite(timeout) or timeout < 0:
            raise ValueError("timeout_s must be finite >= 0")
        try:
            lock_cm = operation_lock(self._lock_path, timeout)
        except Exception as exc:
            raise TurboOperationLockedError(
                f"cannot open operation lock: {type(exc).__name__}") from exc
        return TurboOperationSession(self, lock_cm)

    def set_enabled(self, enabled: bool, *, actor: str = "user") -> dict[str, Any]:
        if type(enabled) is not bool:
            raise ValueError("enabled must be bool")
        try:
            lock_cm = operation_lock(self._lock_path, self._lock_timeout_s)
        except Exception as exc:
            raise TurboOperationLockedError(
                f"cannot open operation lock: {type(exc).__name__}") from exc
        try:
            acquired = lock_cm.__enter__()
        except Exception as exc:
            raise TurboOperationLockedError(
                f"cannot acquire operation lock: {type(exc).__name__}") from exc
        if acquired is not True:
            try:
                lock_cm.__exit__(None, None, None)
            except Exception:
                pass
            raise TurboOperationLockedError(
                "another hardware operation/experiment holds global lock")
        try:
            return self._do_transaction(enabled, actor)
        except TurboControlError:
            raise
        except Exception as exc:
            raise TurboControlError(
                f"unexpected Turbo transaction failure: {type(exc).__name__}",
                hardware_may_have_changed=True) from exc
        finally:
            try:
                lock_cm.__exit__(None, None, None)
            except BaseException:
                # Lock release failure must not convert a completed/verified
                # result or a write-state error into a false pre-write error.
                pass
