// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

use lcc::i18n::t;
use lcc::model::*;
use lcc::power::{parse_capabilities, PowerCapabilities, PowerCapability};
use lcc::productive::{FanKernelStatus, HibernateInfo};
use lcc::scrollbar::{self, ScrollbarDrag};
use lcc::state_view::*;
use lcc::tray::TrayLabels;

fn snapshot(fan_mode: FanMode, fan_profile: Option<&str>) -> HardwareSnapshot {
    HardwareSnapshot {
        available: true,
        supported: true,
        fault: false,
        thermal_stabilization: false,
        fan_mode,
        fan_profile: fan_profile.map(str::to_string),
        cpu_curve: [25, 30, 38, 50, 68, 100],
        gpu_curve: [25, 28, 35, 47, 65, 100],
        battery_profile: BatteryProfile::Balanced,
        battery_profile_known: true,
        turbo_enabled: true,
        turbo_known: true,
        fan_known: true,
        hibernate_available: true,
        rgb_summary: None,
        diverged: false,
    }
}

fn custom_profile() -> FanProfile {
    FanProfile {
        name: "Custom".into(),
        temps: [48, 53, 61, 67, 76, 90],
        gpu_temps: Some([48, 55, 62, 70, 80, 85]),
        cpu_curve: [25, 54, 73, 80, 90, 100],
        gpu_curve: [25, 28, 35, 47, 65, 100],
        hysteresis_up: 3,
        hysteresis_down: 2,
        linked_power_profile: None,
    }
}

fn kernel_status(text: &str) -> FanKernelStatus {
    FanKernelStatus::parse(text)
}

#[test]
fn firmware_automatic_with_selected_custom_profile_is_never_shown_applied() {
    let snap = snapshot(FanMode::Automatic, None);
    let fs = kernel_status(
        "state=recovered_automatic\nactive_profile=\nretained_profile=custom_lcc_curve\nhardware_auto_verified=1\nfault_requires_review=0\n",
    );
    let fan = derive_fan_state(&snap, Some(&fs), None, true);
    assert_eq!(fan.underlying, FanModeState::FirmwareAutomatic);
    assert!(!fan.applies_curve());
    let custom = custom_profile();
    let editor = derive_fan_editor_view("Custom", &custom, Some(&custom), &[], &fan);
    assert!(editor.saved);
    assert!(!editor.dirty);
    assert!(
        !editor.applied,
        "selected custom editor must not claim active while firmware automatic runs"
    );
}

#[test]
fn confirmed_custom_curve_is_applied_and_fan_boost_preserves_underlying_profile() {
    let snap = snapshot(FanMode::NativeCurve, Some("custom_lcc_curve"));
    let fs = kernel_status(
        "state=controlled_active\nactive_profile=custom_lcc_curve\nretained_profile=custom_lcc_curve\nfault_requires_review=0\nboost_telemetry_status=ok\nboost_active=1\nboost_consistent=1\n",
    );
    let fan = derive_fan_state(&snap, Some(&fs), None, true);
    assert_eq!(fan.underlying, FanModeState::CustomCurve);
    assert!(fan.boost_active);
    assert!(fan.applies_curve());
    let custom = custom_profile();
    let editor = derive_fan_editor_view("Custom", &custom, Some(&custom), &[], &fan);
    assert!(!editor.dirty);
    assert!(editor.applied);
    // After boost is turned off the same underlying custom curve remains.
    let fs_off = kernel_status(
        "state=controlled_active\nactive_profile=custom_lcc_curve\nretained_profile=custom_lcc_curve\nfault_requires_review=0\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let fan_off = derive_fan_state(&snap, Some(&fs_off), None, true);
    assert_eq!(fan_off.underlying, FanModeState::CustomCurve);
    assert!(!fan_off.boost_active);
    assert!(fan_off.applies_curve());
}

#[test]
fn dirty_editor_and_failed_apply_are_not_applied() {
    let snap = snapshot(FanMode::NativeCurve, Some("custom_lcc_curve"));
    let fs = kernel_status(
        "state=controlled_active\nactive_profile=custom_lcc_curve\nretained_profile=custom_lcc_curve\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let fan = derive_fan_state(&snap, Some(&fs), None, true);
    let saved = custom_profile();
    let mut changed = saved.clone();
    changed.cpu_curve[1] = 60;
    let editor = derive_fan_editor_view("Custom", &changed, Some(&saved), &[], &fan);
    assert!(editor.dirty);
    assert!(!editor.applied, "unsaved editor changes must not claim applied");
    // Application failed: hardware remains automatic, selected editor clean or dirty.
    let auto_snap = snapshot(FanMode::Automatic, None);
    let auto_fs = kernel_status(
        "state=recovered_automatic\nactive_profile=\nretained_profile=custom_lcc_curve\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let auto_fan = derive_fan_state(&auto_snap, Some(&auto_fs), None, true);
    let clean = derive_fan_editor_view("Custom", &saved, Some(&saved), &[], &auto_fan);
    assert!(!clean.applied);
}

#[test]
fn restore_firmware_automatic_keeps_selection_but_not_applied_and_unknown_is_unknown() {
    let snap = snapshot(FanMode::Automatic, None);
    let fs = kernel_status(
        "state=loaded_automatic\nactive_profile=\nretained_profile=custom_lcc_curve\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let fan = derive_fan_state(&snap, Some(&fs), None, true);
    assert_eq!(fan.underlying, FanModeState::FirmwareAutomatic);
    let custom = custom_profile();
    let editor = derive_fan_editor_view("Custom", &custom, Some(&custom), &[], &fan);
    assert!(!editor.applied);
    // Missing kernel status or fan_known=false must be Unknown, never a profile.
    let unknown = derive_fan_state(&snap, None, None, true);
    assert_eq!(unknown.underlying, FanModeState::Unknown);
    let mut snap_unknown = snapshot(FanMode::NativeCurve, Some("custom_lcc_curve"));
    snap_unknown.fan_known = false;
    let unknown2 = derive_fan_state(&snap_unknown, Some(&fs), None, true);
    assert_eq!(unknown2.underlying, FanModeState::Unknown);
    // controlled_active without a resolvable active_profile is unknown too.
    let fs_empty = kernel_status(
        "state=controlled_active\nactive_profile=\nretained_profile=custom_lcc_curve\n",
    );
    let unknown3 = derive_fan_state(&snap, Some(&fs_empty), None, true);
    assert_eq!(unknown3.underlying, FanModeState::Unknown);
}

#[test]
fn thermal_fallback_shows_actual_mode_compact_reason_and_not_applied() {
    let snap = snapshot(FanMode::Automatic, None);
    let fs = kernel_status(
        "state=recovered_automatic\nactive_profile=\nretained_profile=custom_lcc_curve\nhardware_auto_verified=1\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let ts = serde_json::json!({
        "active": true,
        "state": "firmware_automatic_fallback",
        "reason": "host_thermal_hard_limit_reached",
        "fallback_reason": "repeated_temperature_event_max_attempts"
    });
    let fan = derive_fan_state(&snap, Some(&fs), Some(&ts), true);
    assert_eq!(fan.underlying, FanModeState::FirmwareAutomatic);
    let fb = fan.thermal_fallback.as_ref().expect("fallback visible");
    assert!(!fb.temporary);
    assert_eq!(fb.reason_key, "thermal_reason_repeated");
    let custom = custom_profile();
    let editor = derive_fan_editor_view("Custom", &custom, Some(&custom), &[], &fan);
    assert!(!editor.applied);
    let ts_temp = serde_json::json!({
        "active": true,
        "state": "profile_temporarily_suspended",
        "reason": "host_thermal_hard_limit_reached"
    });
    let fan_tmp = derive_fan_state(&snap, Some(&fs), Some(&ts_temp), true);
    let fb_tmp = fan_tmp.thermal_fallback.expect("temporary fallback");
    assert!(fb_tmp.temporary);
    assert_eq!(fb_tmp.reason_key, "thermal_reason_hard_limit");
    // Inactive thermal safety never shows a fallback label.
    let ts_off = serde_json::json!({"active": false, "state": "none"});
    assert!(derive_fan_state(&snap, Some(&fs), Some(&ts_off), true)
        .thermal_fallback
        .is_none());
}

#[test]
fn fault_safe_is_not_shown_as_custom_or_automatic_active() {
    let snap = snapshot(FanMode::NativeCurve, Some("custom_lcc_curve"));
    let fs = kernel_status(
        "state=fault_safe\nfault_requires_review=1\nactive_profile=\nretained_profile=custom_lcc_curve\nboost_active=0\n",
    );
    let fan = derive_fan_state(&snap, Some(&fs), None, true);
    assert_eq!(fan.underlying, FanModeState::FaultSafe);
    assert!(!fan.applies_curve());
    let custom = custom_profile();
    let editor = derive_fan_editor_view("Custom", &custom, Some(&custom), &[], &fan);
    assert!(!editor.applied);
}

#[test]
fn suspend_and_hibernate_capabilities_are_distinct_and_truthful() {
    let snap = snapshot(FanMode::Automatic, None);
    let yes = parse_capabilities(Some("yes"), Some("yes"));
    assert_eq!(
        derive_suspend_state(Some(&yes), &snap, true),
        SuspendState::Available
    );
    let challenge = parse_capabilities(Some("challenge"), Some("challenge"));
    assert_eq!(
        derive_suspend_state(Some(&challenge), &snap, true),
        SuspendState::AuthorizationRequired
    );
    let no = parse_capabilities(Some("no"), Some("na"));
    assert_eq!(
        derive_suspend_state(Some(&no), &snap, true),
        SuspendState::Unavailable
    );
    let unknown = PowerCapabilities { suspend: None, hibernate: Some(PowerCapability::Unknown) };
    assert_eq!(
        derive_suspend_state(Some(&unknown), &snap, true),
        SuspendState::Unknown
    );
    assert_eq!(
        derive_suspend_state(None, &snap, true),
        SuspendState::Unknown
    );

    let configured = HibernateInfo {
        available: true,
        managed: true,
        ..Default::default()
    };
    assert_eq!(
        derive_hibernate_state(Some(&configured), Some(&yes), &snap, true),
        HibernateState::Available
    );
    assert_eq!(
        derive_hibernate_state(Some(&configured), Some(&challenge), &snap, true),
        HibernateState::AuthorizationRequired
    );
    assert_eq!(
        derive_hibernate_state(Some(&configured), Some(&no), &snap, true),
        HibernateState::ConfiguredUnavailable
    );
    assert_eq!(
        derive_hibernate_state(Some(&configured), Some(&unknown), &snap, true),
        HibernateState::Unknown
    );
    let restart = HibernateInfo {
        restart_required: true,
        ..configured.clone()
    };
    assert_eq!(
        derive_hibernate_state(Some(&restart), Some(&yes), &snap, true),
        HibernateState::ConfiguredUnavailable
    );
    let unconfigured = HibernateInfo::default();
    assert_eq!(
        derive_hibernate_state(Some(&unconfigured), Some(&yes), &snap, true),
        HibernateState::NotConfigured
    );
    assert_eq!(
        derive_hibernate_state(Some(&unconfigured), None, &snap, true),
        HibernateState::Unknown
    );
    let external = HibernateInfo {
        available: true,
        managed: false,
        swap_path: Some("/swap.hibernate".into()),
        fstab_entry: true,
        dracut_resume_config: true,
        initrd_present: true,
        ..Default::default()
    };
    assert_eq!(
        derive_hibernate_state(Some(&external), Some(&yes), &snap, true),
        HibernateState::ExternalConfigured
    );
}

#[test]
fn battery_and_turbo_states_use_confirmed_snapshot_not_selection_defaults() {
    let mut snap = snapshot(FanMode::Automatic, None);
    snap.battery_profile = BatteryProfile::Eco;
    snap.battery_profile_known = false;
    snap.turbo_known = false;
    snap.turbo_enabled = true;
    let sys = derive_system_state(&snap, None, None, None, None, true);
    assert!(!sys.battery_known, "unknown battery state must not default to High Capacity");
    assert!(!sys.turbo_known);
    snap.battery_profile_known = true;
    snap.battery_profile = BatteryProfile::Balanced;
    snap.turbo_known = true;
    snap.turbo_enabled = false;
    let sys2 = derive_system_state(&snap, None, None, None, None, true);
    assert!(sys2.battery_known);
    assert_eq!(sys2.battery_profile, BatteryProfile::Balanced);
    assert!(sys2.turbo_known);
    assert!(!sys2.turbo_enabled);
}

#[test]
fn telemetry_history_preserves_measured_zero_and_missing_as_none() {
    let mut s = TelemetrySample::unavailable();
    s.availability.cpu_temp = true;
    s.cpu_temp_c = 0.0;
    s.availability.fan1 = true;
    s.fan1_rpm = 0;
    // fan2/battery remain unavailable: values from initial() must not leak.
    s.fan2_rpm = 2460;
    s.battery_pct = 84;
    let mut h = lcc::app::TelemetryHistory::default();
    h.push(&s);
    let cpu = h.ordered(&h.cpu);
    let fan1 = h.ordered(&h.fan1);
    let fan2 = h.ordered(&h.fan2);
    let battery = h.ordered(&h.battery);
    assert_eq!(cpu, vec![Some(0.0)]);
    assert_eq!(fan1, vec![Some(0.0)]);
    assert_eq!(fan2, vec![None]);
    assert_eq!(battery, vec![None]);
}

#[test]
fn tray_labels_use_shared_state_texts() {
    for lang in [Language::En, Language::De] {
        let labels = TrayLabels::from_state(
            lang,
            FanMode::Automatic,
            true,
            BatteryProfile::Balanced,
            true,
            true,
            false,
            true,
        )
        .with_state_texts(lang, "Custom Fan Curve", "Eco");
        assert!(labels.fan.contains("Custom Fan Curve"));
        assert!(labels.battery.contains("Eco"));
    }
}

#[test]
fn productive_mock_capability_descriptions_are_gone_and_new_keys_localized() {
    for lang in [Language::En, Language::De] {
        assert!(!t(lang, "suspend_desc").to_lowercase().contains("mock"));
        assert!(!t(lang, "hibernate_desc").to_lowercase().contains("mock"));
        for key in [
            "prod_suspend_desc",
            "prod_hibernate_desc",
            "prod_unavailable_desc",
            "prod_unavailable_notice",
            "authorization_required",
            "hibernate_configured_unavailable",
            "hibernate_external_configured",
            "hibernate_not_configured",
            "state_unknown",
            "fan_custom_curve",
            "fan_safety_fallback",
            "fan_fault_safe",
            "selected_profile",
            "profile_not_applied",
            "profile_unapplied_changes",
            "profile_is_applied",
            "fan_active_value",
            "thermal_fallback_reason",
            "thermal_reason_hard_limit",
            "thermal_reason_repeated",
            "thermal_reason_hardware",
            "thermal_reason_restore",
            "thermal_reason_thermal",
            "thermal_reason_generic",
            "chart_waiting",
        ] {
            let value = t(lang, key);
            assert_ne!(value, "?", "missing localization key {key}");
            assert!(!value.is_empty());
        }
    }
    assert_ne!(t(Language::En, "selected_profile"), t(Language::De, "selected_profile"));
    assert_ne!(t(Language::En, "fan_safety_fallback"), t(Language::De, "fan_safety_fallback"));
}

#[test]
fn scrollbar_geometry_is_visible_only_with_overflow_and_proportional() {
    let hidden = scrollbar::geometry(600.0, 0.0, 0.0);
    assert!(!hidden.visible);
    let tall = scrollbar::geometry(600.0, 600.0, 0.0);
    let short = scrollbar::geometry(300.0, 900.0, 0.0);
    assert!(tall.visible && short.visible);
    assert!(short.thumb_height < tall.thumb_height);
    assert!(tall.thumb_height < tall.track_height);
    // Bottom offset puts the thumb exactly at the bottom of the track.
    let bottom = scrollbar::geometry(600.0, 600.0, -600.0);
    let expected_top = bottom.track_height - bottom.thumb_height;
    assert!((bottom.thumb_top - expected_top).abs() < 0.01);
    // Resizing the viewport updates thumb geometry.
    let resized = scrollbar::geometry(900.0, 600.0, -300.0);
    assert!(resized.thumb_height > tall.thumb_height);
    let mid = scrollbar::geometry(600.0, 600.0, -300.0);
    assert!((mid.scroll_offset - 300.0).abs() < 0.01);
}

#[test]
fn scrollbar_drag_maps_pointer_to_clamped_scroll_offset() {
    let drag = ScrollbarDrag::from_pointer(100.0, 600.0, 0.0, 600.0, 0.0).unwrap();
    let top = drag.offset_for_pointer(2.0);
    assert!((-600.0..=0.0).contains(&top));
    let mid = drag.offset_for_pointer(300.0);
    assert!((-600.0..0.0).contains(&mid));
    let bottom = drag.offset_for_pointer(5000.0);
    assert!((bottom + 600.0).abs() < 0.01);
    // No drag when no overflow.
    assert!(ScrollbarDrag::from_pointer(100.0, 600.0, 0.0, 0.0, 0.0).is_none());
}

#[test]
fn gui_and_tray_views_are_wired_to_the_central_state_and_scrollbar() {
    let app_src = include_str!("../src/app.rs");
    assert!(app_src.contains("derive_fan_editor_view("));
    assert!(app_src.contains("self.system_state()"));
    assert!(app_src.contains("with_state_texts("));
    assert!(app_src.contains("scrollbar::geometry("));
    assert!(app_src.contains("track_scroll(&self.main_scroll)"));
    assert!(!app_src.contains("Mock capability"));
    assert!(app_src.contains("fan_profile_text(lang, &sys_state.fan)"));
    assert!(app_src.contains("fan_effective_text(lang, &sys_state.fan)"));
}

#[test]
fn standard_preset_application_keeps_preset_identity_in_state_and_config_helpers() {
    let mut snap = snapshot(FanMode::NativeCurve, Some("custom_lcc_curve"));
    snap.battery_profile = BatteryProfile::Balanced;
    let fs = kernel_status(
        "state=controlled_active\nactive_profile=custom_lcc_curve\nretained_profile=custom_lcc_curve\nboost_telemetry_status=ok\nboost_active=0\nboost_consistent=1\n",
    );
    let balanced = FanProfile {
        name: "Balanced".into(),
        temps: [48, 55, 62, 70, 80, 90],
        gpu_temps: Some([48, 55, 62, 70, 80, 85]),
        cpu_curve: [25, 30, 38, 50, 68, 100],
        gpu_curve: [25, 28, 35, 47, 65, 100],
        hysteresis_up: 3,
        hysteresis_down: 2,
        linked_power_profile: Some(UbuntuPowerMode::Balanced),
    };
    let fan = derive_fan_state_with_active_curve(&snap, Some(&fs), None, true, Some("Balanced"));
    assert_eq!(
        fan.underlying,
        FanModeState::NativeCurveProfile("Balanced".into())
    );
    assert!(fan.applies_curve());
    let editor = derive_fan_editor_view(
        "Balanced",
        &balanced,
        Some(&balanced),
        std::slice::from_ref(&balanced),
        &fan,
    );
    assert!(!editor.dirty);
    assert!(
        editor.applied,
        "clean selected Balanced profile must be shown applied while its exact table runs"
    );
    // A different custom profile still runs under its own name.
    let fan_custom = derive_fan_state_with_active_curve(&snap, Some(&fs), None, true, None);
    assert_eq!(fan_custom.underlying, FanModeState::CustomCurve);
    // Apply resolution preserves clean named profiles and treats dirty edits as Custom.
    assert_eq!(
        resolve_apply_profile_name("Balanced", &balanced, std::slice::from_ref(&balanced)),
        Some("Balanced".into())
    );
    let mut dirty = balanced.clone();
    dirty.cpu_curve[1] = 60;
    assert_eq!(
        resolve_apply_profile_name("Balanced", &dirty, std::slice::from_ref(&balanced)),
        None
    );
    // Boot restore keeps the saved profile name only for an exact table match.
    assert_eq!(
        restored_custom_profile_name(&balanced, Some("Balanced"), std::slice::from_ref(&balanced)),
        "Balanced"
    );
    let mut other = balanced.clone();
    other.cpu_curve[1] = 61;
    assert_eq!(
        restored_custom_profile_name(&other, Some("Balanced"), std::slice::from_ref(&balanced)),
        "Custom"
    );
    assert_eq!(restored_custom_profile_name(&balanced, Some("custom_lcc_curve"), &[]), "Custom");
}

#[test]
fn named_profile_apply_uses_custom_table_backend_but_keeps_logical_name() {
    let app_src = include_str!("../src/app.rs");
    assert!(app_src.contains("resolve_apply_profile_name("));
    assert!(app_src.contains("record_named_fan_success("));
    assert!(app_src.contains("active_applied_curve_name("));
    assert!(app_src.contains("restored_custom_profile_name("));
    let plan = &app_src[app_src.find("fn plan_productive_requests(").unwrap()
        ..app_src.find("fn start_productive_op(").unwrap()];
    assert!(plan.contains("self.cfg.fan_profiles.iter().any(|p| p.name == *id)"));
    assert!(plan.contains("\"profile\": crate::fan_curve::CUSTOM_PROFILE_ID"));
    let complete = &app_src[app_src.find("fn complete_productive_op(").unwrap()
        ..app_src.find("fn request_helper_status(").unwrap()];
    assert!(complete.contains("record_named_fan_success("));
    assert!(complete.contains("record_custom_fan_success"));
}

#[test]
fn battery_selection_is_distinct_from_applied_and_authoritative_saved_sync() {
    // Stale local saved Eco, actual hardware High Capacity (e.g. after recovery).
    let ui = BatteryUiState::new(
        BatteryProfile::Eco,
        BatteryProfile::HighCapacity,
        true,
    );
    assert_eq!(ui.selected, BatteryProfile::Eco);
    assert!(!ui.selection_applied());
    assert!(ui.apply_needed());
    let mut ui2 = ui.clone();
    ui2.select(BatteryProfile::HighCapacity);
    assert!(ui2.selection_applied(), "selection equal to confirmed hardware is applied");
    // Authoritative root setting change updates saved and follows selection if
    // the user had not made a separate temporary selection.
    let mut synced = ui.clone();
    synced.sync_saved_authoritative(BatteryProfile::HighCapacity);
    assert_eq!(synced.saved, BatteryProfile::HighCapacity);
    assert_eq!(synced.selected, BatteryProfile::HighCapacity);
    // If the user made a temporary selection, it is preserved.
    let mut temp = ui.clone();
    temp.select(BatteryProfile::Balanced);
    temp.sync_saved_authoritative(BatteryProfile::HighCapacity);
    assert_eq!(temp.saved, BatteryProfile::HighCapacity);
    assert_eq!(temp.selected, BatteryProfile::Balanced);
    assert!(!temp.selection_applied());
}

#[test]
fn battery_page_uses_authoritative_saved_sync_and_selection_status() {
    let app_src = include_str!("../src/app.rs");
    assert!(app_src.contains("sync_battery_saved_from_helper("));
    assert!(app_src.contains("sync_saved_authoritative("));
    assert!(app_src.contains("selection_applied()"));
    assert!(app_src.contains("selected_profile"));
    assert!(app_src.contains("profile_not_applied"));
    assert!(app_src.contains("profile_is_applied"));
}

#[test]
fn fan_profile_power_mode_mapping_defaults_and_config_migration() {
    let defaults = default_fan_profiles();
    assert_eq!(defaults.len(), 3);
    assert_eq!(
        defaults[0].effective_linked_power_profile(),
        UbuntuPowerMode::PowerSaver
    );
    assert_eq!(
        defaults[1].effective_linked_power_profile(),
        UbuntuPowerMode::Balanced
    );
    assert_eq!(
        defaults[2].effective_linked_power_profile(),
        UbuntuPowerMode::Performance
    );
    assert_eq!(UbuntuPowerMode::PowerSaver.key(), "power-saver");
    assert_eq!(UbuntuPowerMode::Balanced.key(), "balanced");
    assert_eq!(UbuntuPowerMode::Performance.key(), "performance");
    assert_eq!(
        serde_json::to_string(&UbuntuPowerMode::PowerSaver).unwrap(),
        "\"power-saver\""
    );
    // Standard presets keep their fixed mapping even if a stale value is stored.
    let mut quiet = defaults[0].clone();
    quiet.linked_power_profile = Some(UbuntuPowerMode::Performance);
    assert_eq!(
        quiet.effective_linked_power_profile(),
        UbuntuPowerMode::PowerSaver
    );
    // Unnamed/legacy custom profile defaults to Balanced; named custom can link.
    let mut custom = custom_profile();
    custom.name = "My custom".into();
    custom.linked_power_profile = None;
    assert_eq!(
        custom.effective_linked_power_profile(),
        UbuntuPowerMode::Balanced
    );
    custom.linked_power_profile = Some(UbuntuPowerMode::PowerSaver);
    assert_eq!(
        custom.effective_linked_power_profile(),
        UbuntuPowerMode::PowerSaver
    );
    let cfg = AppConfig {
        fan_profiles: vec![quiet.clone(), custom.clone()],
        custom_fan_profile: Some(FanProfile {
            linked_power_profile: None,
            ..custom_profile()
        }),
        ..Default::default()
    };
    let sanitized = lcc::config::sanitize_config(cfg);
    assert_eq!(
        sanitized.fan_profiles[0].linked_power_profile,
        Some(UbuntuPowerMode::PowerSaver),
        "standard profile mapping must be canonicalized"
    );
    assert_eq!(
        sanitized.fan_profiles[1].linked_power_profile,
        Some(UbuntuPowerMode::PowerSaver),
        "custom profile link must be preserved"
    );
    assert_eq!(
        sanitized.custom_fan_profile.as_ref().unwrap().linked_power_profile,
        Some(UbuntuPowerMode::Balanced),
        "legacy/unnamed custom curve defaults to Balanced"
    );
    // Old config JSON without the field deserializes and sanitizes safely.
    let mut legacy = custom_profile();
    legacy.name = "LegacyCustom".into();
    legacy.linked_power_profile = None;
    let legacy_cfg = AppConfig {
        fan_profiles: vec![legacy],
        ..Default::default()
    };
    let mut value = serde_json::to_value(&legacy_cfg).unwrap();
    value["fan_profiles"][0]
        .as_object_mut()
        .unwrap()
        .remove("linked_power_profile");
    let legacy: AppConfig = serde_json::from_value(value).unwrap();
    assert!(legacy.fan_profiles[0].linked_power_profile.is_none());
    let sanitized = lcc::config::sanitize_config(legacy);
    assert_eq!(
        sanitized.fan_profiles[0].effective_linked_power_profile(),
        UbuntuPowerMode::Balanced
    );
}

#[test]
fn power_mode_coupling_is_wired_only_into_productive_apply_restore_paths() {
    let app_src = include_str!("../src/app.rs");
    let plan = &app_src[app_src.find("fn plan_productive_requests(").unwrap()
        ..app_src.find("fn start_productive_op(").unwrap()];
    assert!(plan.contains("\"linked_power_profile\": linked.key()"));
    assert!(plan.contains("linked_power_mode_for_profile_name(id)"));
    assert!(app_src.contains("power_profile_switch_failed"));
    assert!(app_src.contains("fan_profile_linked_power"));
    assert!(app_src.contains("fan_save_power_profile"));
    let complete = &app_src[app_src.find("fn complete_productive_op(").unwrap()
        ..app_src.find("fn request_helper_status(").unwrap()];
    assert!(complete.contains("PowerProfileSwitchResult::from_json"));
    assert!(complete.contains("power_profile_failure_status"));
    // Fan Boost must not switch the Ubuntu power mode; battery operations stay separate.
    let boost_start = app_src.find("fn toggle_fan_boost_inner(").unwrap();
    let boost_rest = &app_src[boost_start + 10..];
    let boost_end = boost_rest
        .find("\n    fn ")
        .map(|i| boost_start + 10 + i)
        .unwrap_or(app_src.len());
    let boost = &app_src[boost_start..boost_end];
    assert!(!boost.contains("power_profile"));
    let pstore = include_str!("../runtime/tools/fan_lifecycle/profile_store.py");
    assert!(pstore.contains("linked_power_profile"));
    let svc = include_str!("../runtime/tools/fan_lifecycle/xmg_fan_service.py");
    assert!(svc.contains("DEFAULT_POWER_PROFILE"));
    assert!(svc.contains("explicit_user_restore"));
    assert!(!svc.contains("platform_profile"));
    assert!(!svc.contains("/sys/devices/system/cpu/intel_pstate"));
}

#[test]
fn music_previous_effect_fallback_is_sanitized_and_persisted() {
    let mut prev = RgbProfile::initial();
    prev.effect = RgbEffect::Single;
    prev.global_color = "#123456".into();
    let cfg = AppConfig {
        last_non_music_rgb_preview: Some(prev.clone()),
        ..Default::default()
    };
    let sanitized = lcc::config::sanitize_config(cfg);
    let kept = sanitized.last_non_music_rgb_preview.unwrap();
    assert_eq!(kept.effect, RgbEffect::Single);
    assert_eq!(kept.global_color, "#123456");
    let mut music = RgbProfile::initial();
    music.effect = RgbEffect::Music;
    let cfg2 = AppConfig {
        last_non_music_rgb_preview: Some(music),
        ..Default::default()
    };
    assert!(lcc::config::sanitize_config(cfg2).last_non_music_rgb_preview.is_none());
    let app_src = include_str!("../src/app.rs");
    assert!(app_src.contains("last_non_music_rgb_preview"));
    assert!(app_src.contains("MUSIC_SESSION_SEQ"));
    assert!(app_src.contains("music_restore_session_id"));
    assert!(!app_src.contains("rgb_music_request_stop(false)"));
    assert!(app_src.contains("pub fn shutdown_for_quit"));
    let main_src = include_str!("../src/main.rs");
    assert!(!main_src.contains("app_holder.borrow_mut().take()"));
    assert!(main_src.contains("attach_window_close_handler"));
}
