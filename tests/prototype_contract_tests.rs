// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Contract checks for the mock UI and shared application contracts.
use lcc::i18n::{DE, EN, t, tf};
use lcc::keyboard_layout::KEYS;
use lcc::mock::{HardwareRequest, MockBackend};
use lcc::model::*;

#[test]
fn all_navigation_pages_have_title_subtitle_and_icon() {
    assert_eq!(Page::ALL.len(), 8);
    for lang in [Language::En, Language::De] {
        for page in Page::ALL {
            assert!(!t(lang, &format!("nav_{}", page.key())).starts_with('?'));
            assert!(!t(lang, &format!("sub_{}", page.key())).starts_with('?'));
            assert!(!page.icon().is_empty());
        }
    }
    assert_eq!(Page::ALL.iter().filter(|p| p.is_device()).count(), 5);
    assert_eq!(Page::ALL.iter().filter(|p| !p.is_device()).count(), 3);
}

#[test]
fn every_enum_localization_key_exists_in_both_languages() {
    let mut keys: Vec<&'static str> = Vec::new();
    keys.extend(Scenario::ALL.iter().map(|s| s.key()));
    keys.extend(
        BatteryProfile::ALL
            .iter()
            .flat_map(|p| [p.key(), p.desc_key()]),
    );
    keys.extend(FanMode::ALL.iter().flat_map(|m| [m.key(), m.desc_key()]));
    keys.extend(RgbEffect::ALL.iter().map(|e| e.key()));
    keys.extend(MusicVisualization::iter().map(|m| m.label_key()));
    keys.extend([
        TemperatureUnit::Celsius.key(),
        TemperatureUnit::Fahrenheit.key(),
        CloseBehavior::Quit.key(),
        CloseBehavior::Minimize.key(),
        HibernateBehavior::Never.key(),
        HibernateBehavior::RestoreAfterResume.key(),
        HibernateBehavior::Ask.key(),
    ]);
    keys.extend(
        [
            CapabilityStatus::Supported,
            CapabilityStatus::PhysicallyQualified,
            CapabilityStatus::OfflineQualified,
            CapabilityStatus::Experimental,
            CapabilityStatus::TemporarilyUnavailable,
            CapabilityStatus::Unsupported,
            CapabilityStatus::Unknown,
            CapabilityStatus::ActivationBlocked,
        ]
        .iter()
        .map(|s| s.key()),
    );
    for k in keys {
        for lang in [Language::En, Language::De] {
            assert_ne!(t(lang, k), "?", "missing translation key {k}");
        }
    }
}

#[test]
fn localization_tables_are_complete_and_template_helpers_work() {
    assert_eq!(EN.len(), DE.len());
    assert!(EN.len() > 400);
    assert_eq!(tf(Language::En, "keys_selected", &["7"]), "7 keys selected");
    assert_eq!(
        tf(Language::De, "keys_selected", &["7"]),
        "7 Tasten ausgewählt"
    );
    assert_eq!(
        tf(Language::En, "validation_failed", &["demo"]),
        "Preview validation failed: demo"
    );
}

#[test]
fn mock_backend_covers_all_required_scenarios() {
    assert_eq!(Scenario::ALL.len(), 6);
    // normal: operations succeed and update snapshot
    let mut b = MockBackend::new(Scenario::Normal);
    assert!(
        b.execute(HardwareRequest::ApplyFan {
            mode: FanMode::NativeCurve,
            profile_name: Some("Balanced".into()),
            temps: CURVE_TEMPS,
            gpu_temps: CURVE_GPU_TEMPS,
            cpu_curve: [20, 30, 45, 65, 85, 100],
            gpu_curve: [20, 28, 42, 60, 80, 100]
        })
        .is_ok()
    );
    assert_eq!(b.snapshot.fan_mode, FanMode::NativeCurve);
    assert_eq!(b.snapshot.fan_profile.as_deref(), Some("Balanced"));
    assert!(
        b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Eco))
            .is_ok()
    );
    assert_eq!(b.snapshot.battery_profile, BatteryProfile::Eco);
    assert!(
        b.execute(HardwareRequest::ApplyRgb {
            profile: "Fusion".into(),
            effect: RgbEffect::Music,
            use_preview: true
        })
        .is_ok()
    );
    let mut b = MockBackend::new(Scenario::HardwareUnavailable);
    assert!(!b.telemetry_available());
    assert_eq!(
        b.execute(HardwareRequest::SetTurbo(false)).unwrap_err(),
        BackendError::HardwareUnavailable
    );
    let mut b = MockBackend::new(Scenario::UnsupportedHardware);
    assert_eq!(
        b.execute(HardwareRequest::RestoreFanAutomatic).unwrap_err(),
        BackendError::UnsupportedHardware
    );
    let mut b = MockBackend::new(Scenario::FaultDetected);
    assert!(b.snapshot.fault);
    assert_eq!(
        b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Balanced))
            .unwrap_err(),
        BackendError::FaultDetected
    );
    // thermal stabilization: fan writes refused, battery still allowed, safe restore allowed
    let mut b = MockBackend::new(Scenario::ThermalStabilization);
    assert_eq!(
        b.execute(HardwareRequest::ApplyFan {
            mode: FanMode::NativeCurve,
            profile_name: None,
            temps: CURVE_TEMPS,
            gpu_temps: CURVE_GPU_TEMPS,
            cpu_curve: [20, 30, 45, 65, 85, 100],
            gpu_curve: [20, 28, 42, 60, 80, 100]
        })
        .unwrap_err(),
        BackendError::ThermalStabilization
    );
    assert!(
        b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Balanced))
            .is_ok()
    );
    assert!(b.execute(HardwareRequest::RestoreFanAutomatic).is_ok());
    // diverged -> marked and resolved by successful apply
    let mut b = MockBackend::new(Scenario::DivergedProfile);
    assert!(b.snapshot.diverged);
    assert!(
        b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Balanced))
            .is_ok()
    );
    assert!(!b.snapshot.diverged);
}

#[test]
fn battery_page_model_has_no_custom_threshold_and_all_three_profiles_qualified() {
    let caps = capability_matrix();
    for key in [
        "battery_health_high_capacity",
        "battery_health_balanced",
        "battery_health_eco",
        "battery_health_native_profiles",
    ] {
        assert_eq!(
            caps.iter().find(|c| c.key == key).unwrap().status,
            CapabilityStatus::PhysicallyQualified,
            "{key}"
        );
    }
    assert_eq!(
        caps.iter()
            .find(|c| c.key == "battery_health_standard_thresholds")
            .unwrap()
            .status,
        CapabilityStatus::Unsupported
    );
    assert_eq!(
        caps.iter()
            .find(|c| c.key == "battery_health_custom_percentage_limit")
            .unwrap()
            .status,
        CapabilityStatus::ActivationBlocked
    );
    assert_eq!(
        caps.iter()
            .find(|c| c.key == "battery_health_full_charge_algorithm")
            .unwrap()
            .status,
        CapabilityStatus::Unknown
    );
    assert_eq!(
        caps.iter()
            .find(|c| c.key == "battery_temperature_numeric")
            .unwrap()
            .status,
        CapabilityStatus::Unsupported
    );
    let source = include_str!("../src/app.rs");
    assert!(!source.contains("set_threshold"));
    assert!(!source.contains("charge_control_end_threshold"));
}

#[test]
fn battery_ui_selection_is_temporary_and_only_commit_on_success() {
    let mut ui = BatteryUiState::new(
        BatteryProfile::HighCapacity,
        BatteryProfile::HighCapacity,
        true,
    );
    assert!(!ui.apply_needed());
    ui.select(BatteryProfile::Eco);
    // Selection changes only temporary state; saved/applied stay unchanged.
    assert_eq!(ui.selected, BatteryProfile::Eco);
    assert_eq!(ui.saved, BatteryProfile::HighCapacity);
    assert_eq!(ui.applied, BatteryProfile::HighCapacity);
    assert!(ui.apply_needed());
    // Failed hardware apply: no save/apply state change, selection remains.
    assert_eq!(ui.selected, BatteryProfile::Eco);
    assert_eq!(ui.saved, BatteryProfile::HighCapacity);
    assert_eq!(ui.applied, BatteryProfile::HighCapacity);
    assert!(ui.apply_needed());
    // Successful verified apply commits saved + applied state and disables Apply.
    ui.commit_success();
    assert_eq!(ui.saved, BatteryProfile::Eco);
    assert_eq!(ui.applied, BatteryProfile::Eco);
    assert!(ui.applied_known);
    assert!(!ui.apply_needed());
    // Leaving the page discards unapplied selection back to saved state.
    ui.select(BatteryProfile::Balanced);
    assert!(ui.apply_needed());
    ui.discard_unapplied();
    assert_eq!(ui.selected, BatteryProfile::Eco);
    assert_eq!(ui.saved, BatteryProfile::Eco);
    assert!(!ui.apply_needed());
    // Unknown hardware or hardware mismatch requires Apply.
    ui.sync_applied(BatteryProfile::Eco, false);
    assert!(ui.apply_needed());
    ui.sync_applied(BatteryProfile::Balanced, true);
    assert!(ui.apply_needed());
    ui.sync_applied(BatteryProfile::Eco, true);
    assert!(!ui.apply_needed());
    let app = include_str!("../src/app.rs");
    let sel_body = app
        .split("fn select_battery_profile(")
        .nth(1)
        .unwrap()
        .split("fn apply_battery_profile(")
        .next()
        .unwrap();
    assert!(!sel_body.contains("save_cfg"));
    assert!(!sel_body.contains("saved_battery_profile"));
    assert!(sel_body.contains("battery_ui.select"));
    let apply_body = app
        .split("fn apply_battery_profile(")
        .nth(1)
        .unwrap()
        .split("fn restore_battery_default(")
        .next()
        .unwrap();
    assert!(apply_body.contains("self.battery_ui.selected"));
    assert!(app.contains("self.can_request_write() && self.battery_ui.apply_needed()"));
}

#[test]
fn capability_matrix_labels_and_statuses_are_localized_and_clean() {
    let caps = capability_matrix();
    assert!(caps.iter().any(|c| c.key == "fan_boost_native"));
    for c in &caps {
        for lang in [Language::En, Language::De] {
            let label = t(lang, &c.key);
            assert_ne!(label, "?", "missing capability label key {}", c.key);
            assert!(!label.trim().is_empty());
            let status = t(lang, c.status.display_label_key());
            assert_ne!(status, "?", "missing status label for {:?}", c.status);
            assert!(matches!(
                status,
                "Supported"
                    | "Not supported"
                    | "Experimental"
                    | "Unknown"
                    | "Unterstützt"
                    | "Nicht unterstützt"
                    | "Experimentell"
                    | "Unbekannt"
            ));
            let detail = t(lang, &c.detail_key);
            assert_ne!(detail, "?", "missing capability detail {}", c.detail_key);
            let low = detail.to_lowercase();
            for forbidden in [
                "phase",
                "0x",
                "split",
                "ownership",
                "qualified",
                "unknown",
                "observed",
                "mock",
                "prototype",
                "unbekannt",
                "qualifiziert",
            ] {
                assert!(
                    !low.contains(forbidden),
                    "capability detail {} contains forbidden term {forbidden:?}: {detail}",
                    c.detail_key
                );
            }
            // Avoid substring false positive ("firmware" contains "rmw"); check token only.
            assert!(
                !low.split(|ch: char| !ch.is_ascii_alphanumeric())
                    .any(|w| w == "rmw"),
                "capability detail {} contains internal RMW term: {detail}",
                c.detail_key
            );
        }
    }
}

#[test]
fn battery_profile_descriptions_are_user_friendly_in_both_languages() {
    for lang in [Language::En, Language::De] {
        for p in BatteryProfile::ALL {
            let desc = t(lang, p.desc_key());
            assert_ne!(desc, "?");
            let low = desc.to_lowercase();
            for forbidden in [
                "qualified",
                "unknown",
                "observed",
                "phase",
                "80 %",
                "80%",
                "0.3",
                "0,3",
                "unbekannt",
                "qualifiziert",
                "beobachtet",
            ] {
                assert!(
                    !low.contains(forbidden),
                    "battery desc {} contains {forbidden:?}: {desc}",
                    p.desc_key()
                );
            }
        }
    }
}

#[test]
fn all_literal_translation_keys_used_in_app_exist_and_resolve() {
    let app = include_str!("../src/app.rs");
    let mut keys: Vec<&str> = Vec::new();
    for marker in [
        "t(lang, \"",
        "tf(lang, \"",
        "t(Language::En, \"",
        "set_status(\"",
        "metric_desc(\"",
        "note_key(\"",
        "section_title(lang, \"",
        "row(lang, \"",
        "metric_card(lang, \"",
        "live_row(\"",
        "kv(\"",
    ] {
        let mut rest = app;
        while let Some(idx) = rest.find(marker) {
            let after = &rest[idx + marker.len()..];
            let end = after.find('"').unwrap_or(0);
            let k = &after[..end];
            if !k.is_empty()
                && k.chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
            {
                keys.push(k);
            }
            rest = &after[end..];
        }
    }
    keys.sort_unstable();
    keys.dedup();
    assert!(
        keys.len() > 100,
        "unexpectedly few literal keys: {}",
        keys.len()
    );
    for k in keys {
        for lang in [Language::En, Language::De] {
            let v = t(lang, k);
            assert_ne!(v, "?", "missing/unresolvable translation key {k}");
            assert!(!v.trim().is_empty(), "empty translation for {k}");
        }
    }
}

#[test]
fn german_keyboard_reference_layout_has_expected_geometry_and_labels() {
    assert_eq!(KEYS.len(), 102);
    for id in [
        "KeyQ",
        "KeyW",
        "KeyE",
        "KeyR",
        "KeyT",
        "KeyZ",
        "KeyU",
        "KeyI",
        "KeyO",
        "KeyP",
        "BracketLeft",
        "BracketRight",
    ] {
        assert!(KEYS.iter().any(|k| k.id == id), "{id}");
    }
    let by = |id: &str| KEYS.iter().find(|k| k.id == id).unwrap();
    assert_eq!(by("KeyY").label, "Z");
    assert_eq!(by("KeyZ").label, "Y");
    assert_eq!(by("Minus").label, "ß");
    assert_eq!(by("BracketLeft").label, "Ü");
    assert_eq!(by("Semicolon").label, "Ö");
    assert_eq!(by("Quote").label, "Ä");
    assert_eq!(by("Enter").w, 1.5);
    assert_eq!(by("Enter").h, 2.0);
    assert_eq!(by("Space").w, 5.25);
}

#[test]
fn rgb_effects_match_canonical_protocol_table() {
    let all = RgbEffect::ALL;
    assert_eq!(all.len(), 13); // 12 native hardware effects + UserMode
    assert!(!RgbEffect::Music.supports_speed());
    assert!(!RgbEffect::Gaming.supports_speed());
    assert!(RgbEffect::Wave.supports_speed());
    assert_eq!(RgbEffect::Single.slots(), 1);
    assert_eq!(RgbEffect::Gaming.slots(), 4);
    assert_eq!(RgbEffect::Music.slots(), 0);
    assert_eq!(RgbEffect::UserMode.slots(), 126);
    assert_eq!(RgbEffect::Breathing.slots(), 7);
    assert!(matches!(
        RgbEffect::Wave.direction_options(),
        lcc::model::DirectionKind::Wave
    ));
}

#[test]
fn fan_curve_mock_validator_rejects_invalid_values() {
    assert!(curve_validation(&CURVE_TEMPS, &[20, 30, 45, 65, 85, 100]).is_ok());
    assert_eq!(
        curve_validation(&CURVE_TEMPS, &[20, 30, 45, 40, 85, 100]),
        Err("curve_err_monotonic")
    );
    assert_eq!(
        curve_validation(&CURVE_TEMPS, &[70, 70, 80, 90, 95, 100]),
        Err("curve_err_low_start")
    );
    assert_eq!(
        curve_validation(&[40, 50, 50, 70, 80, 90], &[20, 30, 45, 65, 85, 100]),
        Err("curve_err_temps")
    );
}

#[test]
fn mock_source_contains_no_privileged_or_hardware_interfaces() {
    for src in [
        include_str!("../src/app.rs"),
        include_str!("../src/mock.rs"),
        include_str!("../src/config.rs"),
        include_str!("../src/main.rs"),
    ] {
        for forbidden in [
            "/dev/ec",
            "/dev/hidraw",
            "modprobe",
            "rmmod",
            "systemctl",
            "ecrw",
            "/sys/kernel/xmg",
        ] {
            assert!(
                !src.contains(forbidden),
                "forbidden hardware access marker: {forbidden}"
            );
        }
    }
}

#[test]
fn fan_curve_endpoint_rules_and_legacy_profile_migration() {
    use lcc::config::sanitize_config;
    use lcc::fan_curve::*;
    use lcc::model::{AppConfig, FanProfile};

    // Mandatory 100% endpoint, CPU max 90 C, GPU max 85 C.
    assert!(validate_cpu_temps(&[48, 55, 62, 70, 80, 90]).is_ok());
    assert!(validate_gpu_temps(&[48, 55, 62, 70, 80, 85]).is_ok());
    assert_eq!(
        validate_cpu_temps(&[48, 55, 62, 70, 80, 91]),
        Err("curve_err_endpoint_temp")
    );
    assert_eq!(
        validate_gpu_temps(&[48, 55, 62, 70, 80, 86]),
        Err("curve_err_gpu_endpoint_temp")
    );
    assert!(
        validate_productive_curves(&[25, 30, 38, 50, 68, 100], &[25, 28, 35, 47, 65, 100]).is_ok()
    );
    assert_eq!(
        validate_productive_curves(&[25, 30, 38, 50, 68, 99], &[25, 28, 35, 47, 65, 100]),
        Err("curve_err_endpoint_duty")
    );
    assert!(
        build_native_curve(
            &[48, 55, 62, 70, 80, 90],
            &[48, 55, 62, 70, 80, 85],
            &[25, 30, 38, 50, 68, 100],
            &[25, 28, 35, 47, 65, 100],
            2
        )
        .is_ok()
    );
    assert!(
        build_native_curve(
            &[48, 52, 62, 69, 80, 90],
            &[48, 55, 62, 70, 80, 84],
            &[25, 47, 55, 65, 73, 100],
            &[25, 28, 35, 47, 65, 100],
            2
        )
        .is_ok()
    );

    // Legacy shared-temperature 90 C profile is migrated conservatively only
    // for the GPU endpoint (85 C); CPU temps and both duty curves are unchanged.
    let legacy = FanProfile {
        name: "Legacy".into(),
        temps: [48, 52, 62, 69, 80, 90],
        gpu_temps: None,
        cpu_curve: [25, 47, 55, 65, 73, 100],
        gpu_curve: [25, 28, 35, 47, 65, 100],
        hysteresis_up: 3,
        hysteresis_down: 2,
        linked_power_profile: None,
    };
    assert!(legacy.validation_error().is_some());
    let cfg = AppConfig {
        fan_profiles: vec![legacy.clone()],
        ..Default::default()
    };
    let sanitized = sanitize_config(cfg);
    let migrated = &sanitized.fan_profiles[0];
    assert_eq!(migrated.temps, legacy.temps);
    assert_eq!(migrated.cpu_curve, legacy.cpu_curve);
    assert_eq!(migrated.gpu_curve, legacy.gpu_curve);
    assert_eq!(migrated.effective_gpu_temps(), [48, 52, 62, 69, 80, 85]);
    assert!(migrated.validation_error().is_none());
    assert!(!sanitized.migration_notices.is_empty());
    // Already-valid custom 84 C profile stays byte-for-byte untouched.
    let mut valid = legacy.clone();
    valid.name = "Custom".into();
    valid.temps = [48, 55, 62, 70, 80, 84];
    let cfg2 = AppConfig {
        fan_profiles: vec![valid.clone()],
        ..Default::default()
    };
    let sanitized2 = sanitize_config(cfg2);
    let kept = &sanitized2.fan_profiles[0];
    assert_eq!(kept.temps, valid.temps);
    assert_eq!(kept.gpu_temps, None);
    assert_eq!(kept.cpu_curve, valid.cpu_curve);
    assert_eq!(kept.gpu_curve, valid.gpu_curve);
    assert!(sanitized2.migration_notices.is_empty());
    // Invalid endpoint duty is not silently fixed or accepted.
    let mut invalid = legacy.clone();
    invalid.cpu_curve[5] = 95;
    let cfg3 = AppConfig {
        fan_profiles: vec![invalid],
        ..Default::default()
    };
    let sanitized3 = sanitize_config(cfg3);
    assert!(sanitized3.fan_profiles[0].validation_error().is_some());
}

#[test]
fn curve_endpoint_ui_thermal_status_and_autostart_contracts_are_wired() {
    let app = include_str!("../src/app.rs");
    assert!(app.contains("editor_gpu_temps"));
    assert!(app.contains("MAX_GPU_END_TEMP_C"));
    assert!(app.contains("if i == 5"));
    assert!(app.contains("crate::fan_curve::END_DUTY_PCT"));
    assert!(app.contains("thermal_safety_notice_key"));
    let helper = include_str!("../helper/lcc-helper.py");
    assert!(helper.contains("_validate_custom_fan_table"));
    assert!(helper.contains("endpoint temperature exceeds"));
    let service = include_str!("../runtime/tools/fan_lifecycle/xmg_fan_service.py");
    assert!(service.contains("THERMAL_TEMPORARY_RECOVERY_QUALIFIED = True"));
    assert!(service.contains("def _handle_thermal_hazard("));
    assert!(service.contains("def _tick_thermal_pending("));
    assert!(service.contains("return_threshold_c"));
    let kernel = include_str!("../runtime/tools/p2a_ownership/p2d_fan_table_state.h");
    assert!(kernel.contains("p2d_native_curve_endpoint_validate"));
    assert!(kernel.contains("P2D_CUSTOM_CPU_END_MAX_TEMP_C"));
    assert!(kernel.contains("P2D_CUSTOM_GPU_END_MAX_TEMP_C"));
    assert_eq!(
        t(Language::En, "thermal_safety_temporary"),
        "Thermal protection active · Fan profile temporarily suspended"
    );
    assert_eq!(
        t(Language::En, "thermal_safety_fallback"),
        "Thermal protection active · Firmware Automatic – safety fallback"
    );
    assert_eq!(
        t(Language::De, "thermal_safety_temporary"),
        "Thermoschutz aktiv · Lüfterprofil vorübergehend ausgesetzt"
    );
    assert_eq!(
        t(Language::De, "thermal_safety_fallback"),
        "Thermoschutz aktiv · Firmware-Automatik – Sicherheitsmodus"
    );
    for lang in [Language::En, Language::De] {
        for key in [
            "curve_err_endpoint_duty",
            "curve_err_endpoint_temp",
            "curve_err_gpu_endpoint_temp",
        ] {
            let v = t(lang, key);
            assert_ne!(v, "?", "missing {key}");
        }
    }
}


#[test]
fn applied_custom_fan_curve_persists_and_roundtrips_through_native_table() {
    use lcc::fan_curve;
    let cpu_t = [48, 56, 63, 68, 78, 90];
    let gpu_t = [48, 55, 62, 70, 80, 85];
    let cpu = [25, 49, 61, 65, 78, 100];
    let gpu = [25, 28, 35, 47, 65, 100];
    let table = fan_curve::build_native_curve(&cpu_t, &gpu_t, &cpu, &gpu, 2).unwrap();
    let decoded = fan_curve::decode_native_curve(&table).unwrap();
    assert_eq!(decoded.temps, [cpu_t, gpu_t]);
    assert_eq!(decoded.curves, [cpu, gpu]);
    assert_eq!(decoded.hysteresis_down, 2);
    let cfg = AppConfig {
        custom_fan_profile: Some(FanProfile {
            name: "Custom".into(),
            temps: cpu_t,
            gpu_temps: Some(gpu_t),
            cpu_curve: cpu,
            gpu_curve: gpu,
            hysteresis_up: 3,
            hysteresis_down: 2,
            linked_power_profile: Some(UbuntuPowerMode::Balanced),
        }),
        saved_fan_mode: FanMode::NativeCurve,
        saved_fan_profile: Some(fan_curve::CUSTOM_PROFILE_ID.into()),
        ..AppConfig::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let back: AppConfig = serde_json::from_str(&json).unwrap();
    let custom = back.custom_fan_profile.expect("custom curve persisted");
    assert_eq!(custom.cpu_curve, cpu);
    assert_eq!(custom.effective_gpu_temps(), gpu_t);
    assert_eq!(back.saved_fan_mode, FanMode::NativeCurve);
    assert_eq!(
        back.saved_fan_profile.as_deref(),
        Some(fan_curve::CUSTOM_PROFILE_ID)
    );
}

#[test]
fn gui_custom_curve_saved_after_apply_and_repopulated_from_boot_restore() {
    let app = include_str!("../src/app.rs");
    let complete = &app[app.find("fn complete_productive_op(").unwrap()
        ..app.find("fn request_helper_status(").unwrap()];
    assert!(complete.contains("record_custom_fan_success"));
    let sync = &app[app.find("fn sync_custom_fan_curve_from_boot_restore(").unwrap()
        ..app.find("fn load_editor_from_profile(").unwrap()];
    assert!(sync.contains("custom_table_hex"));
    assert!(sync.contains("decode_native_curve"));
    assert!(sync.contains("load_editor_from_profile"));
    assert!(app.contains("cfg.custom_fan_profile.clone()"));
}


#[test]
fn compatibility_keys_and_experimental_warning_are_localized() {
    use lcc::compat::{FeatureKey, FeatureState, PlatformClass, PlatformStatus};
    for lang in [Language::En, Language::De] {
        for k in [
            PlatformStatus::VerifiedHardware.key(),
            PlatformStatus::ExperimentalCompatibility.key(),
            PlatformStatus::UnknownHardware.key(),
            PlatformClass::ReferenceVerified.key(),
            PlatformClass::SameModelDifferentFirmware.key(),
            PlatformClass::SameBoardOtherVendorModel.key(),
            PlatformClass::RelatedUniwillBoard.key(),
            PlatformClass::Unknown.key(),
        ] {
            assert_ne!(t(lang, k), "?", "missing {k}");
        }
        for f in FeatureKey::ALL {
            assert_ne!(t(lang, f.key()), "?", "missing {}", f.key());
        }
        for st in [
            FeatureState::Available,
            FeatureState::Verified,
            FeatureState::ExperimentalCandidate,
            FeatureState::ExperimentalTested,
            FeatureState::Unverified,
            FeatureState::Unsupported,
            FeatureState::Restricted,
        ] {
            assert_ne!(t(lang, st.key()), "?", "missing {}", st.key());
        }
        for k in ["compat_exp_title", "compat_exp_body", "compat_exp_cancel", "compat_exp_continue"] {
            assert_ne!(t(lang, k), "?", "missing {k}");
        }
    }
    assert_ne!(t(Language::En, "compat_exp_body"), t(Language::De, "compat_exp_body"));
    let app = include_str!("../src/app.rs");
    assert!(app.contains("FeatureKey::FanControl"));
    assert!(app.contains("experimental_overlay"));
    assert!(app.contains("experimental-test-confirm") || app.contains("ExperimentalTestConfirm"));
    assert!(app.contains("rgb-compat-test") || app.contains("RgbCompatTest"));
}
