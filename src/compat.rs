// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Component-based, extensible hardware compatibility assessment.
//!
//! Read-only and passive: this module only inspects DMI identifiers and
//! world-readable sysfs metadata/descriptors. It never opens hidraw, never
//! performs EC/ACPI/WMI calls and never writes hardware state.
use crate::productive::DmiInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const REFERENCE_SYS_VENDOR: &str = "SchenkerTechnologiesGmbH";
pub const REFERENCE_PRODUCT_NAME: &str = "XMG FUSION (E24)";
pub const REFERENCE_PRODUCT_SKU: &str = "XFU15E24";
pub const REFERENCE_BOARD_VENDOR: &str = "NB02";
pub const REFERENCE_BOARD_NAME: &str = "GM5IXxA";
pub const REFERENCE_BIOS_VERSION: &str = "N.1.07A08";
pub const REFERENCE_BIOS_DATE: &str = "11/06/2024";
pub const REFERENCE_EC_FIRMWARE: &str = "1.23";

/// Board names observed in public Uniwill-related sources as candidates.
/// Only GM5IXxA has the same verified protocol evidence as the reference.
pub const KNOWN_UNIWILL_BOARDS: &[(&str, &str)] = &[
    ("GM5IXxA", "same_mainboard_family_reference_protocol_evidence"),
    ("GM6IXxB", "related_uniwill_board_candidate_unverified"),
    ("GM6IXxB_MB1", "related_uniwill_board_candidate_unverified"),
    ("GM7IXxN", "related_uniwill_board_candidate_unverified"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformStatus {
    VerifiedHardware,
    ExperimentalCompatibility,
    UnknownHardware,
}
impl PlatformStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::VerifiedHardware => "compat_status_verified",
            Self::ExperimentalCompatibility => "compat_status_experimental",
            Self::UnknownHardware => "compat_status_unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformClass {
    ReferenceVerified,
    SameModelDifferentFirmware,
    SameBoardOtherVendorModel,
    RelatedUniwillBoard,
    Unknown,
}
impl PlatformClass {
    pub fn key(self) -> &'static str {
        match self {
            Self::ReferenceVerified => "compat_class_reference",
            Self::SameModelDifferentFirmware => "compat_class_same_model_firmware",
            Self::SameBoardOtherVendorModel => "compat_class_same_board",
            Self::RelatedUniwillBoard => "compat_class_related_board",
            Self::Unknown => "compat_class_unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureKey {
    HardwareMonitoring,
    CpuPerformance,
    KeyboardRgb,
    FanControl,
    FanBoost,
    BatteryHealth,
    Suspend,
    Hibernate,
    AutomaticHardwareRestore,
}
impl FeatureKey {
    pub const ALL: [FeatureKey; 9] = [
        Self::HardwareMonitoring,
        Self::CpuPerformance,
        Self::KeyboardRgb,
        Self::FanControl,
        Self::FanBoost,
        Self::BatteryHealth,
        Self::Suspend,
        Self::Hibernate,
        Self::AutomaticHardwareRestore,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::HardwareMonitoring => "compat_feature_monitoring",
            Self::CpuPerformance => "compat_feature_cpu_performance",
            Self::KeyboardRgb => "compat_feature_keyboard_rgb",
            Self::FanControl => "compat_feature_fan_control",
            Self::FanBoost => "compat_feature_fan_boost",
            Self::BatteryHealth => "compat_feature_battery_health",
            Self::Suspend => "compat_feature_suspend",
            Self::Hibernate => "compat_feature_hibernate",
            Self::AutomaticHardwareRestore => "compat_feature_auto_restore",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureState {
    Available,
    Verified,
    ExperimentalCandidate,
    ExperimentalTested,
    Unverified,
    Unsupported,
    Restricted,
}
impl FeatureState {
    pub fn key(self) -> &'static str {
        match self {
            Self::Available => "compat_state_available",
            Self::Verified => "compat_state_verified",
            Self::ExperimentalCandidate => "compat_state_experimental_candidate",
            Self::ExperimentalTested => "compat_state_experimental_tested",
            Self::Unverified => "compat_state_unverified",
            Self::Unsupported => "compat_state_unsupported",
            Self::Restricted => "compat_state_restricted",
        }
    }
    pub fn allows_write(self) -> bool {
        matches!(
            self,
            Self::Available | Self::Verified | Self::ExperimentalCandidate | Self::ExperimentalTested
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComponentAssessment {
    pub kind: String,
    pub identifier: String,
    pub present: bool,
    pub protocol_match: bool,
    pub state: FeatureState,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub platform_status: PlatformStatus,
    pub platform_class: PlatformClass,
    pub reference_differences: Vec<String>,
    pub features: BTreeMap<String, FeatureState>,
    pub components: Vec<ComponentAssessment>,
    pub reasons: BTreeMap<String, String>,
    pub rgb_controller: Option<RgbControllerAssessment>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RgbControllerAssessment {
    pub hid_id: String,
    pub usb_id: String,
    pub usage_page: Option<u32>,
    pub feature_bytes: Vec<u16>,
    pub input_bytes: Vec<u16>,
    pub output_bytes: Vec<u16>,
    pub numbered_reports: bool,
    pub protocol_match: bool,
    pub component_id: Option<String>,
}

pub fn reference_differences(dmi: &DmiInfo) -> Vec<String> {
    let pairs = [
        ("sys_vendor", dmi.sys_vendor.as_str(), REFERENCE_SYS_VENDOR),
        ("product_name", dmi.product_name.as_str(), REFERENCE_PRODUCT_NAME),
        ("product_sku", dmi.product_sku.as_str(), REFERENCE_PRODUCT_SKU),
        ("board_vendor", dmi.board_vendor.as_str(), REFERENCE_BOARD_VENDOR),
        ("board_name", dmi.board_name.as_str(), REFERENCE_BOARD_NAME),
        ("bios_version", dmi.bios_version.as_str(), REFERENCE_BIOS_VERSION),
        ("bios_date", dmi.bios_date.as_str(), REFERENCE_BIOS_DATE),
        ("ec_firmware_release", dmi.ec_firmware.as_str(), REFERENCE_EC_FIRMWARE),
    ];
    pairs
        .iter()
        .filter(|(_, actual, expected)| actual != expected)
        .map(|(name, actual, expected)| format!("{name}: {actual:?} != {expected:?}"))
        .collect()
}

fn known_board(board_name: &str) -> Option<&'static str> {
    KNOWN_UNIWILL_BOARDS
        .iter()
        .find(|(name, _)| *name == board_name)
        .map(|(_, note)| *note)
}

pub fn classify_platform(dmi: &DmiInfo) -> (PlatformStatus, PlatformClass, Vec<String>) {
    let diffs = reference_differences(dmi);
    if diffs.is_empty() {
        return (PlatformStatus::VerifiedHardware, PlatformClass::ReferenceVerified, diffs);
    }
    let same_model = dmi.sys_vendor == REFERENCE_SYS_VENDOR
        && dmi.product_name == REFERENCE_PRODUCT_NAME;
    let same_sku = dmi.product_sku == REFERENCE_PRODUCT_SKU;
    let read_name = !dmi.product_name.is_empty() || !dmi.sys_vendor.is_empty();
    if same_model || (same_sku && dmi.board_name == REFERENCE_BOARD_NAME) {
        return (
            PlatformStatus::ExperimentalCompatibility,
            PlatformClass::SameModelDifferentFirmware,
            diffs,
        );
    }
    if dmi.board_name == REFERENCE_BOARD_NAME && read_name {
        return (
            PlatformStatus::ExperimentalCompatibility,
            PlatformClass::SameBoardOtherVendorModel,
            diffs,
        );
    }
    if known_board(&dmi.board_name).is_some() && read_name {
        return (
            PlatformStatus::ExperimentalCompatibility,
            PlatformClass::RelatedUniwillBoard,
            diffs,
        );
    }
    (
        PlatformStatus::UnknownHardware,
        PlatformClass::Unknown,
        diffs,
    )
}

fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Minimal passive HID report-descriptor parser for global report sizes and
/// main input/output/feature totals. No HID commands or device opens occur.
pub fn parse_hid_report_descriptor(bytes: &[u8]) -> (Option<u32>, Vec<u16>, Vec<u16>, Vec<u16>, bool) {
    let mut i = 0usize;
    let mut usage_page: Option<u32> = None;
    let mut report_size = 0u32;
    let mut report_count = 0u32;
    let mut report_id: u32 = 0;
    let mut numbered = false;
    let mut feature = Vec::new();
    let mut input = Vec::new();
    let mut output = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0xfe {
            // Long item: skip safely.
            if i + 2 >= bytes.len() {
                break;
            }
            let dlen = bytes[i + 1] as usize;
            i += 3 + dlen;
            continue;
        }
        let size = match b & 0x03 {
            0 => 0usize,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let kind = (b >> 2) & 0x03;
        let tag = (b >> 4) & 0x0f;
        if i + 1 + size > bytes.len() {
            break;
        }
        let mut val = 0u32;
        for k in 0..size {
            val |= (bytes[i + 1 + k] as u32) << (8 * k);
        }
        if kind == 1 {
            match tag {
                0x0 => usage_page = Some(val),
                0x7 => report_size = val,
                0x8 => {
                    report_id = val;
                    if val != 0 {
                        numbered = true;
                    }
                }
                0x9 => report_count = val,
                _ => {}
            }
        } else if kind == 0 {
            let bytes_total = ((report_size.saturating_mul(report_count)) / 8).min(u16::MAX as u32) as u16;
            match tag {
                0x8 => input.push(bytes_total),
                0x9 => output.push(bytes_total),
                0xb => feature.push(bytes_total),
                _ => {}
            }
        }
        let _ = report_id;
        i += 1 + size;
    }
    (usage_page, feature, input, output, numbered)
}

fn detect_rgb_controller() -> Option<RgbControllerAssessment> {
    let hid_root = Path::new("/sys/bus/hid/devices");
    let mut matches = Vec::new();
    let entries = fs::read_dir(hid_root).ok()?;
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        let Ok(uevent) = fs::read_to_string(dir.join("uevent")) else {
            continue;
        };
        let mut vid = None;
        let mut pid = None;
        for line in uevent.lines() {
            if let Some(v) = line.strip_prefix("HID_ID=") {
                let parts: Vec<_> = v.trim().split(':').collect();
                if parts.len() == 3 {
                    vid = u32::from_str_radix(parts[1], 16).ok();
                    pid = u32::from_str_radix(parts[2], 16).ok();
                }
            }
        }
        if vid != Some(0x048d) || pid != Some(0x600b) {
            continue;
        }
        let Ok(desc) = fs::read(dir.join("report_descriptor")) else {
            matches.push(RgbControllerAssessment {
                hid_id: dir.file_name().unwrap_or_default().to_string_lossy().to_string(),
                usb_id: "048d:600b".into(),
                usage_page: None,
                feature_bytes: vec![],
                input_bytes: vec![],
                output_bytes: vec![],
                numbered_reports: false,
                protocol_match: false,
                component_id: None,
            });
            continue;
        };
        let (usage_page, feature, input, output, numbered) = parse_hid_report_descriptor(&desc);
        let protocol_match = usage_page == Some(0xff03)
            && !numbered
            && feature == vec![8]
            && input == vec![64]
            && output == vec![64];
        // Non-cryptographic public component fingerprint used only to bind
        // same-boot consent; no serial numbers/UUIDs are read or exported.
        let mut fnv: u64 = 0xcbf29ce484222325;
        for b in desc.iter().copied().chain([0xff, 0x03, 8, 64, 64]) {
            fnv ^= b as u64;
            fnv = fnv.wrapping_mul(0x100000001b3);
        }
        let component_id = if protocol_match {
            Some(format!("{}:{:016x}", dir.file_name().unwrap_or_default().to_string_lossy(), fnv))
        } else {
            None
        };
        matches.push(RgbControllerAssessment {
            hid_id: dir.file_name().unwrap_or_default().to_string_lossy().to_string(),
            usb_id: "048d:600b".into(),
            usage_page,
            feature_bytes: feature,
            input_bytes: input,
            output_bytes: output,
            numbered_reports: numbered,
            protocol_match,
            component_id,
        });
    }
    if matches.len() == 1 {
        matches.into_iter().next()
    } else if matches.is_empty() {
        None
    } else {
        // Ambiguous controllers fail component compatibility.
        let mut first = matches.remove(0);
        first.protocol_match = false;
        first.component_id = None;
        Some(first)
    }
}

fn hwmon_present() -> bool {
    fs::read_dir("/sys/class/hwmon")
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

fn cpu_perf_present() -> bool {
    Path::new("/sys/devices/system/cpu/intel_pstate/no_turbo").is_file()
        || Path::new("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").is_file()
}

fn suspend_available() -> bool {
    read_trim("/sys/power/state")
        .map(|s| s.split_whitespace().any(|t| t == "mem"))
        .unwrap_or(false)
}

fn hibernate_kernel_available() -> bool {
    read_trim("/sys/power/state")
        .map(|s| s.split_whitespace().any(|t| t == "disk"))
        .unwrap_or(false)
}

pub fn assess(dmi: &DmiInfo) -> CompatibilityReport {
    let (platform_status, platform_class, reference_differences) = classify_platform(dmi);
    let verified = platform_status == PlatformStatus::VerifiedHardware;
    let rgb = detect_rgb_controller();
    let rgb_match = rgb.as_ref().is_some_and(|r| r.protocol_match);
    let monitoring = hwmon_present();
    let cpu_perf = cpu_perf_present();
    let suspend = suspend_available();
    let hibernate_kernel = hibernate_kernel_available();

    let mut features: BTreeMap<String, FeatureState> = BTreeMap::new();
    let mut reasons: BTreeMap<String, String> = BTreeMap::new();
    let set = |features: &mut BTreeMap<String, FeatureState>,
               reasons: &mut BTreeMap<String, String>,
               key: FeatureKey,
               state: FeatureState,
               reason: &str| {
        features.insert(key.key().to_string(), state);
        if !reason.is_empty() {
            reasons.insert(key.key().to_string(), reason.to_string());
        }
    };
    set(
        &mut features,
        &mut reasons,
        FeatureKey::HardwareMonitoring,
        if monitoring { FeatureState::Available } else { FeatureState::Unsupported },
        if monitoring { "standard hwmon interface detected" } else { "no hwmon interface detected" },
    );
    set(
        &mut features,
        &mut reasons,
        FeatureKey::CpuPerformance,
        if cpu_perf { FeatureState::Available } else { FeatureState::Unsupported },
        if cpu_perf { "standard intel_pstate/cpufreq interface detected" } else { "no supported CPU performance interface detected" },
    );
    set(
        &mut features,
        &mut reasons,
        FeatureKey::Suspend,
        if suspend { FeatureState::Available } else { FeatureState::Unsupported },
        if suspend { "kernel advertises mem sleep state" } else { "kernel does not advertise mem sleep state" },
    );
    set(
        &mut features,
        &mut reasons,
        FeatureKey::Hibernate,
        if hibernate_kernel { FeatureState::Available } else { FeatureState::Unsupported },
        if hibernate_kernel { "kernel advertises disk sleep state; configuration checked separately" } else { "kernel does not advertise disk sleep state" },
    );
    let rgb_state = if verified {
        if rgb.is_some() { FeatureState::Verified } else { FeatureState::Unsupported }
    } else if rgb_match {
        FeatureState::ExperimentalCandidate
    } else {
        FeatureState::Unverified
    };
    let rgb_reason = if verified {
        if rgb.is_some() { "verified reference ITE controller" } else { "no ITE controller detected" }
    } else if rgb_match {
        "ITE 048d:600b HID report descriptor matches verified reference protocol; explicit experimental test required"
    } else if rgb.is_some() {
        "ITE 048d:600b present but HID report descriptor does not match the verified protocol"
    } else {
        "no compatible ITE 048d:600b controller detected"
    };
    set(&mut features, &mut reasons, FeatureKey::KeyboardRgb, rgb_state, rgb_reason);

    for (key, label) in [
        (FeatureKey::FanControl, "fan control"),
        (FeatureKey::FanBoost, "fan boost"),
        (FeatureKey::BatteryHealth, "battery health"),
    ] {
        let state = if verified { FeatureState::Verified } else { FeatureState::Unverified };
        let reason = if verified {
            "physically verified reference XMG FUSION (E24) EC protocol"
        } else {
            "EC register semantics/hardware ownership not sufficiently proven for this platform/firmware; active experimental EC tests not yet enabled"
        };
        set(&mut features, &mut reasons, key, state, reason);
        let _ = label;
    }
    let restore_state = if verified { FeatureState::Verified } else { FeatureState::Restricted };
    let restore_reason = if verified {
        "qualified reference profile lifecycle restore"
    } else {
        "automatic hardware profile restore is disabled for experimental/unverified features"
    };
    set(
        &mut features,
        &mut reasons,
        FeatureKey::AutomaticHardwareRestore,
        restore_state,
        restore_reason,
    );

    let mut components = Vec::new();
    components.push(ComponentAssessment {
        kind: "platform_dmi".into(),
        identifier: format!("{} {} / {} {} / {} {}", dmi.sys_vendor, dmi.product_name,
            dmi.board_vendor, dmi.board_name, dmi.bios_version, dmi.ec_firmware),
        present: !dmi.product_name.is_empty() || !dmi.board_name.is_empty(),
        protocol_match: verified,
        state: if verified { FeatureState::Verified } else { FeatureState::ExperimentalCandidate },
        detail: format!("{} reference differences", reference_differences.len()),
    });
    components.push(ComponentAssessment {
        kind: "cpu_performance".into(),
        identifier: "intel_pstate/cpufreq".into(),
        present: cpu_perf,
        protocol_match: cpu_perf,
        state: if cpu_perf { FeatureState::Available } else { FeatureState::Unsupported },
        detail: "standard Linux CPU performance interface".into(),
    });
    components.push(ComponentAssessment {
        kind: "hardware_monitoring".into(),
        identifier: "hwmon".into(),
        present: monitoring,
        protocol_match: monitoring,
        state: if monitoring { FeatureState::Available } else { FeatureState::Unsupported },
        detail: "standard Linux hwmon telemetry".into(),
    });
    components.push(ComponentAssessment {
        kind: "keyboard_rgb".into(),
        identifier: rgb.as_ref().map(|r| format!("{} {}", r.hid_id, r.usb_id))
            .unwrap_or_else(|| "none".into()),
        present: rgb.is_some(),
        protocol_match: rgb_match,
        state: rgb_state,
        detail: rgb_reason.into(),
    });
    components.push(ComponentAssessment {
        kind: "ec_fan_battery".into(),
        identifier: format!("{} / EC {}", dmi.board_name, dmi.ec_firmware),
        present: !dmi.board_name.is_empty(),
        protocol_match: verified,
        state: if verified { FeatureState::Verified } else { FeatureState::Unverified },
        detail: "EC fan/battery protocols remain restricted to physically verified reference configuration".into(),
    });
    CompatibilityReport {
        platform_status,
        platform_class,
        reference_differences,
        features,
        components,
        reasons,
        rgb_controller: rgb,
    }
}

impl CompatibilityReport {
    pub fn feature_state(&self, feature: FeatureKey) -> FeatureState {
        self.features
            .get(feature.key())
            .copied()
            .unwrap_or(FeatureState::Unverified)
    }
    pub fn feature_reason(&self, feature: FeatureKey) -> &str {
        self.reasons.get(feature.key()).map(String::as_str).unwrap_or("")
    }
    pub fn rgb_experimental(&self) -> bool {
        matches!(
            self.feature_state(FeatureKey::KeyboardRgb),
            FeatureState::ExperimentalCandidate | FeatureState::ExperimentalTested
        )
    }
    pub fn feature_allows_write(&self, feature: FeatureKey) -> bool {
        self.feature_state(feature).allows_write()
    }
    pub fn application_available(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_dmi() -> DmiInfo {
        DmiInfo {
            sys_vendor: REFERENCE_SYS_VENDOR.into(),
            product_name: REFERENCE_PRODUCT_NAME.into(),
            product_sku: REFERENCE_PRODUCT_SKU.into(),
            board_vendor: REFERENCE_BOARD_VENDOR.into(),
            board_name: REFERENCE_BOARD_NAME.into(),
            bios_version: REFERENCE_BIOS_VERSION.into(),
            bios_date: REFERENCE_BIOS_DATE.into(),
            ec_firmware: REFERENCE_EC_FIRMWARE.into(),
        }
    }

    #[test]
    fn classifies_reference_variants_and_unknown() {
        assert_eq!(classify_platform(&ref_dmi()).0, PlatformStatus::VerifiedHardware);
        let mut different_bios = ref_dmi();
        different_bios.bios_version = "N.1.07A09".into();
        assert_eq!(
            classify_platform(&different_bios),
            (PlatformStatus::ExperimentalCompatibility,
             PlatformClass::SameModelDifferentFirmware,
             vec!["bios_version: \"N.1.07A09\" != \"N.1.07A08\"".into()])
        );
        let mut tuxedo = ref_dmi();
        tuxedo.sys_vendor = "TUXEDO".into();
        tuxedo.product_name = "TUXEDO Stellaris Slim 15 Gen6 Intel".into();
        tuxedo.product_sku = "TUX15".into();
        assert_eq!(classify_platform(&tuxedo).1, PlatformClass::SameBoardOtherVendorModel);
        let related = DmiInfo {
            sys_vendor: "TUXEDO".into(),
            product_name: "Stellaris 16 Gen6 Intel".into(),
            product_sku: "".into(),
            board_vendor: "NB02".into(),
            board_name: "GM6IXxB".into(),
            ..Default::default()
        };
        assert_eq!(classify_platform(&related).1, PlatformClass::RelatedUniwillBoard);
        let unknown = DmiInfo {
            sys_vendor: "Other".into(),
            product_name: "Laptop".into(),
            board_name: "XYZ".into(),
            ..Default::default()
        };
        assert_eq!(classify_platform(&unknown).0, PlatformStatus::UnknownHardware);
    }

    #[test]
    fn feature_states_are_component_scoped_not_globally_locked() {
        let reference = assess(&ref_dmi());
        assert_eq!(reference.platform_status, PlatformStatus::VerifiedHardware);
        assert_eq!(reference.feature_state(FeatureKey::FanControl), FeatureState::Verified);
        assert_eq!(reference.feature_state(FeatureKey::BatteryHealth), FeatureState::Verified);
        assert_eq!(reference.feature_state(FeatureKey::AutomaticHardwareRestore), FeatureState::Verified);

        let unknown_dmi = DmiInfo {
            sys_vendor: "Other".into(),
            product_name: "Unrelated Laptop".into(),
            board_name: "XYZ".into(),
            ..Default::default()
        };
        let unknown = assess(&unknown_dmi);
        assert_eq!(unknown.platform_status, PlatformStatus::UnknownHardware);
        assert_eq!(unknown.feature_state(FeatureKey::FanControl), FeatureState::Unverified);
        assert_eq!(unknown.feature_state(FeatureKey::FanBoost), FeatureState::Unverified);
        assert_eq!(unknown.feature_state(FeatureKey::BatteryHealth), FeatureState::Unverified);
        assert_eq!(unknown.feature_state(FeatureKey::AutomaticHardwareRestore), FeatureState::Restricted);
        // RGB capability is assessed independently from the notebook DMI.
        assert!(matches!(
            unknown.feature_state(FeatureKey::KeyboardRgb),
            FeatureState::ExperimentalCandidate | FeatureState::Unverified | FeatureState::Unsupported
        ));
        assert!(!unknown.feature_reason(FeatureKey::KeyboardRgb).is_empty());
    }

    #[test]
    fn parses_reference_and_mismatched_hid_descriptor() {
        // Small synthetic descriptor: usage page FF03, feature 8, input 64,
        // output 64, unnumbered.
        let desc = [0x06, 0x03, 0xFF, 0x09, 0x01, 0xA1, 0x01,
                    0x75, 0x08, 0x95, 0x08, 0xB1, 0x02,
                    0x75, 0x08, 0x95, 0x40, 0x81, 0x02,
                    0x75, 0x08, 0x95, 0x40, 0x91, 0x02, 0xC0];
        let p = parse_hid_report_descriptor(&desc);
        assert_eq!(p.0, Some(0xff03));
        assert_eq!(p.1, vec![8]);
        assert_eq!(p.2, vec![64]);
        assert_eq!(p.3, vec![64]);
        assert!(!p.4);
        let wrong = [0x06, 0x00, 0xFF, 0x75, 0x08, 0x95, 0x08, 0xB1, 0x02];
        let w = parse_hid_report_descriptor(&wrong);
        assert_ne!(w.0, Some(0xff03));
    }
}
