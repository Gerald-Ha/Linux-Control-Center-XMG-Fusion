#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Phase 40B productive XMG FUSION E24 native battery profile controller.

Thin user-space coordinator for the product kernel module
`xmg_battery_lifecycle`.  The module owns all hardware access (fixed ECRW
sites 0x0741 bit0 ownership and 0x07A6 bits5:4 RMW, invariants, readback).
This controller is used by the existing XMG hardware lifecycle service; the
GUI/Rust application never talks to this root interface directly.

Key firmware fact (physically verified Phase 40B): after ownership release
the EC reverts 0x07A6 profile bits to High Capacity within ~2 s.  Therefore a
selected non-High profile is retained by HOLD_ACTIVE (ownership held by the
battery module with a module reference) when fans are firmware automatic, or
written under the fan-custom ownership (FOREIGN_ACTIVE).  No periodic EC
writes are performed.
"""
from __future__ import annotations
import json, os, re, stat, tempfile, time
from pathlib import Path

PROFILES = {"high": 0, "high_capacity": 0, "balanced": 1, "eco": 2}
PROFILE_NAMES = {0: "high_capacity", 1: "balanced", 2: "eco"}
PROFILE_BITS = {0: 0x00, 1: 0x10, 2: 0x20}
PROFILE_INDEX_BY_BITS = {0x00: 0, 0x10: 1, 0x20: 2}
SYSFS = Path("/sys/kernel/xmg_battery_lifecycle")
DEFAULT_STATE_FILE = "battery_profile.json"
SAMPLE_REGISTERS = (0x0741, 0x07A6, 0x07B9, 0x07D0, 0x0494, 0x0704, 0x0705)


class BatteryError(RuntimeError):
    pass


def _is_true(v) -> bool:
    return str(v).strip().lower() in ("1", "true", "yes")


def parse_status(text: str) -> dict:
    out = {}
    for line in (text or "").splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


def parse_sample(text: str) -> dict:
    raw = {}
    for line in (text or "").splitlines():
        m = re.match(r"^0x([0-9a-fA-F]{4})=(?:0x)?([0-9a-fA-F]{2})\s*$", line.strip())
        if m:
            raw[int(m.group(1), 16)] = int(m.group(2), 16)
    return raw


def _hexint(v, default=None):
    try:
        return int(str(v), 0)
    except Exception:
        return default


class BatteryProductController:
    """Product battery profile control; piggybacks on the fan lifecycle service."""

    def __init__(self, state_dir, sysfs: Path = SYSFS, clock=time.monotonic, require_root_owner: bool = True):
        self.state_dir = Path(state_dir)
        self.require_root_owner = bool(require_root_owner)
        self.sysfs = Path(sysfs)
        self.state_file = self.state_dir / DEFAULT_STATE_FILE
        self.clock = clock
        self.suspending = False

    # ---------- config (stored user setting, never proof of hardware state) ----------
    def load_setting(self) -> dict:
        default = {"schema": "xmg-battery-profile-setting-v1",
                   "stored_profile": None,
                   "persist_after_boot": False,
                   "reapply_after_resume": False,
                   "updated_utc": None}
        try:
            if not self.state_file.exists():
                return default
            st = os.lstat(self.state_file)
            if (not stat.S_ISREG(st.st_mode) or (self.require_root_owner and st.st_uid != 0)
                    or (st.st_mode & 0o077)):
                return {**default, "invalid": "unsafe_state_file_permissions"}
            d = json.loads(self.state_file.read_text())
            if not isinstance(d, dict) or d.get("schema") != "xmg-battery-profile-setting-v1":
                return {**default, "invalid": "unsupported_schema"}
            out = dict(default); out.update({k: d.get(k, default[k]) for k in default})
            if out.get("stored_profile") not in (None, "high_capacity", "balanced", "eco"):
                out["stored_profile"] = None; out["invalid"] = "unknown_stored_profile"
            for k in ("persist_after_boot", "reapply_after_resume"):
                out[k] = bool(out.get(k))
            return out
        except Exception as exc:
            return {**default, "invalid": repr(exc)}

    def save_setting(self, setting: dict) -> dict:
        self.state_dir.mkdir(parents=True, exist_ok=True)
        d = {"schema": "xmg-battery-profile-setting-v1",
             "stored_profile": setting.get("stored_profile"),
             "persist_after_boot": bool(setting.get("persist_after_boot", False)),
             "reapply_after_resume": bool(setting.get("reapply_after_resume", False)),
             "updated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        fd, tmp = tempfile.mkstemp(prefix=".battery_profile.", dir=str(self.state_dir))
        try:
            os.fchmod(fd, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(json.dumps(d, indent=2, sort_keys=True) + "\n")
                f.flush(); os.fsync(f.fileno())
            os.replace(tmp, self.state_file)
        except Exception:
            try: os.unlink(tmp)
            except OSError: pass
            raise
        return d

    # ---------- kernel sysfs ----------
    def available(self) -> bool:
        return (self.sysfs / "control").exists() and (self.sysfs / "status").exists() and (self.sysfs / "sample").exists()

    def module_status(self) -> dict:
        t = (self.sysfs / "status").read_text()
        return parse_status(t)

    def module_sample(self) -> dict:
        return parse_sample((self.sysfs / "sample").read_text())

    def control(self, command: str) -> None:
        p = self.sysfs / "control"
        fd = os.open(str(p), os.O_WRONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            st = os.fstat(fd)
            if st.st_uid != 0 or (st.st_mode & 0o777) != 0o200:
                raise BatteryError("unsafe_battery_control_permissions")
            data = (command + "\n").encode()
            n = os.write(fd, data)
            if n != len(data):
                raise BatteryError("short_battery_control_write")
        finally:
            os.close(fd)

    def _profile_from_module(self, st: dict, sample: dict):
        mode = st.get("mode")
        desired = _hexint(st.get("desired_bits"), 0)
        actual_raw = sample.get(0x07A6)
        actual_bits = (actual_raw & 0x30) if isinstance(actual_raw, int) else None
        return {
            "mode": mode,
            "desired_bits": desired,
            "desired_profile": PROFILE_NAMES.get(PROFILE_INDEX_BY_BITS.get(desired)),
            "actual_profile_bits": actual_bits,
            "actual_profile": PROFILE_NAMES.get(PROFILE_INDEX_BY_BITS.get(actual_bits)),
            "actual_profile_raw": actual_raw,
            "ownership_raw": sample.get(0x0741),
            "ownership_active": sample.get(0x0741) in (0x01, 0x05),
            "nonprofile_bits": sample.get(0x07A6, 0) & 0xCF if isinstance(sample.get(0x07A6), int) else None,
            "writes_total": _hexint(st.get("writes_total"), None),
            "module_ref_held": _is_true(st.get("module_ref_held")),
            "last_error": _hexint(st.get("last_error"), None),
            "last_code": st.get("last_code"),
        }

    def status_summary(self) -> dict:
        setting = self.load_setting()
        out = {"schema": "xmg-battery-product-status-v1",
               "available": False,
               "stored_setting": {k: setting.get(k) for k in
                                  ("stored_profile", "persist_after_boot", "reapply_after_resume",
                                   "updated_utc", "invalid") if k in setting},
               "capabilities": {
                   "native_profiles": ["high_capacity", "balanced", "eco"],
                   "standard_charge_control_start_threshold": False,
                   "standard_charge_control_end_threshold": False,
                   "charge_behaviour": False,
                   "charge_types": False,
                   "custom_percentage_limit": False,
                   "custom_percentage_limit_reason": "0x07B9 activation_blocked (no physical stop evidence; upstream GM5IXxA profile-only)",
                   "battery_temperature_numeric": False,
               },
               "hardware": None, "sample": None, "fault": False, "error": None}
        if not self.available():
            out["error"] = "battery_product_kernel_module_unavailable"
            return out
        try:
            st = self.module_status()
            sample = self.module_sample()
            hw = self._profile_from_module(st, sample)
            out["available"] = True
            out["hardware"] = {**hw,
                               "last_profile_raw": _hexint(st.get("last_profile_raw"), None),
                               "committed_profile_bits": _hexint(st.get("committed_profile_bits"), None)}
            out["sample"] = {f"0x{k:04x}": v for k, v in sorted(sample.items())}
            out["invariants_ok"] = (sample.get(0x07B9) == 0 and sample.get(0x07D0) == 0 and
                                    sample.get(0x0494) == 0 and sample.get(0x0704) == 0 and sample.get(0x0705) == 0)
            out["fault"] = (hw["mode"] == "FAIL_CLOSED" or hw["last_error"] not in (None, 0))
            # Stored setting vs actual hardware kept strictly separate.
            out["stored_setting"]["matches_verified_hardware"] = bool(
                setting.get("stored_profile") and
                PROFILE_NAMES.get(PROFILE_INDEX_BY_BITS.get(hw["actual_profile_bits"])) == setting.get("stored_profile") and
                out["invariants_ok"])
        except Exception as exc:
            out["error"] = f"battery_status_read_failed:{exc!r}"
        return out

    @staticmethod
    def _effective_desired_bits(kernel_status: dict, setting: dict) -> int:
        """Held kernel desired profile wins for active lifecycle states so a
        missing/corrupt setting file never silently downgrades a held profile."""
        mode = kernel_status.get("mode") if isinstance(kernel_status, dict) else None
        if mode in ("HOLD_ACTIVE", "FOREIGN_ACTIVE", "SUSPENDED_HOLD"):
            d = _hexint(kernel_status.get("desired_bits"), None)
            if d in (0x00, 0x10, 0x20):
                return d
        name = setting.get("stored_profile")
        idx = PROFILES.get(name) if name else 0
        return PROFILE_BITS.get(idx, 0)

    # ---------- hardware transitions (all short, validated, readback-verified) ----------
    def set_profile(self, profile: str, *, fan_custom_active: bool, persist: bool | None = None) -> dict:
        if profile not in PROFILES:
            return {"ok": False, "error": "invalid_battery_profile", "allowed": ["high_capacity", "balanced", "eco"]}
        idx = PROFILES[profile]
        name = PROFILE_NAMES[idx]
        if not self.available():
            return {"ok": False, "error": "battery_product_kernel_module_unavailable"}
        try:
            st = self.module_status()
            if st.get("mode") == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed", "hardware": self.status_summary()}
            mode_now = st.get("mode")
            use_foreign = bool(fan_custom_active or
                               (mode_now == "FOREIGN_ACTIVE" and self.module_sample().get(0x0741) in (0x01, 0x05)))
            if use_foreign:
                # Fan custom owns 0x0741; coordinate profile under that ownership.
                self.control(f"foreign_set {idx}")
            else:
                if idx == 0:
                    self.control("restore_default")
                else:
                    self.control(f"set {idx}")
            st2 = self.module_status()
            sample = self.module_sample()
            hw = self._profile_from_module(st2, sample)
            ok = (hw["mode"] not in ("FAIL_CLOSED", None) and
                  hw["actual_profile_bits"] == PROFILE_BITS[idx] and
                  sample.get(0x07B9) == 0 and sample.get(0x07D0) == 0 and
                  sample.get(0x0494) == 0 and sample.get(0x0704) == 0 and sample.get(0x0705) == 0)
            if idx != 0 and not use_foreign:
                ok = ok and hw["mode"] == "HOLD_ACTIVE" and hw["ownership_active"]
            if idx != 0 and use_foreign:
                ok = ok and hw["mode"] == "FOREIGN_ACTIVE" and hw["ownership_active"]
            if idx == 0 and not use_foreign:
                ok = ok and hw["mode"] == "IDLE" and not hw["ownership_active"]
            if idx == 0 and use_foreign:
                ok = ok and hw["mode"] == "FOREIGN_ACTIVE" and hw["ownership_active"]
            if not ok:
                return {"ok": False, "error": "battery_profile_verification_failed",
                        "kernel_status": st2, "sample": {f"0x{k:04x}": v for k, v in sample.items()}}
        except (BatteryError, OSError, ValueError) as exc:
            return {"ok": False, "error": "battery_control_failed", "detail": repr(exc)}
        # Update stored desired setting only after actual hardware verification.
        setting = self.load_setting()
        setting["stored_profile"] = name
        if persist is not None:
            pass
        try:
            setting = self.save_setting(setting)
        except Exception as exc:
            return {"ok": True, "verified": True, "warning": f"setting_not_saved:{exc!r}",
                    "profile": name, "hardware": self.status_summary()}
        return {"ok": True, "verified": True, "profile": name,
                "hardware": self.status_summary(), "stored_setting": setting}

    def restore_default(self, *, fan_custom_active: bool) -> dict:
        return self.set_profile("high_capacity", fan_custom_active=fan_custom_active)

    def update_persistence(self, *, persist_after_boot=None, reapply_after_resume=None) -> dict:
        setting = self.load_setting()
        if persist_after_boot is not None:
            setting["persist_after_boot"] = bool(persist_after_boot)
        if reapply_after_resume is not None:
            setting["reapply_after_resume"] = bool(reapply_after_resume)
        try:
            saved = self.save_setting(setting)
        except Exception as exc:
            return {"ok": False, "error": "battery_persistence_save_failed", "detail": repr(exc)}
        return {"ok": True, "stored_setting": saved}

    # ---------- fan lifecycle coordination ----------

    def release_ownership_for_fan_boost(self) -> dict:
        """Temporarily release a battery HOLD_ACTIVE ownership so the fan
        kernel can perform its ownership-inactive idle Fan Boost RMW. The
        stored battery profile is retained and reacquired afterwards by
        restore_ownership_after_fan_boost(). No profile setting is changed."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable", "released": False}
        try:
            st = self.module_status()
            mode = st.get("mode")
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed", "mode": mode}
            if mode == "HOLD_ACTIVE":
                self.control("release_temp")
                st2 = self.module_status()
                own = str(st2.get("ownership_raw", "")).strip().lower()
                ok = st2.get("mode") == "SUSPENDED_HOLD" and own in ("0x00", "0x04", "0", "4")
                return {"ok": ok, "released": True, "mode": st2.get("mode"),
                        "ownership_raw": st2.get("ownership_raw")}
            return {"ok": True, "released": False, "mode": mode}
        except Exception as exc:
            return {"ok": False, "error": "battery_release_for_fan_boost_failed",
                    "detail": repr(exc)}

    def restore_ownership_after_fan_boost(self) -> dict:
        """Reacquire a battery hold temporarily released for idle Fan Boost.
        Uses the regular verified reconcile/hold_resume path and preserves the
        stored desired profile."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            mode = st.get("mode")
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed", "mode": mode}
            if mode == "SUSPENDED_HOLD":
                desired = _hexint(st.get("desired_bits"), 0)
                self.control("reconcile")
                st2 = self.module_status()
                ok = (st2.get("mode") == ("IDLE" if desired == 0 else "HOLD_ACTIVE"))
                return {"ok": ok, "mode": st2.get("mode"), "desired_bits": desired}
            return {"ok": True, "mode": mode, "unchanged": True}
        except Exception as exc:
            return {"ok": False, "error": "battery_restore_after_fan_boost_failed",
                    "detail": repr(exc)}

    def before_fan_activate(self) -> dict:
        """Release battery ownership before the fan kernel module acquires it."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            mode = st.get("mode")
            hold_bits = _hexint(st.get("desired_bits"), 0)
            if mode == "HOLD_ACTIVE":
                self.control("release_temp")
                return {"ok": True, "released_hold": True, "desired_bits": hold_bits,
                        "mode": self.module_status().get("mode")}
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed"}
            return {"ok": True, "released_hold": False, "mode": mode, "desired_bits": hold_bits}
        except Exception as exc:
            return {"ok": False, "error": "battery_before_fan_activate_failed", "detail": repr(exc)}

    def after_fan_activate(self, fan_activated: bool) -> dict:
        """Fan activate attempt finished. If fan is custom active, write the
        desired battery profile under its ownership; if it failed and the fan
        is automatic, reacquire battery hold when previously desired."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        setting = self.load_setting()
        try:
            st = self.module_status()
            mode = st.get("mode")
            desired_bits = self._effective_desired_bits(st, setting)
            desired_idx = PROFILE_INDEX_BY_BITS.get(desired_bits, 0)
            if fan_activated:
                if mode == "FAIL_CLOSED":
                    return {"ok": False, "error": "battery_backend_fault_closed"}
                # Fan owns ownership now; coordinate desired profile under it.
                if desired_idx == 0:
                    self.control("foreign_set 0")
                else:
                    self.control(f"foreign_set {desired_idx}")
                st2 = self.module_status()
                return {"ok": st2.get("mode") == "FOREIGN_ACTIVE",
                        "mode": st2.get("mode"), "desired_profile": PROFILE_NAMES.get(desired_idx)}
            # Fan activation failed / rolled back to automatic.
            if mode in ("SUSPENDED_HOLD", "FOREIGN_ACTIVE"):
                if desired_idx == 0:
                    # No battery hold desired; reconcile to clean IDLE.
                    try: self.control("restore_default")
                    except OSError: pass
                else:
                    self.control("reconcile")
                st2 = self.module_status()
                return {"ok": st2.get("mode") in ("HOLD_ACTIVE", "IDLE"),
                        "mode": st2.get("mode"), "desired_profile": PROFILE_NAMES.get(desired_idx)}
            if mode == "IDLE" and desired_idx != 0:
                self.control(f"set {desired_idx}")
                return {"ok": self.module_status().get("mode") == "HOLD_ACTIVE"}
            return {"ok": True, "mode": mode}
        except Exception as exc:
            return {"ok": False, "error": "battery_after_fan_activate_failed", "detail": repr(exc)}

    def after_fan_restore(self) -> dict:
        """Fan custom control was restored to firmware automatic (ownership
        inactive). Restore battery hold if the stored battery profile is
        non-High; suppress while suspending or during service start internals."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            if st.get("mode") == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed"}
        except Exception as exc:
            return {"ok": False, "error": "battery_after_fan_restore_status_failed", "detail": repr(exc)}
        return self.reconcile_after_verified_automatic(context="fan_restore")

    def reconcile_after_verified_automatic(self, *, context: str = "tick", fan_custom_active: bool = False,
                                           allow_reapply: bool = True) -> dict:
        """Bring battery module state in line with the stored setting after
        the fan kernel state is verified automatic or custom active."""
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        setting = self.load_setting()
        try:
            st = self.module_status()
            mode = st.get("mode")
            desired_bits = self._effective_desired_bits(st, setting)
            desired_idx = PROFILE_INDEX_BY_BITS.get(desired_bits, 0)
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed", "mode": mode}
            if fan_custom_active:
                if mode == "FOREIGN_ACTIVE" and _hexint(st.get("desired_bits"), 0) == desired_bits:
                    return {"ok": True, "mode": mode, "unchanged": True}
                if desired_idx != 0:
                    self.control(f"foreign_set {desired_idx}")
                    return {"ok": self.module_status().get("mode") == "FOREIGN_ACTIVE"}
                if mode == "FOREIGN_ACTIVE":
                    self.control("foreign_set 0")
                return {"ok": True, "mode": self.module_status().get("mode")}
            # Fan automatic: hardware ownership is inactive after fan restore/suspend
            # except when battery module itself holds HOLD_ACTIVE.
            if mode == "HOLD_ACTIVE":
                if desired_idx == 0 and allow_reapply:
                    self.control("restore_default")
                    return {"ok": self.module_status().get("mode") == "IDLE"}
                if desired_idx != 0 and _hexint(st.get("desired_bits"), 0) != desired_bits and allow_reapply:
                    self.control(f"set {desired_idx}")
                return {"ok": True, "mode": self.module_status().get("mode")}
            if mode == "SUSPENDED_HOLD" or mode == "FOREIGN_ACTIVE":
                # Ownership released; firmware is high. Decide whether to reacquire.
                if desired_idx != 0 and allow_reapply:
                    self.control("reconcile")
                    return {"ok": self.module_status().get("mode") == "HOLD_ACTIVE"}
                # Not re-applying: ensure clean IDLE/high.
                if mode == "SUSPENDED_HOLD":
                    self.control("restore_default")
                else:
                    self.control("reconcile" if allow_reapply and desired_idx != 0 else "restore_default")
                return {"ok": True, "mode": self.module_status().get("mode")}
            if mode == "IDLE" and desired_idx != 0 and allow_reapply:
                self.control(f"set {desired_idx}")
                return {"ok": self.module_status().get("mode") == "HOLD_ACTIVE"}
            return {"ok": True, "mode": mode}
        except Exception as exc:
            return {"ok": False, "error": "battery_reconcile_failed", "detail": repr(exc)}

    def prepare_suspend(self) -> dict:
        """Release battery-held ownership before fan suspend/prepare kernel
        operations and across suspend (firmware high during sleep)."""
        self.suspending = True
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            mode = st.get("mode")
            if mode == "HOLD_ACTIVE":
                self.control("release_temp")
                return {"ok": self.module_status().get("mode") == "SUSPENDED_HOLD",
                        "mode": self.module_status().get("mode")}
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed"}
            return {"ok": True, "mode": mode}
        except Exception as exc:
            return {"ok": False, "error": "battery_prepare_suspend_failed", "detail": repr(exc)}

    def cancel_suspend_restore(self) -> dict:
        """Suspend was cancelled or failed before actual sleep: restore the
        same-boot held profile regardless of reapply_after_resume."""
        self.suspending = False
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            if st.get("mode") == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed", "mode": "FAIL_CLOSED"}
            return self.reconcile_after_verified_automatic(context="suspend_cancel", allow_reapply=True)
        except Exception as exc:
            return {"ok": False, "error": "battery_cancel_suspend_restore_failed", "detail": repr(exc)}

    def recover_default(self, *, fan_custom_active: bool) -> dict:
        """Explicit product fault-recovery/restore-default path."""
        if not self.available():
            return {"ok": False, "error": "battery_product_kernel_module_unavailable"}
        if fan_custom_active:
            # Never let module recover_default release fan-owned ownership.
            try:
                st = self.module_status()
            except Exception as exc:
                return {"ok": False, "error": "battery_status_failed", "detail": repr(exc)}
            if st.get("mode") == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_recover_requires_fan_automatic_when_fault_closed"}
            return self.set_profile("high_capacity", fan_custom_active=True)
        try:
            self.control("recover_default")
            st = self.module_status(); sample = self.module_sample()
            ok = (st.get("mode") == "IDLE" and sample.get(0x0741) in (0x00, 0x04) and
                  (sample.get(0x07A6, 0xff) & 0x30) == 0)
            if not ok:
                return {"ok": False, "error": "battery_recover_verification_failed", "kernel_status": st}
            setting = self.load_setting(); setting["stored_profile"] = "high_capacity"
            try: self.save_setting(setting)
            except Exception as exc: return {"ok": True, "verified": True, "warning": f"setting_not_saved:{exc!r}"}
            return {"ok": True, "verified": True, "profile": "high_capacity", "hardware": self.status_summary()}
        except Exception as exc:
            return {"ok": False, "error": "battery_recover_default_failed", "detail": repr(exc)}

    def before_fan_start(self) -> dict:
        """Called before the fan service verifies/acquires automatic control on
        service start/restart. Releases a battery-held ownership so the fan
        kernel module can verify automatic ownership-inactive baseline."""
        self.suspending = True
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable", "had_active_profile": False}
        try:
            st = self.module_status()
            mode = st.get("mode")
            desired = _hexint(st.get("desired_bits"), 0)
            had = mode in ("HOLD_ACTIVE", "SUSPENDED_HOLD", "FOREIGN_ACTIVE")
            if mode == "HOLD_ACTIVE":
                self.control("release_temp")
            return {"ok": True, "mode_before": mode, "desired_bits": desired,
                    "had_active_profile": had, "mode_after": self.module_status().get("mode")}
        except Exception as exc:
            return {"ok": False, "error": "battery_before_fan_start_failed", "detail": repr(exc)}

    def finish_fan_start(self, before_info: dict | None) -> dict:
        self.suspending = False
        setting = self.load_setting()
        had = bool((before_info or {}).get("had_active_profile"))
        allow = had or bool(setting.get("persist_after_boot"))
        if not had and not allow:
            return {"ok": True, "skipped": "no_active_profile_or_persistence_disabled",
                    "stored_profile": setting.get("stored_profile")}
        return self.reconcile_after_verified_automatic(context="service_start", allow_reapply=allow)

    def abort_fan_start_restore(self, before_info: dict | None, *, allow_reacquire: bool = True) -> dict:
        """Service start returned early (fault/pending/backend error): clear
        temporary release and optionally preserve same-boot held profile when
        hardware ownership is verifiably inactive."""
        self.suspending = False
        had = bool((before_info or {}).get("had_active_profile"))
        if not had or not self.available():
            return {"ok": True, "skipped": "no_prior_hold_or_unavailable"}
        try:
            st = self.module_status()
            if st.get("mode") == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed"}
            if st.get("mode") == "HOLD_ACTIVE":
                return {"ok": True, "mode": "HOLD_ACTIVE"}
            if not allow_reacquire:
                return {"ok": True, "mode": st.get("mode"), "deferred": "start_not_ok"}
            sample = self.module_sample()
            if sample.get(0x0741) not in (0x00, 0x04):
                return {"ok": True, "mode": st.get("mode"), "deferred": "ownership_active"}
            return self.reconcile_after_verified_automatic(context="start_abort", allow_reapply=True)
        except Exception as exc:
            return {"ok": False, "error": "battery_abort_start_restore_failed", "detail": repr(exc)}

    def tick_reconcile(self, fan_custom_active: bool, *, fan_automatic_verified_idle: bool) -> dict:
        if not self.available():
            return {"ok": True, "skipped": "battery_module_unavailable"}
        try:
            st = self.module_status()
            mode = st.get("mode")
            setting = self.load_setting()
            desired_bits = self._effective_desired_bits(st, setting)
            desired_idx = PROFILE_INDEX_BY_BITS.get(desired_bits, 0)
            if self.suspending:
                if not fan_automatic_verified_idle or fan_custom_active:
                    return {"ok": True, "skipped": "suspend_or_not_idle"}
                self.suspending = False
                allow = bool(setting.get("reapply_after_resume")) or mode in ("HOLD_ACTIVE",)
                if mode in ("SUSPENDED_HOLD", "FOREIGN_ACTIVE", "HOLD_ACTIVE"):
                    return self.reconcile_after_verified_automatic(context="resume", allow_reapply=allow)
                if mode == "IDLE" and desired_idx != 0 and allow:
                    return self.reconcile_after_verified_automatic(context="resume", allow_reapply=True)
                return {"ok": True, "mode": mode, "resume_reapply": allow}
            if mode == "FAIL_CLOSED":
                return {"ok": False, "error": "battery_backend_fault_closed"}
            if fan_custom_active:
                if mode == "FOREIGN_ACTIVE" and _hexint(st.get("desired_bits"), 0) == desired_bits:
                    return {"ok": True, "mode": mode, "unchanged": True}
                return self.reconcile_after_verified_automatic(context="fan_custom", fan_custom_active=True,
                                                               allow_reapply=True)
            if mode in ("FOREIGN_ACTIVE", "SUSPENDED_HOLD"):
                if _hexint(st.get("desired_bits"), 0) == desired_bits:
                    return self.reconcile_after_verified_automatic(context="fan_restore", allow_reapply=True)
                return self.reconcile_after_verified_automatic(context="fan_restore",
                                                               allow_reapply=bool(setting.get("persist_after_boot")))
            return {"ok": True, "mode": mode, "unchanged": True}
        except Exception as exc:
            return {"ok": False, "error": "battery_tick_reconcile_failed", "detail": repr(exc)}

def _norm_profile_name(p):
    if p is None:
        return None
    if p not in PROFILES:
        raise BatteryError("invalid_battery_profile")
    return PROFILE_NAMES[PROFILES[p]]
