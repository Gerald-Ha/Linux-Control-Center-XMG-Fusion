// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Release-level checks for the Hibernate status/removal fix and version 2.0.0
//! metadata (official author/website/repository, GPL-2.0-or-later, package/DKMS version).

use lcc::i18n::t;
use lcc::model::Language;

const APP: &str = include_str!("../src/app.rs");
const PRODUCTIVE: &str = include_str!("../src/productive.rs");
const HELPER: &str = include_str!("../helper/lcc-helper.py");
const MAINTAIN: &str = include_str!("../packaging/maintainer/lcc-maintain.py");
const CARGO_TOML: &str = include_str!("../Cargo.toml");
const DEBIAN_CONTROL: &str = include_str!("../debian/control");
const DEBIAN_COPYRIGHT: &str = include_str!("../debian/copyright");
const DESKTOP: &str = include_str!("../packaging/linux-control-center-xmg.desktop");
const CHANGELOG: &str = include_str!("../debian/changelog");
const HIB_SETUP_PY: &str =
    include_str!("../runtime/tools/fan_lifecycle/xmg_hibernate_setup.py");

fn body<'a>(source: &'a str, start_marker: &str, end_marker: &str) -> &'a str {
    source
        .split(start_marker)
        .nth(1)
        .unwrap_or_else(|| panic!("missing start marker: {start_marker}"))
        .split(end_marker)
        .next()
        .unwrap_or_else(|| panic!("missing end marker: {end_marker}"))
}

#[test]
fn version_and_official_metadata_declare_gpl_2_0_or_later() {
    assert_eq!(lcc::model::APP_VERSION, "5.1.11");
    assert!(CARGO_TOML.contains("version = \"5.1.11\""));
    assert!(CARGO_TOML.contains("license = \"GPL-2.0-or-later\""));
    assert!(CARGO_TOML.contains("authors = [\"Gerald Hasani <contact@gerald-hasani.com>\"]"));
    assert!(CARGO_TOML.contains("repository = \"https://github.com/Gerald-Ha/linux-control-center-xmg\""));
    assert!(CARGO_TOML.contains("homepage = \"https://gerald-hasani.com/\""));
    assert!(DEBIAN_CONTROL.contains("Maintainer: Gerald Hasani <contact@gerald-hasani.com>"));
    assert!(DEBIAN_CONTROL.contains("Homepage: https://gerald-hasani.com/"));
    assert!(DEBIAN_CONTROL.contains("Description:"));
    assert!(DEBIAN_CONTROL.contains("Vcs-Browser: https://github.com/Gerald-Ha/linux-control-center-xmg"));
    assert!(DEBIAN_COPYRIGHT.contains("Source: https://github.com/Gerald-Ha/linux-control-center-xmg"));
    assert!(DEBIAN_COPYRIGHT.contains("Upstream-Contact: Gerald Hasani <contact@gerald-hasani.com>"));
    assert!(DEBIAN_COPYRIGHT.contains("Copyright: Copyright (c) 2026 Gerald Hasani"));
    assert!(DEBIAN_COPYRIGHT.contains("License: GPL-2.0-or-later"));
    assert!(!DEBIAN_COPYRIGHT.contains("License: MIT"));
    assert!(DESKTOP.contains("X-Developer-Website=https://gerald-hasani.com/"));
    assert!(APP.contains("https://gerald-hasani.com/"));
    assert!(APP.contains("Copyright © 2026 Gerald Hasani"));
    assert!(APP.contains("Licensed under GPL-2.0-or-later"));
    assert!(APP.contains("LCC · Version {}"));
    assert!(!APP.contains("MIT License"));
    assert!(CHANGELOG.starts_with("linux-control-center-xmg (5.1.11) "));
    assert!(!lcc::model::APP_VERSION.contains('-'));
}

#[test]
fn hibernate_availability_is_merged_from_privileged_status_after_refresh() {
    let refresh = body(
        PRODUCTIVE,
        "pub fn refresh(&mut self)",
        "pub fn apply_helper_status(",
    );
    let hib_part = body(
        refresh,
        "// Hibernate real read-only probe",
        "// Service / module availability",
    );
    assert!(hib_part.contains("merge_hibernate_status_value"));
    assert!(hib_part.contains("self.snapshot.hibernate_available = self.hibernate.available;"));
    let merge = body(
        PRODUCTIVE,
        "fn merge_hibernate_status_value(&mut self",
        "fn privileged_status_received(",
    );
    assert!(merge.contains("self.hibernate.privileged_verified = true"));
    assert!(merge.contains("self.hibernate.setup_safe = false"));
    assert!(merge.contains("self.hibernate.setup_possible = false"));
    assert!(merge.contains("self.hibernate.setup_blockers.clear()"));
    assert!(merge.contains("self.hibernate.setup_possible = self.hibernate.setup_safe"));
    // Settings must not unconditionally show an actionable setup button.
    assert!(APP.contains("hib_setup_allowed"));
    assert!(APP.contains("hib_removal_offered"));
    let row = body(
        APP,
        ".when(hib_setup_allowed, |el| {",
        ".when(hib_removal_offered, |el| {",
    );
    assert!(row.contains("hibernate_setup_confirm_productive"));
    let prepare_impl = body(APP, "fn hibernate_setup_impl(", "fn hibernate_remove_impl(");
    assert!(prepare_impl.contains("!p.hibernate.setup_allowed()"));
    assert!(!prepare_impl.contains("!self.snapshot().hibernate_available"));
}

#[test]
fn hibernate_removal_uses_existing_safe_rollback_through_central_gate() {
    assert!(APP.contains("show_hibernate_remove_dialog"));
    assert!(APP.contains("\"hib-remove\""));
    assert!(APP.contains("\"hib-remove-confirm\""));
    let confirm = body(
        APP,
        "fn confirm_hibernate_remove(",
        "fn hibernate_setup_impl(",
    );
    assert!(confirm.contains("HardwareAction::HibernateRemove"));
    assert!(confirm.contains("self.request_hardware_action"));
    let dispatch = body(
        APP,
        "fn execute_hardware_action(",
        "fn execute_pending_action(",
    );
    assert!(dispatch.contains("HardwareAction::HibernateRemove => self.hibernate_remove_impl(cx)"));
    let remove = body(APP, "fn hibernate_remove_impl(", "fn export_diagnostics(");
    assert!(remove.contains("\"hibernate-rollback\""));
    assert!(remove.contains("ROLLBACK XMG HIBERNATE SWAP"));
    assert!(remove.contains("\"confirm\": confirm"));
    assert!(remove.contains("p.hibernate.removal_offered()"));
    assert!(remove.contains("productive::run_helper(\"status\""));

    // Helper allowlists the rollback and passes the exact confirmation token
    // to the existing audited module; no generic command or shell is added.
    assert!(HELPER.contains("\"hibernate-rollback\": op_hibernate_rollback"));
    let op = body(HELPER, "def op_hibernate_rollback(", "def op_fan_apply(");
    assert!(op.contains("xmg_hibernate_setup.rollback_setup(confirm=confirm)"));
    // Hibernate is a standardized OS function and must remain independent of
    // the notebook DMI fingerprint.
    assert!(!op.contains("_check_fingerprint()"));
    assert!(op.contains("_require_types(params, {\"confirm\"})"));
    assert!(!op.contains("subprocess"));
    assert!(HIB_SETUP_PY.contains("ROLLBACK XMG HIBERNATE SWAP {path}"));
    assert!(HIB_SETUP_PY.contains("def rollback_setup("));

    // Uninstall / package removal rolls back only the LCC-managed setup and
    // checks the actual 99-xmg-hibernate.conf marker.
    let rollback_maintainer = body(
        MAINTAIN,
        "def rollback_managed_hibernate(",
        "def disable_and_remove_dkms(",
    );
    assert!(rollback_maintainer.contains("rollback_setup(confirm=token)"));
    assert!(rollback_maintainer.contains("99-xmg-hibernate.conf"));
    assert!(!rollback_maintainer.contains("90-xmg-hibernate.conf"));
    assert!(MAINTAIN.contains("if action == \"remove\":\n        rollback_managed_hibernate()"));
}

#[test]
fn hibernate_removal_and_status_strings_are_localized_in_en_and_de() {
    for key in [
        "hibernate_remove",
        "hibernate_remove_dialog_title",
        "hibernate_remove_dialog_body",
        "hibernate_remove_dialog_confirm",
        "hibernate_remove_pending",
        "hibernate_removed",
        "hibernate_remove_failed",
        "hibernate_remove_not_available",
        "hibernate_ready_desc",
        "hibernate_configured_unverified",
        "hibernate_setup_desc_productive",
    ] {
        for lang in [Language::En, Language::De] {
            let v = t(lang, key);
            assert_ne!(v, "?", "missing translation {key} for {lang:?}");
            assert!(!v.trim().is_empty(), "empty translation {key} for {lang:?}");
        }
    }
    assert_eq!(t(Language::En, "hibernate_remove"), "Remove Hibernate");
    assert_eq!(t(Language::De, "hibernate_remove"), "Ruhezustand entfernen");
}
