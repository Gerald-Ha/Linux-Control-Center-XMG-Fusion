// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Contract and behavior checks for the contextual hardware-control consent
//! revision. The central gate/controller are pure code exercised directly;
//! app-wiring invariants are checked against the actual source so that no tab
//! can reintroduce redundant consent logic or bypass the qualified path.

use lcc::consent::{
    ConsentController, WriteGateDecision, consent_version_valid, evaluate_write_gate,
};
use lcc::i18n::{DE, EN, t};
use lcc::model::{BackendError, Language};

const APP: &str = include_str!("../src/app.rs");
const CONSENT: &str = include_str!("../src/consent.rs");

fn body<'a>(source: &'a str, start_marker: &str, end_marker: &str) -> &'a str {
    source
        .split(start_marker)
        .nth(1)
        .unwrap_or_else(|| panic!("missing start marker: {start_marker}"))
        .split(end_marker)
        .next()
        .unwrap_or_else(|| panic!("missing end marker: {end_marker}"))
}

#[allow(clippy::too_many_arguments)]
fn gate(
    safety: bool,
    read_only: bool,
    productive: bool,
    consent: bool,
    helper: bool,
    supported: bool,
    available: bool,
    fault: bool,
) -> WriteGateDecision {
    evaluate_write_gate(
        safety, read_only, productive, consent, helper, supported, available, fault,
    )
}

#[test]
fn localizes_the_hardware_consent_dialog_exactly_in_english_and_german() {
    assert_eq!(
        t(Language::En, "productive_consent_title"),
        "Enable hardware control?"
    );
    assert_eq!(
        t(Language::De, "productive_consent_title"),
        "Hardwaresteuerung aktivieren?"
    );
    assert_eq!(
        t(Language::En, "productive_consent_body"),
        "Allow Linux Control Center to manage supported hardware features through its privileged system service. All built-in safety mechanisms remain active."
    );
    assert_eq!(
        t(Language::De, "productive_consent_body"),
        "Erlaube Linux Control Center, unterstützte Hardwarefunktionen über seinen privilegierten Systemdienst zu verwalten. Alle integrierten Sicherheitsmechanismen bleiben aktiv."
    );
    assert_eq!(
        t(Language::En, "settings_consent_desc"),
        t(Language::En, "productive_consent_body")
    );
    assert_eq!(
        t(Language::De, "settings_consent_desc"),
        t(Language::De, "productive_consent_body")
    );
    assert_eq!(
        t(Language::En, "productive_consent_accept"),
        "Allow hardware control"
    );
    assert_eq!(
        t(Language::De, "productive_consent_accept"),
        "Hardwaresteuerung erlauben"
    );
    assert_eq!(t(Language::En, "productive_consent_decline"), "Cancel");
    assert_eq!(t(Language::De, "productive_consent_decline"), "Abbrechen");
    assert!(!t(Language::En, "productive_consent_declined").is_empty());
    assert!(!t(Language::De, "productive_consent_declined").is_empty());
    assert_eq!(EN.len(), DE.len());
}

#[test]
fn visible_consent_and_safety_texts_have_no_internal_research_identifiers() {
    let keys = [
        "productive_consent_title",
        "productive_consent_body",
        "productive_consent_accept",
        "productive_consent_decline",
        "productive_consent_declined",
        "productive_consent_required_hint",
        "settings_consent_desc",
        "prod_consent_manage",
        "safe_dummy", // probe: returns '?' and must be detected below
    ];
    let forbidden = [
        "phase",
        "2026",
        "phase41",
        "productive-consent",
        "consent-version",
        "master reference",
        "mock",
        "prototype",
        "prototyp",
        "audio",
        "aufnahme",
        "recording",
        "v1",
    ];
    for lang in [Language::En, Language::De] {
        for key in &keys[..keys.len() - 1] {
            let value = t(lang, key);
            assert_ne!(value, "?", "missing translation key {key}");
            assert!(!value.trim().is_empty(), "empty translation for {key}");
            let lower = value.to_lowercase();
            for bad in forbidden {
                assert!(
                    !lower.contains(bad),
                    "visible text for {key} contains internal/removed term {bad:?}: {value}"
                );
            }
        }
    }
    // Probe still resolves to '?' (keeps the missing-key policy explicit).
    assert_eq!(t(Language::En, "safe_dummy"), "?");

    for lang in [Language::En, Language::De] {
        for key in [
            "safety_dialog_title",
            "safety_dialog_unoff",
            "safety_dialog_hardware",
            "safety_dialog_compat",
            "safety_dialog_risk",
            "safety_dialog_disclaimer",
            "safety_dialog_note",
            "safety_dialog_accept_button",
            "safety_dialog_readonly_button",
            "safety_accepted",
        ] {
            let value = t(lang, key);
            assert_ne!(value, "?", "missing safety string {key}");
            let lower = value.to_lowercase();
            for bad in [
                "phase",
                "2026",
                "master reference",
                "frozen",
                "eingefroren",
                "ubuntu 26",
                "7.0.0-48",
                "version-bound",
                "versionsgebunden",
                "prototype",
                "prototyp",
                "mock",
            ] {
                assert!(
                    !lower.contains(bad),
                    "safety dialog string {key} exposes internal term {bad:?}: {value}"
                );
            }
        }
    }
}

#[test]
fn first_install_without_consent_opens_dialog_only_when_preconditions_pass() {
    // Valid safety ack, productive mode, helper/hardware healthy, no consent.
    assert_eq!(
        gate(true, false, true, false, true, true, true, false),
        WriteGateDecision::ConsentRequired
    );
    // Read-only mode, missing safety ack, helper/hardware/fault blocks win first.
    assert_eq!(
        gate(true, true, true, false, true, true, true, false),
        WriteGateDecision::Blocked(BackendError::ReadOnlyMode)
    );
    assert_eq!(
        gate(false, false, true, false, true, true, true, false),
        WriteGateDecision::Blocked(BackendError::ReadOnlyMode)
    );
    assert_eq!(
        gate(true, false, true, false, false, true, true, false),
        WriteGateDecision::Blocked(BackendError::PrivilegedHelperRequired)
    );
    assert_eq!(
        gate(true, false, true, false, true, true, true, true),
        WriteGateDecision::Blocked(BackendError::FaultDetected)
    );
}

#[test]
fn existing_valid_consent_allows_without_prompt_and_outdated_consent_requires_prompt() {
    assert_eq!(
        gate(true, false, true, true, true, true, true, false),
        WriteGateDecision::Allow
    );
    assert!(consent_version_valid(Some("current"), "current"));
    assert!(!consent_version_valid(None, "current"));
    assert!(!consent_version_valid(Some("outdated"), "current"));
    assert!(!consent_version_valid(Some(""), "current"));
    assert_eq!(
        gate(true, false, true, false, true, true, true, false),
        WriteGateDecision::ConsentRequired
    );
}

#[test]
fn approval_continues_the_requested_action_exactly_once_and_rejection_never_executes() {
    let mut controller: ConsentController<&'static str> = ConsentController::default();
    // Hardware action without consent: deferred, not executed.
    controller.defer("apply-battery-balanced");
    let mut executed = Vec::new();
    if gate(true, false, true, true, true, true, true, false) == WriteGateDecision::Allow
        && let Some(action) = controller.take_resume()
    {
        executed.push(action);
    }
    assert_eq!(executed, vec!["apply-battery-balanced"]);
    // Second accept / double click does not replay the command.
    assert!(controller.take_resume().is_none());

    controller.defer("apply-rgb");
    controller.reject();
    assert!(!controller.is_waiting());
    if let Some(action) = controller.take_resume() {
        executed.push(action);
    }
    assert_eq!(executed, vec!["apply-battery-balanced"]);
}

#[test]
fn consent_never_replaces_non_consent_safety_checks() {
    // Even after approval the gate still requires every other precondition.
    assert_eq!(
        gate(true, false, true, true, false, true, true, false),
        WriteGateDecision::Blocked(BackendError::PrivilegedHelperRequired)
    );
    assert_eq!(
        gate(true, false, true, true, true, false, true, false),
        WriteGateDecision::Blocked(BackendError::UnsupportedHardware)
    );
    assert_eq!(
        gate(true, false, true, true, true, true, false, false),
        WriteGateDecision::Blocked(BackendError::HardwareUnavailable)
    );
}

#[test]
fn read_only_monitoring_and_temporary_selection_never_open_consent_dialog() {
    // Pure gate: a consent-less non-write path is never ConsentRequired.
    assert_ne!(
        gate(true, true, true, false, true, true, true, false),
        WriteGateDecision::ConsentRequired
    );
    // Opening pages and temporary editing invoke no hardware gate.
    for (start, end) in [
        ("fn goto(", "fn select_profile_row("),
        ("fn select_battery_profile(", "fn apply_battery_profile("),
        ("fn select_fan_preset(", "fn open_fan_profile_dialog("),
    ] {
        let section = body(APP, start, end);
        for forbidden in [
            "schedule(",
            "request_hardware_action(",
            "show_prod_consent = true",
            "write_block(",
        ] {
            assert!(
                !section.contains(forbidden),
                "read-only/temporary UI path {start} must not invoke {forbidden}"
            );
        }
    }
}

#[test]
fn central_gate_is_the_only_route_to_hardware_actions() {
    // All scheduled operations go through the single request/consent gate.
    let schedule = body(APP, "fn schedule(", "fn request_hardware_action(");
    assert_eq!(schedule.matches("request_hardware_action(").count(), 1);
    assert!(!schedule.contains("execute_hardware_action("));
    assert!(!schedule.contains("start_productive_op("));
    assert!(!schedule.contains("run_helper("));

    // start_productive_op is invoked only by execute_pending_action.
    assert_eq!(APP.matches("self.start_productive_op(op)").count(), 1);
    let exec = body(APP, "fn execute_pending_action(", "fn finish_pending(");
    assert!(exec.contains("self.start_productive_op(op)"));

    // The only places opening the dialog are manual Settings management and
    // the central gate; a rejected non-consent block never opens it.
    assert_eq!(APP.matches("self.show_prod_consent = true;").count(), 2);
    // Every user tab's hardware write handler routes through schedule/request.
    for handler in [
        "fn apply_selected_profile(",
        "fn apply_battery_profile(",
        "fn restore_battery_default(",
        "fn toggle_turbo(",
        "fn apply_curve(",
        "fn restore_fan_automatic_inner(",
        "fn toggle_fan_boost_inner(",
        "fn rgb_layout_light(",
    ] {
        let start = APP
            .find(handler)
            .unwrap_or_else(|| panic!("missing {handler}"));
        let rest = &APP[start..];
        let end = rest.find("\n    fn ").unwrap();
        let handler_body = &rest[..end];
        assert!(
            handler_body.contains("self.schedule("),
            "{handler} must route through central schedule()"
        );
    }
    for handler in ["fn rgb_music_start(", "fn confirm_hibernate_setup("] {
        let start = APP.find(handler).unwrap();
        let rest = &APP[start..];
        let end = rest.find("\n    fn ").unwrap();
        assert!(
            rest[..end].contains("self.request_hardware_action("),
            "{handler} must route through central request_hardware_action()"
        );
    }
    // No redundant per-tab consent write checks: the decision is produced once
    // in write_block() and consumed once in request_hardware_action().
    assert_eq!(
        APP.matches("BackendError::ProductiveConsentRequired")
            .count(),
        2
    );
    let gate_body = body(APP, "pub fn write_block(", "pub fn can_write(");
    assert!(gate_body.contains("BackendError::ProductiveConsentRequired"));
    let request_body = body(
        APP,
        "fn request_hardware_action(",
        "fn execute_hardware_action(",
    );
    assert!(request_body.contains("BackendError::ProductiveConsentRequired"));
    assert!(CONSENT.contains("WriteGateDecision::ConsentRequired"));
}

#[test]
fn approval_persists_consent_rechecks_and_resumes_once() {
    let accept = body(
        APP,
        "fn accept_productive_consent(",
        "fn open_prod_consent(",
    );
    assert!(accept.contains("if !self.show_prod_consent"));
    assert_eq!(
        accept
            .matches(
                "self.cfg.productive_consent_version = Some(PRODUCTIVE_CONSENT_VERSION.into());"
            )
            .count(),
        1
    );
    assert_eq!(accept.matches("self.consent.take_resume()").count(), 1);
    assert_eq!(
        accept
            .matches("self.execute_hardware_action(action, cx)")
            .count(),
        1
    );
    assert!(accept.contains("match self.write_block()"));
    assert!(!accept.contains("run_helper("));
    assert!(!accept.contains("start_productive_op("));
    // Resume runs only after the rechecked write gate returns None/Allow.
    let recheck = body(accept, "match self.write_block()", "Some(err)");
    assert!(recheck.contains("None =>"));
    assert!(recheck.contains("self.execute_hardware_action(action, cx)"));
}

#[test]
fn rejection_saves_no_consent_hardware_state_or_applied_config() {
    let close = body(APP, "fn close_prod_consent(", "fn open_rgb_mode_help(");
    assert!(close.contains("self.consent.reject()"));
    assert!(!close.contains("self.save_cfg()"));
    assert!(!close.contains("productive_consent_version ="));
    assert!(!close.contains("execute_hardware_action("));
    assert!(!close.contains("execute_pending_action("));
    assert!(!close.contains("start_productive_op("));
    assert!(!close.contains("run_helper("));
    assert!(close.contains("self.rgb_pending_summary = None"));
    assert!(close.contains("self.rgb_pending_config = None"));
    assert!(close.contains("productive_consent_declined"));
    // Declining never marks a deferred action as applied.
    assert!(!close.contains("rgb_applied_summary"));
    assert!(!close.contains("saved_battery_profile ="));
    assert!(!close.contains("saved_turbo ="));
    assert!(!close.contains("saved_fan_mode ="));

    // Actions persist only after success (not at click/consent time).
    for handler in ["fn toggle_turbo(", "fn restore_fan_automatic_inner("] {
        let start = APP.find(handler).unwrap();
        let rest = &APP[start..];
        let end = rest.find("\n    fn ").unwrap();
        assert!(
            !rest[..end].contains("save_cfg()"),
            "{handler} saves before success"
        );
    }
    let complete_err = body(
        APP,
        "fn complete_productive_op(",
        "if let Some(PendingOp::ApplyProfile(idx)) = &op",
    );
    let err_return = complete_err.find("return;").unwrap();
    let success_save = APP[APP.find("fn complete_productive_op(").unwrap()..]
        .find("self.save_cfg();")
        .unwrap();
    assert!(
        success_save > err_return,
        "config must not be saved on error path"
    );
}

#[test]
fn manual_settings_consent_management_remains_available() {
    assert!(APP.contains("cx.listener(Self::open_prod_consent)"));
    assert!(APP.contains("\"prod-consent-open\""));
    assert!(APP.contains("\"settings_consent_desc\""));
    let open = body(APP, "fn open_prod_consent(", "fn close_prod_consent(");
    assert!(open.contains("self.consent.reject()"));
    assert!(open.contains("self.show_prod_consent = true"));
    assert!(!open.contains("execute_hardware_action("));
    assert!(!open.contains("productive_consent_version = Some"));
}
