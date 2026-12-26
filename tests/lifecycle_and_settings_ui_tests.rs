// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Upgrade lifecycle, tray deregistration, Hibernate behavior availability and
//! cleaned confirm-dialog contract checks.

use lcc::i18n::t;
use lcc::model::{AppConfig, Language};

const APP: &str = include_str!("../src/app.rs");
const MAIN: &str = include_str!("../src/main.rs");
const TRAY: &str = include_str!("../src/tray.rs");
const LIFECYCLE: &str = include_str!("../src/lifecycle.rs");
const MAINTAIN: &str = include_str!("../packaging/maintainer/lcc-maintain.py");

#[test]
fn upgrade_shutdown_uses_exact_process_match_sigterm_and_no_forced_kill() {
    assert!(MAINTAIN.contains("LCC_GUI_EXECUTABLE = Path(\"/usr/bin/lcc\")"));
    assert!(MAINTAIN.contains("def lcc_gui_pids("));
    assert!(MAINTAIN.contains("exe.endswith(\" (deleted)\")"));
    assert!(MAINTAIN.contains("def terminate_lcc_gui_processes("));
    assert!(MAINTAIN.contains("os.kill(pid, signal.SIGTERM)"));
    assert!(MAINTAIN.contains("upgrade/removal aborted (no forced kill)"));
    let term = MAINTAIN
        .split("def terminate_lcc_gui_processes(")
        .nth(1)
        .unwrap()
        .split("def terminate_lcc_helper_sessions(")
        .next()
        .unwrap();
    assert!(!term.contains("SIGKILL"));
    assert!(!term.contains("pkill"));
    assert!(!term.contains("killall"));
    assert!(!term.contains("lcc-helper.py"));
    // Called during prerm and also postinst for legacy instances whose old
    // prerm predates GUI shutdown.
    let prerm = MAINTAIN
        .split("def prerm(")
        .nth(1)
        .unwrap()
        .split("def main(")
        .next()
        .unwrap();
    assert_eq!(prerm.matches("terminate_lcc_gui_processes()").count(), 1);
    let post = MAINTAIN
        .split("def postinst_configure(")
        .nth(1)
        .unwrap()
        .split("def fan_status_safe(")
        .next()
        .unwrap();
    assert_eq!(post.matches("terminate_lcc_gui_processes()").count(), 1);
    // No forced SIGKILL anywhere in maintainer logic or helper shutdown.
    assert!(!MAINTAIN.contains("SIGKILL"));
}

#[test]
fn gui_handles_sigterm_and_prevents_duplicate_instances() {
    assert!(LIFECYCLE.contains("pub fn install_signal_handlers()"));
    assert!(LIFECYCLE.contains("libc::SIGTERM"));
    assert!(LIFECYCLE.contains("pub fn acquire_single_instance()"));
    assert!(LIFECYCLE.contains("libc::flock"));
    assert!(LIFECYCLE.contains("libc::LOCK_EX | libc::LOCK_NB"));
    assert!(MAIN.contains("lifecycle::acquire_single_instance()"));
    assert!(MAIN.contains("lifecycle::install_signal_handlers()"));
    assert!(MAIN.contains("InstanceError::AlreadyRunning"));
    assert!(APP.contains("lifecycle::shutdown_requested()"));
    // SIGTERM path closes the tray and quits through the normal GPUI path.
    let tick = APP
        .split("let alive = this")
        .nth(1)
        .unwrap()
        .split(".is_ok()")
        .next()
        .unwrap();
    assert!(tick.contains("if lifecycle::shutdown_requested()"));
    assert!(tick.contains("tray.shutdown()"));
    assert!(tick.contains("cx.quit()"));
    // Tray Stop releases the D-Bus service name (StatusNotifierItem removed).
    assert!(TRAY.contains("Stop,"));
    assert!(TRAY.contains("pub fn shutdown(&self)"));
    assert!(TRAY.contains("TrayCommand::Stop =>"));
    assert!(TRAY.contains("break;"));
    assert!(MAIN.contains("tray_controller.shutdown()"));
}

#[test]
fn shared_suspend_hibernate_toggle_replaces_behavior_row() {
    assert_eq!(
        t(Language::En, "restore_fan_after_suspend_hibernate"),
        "Restore fan profile after suspend or hibernate"
    );
    assert_eq!(
        t(Language::De, "restore_fan_after_suspend_hibernate"),
        "Lüfterprofil nach Standby oder Ruhezustand wiederherstellen"
    );
    assert_eq!(
        t(Language::En, "restore_fan_after_suspend_hibernate_desc"),
        "Automatically restore the previously active custom fan profile after waking from suspend or hibernation."
    );
    assert_eq!(
        t(Language::De, "restore_fan_after_suspend_hibernate_desc"),
        "Stellt nach dem Aufwachen aus dem Standby oder Ruhezustand automatisch das zuvor aktive benutzerdefinierte Lüfterprofil wieder her."
    );
    let settings = APP
        .split("fn settings_page(")
        .nth(1)
        .unwrap()
        .split("fn diagnostics_page(")
        .next()
        .unwrap();
    assert!(!settings.contains("\"hibernate_behavior\""));
    assert!(!settings.contains("hib-behavior"));
    assert!(!settings.contains("hibernate_behavior_unavailable_desc"));
    assert!(settings.contains("restore_fan_after_suspend_hibernate"));
    assert!(settings.contains("restore_fan_after_suspend_hibernate_desc"));
    assert!(settings.contains("\"restore-fan-pm\""));
    assert!(settings.contains("Self::toggle_restore_fan_after_pm"));
    // Four settings rows in Power & Persistence: boot restore, shared PM
    // restore, preserve firmware automatic, and Hibernation.
    let panel = settings
        .split("let persistence =")
        .nth(1)
        .unwrap()
        .split("let about =")
        .next()
        .unwrap();
    assert_eq!(panel.matches(".child(row(").count(), 3);
    assert_eq!(panel.matches(".child(row_with_text(").count(), 1);
    assert!(panel.contains("\"persist_fan_after_boot\""));
    assert!(panel.contains("\"preserve_firmware_automatic\""));
    assert!(panel.contains("\"hibernate_status\""));
    // Permanent Check prerequisites button is gone; contextual retry remains.
    assert!(!settings.contains("hib-check"));
    assert!(!settings.contains("hibernate_check_productive"));
    assert!(settings.contains("hib-retry"));
    assert!(settings.contains("hibernate_retry_check"));
    // Shared toggle stays usable when Hibernate is not configured and routes
    // through the central gate/qualified helper command only.
    let toggle = APP
        .split("fn toggle_restore_fan_after_pm(")
        .nth(1)
        .unwrap()
        .split("fn toggle_preserve_fw_auto(")
        .next()
        .unwrap();
    assert!(toggle.contains("HardwareRequest::SetFanResumeReapply(next)"));
    assert!(toggle.contains("self.schedule("));
    assert!(!toggle.contains("run_helper("));
    assert!(!toggle.contains("hibernate_available"));
    assert!(!toggle.contains("fan_call"));
    let prod = include_str!("../src/productive.rs");
    assert!(prod.contains("\"fan-resume-reapply\""));
    assert!(prod.contains("SetFanResumeReapply(enabled)"));
    let helper = include_str!("../helper/lcc-helper.py");
    assert!(helper.contains("def op_fan_resume_reapply("));
    assert!(helper.contains("resume-reapply-enable"));
    assert!(helper.contains("resume-reapply-disable"));
    assert!(helper.contains("\"fan-resume-reapply\": op_fan_resume_reapply"));
    // Existing validated sleep/resume lifecycle mechanisms remain untouched.
    let service = include_str!("../runtime/tools/fan_lifecycle/xmg_fan_service.py");
    assert!(service.contains("def suspend_prepare("));
    assert!(service.contains("def resume_observe("));
    assert!(service.contains("def _maybe_retry_resume_reapply("));
    // Explicit opt-in restart persistence is wired through the existing
    // central gate/helper and qualified service apply path (not a direct write).
    let persist_toggle = APP
        .split("fn toggle_persist_boot(")
        .nth(1)
        .unwrap()
        .split("fn toggle_restore_fan_after_pm(")
        .next()
        .unwrap();
    assert!(persist_toggle.contains("HardwareRequest::SetFanBootRestore(next)"));
    assert!(persist_toggle.contains("self.schedule("));
    assert!(!persist_toggle.contains("run_helper("));
    assert!(!persist_toggle.contains("fan_call"));
    assert!(prod.contains("\"fan-boot-restore\""));
    assert!(prod.contains("SetFanBootRestore(enabled)"));
    assert!(helper.contains("def op_fan_boot_restore("));
    assert!(helper.contains("\"fan-boot-restore\": op_fan_boot_restore"));
    assert!(service.contains("def _maybe_boot_restore("));
    assert!(service.contains("boot-restore-enable"));
    assert!(service.contains("boot-restore-disable"));
    assert!(service.contains("save_boot_restore_target"));
    assert!(service.contains("clear_boot_restore_target"));
    let store = include_str!("../runtime/tools/fan_lifecycle/profile_store.py");
    assert!(store.contains("SCHEMA_BOOT_RESTORE"));
    assert!(store.contains("def load_boot_restore("));
    assert!(APP.contains("sync_persist_fan_after_boot_from_helper"));
}

#[test]
fn legacy_suspend_and_hibernate_preferences_migrate_conservatively() {
    let parse = |extra: &str| -> AppConfig {
        serde_json::from_str(&format!(
            r#"{{
              "schema":"lcc-config-v1","safety_accepted_version":null,"read_only":false,
              "language":"en","start_at_login":false,
              "temperature_unit":"Celsius","persist_fan_after_boot":false,
              {extra},
              "preserve_firmware_automatic":true,"saved_battery_profile":"HighCapacity",
              "saved_fan_mode":"Automatic","saved_fan_profile":null,"saved_turbo":true,
              "active_profile":null,"profiles":[],"rgb_profiles":[],
              "active_rgb_profile":"Fusion","fan_profiles":[]
            }}"#
        ))
        .expect("config parses")
    };
    let cases: [(&str, bool); 7] = [
        (
            r#""resume_reapply":true,"hibernate_behavior":"RestoreAfterResume""#,
            true,
        ),
        (
            r#""resume_reapply":true,"hibernate_behavior":"Never""#,
            false,
        ),
        (
            r#""resume_reapply":false,"hibernate_behavior":"RestoreAfterResume""#,
            false,
        ),
        (r#""resume_reapply":true,"hibernate_behavior":"Ask""#, false),
        (
            r#""resume_reapply":false,"hibernate_behavior":"Never""#,
            false,
        ),
        (
            r#""resume_reapply":true,"hibernate_behavior":"RestoreAfterResume","restore_fan_after_suspend_hibernate":false"#,
            false,
        ),
        (
            r#""resume_reapply":false,"hibernate_behavior":"Never","restore_fan_after_suspend_hibernate":true"#,
            true,
        ),
    ];
    for (extra, expected) in cases {
        let cfg = lcc::config::sanitize_config(parse(extra));
        assert_eq!(
            cfg.restore_fan_after_pm(),
            expected,
            "legacy migration mismatch for {extra}"
        );
        assert_eq!(cfg.restore_fan_after_suspend_hibernate, Some(expected));
        let saved = serde_json::to_string(&cfg).unwrap();
        assert!(saved.contains("restore_fan_after_suspend_hibernate"));
        assert!(!saved.contains("\"resume_reapply\""));
        assert!(!saved.contains("\"hibernate_behavior\""));
    }
}

#[test]
fn confirm_dialog_is_cleaned_and_details_are_collapsible_by_default() {
    let overlay_full = APP
        .split("fn hibernate_overlay(")
        .nth(1)
        .unwrap()
        .split("fn hibernate_remove_overlay(")
        .next()
        .unwrap();
    let overlay = overlay_full
        .split("let p = self.productive.as_ref();")
        .nth(1)
        .unwrap_or(overlay_full);
    // Cleaned header/intro/summary/deactivation hint/confirm label.
    assert!(!overlay.contains("hib-badge"));
    assert!(!overlay.contains("hibernate_setup_productive_badge"));
    assert!(!overlay.contains("hibernate_swap_clarify"));
    assert!(!overlay.contains("hibernate_dialog_path_productive"));
    assert!(!overlay.contains("hibernate_boot_impact_desc"));
    assert!(!overlay.contains("hibernate_rollback_desc"));
    assert!(!overlay.contains("hibernate_dialog_body_productive\",\n"));
    assert!(overlay.contains("hibernate_dialog_body_productive"));
    assert!(overlay.contains("hibernate_disable_hint"));
    assert!(overlay.contains("hibernate_confirm_size_unverified"));
    assert!(overlay.contains("target_encrypted"));
    assert!(overlay.contains("hib-technical-details-toggle"));
    assert!(overlay.contains("Self::toggle_hibernate_details"));
    assert!(overlay.contains("if self.show_hibernate_details"));
    // Exact EN/DE title/intro/buttons/hints/summary.
    assert_eq!(
        t(Language::En, "hibernate_dialog_title_productive"),
        "Confirm Hibernate setup"
    );
    assert_eq!(
        t(Language::En, "hibernate_dialog_body_productive"),
        "Configure hibernation using a dedicated swap file. Administrator authentication is required."
    );
    assert_eq!(
        t(Language::De, "hibernate_dialog_body_productive"),
        "Konfiguriere den Ruhezustand mit einer eigenen Swap-Datei. Administrator-Authentifizierung ist erforderlich."
    );
    assert_eq!(
        t(Language::En, "hibernate_dialog_confirm_productive"),
        "Enable hibernation"
    );
    assert_eq!(
        t(Language::De, "hibernate_dialog_confirm_productive"),
        "Ruhezustand aktivieren"
    );
    assert_eq!(
        t(Language::En, "hibernate_disable_hint"),
        "Hibernation can be disabled again in Settings."
    );
    assert_eq!(
        t(Language::De, "hibernate_disable_hint"),
        "Der Ruhezustand kann in den Einstellungen wieder deaktiviert werden."
    );
    assert_eq!(
        t(Language::En, "hibernate_technical_details"),
        "Technical details"
    );
    assert_eq!(
        t(Language::De, "hibernate_technical_details"),
        "Technische Details"
    );
    // "REAL SYSTEM CHANGE" is removed from both localization tables.
    let i18n = include_str!("../src/i18n.rs");
    assert!(!i18n.contains("REAL SYSTEM CHANGE"));
    assert!(!i18n.contains("ECHTE SYSTEMÄNDERUNG"));
    // Selected size is not repeated in the system-info table; info table has 5 rows.
    let info_table = overlay
        .split("let mut content = div()")
        .nth(1)
        .unwrap()
        .split(".child(\n                div()\n                    .flex()\n                    .flex_col()\n                    .gap(px(6.))")
        .next()
        .unwrap();
    assert!(!info_table.contains("hibernate_info_custom"));
    assert_eq!(info_table.matches("hibernate_info_").count(), 5);
    // Scrollable content and fixed action row avoid clipping.
    assert!(overlay.contains(".max_h(px(510.))"));
    assert!(overlay.contains(".overflow_scroll()"));
    assert!(overlay.contains(".max_h(px(640.))"));
    // Encryption wording is used only when backend-confirmed.
    let prod = include_str!("../src/productive.rs");
    assert!(prod.contains("pub target_encrypted: bool"));
    assert!(prod.contains("encrypted_root_detected"));
}

#[test]
fn power_and_persistence_descriptions_are_user_facing_en_and_de() {
    for (key, expected_en, expected_de) in [
        (
            "persist_fan_after_boot_desc",
            "Automatically restore the previously active custom fan profile after restarting the computer.",
            "Stellt das zuvor aktive benutzerdefinierte Lüfterprofil nach einem Neustart automatisch wieder her.",
        ),
        (
            "restore_fan_after_suspend_hibernate_desc",
            "Automatically restore the previously active custom fan profile after waking from suspend or hibernation.",
            "Stellt nach dem Aufwachen aus dem Standby oder Ruhezustand automatisch das zuvor aktive benutzerdefinierte Lüfterprofil wieder her.",
        ),
        (
            "preserve_firmware_automatic_desc",
            "Keep firmware-controlled cooling active when it was explicitly selected.",
            "Lässt die firmwaregesteuerte Kühlung aktiv, wenn sie ausdrücklich gewählt wurde.",
        ),
    ] {
        assert_eq!(t(Language::En, key), expected_en, "{key}");
        assert_eq!(t(Language::De, key), expected_de, "{key}");
        assert!(!expected_en.to_lowercase().contains("optional"));
        assert!(!expected_en.to_lowercase().contains("default off"));
        assert!(!expected_de.to_lowercase().contains("optional"));
    }
    assert_eq!(
        t(Language::En, "hibernate_swap_clarify"),
        "Your existing system swap remains unchanged."
    );
    assert_eq!(
        t(Language::De, "hibernate_swap_clarify"),
        "Der bestehende System-Swap bleibt unverändert."
    );
    for lang in [Language::En, Language::De] {
        assert!(!t(lang, "hibernate_check_result").contains("phase"));
        assert!(!t(lang, "hibernate_check_result").contains("Phase"));
    }
}
