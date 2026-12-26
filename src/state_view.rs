// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Central, pure, UI-independent derivation of productive hardware states.
//!
//! The Overview, Cooling, Diagnostics and tray labels all consume this module
//! instead of deriving display strings independently from snapshots. It never
//! performs hardware I/O and never fabricates a state: missing/unverifiable
//! inputs stay `Unknown`.
use crate::model::{BatteryProfile, FanMode, FanProfile, HardwareSnapshot};
use crate::power::{PowerCapabilities, PowerCapability};
use crate::productive::{FanKernelStatus, HibernateInfo};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FanModeState {
    Unknown,
    FirmwareAutomatic,
    CustomCurve,
    NativeCurveProfile(String),
    ManualProfile(String),
    FaultSafe,
}

impl FanModeState {
    pub fn is_custom_or_profile(&self) -> bool {
        matches!(
            self,
            Self::CustomCurve | Self::NativeCurveProfile(_) | Self::ManualProfile(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThermalFallbackView {
    pub temporary: bool,
    pub reason_key: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FanStateView {
    /// Hardware mode excluding the temporary Fan Boost overlay.
    pub underlying: FanModeState,
    /// Confirmed Fan Boost overlay. The underlying profile is preserved.
    pub boost_active: bool,
    /// Confirmed thermal safety fallback while hardware is in firmware automatic.
    pub thermal_fallback: Option<ThermalFallbackView>,
}

impl FanStateView {
    pub fn is_fallback(&self) -> bool {
        self.thermal_fallback.is_some()
            && self.underlying == FanModeState::FirmwareAutomatic
    }
    pub fn fault_safe(&self) -> bool {
        self.underlying == FanModeState::FaultSafe
    }
    pub fn applies_curve(&self) -> bool {
        self.underlying.is_custom_or_profile() && !self.fault_safe()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuspendState {
    Unknown,
    Available,
    AuthorizationRequired,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HibernateState {
    Unknown,
    Available,
    ExternalConfigured,
    ConfiguredUnavailable,
    AuthorizationRequired,
    NotConfigured,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemStateView {
    pub fan: FanStateView,
    pub suspend: SuspendState,
    pub hibernate: HibernateState,
    pub battery_known: bool,
    pub battery_profile: BatteryProfile,
    pub turbo_known: bool,
    pub turbo_enabled: bool,
}

fn is_true(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn thermal_reason_key(ts: &Value) -> &'static str {
    let fallback = str_field(ts, "fallback_reason");
    match fallback {
        "repeated_temperature_event_max_attempts" => return "thermal_reason_repeated",
        "hardware_or_sensor_failure_hazard" => return "thermal_reason_hardware",
        "restore_or_verification_failed" => return "thermal_reason_restore",
        "post_activation_thermal_or_sensor_hazard" => return "thermal_reason_thermal",
        _ => {}
    }
    match str_field(ts, "reason") {
        "host_thermal_hard_limit_reached" => "thermal_reason_hard_limit",
        "sustained_host_thermal_anomaly" | "sustained_kernel_thermal_anomaly" => {
            "thermal_reason_sustained"
        }
        s if s.starts_with("host_thermal") => "thermal_reason_thermal",
        _ => "thermal_reason_generic",
    }
}

pub fn parse_thermal_fallback(ts: Option<&Value>) -> Option<ThermalFallbackView> {
    let ts = ts?;
    if !is_true(ts, "active") {
        return None;
    }
    match str_field(ts, "state") {
        "profile_temporarily_suspended" => Some(ThermalFallbackView {
            temporary: true,
            reason_key: thermal_reason_key(ts),
        }),
        "firmware_automatic_fallback" => Some(ThermalFallbackView {
            temporary: false,
            reason_key: thermal_reason_key(ts),
        }),
        _ => None,
    }
}

/// Derive the actual fan state from the world-readable kernel status and the
/// privileged thermal-safety status. `productive=false` maps the mock snapshot.
pub fn derive_fan_state(
    snapshot: &HardwareSnapshot,
    fan_status: Option<&FanKernelStatus>,
    thermal_safety: Option<&Value>,
    productive: bool,
) -> FanStateView {
    derive_fan_state_with_active_curve(
        snapshot,
        fan_status,
        thermal_safety,
        productive,
        None,
    )
}

/// Like `derive_fan_state`, but when the active `custom_lcc_curve` table was
/// applied from a named profile (for example the Balanced/Quiet/Performance
/// preset or a named custom profile), that confirmed profile name is shown
/// instead of the generic "Custom Fan Curve" label.
pub fn derive_fan_state_with_active_curve(
    snapshot: &HardwareSnapshot,
    fan_status: Option<&FanKernelStatus>,
    thermal_safety: Option<&Value>,
    productive: bool,
    active_curve_name: Option<&str>,
) -> FanStateView {
    if !productive {
        let underlying = if snapshot.fault {
            FanModeState::FaultSafe
        } else if !snapshot.fan_known {
            FanModeState::Unknown
        } else {
            match snapshot.fan_mode {
                FanMode::Automatic => FanModeState::FirmwareAutomatic,
                FanMode::Manual => match snapshot.fan_profile.clone() {
                    Some(id) => FanModeState::ManualProfile(id),
                    None => FanModeState::Unknown,
                },
                FanMode::NativeCurve => match snapshot.fan_profile.clone() {
                    Some(id) if is_custom_profile_id(&id) => FanModeState::CustomCurve,
                    Some(id) => FanModeState::NativeCurveProfile(id),
                    None => FanModeState::Unknown,
                },
            }
        };
        return FanStateView {
            underlying,
            boost_active: false,
            thermal_fallback: None,
        };
    }
    let Some(fs) = fan_status else {
        return FanStateView {
            underlying: FanModeState::Unknown,
            boost_active: false,
            thermal_fallback: None,
        };
    };
    if !snapshot.fan_known {
        return FanStateView {
            underlying: FanModeState::Unknown,
            boost_active: false,
            thermal_fallback: None,
        };
    }
    if snapshot.fault || fs.fault || fs.state == "fault_safe" {
        return FanStateView {
            underlying: FanModeState::FaultSafe,
            boost_active: false,
            thermal_fallback: None,
        };
    }
    let underlying = if fs.state == "controlled_active" {
        let id = fs.active_profile.trim();
        if id.is_empty() {
            FanModeState::Unknown
        } else if is_custom_profile_id(id) {
            match active_curve_name.map(str::trim).filter(|n| {
                !n.is_empty()
                    && !n.eq_ignore_ascii_case("Custom")
                    && !is_custom_profile_id(n)
            }) {
                Some(name) => FanModeState::NativeCurveProfile(name.to_string()),
                None => FanModeState::CustomCurve,
            }
        } else if snapshot.fan_mode == FanMode::Manual {
            FanModeState::ManualProfile(id.to_string())
        } else {
            FanModeState::NativeCurveProfile(id.to_string())
        }
    } else if fs.state == "loaded_automatic"
        || fs.state == "recovered_automatic"
        || fs.state.starts_with("automatic_observed")
    {
        FanModeState::FirmwareAutomatic
    } else {
        // Empty, fault-like or otherwise unrecognised lifecycle states must
        // never be presented as an active custom profile.
        FanModeState::Unknown
    };
    let thermal_fallback = if underlying == FanModeState::FirmwareAutomatic {
        parse_thermal_fallback(thermal_safety)
    } else {
        None
    };
    let boost_known = fs.boost_telemetry_ok && fs.boost_consistent;
    let boost_active = boost_known
        && fs.boost_active
        && !matches!(underlying, FanModeState::Unknown | FanModeState::FaultSafe);
    FanStateView {
        underlying,
        boost_active,
        thermal_fallback,
    }
}

pub fn is_custom_profile_id(id: &str) -> bool {
    id == "custom_lcc_curve" || id == "custom_native_curve"
}

pub fn derive_suspend_state(
    caps: Option<&PowerCapabilities>,
    snapshot: &HardwareSnapshot,
    productive: bool,
) -> SuspendState {
    if !productive {
        return if snapshot.available {
            SuspendState::Available
        } else {
            SuspendState::Unavailable
        };
    }
    match caps.and_then(|c| c.suspend) {
        Some(PowerCapability::Yes) => SuspendState::Available,
        Some(PowerCapability::Challenge) => SuspendState::AuthorizationRequired,
        Some(PowerCapability::No) | Some(PowerCapability::Na) => SuspendState::Unavailable,
        Some(PowerCapability::Unknown) | None => SuspendState::Unknown,
    }
}

pub fn derive_hibernate_state(
    hibernate: Option<&HibernateInfo>,
    caps: Option<&PowerCapabilities>,
    snapshot: &HardwareSnapshot,
    productive: bool,
) -> HibernateState {
    if !productive {
        return if snapshot.hibernate_available {
            HibernateState::Available
        } else {
            HibernateState::NotConfigured
        };
    }
    let Some(h) = hibernate else {
        return HibernateState::Unknown;
    };
    let configured = h.available
        || h.managed
        || h.restart_required
        || h.configuration_markers_present();
    if !configured {
        return match caps.and_then(|c| c.hibernate) {
            Some(PowerCapability::Unknown) | None => HibernateState::Unknown,
            _ => HibernateState::NotConfigured,
        };
    }
    let external = !h.managed
        && (h.configured_present() || h.configuration_markers_present());
    let restart_blocked = h.restart_required;
    match caps.and_then(|c| c.hibernate) {
        Some(PowerCapability::Yes) if h.available && !restart_blocked => {
            if external {
                HibernateState::ExternalConfigured
            } else {
                HibernateState::Available
            }
        }
        Some(PowerCapability::Challenge) if h.available && !restart_blocked => {
            HibernateState::AuthorizationRequired
        }
        Some(PowerCapability::Yes)
        | Some(PowerCapability::Challenge)
        | Some(PowerCapability::No)
        | Some(PowerCapability::Na) => HibernateState::ConfiguredUnavailable,
        Some(PowerCapability::Unknown) | None => HibernateState::Unknown,
    }
}

pub fn derive_system_state(
    snapshot: &HardwareSnapshot,
    fan_status: Option<&FanKernelStatus>,
    thermal_safety: Option<&Value>,
    hibernate: Option<&HibernateInfo>,
    caps: Option<&PowerCapabilities>,
    productive: bool,
) -> SystemStateView {
    derive_system_state_with_active_curve(
        snapshot,
        fan_status,
        thermal_safety,
        hibernate,
        caps,
        productive,
        None,
    )
}

pub fn derive_system_state_with_active_curve(
    snapshot: &HardwareSnapshot,
    fan_status: Option<&FanKernelStatus>,
    thermal_safety: Option<&Value>,
    hibernate: Option<&HibernateInfo>,
    caps: Option<&PowerCapabilities>,
    productive: bool,
    active_curve_name: Option<&str>,
) -> SystemStateView {
    SystemStateView {
        fan: derive_fan_state_with_active_curve(
            snapshot,
            fan_status,
            thermal_safety,
            productive,
            active_curve_name,
        ),
        suspend: derive_suspend_state(caps, snapshot, productive),
        hibernate: derive_hibernate_state(hibernate, caps, snapshot, productive),
        battery_known: snapshot.battery_profile_known,
        battery_profile: snapshot.battery_profile,
        turbo_known: snapshot.turbo_known,
        turbo_enabled: snapshot.turbo_enabled,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FanEditorView {
    /// Editor selection has saved profile content to compare against.
    pub saved: bool,
    /// Editor content differs from the saved profile.
    pub dirty: bool,
    /// Selected profile is actually applied on hardware (and has no dirty edits).
    pub applied: bool,
}

pub fn profiles_equal(editor: &FanProfile, saved: &FanProfile) -> bool {
    editor.temps == saved.temps
        && editor.effective_gpu_temps() == saved.effective_gpu_temps()
        && editor.cpu_curve == saved.cpu_curve
        && editor.gpu_curve == saved.gpu_curve
        && editor.hysteresis_up == saved.hysteresis_up
        && editor.hysteresis_down == saved.hysteresis_down
}

/// Resolve the logical profile name for an Apply fan operation. A clean,
/// unchanged selection of a named profile (including the Quiet/Balanced/
/// Performance presets) keeps its name; a dirty or unnamed custom editor is
/// applied as the generic custom curve.
pub fn resolve_apply_profile_name(
    editor_name: &str,
    editor: &FanProfile,
    named_profiles: &[FanProfile],
) -> Option<String> {
    let name = editor_name.trim();
    if name.is_empty() || is_custom_profile_id(name) {
        return None;
    }
    if let Some(saved) = named_profiles.iter().find(|p| p.name == name)
        && profiles_equal(editor, saved)
    {
        return Some(name.to_string());
    }
    None
}

/// Name to retain for a decoded boot-restore custom table. If the user's
/// selected saved profile is a named profile whose curve exactly equals the
/// restored table, keep that profile name instead of relabeling it Custom.
pub fn restored_custom_profile_name(
    decoded: &FanProfile,
    saved_fan_profile: Option<&str>,
    named_profiles: &[FanProfile],
) -> String {
    let Some(saved) = saved_fan_profile else {
        return "Custom".into();
    };
    if is_custom_profile_id(saved) {
        return "Custom".into();
    }
    named_profiles
        .iter()
        .find(|p| p.name == saved && profiles_equal(decoded, p))
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Custom".into())
}

pub fn is_custom_editor_name(name: &str) -> bool {
    let n = name.trim();
    n.eq_ignore_ascii_case("Custom") || n.is_empty() || is_custom_profile_id(n)
}

/// Distinguish selected/saved/unsaved/applied editor state from the actual
/// hardware mode. A selected Custom editor while firmware automatic is active
/// is explicitly NOT applied.
pub fn derive_fan_editor_view(
    editor_name: &str,
    editor: &FanProfile,
    custom_saved: Option<&FanProfile>,
    named_profiles: &[FanProfile],
    fan: &FanStateView,
) -> FanEditorView {
    let custom = is_custom_editor_name(editor_name);
    let saved_profile = named_profiles
        .iter()
        .find(|p| p.name == editor_name)
        .or(if custom { custom_saved } else { None });
    let saved = saved_profile.is_some();
    let dirty = match saved_profile {
        Some(p) => !profiles_equal(editor, p),
        None => true,
    };
    let applied = if dirty || !saved {
        false
    } else {
        match &fan.underlying {
            FanModeState::CustomCurve => custom,
            FanModeState::NativeCurveProfile(id) | FanModeState::ManualProfile(id) => {
                editor_name == id
                    || saved_profile
                        .map(|p| p.name == *id)
                        .unwrap_or(false)
            }
            _ => false,
        }
    };
    FanEditorView {
        saved,
        dirty,
        applied,
    }
}
