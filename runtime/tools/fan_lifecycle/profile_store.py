#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Local production profile/store boundary for XMG FAN lifecycle.

Separates userspace-selected profile, runtime-applied kernel state, kernel/EC
retained table and firmware automatic state.  Never writes EC/NVRAM/firmware.
"""
from __future__ import annotations
import hashlib, json, os, tempfile, time
from pathlib import Path
from datetime import datetime, timezone

SCHEMA_KNOWN = "xmg-phase35-known-profile-registry-v1"
SCHEMA_SELECTION = "xmg-fan-profile-selection-v1"
SCHEMA_APPLIED = "xmg-fan-runtime-applied-v1"
SCHEMA_RESUME_REAPPLY = "xmg-fan-resume-reapply-setting-v1"
SCHEMA_RESUME_REAPPLY_STATE = "xmg-fan-resume-reapply-state-v1"
SCHEMA_BOOT_RESTORE = "xmg-fan-boot-restore-v1"
POWER_PROFILE_MODES = ("power-saver", "balanced", "performance")

# Mandatory LCC curve endpoint safety bounds (mirrored in GUI, helper and kernel).
CUSTOM_ANCHOR_DUTY_PCT = 25
CUSTOM_END_DUTY_PCT = 100
CUSTOM_MIN_POINT_GAP_C = 2
CUSTOM_CPU_END_MAX_TEMP_C = 90
CUSTOM_GPU_END_MAX_TEMP_C = 85

class ProfileError(ValueError):
    pass

def utc_now_ms() -> str:
    dt = datetime.now(timezone.utc)
    return dt.strftime("%Y-%m-%dT%H:%M:%S.") + f"{dt.microsecond // 1000:03d}Z"

def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()

def _write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    while view:
        n = os.write(fd, view)
        if n <= 0:
            raise OSError("short write")
        view = view[n:]

def _ensure_dir(path: Path, mode: int = 0o700) -> None:
    path.mkdir(parents=True, exist_ok=True, mode=mode)
    try:
        os.chmod(path, mode)
    except OSError:
        pass

def _atomic_write_json(path: Path, obj: dict) -> None:
    _ensure_dir(path.parent, 0o700)
    payload = (json.dumps(obj, indent=2, sort_keys=True) + "\n").encode()
    fd, tmp = tempfile.mkstemp(prefix=".tmp-", dir=str(path.parent))
    try:
        os.fchmod(fd, 0o600)
        _write_all(fd, payload)
        os.fsync(fd)
        os.close(fd); fd = -1
        os.replace(tmp, path)
        dfd = os.open(str(path.parent), os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(dfd)
        finally:
            os.close(dfd)
    finally:
        if fd >= 0:
            os.close(fd)
        try:
            if os.path.exists(tmp):
                os.unlink(tmp)
        except OSError:
            pass

def _validate_custom_channel(raw: bytes, base: int, max_end_temp: int, name: str) -> int:
    up = list(raw[base:base + 16])
    down = list(raw[base + 0x10:base + 0x20])
    duty = list(raw[base + 0x20:base + 0x30])
    if down[0] != 0 or up[15] != 255:
        raise ProfileError(f"custom {name} curve layout invalid")
    active_last = 0
    for i in range(1, 16):
        if up[i - 1] == 255:
            break
        active_last = i
    if not (1 <= active_last < 15):
        raise ProfileError(f"custom {name} curve active row count invalid")
    if any(v != 255 for v in up[active_last:]) or any(v != 255 for v in down[active_last + 1:]):
        raise ProfileError(f"custom {name} curve sentinel layout invalid")
    entries = up[:active_last]
    for i, entry in enumerate(entries):
        if entry == 0 or entry > 100:
            raise ProfileError(f"custom {name} curve entry temperature invalid")
        if i > 0 and entry < entries[i - 1] + CUSTOM_MIN_POINT_GAP_C:
            raise ProfileError(f"custom {name} curve temperature order/gap invalid")
    for i in range(1, active_last + 1):
        if down[i] == 255 or down[i] > 100 or down[i] > up[i - 1]:
            raise ProfileError(f"custom {name} curve exit temperature invalid")
    for i in range(2, active_last + 1):
        if down[i] < down[i - 1]:
            raise ProfileError(f"custom {name} curve exit temperature order invalid")
    pct = []
    for v in duty:
        if v & 1:
            raise ProfileError(f"custom {name} curve duty encoding invalid")
        p = v // 2
        if p < CUSTOM_ANCHOR_DUTY_PCT or p > CUSTOM_END_DUTY_PCT:
            raise ProfileError(f"custom {name} curve duty range invalid")
        pct.append(p)
    for i in range(1, active_last + 1):
        if pct[i] < pct[i - 1]:
            raise ProfileError(f"custom {name} curve duty not monotonic")
    if any(p != CUSTOM_END_DUTY_PCT for p in pct[active_last + 1:]):
        raise ProfileError(f"custom {name} curve sentinel duty must be 100%")
    if pct[0] != CUSTOM_ANCHOR_DUTY_PCT:
        raise ProfileError(f"custom {name} curve anchor must be 25%")
    if pct[active_last] != CUSTOM_END_DUTY_PCT:
        raise ProfileError(f"custom {name} curve last point must be 100%")
    if entries[active_last - 1] > max_end_temp:
        raise ProfileError(
            f"custom {name} curve endpoint temperature exceeds {max_end_temp} C")
    return active_last


def validate_custom_lcc_table_bytes(raw: bytes) -> None:
    if not isinstance(raw, (bytes, bytearray)) or len(raw) != 96 or bytes(raw) == b"\x00" * 96:
        raise ProfileError("custom table length/zero invalid")
    raw = bytes(raw)
    _validate_custom_channel(raw, 0x00, CUSTOM_CPU_END_MAX_TEMP_C, "cpu")
    _validate_custom_channel(raw, 0x30, CUSTOM_GPU_END_MAX_TEMP_C, "gpu")


def migrate_legacy_custom_lcc_table_bytes(raw: bytes) -> tuple[bytes, bool]:
    """Conservatively migrate a legacy 6-point table whose only endpoint
    violation is the shared GPU end temperature (85 < temp <= 90 C).

    CPU temperatures/duties and all GPU duties/intermediate temperatures stay
    byte-identical; only the GPU final entry threshold is lowered to 85 C with
    a matching exit threshold. Returns (possibly migrated bytes, migrated_bool).
    Raises ProfileError if the table remains invalid.
    """
    if not isinstance(raw, (bytes, bytearray)) or len(raw) != 96 or bytes(raw) == b"\x00" * 96:
        raise ProfileError("custom table length/zero invalid")
    raw = bytes(raw)
    # First check CPU validity and determine whether the table is structurally
    # valid except for the GPU endpoint limit.
    _validate_custom_channel(raw, 0x00, CUSTOM_CPU_END_MAX_TEMP_C, "cpu")
    try:
        _validate_custom_channel(raw, 0x30, CUSTOM_GPU_END_MAX_TEMP_C, "gpu")
        return raw, False
    except ProfileError as exc:
        if "endpoint temperature exceeds 85 C" not in str(exc):
            raise
    # Locate the last GPU entry and exit.
    up = list(raw[0x30:0x40])
    down = list(raw[0x40:0x50])
    duty = list(raw[0x50:0x60])
    active_last = 0
    for i in range(1, 16):
        if up[i - 1] == 255:
            break
        active_last = i
    if active_last < 1:
        raise ProfileError("custom gpu curve active row count invalid")
    if duty[active_last] // 2 != CUSTOM_END_DUTY_PCT or duty[0] // 2 != CUSTOM_ANCHOR_DUTY_PCT:
        raise ProfileError("custom gpu curve endpoint duties invalid")
    old_entry = up[active_last - 1]
    if not (CUSTOM_GPU_END_MAX_TEMP_C < old_entry <= CUSTOM_CPU_END_MAX_TEMP_C):
        raise ProfileError("custom gpu curve endpoint temperature invalid")
    if active_last > 1 and up[active_last - 2] + CUSTOM_MIN_POINT_GAP_C > CUSTOM_GPU_END_MAX_TEMP_C:
        raise ProfileError("custom gpu curve endpoint migration has insufficient gap")
    old_exit = down[active_last]
    hyst = max(1, old_entry - old_exit)
    new_entry = CUSTOM_GPU_END_MAX_TEMP_C
    prev_exit = down[active_last - 1] if active_last > 1 else 0
    new_exit = max(prev_exit, new_entry - hyst)
    new_exit = min(new_exit, new_entry)
    migrated = bytearray(raw)
    migrated[0x30 + active_last - 1] = new_entry
    migrated[0x40 + active_last] = new_exit
    out = bytes(migrated)
    validate_custom_lcc_table_bytes(out)
    return out, True


class ProfileStore:
    def __init__(self, state_dir: str | os.PathLike,
                 known_path: str | os.PathLike | None = None):
        self.state_dir = Path(state_dir)
        _ensure_dir(self.state_dir, 0o700)
        self.known_path = Path(known_path) if known_path is not None else Path(__file__).with_name("known_profiles_20261221.json")
        self.known = self._load_known(self.known_path)
        self.runtime_custom = {}

    @staticmethod
    def _load_known(path: Path) -> dict:
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"known profile registry unreadable: {exc!r}") from exc
        if raw.get("schema") != SCHEMA_KNOWN or not isinstance(raw.get("profiles"), dict):
            raise ProfileError("known profile registry schema invalid")
        out = {}
        for pid, rec in raw["profiles"].items():
            if not isinstance(pid, str) or not pid or len(pid) > 63:
                raise ProfileError("invalid profile id")
            try:
                table_hex = str(rec["table_hex"]).lower()
                table = bytes.fromhex(table_hex)
            except Exception as exc:
                raise ProfileError(f"profile {pid} table invalid: {exc!r}") from exc
            if len(table) != 96 or table == b"\x00" * 96:
                raise ProfileError(f"profile {pid} table length/zero invalid")
            digest = sha256_hex(table)
            if digest != rec.get("sha256") or table_hex != rec.get("table_hex", "").lower():
                raise ProfileError(f"profile {pid} hash mismatch")
            out[pid] = {"id": pid, "category": rec.get("category"), "table_hex": table_hex,
                        "table_sha256": digest, "table_bytes": 96}
        if not out:
            raise ProfileError("known profile registry empty")
        return out

    def list_profiles(self) -> list[str]:
        return sorted(self.known)

    def register_custom_profile(self, profile_id: str, table_hex: str) -> dict:
        if (not isinstance(profile_id, str) or not profile_id.startswith("custom_lcc_")
                or len(profile_id) > 63 or any(c not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-" for c in profile_id)):
            raise ProfileError("invalid custom profile id")
        if not isinstance(table_hex, str):
            raise ProfileError("invalid custom table")
        try:
            table = bytes.fromhex(table_hex.lower())
        except ValueError as exc:
            raise ProfileError("invalid custom table hex") from exc
        if len(table) != 96 or table == b"\x00" * 96:
            raise ProfileError("invalid custom table length")
        validate_custom_lcc_table_bytes(table)
        rec = {"id": profile_id, "category": "temperature_dependent_curve",
               "table_hex": table.hex(), "table_sha256": sha256_hex(table), "table_bytes": 96}
        self.runtime_custom[profile_id] = rec
        return dict(rec)

    def profile(self, profile_id: str) -> dict:
        if profile_id in self.known:
            return dict(self.known[profile_id])
        if profile_id in getattr(self, "runtime_custom", {}):
            return dict(self.runtime_custom[profile_id])
        raise ProfileError("unknown profile")

    def _path(self, name: str) -> Path:
        return self.state_dir / name

    def save_last_profile(self, profile_id: str) -> dict:
        prof = self.profile(profile_id)
        obj = {"schema": SCHEMA_SELECTION, "profile_id": profile_id,
               "table_sha256": prof["table_sha256"], "saved_utc": utc_now_ms(),
               "note": "userspace saved selection only; does not imply active/retained EC state"}
        _atomic_write_json(self._path("last-profile.json"), obj)
        return obj

    def load_last_profile(self) -> dict | None:
        p = self._path("last-profile.json")
        if not p.exists():
            return None
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"last profile unreadable: {exc!r}") from exc
        if obj.get("schema") != SCHEMA_SELECTION:
            raise ProfileError("last profile schema invalid")
        prof = self.profile(str(obj.get("profile_id", "")))
        if obj.get("table_sha256") != prof["table_sha256"]:
            raise ProfileError("last profile hash mismatch")
        return obj

    def write_runtime_applied(self, state: str, profile_id: str | None = None,
                              kernel_state: str | None = None, reason: str | None = None) -> dict:
        if state not in ("automatic", "controlled_active", "fault_safe", "unknown",
                         "activation_blocked"):
            raise ProfileError("invalid runtime applied state")
        if profile_id == "zero_table":
            pass  # explicit sentinel for verified automatic zero-table state
        elif profile_id is not None:
            profile_id = self.profile(profile_id)["id"]
        obj = {"schema": SCHEMA_APPLIED, "state": state, "profile_id": profile_id,
               "kernel_state": kernel_state, "updated_utc": utc_now_ms(),
               "reason": reason,
               "note": "runtime observation only; EC retained table/ownership are in kernel status"}
        _atomic_write_json(self._path("runtime-applied.json"), obj)
        return obj

    def load_runtime_applied(self) -> dict | None:
        p = self._path("runtime-applied.json")
        if not p.exists():
            return None
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"runtime applied state unreadable: {exc!r}") from exc
        if obj.get("schema") != SCHEMA_APPLIED:
            raise ProfileError("runtime applied schema invalid")
        return obj

    def save_resume_reapply_setting(self, enabled: bool) -> dict:
        """Explicit optional user setting: controlled re-apply of the last
        active profile only after a successfully verified resume.  Disabled by
        default; never implies or overrides actual kernel/EC state."""
        if not isinstance(enabled, bool):
            raise ProfileError("resume reapply enabled must be bool")
        if enabled and not self.known:
            raise ProfileError("no known profiles available")
        obj = {"schema": SCHEMA_RESUME_REAPPLY, "enabled": enabled,
               "saved_utc": utc_now_ms(),
               "note": "explicit user setting only; separate from saved selection and actual EC state; applied only via existing safe apply path after verified resume"}
        _atomic_write_json(self._path("resume-reapply.json"), obj)
        return obj

    def load_resume_reapply_setting(self) -> dict:
        p = self._path("resume-reapply.json")
        if not p.exists():
            return {"schema": SCHEMA_RESUME_REAPPLY, "enabled": False,
                    "source": "default_disabled", "saved_utc": None}
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"resume reapply setting unreadable: {exc!r}") from exc
        if not isinstance(obj, dict) or obj.get("schema") != SCHEMA_RESUME_REAPPLY:
            raise ProfileError("resume reapply setting schema invalid")
        if not isinstance(obj.get("enabled"), bool):
            raise ProfileError("resume reapply setting enabled invalid")
        return {"schema": SCHEMA_RESUME_REAPPLY, "enabled": obj["enabled"],
                "source": "user_setting", "saved_utc": obj.get("saved_utc")}

    @staticmethod
    def _valid_hex_table(value: object) -> bool:
        if not isinstance(value, str) or len(value) != 192:
            return False
        try:
            raw = bytes.fromhex(value)
        except ValueError:
            return False
        return len(raw) == 96 and raw != b"\x00" * 96

    def load_boot_restore(self) -> dict:
        """Explicit opt-in startup profile restore target (root-owned state).

        Stores only a validated profile id, its table hash and, for the custom
        LCC curve, the validated 96-byte table. No runtime tokens are stored.
        Invalid/corrupt state fails closed as disabled.
        """
        default = {"schema": SCHEMA_BOOT_RESTORE, "enabled": False,
                   "profile_id": None, "custom_table_hex": None,
                   "table_sha256": None, "linked_power_profile": None,
                   "saved_utc": None, "source": "default_disabled"}
        p = self._path("boot-restore.json")
        if not p.exists():
            return default
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"boot restore setting unreadable: {exc!r}") from exc
        if not isinstance(obj, dict) or obj.get("schema") != SCHEMA_BOOT_RESTORE:
            raise ProfileError("boot restore setting schema invalid")
        if not isinstance(obj.get("enabled"), bool):
            raise ProfileError("boot restore setting enabled invalid")
        pid = obj.get("profile_id")
        th = obj.get("custom_table_hex")
        sha = obj.get("table_sha256")
        linked = obj.get("linked_power_profile")
        if linked is not None and linked not in POWER_PROFILE_MODES:
            raise ProfileError("boot restore linked power profile invalid")
        migrated = False
        if pid is not None:
            if not isinstance(pid, str) or not pid or len(pid) > 80:
                raise ProfileError("boot restore profile id invalid")
            if pid in self.known:
                if th is not None:
                    raise ProfileError("boot restore known profile must not carry custom table")
                if sha != self.known[pid]["table_sha256"]:
                    raise ProfileError("boot restore known profile hash mismatch")
            elif pid.startswith("custom_lcc_"):
                if not self._valid_hex_table(th):
                    raise ProfileError("boot restore custom table invalid")
                raw = bytes.fromhex(th)
                if sha != sha256_hex(raw):
                    raise ProfileError("boot restore custom table hash mismatch")
                raw, migrated = migrate_legacy_custom_lcc_table_bytes(raw)
                if migrated:
                    th = raw.hex()
                    sha = sha256_hex(raw)
            else:
                raise ProfileError("boot restore profile unknown")
        else:
            if th is not None or sha is not None or linked is not None:
                raise ProfileError("boot restore empty profile with stale data")
        out = {"schema": SCHEMA_BOOT_RESTORE, "enabled": obj["enabled"],
               "profile_id": pid, "custom_table_hex": th, "table_sha256": sha,
               "linked_power_profile": linked,
               "saved_utc": obj.get("saved_utc"), "source": "user_setting"}
        if pid and pid.startswith("custom_lcc_"):
            out["migrated_gpu_endpoint"] = bool(migrated)
        return out

    def _write_boot_restore(self, *, enabled: bool, profile_id: str | None,
                            custom_table_hex: str | None, table_sha256: str | None,
                            linked_power_profile: str | None = None) -> dict:
        if linked_power_profile is not None and linked_power_profile not in POWER_PROFILE_MODES:
            raise ProfileError("boot restore linked power profile invalid")
        obj = {"schema": SCHEMA_BOOT_RESTORE, "enabled": bool(enabled),
               "profile_id": profile_id, "custom_table_hex": custom_table_hex,
               "table_sha256": table_sha256,
               "linked_power_profile": linked_power_profile,
               "saved_utc": utc_now_ms(),
               "note": "explicit opt-in startup restore target only; no runtime token; applied once via the qualified apply path after verified startup"}
        _atomic_write_json(self._path("boot-restore.json"), obj)
        return {**obj, "source": "user_setting"}

    def save_boot_restore_enabled(self, enabled: bool) -> dict:
        if not isinstance(enabled, bool):
            raise ProfileError("boot restore enabled must be bool")
        corrupt = False
        try:
            cur = self.load_boot_restore()
        except ProfileError:
            # Corrupt target cannot be trusted; keep it cleared when the user
            # explicitly toggles the preference.
            corrupt = True
            cur = {"enabled": False, "profile_id": None,
                   "custom_table_hex": None, "table_sha256": None,
                   "linked_power_profile": None}
        if not corrupt and bool(cur.get("enabled")) == enabled:
            return cur
        return self._write_boot_restore(
            enabled=enabled, profile_id=cur.get("profile_id"),
            custom_table_hex=cur.get("custom_table_hex"),
            table_sha256=cur.get("table_sha256"),
            linked_power_profile=cur.get("linked_power_profile"))

    def save_boot_restore_target(self, profile_id: str,
                                 linked_power_profile: str | None = None) -> dict:
        if linked_power_profile is not None and linked_power_profile not in POWER_PROFILE_MODES:
            raise ProfileError("boot restore linked power profile invalid")
        prof = self.profile(profile_id)
        table_hex = prof["table_hex"] if profile_id.startswith("custom_lcc_") else None
        if table_hex is not None:
            validate_custom_lcc_table_bytes(bytes.fromhex(table_hex))
        try:
            cur = self.load_boot_restore()
        except ProfileError:
            cur = {"enabled": False}
        enabled = bool(cur.get("enabled", False))
        if (cur.get("profile_id") == profile_id
                and cur.get("table_sha256") == prof["table_sha256"]
                and cur.get("custom_table_hex") == table_hex
                and cur.get("linked_power_profile") == linked_power_profile
                and bool(cur.get("enabled")) == enabled
                and cur.get("schema") == SCHEMA_BOOT_RESTORE):
            return cur
        return self._write_boot_restore(enabled=enabled, profile_id=profile_id,
                                        custom_table_hex=table_hex,
                                        table_sha256=prof["table_sha256"],
                                        linked_power_profile=linked_power_profile)

    def clear_boot_restore_target(self) -> dict:
        corrupt = False
        try:
            cur = self.load_boot_restore()
        except ProfileError:
            corrupt = True
            cur = {"enabled": False}
        if (not corrupt and cur.get("profile_id") is None
                and cur.get("custom_table_hex") is None
                and cur.get("table_sha256") is None
                and cur.get("linked_power_profile") is None):
            return cur
        return self._write_boot_restore(enabled=bool(cur.get("enabled", False)),
                                        profile_id=None, custom_table_hex=None,
                                        table_sha256=None,
                                        linked_power_profile=None)

    def save_resume_reapply_state(self, state: dict) -> dict:
        """Persistent per-service view of completed kernel PM transition
        generation and any explicit user restore override.  Kept separate from
        the saved profile selection and from actual kernel/EC state."""
        if not isinstance(state, dict):
            raise ProfileError("resume reapply state must be object")
        for k in ("last_seen_pm_generation", "suppressed_pm_generation"):
            v = state.get(k)
            if v is not None and (not isinstance(v, int) or isinstance(v, bool) or v < 0):
                raise ProfileError(f"resume reapply state {k} invalid")
        if not isinstance(state.get("restore_override_pending", False), bool):
            raise ProfileError("resume reapply state restore_override_pending invalid")
        obj = {"schema": SCHEMA_RESUME_REAPPLY_STATE,
               "last_seen_pm_generation": state.get("last_seen_pm_generation"),
               "suppressed_pm_generation": state.get("suppressed_pm_generation"),
               "restore_override_pending": bool(state.get("restore_override_pending", False)),
               "saved_utc": utc_now_ms()}
        _atomic_write_json(self._path("resume-reapply-state.json"), obj)
        return obj

    def load_resume_reapply_state(self) -> dict:
        p = self._path("resume-reapply-state.json")
        if not p.exists():
            return {"schema": SCHEMA_RESUME_REAPPLY_STATE,
                    "last_seen_pm_generation": None,
                    "suppressed_pm_generation": None,
                    "restore_override_pending": False,
                    "source": "absent"}
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
        except Exception as exc:
            raise ProfileError(f"resume reapply state unreadable: {exc!r}") from exc
        if not isinstance(obj, dict) or obj.get("schema") != SCHEMA_RESUME_REAPPLY_STATE:
            raise ProfileError("resume reapply state schema invalid")
        for k in ("last_seen_pm_generation", "suppressed_pm_generation"):
            v = obj.get(k)
            if v is not None and (not isinstance(v, int) or isinstance(v, bool) or v < 0):
                raise ProfileError(f"resume reapply state {k} invalid")
        if not isinstance(obj.get("restore_override_pending"), bool):
            raise ProfileError("resume reapply state restore_override_pending invalid")
        return {"schema": SCHEMA_RESUME_REAPPLY_STATE,
                "last_seen_pm_generation": obj.get("last_seen_pm_generation"),
                "suppressed_pm_generation": obj.get("suppressed_pm_generation"),
                "restore_override_pending": obj["restore_override_pending"],
                "source": "user_service_state"}

    def append_event(self, event: str, **fields) -> dict:
        rec = {"schema": "xmg-fan-service-event-v1", "utc": utc_now_ms(),
               "monotonic_ns": time.monotonic_ns(), "event": event}
        rec.update(fields)
        logdir = self.state_dir / "logs"
        _ensure_dir(logdir, 0o700)
        p = logdir / "events.jsonl"
        line = (json.dumps(rec, sort_keys=True) + "\n").encode()
        fd = os.open(str(p), os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_CLOEXEC, 0o600)
        try:
            _write_all(fd, line)
            os.fsync(fd)
        finally:
            os.close(fd)
        return rec
