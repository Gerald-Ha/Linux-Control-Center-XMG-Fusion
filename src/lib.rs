// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Linux Control Center for XMG — native Rust/GPUI application library.
//! Rule: this library never touches EC, HID, kernel modules, systemd services or power management directly.
pub mod app;
pub mod autostart;
pub mod compat;
pub mod config;
pub mod consent;
pub mod fan_curve;
pub mod i18n;
pub mod icons;
pub mod keyboard_layout;
pub mod lifecycle;
pub mod mock;
pub mod model;
pub mod power;
pub mod power_profiles;
pub mod productive;
pub mod rgb_inactivity;
pub mod rgb_mapping;
pub mod rgb_music;
pub mod scrollbar;
pub mod state_view;
pub mod theme;
pub mod tray;
pub mod tray_icon;
pub mod update_center;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod contract_tests {
    use crate::model::*;
    #[test]
    fn battery_profiles_are_qualified_and_no_threshold_slider_data() {
        assert_eq!(BatteryProfile::ALL.len(), 3);
        let caps = capability_matrix();
        let threshold = caps
            .iter()
            .find(|c| c.key == "battery_health_standard_thresholds")
            .unwrap();
        assert_eq!(threshold.status, CapabilityStatus::Unsupported);
        let custom = caps
            .iter()
            .find(|c| c.key == "battery_health_custom_percentage_limit")
            .unwrap();
        assert_eq!(custom.status, CapabilityStatus::ActivationBlocked);
        let balanced = caps
            .iter()
            .find(|c| c.key == "battery_health_balanced")
            .unwrap();
        assert_eq!(balanced.status, CapabilityStatus::PhysicallyQualified);
        let eco = caps.iter().find(|c| c.key == "battery_health_eco").unwrap();
        assert_eq!(eco.status, CapabilityStatus::PhysicallyQualified);
    }
    #[test]
    fn capability_status_vocabulary_complete() {
        let labels = [
            CapabilityStatus::Supported,
            CapabilityStatus::PhysicallyQualified,
            CapabilityStatus::OfflineQualified,
            CapabilityStatus::Experimental,
            CapabilityStatus::TemporarilyUnavailable,
            CapabilityStatus::Unsupported,
            CapabilityStatus::Unknown,
            CapabilityStatus::ActivationBlocked,
        ];
        for lang in [Language::En, Language::De] {
            for s in labels {
                assert!(!crate::i18n::t(lang, s.key()).is_empty());
            }
        }
    }
    #[test]
    fn config_defaults_and_xdg_roundtrip() {
        let dir = std::env::temp_dir().join(format!("lcc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
        }
        let c = AppConfig {
            language: Language::De,
            safety_accepted_version: Some(SAFETY_NOTICE_VERSION.into()),
            read_only: true,
            ..Default::default()
        };
        crate::config::save_config(&c).unwrap();
        let loaded = crate::config::load_config();
        assert_eq!(loaded.language, Language::De);
        assert_eq!(
            loaded.safety_accepted_version.as_deref(),
            Some(SAFETY_NOTICE_VERSION)
        );
        assert!(loaded.read_only);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn rgb_profile_contains_all_102_logical_keys() {
        let p = RgbProfile::initial();
        for k in crate::keyboard_layout::KEYS {
            assert!(p.colors.contains_key(k.id), "missing {}", k.id);
        }
    }
    #[test]
    fn source_has_no_prohibited_hardware_access_paths() {
        // Static guard: mock-only modules must not mention privileged devices or commands.
        for (name, src) in [
            ("app", include_str!("app.rs")),
            ("mock", include_str!("mock.rs")),
            ("config", include_str!("config.rs")),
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
                    "{name} contains prohibited hardware path {forbidden}"
                );
            }
        }
    }
}
