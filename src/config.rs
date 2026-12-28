// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! XDG-compliant application config persistence (mock/app settings only, never hardware state).
use crate::model::{AppConfig, Language, RgbEffect, RgbProfile, Scenario, UbuntuPowerMode};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("lcc");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/lcc")
}
pub fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_DATA_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("lcc");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/share/lcc")
}
pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}
pub fn export_dir() -> PathBuf {
    data_dir().join("exports")
}
pub fn autostart_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("autostart");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/autostart")
}
pub fn autostart_path() -> PathBuf {
    autostart_dir().join("linux-control-center-xmg.desktop")
}

pub fn sanitize_config(mut cfg: AppConfig) -> AppConfig {
    // Productive hardware backend is the only user-facing mode. The mock
    // module remains internal for offline tests only.
    cfg.backend_mode = crate::model::BackendMode::Productive;
    cfg.mock_scenario = crate::model::Scenario::Normal;
    // One-time migration from the pre-tray close preference. The legacy field
    // is omitted when config is saved again.
    if let Some(legacy) = cfg.legacy_close_behavior.take()
        && legacy == crate::model::CloseBehavior::Minimize
    {
        cfg.close_to_tray = true;
    }
    // Conservative merge of the former separate suspend and Hibernate
    // preferences. The shared restore toggle is enabled only when BOTH old
    // paths were explicitly enabled (suspend restore on AND Hibernate
    // behavior = RestoreAfterResume). Any disabled or non-restoring legacy
    // value keeps hardware profile restoration off; no previously disabled
    // restoration is enabled implicitly.
    let merged_pm_restore = match cfg.restore_fan_after_suspend_hibernate {
        Some(v) => v,
        None => {
            cfg.resume_reapply
                && cfg.hibernate_behavior == crate::model::HibernateBehavior::RestoreAfterResume
        }
    };
    cfg.restore_fan_after_suspend_hibernate = Some(merged_pm_restore);
    if let Some(cache) = &cfg.hibernate_verification {
        let valid = cache.available
            && !cache.kernel_release.is_empty()
            && !cache.initrd_path.is_empty()
            && cache.initrd_path.starts_with('/')
            && !cache.swap_path.is_empty()
            && cache.swap_path.starts_with('/')
            && cache.swap_size_bytes > 0;
        if !valid {
            cfg.hibernate_verification = None;
        }
    }
    if cfg.profiles.is_empty() {
        cfg.profiles = crate::model::default_profiles();
    }
    if cfg.fan_profiles.is_empty() {
        cfg.fan_profiles = crate::model::default_fan_profiles();
    }
    for p in cfg.fan_profiles.iter_mut() {
        if p.migrate_legacy_gpu_endpoint() {
            let notice = format!(
                "fan profile '{}': legacy GPU endpoint migrated conservatively to {} °C (CPU endpoint unchanged; duties unchanged)",
                p.name,
                crate::fan_curve::MAX_GPU_END_TEMP_C
            );
            if !cfg.migration_notices.contains(&notice) {
                cfg.migration_notices.push(notice);
            }
        }
        if let Some(fixed) = UbuntuPowerMode::for_standard_fan_profile(&p.name) {
            p.linked_power_profile = Some(fixed);
        } else if p.linked_power_profile.is_none() {
            p.linked_power_profile = Some(UbuntuPowerMode::Balanced);
        }
    }
    if let Some(p) = cfg.custom_fan_profile.as_mut() {
        if p.migrate_legacy_gpu_endpoint() {
            let notice = format!(
                "custom fan curve: legacy GPU endpoint migrated conservatively to {} °C (CPU endpoint unchanged; duties unchanged)",
                crate::fan_curve::MAX_GPU_END_TEMP_C
            );
            if !cfg.migration_notices.contains(&notice) {
                cfg.migration_notices.push(notice);
            }
        }
        if let Some(fixed) = UbuntuPowerMode::for_standard_fan_profile(&p.name) {
            p.linked_power_profile = Some(fixed);
        } else if p.linked_power_profile.is_none() {
            p.linked_power_profile = Some(UbuntuPowerMode::Balanced);
        }
    }
    if cfg.rgb_profiles.is_empty() {
        cfg.rgb_profiles = vec![RgbProfile::initial()];
    }
    for p in cfg
        .rgb_profiles
        .iter_mut()
        .chain(cfg.last_rgb_preview.iter_mut())
        .chain(cfg.last_non_music_rgb_preview.iter_mut())
        .chain(cfg.last_applied_rgb.iter_mut())
    {
        p.brightness_level = p.brightness_level.min(4);
        p.speed_level = p.speed_level.clamp(1, 5);
        // Migrate the old placeholder pastel Gaming defaults to the verified
        // Windows red defaults (WASD/arrows pattern); keep any user-customized values.
        if p.gaming_colors
            == [
                "#B4AAFF".to_string(),
                "#49BAFF".to_string(),
                "#42E1C1".to_string(),
                "#FF647C".to_string(),
            ]
        {
            p.gaming_colors = [
                "#FF0000".into(),
                "#FF0000".into(),
                "#FF0000".into(),
                "#FF0000".into(),
            ];
        }
        for k in crate::keyboard_layout::KEYS {
            p.colors
                .entry(k.id.to_string())
                .or_insert_with(|| "#000000".into());
        }
        // Breathing is a single-color pulse (no palette hue cycling). Keep the
        // stored 7-slot palette and the visible single color consistent so the
        // UI never shows stale default slots while hardware uses another color.
        if p.effect == RgbEffect::Breathing {
            p.reactive_slots = std::array::from_fn(|_| p.global_color.clone());
        }
        if p.effect == RgbEffect::Music
            || p.music_color_mode == crate::model::MusicColorMode::Custom
        {
            for k in crate::keyboard_layout::KEYS {
                let fallback = p
                    .colors
                    .get(k.id)
                    .cloned()
                    .unwrap_or_else(|| "#000000".into());
                p.music_custom_colors
                    .entry(k.id.to_string())
                    .or_insert(fallback);
            }
        }
    }
    if cfg
        .last_non_music_rgb_preview
        .as_ref()
        .is_some_and(|p| p.effect == RgbEffect::Music)
    {
        cfg.last_non_music_rgb_preview = None;
    }
    // The applied-state mirror is only meaningful for non-Music lighting;
    // Music is a host-streamed session tracked in RAM and never persisted.
    if cfg
        .last_applied_rgb
        .as_ref()
        .is_some_and(|p| p.effect == RgbEffect::Music)
    {
        cfg.last_applied_rgb = None;
    }
    if cfg.resume_music_after_boot
        && !cfg
            .last_rgb_preview
            .as_ref()
            .is_some_and(|p| p.effect == RgbEffect::Music)
    {
        cfg.resume_music_after_boot = false;
    }
    cfg.rgb_inactivity_timeout_s =
        crate::rgb_inactivity::RgbInactivityTimeout::from_config_seconds(
            cfg.rgb_inactivity_timeout_s,
        )
        .config_seconds();
    if !cfg
        .rgb_profiles
        .iter()
        .any(|p| p.name == cfg.active_rgb_profile)
    {
        cfg.active_rgb_profile = cfg.rgb_profiles[0].name.clone();
    }
    if !cfg.fan_profiles.iter().any(|p| p.name == "Balanced") {
        cfg.fan_profiles
            .push(crate::model::default_fan_profiles().remove(1));
    }
    if let Some(active) = &cfg.active_profile
        && !cfg.profiles.iter().any(|p| &p.name == active)
    {
        cfg.active_profile = cfg.profiles.first().map(|p| p.name.clone());
    }
    if cfg.safety_accepted_version.as_deref() == Some("") {
        cfg.safety_accepted_version = None;
    }
    cfg
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    match fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<AppConfig>(&s).ok())
    {
        Some(c) => sanitize_config(c),
        None => AppConfig::default(),
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let dir = config_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("config dir: {e}"))?;
    let path = config_path();
    let tmp = dir.join("config.json.tmp");
    let data = serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize: {e}"))?;
    fs::write(&tmp, data).map_err(|e| format!("write: {e}"))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))
}

pub fn write_export(name: &str, content: &str) -> Result<PathBuf, String> {
    let dir = export_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("export dir: {e}"))?;
    let path = dir.join(name);
    fs::write(&path, content).map_err(|e| format!("write export: {e}"))?;
    Ok(path)
}

pub fn cli_overrides(cfg: &mut AppConfig, args: &[String]) -> Vec<String> {
    // returns warnings for unknown arguments; accepts --flag=value or --flag value
    let mut i = 0;
    let mut warnings = Vec::new();
    while i < args.len() {
        let a = &args[i];
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        let next_val = |i: &mut usize| -> Option<String> {
            if let Some(v) = inline.clone() {
                Some(v)
            } else if *i + 1 < args.len() {
                *i += 1;
                Some(args[*i].clone())
            } else {
                None
            }
        };
        match key {
            "en" | "--en" => cfg.language = Language::En,
            "de" | "--de" => cfg.language = Language::De,
            "--lang" => {
                if let Some(v) = next_val(&mut i) {
                    if let Some(l) = Language::from_code(&v) {
                        cfg.language = l;
                    } else {
                        warnings.push(format!("invalid language: {v}"));
                    }
                }
            }
            "--backend" => {
                if let Some(v) = next_val(&mut i) {
                    match v.as_str() {
                        "productive" => cfg.backend_mode = crate::model::BackendMode::Productive,
                        "mock" => cfg.backend_mode = crate::model::BackendMode::Mock,
                        other => warnings.push(format!(
                            "invalid backend: {other} (expected productive|mock)"
                        )),
                    }
                }
            }
            "--read-only" => cfg.read_only = true,
            "--writable" => cfg.read_only = false,
            "--accept-safety" => {
                cfg.safety_accepted_version = Some(crate::model::SAFETY_NOTICE_VERSION.into())
            }
            "--reset-safety" => cfg.safety_accepted_version = None,
            "--scenario" => {
                if let Some(v) = next_val(&mut i) {
                    cfg.mock_scenario = match v.as_str() {
                        "normal" => Scenario::Normal,
                        "unavailable" => Scenario::HardwareUnavailable,
                        "unsupported" => Scenario::UnsupportedHardware,
                        "fault" => Scenario::FaultDetected,
                        "thermal" => Scenario::ThermalStabilization,
                        "diverged" => Scenario::DivergedProfile,
                        other => {
                            warnings.push(format!("unknown scenario: {other}"));
                            cfg.mock_scenario
                        }
                    };
                }
            }
            _ => {
                warnings.push(format!("unknown argument: {a}"));
            }
        }
        i += 1;
    }
    warnings
}
