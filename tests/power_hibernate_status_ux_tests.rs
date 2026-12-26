// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Contract checks for the Power & Persistence simplification, automatic
//! Hibernate status verification without recurring admin prompts, and the
//! shared suspend/hibernate fan-profile restore toggle.

use lcc::i18n::t;
use lcc::model::{AppConfig, HibernateVerification, Language};

const APP: &str = include_str!("../src/app.rs");
const PRODUCTIVE: &str = include_str!("../src/productive.rs");
const MODEL: &str = include_str!("../src/model.rs");
const CONFIG: &str = include_str!("../src/config.rs");
const HELPER: &str = include_str!("../helper/lcc-helper.py");
const COMPAT: &str = include_str!("../runtime/tools/fan_lifecycle/hibernate_compat.py");
const SERVICE: &str = include_str!("../runtime/tools/fan_lifecycle/xmg_fan_service.py");

fn body<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split(start)
        .nth(1)
        .unwrap_or_else(|| panic!("missing {start}"))
        .split(end)
        .next()
        .unwrap_or_else(|| panic!("missing {end}"))
}

#[test]
fn hibernate_status_row_uses_concrete_states_instead_of_check_required() {
    assert!(!APP.contains("hibernate_configured_unverified"));
    for (key, en, de) in [
        ("hibernate_status", "Hibernation", "Ruhezustand"),
        (
            "hibernate_status_not_configured",
            "Not configured",
            "Nicht eingerichtet",
        ),
        (
            "hibernate_status_enabled",
            "Enabled · {0} GiB dedicated swap",
            "Aktiviert · {0} GiB eigene Swap-Datei",
        ),
        (
            "hibernate_status_configured",
            "Configured · {0} GiB dedicated swap",
            "Eingerichtet · {0} GiB eigene Swap-Datei",
        ),
        (
            "hibernate_status_restart_required",
            "Restart required to complete hibernation setup.",
            "Neustart erforderlich, um die Einrichtung des Ruhezustands abzuschließen.",
        ),
        (
            "hibernate_status_verify_required",
            "Administrator verification is required to confirm hibernation readiness.",
            "Administratorprüfung erforderlich, um die Bereitschaft des Ruhezustands zu bestätigen.",
        ),
        (
            "hibernate_status_changed",
            "The hibernation configuration changed. Verify again.",
            "Die Ruhezustand-Konfiguration wurde geändert. Bitte erneut prüfen.",
        ),
        (
            "hibernate_status_check_failed",
            "Hibernation check failed. You can retry the check.",
            "Ruhezustand-Prüfung fehlgeschlagen. Die Prüfung kann erneut versucht werden.",
        ),
        (
            "hibernate_status_enabled_external",
            "Enabled · {0} GiB swap",
            "Aktiviert · {0} GiB Swap",
        ),
        (
            "hibernate_status_configured_external",
            "Configured · {0} GiB swap",
            "Eingerichtet · {0} GiB Swap",
        ),
        ("hibernate_retry_check", "Retry check", "Erneut prüfen"),
    ] {
        assert_eq!(t(Language::En, key), en, "{key}");
        assert_eq!(t(Language::De, key), de, "{key}");
    }
    for key in [
        "hibernate_issue_system_blocked",
        "hibernate_issue_missing_resume",
        "hibernate_issue_insufficient_swap",
        "hibernate_issue_efi",
        "hibernate_issue_not_ready",
        "hibernate_status_enabled_nosize",
        "hibernate_status_configured_nosize",
    ] {
        for lang in [Language::En, Language::De] {
            let v = t(lang, key);
            assert_ne!(v, "?", "missing {key} for {lang:?}");
            assert!(!v.trim().is_empty());
        }
    }
    let settings = body(APP, "fn settings_page(", "fn diagnostics_page(");
    for needle in [
        "hib_status_text",
        "hib_explanation_key",
        "hib_restart",
        "hib_check_needed",
        "hib_removal_offered",
        "hib_setup_allowed",
        "format_gib_value(h.swap_size_bytes)",
        "hibernate_status_restart_required",
        "hibernate_status_verify_required",
        "hibernate_status_changed",
        "hibernate_status_check_failed",
        "hibernate_retry_check",
        "hibernate_issue_key(h)",
    ] {
        assert!(settings.contains(needle), "settings missing {needle}");
    }
    assert!(APP.contains("fn hibernate_issue_key("));
    assert!(APP.contains("fn format_gib_value("));
}

#[test]
fn status_uses_live_unprivileged_facts_and_never_trusts_swapfile_alone() {
    let merge = body(
        PRODUCTIVE,
        "fn merge_hibernate_status_value(",
        "fn privileged_status_received(",
    );
    assert!(merge.contains("self.hibernate.managed = hib"));
    assert!(merge.contains("restart_required"));
    assert!(merge.contains("logind_can_hibernate"));
    assert!(merge.contains("generated_after_boot"));
    assert!(merge.contains("mtime_epoch"));
    assert!(merge.contains("size_bytes"));
    assert!(PRODUCTIVE.contains("fn reconcile_hibernate_snapshot("));
    assert!(PRODUCTIVE.contains("fn apply_cached_hibernate_verification("));
    assert!(PRODUCTIVE.contains("fn hibernate_cache_matches("));
    assert!(PRODUCTIVE.contains("verification_stale = true"));
    assert!(PRODUCTIVE.contains("self.hibernate.privileged_verified = true"));
    // The unprivileged probe is honest: it never marks hibernate available.
    let read = body(PRODUCTIVE, "fn read_hibernate_info()", "fn detect_rgb_usb(");
    assert!(read.contains("available: false"));
    assert!(read.contains("restart_required"));
    assert!(read.contains("initrd_mtime_secs"));
    // Helper reports restart requirement and logind authorization separately.
    assert!(COMPAT.contains("generated_after_boot"));
    assert!(COMPAT.contains("restart_required"));
    assert!(COMPAT.contains("logind_can_hibernate"));
    assert!(HELPER.contains("collect_readonly_probe(include_logind=True)"));
    // Removal is only offered for the LCC-managed record, never foreign configs.
    let removal = body(PRODUCTIVE, "pub fn removal_offered(", "}\n");
    assert!(removal.contains("self.managed"));
}

#[test]
fn automatic_checks_use_unprivileged_polling_and_retry_is_user_triggered() {
    let goto = body(APP, "pub fn goto(", "fn select_profile_row(");
    assert!(goto.contains("if page == Page::Settings"));
    assert!(goto.contains("self.request_unprivileged_hibernate_refresh()"));
    let nav = body(APP, "pub fn navigate_to_page(", "fn tray_fan_boost_state(");
    assert!(nav.contains("self.request_unprivileged_hibernate_refresh()"));
    let refresh = body(
        APP,
        "fn request_unprivileged_hibernate_refresh(",
        "fn persist_last_rgb_preview(",
    );
    assert!(!refresh.contains("request_helper_status"));
    assert!(!refresh.contains("run_helper"));
    let retry = body(
        APP,
        "fn retry_hibernate_check(",
        "fn hibernate_size_limits(",
    );
    assert!(retry.contains("request_helper_status(cx)"));
    assert!(retry.contains("self.hibernate_checked = true"));
    let settings = body(APP, "fn settings_page(", "fn diagnostics_page(");
    assert!(settings.contains(".when(hib_check_needed"));
    assert!(!settings.contains("hib-check"));
    assert!(!settings.contains("hibernate_check_productive"));
    // Successful setup/removal automatically applies the returned helper
    // status and persists the revalidatable verification snapshot.
    let tick = body(
        APP,
        "pub fn tick(&mut self) -> bool {",
        "let music_snapshot",
    );
    assert!(tick.contains("p.apply_helper_status(&st)"));
    assert!(tick.contains("self.sync_hibernate_verification_cache()"));
    assert!(APP.contains("p.set_hibernate_verification_cache(cfg.hibernate_verification.clone())"));
    // Diagnostics stays the place for technical detail.
    assert!(APP.contains("restart_required={}"));
    assert!(APP.contains("logind={}"));
    assert!(APP.contains("verification_stale={}"));
}

#[test]
fn verification_cache_roundtrips_and_invalid_values_are_dropped() {
    let cache = HibernateVerification {
        kernel_release: "7.0.0-48-generic".into(),
        initrd_path: "/boot/initrd.img-7.0.0-48-generic".into(),
        initrd_mtime_secs: 100,
        initrd_size_bytes: 200,
        swap_path: "/swap.hibernate".into(),
        swap_size_bytes: 20 * 1024 * 1024 * 1024,
        managed: true,
        status_code: "available".into(),
        available: true,
    };
    let cfg = AppConfig {
        hibernate_verification: Some(cache.clone()),
        ..AppConfig::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let parsed: AppConfig = serde_json::from_str(&json).unwrap();
    let sanitized = lcc::config::sanitize_config(parsed);
    assert_eq!(sanitized.hibernate_verification, Some(cache));
    assert!(MODEL.contains("pub struct HibernateVerification"));
    assert!(CONFIG.contains("if !valid {"));
    let mut bad: AppConfig = serde_json::from_str(&json).unwrap();
    bad.hibernate_verification.as_mut().unwrap().swap_size_bytes = 0;
    assert!(
        lcc::config::sanitize_config(bad)
            .hibernate_verification
            .is_none()
    );
}

#[test]
fn shared_toggle_uses_existing_validated_lifecycle_and_gate() {
    let op = body(
        HELPER,
        "def op_fan_resume_reapply(",
        "def op_battery_set_profile(",
    );
    assert!(op.contains("_check_fingerprint()"));
    assert!(op.contains("_require_types(params, {\"enabled\"})"));
    assert!(op.contains("type(enabled) is not bool"));
    assert!(op.contains("\"resume-reapply-enable\" if enabled else \"resume-reapply-disable\""));
    assert!(!op.contains("subprocess"));
    assert!(!op.contains("write_control"));
    assert!(!op.contains("0x"));
    // Existing physically validated suspend/resume and delayed hibernate paths
    // stay in place; only the persisted user setting is updated.
    assert!(SERVICE.contains("if cmd in (\"resume-reapply-enable\", \"resume-reapply-disable\")"));
    assert!(SERVICE.contains("def suspend_prepare("));
    assert!(SERVICE.contains("def resume_observe("));
    assert!(SERVICE.contains("def _maybe_retry_resume_reapply("));
    assert!(SERVICE.contains("no_pre_suspend_active_custom_intent"));
    // Toggle state is written only after a successful helper acknowledgement.
    let complete = body(APP, "fn complete_productive_op(", "fn finish_pending(");
    assert!(complete.contains("HardwareRequest::SetFanResumeReapply(enabled)"));
    assert!(complete.contains("self.cfg.restore_fan_after_suspend_hibernate = Some(*enabled)"));
    let toggle = body(
        APP,
        "fn toggle_restore_fan_after_pm(",
        "fn toggle_preserve_fw_auto(",
    );
    assert!(toggle.contains("self.schedule("));
    let before_schedule = toggle.split("let _ = self.schedule(").next().unwrap();
    let productive_part = before_schedule
        .split("if self.pending.is_some()")
        .nth(1)
        .unwrap();
    assert!(!productive_part.contains("save_cfg"));
    assert!(!productive_part.contains("restore_fan_after_suspend_hibernate"));
}

#[test]
fn remove_visibility_is_independent_of_verification_and_managed_detection() {
    let removal = body(PRODUCTIVE, "pub fn removal_offered(", "}\n");
    assert!(removal.contains("if self.managed"));
    assert!(removal.contains("else if self.privileged_verified"));
    assert!(removal.contains("self.lcc_managed_candidate()"));
    assert!(!removal.contains("self.available &&"));
    assert!(!removal.contains("self.restart_required"));
    let candidate = body(PRODUCTIVE, "pub fn lcc_managed_candidate(", "}\n");
    assert!(candidate.contains("self.lcc_fstab_line_present"));
    assert!(candidate.contains("self.lcc_dracut_conf_present"));
    assert!(candidate.contains("self.initrd_present"));
    assert!(PRODUCTIVE.contains("/swap.hibernate none swap sw 0 0"));
    assert!(PRODUCTIVE.contains("/swap.hibernate none swap sw,pri=10 0 0"));
    let settings = body(APP, "fn settings_page(", "fn diagnostics_page(");
    assert!(settings.contains(".when(hib_removal_offered"));
    assert!(settings.contains("hib_removal_offered"));
    assert!(settings.contains("h.lcc_managed_candidate()"));
}

#[test]
fn retry_status_race_reapplies_cache_and_reports_failures() {
    let tick = body(APP, "if let Some(rx) = &self.prod_rx {", "let due = self");
    assert!(
        tick.contains(
            "let stale_refresh = self.prod_rx_generation != self.helper_status_generation"
        )
    );
    assert!(tick.contains("if stale_refresh"));
    assert!(tick.contains("p.set_hibernate_verification_cache("));
    assert!(tick.contains("self.cfg.hibernate_verification.clone()"));
    assert!(APP.contains("self.prod_rx_generation = self.helper_status_generation"));
    assert!(
        APP.contains(
            "self.helper_status_generation = self.helper_status_generation.wrapping_add(1)"
        )
    );
    let sync = body(
        APP,
        "fn sync_hibernate_verification_cache(",
        "fn request_unprivileged_hibernate_refresh(",
    );
    assert!(sync.contains("p.hibernate_verification_cache = snapshot.clone()"));
    let apply = body(
        PRODUCTIVE,
        "pub fn apply_helper_status(",
        "/// Apply the privileged helper",
    );
    assert!(
        apply
            .contains("self.hibernate_verification_cache = self.hibernate_verification_snapshot()")
    );
    let status_err = body(
        APP,
        "Err(e) => {\n                            if let Some(p) = &mut self.productive",
        "changed = true;",
    );
    assert!(status_err.contains("self.hibernate_check_failed = true"));
    assert!(status_err.contains("self.set_status(e.key()"));
}

#[test]
fn hibernate_swap_priority_uses_kernel_automatic_negative_priority() {
    let compat = include_str!("../runtime/tools/fan_lifecycle/hibernate_compat.py");
    let setup = include_str!("../runtime/tools/fan_lifecycle/xmg_hibernate_setup.py");
    assert!(compat.contains("FSTAB_OPTIONS = \"sw\""));
    assert!(!compat.contains("FSTAB_OPTIONS = \"sw,pri=10\""));
    assert!(setup.contains("argv = [\"swapon\", target_path]"));
    assert!(!setup.contains("\"--priority\""));
    assert!(compat.contains("def _select_swap_for_hibernation("));
    assert!(compat.contains("s.get(\"path\") == DEFAULT_HIBERNATE_SWAP_PATH"));
    assert!(PRODUCTIVE.contains("candidate_is_hibernate"));
    assert!(!HELPER.contains("--priority"));
    assert_eq!(
        t(Language::En, "hibernate_details_fstab"),
        "Adds the exact /etc/fstab entry: /swap.hibernate none swap sw 0 0"
    );
}
