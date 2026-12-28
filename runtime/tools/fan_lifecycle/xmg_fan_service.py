#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Reference productive XMG fan lifecycle service (minimal, no GUI/Rust).

Sole userspace owner of the productive sysfs control interface.  Starts with
firmware automatic control and never auto-applies a saved profile.  Explicit
apply requests activate a validated known native EC table with a session
token; the service renews the kernel lease by authenticated heartbeat and
restores retained-table automatic control on stop, apply-change, heartbeat
failure or startup reconciliation after a crash.  The kernel watchdog remains
the independent fallback if this process hangs or is killed.
"""
from __future__ import annotations
import argparse, grp, json, math, os, pwd, secrets, select, signal, socket, stat, struct, subprocess, sys, threading, time
try:
    from battery_product import BatteryProductController
except Exception:  # pragma: no cover - optional during isolated tests
    BatteryProductController = None
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from profile_store import ProfileStore, ProfileError, utc_now_ms
try:
    from power_profiles import (
        PowerProfilesController, DEFAULT_POWER_PROFILE,
        SUPPORTED_POWER_PROFILES, is_valid_power_profile, normalize_power_profile,
    )
except Exception:  # pragma: no cover - fail safely if optional module missing
    PowerProfilesController = None
    DEFAULT_POWER_PROFILE = "balanced"
    SUPPORTED_POWER_PROFILES = ("power-saver", "balanced", "performance")
    def is_valid_power_profile(value):
        return isinstance(value, str) and value in SUPPORTED_POWER_PROFILES
    def normalize_power_profile(value, default=DEFAULT_POWER_PROFILE):
        return value if is_valid_power_profile(value) else default
try:
    from hibernate_compat import read_hibernate_capability as _read_hibernate_capability
except Exception:  # fail closed if optional probe module missing
    def _read_hibernate_capability(*, include_logind=False, runner=None):
        return {"schema": "xmg-hibernate-capability-v1", "recorded_utc": None,
                "status_code": "unknown_or_unsupported", "available": False,
                "issues": ["hibernate_compat_module_missing"], "details": [],
                "setup_possible": False, "setup_needed": True,
                "setup_blockers": ["probe_unavailable"],
                "setup_requires_explicit_user_consent": True,
                "automatic_setup_during_install_forbidden": True,
                "pending_image_or_resume_state_present": False}

DEFAULT_CONTROL = "/sys/kernel/xmg_fan_lifecycle/control"
DEFAULT_STATUS = "/sys/kernel/xmg_fan_lifecycle/status"
DEFAULT_SOCKET = "/run/xmg-fan-lifecycle/control.sock"
DEFAULT_RGB_INACTIVITY_SOCKET = "/run/xmg-fan-lifecycle/rgb-inactivity.sock"
DEFAULT_RGB_SETUP_SCRIPT = "/usr/lib/linux-control-center-xmg/lcc-rgb-bundle-setup.py"
DEFAULT_RGB_HELPER_SCRIPT = "/usr/lib/linux-control-center-xmg/lcc-helper.py"
ADMIN_GROUPS = ("sudo", "admin", "wheel")
DEFAULT_STATE_DIR = "/var/lib/xmg-fan-lifecycle"
DEFAULT_LEASE_MS = 15000
DEFAULT_HEARTBEAT_S = 5.0
SPLIT_ANOMALY_STATE = "automatic_observed_split_anomaly_activation_blocked"
SPLIT_ANOMALY_RUNTIME_STATE = "activation_blocked"
SPLIT_ANOMALY_REASON = "split_07c5_0x28_activation_blocked_regular_reboot_recovery_required"
# Research-only bounded auto-reapply budget remains available for explicit
# apply() callers/tests; product resume reapply uses the normal lease/watchdog
# without an artificial expiry.
AUTO_REAPPLY_SESSION_MAX_S = 120.0
# Bounded safe retry for post-resume auto-reapply when pre-write readiness
# checks refuse transiently (e.g. EC temperature sensor spike right after wake).
# No EC write occurs during failed prechecks; retries stop at the deadline or
# on any non-retryable/error state. Not persisted.
RESUME_REAPPLY_RETRY_MAX_S = 120.0
# Delayed post-hibernate profile restoration is intentionally allowed to wait
# for thermal stabilization (user requirement: 20-40 s is fine, firmware
# automatic stays in control meanwhile). Bounded, event-driven, no extra
# process; safety limits unchanged.
RESUME_REAPPLY_THERMAL_WAIT_MAX_S = 120.0
RESUME_REAPPLY_THERMAL_WAIT_ERROR = "thermal_stabilization_wait"
RESUME_REAPPLY_RETRY_INTERVAL_S = 1.0
RESUME_REAPPLY_RETRYABLE_ERRORS = frozenset((
    "fresh_activation_telemetry_failed",
    "host_thermal_precheck_failed",
    "backend_error_precheck",
    "fresh_activation_refused_no_writes",
))
# Kernel refusals proven to occur before any EC write/ownership/lease change.
# Only these exact codes may be treated as a safe retryable pre-write refusal
# when the returned kernel status also confirms no session/ref/fault and
# unchanged write counters.
ACTIVATION_REFUSED_RETRYABLE_NO_WRITES = frozenset((
    "activate_refused_pre_entry_telemetry_read_error_no_writes",
    "activate_refused_pre_entry_invalid_telemetry_no_writes",
    "activate_refused_pre_entry_ec_temp_above_hard_limit_95c_no_writes",
    "activate_refused_hardware_read_error_no_writes",
    "activate_refused_not_verified_automatic_no_writes",
))
# Reapply is opt-in and requires a fresh, verified automatic state after resume.
# The allowlisted 0x28 state preserves firmware bit 3. An explicit pre-suspend
# preference for Firmware Automatic suppresses reapply.
AUTO_REAPPLY_EFFECTIVE_ENABLED = True
# Full zero_table entry after a real S4 hibernate power cycle uses the kernel
# native-curve validator (99-write path). Fixed-duty profiles are rejected by
# the kernel before any write; keep automatic firmware and report clearly.
ZERO_TABLE_FULL_ENTRY_PROFILES = frozenset((
    "diagnostic_xmg_v2",
    "diagnostic_xmg_v3",
    "diagnostic_xmg_v4_cpu64_60",
))
# Kept as compatibility alias for older callers/tests.
BETA_AUTO_REAPPLY_EFFECTIVE_ENABLED = AUTO_REAPPLY_EFFECTIVE_ENABLED
BETA_AUTO_REAPPLY_DISABLED_REASON = "beta_auto_reapply_effective_disabled"
RESUME_REAPPLY_ENABLED_REASON = "resume_reapply_enabled"
RESUME_REAPPLY_DISABLED_REASON = "resume_reapply_disabled"
HOST_THERMAL_WARN_C = 80.0
KERNEL_EC_THERMAL_WARN_RAW = 85
KERNEL_EC_THERMAL_HARD_RAW = 95
KERNEL_GPU_THERMAL_WARN_RAW = 85
HOST_THERMAL_HARD_C = 95.0
HOST_THERMAL_CONFIRM_RENEWALS = 3
# Physical testing on 2026-12-24 verified EC restore and fast re-entry
# with injected thermal observations. That test qualified the temporary
# recovery path used here.
THERMAL_TEMPORARY_RECOVERY_QUALIFIED = True
THERMAL_RETURN_CONFIRM_C = 78.0
THERMAL_STABLE_REQUIRED_S = 30.0
# Repeated thermal events keep the verified firmware in control for longer
# before another activation is considered.
THERMAL_REPEAT_STABLE_REQUIRED_S = 120.0
# During a verified firmware-automatic hold, hot valid readings only delay
# recovery. Repeated invalid measurements still cause a permanent fallback.
THERMAL_HOLD_HAZARD_CONFIRM_CHECKS = 3
THERMAL_RESTORE_PRECHECK_MAX_FAILURES = 3
THERMAL_TEMP_ONLY_HAZARDS = ("host_thermal_hard_limit_reached",
                             "sustained_host_thermal_anomaly")
KERNEL_THERMAL_HOLD_CODE = "post_cancel_thermal_hold_verified_automatic"
KERNEL_THERMAL_HOLD_HAZARD = "sustained_kernel_thermal_anomaly"

class HostThermalReader:
    """Read-only mandatory host thermal safety telemetry (hwmon coretemp +
    optional NVIDIA actual GPU temperature). No EC writes, no blackbox/logger
    dependency, no external API/AI. Missing/invalid returns None."""
    def __init__(self, hwmon_root: str = "/sys/class/hwmon",
                 nvidia_smi: str = "/usr/bin/nvidia-smi"):
        self.hwmon_root = Path(hwmon_root)
        self.nvidia_smi = nvidia_smi

    def _read_coretemp(self):
        try:
            hwmons = sorted(self.hwmon_root.glob("hwmon*"))
        except OSError:
            return None
        for h in hwmons:
            try:
                name = (h / "name").read_text().strip()
            except OSError:
                continue
            if name != "coretemp":
                continue
            pkg = None
            cores = []
            for inp in sorted(h.glob("temp*_input")):
                try:
                    val = int(inp.read_text().strip()) / 1000.0
                except Exception:
                    continue
                if not math.isfinite(val) or val <= 0.0 or val > 150.0:
                    continue
                label = ""
                try:
                    label = (inp.with_name(inp.name.replace("_input", "_label"))).read_text().strip().lower()
                except OSError:
                    pass
                if "package" in label or label in ("physical id 0", "tctl", "tdie"):
                    pkg = val if pkg is None else max(pkg, val)
                else:
                    cores.append(val)
            if pkg is None:
                try:
                    pkg = int((h / "temp1_input").read_text().strip()) / 1000.0
                except Exception:
                    pkg = None
            if pkg is not None and cores:
                return pkg, max(cores)
        return None

    def _read_gpu(self):
        try:
            r = subprocess.run([self.nvidia_smi, "--query-gpu=temperature.gpu",
                                "--format=csv,noheader,nounits"],
                               capture_output=True, text=True, timeout=1.5)
        except Exception:
            return None
        if r.returncode != 0:
            return None
        try:
            val = float(r.stdout.strip().splitlines()[0].strip())
        except Exception:
            return None
        if not math.isfinite(val) or val <= 0.0 or val > 150.0:
            return None
        return val

    def read(self):
        core = self._read_coretemp()
        gpu = self._read_gpu()
        if core is None or gpu is None:
            return None
        return {"coretemp_pkg_c": core[0], "coretemp_max_core_c": core[1],
                "gpu_c": gpu}

class BackendError(RuntimeError):
    pass

class SysfsBackend:
    def __init__(self, control_path: str, status_path: str):
        self.control_path = Path(control_path)
        self.status_path = Path(status_path)

    def write_control(self, text: str) -> None:
        data = (text.strip() + "\n").encode()
        if not data or b"\n" in data[:-1]:
            raise BackendError("invalid control line")
        try:
            fd = os.open(str(self.control_path), os.O_WRONLY | os.O_CLOEXEC)
        except OSError as exc:
            raise BackendError(f"control open failed: {exc!r}") from exc
        try:
            os.write(fd, data)
        except OSError as exc:
            raise BackendError(f"control write failed: {exc!r}") from exc
        finally:
            os.close(fd)

    def read_status(self) -> dict[str, str]:
        try:
            text = self.status_path.read_text(encoding="utf-8")
        except OSError as exc:
            raise BackendError(f"status read failed: {exc!r}") from exc
        out: dict[str, str] = {}
        for line in text.splitlines():
            if not line.strip():
                continue
            if "=" not in line:
                raise BackendError("malformed status line")
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
        if "state" not in out:
            raise BackendError("status missing state")
        return out

def _is_true(st: dict, key: str) -> bool:
    return st.get(key) == "1"

class FanService:
    def __init__(self, backend, store: ProfileStore, *, lease_ms: int = DEFAULT_LEASE_MS,
                 heartbeat_interval_s: float = DEFAULT_HEARTBEAT_S,
                 token_factory=None, clock=None, thermal_reader=None,
                 thermal_recovery_qualified: bool = False,
                 power_profiles=None):
        if not (5000 <= int(lease_ms) <= 30000):
            raise ValueError("lease_ms must be 5000..30000")
        if not (1.0 <= float(heartbeat_interval_s) <= float(lease_ms) / 2000.0):
            raise ValueError("heartbeat interval must be >=1s and <= lease/2")
        self.backend = backend
        self.store = store
        self.lease_ms = int(lease_ms)
        self.heartbeat_interval_s = float(heartbeat_interval_s)
        self.token_factory = token_factory or (lambda n: secrets.token_hex(n))
        self.clock = clock or time.monotonic
        self.thermal_reader = thermal_reader
        try:
            # Root service only: unprivileged unit-test instances must never
            # touch the host battery module sysfs. Tests may inject a fake.
            self.battery = (BatteryProductController(store.state_dir)
                            if (BatteryProductController and os.geteuid() == 0) else None)
        except Exception:
            self.battery = None
        self._battery_start_info = None
        # Ubuntu power-profiles-daemon coupling is optional and injected in
        # tests. Only the root service talks to the host PPD daemon; battery
        # charging profiles are never touched here.
        if power_profiles is not None:
            self.power_profiles = power_profiles
        elif os.geteuid() == 0 and PowerProfilesController is not None:
            self.power_profiles = PowerProfilesController()
        else:
            self.power_profiles = None
        self.active_linked_power_profile: str | None = None
        self.last_active_linked_power_profile: str | None = None
        self.last_power_profile_result: dict | None = None
        self.early_suspend_reapply_linked_power_profile: str | None = None
        self.resume_candidate_linked_power_profile: str | None = None
        self.resume_reapply_pending_linked_power_profile: str | None = None
        self.host_thermal_warn_streak = 0
        self.last_safety_hazard = ""
        self.token: str | None = None
        self.seq = 0
        self.active_profile: str | None = None
        self.next_heartbeat: float | None = None
        self.auto_reapply_budget_s: float | None = None
        self.auto_reapply_deadline: float | None = None
        self.auto_reapply_restore_count = 0
        self.stop_requested = False
        self.started = False
        self.fault_mode = False
        self.host_thermal_warn_streak = 0
        self.last_safety_hazard = ""
        self.pending_ref_reconcile = False
        self.next_ref_reconcile_check = None
        self.next_idle_poll: float | None = None
        self.activation_blocked_mode = False
        self.activation_blocked_reason: str | None = None
        self.thermal_recovery_qualified = bool(thermal_recovery_qualified)
        self.thermal_pending: dict | None = None
        self.thermal_recovery_attempts = 0
        self.next_thermal_check: float | None = None
        self.thermal_safety: dict = {"active": False, "state": "none"}
        self.last_active_profile: str | None = None
        self.power_transition_observed = False
        self.resume_candidate_profile: str | None = None
        self.resume_candidate_source: str | None = None
        # In-memory one-shot intent recorded when the early userspace sleep
        # hook restores an active custom session before kernel PM entry. Not
        # persisted: a service restart during/after PM never auto-applies from
        # stale intent. Bound to expected kernel PM generation +1.
        self.early_suspend_reapply_candidate: str | None = None
        self.early_suspend_reapply_expected_generation: int | None = None
        self.resume_reapply_pending_candidate: str | None = None
        self.resume_reapply_pending_generation: int | None = None
        self.resume_reapply_pending_source: str | None = None
        self.resume_reapply_pending_deadline: float | None = None
        self.resume_reapply_next_attempt: float | None = None
        self.resume_reapply_retry_count = 0
        self.resume_reapply_last_error: str | None = None
        self.resume_reapply_last_skip_reason: str | None = None
        self.resume_reapply_suppressed = False
        self.pm_transition_event_generation: int | None = None
        self.pm_state_corrupt = False
        self.last_pm_generation: int | None = None
        self.suppressed_pm_generation: int | None = None
        self.restore_override_pending = False
        self.startup_generation_baseline_pending = True
        self.pm_state_persist_failed = False
        try:
            rs = self.store.load_resume_reapply_state()
            self.last_pm_generation = rs.get("last_seen_pm_generation")
            self.suppressed_pm_generation = rs.get("suppressed_pm_generation")
            self.restore_override_pending = bool(rs.get("restore_override_pending", False))
        except Exception as exc:
            self.pm_state_corrupt = True
            self._log("resume_reapply_state_invalid_fail_closed", error=repr(exc))

    # -- status/helpers -------------------------------------------------
    def _persist_pm_state(self) -> bool:
        try:
            self.store.save_resume_reapply_state({
                "last_seen_pm_generation": self.last_pm_generation,
                "suppressed_pm_generation": self.suppressed_pm_generation,
                "restore_override_pending": self.restore_override_pending})
            self.pm_state_persist_failed = False
            return True
        except Exception as exc:
            self.pm_state_persist_failed = True
            self._log("resume_reapply_state_persist_failed", error=repr(exc))
            return False

    def _stored_linked_power_profile(self, profile_id: str | None) -> str | None:
        if not profile_id:
            return None
        try:
            target = self.store.load_boot_restore()
        except Exception:
            return None
        if target.get("profile_id") != profile_id:
            return None
        linked = target.get("linked_power_profile")
        return linked if is_valid_power_profile(linked) else None

    def _resolve_linked_power_profile(self, profile_id: str | None,
                                       explicit: str | None = None) -> str | None:
        """Resolve the Ubuntu power mode linked to a fan profile.

        Explicit request values win; otherwise the active/last session target
        and finally the validated root boot-restore target are used. Unknown
        or legacy state conservatively defaults to Balanced.
        """
        if explicit is not None:
            return explicit if is_valid_power_profile(explicit) else None
        if profile_id and self.active_profile == profile_id and self.active_linked_power_profile:
            return self.active_linked_power_profile
        if profile_id and self.last_active_profile == profile_id and self.last_active_linked_power_profile:
            return self.last_active_linked_power_profile
        stored = self._stored_linked_power_profile(profile_id)
        if stored:
            return stored
        return DEFAULT_POWER_PROFILE

    def _apply_power_profile(self, mode: str, reason: str) -> dict:
        """Best-effort PPD switch through the official PPD interface.

        Never writes sysfs/EPP/governor state and never rolls back a confirmed
        fan activation on failure; the result (including the actual active
        mode) is returned to the caller/UI for a localized warning.
        """
        requested = mode if is_valid_power_profile(mode) else None
        if requested is None:
            res = {"ok": False, "error": "invalid_power_profile",
                   "requested": mode, "active": None, "changed": False}
        elif self.power_profiles is None:
            res = {"ok": False, "error": "power_profiles_unavailable",
                   "requested": requested, "active": None, "changed": False}
        else:
            try:
                res = dict(self.power_profiles.set_mode(requested))
            except Exception as exc:
                res = {"ok": False, "error": "power_profiles_controller_error",
                       "requested": requested, "active": None, "changed": False,
                       "detail": type(exc).__name__}
        res.setdefault("requested", requested)
        res.setdefault("active", None)
        res.setdefault("changed", False)
        res["reason"] = reason
        self.last_power_profile_result = res
        self._log("power_profile_applied" if res.get("ok") else "power_profile_switch_failed",
                  reason=reason, requested=res.get("requested"),
                  active=res.get("active"), error=res.get("error"))
        return res

    @staticmethod
    def _pm_generation_int(st: dict) -> int | None:
        raw = st.get("pm_transition_generation")
        if raw is None or raw == "":
            return None
        try:
            v = int(raw)
        except Exception:
            return None
        return v if v >= 0 else None

    @staticmethod
    def _split_anomaly_blocked(st: dict) -> bool:
        """Conservative observation-only class: exact known split anomaly,
        never verified automatic, no held ref/lease/session and no fault."""
        return (st.get("state") == SPLIT_ANOMALY_STATE and
                not _is_true(st, "fault_requires_review") and
                not _is_true(st, "hardware_auto_verified") and
                not _is_true(st, "session_active") and
                not _is_true(st, "lease_armed") and
                not _is_true(st, "module_ref_held") and
                not _is_true(st, "release_ref_pending") and
                not _is_true(st, "watchdog_claimed"))

    @staticmethod
    def _userspace_prepared_only(st: dict) -> bool:
        """True only for the explicit early userspace preparation phase, not
        for an entered kernel PM transition or resume verification."""
        return (_is_true(st, "power_transition_prepared") and
                st.get("pm_phase") == "userspace_prepared" and
                _is_true(st, "pm_userspace_prepared") and
                not _is_true(st, "pm_kernel_transition_started") and
                not _is_true(st, "resume_pending"))

    def _activation_blocked_error(self, st: dict, reason: str,
                                  *, write_runtime: bool = False) -> dict:
        self._remember_active_profile()
        self._clear_session()
        self.activation_blocked_mode = True
        self.activation_blocked_reason = SPLIT_ANOMALY_REASON
        self.pending_ref_reconcile = False
        self.next_ref_reconcile_check = None
        self.power_transition_observed = False
        self.resume_candidate_profile = None
        self.resume_candidate_source = None
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("activation_blocked")
        self.resume_reapply_suppressed = True
        if write_runtime:
            self._write_runtime(SPLIT_ANOMALY_RUNTIME_STATE,
                                st.get("retained_profile") or None,
                                st.get("state"),
                                f"split_anomaly_activation_blocked:{reason}")
        self._log("activation_blocked_split_anomaly", reason=reason,
                  state=st.get("state"), last_code=st.get("last_code"),
                  retained_profile=st.get("retained_profile"),
                  hardware_auto_verified=st.get("hardware_auto_verified"),
                  module_ref_held=st.get("module_ref_held"),
                  saved_profile_preserved=True, auto_applied=False)
        return {"ok": False,
                "error": "split_anomaly_activation_blocked_requires_regular_reboot",
                "activation_blocked": True,
                "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                "hardware_state": st.get("state"),
                "last_code": st.get("last_code"),
                "retained_profile": st.get("retained_profile"),
                "hardware_auto_verified": st.get("hardware_auto_verified"),
                "saved_profile_preserved": True,
                "auto_applied": False}

    def _note_pm_transition_generation(self, st: dict) -> None:
        """Qualify an actually completed kernel PM prepare/complete transition
        independently of whether an intermediate prepared/resume-pending state
        was observed. Watchdog restores, fault recovery, service restarts and
        profile changes do not increment this kernel generation."""
        if self.pm_state_corrupt:
            return
        gen = self._pm_generation_int(st)
        if gen is None:
            return
        if self.startup_generation_baseline_pending:
            self.startup_generation_baseline_pending = False
            prior = self.last_pm_generation
            persisted_override = self.restore_override_pending
            pending_transition = self._power_or_resume_pending(st)
            self.last_pm_generation = gen
            self.power_transition_observed = False
            self.resume_candidate_profile = None
            self.resume_candidate_source = None
            self.resume_candidate_linked_power_profile = None
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("new_pm_generation")
            self.resume_reapply_suppressed = False
            self.pm_transition_event_generation = None
            self.suppressed_pm_generation = None
            if pending_transition:
                # Service restarted while a PM transition is still pending:
                # fail closed for the upcoming completion (no reapply from
                # persisted/stale intent), but keep automatic reconciliation.
                self.restore_override_pending = True
                self._persist_pm_state()
                self._log("service_restart_during_pending_pm_fail_closed_no_reapply",
                          generation=gen, persisted_override=persisted_override)
            else:
                changed = prior is not None and prior != gen
                self.restore_override_pending = False
                if changed:
                    self.pending_ref_reconcile = (st.get("state") == "recovered_automatic" and
                                                  _is_true(st, "module_ref_held"))
                    if self.pending_ref_reconcile:
                        self.next_ref_reconcile_check = self.clock()
                    self._persist_pm_state()
                    self._log("pm_generation_change_observed_at_service_restart_no_reapply",
                              previous=prior, generation=gen,
                              persisted_restore_override=persisted_override)
                else:
                    self._persist_pm_state()
                    self._log("pm_transition_generation_baseline_initialized",
                              generation=gen, previously_persisted=prior is not None)
            return
        if self.last_pm_generation is None:
            self.last_pm_generation = gen
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("generation_baseline")
            self._persist_pm_state()
            self._log("pm_transition_generation_baseline_initialized", generation=gen)
            return
        if gen == self.last_pm_generation:
            return
        if gen < self.last_pm_generation:
            # Module reload/generation reset is not a suspend/resume completion.
            self._log("pm_transition_generation_reset_no_reapply",
                      previous=self.last_pm_generation, current=gen)
            self.last_pm_generation = gen
            self.power_transition_observed = False
            self.resume_candidate_profile = None
            self.resume_candidate_source = None
            self.resume_candidate_linked_power_profile = None
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("generation_reset")
            self.resume_reapply_suppressed = False
            self.pm_transition_event_generation = None
            self.suppressed_pm_generation = None
            # Preserve an explicit user restore override across module reload;
            # only the old-generation suppression token is invalidated.
            self._persist_pm_state()
            return
        if self._split_anomaly_blocked(st):
            self.last_pm_generation = gen
            self.pm_transition_event_generation = gen
            self.power_transition_observed = False
            self.resume_candidate_profile = None
            self.resume_candidate_source = None
            self.resume_candidate_linked_power_profile = None
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("split_anomaly_blocked")
            self.resume_reapply_suppressed = True
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
            self.activation_blocked_mode = True
            self.activation_blocked_reason = SPLIT_ANOMALY_REASON
            self._persist_pm_state()
            self._write_runtime(SPLIT_ANOMALY_RUNTIME_STATE,
                                st.get("retained_profile") or None,
                                st.get("state"),
                                "pm_transition_split_anomaly_activation_blocked")
            self._log("pm_transition_completed_split_anomaly_activation_blocked",
                      generation=gen, state=st.get("state"),
                      last_code=st.get("last_code"),
                      retained_profile=st.get("retained_profile"),
                      hardware_auto_verified=st.get("hardware_auto_verified"),
                      module_ref_held=st.get("module_ref_held"),
                      auto_reapply=False)
            return
        from_custom = _is_true(st, "pm_last_from_custom")
        candidate = str(st.get("pm_last_custom_profile") or "")
        suppressed = bool(self.restore_override_pending or
                          self.suppressed_pm_generation == gen)
        # Kernel pre-suspend intent is available when the kernel PM prepare ran
        # while custom was active. When the early userspace sleep hook already
        # restored custom before kernel PM entry, the kernel correctly records
        # from_custom=0; use only the in-memory one-shot intent armed by that
        # successful early suspend_prepare and bound to this exact generation.
        early_candidate = None
        early_linked = None
        if (self.early_suspend_reapply_candidate and
                self.early_suspend_reapply_expected_generation == gen):
            early_candidate = self.early_suspend_reapply_candidate
            early_linked = self.early_suspend_reapply_linked_power_profile
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("new_pm_generation")
        kernel_candidate = candidate if (from_custom and candidate) else None
        chosen_linked = None
        if kernel_candidate:
            chosen_candidate = kernel_candidate
            candidate_source = "kernel_pre_suspend_active_custom"
            chosen_linked = self._resolve_linked_power_profile(kernel_candidate)
        elif early_candidate and not suppressed and not self.restore_override_pending:
            chosen_candidate = early_candidate
            candidate_source = "early_userspace_suspend_prepare"
            chosen_linked = (early_linked or
                             self._resolve_linked_power_profile(early_candidate))
        else:
            chosen_candidate = None
            candidate_source = None
        self.last_pm_generation = gen
        if self.restore_override_pending:
            self.suppressed_pm_generation = gen
            self.restore_override_pending = False
        self.pm_transition_event_generation = gen
        self.power_transition_observed = True
        self.resume_reapply_suppressed = suppressed
        self.resume_candidate_profile = chosen_candidate
        self.resume_candidate_source = candidate_source
        self.resume_candidate_linked_power_profile = chosen_linked if chosen_candidate else None
        self.pending_ref_reconcile = True
        if self.next_ref_reconcile_check is None or self.next_ref_reconcile_check > self.clock():
            self.next_ref_reconcile_check = self.clock()
        self._persist_pm_state()
        self._log("pm_transition_completed_generation_observed", generation=gen,
                  pm_last_from_custom=from_custom, candidate_profile=candidate,
                  early_candidate=early_candidate, chosen_candidate=chosen_candidate,
                  candidate_source=candidate_source,
                  suppressed_by_explicit_restore=suppressed)

    def kernel_status(self) -> dict[str, str]:
        st = self.backend.read_status()
        self._note_pm_transition_generation(st)
        if self._split_anomaly_blocked(st):
            self.activation_blocked_mode = True
            self.activation_blocked_reason = SPLIT_ANOMALY_REASON
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
        elif (st.get("state") in ("loaded_automatic", "recovered_automatic") and
              _is_true(st, "hardware_auto_verified") and
              not _is_true(st, "fault_requires_review")):
            self.activation_blocked_mode = False
            self.activation_blocked_reason = None
        return st

    def _log(self, event: str, **fields) -> None:
        try:
            self.store.append_event(event, **fields)
        except Exception:
            # Logging failure must never prevent restoration.
            pass

    def current_session(self) -> bool:
        return self.active_profile is not None and self.token is not None

    def _clear_session(self) -> None:
        self.token = None
        self.seq = 0
        self.active_profile = None
        self.active_linked_power_profile = None
        self.next_heartbeat = None
        self.auto_reapply_budget_s = None
        self.auto_reapply_deadline = None

    def _clear_early_suspend_reapply_intent(self) -> None:
        self.early_suspend_reapply_candidate = None
        self.early_suspend_reapply_expected_generation = None
        self.early_suspend_reapply_linked_power_profile = None

    def _clear_resume_reapply_pending(self, reason: str | None = None) -> None:
        had = self.resume_reapply_pending_candidate
        gen = self.resume_reapply_pending_generation
        source = self.resume_reapply_pending_source
        self.resume_reapply_pending_candidate = None
        self.resume_reapply_pending_generation = None
        self.resume_reapply_pending_source = None
        self.resume_reapply_pending_linked_power_profile = None
        self.resume_reapply_pending_deadline = None
        self.resume_reapply_next_attempt = None
        self.resume_reapply_retry_count = 0
        if had and reason:
            self._log("resume_reapply_pending_cleared", reason=reason,
                      profile_id=had, generation=gen, candidate_source=source)

    def _clear_resume_intents_on_fault_or_recovery(self, reason: str) -> None:
        """Shared fail-closed cleanup for fault observation and explicit
        recovery: discard all in-memory/non-persisted resume intents/retries
        and observed-transition candidates so stale retries cannot survive."""
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending(reason)
        self.resume_candidate_profile = None
        self.resume_candidate_source = None
        self.resume_candidate_linked_power_profile = None
        self.resume_reapply_suppressed = False
        self.pm_transition_event_generation = None
        self.power_transition_observed = False

    def _write_runtime(self, state: str, profile_id: str | None, kernel_state: str | None, reason: str) -> None:
        try:
            self.store.write_runtime_applied(state, profile_id, kernel_state, reason)
        except Exception:
            self._log("runtime_state_write_failed", state=state, profile_id=profile_id)

    # -- lifecycle ------------------------------------------------------
    def _auto_idle(self, st: dict) -> bool:
        prof = st.get("retained_profile", "")
        known_ok = (prof in ("zero_table", "custom_native_curve") or
                    prof.startswith("custom_lcc_") or (prof in self.store.known))
        return (st.get("state") in ("loaded_automatic", "recovered_automatic") and
                not _is_true(st, "session_active") and not _is_true(st, "module_ref_held") and
                not _is_true(st, "fault_requires_review") and st.get("state") != "fault_safe" and
                not _is_true(st, "power_transition_prepared") and
                not _is_true(st, "resume_pending") and
                _is_true(st, "hardware_auto_verified") and known_ok)

    def _profile_available(self, profile_id: str | None) -> bool:
        """Known registry profile or currently registered validated custom LCC
        curve. Custom curves live in ProfileStore.runtime_custom (registered
        by apply/boot restore) and must participate in resume-reapply just
        like known profiles."""
        if not isinstance(profile_id, str) or not profile_id:
            return False
        try:
            self.store.profile(profile_id)
            return True
        except Exception:
            return False

    def _zero_table_full_entry_allowed(self, profile_id: str | None) -> bool:
        if not isinstance(profile_id, str):
            return False
        if profile_id in ZERO_TABLE_FULL_ENTRY_PROFILES:
            return True
        return (profile_id.startswith("custom_lcc_")
                and self._profile_available(profile_id))

    @staticmethod
    def _power_or_resume_pending(st: dict) -> bool:
        return _is_true(st, "power_transition_prepared") or _is_true(st, "resume_pending")

    @staticmethod
    def _fault_state(st: dict) -> bool:
        return _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe"

    @staticmethod
    def _idle_boost_active(st: dict) -> bool:
        """True only for verified firmware-automatic idle with native boost bit
        active and consistent. No custom session/lease/ref or fault. This is
        the temporary overlay state from the externally toggled hardware key
        or a prior idle boost; service must not auto-clear it on start."""
        return (st.get("state") in ("loaded_automatic", "recovered_automatic") and
                not _is_true(st, "session_active") and
                not _is_true(st, "lease_armed") and
                not _is_true(st, "module_ref_held") and
                not _is_true(st, "release_ref_pending") and
                not _is_true(st, "watchdog_claimed") and
                not _is_true(st, "fault_requires_review") and
                st.get("state") != "fault_safe" and
                not _is_true(st, "power_transition_prepared") and
                not _is_true(st, "resume_pending") and
                _is_true(st, "boost_active") and
                _is_true(st, "boost_consistent"))

    def _release_battery_for_fan_boost(self, reason: str) -> tuple[bool, bool]:
        if self.battery is None:
            return True, False
        try:
            res = self.battery.release_ownership_for_fan_boost()
        except Exception as exc:
            res = {"ok": False, "error": "battery_release_exception", "detail": repr(exc)}
        self._log("battery_release_for_fan_boost", reason=reason, result=res)
        return bool(res.get("ok")), bool(res.get("released"))

    def _restore_battery_after_fan_boost(self, released: bool, reason: str) -> dict:
        if not released or self.battery is None:
            return {"ok": True, "skipped": "not_released"}
        try:
            res = self.battery.restore_ownership_after_fan_boost()
        except Exception as exc:
            res = {"ok": False, "error": "battery_restore_exception", "detail": repr(exc)}
        self._log("battery_restore_after_fan_boost", reason=reason, result=res)
        return res if isinstance(res, dict) else {"ok": False, "error": "battery_restore_invalid"}

    def _clear_idle_boost_for_automatic(self, reason: str, st: dict | None = None) -> tuple[dict, bool]:
        """Clear an idle-automatic native boost bit through the only verified
        kernel path before profile apply/restore/shutdown/suspend. Never used
        for active custom sessions (their regular restore clears the bit in
        the kernel first). Returns (status, verified_ok)."""
        if st is None:
            st = self.kernel_status()
        if not self._idle_boost_active(st):
            return st, True
        rel_ok, battery_released = self._release_battery_for_fan_boost(
            f"clear_idle_boost:{reason}")
        if not rel_ok:
            self._log("idle_boost_clear_battery_release_failed", reason=reason)
            return st, False
        try:
            self.backend.write_control("boost_off")
            st2 = self.kernel_status()
        except Exception:
            if battery_released:
                self._restore_battery_after_fan_boost(battery_released,
                                                      f"clear_idle_boost_error:{reason}")
            raise
        battery_ok = True
        if battery_released:
            bres = self._restore_battery_after_fan_boost(
                battery_released, f"clear_idle_boost:{reason}")
            battery_ok = bool(bres.get("ok"))
            if battery_ok:
                try:
                    st2 = self.kernel_status()
                except BackendError as exc:
                    self._log("idle_boost_clear_status_after_battery_error",
                              reason=reason, error=repr(exc))
                    return st2, False
        ok = (battery_ok and
              not _is_true(st2, "boost_active") and
              _is_true(st2, "boost_consistent") and
              st2.get("state") in ("loaded_automatic", "recovered_automatic") and
              not _is_true(st2, "session_active") and
              not _is_true(st2, "module_ref_held") and
              not _is_true(st2, "fault_requires_review") and
              _is_true(st2, "hardware_auto_verified"))
        self._log("idle_boost_cleared_for_automatic" if ok else "idle_boost_clear_failed",
                  reason=reason, boost_active=_is_true(st2, "boost_active"),
                  boost_consistent=_is_true(st2, "boost_consistent"),
                  hardware_auto_verified=_is_true(st2, "hardware_auto_verified"),
                  battery_restored=battery_ok,
                  state=st2.get("state"), last_code=st2.get("last_code"))
        return st2, ok

    def _remember_active_profile(self) -> None:
        if self.active_profile:
            self.last_active_profile = self.active_profile
            if self.active_linked_power_profile:
                self.last_active_linked_power_profile = self.active_linked_power_profile

    def _defer_power_transition(self, st: dict, reason: str, now: float | None = None) -> dict:
        """Prepared/resume-pending kernel state: never send heartbeat,
        reconcile or restore commands based on a stale userspace session."""
        self._remember_active_profile()
        self._clear_session()
        self.power_transition_observed = True
        self.pending_ref_reconcile = True
        self.next_ref_reconcile_check = (self.clock() if now is None else now) + self.heartbeat_interval_s
        self._write_runtime("unknown", st.get("retained_profile") or None, st.get("state"),
                            f"power_transition_or_resume_pending:{reason}")
        self._log("control_deferred_power_transition_or_resume_pending", reason=reason,
                  state=st.get("state"), last_code=st.get("last_code"),
                  power_transition_prepared=_is_true(st, "power_transition_prepared"),
                  resume_pending=_is_true(st, "resume_pending"),
                  module_ref_held=_is_true(st, "module_ref_held"))
        return {"ok": True, "skipped": "power_transition_prepared_or_resume_pending",
                "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                "resume_pending": _is_true(st, "resume_pending")}

    def _fault_deferred(self, st: dict, reason: str) -> dict:
        self._remember_active_profile()
        self._clear_session()
        self.fault_mode = True
        self.pending_ref_reconcile = False
        self.next_ref_reconcile_check = None
        self.power_transition_observed = False
        self.resume_candidate_profile = None
        self.resume_candidate_source = None
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("fault_deferred")
        self.resume_reapply_suppressed = False
        self.pm_transition_event_generation = None
        self._write_runtime("fault_safe", st.get("retained_profile") or None, st.get("state"),
                            f"fault_deferred:{reason}")
        self._log("stale_control_deferred_fault_safe", reason=reason, state=st.get("state"),
                  last_code=st.get("last_code"), fault_reason=st.get("fault_reason"))
        return {"ok": False, "error": "fault_safe_requires_review_no_control", "reason": reason,
                "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                "fault_requires_review": True}

    @staticmethod
    def _fresh_activation_telemetry_ok(st: dict) -> tuple[bool, str]:
        """Require fresh valid EC/PWM/RPM telemetry from kernel status before
        any new profile activation. CPU/GPU host thermal is validated by the
        mandatory HostThermalReader pre/post checks as well."""
        if st.get("telemetry_status") != "ok":
            return False, f"telemetry_status:{st.get('telemetry_status')!r}"
        try:
            ec_raw = int(st.get("ec_temp_raw"))
            ec = ec_raw & 0x7f
            gc = int(st.get("ec_gpu_candidate_raw"))
            p1 = int(st.get("pwm_primary")); p2 = int(st.get("pwm_secondary"))
            r1 = int(st.get("rpm_primary")); r2 = int(st.get("rpm_secondary"))
        except Exception:
            return False, "ec_or_fan_telemetry_missing_or_invalid"
        if ec <= 0 or ec > KERNEL_EC_THERMAL_HARD_RAW:
            return False, f"ec_temp_out_of_range:{ec}"
        if gc <= 0 or gc > 120:
            return False, f"ec_gpu_candidate_out_of_range:{gc}"
        if not (0 <= p1 <= 255 and 0 <= p2 <= 255 and 0 <= r1 <= 30000 and 0 <= r2 <= 30000):
            return False, "pwm_rpm_out_of_range"
        return True, "ok"

    def _resume_reapply_thermal_ready(self, st: dict) -> tuple[bool, dict]:
        """Return whether fresh EC/GPU/host thermal telemetry is below warning
        thresholds so a delayed automatic reapply will not immediately be
        restored by the kernel/service thermal safety monitors. Invalid
        telemetry is left to the normal apply precheck/retry path."""
        tel_ok, tel_why = self._fresh_activation_telemetry_ok(st)
        if not tel_ok:
            return True, {"note": f"telemetry_invalid_handled_by_apply:{tel_why}"}
        try:
            ec = int(st.get("ec_temp_raw")) & 0x7f
            gc = int(st.get("ec_gpu_candidate_raw"))
        except Exception as exc:
            return True, {"note": f"telemetry_parse_handled_by_apply:{exc!r}"}
        reasons = []
        if ec >= KERNEL_EC_THERMAL_WARN_RAW:
            reasons.append(f"ec_temp_at_or_above_kernel_warn:{ec}")
        if gc >= KERNEL_GPU_THERMAL_WARN_RAW:
            reasons.append(f"gpu_candidate_at_or_above_kernel_warn:{gc}")
        host_max = None
        if self.thermal_reader is not None:
            try:
                t = self.thermal_reader.read()
            except Exception as exc:
                self._log("resume_reapply_thermal_wait_host_read_exception", error=repr(exc))
                t = None
            if not isinstance(t, dict):
                reasons.append("host_thermal_telemetry_unavailable")
            else:
                try:
                    vals = [float(t[k]) for k in ("coretemp_pkg_c", "coretemp_max_core_c", "gpu_c")]
                    if not all(math.isfinite(v) and 0.0 < v <= 150.0 for v in vals):
                        raise ValueError("range")
                    host_max = max(vals)
                    if host_max >= HOST_THERMAL_WARN_C:
                        reasons.append(f"host_thermal_at_or_above_warn:{host_max}")
                except Exception:
                    reasons.append("host_thermal_telemetry_invalid")
        return (not reasons), {"ec_temp_raw_masked": ec, "gpu_candidate_raw": gc,
                               "host_max_c": host_max, "reasons": reasons}

    def _load_resume_reapply_setting(self) -> dict:
        try:
            return self.store.load_resume_reapply_setting()
        except Exception as exc:
            self._log("resume_reapply_setting_invalid", error=repr(exc))
            return {"enabled": False, "source": "invalid_fail_closed"}

    def start(self) -> dict:
        """Wrapper: coordinate battery ownership release/adoption around the
        existing fan startup verification on every return path."""
        self._battery_start_info = None
        if self.battery is not None:
            try:
                self._battery_start_info = self.battery.before_fan_start()
                self._log("battery_before_fan_start", result=self._battery_start_info)
            except Exception as exc:
                self._log("battery_before_fan_start_exception", error=repr(exc))
        try:
            out = self._start_inner()
        except Exception:
            if self.battery is not None:
                try:
                    b = self.battery.abort_fan_start_restore(self._battery_start_info)
                    self._log("battery_start_abort_restore", result=b)
                except Exception as exc:
                    self._log("battery_start_abort_restore_exception", error=repr(exc))
            raise
        if not isinstance(out, dict):
            return out
        if not out.get("ok"):
            if self.battery is not None:
                try:
                    # Do not reacquire ownership while fan is fault/pending;
                    # clear suspending only and leave module-state for later
                    # verified tick after fault release.
                    b = self.battery.abort_fan_start_restore(self._battery_start_info,
                                                             allow_reacquire=False)
                    self._log("battery_start_abort_restore", result=b)
                    out["battery_start_abort"] = b
                except Exception as exc:
                    self._log("battery_start_abort_restore_exception", error=repr(exc))
            return out
        out = self._battery_finish_start(out)
        if (out.get("ok") and not out.get("auto_applied")
                and not out.get("waiting_for_resume_verification")
                and not out.get("fault_mode") and not out.get("activation_blocked")):
            boot_restore = self._maybe_boot_restore()
            if boot_restore is not None:
                out["boot_restore"] = boot_restore
                if boot_restore.get("ok") is True:
                    out["auto_applied"] = True
                    out["active_profile"] = boot_restore.get("profile_id")
        return out

    def _start_inner(self) -> dict:
        """Inspect kernel state at service start; never auto-apply a profile.

        If a previous service instance died while custom control remained
        active, immediately request regular retained-table restore.  A
        completed watchdog expiry restore may leave a module ref pending;
        reconcile releases it after fresh read-only verification.  Startup
        only reports success after verified automatic idle state.
        """
        try:
            st = self.kernel_status()
            if _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe":
                self._log("service_start_fault_requires_review", last_code=st.get("last_code"),
                          fault_reason=st.get("fault_reason"))
                self._write_runtime("fault_safe", st.get("retained_profile") or None,
                                    st.get("state"), "service_start_fault")
                self.started = True
                self.fault_mode = True
                return {"ok": False, "fault_mode": True, "error": "fault_requires_review", "kernel": st}
            if self._userspace_prepared_only(st) and not self._fault_state(st):
                self._log("service_start_stale_userspace_prepared_cancelling",
                          kernel_state=st.get("state"), last_code=st.get("last_code"),
                          pm_phase=st.get("pm_phase"))
                c_res = self.suspend_cancel()
                if not c_res.get("ok"):
                    # If kernel PM became active, defer as normal; fault mode
                    # was already set by suspend_cancel on fail-closed errors.
                    st = self.kernel_status()
                    if self._fault_state(st) or self.fault_mode:
                        self._write_runtime("fault_safe", st.get("retained_profile") or None,
                                            st.get("state"), "service_start_stale_cancel_fault")
                        self.started = True
                        self.fault_mode = True
                        return {"ok": False, "fault_mode": True,
                                "error": "stale_userspace_prepare_cancel_fault",
                                "cancel": c_res, "kernel": st}
                    if self._power_or_resume_pending(st):
                        out = self._defer_power_transition(st, "service_start_stale_cancel_refused")
                        self.started = True
                        self.fault_mode = False
                        return {"ok": True, "kernel_state": st.get("state"),
                                "waiting_for_resume_verification": True,
                                "auto_applied": False, "skipped": out.get("skipped"),
                                "cancel": c_res}
                    self._write_runtime("unknown", st.get("retained_profile") or None,
                                        st.get("state"), "service_start_stale_cancel_refused")
                    self.started = True
                    return {"ok": False, "error": "stale_userspace_prepare_cancel_refused",
                            "cancel": c_res, "kernel": st}
                self._log("service_start_stale_userspace_prepared_cancelled",
                          cancel_code=c_res.get("last_code"),
                          activation_blocked=bool(c_res.get("activation_blocked")))
                st = self.kernel_status()
            if self._split_anomaly_blocked(st):
                self.started = True
                self.fault_mode = False
                blocked = self._activation_blocked_error(
                    st, "service_start", write_runtime=True)
                self._log("service_start_split_anomaly_activation_blocked",
                          kernel_state=st.get("state"), last_code=st.get("last_code"),
                          retained_profile=st.get("retained_profile"),
                          saved_profile_preserved=True)
                blocked.update({"service_running": True, "kernel": st})
                return blocked
            if self._power_or_resume_pending(st):
                out = self._defer_power_transition(st, "service_start")
                self.started = True
                self.fault_mode = False
                return {"ok": True, "kernel_state": st.get("state"),
                        "waiting_for_resume_verification": True, "auto_applied": False,
                        "skipped": out.get("skipped")}
            if st.get("state") == "controlled_active" or _is_true(st, "session_active"):
                self._log("startup_detected_active_session_restoring", last_code=st.get("last_code"))
                self.backend.write_control("restore")
                st = self.kernel_status()
                if _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe":
                    self._log("startup_restore_entered_fault", last_code=st.get("last_code"),
                              state=st.get("state"))
                    self._write_runtime("fault_safe", st.get("retained_profile") or None,
                                        st.get("state"), "startup_restore_fault")
                    self.started = True
                    self.fault_mode = True
                    return {"ok": False, "fault_mode": True, "error": "startup_restore_fault_safe", "kernel": st}
                if st.get("state") == "controlled_active" or _is_true(st, "session_active"):
                    self._log("startup_restore_failed", last_code=st.get("last_code"))
                    self._write_runtime("unknown", None, st.get("state"), "startup_restore_failed")
                    return {"ok": False, "error": "startup_restore_failed", "kernel": st}
            if st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held"):
                self.backend.write_control("reconcile")
                st = self.kernel_status()
                if _is_true(st, "module_ref_held") or _is_true(st, "fault_requires_review"):
                    self._log("startup_reconcile_failed", last_code=st.get("last_code"),
                              state=st.get("state"))
                    fault = (_is_true(st, "fault_requires_review") or
                             st.get("state") == "fault_safe" or
                             _is_true(st, "power_transition_prepared"))
                    self._write_runtime("fault_safe" if fault else "unknown",
                                        st.get("retained_profile") or None, st.get("state"),
                                        "startup_reconcile_failed")
                    if fault:
                        self.started = True
                        self.fault_mode = True
                        return {"ok": False, "fault_mode": True, "error": "startup_reconcile_fault_safe",
                                "kernel": st}
                    return {"ok": False, "error": "startup_reconcile_failed", "kernel": st}
            idle_boost_startup = self._idle_boost_active(st)
            if idle_boost_startup:
                # Preserve actual hardware state from a physical key/leftover
                # idle boost; never auto-clear or auto-reapply on service start.
                self._log("startup_idle_boost_preserved", boost_active=True,
                          boost_consistent=True, state=st.get("state"),
                          last_code=st.get("last_code"))
            if (st.get("state") in ("loaded_automatic", "recovered_automatic") and
                    not _is_true(st, "session_active") and not _is_true(st, "module_ref_held") and
                    not _is_true(st, "fault_requires_review") and not idle_boost_startup):
                # Read-only hardware verification before claiming automatic idle.
                self.backend.write_control("verify_automatic")
                st = self.kernel_status()
                self._log("startup_hardware_verification", state=st.get("state"),
                          last_code=st.get("last_code"),
                          hardware_auto_verified=st.get("hardware_auto_verified"),
                          retained_profile=st.get("retained_profile"))
                idle_boost_startup = self._idle_boost_active(st)
            if not self._auto_idle(st) and not idle_boost_startup:
                self._log("startup_state_not_verified_automatic_idle", state=st.get("state"),
                          last_code=st.get("last_code"),
                          hardware_auto_verified=st.get("hardware_auto_verified"),
                          retained_profile=st.get("retained_profile"))
                self._write_runtime("unknown", st.get("retained_profile") or None, st.get("state"),
                                    "startup_state_not_automatic_idle")
                self.started = True
                self.fault_mode = True
                return {"ok": False, "fault_mode": True,
                        "error": "hardware_automatic_state_not_verified",
                        "last_code": st.get("last_code"), "kernel": st}
        except BackendError as exc:
            self._log("service_start_backend_error", error=repr(exc))
            return {"ok": False, "error": "backend_error_startup", "detail": repr(exc)}
        self._clear_session()
        self.started = True
        self.fault_mode = False
        self.pending_ref_reconcile = False
        self.next_ref_reconcile_check = None
        self.host_thermal_warn_streak = 0
        self._write_runtime("automatic", st.get("retained_profile") or None, st.get("state"),
                            "service_started_no_auto_apply")
        extra = None
        if self.power_transition_observed and self._auto_idle(st):
            extra = self._finish_resume_after_verified_idle(st, self.clock())
        if extra is not None and extra.get("auto_applied") and self.current_session():
            try:
                st_final = self.kernel_status()
            except BackendError:
                st_final = st
            self._log("service_started_resume_reapply_controlled_active",
                      profile_id=self.active_profile, kernel_state=st_final.get("state"),
                      last_code=st_final.get("last_code"))
            out = {"ok": True, "kernel_state": st_final.get("state"),
                   "active_profile": self.active_profile, "auto_applied": True,
                   "resume_reapply": extra}
            return out
        self._log("service_started_no_profile_auto_applied", state=st.get("state"),
                  retained_profile=st.get("retained_profile"), last_code=st.get("last_code"),
                  boost_active=_is_true(st, "boost_active"))
        out = {"ok": True, "kernel_state": st.get("state"), "auto_applied": False}
        if extra is not None:
            out["resume_reapply"] = extra
        return self._battery_finish_start(out)

    def _maybe_boot_restore(self) -> dict | None:
        """Optional explicit opt-in startup restore of the saved fan profile.

        Runs only after the normal service startup has verified firmware
        automatic idle state and battery startup reconciliation succeeded.
        Uses the unchanged qualified apply() path (including lease/heartbeat,
        validation, split/fault/power-transition and safety checks). Never
        retries automatically; failure leaves firmware automatic and logs a
        concrete reason.
        """
        try:
            setting = self.store.load_boot_restore()
        except Exception as exc:
            self._log("boot_restore_setting_invalid_fail_closed", error=repr(exc))
            return {"attempted": False, "skipped": "boot_restore_setting_invalid"}
        enabled = setting.get("enabled") is True
        if not enabled:
            if setting.get("source") != "default_disabled":
                self._log("boot_restore_disabled_no_action")
            return None
        profile_id = setting.get("profile_id")
        if not profile_id:
            self._log("boot_restore_enabled_no_saved_profile")
            return {"attempted": False, "skipped": "no_saved_profile"}
        if setting.get("migrated_gpu_endpoint"):
            self._log("boot_restore_target_migrated_gpu_endpoint",
                      profile_id=profile_id,
                      table_sha256=setting.get("table_sha256"))
        if profile_id.startswith("custom_lcc_"):
            try:
                self.store.register_custom_profile(profile_id, setting.get("custom_table_hex"))
            except Exception as exc:
                self._log("boot_restore_custom_profile_invalid_fail_closed",
                          profile_id=profile_id, error=repr(exc))
                return {"attempted": False, "skipped": "invalid_saved_custom_profile"}
        else:
            try:
                prof = self.store.profile(profile_id)
            except Exception as exc:
                self._log("boot_restore_profile_unknown_fail_closed",
                          profile_id=profile_id, error=repr(exc))
                return {"attempted": False, "skipped": "unknown_saved_profile"}
            if prof.get("table_sha256") != setting.get("table_sha256"):
                self._log("boot_restore_profile_hash_mismatch_fail_closed",
                          profile_id=profile_id)
                return {"attempted": False, "skipped": "profile_hash_mismatch"}
        if self.fault_mode or self.activation_blocked_mode:
            self._log("boot_restore_skipped_fault_or_blocked", profile_id=profile_id,
                      fault_mode=self.fault_mode, activation_blocked=self.activation_blocked_mode)
            return {"attempted": False, "skipped": "fault_or_activation_blocked"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("boot_restore_status_error_fail_closed", error=repr(exc))
            return {"attempted": False, "skipped": "status_read_failed"}
        if _is_true(st, "boost_active") or self._idle_boost_active(st):
            # Preserve an externally toggled hardware Fan Boost at boot rather
            # than clearing it just to restore the saved profile.
            self._log("boot_restore_skipped_idle_boost_active",
                      profile_id=profile_id, state=st.get("state"))
            return {"attempted": False, "skipped": "idle_boost_active"}
        if (self._power_or_resume_pending(st) or self.power_transition_observed or
                not self._auto_idle(st) or self.current_session()
                or getattr(self, "active_profile", None)):
            self._log("boot_restore_skipped_state_not_verified_automatic_idle",
                      profile_id=profile_id, state=st.get("state"),
                      last_code=st.get("last_code"),
                      power_transition_observed=self.power_transition_observed)
            return {"attempted": False, "skipped": "state_not_verified_automatic_idle"}
        linked_power_profile = normalize_power_profile(
            setting.get("linked_power_profile"))
        self._log("boot_restore_attempt", profile_id=profile_id,
                  table_sha256=setting.get("table_sha256"),
                  linked_power_profile=linked_power_profile)
        try:
            res = self.apply(profile_id, linked_power_profile=linked_power_profile)
        except Exception as exc:
            self._log("boot_restore_exception", profile_id=profile_id, error=repr(exc))
            return {"attempted": True, "ok": False, "error": repr(exc)}
        if isinstance(res, dict) and res.get("ok"):
            self._log("boot_restore_applied", profile_id=profile_id,
                      kernel_state=res.get("kernel_state"), entry_kind=res.get("entry_kind"))
            return {"attempted": True, "ok": True, "profile_id": profile_id, "result": res}
        self._log("boot_restore_failed", profile_id=profile_id,
                  error=(res or {}).get("error") if isinstance(res, dict) else "invalid_result",
                  last_code=(res or {}).get("last_code") if isinstance(res, dict) else None)
        return {"attempted": True, "ok": False, "profile_id": profile_id, "result": res}

    def _hibernate_capability_readonly(self) -> dict:
        """Read-only OS hibernate capability for Control Center/Rust/GPUI.
        Never triggers hibernate, never writes swap/EFI/config and never touches
        EC/ownership. Profile restoration across hibernate stays in the normal
        delayed event-driven fan lifecycle, separate from OS resume."""
        try:
            return _read_hibernate_capability(include_logind=False)
        except Exception as exc:
            return {"schema": "xmg-hibernate-capability-v1", "recorded_utc": None,
                    "status_code": "unknown_or_unsupported", "available": False,
                    "issues": ["hibernate_capability_probe_failed"],
                    "details": [repr(exc)], "setup_possible": False,
                    "setup_needed": True, "setup_blockers": ["probe_failed"],
                    "setup_requires_explicit_user_consent": True,
                    "automatic_setup_during_install_forbidden": True,
                    "pending_image_or_resume_state_present": False}

    def fan_boost_set(self, enabled: bool) -> dict:
        """Enable/disable native firmware Fan Boost via the verified kernel
        RMW path. Works as an overlay on an active custom session (heartbeat
        continues unchanged) or as a temporary idle-automatic state. Never
        writes tables/ownership/mode/performance parameters."""
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("fan_boost_status_error", enabled=enabled, error=repr(exc))
            return {"ok": False, "error": "status_read_failed"}
        if self._fault_state(st):
            self._fault_deferred(st, "fan_boost_set")
            return {"ok": False, "error": "fault_requires_review", "kernel": st}
        if self._split_anomaly_blocked(st):
            return {"ok": False,
                    "error": "split_anomaly_activation_blocked_requires_regular_reboot",
                    "activation_blocked": True,
                    "activation_blocked_reason": SPLIT_ANOMALY_REASON, "kernel": st}
        if self._power_or_resume_pending(st):
            out = self._defer_power_transition(st, "fan_boost_set")
            return {"ok": False, "error": "power_transition_or_resume_pending_no_boost",
                    "skipped": out.get("skipped"), "kernel": st}
        if "boost_active" not in st:
            return {"ok": False, "error": "fan_boost_unavailable", "kernel": st}
        if not _is_true(st, "boost_consistent"):
            return {"ok": False, "error": "fan_boost_state_inconsistent",
                    "boost_active": _is_true(st, "boost_active"), "kernel": st}
        active_custom = bool(
            self.current_session() or st.get("state") == "controlled_active" or
            _is_true(st, "session_active"))
        current = _is_true(st, "boost_active")
        if current == enabled:
            self._log("fan_boost_already_in_state", enabled=enabled,
                      context=("active_custom" if active_custom else "idle_automatic"),
                      state=st.get("state"), last_code=st.get("last_code"))
            return {"ok": True, "boost_active": current, "already": True,
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        if active_custom:
            # Overlay on an existing owned custom session only; never adopt an
            # unowned active kernel state here.
            if (not self.current_session() or st.get("state") != "controlled_active" or
                    not _is_true(st, "session_active") or not _is_true(st, "lease_armed") or
                    not _is_true(st, "module_ref_held")):
                return {"ok": False, "error": "kernel_active_unowned_refusing_boost",
                        "kernel": st}
        else:
            # Idle automatic: boost_on requires verified automatic baseline;
            # boost_off is allowed while the temporary boost bit is active.
            if not (_is_true(st, "boost_active") and _is_true(st, "boost_consistent")) and not self._auto_idle(st):
                return {"ok": False, "error": "fan_boost_requires_verified_automatic",
                        "kernel": st}
            if not enabled and not _is_true(st, "boost_active"):
                return {"ok": True, "boost_active": False, "already": True,
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        cmd = "boost_on" if enabled else "boost_off"
        context = "active_custom" if active_custom else "idle_automatic"
        battery_released = False
        if not active_custom:
            # Battery HOLD_ACTIVE owns 0x0741 bit0; the fan kernel's idle
            # automatic baseline check requires ownership inactive. Release the
            # battery hold temporarily, perform the boost RMW, then reacquire.
            rel_ok, battery_released = self._release_battery_for_fan_boost(
                f"fan_boost_set:{enabled}")
            if not rel_ok:
                return {"ok": False, "error": "battery_release_for_fan_boost_failed",
                        "kernel": st}
            if battery_released:
                try:
                    st = self.kernel_status()
                except BackendError as exc:
                    self._restore_battery_after_fan_boost(
                        battery_released, "fan_boost_set_status_error")
                    self._log("fan_boost_status_after_battery_release_error",
                              enabled=enabled, error=repr(exc))
                    return {"ok": False, "error": "status_read_failed"}
        self._log("fan_boost_requested", enabled=enabled, context=context,
                  kernel_state=st.get("state"), last_code=st.get("last_code"))
        try:
            self.backend.write_control(cmd)
            st2 = self.kernel_status()
        except BackendError as exc:
            if battery_released:
                self._restore_battery_after_fan_boost(battery_released,
                                                      "fan_boost_set_write_error")
            self._log("fan_boost_backend_error", enabled=enabled, context=context,
                      error=repr(exc))
            return {"ok": False, "error": "control_write_failed"}
        battery_restore_ok = True
        if battery_released:
            bres = self._restore_battery_after_fan_boost(
                battery_released, f"fan_boost_set:{enabled}")
            battery_restore_ok = bool(bres.get("ok"))
            if battery_restore_ok:
                try:
                    st2 = self.kernel_status()
                except BackendError as exc:
                    self._log("fan_boost_status_after_battery_restore_error",
                              enabled=enabled, error=repr(exc))
                    battery_restore_ok = False
            if not battery_restore_ok:
                self._log("battery_restore_after_fan_boost_failed",
                          enabled=enabled, result=bres)
                return {"ok": False, "error": "battery_restore_after_fan_boost_failed",
                        "kernel": st2}
        ok = (battery_restore_ok and
              _is_true(st2, "boost_active") == enabled and
              _is_true(st2, "boost_consistent") and
              not self._fault_state(st2))
        if active_custom:
            ok = (ok and st2.get("state") == "controlled_active" and
                  _is_true(st2, "session_active") and _is_true(st2, "lease_armed") and
                  _is_true(st2, "module_ref_held"))
        else:
            ok = (ok and st2.get("state") in ("loaded_automatic", "recovered_automatic") and
                  not _is_true(st2, "session_active") and
                  not _is_true(st2, "module_ref_held"))
            if ok:
                if enabled:
                    ok = not _is_true(st2, "hardware_auto_verified")
                else:
                    ok = _is_true(st2, "hardware_auto_verified")
        if not ok:
            self._log("fan_boost_failed", enabled=enabled, context=context,
                      state=st2.get("state"), last_code=st2.get("last_code"),
                      boost_active=_is_true(st2, "boost_active"),
                      boost_consistent=_is_true(st2, "boost_consistent"),
                      fault_requires_review=_is_true(st2, "fault_requires_review"))
            return {"ok": False, "error": "fan_boost_not_verified",
                    "boost_active": _is_true(st2, "boost_active"),
                    "boost_consistent": _is_true(st2, "boost_consistent"),
                    "last_code": st2.get("last_code"), "kernel": st2}
        self._log("fan_boost_applied", enabled=enabled, context=context,
                  kernel_state=st2.get("state"), last_code=st2.get("last_code"))
        return {"ok": True, "boost_active": enabled, "already": False,
                "context": context, "kernel_state": st2.get("state"),
                "last_code": st2.get("last_code"),
                "session_active": _is_true(st2, "session_active"),
                "lease_armed": _is_true(st2, "lease_armed"),
                "module_ref_held": _is_true(st2, "module_ref_held"),
                "total_ecrw_writes": int(st2.get("total_ecrw_writes", "0") or 0)}

    def status(self) -> dict:
        st = self.kernel_status()
        blocked = self._split_anomaly_blocked(st) or self.activation_blocked_mode
        try:
            last = self.store.load_last_profile()
        except ProfileError:
            last = {"error": "invalid_saved_profile"}
        try:
            applied = self.store.load_runtime_applied()
        except ProfileError:
            applied = {"error": "invalid_runtime_applied"}
        rr = self._load_resume_reapply_setting()
        rr_view = dict(rr)
        rr_stored = bool(rr.get("enabled") is True)
        rr_fault = bool(self.fault_mode or self._fault_state(st))
        rr_effective = bool(rr_stored and AUTO_REAPPLY_EFFECTIVE_ENABLED and
                            not blocked and not rr_fault)
        rr_view["stored_enabled"] = rr_stored
        rr_view["effective_enabled"] = rr_effective
        rr_view["beta_auto_reapply_effective_disabled"] = False
        if blocked:
            rr_view["effective_reason"] = SPLIT_ANOMALY_REASON
            rr_view["blocked_reason"] = SPLIT_ANOMALY_REASON
        elif rr_fault:
            rr_view["effective_reason"] = "fault_safe_requires_review"
        elif not rr_stored:
            rr_view["effective_reason"] = RESUME_REAPPLY_DISABLED_REASON
        elif rr_effective:
            rr_view["effective_reason"] = RESUME_REAPPLY_ENABLED_REASON
        else:
            rr_view["effective_reason"] = BETA_AUTO_REAPPLY_DISABLED_REASON
        custom_available = bool(
            not blocked and not self.fault_mode and not self._fault_state(st) and
            not self._power_or_resume_pending(st) and
            st.get("state") in ("loaded_automatic", "recovered_automatic") and
            _is_true(st, "hardware_auto_verified") and
            not _is_true(st, "module_ref_held"))
        hardware_observation = {
            "kernel_state": st.get("state"),
            "last_code": st.get("last_code"),
            "retained_profile": st.get("retained_profile"),
            "hardware_auto_verified": _is_true(st, "hardware_auto_verified"),
            "activation_blocked": blocked,
            "activation_blocked_reason": self.activation_blocked_reason if blocked else None,
            "power_transition_prepared": _is_true(st, "power_transition_prepared"),
            "pm_phase": st.get("pm_phase", "none"),
            "pm_userspace_prepared": _is_true(st, "pm_userspace_prepared"),
            "pm_kernel_transition_started": _is_true(st, "pm_kernel_transition_started"),
            "pm_pre_suspend_clean_idle": _is_true(st, "pm_pre_suspend_clean_idle"),
            "resume_pending": _is_true(st, "resume_pending"),
            "module_ref_held": _is_true(st, "module_ref_held"),
            "session_active": _is_true(st, "session_active"),
            "boost_active": _is_true(st, "boost_active"),
            "boost_consistent": _is_true(st, "boost_consistent"),
            "boost_control_raw": st.get("boost_control_raw"),
            "boost_status_raw": st.get("boost_status_raw"),
            "boost_trigger_raw": st.get("boost_trigger_raw"),
        }
        return {"ok": True, "service": {
                    "active_profile": self.active_profile,
                    "session_token_present": self.token is not None,
                    "auto_reapply_session_bounded": bool(
                        self.current_session() and self.auto_reapply_deadline is not None),
                    "auto_reapply_budget_s": self.auto_reapply_budget_s,
                    "auto_reapply_remaining_s": (
                        round(max(0.0, self.auto_reapply_deadline - self.clock()), 3)
                        if self.current_session() and self.auto_reapply_deadline is not None else None),
                    "auto_reapply_restore_count": self.auto_reapply_restore_count,
                    "heartbeat_seq": self.seq,
                    "lease_ms": self.lease_ms,
                    "heartbeat_interval_s": self.heartbeat_interval_s,
                    "last_active_profile": self.last_active_profile,
                    "resume_candidate_profile": self.resume_candidate_profile,
                    "resume_candidate_source": self.resume_candidate_source,
                    "early_suspend_reapply_candidate": self.early_suspend_reapply_candidate,
                    "early_suspend_reapply_expected_generation": self.early_suspend_reapply_expected_generation,
                    "resume_reapply_pending_candidate": self.resume_reapply_pending_candidate,
                    "resume_reapply_pending_generation": self.resume_reapply_pending_generation,
                    "resume_reapply_pending_source": self.resume_reapply_pending_source,
                    "resume_reapply_pending_deadline": self.resume_reapply_pending_deadline,
                    "resume_reapply_next_attempt": self.resume_reapply_next_attempt,
                    "resume_reapply_retry_count": self.resume_reapply_retry_count,
                    "resume_reapply_last_error": self.resume_reapply_last_error,
                    "resume_reapply_last_skip_reason": self.resume_reapply_last_skip_reason,
                    "pm_last_seen_generation": self.last_pm_generation,
                    "pm_transition_event_generation": self.pm_transition_event_generation,
                    "power_transition_observed": self.power_transition_observed,
                    "restore_override_pending": self.restore_override_pending,
                    "resume_reapply_suppressed": self.resume_reapply_suppressed,
                    "activation_blocked_mode": blocked,
                    "activation_blocked_reason": self.activation_blocked_reason if blocked else None},
                "activation_blocked": blocked,
                "activation_blocked_reason": self.activation_blocked_reason if blocked else None,
                "custom_activation_available": custom_available,
                "beta_limitations": {
                    "custom_activation_after_resume": (
                        "blocked_until_regular_reboot_exact_baseline_verified"
                        if blocked else "requires_fresh_verified_automatic_baseline"),
                    "split_anomaly_0x28": (
                        "legacy_blocked_state_requires_regular_reboot" if blocked else
                        "bit3_preserved_within_allowlisted_auto_or_custom_state"),
                    "resume_reapply_default": "disabled",
                    "resume_reapply_beta_effective_disabled": False,
                },
                "hardware_observation": hardware_observation,
                "selected_profile": last,
                "resume_reapply": rr_view,
                "hibernate_capability": self._hibernate_capability_readonly(),
                "safety_monitor": {
                    "host_thermal_reader_configured": self.thermal_reader is not None,
                    "host_thermal_warn_streak": self.host_thermal_warn_streak,
                    "host_thermal_warn_limit_c": HOST_THERMAL_WARN_C,
                    "host_thermal_hard_limit_c": HOST_THERMAL_HARD_C,
                    "confirm_renewals": HOST_THERMAL_CONFIRM_RENEWALS,
                    "last_safety_hazard": self.last_safety_hazard,
                    "pending_ref_reconcile": self.pending_ref_reconcile},
                "thermal_safety": self._thermal_safety_status_view(),
                "saved_last_profile": last,
                "runtime_applied": applied,
                "boot_restore": self._boot_restore_status_view(),
                "power_profiles": {
                    "controller_configured": self.power_profiles is not None,
                    "active_linked_profile": self.active_linked_power_profile,
                    "last_result": self.last_power_profile_result,
                },
                "battery": self._battery_status(),
                "kernel": st}

    def _battery_fan_custom_active(self, st: dict) -> bool:
        return st.get("state") == "controlled_active" or _is_true(st, "session_active")

    def _battery_status(self) -> dict:
        if self.battery is None:
            return {"available": False, "error": "battery_controller_unavailable"}
        try:
            return self.battery.status_summary()
        except Exception as exc:
            return {"available": False, "error": f"battery_status_exception:{exc!r}"}

    def _battery_finish_start(self, out: dict) -> dict:
        if self.battery is not None:
            try:
                b = self.battery.finish_fan_start(getattr(self, "_battery_start_info", None))
                self._log("battery_service_start_reconcile", result=b)
                out["battery"] = b
            except Exception as exc:
                self._log("battery_service_start_reconcile_exception", error=repr(exc))
                out["battery"] = {"ok": False, "error": "battery_start_reconcile_exception"}
        return out

    def battery_set_profile(self, profile: str) -> dict:
        if self.battery is None:
            return {"ok": False, "error": "battery_controller_unavailable"}
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            return {"ok": False, "error": "backend_status_failed", "detail": repr(exc)}
        if getattr(self.battery, "suspending", False) or self._power_or_resume_pending(st):
            return {"ok": False, "error": "power_transition_in_progress_no_battery_change",
                    "suspending": bool(getattr(self.battery, "suspending", False)),
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        fan_custom = self._battery_fan_custom_active(st)
        res = self.battery.set_profile(profile, fan_custom_active=fan_custom)
        self._log("battery_profile_set_requested", profile=profile, fan_custom_active=fan_custom,
                  ok=res.get("ok"), error=res.get("error"))
        return res

    def battery_restore_default(self) -> dict:
        if self.battery is None:
            return {"ok": False, "error": "battery_controller_unavailable"}
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            return {"ok": False, "error": "backend_status_failed", "detail": repr(exc)}
        if getattr(self.battery, "suspending", False) or self._power_or_resume_pending(st):
            return {"ok": False, "error": "power_transition_in_progress_no_battery_change"}
        fan_custom = self._battery_fan_custom_active(st)
        res = self.battery.restore_default(fan_custom_active=fan_custom)
        self._log("battery_restore_default_requested", fan_custom_active=fan_custom,
                  ok=res.get("ok"), error=res.get("error"))
        return res

    def battery_recover_default(self, confirm: str) -> dict:
        if self.battery is None:
            return {"ok": False, "error": "battery_controller_unavailable"}
        if confirm != "restore_default":
            return {"ok": False, "error": "explicit_confirmation_required",
                    "expected_confirm": "restore_default"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            return {"ok": False, "error": "backend_status_failed", "detail": repr(exc)}
        if getattr(self.battery, "suspending", False) or self._power_or_resume_pending(st):
            return {"ok": False, "error": "power_transition_in_progress_no_battery_change"}
        fan_custom = self._battery_fan_custom_active(st)
        res = self.battery.recover_default(fan_custom_active=fan_custom)
        self._log("battery_recover_default_requested", fan_custom_active=fan_custom,
                  ok=res.get("ok"), error=res.get("error"))
        return res

    def _thermal_safety_status_view(self) -> dict:
        st = dict(self.thermal_safety or {"active": False, "state": "none"})
        if self.thermal_pending is not None and st.get("active"):
            stable_since = self.thermal_pending["stable_since"]
            st["stable_s"] = (round(max(0.0, self.clock() - stable_since), 3)
                              if stable_since is not None else 0.0)
        return st

    def _clear_thermal_safety(self, reason: str) -> None:
        was_active = bool((self.thermal_safety or {}).get("active"))
        state = (self.thermal_safety or {}).get("state")
        self.thermal_pending = None
        self.next_thermal_check = None
        self.thermal_safety = {"active": False, "state": "none"}
        if was_active:
            self._log("thermal_safety_cleared", previous_state=state, reason=reason)

    def _set_thermal_fallback(self, hazard: str, profile_id: str | None,
                              fallback_reason: str, linked_power_profile: str | None = None,
                              **extra) -> None:
        self.thermal_pending = None
        self.next_thermal_check = None
        if "power_profile" not in extra:
            extra["power_profile"] = self._apply_power_profile(
                DEFAULT_POWER_PROFILE, f"thermal_safety_fallback:{hazard}")
        if linked_power_profile is not None:
            extra["linked_power_profile"] = linked_power_profile
        state = {"active": True, "state": "firmware_automatic_fallback",
                 "reason": hazard, "fallback_reason": fallback_reason,
                 "profile_id": profile_id,
                 "attempts": self.thermal_recovery_attempts,
                 "temporary_recovery_qualified": self.thermal_recovery_qualified}
        state.update(extra)
        self.thermal_safety = state
        self._log("thermal_safety_firmware_fallback", hazard=hazard,
                  fallback_reason=fallback_reason, profile_id=profile_id,
                  attempts=self.thermal_recovery_attempts)

    def _profile_target_snapshot(self, profile_id: str | None) -> dict | None:
        if not profile_id:
            return None
        try:
            prof = self.store.profile(profile_id)
        except Exception:
            return None
        return {"profile_id": prof["id"], "table_sha256": prof["table_sha256"],
                "table_hex": prof.get("table_hex") if prof["id"].startswith("custom_lcc_") else None}

    def _start_thermal_hold(self, target: dict, hazard: str, restore: dict) -> dict:
        self.thermal_recovery_attempts += 1
        stability_required_s = (THERMAL_STABLE_REQUIRED_S
                                if self.thermal_recovery_attempts == 1
                                else THERMAL_REPEAT_STABLE_REQUIRED_S)
        now = self.clock()
        pp = self._apply_power_profile(
            DEFAULT_POWER_PROFILE, f"thermal_safety_temporary:{hazard}")
        self.thermal_pending = {
            **target, "hazard": hazard, "suspended_at": now,
            "stable_since": None, "attempts": self.thermal_recovery_attempts,
            "stability_required_s": stability_required_s,
            "hold_hazard_streak": 0,
            "restore_precheck_failures": 0,
            "power_profile": pp}
        self.thermal_safety = {
            "active": True, "state": "profile_temporarily_suspended",
            "reason": hazard, "profile_id": target["profile_id"],
            "table_sha256": target["table_sha256"],
            "linked_power_profile": target["linked_power_profile"],
            "power_profile": pp,
            "suspended_utc_ms": now, "stable_since": None,
            "attempts": self.thermal_recovery_attempts,
            "hold_hazard_streak": 0,
            "hold_hazard_confirm_checks": THERMAL_HOLD_HAZARD_CONFIRM_CHECKS,
            "restore_precheck_failures": 0,
            "return_threshold_c": THERMAL_RETURN_CONFIRM_C,
            "stability_required_s": stability_required_s,
            "temporary_recovery_qualified": True}
        self.next_thermal_check = now + min(5.0, float(self.heartbeat_interval_s))
        self._log("thermal_safety_profile_temporarily_suspended", hazard=hazard,
                  profile_id=target["profile_id"],
                  table_sha256=target["table_sha256"],
                  attempts=self.thermal_recovery_attempts,
                  stability_required_s=stability_required_s)
        return {"ok": False,
                "error": "thermal_safety_profile_temporarily_suspended",
                "hazard": hazard, "restore": restore, "power_profile": pp,
                "thermal_safety": self._thermal_safety_status_view()}

    def _handle_thermal_hazard(self, hazard: str, safety: dict) -> dict:
        profile_id = self.active_profile
        target = self._profile_target_snapshot(profile_id)
        linked_power_profile = self._resolve_linked_power_profile(profile_id)
        if target is not None:
            target["linked_power_profile"] = linked_power_profile
        temp_only = hazard in THERMAL_TEMP_ONLY_HAZARDS
        if (self.thermal_recovery_qualified and temp_only and target is not None
                and not self.fault_mode):
            self._log("thermal_safety_suspending_profile", hazard=hazard,
                      profile_id=profile_id, table_sha256=target["table_sha256"])
            r = self.restore(f"thermal_safety_temporary:{hazard}")
            idle_ok = False
            st = None
            if r.get("ok"):
                try:
                    st = self.kernel_status()
                    idle_ok = self._auto_idle(st)
                except BackendError as exc:
                    self._log("thermal_safety_post_restore_status_error", error=repr(exc))
            if r.get("ok") and idle_ok:
                return self._start_thermal_hold(target, hazard, r)
            self._set_thermal_fallback(hazard, profile_id,
                                       "restore_or_verification_failed",
                                       linked_power_profile=linked_power_profile,
                                       restore=r)
            return {"ok": False, "error": "safety_hazard_restored_automatic",
                    "hazard": hazard, "restore": r,
                    "power_profile": self.last_power_profile_result,
                    "thermal_safety": self._thermal_safety_status_view()}
        self.last_safety_hazard = hazard
        self._log("safety_hazard_detected_restoring", hazard=hazard, safety=safety)
        fallback_reason = ("temperature_only_temporary_recovery_not_qualified"
                           if temp_only else "hardware_or_sensor_failure_hazard")
        self._set_thermal_fallback(hazard, profile_id, fallback_reason,
                                   linked_power_profile=linked_power_profile)
        r = self.restore(f"safety_hazard:{hazard}")
        return {"ok": False, "error": "safety_hazard_restored_automatic",
                "hazard": hazard, "restore": r,
                "power_profile": self.last_power_profile_result,
                "thermal_safety": self._thermal_safety_status_view()}

    def _accept_kernel_thermal_hold(self, st: dict) -> dict | None:
        if (st.get("last_code") != KERNEL_THERMAL_HOLD_CODE or
                not self.thermal_recovery_qualified or not self.current_session() or
                self.thermal_reader is None or self.fault_mode or self.restore_override_pending or
                self.power_transition_observed or not self._auto_idle(st) or
                _is_true(st, "lease_armed") or _is_true(st, "release_ref_pending") or
                st.get("retained_profile") != self.active_profile):
            return None
        target = self._profile_target_snapshot(self.active_profile)
        if target is None:
            return None
        linked_power_profile = self._resolve_linked_power_profile(target["profile_id"])
        target["linked_power_profile"] = linked_power_profile
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("kernel_thermal_hold")
        # The kernel has already restored and released the lease.
        restore = self._complete_verified_restore(st, KERNEL_THERMAL_HOLD_HAZARD)
        if restore.get("ok"):
            return self._start_thermal_hold(target, KERNEL_THERMAL_HOLD_HAZARD, restore)
        self._set_thermal_fallback(KERNEL_THERMAL_HOLD_HAZARD, target["profile_id"],
                                   "restore_or_verification_failed",
                                   linked_power_profile=linked_power_profile, restore=restore)
        return {"ok": False, "error": "thermal_safety_permanent_fallback",
                "thermal_safety": self._thermal_safety_status_view()}

    def _fail_thermal_pending(self, reason: str, detail: dict | None = None) -> dict:
        pending = self.thermal_pending or {}
        profile_id = pending.get("profile_id")
        hazard = pending.get("hazard") or self.last_safety_hazard or "thermal_safety"
        extra = dict(detail or {})
        extra.pop("hazard", None)
        if detail and "hazard" in detail:
            extra["critical_hazard"] = detail["hazard"]
        extra.setdefault("linked_power_profile", pending.get("linked_power_profile"))
        self._set_thermal_fallback(hazard, profile_id, reason, **extra)
        return {"ok": False, "error": "thermal_safety_permanent_fallback",
                "reason": reason, "thermal_safety": self._thermal_safety_status_view()}

    def _record_hold_hazard(self, hazard: str, max_c=None) -> tuple[bool, int]:
        """Track a failed hold check while already safely in firmware automatic.

        Returns (confirmed, streak). The permanent fallback is only confirmed
        after consecutive failed hold checks; isolated transient spikes or
        telemetry glitches keep the safe temporary hold and reset stability.
        """
        streak = int(self.thermal_pending.get("hold_hazard_streak", 0)) + 1
        self.thermal_pending["hold_hazard_streak"] = streak
        self.thermal_pending["stable_since"] = None
        self.thermal_safety["stable_since"] = None
        self.thermal_safety["hold_hazard_streak"] = streak
        self.last_safety_hazard = hazard
        self._log("thermal_safety_hold_hazard_observed",
                  hazard=hazard, max_c=max_c, streak=streak,
                  confirm_required=THERMAL_HOLD_HAZARD_CONFIRM_CHECKS)
        return streak >= THERMAL_HOLD_HAZARD_CONFIRM_CHECKS, streak

    def _read_thermal_hold(self, st: dict, hazard: str) -> dict:
        """Validate sensor data during the verified firmware-automatic hold.

        Valid temperatures above the return threshold are handled by the
        stability check. They can keep the profile suspended indefinitely.
        """
        if self.thermal_reader is None:
            return {"ok": False, "hazard": "host_thermal_reader_unavailable"}
        try:
            t = self.thermal_reader.read()
        except Exception as exc:
            self._log("thermal_hold_host_read_exception", error=repr(exc))
            t = None
        if not isinstance(t, dict):
            return {"ok": False, "hazard": "invalid_host_thermal_telemetry"}
        vals = []
        for k in ("coretemp_pkg_c", "coretemp_max_core_c", "gpu_c"):
            try:
                v = float(t[k])
            except Exception:
                return {"ok": False, "hazard": f"missing_or_invalid_{k}"}
            if not math.isfinite(v) or v <= 0.0 or v > 150.0:
                return {"ok": False, "hazard": f"invalid_{k}"}
            vals.append(v)
        if hazard == KERNEL_THERMAL_HOLD_HAZARD:
            try:
                ec_raw = int(st["ec_temp_raw"])
                gpu_candidate = int(st["ec_gpu_candidate_raw"])
            except (KeyError, TypeError, ValueError):
                return {"ok": False, "hazard": "invalid_kernel_thermal_telemetry"}
            ec = ec_raw & 0x7f
            if (st.get("telemetry_status") != "ok" or not 0 <= ec_raw <= 255 or
                    ec == 0 or not 0 < gpu_candidate <= 120):
                return {"ok": False, "hazard": "invalid_kernel_thermal_telemetry"}
            vals.extend((ec, gpu_candidate))
        return {"ok": True, "max_c": max(vals), "telemetry": t}

    def _tick_thermal_pending(self, now: float) -> dict | None:
        if self.thermal_pending is None:
            return None
        if self.next_thermal_check is not None and now < self.next_thermal_check:
            return None
        interval = max(1.0, min(5.0, float(self.heartbeat_interval_s)))
        self.next_thermal_check = now + interval
        pending = self.thermal_pending
        try:
            st = self.kernel_status()
        except BackendError as exc:
            return self._fail_thermal_pending("kernel_status_read_failed", {"error": repr(exc)})
        if (self._fault_state(st) or _is_true(st, "lease_armed") or
                _is_true(st, "module_ref_held") or _is_true(st, "release_ref_pending")):
            return self._fail_thermal_pending("hardware_state_not_safe_automatic",
                                              {"kernel_state": st.get("state"),
                                               "last_code": st.get("last_code")})
        if st.get("state") == "controlled_active" or _is_true(st, "session_active"):
            self._clear_thermal_safety("external_session_detected")
            return None
        if self._power_or_resume_pending(st) or self.power_transition_observed:
            self._clear_thermal_safety("power_transition_or_resume_pending")
            return None
        if self.thermal_reader is None or not self._auto_idle(st):
            return self._fail_thermal_pending("hardware_not_verified_automatic_idle",
                                              {"kernel_state": st.get("state"),
                                               "last_code": st.get("last_code")})
        pid = pending.get("profile_id")
        retained = st.get("retained_profile") or ""
        accepted_retained = {pid}
        if pid and pid.startswith("custom_lcc_"):
            accepted_retained.update({"custom_lcc_curve", "custom_native_curve"})
        if retained not in accepted_retained:
            return self._fail_thermal_pending("retained_profile_mismatch",
                                              {"expected_profile": pid, "retained_profile": retained})
        target_now = self._profile_target_snapshot(pid)
        if (target_now is None or target_now["table_sha256"] != pending.get("table_sha256")
                or self.restore_override_pending):
            self._clear_thermal_safety("profile_target_changed_or_user_override")
            return None
        thermal = self._read_thermal_hold(st, pending["hazard"])
        if not thermal.get("ok"):
            hazard = thermal.get("hazard", "host_thermal_hazard")
            confirmed, streak = self._record_hold_hazard(hazard, thermal.get("max_c"))
            if not confirmed:
                return None
            return self._fail_thermal_pending("critical_or_invalid_thermal_during_hold",
                                              {"hazard": hazard,
                                               "max_c": thermal.get("max_c"),
                                               "confirm_streak": streak})
        if int(self.thermal_pending.get("hold_hazard_streak", 0)):
            self.thermal_pending["hold_hazard_streak"] = 0
            self.thermal_safety["hold_hazard_streak"] = 0
            self._log("thermal_safety_hold_hazard_cleared",
                      max_c=thermal.get("max_c"))
        max_c = float(thermal["max_c"])
        if max_c > THERMAL_RETURN_CONFIRM_C:
            if self.thermal_pending.get("stable_since") is not None:
                self._log("thermal_safety_stability_reset", max_c=max_c,
                          return_threshold_c=THERMAL_RETURN_CONFIRM_C)
            self.thermal_pending["stable_since"] = None
            self.thermal_safety["stable_since"] = None
            return None
        stability_required_s = pending["stability_required_s"]
        if pending["stable_since"] is None:
            pending["stable_since"] = now
            self.thermal_safety["stable_since"] = now
            self._log("thermal_safety_stability_started", max_c=max_c,
                      required_s=stability_required_s)
            return None
        if now - pending["stable_since"] < stability_required_s:
            return None
        self._log("thermal_safety_restoring_profile", profile_id=pid,
                  max_c=max_c, stable_s=round(now - pending["stable_since"], 3))
        self.host_thermal_warn_streak = 0
        try:
            res = self.apply(pid, linked_power_profile=pending.get("linked_power_profile"))
        except Exception as exc:
            return self._fail_thermal_pending("profile_restore_exception", {"error": repr(exc)})
        if isinstance(res, dict) and res.get("ok"):
            self._clear_thermal_safety("profile_restored_after_thermal_stabilization")
            self._log("thermal_safety_profile_restored", profile_id=pid,
                      kernel_state=res.get("kernel_state"))
            return {"ok": True, "thermal_restored": True, "profile_id": pid,
                    "result": res}
        if isinstance(res, dict) and res.get("error") == "host_thermal_precheck_failed":
            # A fresh thermal refusal before activation requires another
            # stable window. Count these separately from consecutive hold
            # failures because every new attempt follows valid hold reads.
            hazard = res.get("hazard", "host_thermal_precheck_hazard")
            safety = res.get("safety") if isinstance(res.get("safety"), dict) else {}
            failures = pending["restore_precheck_failures"] + 1
            pending["restore_precheck_failures"] = failures
            pending["stable_since"] = None
            self.thermal_safety["restore_precheck_failures"] = failures
            self.thermal_safety["stable_since"] = None
            self._log("thermal_safety_restore_precheck_refused", hazard=hazard,
                      max_c=safety.get("max_c"), failures=failures,
                      max_failures=THERMAL_RESTORE_PRECHECK_MAX_FAILURES)
            if failures >= THERMAL_RESTORE_PRECHECK_MAX_FAILURES:
                return self._fail_thermal_pending("profile_restore_precheck_failures_exhausted",
                                                  {"hazard": hazard,
                                                   "max_c": safety.get("max_c"),
                                                   "restore_precheck_failures": failures})
            return None
        return self._fail_thermal_pending("profile_restore_failed",
                                          {"restore_result": res if isinstance(res, dict) else None})

    def _boot_restore_status_view(self) -> dict:
        try:
            r = self.store.load_boot_restore()
        except Exception as exc:
            return {"valid": False, "error": repr(exc)}
        return {"valid": True, "enabled": r["enabled"],
                "profile_id": r["profile_id"],
                "has_custom_table": r["custom_table_hex"] is not None,
                "custom_table_hex": r["custom_table_hex"] if r["profile_id"] == "custom_lcc_curve" else None,
                "table_sha256": r["table_sha256"],
                "linked_power_profile": r.get("linked_power_profile"),
                "saved_utc": r["saved_utc"],
                "source": r["source"]}

    def battery_update_persistence(self, req: dict) -> dict:
        if self.battery is None:
            return {"ok": False, "error": "battery_controller_unavailable"}
        def _b(v):
            if v is None: return None
            if isinstance(v, bool): return v
            return str(v).strip().lower() in ("1", "true", "yes", "on")
        res = self.battery.update_persistence(
            persist_after_boot=_b(req.get("persist_after_boot")),
            reapply_after_resume=_b(req.get("reapply_after_resume")))
        self._log("battery_persistence_updated", ok=res.get("ok"), error=res.get("error"))
        return res

    def _device_ref_pending(self, st: dict) -> bool:
        return _is_true(st, "module_ref_held") and st.get("state") == "recovered_automatic"

    def apply(self, profile_id: str, *, preserve_saved_selection: bool = False,
              auto_reapply_budget_s: float | None = None,
              linked_power_profile: str | None = None) -> dict:
        apply_started_at = self.clock()
        if (linked_power_profile is not None and
                not is_valid_power_profile(linked_power_profile)):
            return {"ok": False, "error": "invalid_linked_power_profile"}
        if auto_reapply_budget_s is not None:
            try:
                budget = float(auto_reapply_budget_s)
            except Exception:
                return {"ok": False, "error": "invalid_auto_reapply_budget"}
            if (not math.isfinite(budget) or budget <= 0.0 or
                    budget > AUTO_REAPPLY_SESSION_MAX_S):
                return {"ok": False, "error": "invalid_auto_reapply_budget"}
        else:
            budget = None
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery",
                    "allowed_commands": ["status", "recover", "fault-release", "stop"]}
        if self.activation_blocked_mode:
            return {"ok": False,
                    "error": "split_anomaly_activation_blocked_requires_regular_reboot",
                    "activation_blocked": True,
                    "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                    "allowed_commands": ["status", "stop", "suspend-prepare",
                                         "suspend-cancel", "resume-observe"],
                    "saved_profile_preserved": True, "auto_applied": False}
        try:
            prof = self.store.profile(profile_id)
        except ProfileError as exc:
            return {"ok": False, "error": str(exc)}
        resolved_linked = self._resolve_linked_power_profile(prof["id"], linked_power_profile)
        if resolved_linked is None:
            return {"ok": False, "error": "invalid_linked_power_profile"}
        try:
            st_top = self.kernel_status()
        except BackendError as exc:
            self._log("profile_apply_top_status_error", profile_id=prof["id"], error=repr(exc))
            return {"ok": False, "error": "backend_error_precheck"}
        if self._fault_state(st_top):
            self._fault_deferred(st_top, "apply_top")
            return {"ok": False, "error": "fault_safe_requires_review_no_activation", "kernel": st_top}
        if self._split_anomaly_blocked(st_top):
            out = self._activation_blocked_error(st_top, "apply_top", write_runtime=True)
            out["kernel"] = st_top
            return out
        if self._power_or_resume_pending(st_top):
            out = self._defer_power_transition(st_top, "apply_top")
            return {"ok": False, "error": "power_transition_or_resume_pending_no_activation",
                    "skipped": out.get("skipped"), "kernel": st_top}
        self._clear_early_suspend_reapply_intent()
        if not preserve_saved_selection:
            self._clear_resume_reapply_pending("explicit_apply")
        # Never switch live custom-to-custom; restore first.
        if self.current_session():
            r = self.restore("apply_profile_change")
            if not r.get("ok"):
                return {"ok": False, "error": "restore_before_profile_change_failed", "restore": r}
        try:
            st = self.kernel_status()
            if self._fault_state(st):
                self._fault_deferred(st, "apply_precheck")
                return {"ok": False, "error": "fault_safe_requires_review_no_activation", "kernel": st}
            if self._split_anomaly_blocked(st):
                out = self._activation_blocked_error(st, "apply_precheck", write_runtime=True)
                out["kernel"] = st
                return out
            if self._power_or_resume_pending(st):
                out = self._defer_power_transition(st, "apply_precheck")
                return {"ok": False, "error": "power_transition_or_resume_pending_no_activation",
                        "skipped": out.get("skipped"), "kernel": st}
            if st.get("state") == "controlled_active" or _is_true(st, "session_active"):
                if not self.current_session():
                    return {"ok": False, "error": "kernel_active_unowned_refusing_switch", "kernel": st}
                self.backend.write_control("restore")
                st = self.kernel_status()
            if self._idle_boost_active(st):
                st, boost_ok = self._clear_idle_boost_for_automatic(
                    f"profile_apply:{prof['id']}", st)
                if not boost_ok:
                    return {"ok": False, "error": "idle_boost_clear_failed",
                            "kernel": st}
            if (st.get("state") not in ("loaded_automatic", "recovered_automatic") or
                    _is_true(st, "fault_requires_review") or
                    not _is_true(st, "hardware_auto_verified")):
                return {"ok": False, "error": "kernel_not_automatic_ready", "kernel": st}
            if _is_true(st, "module_ref_held"):
                self.backend.write_control("reconcile")
                st = self.kernel_status()
                if _is_true(st, "module_ref_held") or _is_true(st, "fault_requires_review"):
                    return {"ok": False, "error": "module_ref_not_reconciled", "kernel": st}
        except BackendError as exc:
            self._log("profile_apply_precheck_backend_error", profile_id=prof["id"], error=repr(exc))
            return {"ok": False, "error": "backend_error_precheck"}
        # Mandatory host thermal pre-check before activation; single warning
        # sample is tracked (transient boost allowed), hard/invalid refuses.
        self.host_thermal_warn_streak = 0
        pre_safety = self._check_host_thermal_safety()
        if not pre_safety.get("ok"):
            hazard = pre_safety.get("hazard", "host_thermal_precheck_hazard")
            self.last_safety_hazard = hazard
            self._log("apply_refused_host_thermal_precheck", profile_id=prof["id"],
                      hazard=hazard, safety=pre_safety)
            return {"ok": False, "error": "host_thermal_precheck_failed",
                    "hazard": hazard, "safety": pre_safety}
        self._log("profile_apply_host_thermal_precheck_ok", profile_id=prof["id"],
                  safety=pre_safety)
        try:
            st_fresh = self.kernel_status()
        except BackendError as exc:
            self._log("profile_apply_fresh_status_error", profile_id=prof["id"], error=repr(exc))
            return {"ok": False, "error": "backend_error_precheck"}
        if self._fault_state(st_fresh):
            self._fault_deferred(st_fresh, "apply_before_activation")
            return {"ok": False, "error": "fault_safe_requires_review_no_activation", "kernel": st_fresh}
        if self._split_anomaly_blocked(st_fresh):
            out = self._activation_blocked_error(st_fresh, "apply_before_activation", write_runtime=True)
            out["kernel"] = st_fresh
            return out
        if self._power_or_resume_pending(st_fresh):
            out = self._defer_power_transition(st_fresh, "apply_before_activation")
            return {"ok": False, "error": "power_transition_or_resume_pending_no_activation",
                    "skipped": out.get("skipped"), "kernel": st_fresh}
        if (st_fresh.get("state") not in ("loaded_automatic", "recovered_automatic") or
                not _is_true(st_fresh, "hardware_auto_verified") or
                _is_true(st_fresh, "session_active") or _is_true(st_fresh, "lease_armed") or
                _is_true(st_fresh, "module_ref_held")):
            return {"ok": False, "error": "kernel_not_automatic_ready", "kernel": st_fresh}
        tel_ok, tel_why = self._fresh_activation_telemetry_ok(st_fresh)
        if not tel_ok:
            self.last_safety_hazard = f"fresh_activation_telemetry:{tel_why}"
            self._log("apply_refused_fresh_activation_telemetry", profile_id=prof["id"],
                      reason=tel_why, state=st_fresh.get("state"),
                      telemetry_status=st_fresh.get("telemetry_status"))
            return {"ok": False, "error": "fresh_activation_telemetry_failed",
                    "reason": tel_why, "kernel": st_fresh}
        token = self.token_factory(16)
        cmd = f"activate {prof['id']} {self.lease_ms} {token} {prof['table_hex']}"
        # Track local session token before write so any post-write failure can
        # actively restore rather than abandon a possibly active kernel session.
        self.active_profile = prof["id"]
        self.token = token
        self.seq = 0
        self.next_heartbeat = None
        self._log("profile_apply_requested", profile_id=prof["id"], table_sha256=prof["table_sha256"],
                  lease_ms=self.lease_ms)
        battery_before = None
        if self.battery is not None:
            battery_before = self.battery.before_fan_activate()
            self._log("battery_before_fan_activate", result=battery_before)
            if not battery_before.get("ok"):
                self._clear_session()
                return {"ok": False, "error": "battery_pre_activate_release_failed",
                        "battery": battery_before}
        try:
            self.backend.write_control(cmd)
        except BackendError as exc:
            self._log("profile_apply_write_error", profile_id=prof["id"], error=repr(exc))
            self._clear_session()
            if self.battery is not None:
                try:
                    bres = self.battery.after_fan_activate(False)
                    self._log("battery_after_fan_activate_write_error", result=bres)
                except Exception as bexc:
                    self._log("battery_after_fan_activate_write_error_exception", error=repr(bexc))
            return {"ok": False, "error": "control_write_failed"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("profile_apply_status_error_after_write", profile_id=prof["id"], error=repr(exc))
            r = self.restore("apply_status_read_failed")
            return {"ok": False, "error": "status_read_failed_after_activate", "restore": r}
        verified = (st.get("state") == "controlled_active" and _is_true(st, "session_active") and
                    st.get("active_profile") == prof["id"] and
                    str(st.get("last_code", "")).startswith("active_custom_verified"))
        if not verified:
            last_code = str(st.get("last_code") or "")
            pre_writes = str(st_fresh.get("total_ecrw_writes"))
            safe_prewrite_refusal = (
                last_code in ACTIVATION_REFUSED_RETRYABLE_NO_WRITES and
                not _is_true(st, "session_active") and not _is_true(st, "lease_armed") and
                not _is_true(st, "module_ref_held") and
                not _is_true(st, "fault_requires_review") and
                st.get("state") in ("loaded_automatic", "recovered_automatic") and
                str(st.get("total_ecrw_writes")) == pre_writes)
            if safe_prewrite_refusal:
                self._clear_session()
                self._log("profile_apply_refused_before_writes",
                          profile_id=prof["id"], last_code=last_code,
                          state=st.get("state"), writes_unchanged=True,
                          total_ecrw_writes=pre_writes)
                battery_res = None
                if self.battery is not None:
                    try:
                        battery_res = self.battery.after_fan_activate(False)
                    except Exception as exc:
                        battery_res = {"ok": False, "error": repr(exc)}
                    self._log("battery_after_fan_activate_failed_no_writes", result=battery_res)
                out = {"ok": False,
                       "error": "fresh_activation_refused_no_writes",
                       "last_code": last_code,
                       "writes_unchanged": True,
                       "kernel": st}
                if battery_res is not None:
                    out["battery"] = battery_res
                    if not battery_res.get("ok"):
                        out["error"] = "fresh_activation_refused_no_writes_battery_restore_failed"
                return out
            self._log("profile_apply_failed", profile_id=prof["id"], last_code=st.get("last_code"),
                      state=st.get("state"))
            r = self.restore("apply_verification_failed")
            self._clear_session()
            fault = _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe"
            self._write_runtime("fault_safe" if fault else "unknown", None, st.get("state"),
                                "profile_apply_failed")
            battery_res = None
            if self.battery is not None:
                if fault or _is_true(st, "module_ref_held"):
                    # Fan is fault-closed/retained; ownership is still active and
                    # must only be released by verified fan recovery. Attempting
                    # a battery profile reacquire now would see unknown active
                    # ownership and needlessly trip the battery module to
                    # FAIL_CLOSED. Keep battery safely IDLE until fan recovers.
                    battery_res = {"ok": True,
                                   "skipped": "fan_fault_requires_explicit_recovery",
                                   "mode": self.battery.module_status().get("mode")}
                else:
                    try:
                        battery_res = self.battery.after_fan_activate(False)
                    except Exception as exc:
                        battery_res = {"ok": False, "error": repr(exc)}
                self._log("battery_after_fan_activate_failed", result=battery_res)
            out = {"ok": False, "error": "kernel_activation_not_verified",
                   "last_code": st.get("last_code"), "restore": r}
            if battery_res is not None:
                out["battery"] = battery_res
                if not battery_res.get("ok"):
                    out["error"] = "kernel_activation_not_verified_battery_restore_failed"
            return out
        if self.battery is not None:
            try:
                bres = self.battery.after_fan_activate(True)
            except Exception as exc:
                bres = {"ok": False, "error": repr(exc)}
            self._log("battery_after_fan_activate", result=bres)
            if not bres.get("ok"):
                r = self.restore("battery_sync_after_activate_failed")
                return {"ok": False, "error": "battery_after_activate_sync_failed",
                        "battery": bres, "restore": r}
        post_safety = self._check_host_thermal_safety()
        if not post_safety.get("ok"):
            hazard = post_safety.get("hazard", "host_thermal_post_activation_hazard")
            self.last_safety_hazard = hazard
            self._log("safety_hazard_detected_after_activation_restoring", profile_id=prof["id"],
                      hazard=hazard, safety=post_safety)
            r = self.restore(f"safety_hazard_after_activation:{hazard}")
            self._set_thermal_fallback(hazard, prof["id"],
                                       "post_activation_thermal_or_sensor_hazard",
                                       linked_power_profile=resolved_linked)
            return {"ok": False, "error": "safety_hazard_restored_automatic",
                    "hazard": hazard, "restore": r,
                    "power_profile": self.last_power_profile_result,
                    "thermal_safety": self._thermal_safety_status_view()}
        self.next_heartbeat = self.clock() + self.heartbeat_interval_s
        warnings = []
        if preserve_saved_selection:
            self._log("profile_selection_preserved_for_resume_reapply",
                      profile_id=prof["id"])
        elif not prof["id"].startswith("custom_lcc_"):
            try:
                self.store.save_last_profile(prof["id"])
            except Exception as exc:
                self._log("profile_selection_persist_failed", profile_id=prof["id"], error=repr(exc))
                warnings.append("selection_persist_failed")
        self.last_active_profile = prof["id"]
        self.active_linked_power_profile = resolved_linked
        self.last_active_linked_power_profile = resolved_linked
        if not preserve_saved_selection:
            try:
                self.store.save_boot_restore_target(
                    prof["id"], linked_power_profile=resolved_linked)
            except Exception as exc:
                self._log("boot_restore_target_persist_failed", profile_id=prof["id"],
                          error=repr(exc))
                warnings.append("boot_restore_target_persist_failed")
        if budget is not None:
            self.auto_reapply_budget_s = budget
            self.auto_reapply_deadline = apply_started_at + budget
            self._log("auto_reapply_session_bounded", profile_id=prof["id"],
                      auto_reapply_budget_s=budget,
                      auto_reapply_deadline_monotonic=round(self.auto_reapply_deadline, 3))
        else:
            self.auto_reapply_budget_s = None
            self.auto_reapply_deadline = None
        self.power_transition_observed = False
        self.resume_candidate_profile = None
        self.resume_reapply_suppressed = False
        if not preserve_saved_selection and self.restore_override_pending:
            # A new explicit user apply to custom control supersedes an older
            # unconsumed automatic-restore override.
            self.restore_override_pending = False
            self._persist_pm_state()
        self._write_runtime("controlled_active", prof["id"], st.get("state"), "profile_apply_verified")
        self.resume_reapply_last_skip_reason = None
        self._log("profile_applied_active", profile_id=prof["id"], table_sha256=prof["table_sha256"],
                  entry_kind=st.get("entry_kind"), total_ecrw_writes=st.get("total_ecrw_writes"))
        # PPD coupling happens only after the fan activation, battery sync and
        # host thermal post-check are all confirmed successful. A PPD failure
        # never rolls back the active fan curve.
        pp_res = self._apply_power_profile(
            resolved_linked, f"profile_applied:{prof['id']}")
        if not pp_res.get("ok"):
            warnings.append("power_profile_switch_failed")
        out = {"ok": True, "profile_id": prof["id"], "kernel_state": st.get("state"),
               "entry_kind": st.get("entry_kind"), "lease_ms": self.lease_ms,
               "linked_power_profile": resolved_linked,
               "power_profile": pp_res}
        if warnings:
            out["warnings"] = warnings
        return out

    def _check_host_thermal_safety(self) -> dict:
        """Read-only mandatory host thermal monitor (independent of logging)."""
        if self.thermal_reader is None:
            return {"ok": True, "configured": False}
        try:
            t = self.thermal_reader.read()
        except Exception as exc:
            t = None
            self._log("host_thermal_read_exception", error=repr(exc))
        if not isinstance(t, dict):
            return {"ok": False, "hazard": "invalid_host_thermal_telemetry"}
        vals = []
        for k in ("coretemp_pkg_c", "coretemp_max_core_c", "gpu_c"):
            try:
                v = float(t[k])
            except Exception:
                return {"ok": False, "hazard": f"missing_or_invalid_{k}"}
            if not math.isfinite(v) or v <= 0.0 or v > 150.0:
                return {"ok": False, "hazard": f"invalid_{k}"}
            vals.append(v)
        hottest = max(vals)
        if hottest >= HOST_THERMAL_HARD_C:
            return {"ok": False, "hazard": "host_thermal_hard_limit_reached",
                    "telemetry": t, "max_c": hottest}
        if hottest >= HOST_THERMAL_WARN_C:
            self.host_thermal_warn_streak += 1
        else:
            self.host_thermal_warn_streak = 0
        if self.host_thermal_warn_streak >= HOST_THERMAL_CONFIRM_RENEWALS:
            return {"ok": False, "hazard": "sustained_host_thermal_anomaly",
                    "telemetry": t, "max_c": hottest,
                    "confirm_streak": self.host_thermal_warn_streak}
        return {"ok": True, "configured": True, "telemetry": t,
                "warn_streak": self.host_thermal_warn_streak}

    def _restore_expired_auto_reapply(self, now: float) -> dict:
        """Fail-safe bound for an automatically re-applied research session:
        restore via the regular safe service path if no post-resume runner or
        explicit user session took over before the budget expired.  This is
        independent of the pre-suspend research watchdog identity; the kernel
        watchdog and thermal monitor are unchanged."""
        deadline = self.auto_reapply_deadline
        budget = self.auto_reapply_budget_s
        profile_id = self.active_profile
        self.auto_reapply_restore_count += 1
        self._log("auto_reapply_session_budget_expired_restoring",
                  profile_id=profile_id, auto_reapply_budget_s=budget,
                  overdue_s=round(max(0.0, now - deadline), 3) if deadline is not None else None)
        r = self.restore("auto_reapply_session_budget_expired")
        ok = bool(isinstance(r, dict) and r.get("ok"))
        self._log("auto_reapply_session_budget_expired_restore_result",
                  profile_id=profile_id, ok=ok,
                  kernel_state=(r or {}).get("kernel_state") if isinstance(r, dict) else None,
                  last_code=(r or {}).get("last_code") if isinstance(r, dict) else None)
        out = {"ok": ok, "auto_applied": False,
               "reason": "auto_reapply_session_budget_expired",
               "auto_reapply_budget_s": budget, "profile_id": profile_id,
               "restore": r}
        if ok:
            out["skipped"] = "auto_reapply_session_budget_expired_restored_automatic"
        else:
            out["error"] = "auto_reapply_session_budget_expired_restore_failed"
        return out

    def heartbeat_once(self) -> dict:
        if (self.current_session() and self.auto_reapply_deadline is not None):
            now = self.clock()
            if now >= self.auto_reapply_deadline:
                return self._restore_expired_auto_reapply(now)
        if not self.current_session():
            return {"ok": True, "skipped": "no_active_session"}
        try:
            st0 = self.kernel_status()
        except BackendError as exc:
            self._log("heartbeat_precheck_status_error", error=repr(exc))
            return self._handle_heartbeat_failure("status_read_error")
        if self._fault_state(st0):
            return self._fault_deferred(st0, "heartbeat")
        if self._power_or_resume_pending(st0):
            return self._defer_power_transition(st0, "heartbeat")
        if (st0.get("state") != "controlled_active" or not _is_true(st0, "session_active")):
            return self._handle_heartbeat_failure(f"kernel_session_not_active:{st0.get('state')}")
        safety = self._check_host_thermal_safety()
        if not safety.get("ok"):
            hazard = safety.get("hazard", "host_thermal_hazard")
            return self._handle_thermal_hazard(hazard, safety)
        seq = self.seq + 1
        try:
            self.backend.write_control(f"renew {self.token} {seq}")
        except BackendError as exc:
            self._log("heartbeat_control_error", seq=seq, error=repr(exc))
            return self._handle_heartbeat_failure("control_error")
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("heartbeat_status_error", seq=seq, error=repr(exc))
            return self._handle_heartbeat_failure("status_read_error")
        if st.get("last_code") == "heartbeat_renewed_productive" and st.get("state") == "controlled_active":
            self.seq = seq
            self.next_heartbeat = self.clock() + self.heartbeat_interval_s
            return {"ok": True, "seq": seq, "last_code": st.get("last_code")}
        self._log("heartbeat_rejected_or_failed", seq=seq, last_code=st.get("last_code"),
                  state=st.get("state"))
        return self._handle_heartbeat_failure(st.get("last_code") or "unknown")

    def _handle_heartbeat_failure(self, reason: str) -> dict:
        st: dict = {"state": "unknown", "last_code": "status_unavailable"}
        try:
            st = self.kernel_status()
            if self._fault_state(st):
                self._remember_active_profile()
                self._clear_session()
                self.fault_mode = True
                self.pending_ref_reconcile = False
                self.next_ref_reconcile_check = None
                self._write_runtime("fault_safe", st.get("retained_profile") or None, st.get("state"),
                                    f"heartbeat_failure_fault:{reason}")
                self._log("heartbeat_failure_fault_no_control", reason=reason, state=st.get("state"),
                          last_code=st.get("last_code"))
                return {"ok": False, "error": "fault_safe_requires_review_no_control",
                        "reason": reason, "kernel_state": st.get("state"),
                        "last_code": st.get("last_code"), "fault": True}
            if self._power_or_resume_pending(st):
                out = self._defer_power_transition(st, f"heartbeat_failure:{reason}")
                return {"ok": True, "skipped": out.get("skipped"), "reason": reason,
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
            thermal_hold = self._accept_kernel_thermal_hold(st)
            if thermal_hold is not None:
                return thermal_hold
            if st.get("state") == "controlled_active" and _is_true(st, "session_active"):
                self.backend.write_control("restore")
                st = self.kernel_status()
            if (st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held") and
                    _is_true(st, "hardware_auto_verified") and not self._power_or_resume_pending(st) and
                    not self._fault_state(st)):
                self.backend.write_control("reconcile")
                st = self.kernel_status()
        except BackendError as exc:
            self._log("heartbeat_failure_backend_error", reason=reason, error=repr(exc))
            try:
                st = self.kernel_status()
            except BackendError:
                st = {"state": "unknown", "last_code": "status_unavailable"}
        self._remember_active_profile()
        self._clear_session()
        fault = _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe"
        if not fault and st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held"):
            self.pending_ref_reconcile = True
            self.next_ref_reconcile_check = self.clock() + self.heartbeat_interval_s
        if fault:
            self.fault_mode = True
        extra = None
        if not fault and self._auto_idle(st) and self.power_transition_observed:
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
            extra = self._finish_resume_after_verified_idle(st, self.clock())
        elif not fault and not _is_true(st, "module_ref_held"):
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
        if extra is not None and extra.get("auto_applied"):
            st_final = st
            if self.current_session():
                try:
                    st_final = self.kernel_status()
                except BackendError:
                    st_final = st
                if (st_final.get("state") == "controlled_active" and
                        _is_true(st_final, "session_active") and
                        st_final.get("active_profile") == self.active_profile):
                    self._log("heartbeat_failure_resumed_into_verified_custom_active",
                              reason=reason, profile_id=self.active_profile,
                              kernel_state=st_final.get("state"),
                              last_code=st_final.get("last_code"))
                    return {"ok": True, "recovered_via_resume_reapply": True,
                            "reason": reason, "kernel_state": st_final.get("state"),
                            "last_code": st_final.get("last_code"),
                            "active_profile": self.active_profile,
                            "resume_reapply": extra}
            # Never overwrite the controlled-active runtime record written by
            # apply() unless a later verified transition supersedes it.
            self._log("heartbeat_failure_resume_reapply_not_reconfirmed",
                      reason=reason, active_profile=self.active_profile,
                      kernel_state=st_final.get("state"))
            return {"ok": False, "error": "resume_reapply_not_reconfirmed_live_state",
                    "reason": reason, "kernel_state": st_final.get("state"),
                    "last_code": st_final.get("last_code"),
                    "active_profile": self.active_profile,
                    "resume_reapply": extra}
        self._write_runtime("fault_safe" if fault else ("automatic" if st.get("state") == "recovered_automatic" else "unknown"),
                            st.get("retained_profile") or None, st.get("state"), f"heartbeat_failure:{reason}")
        self._log("heartbeat_failure_recovered_or_fault", reason=reason, state=st.get("state"),
                  last_code=st.get("last_code"), fault_requires_review=fault)
        out = {"ok": False, "error": "heartbeat_failure_restored_or_fault", "reason": reason,
               "kernel_state": st.get("state"), "last_code": st.get("last_code"), "fault": fault}
        if extra is not None:
            out["resume_reapply"] = extra
        return out

    def _finish_resume_after_verified_idle(self, st: dict, now: float) -> dict | None:
        if self._split_anomaly_blocked(st):
            return {"ok": True, "skipped": "split_anomaly_activation_blocked_requires_reboot",
                    "auto_applied": False}
        """Called after a qualified kernel PM completion generation + regular
        reconcile + verified automatic idle. Uses only the kernel-recorded
        pre-suspend active-custom intent (not historical last_active_profile),
        an explicit enabled user setting and a non-suppressed user-restore
        state; reapply goes through the existing safe apply path. Never
        auto-applies on unknown/foreign/zero/fault/invalid state."""
        self.pending_ref_reconcile = False
        self.next_ref_reconcile_check = None
        if not self.power_transition_observed:
            return None
        candidate = self.resume_candidate_profile
        candidate_source = self.resume_candidate_source
        candidate_linked = (self.resume_candidate_linked_power_profile or
                            self._resolve_linked_power_profile(candidate))
        suppressed = self.resume_reapply_suppressed
        generation = self.pm_transition_event_generation
        self.power_transition_observed = False
        self.resume_candidate_profile = None
        self.resume_candidate_source = None
        self.resume_candidate_linked_power_profile = None
        self.resume_reapply_suppressed = False
        self.pm_transition_event_generation = None
        setting = self._load_resume_reapply_setting()
        if not self._auto_idle(st):
            self._log("resume_reapply_skipped_not_verified_automatic", state=st.get("state"),
                      last_code=st.get("last_code"), generation=generation)
            return {"ok": True, "skipped": "resume_not_verified_automatic", "auto_applied": False}
        if suppressed:
            self._log("resume_reapply_suppressed_by_explicit_user_restore",
                      generation=generation, pre_suspend_custom_candidate=candidate)
            return {"ok": True, "skipped": "resume_reapply_suppressed_by_user_restore",
                    "auto_applied": False, "generation": generation}
        if self.pm_state_persist_failed:
            self._log("resume_reapply_blocked_persistence_unconfirmed",
                      generation=generation, candidate=candidate)
            return {"ok": True, "skipped": "resume_reapply_blocked_persistence_unconfirmed",
                    "auto_applied": False, "generation": generation}
        if not candidate:
            self._log("resume_reapply_skipped_no_pre_suspend_active_custom_intent",
                      generation=generation, historical_last_active_profile=self.last_active_profile,
                      candidate_source=candidate_source)
            return {"ok": True, "skipped": "no_pre_suspend_active_custom_intent",
                    "auto_applied": False, "generation": generation}
        if setting.get("enabled") is not True:
            self._log("resume_reapply_disabled_no_action", setting_source=setting.get("source"),
                      pre_suspend_custom_candidate=candidate, generation=generation)
            return {"ok": True, "skipped": "resume_reapply_disabled",
                    "auto_applied": False, "pre_suspend_custom_candidate": candidate,
                    "candidate_source": candidate_source, "generation": generation}
        if not self._profile_available(candidate):
            self._log("resume_reapply_skipped_no_valid_pre_suspend_custom_profile",
                      candidate=candidate, generation=generation)
            return {"ok": True, "skipped": "no_valid_pre_suspend_custom_profile",
                    "auto_applied": False, "generation": generation}
        retained = st.get("retained_profile")
        # An S4 power cycle resets the E24 EC fan table to zero_table
        # (split 0x20). Once the kernel verifies that baseline, reapply can use
        # the full 99-write entry path with thermal, lease, and watchdog guards.
        # Unknown tables or a different known profile require explicit Apply.
        if (not self._profile_available(retained)
                and retained not in ("zero_table", "custom_native_curve")):
            self._log("resume_reapply_skipped_retained_not_known_profile",
                      retained_profile=retained, candidate=candidate,
                      generation=generation)
            return {"ok": True, "skipped": "retained_not_known_profile", "auto_applied": False,
                    "generation": generation}
        custom_retained_native = (candidate.startswith("custom_lcc_")
                                  and retained == "custom_native_curve")
        if retained != candidate and retained != "zero_table" and not custom_retained_native:
            # Hardware/retained table no longer equals the pre-suspend candidate
            # and is not the fresh verified zero_table cold-boot baseline:
            # treat as changed/foreign state; require fresh explicit user apply.
            self._log("resume_reapply_skipped_retained_not_exact_pre_suspend_candidate",
                      retained_profile=retained, candidate=candidate,
                      generation=generation)
            return {"ok": True, "skipped": "retained_not_exact_pre_suspend_candidate",
                    "auto_applied": False, "generation": generation}
        self._log("resume_reapply_baseline_accepted",
                  retained_profile=retained, candidate=candidate,
                  baseline_kind=("exact_candidate" if retained == candidate else "fresh_verified_zero_table_hibernate_reset"),
                  candidate_source=candidate_source, generation=generation)
        if retained == "zero_table" and not self._zero_table_full_entry_allowed(candidate):
            # Kernel zero_table full-entry path validates native fan curves only;
            # fixed-duty profiles are rejected before any EC write. Keep firmware
            # automatic and surface the derivation clearly instead of a blind
            # kernel attempt.
            self.resume_reapply_last_skip_reason = "zero_table_requires_native_curve_profile"
            self._log("resume_reapply_skipped_zero_table_requires_native_curve_profile",
                      retained_profile=retained, candidate=candidate,
                      candidate_source=candidate_source, generation=generation,
                      allowed_profiles=sorted(ZERO_TABLE_FULL_ENTRY_PROFILES))
            return {"ok": True, "skipped": "zero_table_requires_native_curve_profile",
                    "auto_applied": False, "profile_id": candidate,
                    "retained_profile": retained, "generation": generation}
        if not AUTO_REAPPLY_EFFECTIVE_ENABLED:
            self._log("resume_reapply_effective_disabled",
                      stored_enabled=True, effective_enabled=False,
                      candidate=candidate, retained_profile=st.get("retained_profile"),
                      generation=generation, auto_applied=False)
            return {"ok": True,
                    "skipped": "resume_reapply_effective_disabled",
                    "stored_enabled": True, "effective_enabled": False,
                    "candidate": candidate, "auto_applied": False,
                    "generation": generation}
        thermal_ok, thermal_info = self._resume_reapply_thermal_ready(st)
        if not thermal_ok:
            deadline = float(now) + RESUME_REAPPLY_THERMAL_WAIT_MAX_S
            nxt = float(now) + RESUME_REAPPLY_RETRY_INTERVAL_S
            self.resume_reapply_pending_candidate = candidate
            self.resume_reapply_pending_generation = generation
            self.resume_reapply_pending_source = candidate_source
            self.resume_reapply_pending_linked_power_profile = candidate_linked
            self.resume_reapply_pending_deadline = deadline
            self.resume_reapply_next_attempt = nxt
            self.resume_reapply_retry_count = 0
            self.resume_reapply_last_error = RESUME_REAPPLY_THERMAL_WAIT_ERROR
            self._log("resume_reapply_deferred_thermal_stabilization",
                      profile_id=candidate, generation=generation,
                      candidate_source=candidate_source, thermal=thermal_info,
                      max_s=RESUME_REAPPLY_THERMAL_WAIT_MAX_S,
                      next_attempt=round(nxt, 3), deadline=round(deadline, 3))
            return {"ok": False, "attempted": False, "profile_id": candidate,
                    "candidate_source": candidate_source, "auto_applied": False,
                    "retry_scheduled": True,
                    "retry_error": RESUME_REAPPLY_THERMAL_WAIT_ERROR,
                    "thermal_wait": thermal_info,
                    "generation": generation, "deferred": True,
                    "next_attempt": nxt, "deadline": deadline}
        self._clear_resume_reapply_pending("new_resume_attempt")
        try:
            # Product reapply uses the normal lease/watchdog session without
            # the research-only 120 s expiry.
            res = self.apply(candidate, preserve_saved_selection=True,
                             auto_reapply_budget_s=None,
                             linked_power_profile=candidate_linked)
        except Exception as exc:
            self._log("resume_reapply_exception", profile_id=candidate, error=repr(exc))
            res = {"ok": False, "error": "reapply_exception"}
        self._log("resume_reapply_attempted", profile_id=candidate, ok=bool(res.get("ok")),
                  error=res.get("error"), auto_applied=bool(res.get("ok")),
                  candidate_source=candidate_source, generation=generation,
                  retained_profile=st.get("retained_profile"), retry_attempt=0)
        if not res.get("ok") and res.get("error") in RESUME_REAPPLY_RETRYABLE_ERRORS:
            deadline = float(now) + RESUME_REAPPLY_RETRY_MAX_S
            nxt = float(now) + RESUME_REAPPLY_RETRY_INTERVAL_S
            self.resume_reapply_pending_candidate = candidate
            self.resume_reapply_pending_generation = generation
            self.resume_reapply_pending_source = candidate_source
            self.resume_reapply_pending_linked_power_profile = candidate_linked
            self.resume_reapply_pending_deadline = deadline
            self.resume_reapply_next_attempt = nxt
            self.resume_reapply_retry_count = 0
            self.resume_reapply_last_error = str(res.get("error"))
            self._log("resume_reapply_retry_scheduled", profile_id=candidate,
                      generation=generation, error=res.get("error"),
                      reason=res.get("reason"), max_s=RESUME_REAPPLY_RETRY_MAX_S,
                      interval_s=RESUME_REAPPLY_RETRY_INTERVAL_S,
                      next_attempt=round(nxt, 3), deadline=round(deadline, 3),
                      candidate_source=candidate_source)
            return {"ok": False, "attempted": True, "profile_id": candidate,
                    "candidate_source": candidate_source, "result": res,
                    "auto_applied": False, "retry_scheduled": True,
                    "retry_error": res.get("error"), "generation": generation}
        return {"ok": bool(res.get("ok")), "attempted": True, "profile_id": candidate,
                "candidate_source": candidate_source, "result": res,
                "auto_applied": bool(res.get("ok")), "generation": generation}

    def _maybe_retry_resume_reapply(self, now: float) -> dict | None:
        candidate = self.resume_reapply_pending_candidate
        if not candidate:
            return None
        if self.resume_reapply_next_attempt is None or now < self.resume_reapply_next_attempt:
            return None
        generation = self.resume_reapply_pending_generation
        source = self.resume_reapply_pending_source
        deadline = self.resume_reapply_pending_deadline
        if self.current_session():
            self._clear_resume_reapply_pending("session_active")
            return None
        if deadline is None or now >= deadline:
            err = self.resume_reapply_last_error
            if err == RESUME_REAPPLY_THERMAL_WAIT_ERROR:
                self.resume_reapply_last_skip_reason = "thermal_stabilization_timeout"
            self._log("resume_reapply_retry_exhausted", profile_id=candidate,
                      generation=generation, last_error=err, candidate_source=source,
                      retry_count=self.resume_reapply_retry_count)
            self._clear_resume_reapply_pending()
            return {"ok": False, "error": "resume_reapply_transient_retry_exhausted",
                    "profile_id": candidate, "generation": generation,
                    "last_error": err, "auto_applied": False}
        setting = self._load_resume_reapply_setting()
        if setting.get("enabled") is not True or not AUTO_REAPPLY_EFFECTIVE_ENABLED:
            self._clear_resume_reapply_pending("resume_reapply_disabled")
            return {"ok": True, "skipped": "resume_reapply_disabled",
                    "auto_applied": False, "profile_id": candidate}
        if (self.restore_override_pending or self.resume_reapply_suppressed or
                self.suppressed_pm_generation == generation):
            self._clear_resume_reapply_pending("suppressed_by_explicit_user_restore")
            return {"ok": True, "skipped": "resume_reapply_suppressed_by_user_restore",
                    "auto_applied": False, "profile_id": candidate}
        if not self._profile_available(candidate):
            self._clear_resume_reapply_pending("candidate_not_known")
            return {"ok": True, "skipped": "no_valid_pre_suspend_custom_profile",
                    "auto_applied": False}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("resume_reapply_retry_status_error", profile_id=candidate,
                      error=repr(exc))
            nxt = now + RESUME_REAPPLY_RETRY_INTERVAL_S
            if nxt >= deadline:
                self._clear_resume_reapply_pending("retry_deadline_after_status_error")
                return {"ok": False, "error": "resume_reapply_transient_retry_exhausted",
                        "auto_applied": False, "profile_id": candidate}
            self.resume_reapply_next_attempt = nxt
            return {"ok": True, "deferred": True, "auto_applied": False,
                    "reason": "status_read_error", "profile_id": candidate}
        # kernel_status() can observe a new PM generation/reset, clear pending
        # state, consume restore_override_pending, or set suppression. Never
        # continue a stale retry after that refresh.
        stale_after_refresh = (
            self.resume_reapply_pending_candidate != candidate or
            self.resume_reapply_pending_generation != generation or
            self.resume_reapply_pending_deadline != deadline or
            self.restore_override_pending or self.resume_reapply_suppressed or
            self.suppressed_pm_generation == generation)
        if stale_after_refresh:
            if (self.resume_reapply_pending_candidate == candidate and
                    self.resume_reapply_pending_generation == generation):
                self._clear_resume_reapply_pending("invalidated_after_status_refresh")
            self._log("resume_reapply_retry_aborted_stale_after_status",
                      profile_id=candidate, generation=generation,
                      pending_candidate=self.resume_reapply_pending_candidate,
                      pending_generation=self.resume_reapply_pending_generation,
                      restore_override_pending=self.restore_override_pending,
                      resume_reapply_suppressed=self.resume_reapply_suppressed)
            return {"ok": True, "skipped": "resume_reapply_pending_invalidated",
                    "auto_applied": False, "profile_id": candidate,
                    "generation": generation}
        if self._fault_state(st):
            self.fault_mode = True
            self._clear_resume_intents_on_fault_or_recovery("retry_fault_state")
            return {"ok": False, "error": "fault_safe_requires_review", "auto_applied": False}
        if self._split_anomaly_blocked(st):
            self._activation_blocked_error(st, "resume_reapply_retry", write_runtime=True)
            self._clear_resume_reapply_pending("split_anomaly_blocked")
            return {"ok": False, "error": "split_anomaly_activation_blocked_requires_regular_reboot",
                    "auto_applied": False}
        if self._power_or_resume_pending(st) or not self._auto_idle(st):
            self._clear_resume_reapply_pending("state_not_verified_automatic_idle")
            return {"ok": True, "skipped": "resume_not_verified_automatic",
                    "auto_applied": False, "profile_id": candidate}
        retry_retained = st.get("retained_profile")
        retry_custom_native = (candidate.startswith("custom_lcc_")
                               and retry_retained == "custom_native_curve")
        if retry_retained not in (candidate, "zero_table") and not retry_custom_native:
            self._clear_resume_reapply_pending("retained_not_exact_pre_suspend_candidate")
            return {"ok": True, "skipped": "retained_not_exact_pre_suspend_candidate",
                    "auto_applied": False, "profile_id": candidate}
        if retry_retained == "zero_table" and not self._zero_table_full_entry_allowed(candidate):
            self.resume_reapply_last_skip_reason = "zero_table_requires_native_curve_profile"
            self._log("resume_reapply_skipped_zero_table_requires_native_curve_profile",
                      retained_profile="zero_table", candidate=candidate,
                      candidate_source=source, generation=generation, retry_attempt=True)
            self._clear_resume_reapply_pending("zero_table_requires_native_curve_profile")
            return {"ok": True, "skipped": "zero_table_requires_native_curve_profile",
                    "auto_applied": False, "profile_id": candidate}
        thermal_ok, thermal_info = self._resume_reapply_thermal_ready(st)
        if not thermal_ok:
            nxt = now + RESUME_REAPPLY_RETRY_INTERVAL_S
            if nxt >= deadline:
                self._log("resume_reapply_thermal_wait_exhausted",
                          profile_id=candidate, generation=generation,
                          candidate_source=source, thermal=thermal_info,
                          retry_count=self.resume_reapply_retry_count,
                          deadline=round(deadline, 3))
                self.resume_reapply_last_error = RESUME_REAPPLY_THERMAL_WAIT_ERROR
                self.resume_reapply_last_skip_reason = "thermal_stabilization_timeout"
                self._clear_resume_reapply_pending("thermal_stabilization_timeout")
                return {"ok": False, "error": "resume_reapply_transient_retry_exhausted",
                        "profile_id": candidate,
                        "last_error": RESUME_REAPPLY_THERMAL_WAIT_ERROR,
                        "auto_applied": False, "thermal_wait": thermal_info}
            self.resume_reapply_next_attempt = nxt
            self.resume_reapply_last_error = RESUME_REAPPLY_THERMAL_WAIT_ERROR
            self._log("resume_reapply_retry_thermal_stabilization_wait",
                      profile_id=candidate, generation=generation,
                      candidate_source=source, thermal=thermal_info,
                      retry_count=self.resume_reapply_retry_count,
                      next_attempt=round(nxt, 3), deadline=round(deadline, 3))
            return {"ok": False, "deferred": True, "auto_applied": False,
                    "profile_id": candidate,
                    "last_error": RESUME_REAPPLY_THERMAL_WAIT_ERROR,
                    "thermal_wait": thermal_info,
                    "retry_attempt": self.resume_reapply_retry_count}
        self.resume_reapply_retry_count += 1
        retry_n = self.resume_reapply_retry_count
        retry_linked = (self.resume_reapply_pending_linked_power_profile or
                        self._resolve_linked_power_profile(candidate))
        try:
            res = self.apply(candidate, preserve_saved_selection=True,
                             auto_reapply_budget_s=None,
                             linked_power_profile=retry_linked)
        except Exception as exc:
            self._log("resume_reapply_retry_exception", profile_id=candidate,
                      error=repr(exc), retry_attempt=retry_n)
            res = {"ok": False, "error": "reapply_exception"}
        self._log("resume_reapply_attempted", profile_id=candidate, ok=bool(res.get("ok")),
                  error=res.get("error"), auto_applied=bool(res.get("ok")),
                  candidate_source=source, generation=generation,
                  retained_profile=st.get("retained_profile"), retry_attempt=retry_n)
        if res.get("ok"):
            self._clear_resume_reapply_pending()
            return {"ok": True, "attempted": True, "profile_id": candidate,
                    "result": res, "auto_applied": True, "retry_attempt": retry_n,
                    "candidate_source": source, "generation": generation}
        self.resume_reapply_last_error = str(res.get("error"))
        retryable = res.get("error") in RESUME_REAPPLY_RETRYABLE_ERRORS
        nxt = now + RESUME_REAPPLY_RETRY_INTERVAL_S
        if not retryable or nxt >= deadline:
            reason = "non_retryable_error" if not retryable else "retry_deadline"
            self._log("resume_reapply_retry_exhausted", profile_id=candidate,
                      generation=generation, last_error=res.get("error"),
                      candidate_source=source, retry_count=retry_n, reason=reason)
            self._clear_resume_reapply_pending()
            return {"ok": False, "error": "resume_reapply_transient_retry_exhausted",
                    "profile_id": candidate, "last_error": res.get("error"),
                    "auto_applied": False, "retry_attempt": retry_n}
        self.resume_reapply_next_attempt = nxt
        self._log("resume_reapply_retry_rescheduled", profile_id=candidate,
                  generation=generation, error=res.get("error"),
                  retry_attempt=retry_n, next_attempt=round(nxt, 3),
                  deadline=round(deadline, 3))
        return {"ok": False, "deferred": True, "auto_applied": False,
                "profile_id": candidate, "last_error": res.get("error"),
                "retry_attempt": retry_n}

    def _maintenance_pending_reconcile(self, now: float) -> dict | None:
        if not self.pending_ref_reconcile or self.next_ref_reconcile_check is None or now < self.next_ref_reconcile_check:
            return None
        self.next_ref_reconcile_check = now + self.heartbeat_interval_s
        try:
            st = self.kernel_status()
            if self._fault_state(st):
                self.fault_mode = True
                self.pending_ref_reconcile = False
                self.next_ref_reconcile_check = None
                self.power_transition_observed = False
                self.resume_candidate_profile = None
                self.resume_reapply_suppressed = False
                self._log("pending_ref_reconcile_fault", state=st.get("state"),
                          last_code=st.get("last_code"), fault_reason=st.get("fault_reason"))
                return {"ok": False, "error": "pending_ref_reconcile_fault",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
            if self._split_anomaly_blocked(st):
                self.pending_ref_reconcile = False
                self.next_ref_reconcile_check = None
                out = self._activation_blocked_error(st, "pending_ref_reconcile",
                                                     write_runtime=True)
                out["kernel_state"] = st.get("state")
                out["last_code"] = st.get("last_code")
                return out
            if self._power_or_resume_pending(st):
                self._log("pending_ref_reconcile_deferred_power_transition_or_resume",
                          state=st.get("state"), last_code=st.get("last_code"),
                          resume_pending=_is_true(st, "resume_pending"),
                          power_transition_prepared=_is_true(st, "power_transition_prepared"))
                return None
            if (st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held") and
                    _is_true(st, "hardware_auto_verified") and not _is_true(st, "fault_requires_review")):
                self.backend.write_control("reconcile")
                st = self.kernel_status()
                self._log("post_resume_pending_ref_reconcile", state=st.get("state"),
                          module_ref_held=st.get("module_ref_held"),
                          last_code=st.get("last_code"))
            if _is_true(st, "module_ref_held"):
                if self._fault_state(st):
                    self.fault_mode = True
                    self.pending_ref_reconcile = False
                    self.next_ref_reconcile_check = None
                    self.power_transition_observed = False
                    return {"ok": False, "error": "pending_ref_reconcile_fault",
                            "kernel_state": st.get("state"), "last_code": st.get("last_code")}
                return None
            if not self._auto_idle(st):
                if self._fault_state(st):
                    self.fault_mode = True
                    self.pending_ref_reconcile = False
                    self.next_ref_reconcile_check = None
                    self.power_transition_observed = False
                    return {"ok": False, "error": "pending_ref_reconcile_fault",
                            "kernel_state": st.get("state"), "last_code": st.get("last_code")}
                return None
            out = {"ok": True, "reconciled": True, "kernel_state": st.get("state"),
                   "last_code": st.get("last_code")}
            extra = self._finish_resume_after_verified_idle(st, now)
            if extra is not None:
                out["resume_reapply"] = extra
                if extra.get("auto_applied"):
                    try:
                        st_final = self.kernel_status()
                        out["kernel_state"] = st_final.get("state")
                        out["last_code"] = st_final.get("last_code")
                        out["active_profile"] = self.active_profile
                        out["auto_applied"] = True
                    except BackendError:
                        pass
            return out
        except BackendError as exc:
            self._log("pending_ref_reconcile_backend_error", error=repr(exc))
        return None

    def tick(self, now: float | None = None) -> dict | None:
        now = self.clock() if now is None else now
        if (self.current_session() and self.auto_reapply_deadline is not None and
                now >= self.auto_reapply_deadline):
            return self._restore_expired_auto_reapply(now)
        if not self.current_session():
            if self.thermal_pending is not None:
                return self._tick_thermal_pending(now)
            retry_out = self._maybe_retry_resume_reapply(now)
            if retry_out is not None:
                return retry_out
            out = self._maintenance_pending_reconcile(now)
            if out is not None:
                return out
            # Idle periodic read-only poll qualifies completed PM transition
            # generations even if no prepared/resume-pending state or local
            # session existed. It emits no command unless a pending module ref
            # needs the regular verified reconcile or optional safe reapply.
            if self.next_idle_poll is None or now >= self.next_idle_poll:
                self.next_idle_poll = now + min(1.0, self.heartbeat_interval_s)
                try:
                    st_poll = self.kernel_status()
                except BackendError as exc:
                    self._log("idle_status_poll_backend_error", error=repr(exc))
                    return None
                if self.battery is not None and not self.fault_mode:
                    try:
                        bres = self.battery.tick_reconcile(
                            self._battery_fan_custom_active(st_poll),
                            fan_automatic_verified_idle=self._auto_idle(st_poll))
                        if not bres.get("ok") and not bres.get("skipped"):
                            self._log("battery_tick_reconcile_error", result=bres)
                    except Exception as exc:
                        self._log("battery_tick_reconcile_exception", error=repr(exc))
                if (self.pending_ref_reconcile and self.next_ref_reconcile_check is not None and
                        now >= self.next_ref_reconcile_check):
                    return self._maintenance_pending_reconcile(now)
            return None
        if self.next_heartbeat is not None and now >= self.next_heartbeat:
            return self.heartbeat_once()
        return None

    def _finish_restore_status(self, st: dict) -> dict:
        self.host_thermal_warn_streak = 0
        if (st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held") and
                not self._power_or_resume_pending(st) and not self._fault_state(st) and
                _is_true(st, "hardware_auto_verified")):
            try:
                self.backend.write_control("reconcile")
                st = self.kernel_status()
            except BackendError as exc:
                self._log("restore_reconcile_backend_error", error=repr(exc))
        self._clear_session()
        if not _is_true(st, "module_ref_held"):
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
        ok = self._auto_idle(st)
        self._write_runtime("automatic" if ok else ("fault_safe" if st.get("state") == "fault_safe" else "unknown"),
                            st.get("retained_profile") or None, st.get("state"), "service_restore")
        return {"ok": ok, "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                "retained_profile": st.get("retained_profile"),
                "module_ref_held": _is_true(st, "module_ref_held"),
                "fault_requires_review": _is_true(st, "fault_requires_review")}

    def restore(self, reason: str = "service_restore") -> dict:
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("restore")
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery"}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("restore_status_error", reason=reason, error=repr(exc))
            self._clear_session()
            return {"ok": False, "error": "status_read_failed"}
        if _is_true(st, "fault_requires_review") or st.get("state") == "fault_safe":
            self._remember_active_profile()
            self._clear_session()
            self.fault_mode = True
            return {"ok": False, "error": "fault_requires_review", "kernel_state": st.get("state"),
                    "last_code": st.get("last_code")}
        if self._split_anomaly_blocked(st):
            return self._activation_blocked_error(st, f"restore:{reason}")
        if self._power_or_resume_pending(st):
            out = self._defer_power_transition(st, f"restore:{reason}")
            return {"ok": False, "error": "power_transition_or_resume_pending_no_restore",
                    "skipped": out.get("skipped"), "kernel_state": st.get("state"),
                    "last_code": st.get("last_code")}
        if not self.current_session() and not (st.get("state") == "controlled_active" or _is_true(st, "session_active")):
            # Even with no local session, a watchdog-completed restore may
            # leave module_ref_held pending; restore command reconciles it.
            if self._idle_boost_active(st):
                try:
                    st2, boost_ok = self._clear_idle_boost_for_automatic(f"restore:{reason}", st)
                except BackendError as exc:
                    self._log("restore_idle_boost_backend_error", reason=reason, error=repr(exc))
                    return {"ok": False, "error": "control_write_failed",
                            "kernel_state": st.get("state")}
                if not boost_ok:
                    return {"ok": False, "error": "idle_boost_clear_failed",
                            "kernel_state": st2.get("state"), "last_code": st2.get("last_code")}
                self._write_runtime("automatic", st2.get("retained_profile") or None,
                                    st2.get("state"), "restore_idle_boost_cleared")
                self._log("idle_boost_cleared_by_restore", reason=reason,
                          state=st2.get("state"), last_code=st2.get("last_code"))
                return {"ok": True, "boost_cleared": True,
                        "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                        "retained_profile": st2.get("retained_profile"),
                        "module_ref_held": _is_true(st2, "module_ref_held"),
                        "fault_requires_review": _is_true(st2, "fault_requires_review")}
            if st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held"):
                out = self._finish_restore_status(st)
                self._log("session_reconciled_no_local_session", reason=reason, ok=out.get("ok"),
                          state=out.get("kernel_state"), last_code=out.get("last_code"))
                return out
            return {"ok": True, "skipped": "no_active_session", "kernel_state": st.get("state")}
        if not self.current_session() and st.get("state") == "controlled_active":
            reason = "restore_unowned_active"
        try:
            self.backend.write_control("restore")
        except BackendError as exc:
            self._log("restore_control_error", reason=reason, error=repr(exc))
            return {"ok": False, "error": "control_write_failed", "kernel_state": st.get("state")}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("restore_status_error_after_write", reason=reason, error=repr(exc))
            self._clear_session()
            return {"ok": False, "error": "status_read_failed_after_restore"}
        return self._complete_verified_restore(st, reason)

    def _complete_verified_restore(self, st: dict, reason: str) -> dict:
        out = self._finish_restore_status(st)
        if out.get("ok") and self.battery is not None and not getattr(self.battery, "suspending", False):
            try:
                bres = self.battery.after_fan_restore()
                self._log("battery_after_fan_restore", reason=reason, result=bres)
                out["battery"] = bres
                if not isinstance(bres, dict) or not bres.get("ok"):
                    out["ok"] = False
                    out["error"] = "battery_after_fan_restore_failed"
            except Exception as exc:
                self._log("battery_after_fan_restore_exception", reason=reason, error=repr(exc))
                out["battery"] = {"ok": False, "error": repr(exc)}
                out["ok"] = False
                out["error"] = "battery_after_fan_restore_exception"
        self._log("session_restored" if out.get("ok") else "session_restore_incomplete", reason=reason,
                  state=out.get("kernel_state"), last_code=out.get("last_code"),
                  retained_profile=out.get("retained_profile"))
        return out

    def shutdown(self) -> dict:
        self._clear_thermal_safety("service_shutdown")
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("service_shutdown")
        if self.fault_mode:
            r = {"ok": True, "skipped": "fault_mode_no_automatic_writes"}
            self._clear_session()
            self._log("service_stopped_in_fault_mode", restore_result=r)
            return r
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("shutdown_status_error", error=repr(exc))
            st = {}
        if self._userspace_prepared_only(st) and not self._fault_state(st):
            self._log("service_shutdown_stale_userspace_prepared_cancelling",
                      kernel_state=st.get("state"), last_code=st.get("last_code"),
                      pm_phase=st.get("pm_phase"))
            c_res = self.suspend_cancel()
            try:
                st = self.kernel_status()
            except BackendError:
                st = {}
            if self._fault_state(st) or self.fault_mode:
                self._clear_session()
                return {"ok": False, "error": "shutdown_stale_cancel_fault",
                        "cancel": c_res, "kernel_state": st.get("state"),
                        "last_code": st.get("last_code")}
            if c_res.get("ok"):
                self._clear_session()
                self._log("service_stopped_stale_userspace_prepare_cancelled",
                          cancel_code=c_res.get("last_code"),
                          activation_blocked=bool(c_res.get("activation_blocked")))
                return {"ok": True, "skipped": "stale_userspace_prepare_cancelled",
                        "cancel": c_res, "kernel_state": st.get("state"),
                        "last_code": st.get("last_code")}
        if self._split_anomaly_blocked(st) or self.activation_blocked_mode:
            self._clear_session()
            r = {"ok": True, "skipped": "activation_blocked_no_automatic_writes",
                 "activation_blocked": True, "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                 "kernel_state": st.get("state"), "last_code": st.get("last_code")}
            self._log("service_stopped_split_anomaly_activation_blocked", result=r)
            return r
        if self._power_or_resume_pending(st):
            self._defer_power_transition(st, "service_shutdown")
            r = {"ok": True, "skipped": "power_transition_prepared_or_resume_pending_no_command"}
        elif self.current_session() or st.get("state") == "controlled_active" or _is_true(st, "session_active"):
            r = self.restore("service_shutdown")
        elif st.get("state") == "recovered_automatic" and _is_true(st, "module_ref_held"):
            if _is_true(st, "hardware_auto_verified"):
                r = self.restore("service_shutdown_reconcile")
            else:
                r = {"ok": True, "skipped": "pending_ref_not_hardware_verified_no_command"}
        elif self._idle_boost_active(st):
            try:
                st2, boost_ok = self._clear_idle_boost_for_automatic("service_shutdown", st)
                r = {"ok": boost_ok, "boost_cleared": boost_ok,
                     "kernel_state": st2.get("state"), "last_code": st2.get("last_code")}
                if not boost_ok:
                    r["error"] = "idle_boost_clear_failed"
            except BackendError as exc:
                self._log("shutdown_idle_boost_backend_error", error=repr(exc))
                r = {"ok": False, "error": "idle_boost_clear_failed"}
        else:
            r = {"ok": True, "skipped": "no_active_session"}
        # Battery profile is deliberately NOT reset on service shutdown/restart:
        # it is a user-selected persistent native profile held safely by the
        # kernel battery module (fans remain firmware automatic); service
        # restart adopts it after fresh verification, explicit restore-default
        # or rollback releases it.
        self._clear_session()
        self._log("service_stopped", restore_ok=r.get("ok"), restore_result=r)
        return r

    def _explicit_recovery(self, command: str, confirm: str, expected: str) -> dict:
        if confirm != expected:
            return {"ok": False, "error": "explicit_confirmation_required",
                    "expected_confirm": expected}
        self._clear_resume_intents_on_fault_or_recovery("explicit_recovery_attempt")
        try:
            self.backend.write_control(command)
            st = self.kernel_status()
        except BackendError as exc:
            self._log("explicit_recovery_backend_error", command=command, error=repr(exc))
            return {"ok": False, "error": "backend_error"}
        ok = self._auto_idle(st)
        self._clear_session()
        self._write_runtime("automatic" if ok else ("fault_safe" if st.get("state") == "fault_safe" else "unknown"),
                            st.get("retained_profile") or None, st.get("state"),
                            f"explicit_recovery:{command}")
        if ok:
            self.fault_mode = False
            self.pending_ref_reconcile = False
            self.next_ref_reconcile_check = None
            self.power_transition_observed = False
            self.resume_candidate_profile = None
            self.resume_reapply_suppressed = False
            self.pm_transition_event_generation = None
            self.restore_override_pending = False
            self._persist_pm_state()
        self._log("explicit_recovery_attempted", command=command, ok=ok, state=st.get("state"),
                  last_code=st.get("last_code"))
        return {"ok": ok, "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                "fault_requires_review": _is_true(st, "fault_requires_review"),
                "module_ref_held": _is_true(st, "module_ref_held"), "fault_mode": self.fault_mode}

    def _mark_user_restore_override(self) -> None:
        """Explicit user restore/automatic request takes precedence over any
        pending resume reapply, including during prepared/resume-pending,
        immediately after observed completion, or across transient backend
        read failures and service restart."""
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("explicit_user_restore")
        try:
            st = self.kernel_status()
            read_error = False
        except BackendError as exc:
            st = {}
            read_error = True
            self._log("explicit_user_restore_status_read_error_fail_closed",
                      error=repr(exc))
        if read_error:
            # Fail closed: preserve/record automatic intent for the next
            # completed PM generation without clearing an older override.
            self.restore_override_pending = True
            self.resume_candidate_profile = None
            self.resume_reapply_suppressed = False
            self.power_transition_observed = False
            self.pm_transition_event_generation = None
            self._persist_pm_state()
            return
        pending = self._power_or_resume_pending(st)
        if pending:
            self.restore_override_pending = True
            self.resume_candidate_profile = None
            self.resume_reapply_suppressed = False
            self._persist_pm_state()
            self._log("explicit_user_restore_override_pending_resume",
                      generation=self.pm_transition_event_generation,
                      restore_override_pending=True)
            return
        if self.power_transition_observed:
            if self.pm_transition_event_generation is not None:
                gen = self.pm_transition_event_generation
                self.suppressed_pm_generation = gen
                self.restore_override_pending = False
            else:
                # Observed prepared state but completion generation not seen
                # yet: suppress the upcoming completed generation.
                self.restore_override_pending = True
                gen = None
            self.resume_reapply_suppressed = True
            self.resume_candidate_profile = None
            self.power_transition_observed = False
            self.pm_transition_event_generation = None
            self._persist_pm_state()
            self._log("explicit_user_restore_override_suppressed_observed_transition",
                      suppressed_generation=gen,
                      restore_override_pending=self.restore_override_pending)
            return
        # Preserve any already persisted pending override (e.g. module reload);
        # never clear it merely because a status snapshot is currently idle.
        self.resume_candidate_profile = None
        self.resume_reapply_suppressed = False
        self.power_transition_observed = False
        self.pm_transition_event_generation = None
        self._persist_pm_state()
        self._log("explicit_user_restore_intent_recorded", restored_to_automatic=True,
                  restore_override_pending_preserved=self.restore_override_pending)

    def suspend_prepare(self) -> dict:
        """Wrapper: release battery ownership before fan suspend preparation;
        on inner failure (suspend aborted before kernel PM) restore same-boot
        battery hold; on success keep released across sleep."""
        # A profile in the *temporary* temperature-only hold is still the
        # user's pre-suspend intent. Preserve that candidate across the power
        # transition so resume-reapply can restore it later through the normal
        # thermal-gated retry/apply path (which re-checks temperature and
        # re-engages thermal protection if still too hot). Permanent fallback,
        # faults and explicit Firmware Automatic still never auto-restore.
        thermal_resume_candidate = None
        thermal_resume_linked = None
        ts = self.thermal_safety or {}
        if (ts.get("active") and ts.get("state") == "profile_temporarily_suspended"):
            pid = ts.get("profile_id")
            if self._profile_available(pid):
                thermal_resume_candidate = str(pid)
                thermal_resume_linked = ts.get("linked_power_profile")
        self._clear_thermal_safety("suspend_prepare")
        if self.battery is not None:
            try:
                bprep = self.battery.prepare_suspend()
                self._log("battery_prepare_suspend", result=bprep)
            except Exception as exc:
                bprep = {"ok": False, "error": repr(exc)}
            if not bprep.get("ok"):
                return {"ok": False, "error": "battery_suspend_prepare_failed", "battery": bprep}
        try:
            out = self._suspend_prepare_inner(
                thermal_resume_candidate=thermal_resume_candidate,
                thermal_resume_linked=thermal_resume_linked)
        except Exception:
            if self.battery is not None:
                try: self.battery.cancel_suspend_restore()
                except Exception: pass
            raise
        if not isinstance(out, dict):
            return out
        if not out.get("ok") and self.battery is not None:
            try:
                bres = self.battery.cancel_suspend_restore()
                self._log("battery_cancel_suspend_restore", context="prepare_failed", result=bres)
                out["battery_cancel_restore"] = bres
            except Exception as exc:
                self._log("battery_cancel_suspend_restore_exception", error=repr(exc))
        return out

    def _suspend_prepare_inner(self, thermal_resume_candidate: str | None = None,
                               thermal_resume_linked: str | None = None) -> dict:
        """Early regular pre-suspend coordination (invoked by oneshot sleep
        hook, no permanent extra process). Restores active custom control,
        requires full session/lease/module-ref release and sets the kernel's
        temporary activation lock. Never guarantees suspend by itself: the
        kernel PM notifier remains the independent safety layer."""
        if self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery",
                    "allowed_commands": ["status", "recover", "fault-release", "stop"]}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("suspend_prepare_status_error", error=repr(exc))
            return {"ok": False, "error": "backend_error_prepare_status"}
        if self._fault_state(st):
            self.fault_mode = True
            return {"ok": False, "error": "fault_safe_requires_review_no_suspend_prepare",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        if self._split_anomaly_blocked(st):
            # Conservative further-cycle handling: no own control/ref exists;
            # set only the read-only temporary activation lock, no EC writes.
            if _is_true(st, "resume_pending"):
                return {"ok": False, "error": "resume_verification_pending_no_suspend_prepare",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
            if _is_true(st, "power_transition_prepared"):
                if (self._userspace_prepared_only(st) and
                        _is_true(st, "pm_pre_suspend_clean_idle") and
                        not _is_true(st, "module_ref_held") and
                        not _is_true(st, "release_ref_pending") and
                        not _is_true(st, "session_active") and
                        not _is_true(st, "lease_armed") and
                        not _is_true(st, "watchdog_claimed")):
                    return {"ok": True, "suspend_prepare": True, "skipped": "already_prepared_clean",
                            "activation_blocked": True, "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                            "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                            "pm_pre_suspend_clean_idle": True, "module_ref_held": False,
                            "pm_phase": st.get("pm_phase"),
                            "saved_profile_preserved": True, "auto_applied": False}
                return {"ok": False, "error": "prepared_state_not_clean_or_not_userspace_phase",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                        "pm_phase": st.get("pm_phase")}
            if (_is_true(st, "session_active") or _is_true(st, "lease_armed") or
                    _is_true(st, "module_ref_held") or _is_true(st, "release_ref_pending") or
                    _is_true(st, "watchdog_claimed") or _is_true(st, "fault_requires_review")):
                return {"ok": False, "error": "split_anomaly_state_has_unexpected_session_or_ref",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
            self._remember_active_profile()
            try:
                self.backend.write_control("power_transition_prepare")
                st2 = self.kernel_status()
            except BackendError as exc:
                self._log("suspend_prepare_control_error_anomaly", error=repr(exc))
                return {"ok": False, "error": "control_write_failed"}
            clean_ok = (self._split_anomaly_blocked(st2) and
                        self._userspace_prepared_only(st2) and
                        _is_true(st2, "pm_pre_suspend_clean_idle") and
                        not _is_true(st2, "module_ref_held") and
                        not _is_true(st2, "release_ref_pending") and
                        not _is_true(st2, "session_active") and
                        not _is_true(st2, "lease_armed") and
                        not _is_true(st2, "watchdog_claimed") and
                        not _is_true(st2, "fault_requires_review"))
            if not clean_ok:
                self._log("suspend_prepare_anomaly_state_not_clean", state=st2.get("state"),
                          last_code=st2.get("last_code"))
                return {"ok": False, "error": "suspend_prepare_not_clean_idle", "kernel": st2}
            self._clear_session()
            self._write_runtime(SPLIT_ANOMALY_RUNTIME_STATE,
                                st2.get("retained_profile") or None,
                                st2.get("state"), "suspend_prepare_anomaly_state_clean_no_writes")
            self._log("suspend_prepare_ready_anomaly_state_readonly",
                      kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                      retained_profile=st2.get("retained_profile"),
                      pm_pre_suspend_clean_idle=True, module_ref_held=False,
                      saved_profile_preserved=True, auto_applied=False)
            return {"ok": True, "suspend_prepare": True,
                    "activation_blocked": True,
                    "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                    "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                    "power_transition_prepared": True,
                    "pm_phase": st2.get("pm_phase"),
                    "pm_pre_suspend_clean_idle": True,
                    "module_ref_held": False, "session_active": False,
                    "lease_armed": False, "hardware_auto_verified": False,
                    "active_profile_cleared": True,
                    "saved_profile_preserved": True, "auto_applied": False}
        if self._idle_boost_active(st):
            try:
                st, boost_ok = self._clear_idle_boost_for_automatic("suspend_prepare", st)
            except BackendError as exc:
                self._log("suspend_prepare_idle_boost_backend_error", error=repr(exc))
                return {"ok": False, "error": "control_write_failed"}
            if not boost_ok:
                return {"ok": False, "error": "suspend_prepare_idle_boost_clear_failed",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        if self._power_or_resume_pending(st):
            if (self._userspace_prepared_only(st) and
                    _is_true(st, "pm_pre_suspend_clean_idle") and
                    not _is_true(st, "module_ref_held") and
                    not _is_true(st, "release_ref_pending") and
                    not _is_true(st, "session_active") and
                    not _is_true(st, "lease_armed") and
                    not _is_true(st, "watchdog_claimed") and
                    not _is_true(st, "fault_requires_review")):
                return {"ok": True, "suspend_prepare": True, "skipped": "already_prepared_clean",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                        "pm_phase": st.get("pm_phase"),
                        "pm_pre_suspend_clean_idle": True, "module_ref_held": False,
                        "saved_profile_preserved": True, "auto_applied": False}
            return {"ok": False, "error": "power_transition_or_resume_pending_not_clean",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        # Early regular restoration before suspend if own/kernel custom is active.
        restored_candidate = None
        restored_candidate_linked = None
        if (self.current_session() or st.get("state") == "controlled_active" or
                _is_true(st, "session_active")):
            if self.current_session() and self._profile_available(self.active_profile):
                restored_candidate = self.active_profile
            elif (st.get("state") == "controlled_active" and
                  self._profile_available(st.get("active_profile"))):
                restored_candidate = str(st.get("active_profile"))
            restored_candidate_linked = self._resolve_linked_power_profile(restored_candidate)
            self._remember_active_profile()
            r = self.restore("suspend_prepare")
            if not isinstance(r, dict) or not r.get("ok"):
                self._log("suspend_prepare_restore_failed", reason="suspend_prepare",
                          result=r)
                return {"ok": False, "error": "suspend_prepare_restore_failed",
                        "restore": r, "saved_profile_preserved": True}
            try:
                st = self.kernel_status()
            except BackendError as exc:
                self._log("suspend_prepare_status_error_after_restore", error=repr(exc))
                return {"ok": False, "error": "backend_error_prepare_status"}
        if (restored_candidate is None and thermal_resume_candidate
                and self._profile_available(thermal_resume_candidate)):
            # The profile was in the temporary thermal hold (already restored
            # to clean firmware automatic). Keep it as the resume candidate;
            # resume_reapply waits for fresh thermal readiness before apply.
            restored_candidate = thermal_resume_candidate
            restored_candidate_linked = (thermal_resume_linked or
                                         restored_candidate_linked or
                                         self._resolve_linked_power_profile(restored_candidate))
            self._log("suspend_prepare_thermal_paused_candidate_preserved",
                      profile_id=restored_candidate,
                      linked_power_profile=restored_candidate_linked)
        if self._fault_state(st):
            self.fault_mode = True
            return {"ok": False, "error": "fault_safe_requires_review_no_suspend_prepare",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        if self._split_anomaly_blocked(st):
            return {"ok": False, "error": "split_anomaly_after_restore_requires_review",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        # Release any pending reference via the regular verified reconcile path.
        if _is_true(st, "module_ref_held"):
            if (st.get("state") == "recovered_automatic" and
                    _is_true(st, "hardware_auto_verified") and
                    not self._power_or_resume_pending(st) and
                    not _is_true(st, "fault_requires_review")):
                try:
                    self.backend.write_control("reconcile")
                    st = self.kernel_status()
                except BackendError as exc:
                    self._log("suspend_prepare_reconcile_error", error=repr(exc))
                    return {"ok": False, "error": "control_write_failed"}
            if _is_true(st, "module_ref_held"):
                return {"ok": False, "error": "module_reference_not_released",
                        "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        # Read-only fresh automatic verification if not yet verified.
        if (st.get("state") in ("loaded_automatic", "recovered_automatic") and
                not self._power_or_resume_pending(st) and
                not _is_true(st, "module_ref_held") and
                not _is_true(st, "hardware_auto_verified") and
                not self._fault_state(st)):
            try:
                self.backend.write_control("verify_automatic")
                st = self.kernel_status()
            except BackendError as exc:
                self._log("suspend_prepare_verify_error", error=repr(exc))
                return {"ok": False, "error": "control_write_failed"}
        if not self._auto_idle(st):
            self._log("suspend_prepare_refused_not_clean_automatic",
                      kernel_state=st.get("state"), last_code=st.get("last_code"),
                      hardware_auto_verified=st.get("hardware_auto_verified"),
                      module_ref_held=st.get("module_ref_held"))
            return {"ok": False, "error": "suspend_prepare_requires_verified_clean_automatic",
                    "kernel": st, "saved_profile_preserved": True}
        # Fresh path: clear any stale early intent/pending retry, then set
        # temporary kernel activation lock with verified clean idle state; no
        # custom control, session, lease or module reference remains.
        self._clear_early_suspend_reapply_intent()
        self._clear_resume_reapply_pending("suspend_prepare")
        try:
            self.backend.write_control("power_transition_prepare")
            st2 = self.kernel_status()
        except BackendError as exc:
            self._log("suspend_prepare_control_error", error=repr(exc))
            return {"ok": False, "error": "control_write_failed"}
        clean_ok = (self._userspace_prepared_only(st2) and
                    _is_true(st2, "pm_pre_suspend_clean_idle") and
                    not _is_true(st2, "hardware_auto_verified") and
                    not _is_true(st2, "module_ref_held") and
                    not _is_true(st2, "release_ref_pending") and
                    not _is_true(st2, "session_active") and
                    not _is_true(st2, "lease_armed") and
                    not _is_true(st2, "watchdog_claimed") and
                    not _is_true(st2, "fault_requires_review") and
                    st2.get("state") != "fault_safe")
        if not clean_ok:
            self._log("suspend_prepare_lock_not_verified",
                      kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                      power_transition_prepared=st2.get("power_transition_prepared"),
                      pm_pre_suspend_clean_idle=st2.get("pm_pre_suspend_clean_idle"),
                      module_ref_held=st2.get("module_ref_held"))
            return {"ok": False, "error": "suspend_prepare_lock_not_verified", "kernel": st2}
        self._clear_session()
        if restored_candidate:
            try:
                expected_gen = int(st2.get("pm_transition_generation", "0") or 0) + 1
            except Exception:
                expected_gen = None
            if expected_gen is not None:
                self.early_suspend_reapply_candidate = restored_candidate
                self.early_suspend_reapply_expected_generation = expected_gen
                self.early_suspend_reapply_linked_power_profile = restored_candidate_linked
                self._log("early_suspend_reapply_intent_armed",
                          profile_id=restored_candidate,
                          expected_generation=expected_gen,
                          source="early_userspace_suspend_prepare",
                          linked_power_profile=restored_candidate_linked)
        self._write_runtime("automatic", st2.get("retained_profile") or None,
                            st2.get("state"), "suspend_prepare_clean_release_verified")
        self._log("suspend_prepare_ready_clean_release",
                  kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                  retained_profile=st2.get("retained_profile"),
                  power_transition_prepared=True,
                  pm_pre_suspend_clean_idle=True, module_ref_held=False,
                  session_active=False, lease_armed=False,
                  hardware_auto_verified=False, active_profile_cleared=True,
                  saved_profile_preserved=True, auto_reapply=False,
                  resumed_candidate_armed=bool(self.early_suspend_reapply_candidate))
        return {"ok": True, "suspend_prepare": True,
                "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                "power_transition_prepared": True,
                "pm_phase": st2.get("pm_phase"),
                "pm_pre_suspend_clean_idle": True,
                "module_ref_held": False, "release_ref_pending": False,
                "session_active": False, "lease_armed": False,
                "watchdog_claimed": False, "hardware_auto_verified": False,
                "active_profile_cleared": True,
                "saved_profile_preserved": True, "auto_applied": False,
                "resume_reapply": False}

    def suspend_cancel(self) -> dict:
        """Minimal safe cancellation for an early userspace-prepared suspend
        that did not enter kernel PM. Only valid in userspace_prepared phase;
        refuses while kernel PM/resume verification is active, refuses to
        clear faults, requires a fresh full read-only hardware snapshot and
        never writes EC/registers or automatically reapplies a profile."""
        if self.fault_mode:
            self._clear_resume_intents_on_fault_or_recovery("suspend_cancel_fault_mode")
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery",
                    "cancelled": False,
                    "allowed_commands": ["status", "recover", "fault-release", "stop"]}
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("suspend_cancel_status_error", error=repr(exc))
            return {"ok": False, "error": "backend_error_cancel_status"}
        if self._fault_state(st):
            self.fault_mode = True
            self._clear_resume_intents_on_fault_or_recovery("suspend_cancel_fault_state")
            return {"ok": False, "error": "fault_safe_requires_review_no_cancel",
                    "cancelled": False,
                    "kernel_state": st.get("state"), "last_code": st.get("last_code")}
        if not _is_true(st, "power_transition_prepared"):
            # After a completed kernel PM resume the sleep-hook ExecStop calls
            # suspend_cancel and sees no prepared transition. Do not clear a
            # pending bounded auto-reapply retry here; only real userspace
            # cancellation (normal_ok/anomaly_ok below) clears pending state.
            return {"ok": True, "skipped": "no_prepared_transition",
                    "cancelled": False, "power_transition_prepared": False,
                    "pm_phase": st.get("pm_phase", "none"),
                    "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                    "auto_applied": False, "saved_profile_preserved": True}
        if not self._userspace_prepared_only(st):
            self._log("suspend_cancel_refused_not_userspace_prepared",
                      kernel_state=st.get("state"), last_code=st.get("last_code"),
                      pm_phase=st.get("pm_phase"),
                      power_transition_prepared=st.get("power_transition_prepared"),
                      resume_pending=st.get("resume_pending"))
            return {"ok": False, "cancelled": False,
                    "error": "suspend_cancel_refused_kernel_pm_active_or_not_userspace_prepared",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                    "pm_phase": st.get("pm_phase"),
                    "auto_applied": False, "saved_profile_preserved": True}
        if (_is_true(st, "session_active") or _is_true(st, "lease_armed") or
                _is_true(st, "module_ref_held") or _is_true(st, "release_ref_pending") or
                _is_true(st, "watchdog_claimed")):
            return {"ok": False, "cancelled": False,
                    "error": "suspend_cancel_refused_session_or_ref",
                    "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                    "pm_phase": st.get("pm_phase")}
        try:
            self.backend.write_control("power_transition_cancel")
            st2 = self.kernel_status()
        except BackendError as exc:
            self._log("suspend_cancel_control_error", error=repr(exc))
            return {"ok": False, "cancelled": False, "error": "control_write_failed"}
        refs_after = (_is_true(st2, "session_active") or _is_true(st2, "lease_armed") or
                      _is_true(st2, "module_ref_held") or _is_true(st2, "release_ref_pending") or
                      _is_true(st2, "watchdog_claimed"))
        if self._fault_state(st2):
            self.fault_mode = True
            self._clear_resume_intents_on_fault_or_recovery("suspend_cancel_fault_after_cancel")
            self._clear_session()
            self._write_runtime("fault_safe", st2.get("retained_profile") or None,
                                st2.get("state"), "suspend_cancel_fault")
            self._log("suspend_cancel_failed_fault_safe", state=st2.get("state"),
                      last_code=st2.get("last_code"), fault_reason=st2.get("fault_reason"))
            return {"ok": False, "error": "suspend_cancel_fault_safe_requires_review",
                    "cancelled": False, "fault_requires_review": True,
                    "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                    "pm_phase": st2.get("pm_phase"), "auto_applied": False,
                    "saved_profile_preserved": True}
        cleared = (not _is_true(st2, "power_transition_prepared") and
                   st2.get("pm_phase") == "none" and not refs_after)
        normal_ok = (cleared and
                     st2.get("state") in ("loaded_automatic", "recovered_automatic") and
                     _is_true(st2, "hardware_auto_verified") and
                     not _is_true(st2, "fault_requires_review"))
        anomaly_ok = (cleared and
                      st2.get("state") == SPLIT_ANOMALY_STATE and
                      not _is_true(st2, "hardware_auto_verified") and
                      not _is_true(st2, "fault_requires_review") and
                      not _is_true(st2, "pm_kernel_transition_started"))
        if normal_ok:
            self.activation_blocked_mode = False
            self.activation_blocked_reason = None
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("suspend_cancel_verified")
            self._clear_session()
            self._write_runtime("automatic", st2.get("retained_profile") or None,
                                st2.get("state"), "suspend_cancel_verified_automatic")
            self._log("suspend_cancel_verified_automatic",
                      kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                      retained_profile=st2.get("retained_profile"),
                      hardware_auto_verified=True, auto_applied=False,
                      saved_profile_preserved=True)
            out = {"ok": True, "cancelled": True,
                   "cancellation_result": "verified_automatic",
                   "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                   "pm_phase": st2.get("pm_phase"),
                   "hardware_auto_verified": True,
                   "activation_blocked": False, "auto_applied": False,
                   "saved_profile_preserved": True}
            if self.battery is not None:
                try:
                    bres = self.battery.cancel_suspend_restore()
                    self._log("battery_cancel_suspend_restore", context="verified_automatic", result=bres)
                    out["battery"] = bres
                    if not isinstance(bres, dict) or not bres.get("ok"):
                        out["ok"] = False; out["error"] = "battery_cancel_suspend_restore_failed"
                except Exception as exc:
                    self._log("battery_cancel_suspend_restore_exception", error=repr(exc))
                    out["ok"] = False; out["error"] = "battery_cancel_suspend_restore_exception"
            return out
        if anomaly_ok:
            self.activation_blocked_mode = True
            self.activation_blocked_reason = SPLIT_ANOMALY_REASON
            self._clear_early_suspend_reapply_intent()
            self._clear_resume_reapply_pending("suspend_cancel_anomaly")
            self._clear_session()
            self._write_runtime(SPLIT_ANOMALY_RUNTIME_STATE,
                                st2.get("retained_profile") or None,
                                st2.get("state"), "suspend_cancel_anomaly_still_blocked")
            self._log("suspend_cancel_anomaly_state_activation_still_blocked",
                      kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                      retained_profile=st2.get("retained_profile"),
                      hardware_auto_verified=False, auto_applied=False,
                      saved_profile_preserved=True)
            out = {"ok": True, "cancelled": True,
                   "cancellation_result": "anomaly_state_activation_still_blocked",
                   "activation_blocked": True,
                   "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                   "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                   "pm_phase": st2.get("pm_phase"),
                   "hardware_auto_verified": False, "auto_applied": False,
                   "saved_profile_preserved": True}
            if self.battery is not None:
                try:
                    bres = self.battery.cancel_suspend_restore()
                    self._log("battery_cancel_suspend_restore", context="anomaly_still_blocked", result=bres)
                    out["battery"] = bres
                except Exception as exc:
                    self._log("battery_cancel_suspend_restore_exception", error=repr(exc))
            return out
        if st2.get("pm_phase") == "kernel_pm_active" or _is_true(st2, "resume_pending"):
            self._log("suspend_cancel_refused_kernel_pm_became_active",
                      kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                      pm_phase=st2.get("pm_phase"))
            return {"ok": False, "cancelled": False,
                    "error": "suspend_cancel_refused_kernel_pm_active_or_not_userspace_prepared",
                    "kernel_state": st2.get("state"), "last_code": st2.get("last_code"),
                    "pm_phase": st2.get("pm_phase"), "auto_applied": False,
                    "saved_profile_preserved": True}
        self._log("suspend_cancel_result_not_verified",
                  kernel_state=st2.get("state"), last_code=st2.get("last_code"),
                  pm_phase=st2.get("pm_phase"),
                  power_transition_prepared=st2.get("power_transition_prepared"))
        return {"ok": False, "error": "suspend_cancel_result_not_verified",
                "cancelled": False, "kernel_state": st2.get("state"),
                "last_code": st2.get("last_code"), "pm_phase": st2.get("pm_phase"),
                "auto_applied": False, "saved_profile_preserved": True}

    def resume_observe(self) -> dict:
        """Strictly read-only resume observation: no control commands, no
        verify command needed (kernel PM completion already performed fresh
        hardware verification), no custom activation/auto-reapply."""
        try:
            st = self.kernel_status()
        except BackendError as exc:
            self._log("resume_observe_status_error", error=repr(exc))
            return {"ok": False, "error": "backend_error_status"}
        if self._split_anomaly_blocked(st):
            self._activation_blocked_error(st, "resume_observe", write_runtime=True)
            self._log("resume_observe_split_anomaly_activation_blocked_readonly",
                      kernel_state=st.get("state"), last_code=st.get("last_code"),
                      retained_profile=st.get("retained_profile"),
                      hardware_auto_verified=st.get("hardware_auto_verified"),
                      auto_applied=False, saved_profile_preserved=True)
            return {"ok": True, "observe_only": True, "activation_blocked": True,
                    "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                    "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                    "retained_profile": st.get("retained_profile"),
                    "hardware_auto_verified": st.get("hardware_auto_verified"),
                    "auto_applied": False, "saved_profile_preserved": True}
        if self._fault_state(st):
            self._remember_active_profile()
            self._clear_resume_intents_on_fault_or_recovery("resume_observe_fault")
            self._clear_session()
            self.fault_mode = True
            self._write_runtime("fault_safe", st.get("retained_profile") or None,
                                st.get("state"), "resume_observe_fault")
            return {"ok": True, "observe_only": True, "fault_safe": True,
                    "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                    "auto_applied": False, "saved_profile_preserved": True}
        self._log("resume_observe_readonly", kernel_state=st.get("state"),
                  last_code=st.get("last_code"),
                  hardware_auto_verified=st.get("hardware_auto_verified"),
                  retained_profile=st.get("retained_profile"),
                  auto_applied=False)
        return {"ok": True, "observe_only": True, "activation_blocked": False,
                "kernel_state": st.get("state"), "last_code": st.get("last_code"),
                "hardware_auto_verified": st.get("hardware_auto_verified"),
                "retained_profile": st.get("retained_profile"),
                "auto_applied": False, "saved_profile_preserved": True}

    def handle_command(self, req: dict) -> dict:
        if not isinstance(req, dict):
            return {"ok": False, "error": "request_not_object"}
        cmd = req.get("cmd")
        if cmd == "status":
            try:
                return self.status()
            except BackendError as exc:
                return {"ok": False, "error": f"backend_error:{exc}"}
        if cmd in ("apply", "restore", "restore-for-maintenance") and self.fault_mode:
            return {"ok": False, "error": "fault_mode_requires_explicit_recovery",
                    "allowed_commands": ["status", "recover", "fault-release", "stop"]}
        if cmd in ("apply", "restore", "restore-for-maintenance") and self.activation_blocked_mode:
            return {"ok": False,
                    "error": "split_anomaly_activation_blocked_requires_regular_reboot",
                    "activation_blocked": True,
                    "activation_blocked_reason": SPLIT_ANOMALY_REASON,
                    "allowed_commands": ["status", "stop", "suspend-prepare", "resume-observe"],
                    "saved_profile_preserved": True, "auto_applied": False}
        if cmd == "apply":
            linked_raw = req.get("linked_power_profile")
            if linked_raw is not None and not is_valid_power_profile(linked_raw):
                return {"ok": False, "error": "invalid_linked_power_profile"}
            self._clear_thermal_safety("explicit_user_apply")
            self.thermal_recovery_attempts = 0
            try:
                pid = str(req.get("profile", ""))
                if pid.startswith("custom_lcc_") and isinstance(req.get("custom_table_hex"), str):
                    self.store.register_custom_profile(pid, req["custom_table_hex"])
                return self.apply(pid, linked_power_profile=linked_raw)
            except Exception as exc:
                self._log("apply_exception", error=repr(exc))
                try:
                    r = self.restore("apply_exception")
                except Exception:
                    r = {"ok": False, "error": "restore_exception"}
                return {"ok": False, "error": "apply_exception", "restore": r}
        if cmd in ("restore", "restore-for-maintenance"):
            explicit = cmd == "restore"
            reason = "explicit_user_firmware_automatic" if explicit else "package_maintenance"
            self._clear_thermal_safety(reason)
            self.thermal_recovery_attempts = 0
            try:
                if explicit:
                    try:
                        self.store.clear_boot_restore_target()
                    except Exception as exc:
                        self._log("boot_restore_target_clear_failed", error=repr(exc))
                    self._mark_user_restore_override()
                res = self.restore("cli_restore" if explicit else reason)
                if (not self.fault_mode and not self.activation_blocked_mode and
                        res.get("error") not in (
                            "power_transition_or_resume_pending_no_restore",
                            "status_read_failed", "control_write_failed",
                            "fault_requires_review")):
                    # Explicit Firmware Automatic restore aligns Ubuntu with
                    # the Balanced default; failure never undoes the restore.
                    pp = self._apply_power_profile(
                        DEFAULT_POWER_PROFILE, "explicit_user_restore" if explicit else reason)
                    res["power_profile"] = pp
                    if not pp.get("ok"):
                        res.setdefault("warnings", []).append("power_profile_switch_failed")
                return res
            except BackendError as exc:
                return {"ok": False, "error": f"backend_error:{exc}"}
        if cmd == "suspend-prepare":
            return self.suspend_prepare()
        if cmd == "resume-observe":
            return self.resume_observe()
        if cmd == "suspend-cancel":
            return self.suspend_cancel()
        if cmd in ("resume-reapply-enable", "resume-reapply-disable"):
            enabled = cmd == "resume-reapply-enable"
            try:
                saved = self.store.save_resume_reapply_setting(enabled)
            except Exception as exc:
                self._log("resume_reapply_setting_save_failed", enabled=enabled, error=repr(exc))
                return {"ok": False, "error": "resume_reapply_setting_save_failed"}
            self._clear_resume_reapply_pending("resume_reapply_setting_changed")
            self._log("resume_reapply_setting_changed", enabled=enabled)
            return {"ok": True, "setting": saved,
                    "stored_enabled": enabled,
                    "effective_enabled": bool(enabled and AUTO_REAPPLY_EFFECTIVE_ENABLED and
                                              not self.fault_mode),
                    "resume_reapply_default": "disabled"}
        if cmd in ("boot-restore-enable", "boot-restore-disable"):
            enabled = cmd == "boot-restore-enable"
            try:
                saved = self.store.save_boot_restore_enabled(enabled)
            except Exception as exc:
                self._log("boot_restore_setting_save_failed", enabled=enabled, error=repr(exc))
                return {"ok": False, "error": "boot_restore_setting_save_failed"}
            self._log("boot_restore_setting_changed", enabled=enabled)
            return {"ok": True, "setting": saved, "stored_enabled": enabled}
        if cmd == "recover":
            return self._explicit_recovery("fault_recovery confirm", str(req.get("confirm", "")), "fault_recovery")
        if cmd == "fault-release":
            return self._explicit_recovery("fault_release", str(req.get("confirm", "")), "fault_release_verified_automatic")
        if cmd == "battery-status":
            return {"ok": True, "battery": self._battery_status()}
        if cmd == "battery-set-profile":
            return self.battery_set_profile(str(req.get("profile", "")))
        if cmd == "battery-restore-default":
            return self.battery_restore_default()
        if cmd == "battery-persistence":
            return self.battery_update_persistence(req)
        if cmd == "battery-recover-default":
            return self.battery_recover_default(str(req.get("confirm", "")))
        if cmd == "fan-boost-set":
            if type(req.get("enabled")) is not bool:
                return {"ok": False, "error": "invalid_request"}
            self._clear_thermal_safety("explicit_fan_boost_action")
            return self.fan_boost_set(bool(req["enabled"]))
        if cmd == "stop":
            self.stop_requested = True
            return {"ok": True, "stopping": True}
        return {"ok": False, "error": "unknown_command"}

def _admin_gid():
    for name in ADMIN_GROUPS:
        try:
            return grp.getgrnam(name).gr_gid
        except KeyError:
            continue
    return None


def _rgb_peer_uid(conn):
    try:
        raw = conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
        _pid, uid, _gid = struct.unpack("3i", raw)
        return int(uid)
    except Exception:
        return None


def _rgb_peer_allowed(uid):
    if uid is None:
        return False
    if uid == 0:
        return True
    # Unprivileged local unit tests may exercise the bridge in-process.
    if os.geteuid() != 0:
        return uid == os.geteuid()
    try:
        pw = pwd.getpwuid(uid)
        gids = set(os.getgrouplist(pw.pw_name, pw.pw_gid))
    except Exception:
        return False
    for name in ADMIN_GROUPS:
        try:
            if grp.getgrnam(name).gr_gid in gids:
                return True
        except KeyError:
            continue
    return False


def _kill_rgb_child(proc):
    pid = getattr(proc, "pid", None)
    if pid:
        try:
            os.killpg(pid, signal.SIGKILL)
            return
        except Exception:
            pass
    try:
        proc.kill()
    except Exception:
        pass
    try:
        proc.wait(timeout=1.0)
    except Exception:
        pass


class RgbAwakeHandle:
    """Keep the ITE RGB HID interface open so the controller stays awake.

    Holding the RGB interface open can help keep the device responsive.
    This handle sends no HID reports. Resolve the USB RGB
    interface through sysfs because hidraw numbers can change or be recycled.
    """

    def __init__(self, sysfs_root="/sys/class/hidraw", dev_root="/dev", *, log=None):
        self.sysfs_root = Path(sysfs_root)
        self.dev_root = Path(dev_root)
        self._log_callback = log
        self.fd = None
        self.path = None

    def _log(self, event: str, **fields) -> None:
        if self._log_callback is None:
            return
        try:
            self._log_callback(event, **fields)
        except Exception:
            pass

    def _find_device(self):
        try:
            names = sorted(os.listdir(self.sysfs_root))
        except OSError:
            return None
        match = None
        for name in names:
            if not (name.startswith("hidraw") and name[6:].isdigit()):
                continue
            base = self.sysfs_root / name
            try:
                hid = (base / "device").resolve(strict=True)
                uevent = (hid / "uevent").read_text(errors="replace")
                if "HID_ID=0003:0000048D:0000600B" not in uevent.splitlines():
                    continue
                if (hid.parent / "bInterfaceNumber").read_text().strip() != "01":
                    continue
                major, minor = (base / "dev").read_text().strip().split(":")
                rdev = os.makedev(int(major), int(minor))
            except (OSError, ValueError, OverflowError):
                continue
            if match is not None:
                return None
            match = self.dev_root / name, rdev
        return match

    def ensure(self) -> None:
        info = self._find_device()
        if info is None:
            self.close()
            return
        path, rdev = info
        try:
            node = path.lstat()
        except OSError:
            self.close()
            return
        if not stat.S_ISCHR(node.st_mode) or node.st_rdev != rdev:
            self.close()
            return
        if self.fd is not None:
            try:
                if self.path == path and os.path.samestat(os.fstat(self.fd), node):
                    return
            except OSError:
                pass
            self.close()
        try:
            fd = os.open(str(path), os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        except OSError:
            return
        try:
            st = os.fstat(fd)
            if not os.path.samestat(node, st):
                os.close(fd)
                return
        except OSError:
            try:
                os.close(fd)
            except OSError:
                pass
            return
        self.fd = fd
        self.path = path
        self._log("rgb_hid_interface_held_open", device=str(path))

    def close(self) -> None:
        fd, path = self.fd, self.path
        self.fd = None
        self.path = None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass
            if path is not None:
                self._log("rgb_hid_interface_released", device=str(path))


class RgbInactivityBridge:
    """Narrow privileged bridge for the user-session inactivity timeout.

    Reuses the already running root fan-lifecycle service and the existing
    root RGB helper/restore script. It accepts only the two exact allowlisted
    commands (no user-supplied effect/colour/HID parameters) from the local
    administrator group. The existing helper performs all DMI/component/
    experimental-authorization checks. Operations run as short-lived child
    processes polled asynchronously so fan heartbeats/tick are never blocked.
    """

    ACTIONS = {
        "rgb-inactivity-off": "--rgb-inactivity-off",
        "rgb-inactivity-restore": "--rgb-inactivity-restore",
    }
    KEEPALIVE_INTERVAL_S = 45.0
    KEEPALIVE_ACTION = "rgb-keepalive"
    AUTO_RESTORE_ACTION = "rgb-auto-restore"

    def __init__(self, socket_path, setup_script=DEFAULT_RGB_SETUP_SCRIPT, *,
                 clock=time.monotonic, popen=None, log=None):
        self.socket_path = Path(socket_path)
        self.setup_script = Path(setup_script)
        self.clock = clock
        self._popen = popen or subprocess.Popen
        self._log_callback = log
        self.sock = None
        self.pending = None
        self.next_keepalive = self.clock() + self.KEEPALIVE_INTERVAL_S
        self.inactivity_off = False
        self.last_keepalive_outcome = None
        self.last_auto_restore_outcome = None
        self._bind()

    def _log(self, event: str, **fields) -> None:
        if self._log_callback is None:
            return
        try:
            self._log_callback(event, **fields)
        except Exception:
            pass

    def _bind(self):
        parent = self.socket_path.parent
        parent.mkdir(parents=True, exist_ok=True, mode=0o711)
        if os.geteuid() == 0 and str(parent) == "/run/xmg-fan-lifecycle":
            os.chmod(parent, 0o711)
        if self.socket_path.exists() or self.socket_path.is_symlink():
            st = os.lstat(self.socket_path)
            if not stat.S_ISSOCK(st.st_mode):
                raise OSError("unsafe rgb inactivity socket path")
            os.unlink(self.socket_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(self.socket_path))
        srv.listen(4)
        srv.settimeout(0.2)
        if os.geteuid() == 0:
            gid = _admin_gid()
            if gid is None:
                os.chmod(self.socket_path, 0o600)
            else:
                os.chown(self.socket_path, 0, gid)
                os.chmod(self.socket_path, 0o660)
        else:
            os.chmod(self.socket_path, 0o600)
        self.sock = srv

    @staticmethod
    def _send(conn, obj):
        try:
            conn.sendall((json.dumps(obj, sort_keys=True) + "\n").encode())
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _read_request(self, conn):
        conn.settimeout(2.0)
        chunks = []
        while sum(len(x) for x in chunks) < 4096:
            b = conn.recv(2048)
            if not b:
                break
            chunks.append(b)
            if b"\n" in b:
                break
        data = b"".join(chunks)
        return json.loads(data.decode()) if data else {}

    def _start_action(self, action, option, conn, timeout_s):
        if not self.setup_script.is_file() or self.setup_script.is_symlink():
            raise OSError("rgb_setup_unavailable")
        proc = self._popen(
            ["/usr/bin/python3", "-I", str(self.setup_script), option],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, start_new_session=True,
            env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
        )
        self.pending = {"proc": proc, "conn": conn,
                        "deadline": self.clock() + timeout_s, "action": action}

    def handle_client(self, conn):
        try:
            if not _rgb_peer_allowed(_rgb_peer_uid(conn)):
                self._send(conn, {"ok": False, "error": "unauthorized"})
                return
            req = self._read_request(conn)
            if not isinstance(req, dict) or set(req.keys()) != {"cmd"}:
                self._send(conn, {"ok": False, "error": "invalid_request"})
                return
            action = req.get("cmd")
            if action not in self.ACTIONS:
                self._send(conn, {"ok": False, "error": "unknown_command"})
                return
            if self.pending is not None and self.pending["action"] in (
                    self.KEEPALIVE_ACTION, self.AUTO_RESTORE_ACTION):
                # Explicit user actions take priority over the internal
                # read-only probe or its automatic recovery write.
                proc = self.pending["proc"]
                _kill_rgb_child(proc)
                self.pending = None
            if self.pending is not None:
                self._send(conn, {"ok": False, "error": "busy"})
                return
            if not self.setup_script.is_file() or self.setup_script.is_symlink():
                self._send(conn, {"ok": False, "error": "rgb_setup_unavailable"})
                return
            self._start_action(action, self.ACTIONS[action], conn, 25.0)
            if action == "rgb-inactivity-off":
                self.inactivity_off = True
                self._log("rgb_inactivity_command_started", action=action)
        except Exception:
            self._send(conn, {"ok": False, "error": "request_error"})

    def poll(self, *, keepalive_available=False):
        pending = self.pending
        if pending is None:
            if (keepalive_available and not self.inactivity_off and
                    self.clock() >= self.next_keepalive):
                self.next_keepalive = self.clock() + self.KEEPALIVE_INTERVAL_S
                try:
                    self._start_action(self.KEEPALIVE_ACTION, "--rgb-keepalive", None, 8.0)
                except OSError as exc:
                    self._record_keepalive({"ok": False, "error": str(exc)})
            return False
        proc = pending["proc"]
        rc = proc.poll()
        if rc is None:
            if self.clock() < pending["deadline"]:
                return False
            _kill_rgb_child(proc)
            resp = {"ok": False, "action": pending["action"], "error": "timeout"}
        else:
            out = ""
            try:
                if proc.stdout is not None:
                    out = proc.stdout.read()
            except Exception:
                pass
            resp = None
            for line in reversed(out.splitlines()):
                if line.strip().startswith("{"):
                    try:
                        obj = json.loads(line.strip())
                        if isinstance(obj, dict):
                            resp = obj
                    except Exception:
                        pass
                    break
            if not isinstance(resp, dict):
                resp = {"ok": False, "action": pending["action"],
                        "error": "invalid_response", "helper_rc": rc}
            elif rc != 0 or resp.get("ok") is not True:
                resp.setdefault("ok", False)
                resp.setdefault("action", pending["action"])
        conn = pending["conn"]
        self.pending = None
        if pending["action"] == self.KEEPALIVE_ACTION:
            self._record_keepalive(resp)
            if (resp.get("ok") is True and resp.get("skipped") is not True
                    and resp.get("brightness") == 0 and not self.inactivity_off):
                # The ITE controller has its own one-shot ~10 minute key-idle
                # brightness-off. Lightweight brightness recovery first; the
                # setup script falls back to a full reinit apply if needed.
                self.next_keepalive = self.clock() + self.KEEPALIVE_INTERVAL_S
                try:
                    self._start_action(self.AUTO_RESTORE_ACTION,
                                       "--rgb-auto-restore", None, 25.0)
                except OSError as exc:
                    self._record_auto_restore({"ok": False, "error": str(exc)})
            return True
        if pending["action"] == self.AUTO_RESTORE_ACTION:
            self._record_auto_restore(resp)
            self.next_keepalive = self.clock() + self.KEEPALIVE_INTERVAL_S
            return True
        if pending["action"] == "rgb-inactivity-restore" and resp.get("ok") is True:
            self.inactivity_off = False
            self.next_keepalive = self.clock() + self.KEEPALIVE_INTERVAL_S
        if pending["action"] == "rgb-inactivity-off" or resp.get("ok") is not True:
            self._log("rgb_inactivity_command_result",
                      action=pending["action"], ok=resp.get("ok") is True,
                      error=resp.get("error"))
        self._send(conn, resp)
        return True

    def _record_keepalive(self, response):
        if response.get("skipped") is True:
            self.last_keepalive_outcome = None
            return
        outcome = (response.get("brightness"), response.get("error"))
        if outcome != self.last_keepalive_outcome:
            self.last_keepalive_outcome = outcome
            self._log("rgb_keepalive_status", brightness=outcome[0], error=outcome[1])

    def _record_auto_restore(self, response):
        outcome = (response.get("ok") is True, response.get("skipped") is True,
                   response.get("method"), response.get("brightness"),
                   response.get("error"))
        if outcome != self.last_auto_restore_outcome:
            self.last_auto_restore_outcome = outcome
            self._log("rgb_idle_light_restore", ok=outcome[0],
                      skipped=outcome[1], method=outcome[2],
                      brightness=outcome[3], error=outcome[4])

    def close(self):
        pending = self.pending
        self.pending = None
        if pending is not None:
            proc = pending["proc"]
            try:
                if proc.poll() is None:
                    _kill_rgb_child(proc)
            except Exception:
                pass
            if pending["conn"] is not None:
                try:
                    pending["conn"].close()
                except OSError:
                    pass
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
            self.sock = None
        try:
            self.socket_path.unlink()
        except OSError:
            pass


class RgbMusicBridge:
    """Narrow privileged proxy for the host-streamed Music effect.

    Runs inside the existing root lifecycle service. It keeps a persistent
    child ``lcc-helper.py --music-session`` which only allows the three Music
    stream commands (never fan/battery/RGB profile writes) and proxies
    validated JSON-line requests from the local administrator group over a
    Unix socket. This lets LCC resume an explicitly applied Music session
    after login without a new pkexec password prompt. Only one request is
    processed at a time in a daemon thread; the fan heartbeat/tick loop of the
    main service thread is never blocked. No client-supplied shell/path/HID
    frames are accepted; params are validated by the existing Music helper.
    """

    ALLOWED_COMMANDS = frozenset({"music-start", "music-row", "music-keepalive", "music-stop"})
    STARTUP_TIMEOUT_S = 25.0
    MAX_REQUEST_BYTES = 65536

    def __init__(self, socket_path, helper_path=DEFAULT_RGB_HELPER_SCRIPT, *,
                 log=None, popen=None):
        self.socket_path = Path(socket_path)
        self.helper_path = Path(helper_path)
        self._popen = popen or subprocess.Popen
        self._log_callback = log
        self.sock = None
        self._child = None
        self._child_lock = threading.Lock()
        self._stop = threading.Event()
        self._thread = None
        self._bind()

    def _log(self, event: str, **fields) -> None:
        if self._log_callback is None:
            return
        try:
            self._log_callback(event, **fields)
        except Exception:
            pass

    def _bind(self):
        parent = self.socket_path.parent
        parent.mkdir(parents=True, exist_ok=True, mode=0o711)
        if os.geteuid() == 0 and str(parent) == "/run/xmg-fan-lifecycle":
            os.chmod(parent, 0o711)
        if self.socket_path.exists() or self.socket_path.is_symlink():
            st = os.lstat(self.socket_path)
            if not stat.S_ISSOCK(st.st_mode):
                raise OSError("unsafe RGB music socket path")
            os.unlink(self.socket_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(self.socket_path))
        srv.listen(8)
        srv.settimeout(0.2)
        if os.geteuid() == 0:
            gid = _admin_gid()
            if gid is None:
                os.chmod(self.socket_path, 0o600)
            else:
                os.chown(self.socket_path, 0, gid)
                os.chmod(self.socket_path, 0o660)
        else:
            os.chmod(self.socket_path, 0o600)
        self.sock = srv

    def start(self):
        if self._thread is not None:
            return
        self._thread = threading.Thread(target=self._serve_loop,
                                        name="rgb-music-bridge", daemon=True)
        self._thread.start()

    def _serve_loop(self):
        while not self._stop.is_set() and self.sock is not None:
            try:
                ready, _, _ = select.select([self.sock], [], [], 0.2)
            except (OSError, ValueError, TypeError):
                break
            if not ready:
                continue
            try:
                conn, _ = self.sock.accept()
            except (socket.timeout, BlockingIOError, OSError):
                continue
            self._handle_client(conn)

    @staticmethod
    def _send(conn, obj):
        try:
            conn.sendall((json.dumps(obj, sort_keys=True) + "\n").encode())
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _read_request(self, conn):
        conn.settimeout(2.0)
        chunks = []
        total = 0
        while total < self.MAX_REQUEST_BYTES:
            b = conn.recv(4096)
            if not b:
                break
            chunks.append(b)
            total += len(b)
            if b"\n" in b:
                break
        if total >= self.MAX_REQUEST_BYTES:
            raise ValueError("request too large")
        data = b"".join(chunks)
        return json.loads(data.decode()) if data else {}

    def _spawn_child(self):
        if not self.helper_path.is_file() or self.helper_path.is_symlink():
            raise OSError("rgb_helper_unavailable")
        child = self._popen(
            ["/usr/bin/python3", "-I", str(self.helper_path), "--music-session"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, bufsize=1, start_new_session=True,
            env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
        )
        self._log("rgb_music_helper_started")
        return child

    def _drop_child(self, *, kill=False):
        child = self._child
        self._child = None
        if child is None:
            return
        try:
            if child.stdin is not None:
                try:
                    child.stdin.close()
                except Exception:
                    pass
            if child.stdout is not None:
                try:
                    child.stdout.close()
                except Exception:
                    pass
            if child.poll() is None:
                if kill:
                    _kill_rgb_child(child)
                else:
                    try:
                        child.wait(timeout=2.0)
                    except Exception:
                        _kill_rgb_child(child)
        except Exception:
            pass

    def _forward(self, command: str, params: dict) -> dict:
        with self._child_lock:
            try:
                if self._child is None or self._child.poll() is not None:
                    self._drop_child(kill=True)
                    self._child = self._spawn_child()
                child = self._child
                line = json.dumps({"command": command, "params": params},
                                  separators=(",", ":")) + "\n"
                child.stdin.write(line)
                child.stdin.flush()
                ready, _, _ = select.select([child.stdout], [], [], self.STARTUP_TIMEOUT_S)
                if not ready:
                    self._drop_child(kill=True)
                    return {"ok": False, "code": "timeout", "detail": "music_helper_timeout"}
                reply = child.stdout.readline()
                if not reply:
                    self._drop_child(kill=False)
                    return {"ok": False, "code": "operation_failed",
                            "detail": "music_helper_exited"}
                obj = json.loads(reply)
                if not isinstance(obj, dict):
                    return {"ok": False, "code": "operation_failed",
                            "detail": "music_helper_invalid_response"}
                return obj
            except Exception as exc:
                self._drop_child(kill=True)
                return {"ok": False, "code": "operation_failed",
                        "detail": type(exc).__name__}

    def _handle_client(self, conn):
        try:
            if not _rgb_peer_allowed(_rgb_peer_uid(conn)):
                self._send(conn, {"ok": False, "code": "authorization_required",
                                  "detail": "RGB music access denied"})
                return
            try:
                req = self._read_request(conn)
            except Exception:
                self._send(conn, {"ok": False, "code": "invalid_request",
                                  "detail": "invalid request"})
                return
            if (not isinstance(req, dict) or set(req.keys()) != {"cmd", "params"}
                    or not isinstance(req.get("params"), dict)):
                self._send(conn, {"ok": False, "code": "invalid_request",
                                  "detail": "cmd and params object required"})
                return
            command = req.get("cmd")
            if command not in self.ALLOWED_COMMANDS:
                self._send(conn, {"ok": False, "code": "unknown_command",
                                  "detail": "music command not allowlisted"})
                return
            response = self._forward(command, req["params"])
            if command in ("music-start", "music-stop"):
                try:
                    result = response.get("result") if isinstance(response, dict) else None
                    self._log("rgb_music_bridge_command", command=command,
                              ok=response.get("ok") is True if isinstance(response, dict) else False,
                              result=str(result)[:160] if isinstance(result, dict) else None)
                except Exception:
                    pass
            self._send(conn, response)
        except Exception:
            self._send(conn, {"ok": False, "code": "operation_failed",
                              "detail": "request_error"})

    def close(self):
        self._stop.set()
        thread = self._thread
        self._thread = None
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=2.0)
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
            self.sock = None
        try:
            self.socket_path.unlink()
        except OSError:
            pass
        with self._child_lock:
            self._drop_child(kill=False)


def _handle_control_client(conn, svc):
    try:
        conn.settimeout(2.0)
        chunks = []
        while sum(len(x) for x in chunks) < 8192:
            b = conn.recv(4096)
            if not b:
                break
            chunks.append(b)
            if b"\n" in b:
                break
        data = b"".join(chunks)
        req = json.loads(data.decode()) if data else {}
        resp = svc.handle_command(req)
        conn.sendall((json.dumps(resp, sort_keys=True) + "\n").encode())
    except socket.timeout:
        svc._log("client_socket_timeout")
    except Exception as exc:
        try:
            conn.sendall((json.dumps({"ok": False, "error": f"bad_request:{exc!r}"}) + "\n").encode())
        except OSError:
            pass
    finally:
        conn.close()


def main(argv=None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--socket", default=DEFAULT_SOCKET)
    ap.add_argument("--state-dir", default=DEFAULT_STATE_DIR)
    ap.add_argument("--control-path", default=DEFAULT_CONTROL)
    ap.add_argument("--status-path", default=DEFAULT_STATUS)
    ap.add_argument("--lease-ms", type=int, default=DEFAULT_LEASE_MS)
    ap.add_argument("--heartbeat-s", type=float, default=DEFAULT_HEARTBEAT_S)
    ap.add_argument("--rgb-inactivity-socket", default=None)
    ap.add_argument("--rgb-setup-script", default=DEFAULT_RGB_SETUP_SCRIPT)
    ap.add_argument("--rgb-music-socket", default=None)
    ap.add_argument("--rgb-helper-script", default=DEFAULT_RGB_HELPER_SCRIPT)
    a = ap.parse_args(argv)
    backend = SysfsBackend(a.control_path, a.status_path)
    store = ProfileStore(a.state_dir)
    svc = FanService(backend, store, lease_ms=a.lease_ms,
                     heartbeat_interval_s=a.heartbeat_s,
                     thermal_reader=HostThermalReader(),
                     thermal_recovery_qualified=THERMAL_TEMPORARY_RECOVERY_QUALIFIED)
    sock_path = Path(a.socket)
    sock_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    if sock_path.exists():
        try:
            sock_path.unlink()
        except OSError:
            return 2
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path)); os.chmod(sock_path, 0o600); srv.listen(8); srv.settimeout(0.2)
    rgb_bridge = None
    if a.rgb_inactivity_socket:
        try:
            rgb_bridge = RgbInactivityBridge(a.rgb_inactivity_socket, a.rgb_setup_script,
                                             log=svc._log)
        except Exception:
            rgb_bridge = None
    rgb_music_bridge = None
    if a.rgb_music_socket:
        try:
            rgb_music_bridge = RgbMusicBridge(a.rgb_music_socket, a.rgb_helper_script,
                                             log=svc._log)
            rgb_music_bridge.start()
        except Exception:
            rgb_music_bridge = None
    rgb_awake = RgbAwakeHandle(log=svc._log) if a.rgb_inactivity_socket else None
    next_rgb_awake_check = 0.0
    stop = {"flag": False}
    def _sig(_signum, _frame):
        stop["flag"] = True
    signal.signal(signal.SIGTERM, _sig); signal.signal(signal.SIGINT, _sig)
    try:
        start = svc.start()
        if (not start.get("ok") and not start.get("fault_mode") and
                not start.get("activation_blocked")):
            return 3
        while not stop["flag"] and not svc.stop_requested:
            if rgb_awake is not None:
                now_mono = time.monotonic()
                if now_mono >= next_rgb_awake_check:
                    try:
                        rgb_awake.ensure()
                    except Exception:
                        pass
                    next_rgb_awake_check = now_mono + 5.0
            read_socks = [srv]
            if rgb_bridge is not None and rgb_bridge.sock is not None:
                read_socks.append(rgb_bridge.sock)
            try:
                ready, _, _ = select.select(read_socks, [], [], 0.2)
            except (OSError, ValueError):
                ready = []
            for ready_sock in ready:
                if ready_sock is srv:
                    try:
                        conn, _ = srv.accept()
                    except (socket.timeout, BlockingIOError, OSError):
                        conn = None
                    if conn is not None:
                        _handle_control_client(conn, svc)
                elif rgb_bridge is not None and ready_sock is rgb_bridge.sock:
                    try:
                        conn, _ = rgb_bridge.sock.accept()
                    except (socket.timeout, BlockingIOError, OSError):
                        conn = None
                    if conn is not None:
                        rgb_bridge.handle_client(conn)
            if rgb_bridge is not None:
                rgb_bridge.poll(keepalive_available=rgb_awake is not None and rgb_awake.fd is not None)
            try:
                svc.tick()
            except Exception as exc:
                svc._log("tick_exception", error=repr(exc))
                try:
                    svc.restore("tick_exception")
                except Exception as exc2:
                    svc._log("tick_exception_restore_failed", error=repr(exc2))
        sr = svc.shutdown()
        return 0 if sr.get("ok") else 1
    finally:
        if rgb_music_bridge is not None:
            rgb_music_bridge.close()
        if rgb_awake is not None:
            rgb_awake.close()
        if rgb_bridge is not None:
            rgb_bridge.close()
        srv.close()
        try:
            sock_path.unlink()
        except OSError:
            pass

if __name__ == "__main__":
    raise SystemExit(main())
