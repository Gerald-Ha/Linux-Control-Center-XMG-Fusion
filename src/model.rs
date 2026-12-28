// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Pure application data, capability/state models and backend contract types.
//! No hardware access is performed here; simulation uses the mock backend.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const APP_NAME: &str = "Linux Control Center";
pub const APP_FULL_NAME: &str = "Linux Control Center for XMG";
pub const APP_ABBREVIATION: &str = "LCC";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SAFETY_NOTICE_VERSION: &str = "phase41a-2026-12-23-v1";
pub const HARDWARE_MODEL: &str = "XMG FUSION 15 (E24)";
pub const HARDWARE_SKU: &str = "XFU15E24";
pub const BOARD: &str = "NB02 / GM5IXxA";
pub const BIOS: &str = "N.1.07A08 (2024-11-06)";
pub const EC_VERSION: &str = "1.23";
pub const OS_VERSION: &str = "Ubuntu 26.04.1 LTS";
pub const KERNEL_VERSION: &str = "7.0.0-48-generic";
pub const PRODUCTIVE_CONSENT_VERSION: &str = "phase41b-productive-consent-2026-12-23-v1";
pub const FROZEN_REF_SHA: &str = "5028c17db8e7994ebe4ead47e4e05aaecb01f1f8fff5847179ca72c7c2fd77d6";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    De,
}
impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::De => "de",
        }
    }
    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            _ => None,
        }
    }
    pub fn other(self) -> Self {
        match self {
            Language::En => Language::De,
            Language::De => Language::En,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Overview,
    Cooling,
    KeyboardRgb,
    BatteryHealth,
    Performance,
    Profiles,
    Settings,
    Diagnostics,
}
impl Page {
    pub const ALL: [Page; 8] = [
        Page::Overview,
        Page::Cooling,
        Page::KeyboardRgb,
        Page::BatteryHealth,
        Page::Performance,
        Page::Profiles,
        Page::Settings,
        Page::Diagnostics,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Page::Overview => "overview",
            Page::Cooling => "cooling",
            Page::KeyboardRgb => "keyboard_rgb",
            Page::BatteryHealth => "battery_health",
            Page::Performance => "performance",
            Page::Profiles => "profiles",
            Page::Settings => "settings",
            Page::Diagnostics => "diagnostics",
        }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        Page::ALL.into_iter().find(|p| p.key() == s)
    }
    pub fn icon(self) -> &'static str {
        match self {
            Page::Overview => "overview",
            Page::Cooling => "cooling",
            Page::KeyboardRgb => "keyboard",
            Page::BatteryHealth => "battery",
            Page::Performance => "performance",
            Page::Profiles => "profiles",
            Page::Settings => "settings",
            Page::Diagnostics => "diagnostics",
        }
    }
    pub fn index(self) -> usize {
        Page::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }
    pub fn is_device(self) -> bool {
        matches!(
            self,
            Page::Overview
                | Page::Cooling
                | Page::KeyboardRgb
                | Page::BatteryHealth
                | Page::Performance
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Scenario {
    #[default]
    Normal,
    HardwareUnavailable,
    UnsupportedHardware,
    FaultDetected,
    ThermalStabilization,
    DivergedProfile,
}
impl Scenario {
    pub const ALL: [Scenario; 6] = [
        Scenario::Normal,
        Scenario::HardwareUnavailable,
        Scenario::UnsupportedHardware,
        Scenario::FaultDetected,
        Scenario::ThermalStabilization,
        Scenario::DivergedProfile,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Scenario::Normal => "scenario_normal",
            Scenario::HardwareUnavailable => "scenario_unavailable",
            Scenario::UnsupportedHardware => "scenario_unsupported",
            Scenario::FaultDetected => "scenario_fault",
            Scenario::ThermalStabilization => "scenario_thermal",
            Scenario::DivergedProfile => "scenario_diverged",
        }
    }
}

/// Capability status vocabulary aligned with the frozen technical baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityStatus {
    Supported,
    PhysicallyQualified,
    OfflineQualified,
    Experimental,
    TemporarilyUnavailable,
    Unsupported,
    Unknown,
    ActivationBlocked,
}
impl CapabilityStatus {
    pub fn key(self) -> &'static str {
        match self {
            CapabilityStatus::Supported => "cap_supported",
            CapabilityStatus::PhysicallyQualified => "cap_physically_qualified",
            CapabilityStatus::OfflineQualified => "cap_offline_qualified",
            CapabilityStatus::Experimental => "cap_experimental",
            CapabilityStatus::TemporarilyUnavailable => "cap_temporarily_unavailable",
            CapabilityStatus::Unsupported => "cap_unsupported",
            CapabilityStatus::Unknown => "cap_unknown",
            CapabilityStatus::ActivationBlocked => "cap_activation_blocked",
        }
    }
    /// User-facing status label. Internal enum/status details remain unchanged
    /// and are preserved in diagnostics export.
    pub fn display_label_key(self) -> &'static str {
        match self {
            CapabilityStatus::Supported
            | CapabilityStatus::PhysicallyQualified
            | CapabilityStatus::OfflineQualified => "cap_display_supported",
            CapabilityStatus::Experimental => "cap_display_experimental",
            CapabilityStatus::Unknown => "cap_display_unknown",
            CapabilityStatus::Unsupported
            | CapabilityStatus::ActivationBlocked
            | CapabilityStatus::TemporarilyUnavailable => "cap_display_not_supported",
        }
    }
    pub fn display_is_supported(self) -> bool {
        matches!(
            self,
            CapabilityStatus::Supported
                | CapabilityStatus::PhysicallyQualified
                | CapabilityStatus::OfflineQualified
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityEntry {
    pub key: String,
    pub area: &'static str,
    pub status: CapabilityStatus,
    pub detail_key: String,
    /// Internal qualification/technical detail kept for diagnostics export and
    /// engineering traceability; never shown as the regular capability text.
    pub technical_detail: &'static str,
}
pub fn capability_matrix() -> Vec<CapabilityEntry> {
    let e = |key: &str,
             area: &'static str,
             status: CapabilityStatus,
             detail: &str,
             technical_detail: &'static str| CapabilityEntry {
        key: key.into(),
        area,
        status,
        detail_key: detail.into(),
        technical_detail,
    };
    vec![
        e(
            "rgb_native_ite8291",
            "RGB",
            CapabilityStatus::PhysicallyQualified,
            "cap_rgb_native",
            "Native ITE 8291 HID effects, per-key UserMode, music/equalizer (Phase 25).",
        ),
        e(
            "fan_firmware_automatic",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_auto",
            "Firmware automatic is the default safe cooling state.",
        ),
        e(
            "fan_custom_profile_apply",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_custom",
            "Known custom profiles with kernel validation/readback (Phase 39F).",
        ),
        e(
            "fan_cpu_curve_hysteresis_v4",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_hysteresis",
            "Native CPU curve hysteresis v4 raw160↔raw180 qualified (Phase 39F).",
        ),
        e(
            "fan_suspend_resume_auto_reapply",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_reapply",
            "Suspend/resume one-shot auto-reapply, opt-in; split bit3-preserving RMW.",
        ),
        e(
            "fan_hibernate_delayed_restore",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_hibernate",
            "Delayed native-curve reapply after fresh verification/thermal stabilization.",
        ),
        e(
            "hibernate_setup_optional",
            "System",
            CapabilityStatus::Supported,
            "cap_hibernate_setup",
            "Optional root-only setup helper with explicit consent; never automatic.",
        ),
        e(
            "cpu_turbo_no_turbo_toggle",
            "Performance",
            CapabilityStatus::PhysicallyQualified,
            "cap_turbo",
            "Standalone intel_pstate/no_turbo toggle physically qualified; 0 EC writes.",
        ),
        e(
            "cpu_power_profiles_governor_epl_pl",
            "Performance",
            CapabilityStatus::Experimental,
            "cap_power_not_qualified",
            "Performance profiles, governor, EPP and PL writes are not qualified.",
        ),
        e(
            "battery_health_native_profiles",
            "Battery",
            CapabilityStatus::PhysicallyQualified,
            "cap_battery_profiles",
            "Native profiles via 0x07A6[5:4] under ownership 0x0741 Bit0; firmware retains only while ownership is held.",
        ),
        e(
            "battery_health_high_capacity",
            "Battery",
            CapabilityStatus::PhysicallyQualified,
            "cap_battery_high",
            "High Capacity: qualified firmware default.",
        ),
        e(
            "battery_health_balanced",
            "Battery",
            CapabilityStatus::PhysicallyQualified,
            "cap_battery_balanced",
            "Balanced: qualified; full curve 74→100%, residual ~0.3 A at Full.",
        ),
        e(
            "battery_health_eco",
            "Battery",
            CapabilityStatus::PhysicallyQualified,
            "cap_battery_eco",
            "Eco: qualified; full curve 74→100%, no hard 80% stop, residual ~0.3 A at Full.",
        ),
        e(
            "battery_health_standard_thresholds",
            "Battery",
            CapabilityStatus::Unsupported,
            "cap_battery_thresholds",
            "charge_control start/end threshold, charge_behaviour and charge_types absent/unbound on E24.",
        ),
        e(
            "battery_health_custom_percentage_limit",
            "Battery",
            CapabilityStatus::ActivationBlocked,
            "cap_battery_custom",
            "0x07B9 percentage limit blocked for safety; owner closed fixed-threshold research.",
        ),
        e(
            "battery_health_full_charge_algorithm",
            "Battery",
            CapabilityStatus::Unknown,
            "cap_battery_algorithm",
            "Exact Balanced/Eco full-charge maintenance algorithm not identified.",
        ),
        e(
            "battery_temperature_numeric",
            "Battery",
            CapabilityStatus::Unsupported,
            "cap_battery_temp",
            "0x04A2 numeric temperature removed from product scope; raw only.",
        ),
        e(
            "fan_battery_simultaneous_backend",
            "Cooling/Battery",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_battery",
            "Simultaneous Fan + Battery operation qualified at backend level (Phase 40B).",
        ),
        e(
            "telemetry_standard_readonly",
            "Telemetry",
            CapabilityStatus::PhysicallyQualified,
            "cap_telemetry",
            "Standard power_supply/hwmon read-only telemetry qualified.",
        ),
        e(
            "other_xmg_uniwill_platforms",
            "Platform",
            CapabilityStatus::Unsupported,
            "cap_other_platforms",
            "Other XMG/TUXEDO/Uniwill platforms require separate qualification.",
        ),
        e(
            "first_start_safety_and_readonly",
            "Product",
            CapabilityStatus::OfflineQualified,
            "cap_first_start",
            "Version-bound safety acknowledgement, read-only mode and opt-in persistence are binding requirements.",
        ),
        e(
            "fan_boost_native",
            "Cooling",
            CapabilityStatus::PhysicallyQualified,
            "cap_fan_boost",
            "Native EC 0x0751 bit6 RMW, status 0x0768 bit2; self-prioritizing over active custom curve; physically qualified T1/T2 2026-12-24.",
        ),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatteryProfile {
    HighCapacity,
    Balanced,
    Eco,
}
impl BatteryProfile {
    pub const ALL: [BatteryProfile; 3] = [Self::HighCapacity, Self::Balanced, Self::Eco];
    pub fn key(self) -> &'static str {
        match self {
            Self::HighCapacity => "battery_high",
            Self::Balanced => "battery_balanced",
            Self::Eco => "battery_eco",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::HighCapacity => "High Capacity",
            Self::Balanced => "Balanced",
            Self::Eco => "Eco",
        }
    }
    pub fn desc_key(self) -> &'static str {
        match self {
            Self::HighCapacity => "battery_high_desc",
            Self::Balanced => "battery_balanced_desc",
            Self::Eco => "battery_eco_desc",
        }
    }
}

/// UI selection/saved/hardware state for Battery Health. Selection is
/// deliberately independent from persisted settings and confirmed hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatteryUiState {
    pub selected: BatteryProfile,
    pub saved: BatteryProfile,
    pub applied: BatteryProfile,
    pub applied_known: bool,
}
impl BatteryUiState {
    pub fn new(saved: BatteryProfile, applied: BatteryProfile, applied_known: bool) -> Self {
        Self {
            selected: saved,
            saved,
            applied,
            applied_known,
        }
    }
    pub fn select(&mut self, p: BatteryProfile) {
        self.selected = p;
    }
    pub fn sync_saved(&mut self, saved: BatteryProfile) {
        self.saved = saved;
    }
    pub fn sync_applied(&mut self, applied: BatteryProfile, applied_known: bool) {
        self.applied = applied;
        self.applied_known = applied_known;
    }
    pub fn apply_needed(&self) -> bool {
        self.selected != self.saved || !self.applied_known || self.applied != self.selected
    }
    pub fn commit_success(&mut self) {
        self.saved = self.selected;
        self.applied = self.selected;
        self.applied_known = true;
    }
    pub fn discard_unapplied(&mut self) {
        self.selected = self.saved;
    }
    /// True only when the currently highlighted selection is also the
    /// confirmed hardware profile. A temporary selection or stale saved
    /// preference must never be shown as active/applied.
    pub fn selection_applied(&self) -> bool {
        self.applied_known && self.selected == self.applied
    }
    /// Sync the saved selection from the authoritative root helper setting.
    /// If the user had not made a separate temporary selection (selected still
    /// followed the old saved value), the highlighted selection follows too.
    pub fn sync_saved_authoritative(&mut self, saved: BatteryProfile) {
        let selection_followed_saved = self.selected == self.saved;
        self.saved = saved;
        if selection_followed_saved {
            self.selected = saved;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanMode {
    Automatic,
    Manual,
    NativeCurve,
}
impl FanMode {
    pub const ALL: [FanMode; 3] = [Self::Automatic, Self::Manual, Self::NativeCurve];
    pub fn key(self) -> &'static str {
        match self {
            Self::Automatic => "fan_auto",
            Self::Manual => "fan_manual",
            Self::NativeCurve => "fan_native_curve",
        }
    }
    pub fn desc_key(self) -> &'static str {
        match self {
            Self::Automatic => "fan_auto_desc",
            Self::Manual => "fan_manual_desc",
            Self::NativeCurve => "fan_native_desc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActiveScope {
    Cpu,
    Gpu,
}

/// Ubuntu desktop power mode exposed by power-profiles-daemon (PPD).
/// These keys match the stable PPD D-Bus/CLI identifiers; German UI labels
/// ("Energiesparen", "Ausgeglichen", "Leistung") are localization only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UbuntuPowerMode {
    PowerSaver,
    #[default]
    Balanced,
    Performance,
}
impl UbuntuPowerMode {
    pub const ALL: [Self; 3] = [Self::PowerSaver, Self::Balanced, Self::Performance];
    pub fn key(self) -> &'static str {
        match self {
            Self::PowerSaver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim() {
            "power-saver" => Some(Self::PowerSaver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::PowerSaver => "ubuntu_mode_power_saver",
            Self::Balanced => "ubuntu_mode_balanced",
            Self::Performance => "ubuntu_mode_performance",
        }
    }
    /// Fixed mapping for the standard fan presets.
    pub fn for_standard_fan_profile(name: &str) -> Option<Self> {
        match name {
            "Quiet" => Some(Self::PowerSaver),
            "Balanced" => Some(Self::Balanced),
            "Performance" => Some(Self::Performance),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanProfile {
    pub name: String,
    pub temps: [u8; 6],
    /// Independent GPU temperature points (new endpoint rule). Legacy
    /// profiles without this field share `temps` for CPU and GPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_temps: Option<[u8; 6]>,
    pub cpu_curve: [u8; 6],
    pub gpu_curve: [u8; 6],
    pub hysteresis_up: u8,
    pub hysteresis_down: u8,
    /// Optional Ubuntu PPD mode linked to a named custom fan profile. The
    /// standard presets use their fixed mapping; missing/unnamed custom
    /// profiles default to Balanced. Never refers to battery charging profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_power_profile: Option<UbuntuPowerMode>,
}
impl FanProfile {
    pub fn effective_gpu_temps(&self) -> [u8; 6] {
        self.gpu_temps.unwrap_or(self.temps)
    }
    /// Effective Ubuntu power mode for this profile: standard presets are
    /// fixed, named/unnamed custom profiles use the saved link or Balanced.
    pub fn effective_linked_power_profile(&self) -> UbuntuPowerMode {
        if let Some(mode) = UbuntuPowerMode::for_standard_fan_profile(&self.name) {
            return mode;
        }
        self.linked_power_profile.unwrap_or(UbuntuPowerMode::Balanced)
    }
    /// Conservative legacy migration: only a legacy shared-temperature profile
    /// whose CPU endpoint is valid (<=90 C) but whose shared GPU endpoint
    /// exceeds the GPU limit (85 C) gets an independent GPU temp array with
    /// the last point lowered to 85 C. Curves/duties are untouched; everything
    /// else that is invalid stays untouched and fails validation on apply.
    pub fn validation_error(&self) -> Option<&'static str> {
        if let Err(e) = crate::fan_curve::validate_cpu_temps(&self.temps) {
            return Some(e);
        }
        if let Err(e) = crate::fan_curve::validate_gpu_temps(&self.effective_gpu_temps()) {
            return Some(e);
        }
        crate::fan_curve::validate_productive_curves(&self.cpu_curve, &self.gpu_curve).err()
    }
    pub fn migrate_legacy_gpu_endpoint(&mut self) -> bool {
        if self.gpu_temps.is_some() {
            return false;
        }
        let t = self.temps;
        let cpu_ok = crate::fan_curve::validate_cpu_temps(&t).is_ok();
        let gpu_last = t[5];
        let prev_last = t[4];
        let enough_gap =
            prev_last + crate::fan_curve::MIN_POINT_GAP_C <= crate::fan_curve::MAX_GPU_END_TEMP_C;
        if !cpu_ok
            || gpu_last <= crate::fan_curve::MAX_GPU_END_TEMP_C
            || !enough_gap
            || self.cpu_curve[5] != crate::fan_curve::END_DUTY_PCT
            || self.gpu_curve[5] != crate::fan_curve::END_DUTY_PCT
        {
            return false;
        }
        let mut gpu = t;
        gpu[5] = crate::fan_curve::MAX_GPU_END_TEMP_C;
        self.gpu_temps = Some(gpu);
        true
    }
}
pub const CURVE_TEMPS: [u8; 6] = [48, 55, 62, 70, 80, 90];
pub const CURVE_GPU_TEMPS: [u8; 6] = [48, 55, 62, 70, 80, 85];
pub fn curve_validation(temps: &[u8; 6], curve: &[u8; 6]) -> Result<(), &'static str> {
    if temps.windows(2).any(|w| w[1] <= w[0]) || temps[0] < 20 || temps[5] > 100 {
        return Err("curve_err_temps");
    }
    if temps[5] > crate::fan_curve::MAX_CPU_END_TEMP_C {
        return Err("curve_err_endpoint_temp");
    }
    if curve.iter().any(|v| *v > 100) {
        return Err("curve_err_range");
    }
    if curve.windows(2).any(|w| w[1] < w[0]) {
        return Err("curve_err_monotonic");
    }
    if curve[0] > 60 {
        return Err("curve_err_low_start");
    }
    if curve[5] != 100 {
        return Err("curve_err_endpoint_duty");
    }
    Ok(())
}
pub fn curve_validation_gpu(temps: &[u8; 6], curve: &[u8; 6]) -> Result<(), &'static str> {
    crate::fan_curve::validate_gpu_temps(temps)?;
    if curve.iter().any(|v| *v > 100) {
        return Err("curve_err_range");
    }
    if curve.windows(2).any(|w| w[1] < w[0]) {
        return Err("curve_err_monotonic");
    }
    if curve[0] > 60 {
        return Err("curve_err_low_start");
    }
    if curve[5] != 100 {
        return Err("curve_err_endpoint_duty");
    }
    Ok(())
}
pub fn default_fan_profiles() -> Vec<FanProfile> {
    vec![
        FanProfile {
            name: "Quiet".into(),
            temps: CURVE_TEMPS,
            gpu_temps: Some(CURVE_GPU_TEMPS),
            cpu_curve: [25, 27, 30, 36, 50, 100],
            gpu_curve: [25, 26, 29, 35, 48, 100],
            hysteresis_up: 3,
            hysteresis_down: 2,
            linked_power_profile: Some(UbuntuPowerMode::PowerSaver),
        },
        FanProfile {
            name: "Balanced".into(),
            temps: CURVE_TEMPS,
            gpu_temps: Some(CURVE_GPU_TEMPS),
            cpu_curve: [25, 30, 38, 50, 68, 100],
            gpu_curve: [25, 28, 35, 47, 65, 100],
            hysteresis_up: 3,
            hysteresis_down: 2,
            linked_power_profile: Some(UbuntuPowerMode::Balanced),
        },
        FanProfile {
            name: "Performance".into(),
            temps: CURVE_TEMPS,
            gpu_temps: Some(CURVE_GPU_TEMPS),
            cpu_curve: [25, 35, 48, 62, 82, 100],
            gpu_curve: [25, 32, 45, 60, 80, 100],
            hysteresis_up: 2,
            hysteresis_down: 2,
            linked_power_profile: Some(UbuntuPowerMode::Performance),
        },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RgbEffect {
    UserMode,
    Single,
    Breathing,
    Wave,
    Reactive,
    Rainbow,
    Ripple,
    Raindrop,
    Marquee,
    Spark,
    Aurora,
    Music,
    Gaming,
}
impl RgbEffect {
    /// Order mirrors the canonical RGB protocol table (12 native effects + UserMode).
    pub const ALL: [RgbEffect; 13] = [
        Self::UserMode,
        Self::Single,
        Self::Breathing,
        Self::Wave,
        Self::Reactive,
        Self::Rainbow,
        Self::Ripple,
        Self::Raindrop,
        Self::Marquee,
        Self::Spark,
        Self::Aurora,
        Self::Music,
        Self::Gaming,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::UserMode => "UserMode",
            Self::Single => "Single",
            Self::Breathing => "Breathing",
            Self::Wave => "Wave",
            Self::Reactive => "Reactive",
            Self::Rainbow => "Rainbow",
            Self::Ripple => "Ripple",
            Self::Raindrop => "Raindrop",
            Self::Marquee => "Marquee",
            Self::Spark => "Spark",
            Self::Aurora => "Aurora",
            Self::Music => "Music",
            Self::Gaming => "Gaming",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::UserMode => "effect_user",
            Self::Single => "effect_single",
            Self::Breathing => "effect_breathing",
            Self::Wave => "effect_wave",
            Self::Reactive => "effect_reactive",
            Self::Rainbow => "effect_rainbow",
            Self::Ripple => "effect_ripple",
            Self::Raindrop => "effect_raindrop",
            Self::Marquee => "effect_marquee",
            Self::Spark => "effect_spark",
            Self::Aurora => "effect_aurora",
            Self::Music => "effect_music",
            Self::Gaming => "effect_gaming",
        }
    }
    pub fn supports_speed(self) -> bool {
        !matches!(
            self,
            Self::UserMode | Self::Single | Self::Music | Self::Gaming
        )
    }
    pub fn is_animated(self) -> bool {
        matches!(
            self,
            Self::Breathing
                | Self::Wave
                | Self::Reactive
                | Self::Rainbow
                | Self::Ripple
                | Self::Raindrop
                | Self::Marquee
                | Self::Spark
                | Self::Aurora
                | Self::Music
        )
    }
    pub fn direction_options(self) -> DirectionKind {
        match self {
            Self::Wave => DirectionKind::Wave,
            Self::Reactive | Self::Ripple | Self::Spark | Self::Aurora => DirectionKind::HandMode,
            _ => DirectionKind::None,
        }
    }
    pub fn slots(self) -> u8 {
        match self {
            Self::Single => 1,
            Self::Gaming => 4,
            Self::Music => 0,
            Self::UserMode => 126,
            _ => 7,
        }
    }
    pub fn permissions_note(self) -> &'static str {
        if self == Self::Music {
            "rgb_music_note"
        } else if self == Self::UserMode {
            "rgb_usermode_note"
        } else {
            "rgb_effect_note"
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectionKind {
    None,
    Wave,
    HandMode,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Right,
    Left,
    Up,
    Down,
    X,
    Hand,
}
impl Direction {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Right => "dir_right",
            Self::Left => "dir_left",
            Self::Up => "dir_up",
            Self::Down => "dir_down",
            Self::X => "dir_x",
            Self::Hand => "dir_hand",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicVisualization {
    Spectrum,
    Volume,
}
impl MusicVisualization {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Spectrum => "music_spectrum",
            Self::Volume => "music_volume",
        }
    }
    pub fn iter() -> impl Iterator<Item = MusicVisualization> {
        [MusicVisualization::Spectrum, MusicVisualization::Volume].into_iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MusicColorMode {
    #[default]
    Palette,
    Custom,
}
impl MusicColorMode {
    pub fn iter() -> impl Iterator<Item = MusicColorMode> {
        [MusicColorMode::Palette, MusicColorMode::Custom].into_iter()
    }
    pub fn label_key(self) -> &'static str {
        match self {
            MusicColorMode::Palette => "music_color_mode_palette",
            MusicColorMode::Custom => "music_color_mode_custom",
        }
    }
}

fn deserialize_music_colors<'de, D>(deserializer: D) -> Result<[String; 3], D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = <Vec<String> as Deserialize>::deserialize(deserializer)?;
    match v.len() {
        2 => Ok([v[0].clone(), v[1].clone(), "#FFB05D".to_string()]),
        3 => Ok([v[0].clone(), v[1].clone(), v[2].clone()]),
        _ => Err(serde::de::Error::custom(
            "music_colors must contain 2 or 3 colors",
        )),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RgbProfile {
    pub name: String,
    pub effect: RgbEffect,
    pub brightness_level: u8,
    pub speed_level: u8,
    pub direction: Direction,
    pub global_color: String,
    pub power: bool,
    pub colors: BTreeMap<String, String>,
    #[serde(deserialize_with = "deserialize_music_colors")]
    pub music_colors: [String; 3],
    #[serde(default)]
    pub music_color_mode: MusicColorMode,
    #[serde(default)]
    pub music_custom_colors: BTreeMap<String, String>,
    pub visualization: MusicVisualization,
    pub gaming_colors: [String; 4],
    pub reactive_slots: [String; 7],
}
impl RgbProfile {
    pub fn initial() -> Self {
        let mut colors = BTreeMap::new();
        for k in crate::keyboard_layout::KEYS {
            let c = if k.x < 4.0 {
                "#78A6FF"
            } else if k.x < 9.0 {
                "#9B8CFF"
            } else if k.x < 15.0 {
                "#BD86FF"
            } else {
                "#57C8D6"
            };
            colors.insert(k.id.to_string(), c.to_string());
        }
        for id in ["KeyW", "KeyA", "KeyS", "KeyD"] {
            colors.insert(id.to_string(), "#40D7D1".to_string());
        }
        let initial_colors = colors.clone();
        Self {
            name: "Fusion".into(),
            effect: RgbEffect::UserMode,
            brightness_level: 4,
            speed_level: 3,
            direction: Direction::Right,
            global_color: "#A18BFF".into(),
            power: true,
            colors,
            music_colors: ["#49BAFF".into(), "#FF647C".into(), "#FFB05D".into()],
            music_color_mode: MusicColorMode::Palette,
            music_custom_colors: initial_colors,
            visualization: MusicVisualization::Spectrum,
            gaming_colors: [
                "#FF0000".into(),
                "#FF0000".into(),
                "#FF0000".into(),
                "#FF0000".into(),
            ],
            reactive_slots: [
                "#A18BFF".into(),
                "#49BAFF".into(),
                "#42E1C1".into(),
                "#97E86A".into(),
                "#FFB05D".into(),
                "#FF647C".into(),
                "#E986F9".into(),
            ],
        }
    }
    pub fn brightness_codes() -> [u8; 5] {
        [0, 8, 22, 36, 50]
    }
    pub fn brightness_percent(level: u8) -> u8 {
        (level.min(4) + 1) * 20
    }
    pub fn focused_color(&self, selected: &std::collections::BTreeSet<String>) -> String {
        if selected.len() == 1 {
            self.colors
                .get(selected.iter().next().unwrap())
                .cloned()
                .unwrap_or_else(|| self.global_color.clone())
        } else {
            self.global_color.clone()
        }
    }
}
pub fn valid_hex(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub fan_mode: FanMode,
    pub fan_profile: String,
    pub rgb_profile: String,
    pub battery_profile: BatteryProfile,
    pub turbo: bool,
}
pub fn default_profiles() -> Vec<Profile> {
    vec![
        Profile {
            name: "Balanced".into(),
            fan_mode: FanMode::NativeCurve,
            fan_profile: "Balanced".into(),
            rgb_profile: "Fusion".into(),
            battery_profile: BatteryProfile::Balanced,
            turbo: true,
        },
        Profile {
            name: "Quiet".into(),
            fan_mode: FanMode::NativeCurve,
            fan_profile: "Quiet".into(),
            rgb_profile: "Fusion".into(),
            battery_profile: BatteryProfile::Eco,
            turbo: false,
        },
        Profile {
            name: "Performance".into(),
            fan_mode: FanMode::NativeCurve,
            fan_profile: "Performance".into(),
            rgb_profile: "Fusion".into(),
            battery_profile: BatteryProfile::HighCapacity,
            turbo: true,
        },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}
impl TemperatureUnit {
    pub fn format(self, c: f32) -> String {
        match self {
            Self::Celsius => format!("{c:.0} °C"),
            Self::Fahrenheit => format!("{:.0} °F", c * 9.0 / 5.0 + 32.0),
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Celsius => "unit_celsius",
            Self::Fahrenheit => "unit_fahrenheit",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CloseBehavior {
    #[default]
    Quit,
    Minimize,
}
impl CloseBehavior {
    pub fn key(self) -> &'static str {
        match self {
            Self::Quit => "close_quit",
            Self::Minimize => "close_minimize",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HibernateBehavior {
    #[default]
    Never,
    RestoreAfterResume,
    Ask,
}
impl HibernateBehavior {
    pub fn key(self) -> &'static str {
        match self {
            Self::Never => "hib_never",
            Self::RestoreAfterResume => "hib_restore",
            Self::Ask => "hib_ask",
        }
    }
}

/// Persisted result of the last successful privileged Hibernate verification.
/// It is only accepted while the current unprivileged system facts (kernel,
/// initrd metadata, active swap path/size, managed setup markers) still match;
/// it never grants privileges and rollback still verifies the root-owned record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HibernateVerification {
    pub kernel_release: String,
    pub initrd_path: String,
    pub initrd_mtime_secs: u64,
    pub initrd_size_bytes: u64,
    pub swap_path: String,
    pub swap_size_bytes: u64,
    pub managed: bool,
    pub status_code: String,
    pub available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BackendMode {
    #[serde(alias = "productive")]
    #[default]
    Productive,
    #[serde(alias = "mock")]
    Mock,
}
impl BackendMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::Productive => "backend_productive",
            Self::Mock => "backend_mock",
        }
    }
    pub fn config_value(self) -> &'static str {
        match self {
            Self::Productive => "productive",
            Self::Mock => "mock",
        }
    }
    pub fn is_productive(self) -> bool {
        matches!(self, Self::Productive)
    }
}

/// Persisted application-level settings (app preferences only; no hardware state is stored here).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub schema: String,
    pub safety_accepted_version: Option<String>,
    pub read_only: bool,
    pub language: Language,
    pub start_at_login: bool,
    /// Legacy pre-tray close preference, migrated once to `close_to_tray`.
    #[serde(rename = "close_behavior", default, skip_serializing)]
    pub legacy_close_behavior: Option<CloseBehavior>,
    /// Show the native StatusNotifierItem in the desktop panel when supported.
    #[serde(default = "default_true")]
    pub show_tray_icon: bool,
    /// Minimize button hides the window to the tray instead of the taskbar.
    #[serde(default)]
    pub minimize_to_tray: bool,
    /// Closing the window keeps the application in the tray instead of quitting.
    #[serde(default)]
    pub close_to_tray: bool,
    pub temperature_unit: TemperatureUnit,
    #[serde(default)]
    pub backend_mode: BackendMode,
    #[serde(default)]
    pub productive_consent_version: Option<String>,
    #[serde(default)]
    pub mock_scenario: Scenario,
    pub persist_fan_after_boot: bool,
    /// Legacy pre-merge suspend preference (read for conservative migration,
    /// never serialized again).
    #[serde(default, skip_serializing)]
    pub resume_reapply: bool,
    /// Legacy pre-merge Hibernate preference (read for migration only).
    #[serde(default, skip_serializing)]
    pub hibernate_behavior: HibernateBehavior,
    /// Shared user preference for restoring the previously active custom fan
    /// profile after suspend or hibernate (both PM paths remain separate
    /// internally). None on old configs; sanitized to a concrete bool.
    #[serde(default)]
    pub restore_fan_after_suspend_hibernate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hibernate_verification: Option<HibernateVerification>,
    pub preserve_firmware_automatic: bool,
    pub saved_battery_profile: BatteryProfile,
    pub saved_fan_mode: FanMode,
    pub saved_fan_profile: Option<String>,
    pub saved_turbo: bool,
    pub active_profile: Option<String>,
    pub profiles: Vec<Profile>,
    pub rgb_profiles: Vec<RgbProfile>,
    #[serde(default)]
    pub last_rgb_preview: Option<RgbProfile>,
    /// Most recent non-Music RGB preview. Music is host-streamed and cannot run
    /// without the app; this provides a safe previous-effect fallback across
    /// restarts and failed Music sessions instead of leaving the keyboard dark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_non_music_rgb_preview: Option<RgbProfile>,
    /// Last RGB state confirmed as applied to the keyboard (non-Music).
    /// This is a mirror of the root-owned applied snapshot for the host-side
    /// inactivity restore only; it is never populated from unsaved preview
    /// edits and never replaced by a temporary inactivity-off state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_applied_rgb: Option<RgbProfile>,
    /// Music is host-streamed and never stored in the root boot snapshot.
    /// When Music was actually active, remember that explicit applied state so
    /// LCC can resume the Music session after login/restart without a new
    /// manual Apply. Cleared on any explicit non-Music apply/stop choice.
    #[serde(default)]
    pub resume_music_after_boot: bool,
    /// Global keyboard-lighting inactivity timeout in seconds (0 = Off).
    /// Persisted only when the user changes the dropdown; never per profile.
    #[serde(default)]
    pub rgb_inactivity_timeout_s: u64,
    pub active_rgb_profile: String,
    pub fan_profiles: Vec<FanProfile>,
    /// Last successfully applied custom fan curve (the hardware profile ID is
    /// `custom_lcc_curve`). Persisted so the GUI can show the actual applied
    /// curve after restart/shutdown instead of falling back to the default
    /// Balanced curve. Optional for existing configs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_fan_profile: Option<FanProfile>,
    /// Non-persisted migration notices for the UI log (e.g. conservative
    /// legacy GPU endpoint migration); skipped by serde.
    #[serde(skip)]
    pub migration_notices: Vec<String>,
}
impl AppConfig {
    /// Shared suspend/hibernate fan-profile restore preference. Sanitized
    /// configs always contain Some(bool); false is fail-closed.
    pub fn restore_fan_after_pm(&self) -> bool {
        self.restore_fan_after_suspend_hibernate.unwrap_or(false)
    }
}
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema: "lcc-config-v1".into(),
            safety_accepted_version: None,
            read_only: false,
            language: Language::En,
            start_at_login: false,
            legacy_close_behavior: None,
            show_tray_icon: true,
            minimize_to_tray: false,
            close_to_tray: false,
            temperature_unit: TemperatureUnit::Celsius,
            backend_mode: BackendMode::Productive,
            productive_consent_version: None,
            mock_scenario: Scenario::Normal,
            persist_fan_after_boot: false,
            resume_reapply: false,
            hibernate_behavior: HibernateBehavior::Never,
            restore_fan_after_suspend_hibernate: Some(false),
            hibernate_verification: None,
            preserve_firmware_automatic: true,
            saved_battery_profile: BatteryProfile::HighCapacity,
            saved_fan_mode: FanMode::Automatic,
            saved_fan_profile: None,
            saved_turbo: true,
            active_profile: Some("Balanced".into()),
            profiles: default_profiles(),
            rgb_profiles: vec![RgbProfile::initial()],
            last_rgb_preview: None,
            last_non_music_rgb_preview: None,
            last_applied_rgb: None,
            resume_music_after_boot: false,
            rgb_inactivity_timeout_s: 0,
            active_rgb_profile: "Fusion".into(),
            fan_profiles: default_fan_profiles(),
            custom_fan_profile: None,
            migration_notices: Vec::new(),
        }
    }
}

/// Backend error vocabulary; messages are localized by the UI from these keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendError {
    ReadOnlyMode,
    HardwareUnavailable,
    UnsupportedHardware,
    FaultDetected,
    ThermalStabilization,
    Validation(&'static str),
    NotAvailable,
    ProductiveConsentRequired,
    PrivilegedHelperRequired,
    PrivilegedHelperDenied,
    RgbServiceMissing,
    RgbAuthorizationRequired,
    ProductiveOperationFailed,
}
impl BackendError {
    pub fn key(self) -> &'static str {
        match self {
            Self::ReadOnlyMode => "err_read_only",
            Self::HardwareUnavailable => "err_unavailable",
            Self::UnsupportedHardware => "err_unsupported",
            Self::FaultDetected => "err_fault",
            Self::ThermalStabilization => "err_thermal",
            Self::Validation(k) => k,
            Self::NotAvailable => "err_not_available",
            Self::ProductiveConsentRequired => "err_productive_consent",
            Self::PrivilegedHelperRequired => "err_helper_required",
            Self::PrivilegedHelperDenied => "err_helper_denied",
            Self::RgbServiceMissing => "err_rgb_service_missing",
            Self::RgbAuthorizationRequired => "err_rgb_authorization_required",
            Self::ProductiveOperationFailed => "err_productive_failed",
        }
    }
}

/// Mock backend state snapshot used by the UI. Productive backends must implement the same model
/// through the documented service/socket/CLI boundary in later phases.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HardwareSnapshot {
    pub available: bool,
    pub supported: bool,
    pub fault: bool,
    pub thermal_stabilization: bool,
    pub fan_mode: FanMode,
    pub fan_profile: Option<String>,
    pub cpu_curve: [u8; 6],
    pub gpu_curve: [u8; 6],
    pub battery_profile: BatteryProfile,
    #[serde(default = "default_true")]
    pub battery_profile_known: bool,
    pub turbo_enabled: bool,
    #[serde(default = "default_true")]
    pub turbo_known: bool,
    #[serde(default = "default_true")]
    pub fan_known: bool,
    pub hibernate_available: bool,
    pub rgb_summary: Option<String>,
    pub diverged: bool,
}
pub fn default_true() -> bool {
    true
}

#[derive(Clone, Debug)]
pub struct TelemetryAvailability {
    pub cpu_temp: bool,
    pub gpu_temp: bool,
    pub cpu_usage: bool,
    pub gpu_usage: bool,
    pub fans: bool,
    pub fan_pwm: bool,
    /// Per-fan availability so a missing second sensor is not rendered as 0.
    pub fan1: bool,
    pub fan2: bool,
    pub fan1_pwm: bool,
    pub fan2_pwm: bool,
    pub battery: bool,
    pub battery_current: bool,
    pub battery_voltage: bool,
    pub battery_power: bool,
    pub ac: bool,
    pub cpu_freq: bool,
    pub cpu_power: bool,
}
impl Default for TelemetryAvailability {
    fn default() -> Self {
        Self {
            cpu_temp: true,
            gpu_temp: true,
            cpu_usage: true,
            gpu_usage: true,
            fans: true,
            fan_pwm: true,
            fan1: true,
            fan2: true,
            fan1_pwm: true,
            fan2_pwm: true,
            battery: true,
            battery_current: true,
            battery_voltage: true,
            battery_power: true,
            ac: true,
            cpu_freq: true,
            cpu_power: true,
        }
    }
}
#[derive(Clone, Debug)]
pub struct TelemetrySample {
    pub availability: TelemetryAvailability,
    pub charge_now_mah: u32,
    pub cpu_temp_c: f32,
    pub gpu_temp_c: f32,
    pub cpu_usage_pct: f32,
    pub gpu_usage_pct: f32,
    pub fan1_rpm: u32,
    pub fan2_rpm: u32,
    pub fan1_pwm_pct: u8,
    pub fan2_pwm_pct: u8,
    pub battery_pct: u8,
    pub battery_status: BatteryStatus,
    pub battery_current_ma: i32,
    pub battery_voltage_mv: u32,
    pub battery_power_w: f32,
    pub ac_online: bool,
    pub cpu_freq_mhz: u32,
    pub cpu_power_w: f32,
    pub charge_full_mah: u32,
    pub charge_design_mah: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
}
impl BatteryStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::Charging => "bat_charging",
            Self::Discharging => "bat_discharging",
            Self::Full => "bat_full",
            Self::NotCharging => "bat_not_charging",
        }
    }
}
impl TelemetrySample {
    pub fn unavailable() -> Self {
        let mut s = Self::initial();
        s.availability = TelemetryAvailability {
            cpu_temp: false,
            gpu_temp: false,
            cpu_usage: false,
            gpu_usage: false,
            fans: false,
            fan_pwm: false,
            fan1: false,
            fan2: false,
            fan1_pwm: false,
            fan2_pwm: false,
            battery: false,
            battery_current: false,
            battery_voltage: false,
            battery_power: false,
            ac: false,
            cpu_freq: false,
            cpu_power: false,
        };
        s
    }
    pub fn initial() -> Self {
        Self {
            availability: TelemetryAvailability::default(),
            charge_now_mah: 5376,
            cpu_temp_c: 54.0,
            gpu_temp_c: 46.0,
            cpu_usage_pct: 28.0,
            gpu_usage_pct: 18.0,
            fan1_rpm: 2480,
            fan2_rpm: 2460,
            fan1_pwm_pct: 42,
            fan2_pwm_pct: 41,
            battery_pct: 84,
            battery_status: BatteryStatus::Charging,
            battery_current_ma: 1020,
            battery_voltage_mv: 16300,
            battery_power_w: 16.6,
            ac_online: true,
            cpu_freq_mhz: 3850,
            cpu_power_w: 28.0,
            charge_full_mah: 5888,
            charge_design_mah: 6400,
        }
    }
    pub fn battery_health_pct(&self) -> f32 {
        if self.charge_design_mah == 0 {
            0.0
        } else {
            self.charge_full_mah as f32 * 100.0 / self.charge_design_mah as f32
        }
    }
}
