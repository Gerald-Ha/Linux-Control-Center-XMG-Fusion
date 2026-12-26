// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! UI/contract checks for the configurable Hibernate swap-size dialog and
//! privileged backend validation.

use lcc::i18n::t;
use lcc::model::Language;
use lcc::productive::{HIBERNATE_GIB, setup_size_limits};

const APP: &str = include_str!("../src/app.rs");
const HELPER: &str = include_str!("../helper/lcc-helper.py");
const COMPAT: &str = include_str!("../runtime/tools/fan_lifecycle/hibernate_compat.py");
const SETUP: &str = include_str!("../runtime/tools/fan_lifecycle/xmg_hibernate_setup.py");

#[test]
fn dialog_shows_all_required_information_with_exact_hints_in_en_and_de() {
    assert_eq!(
        t(Language::En, "hibernate_below_recommended_hint"),
        "The selected size is below the recommended value. Hibernation may fail if memory usage exceeds the available hibernation storage."
    );
    assert_eq!(
        t(Language::De, "hibernate_below_recommended_hint"),
        "Die ausgewählte Größe liegt unterhalb der Empfehlung. Der Ruhezustand kann fehlschlagen, wenn die Speicherauslastung den verfügbaren Ruhezustandsspeicher übersteigt."
    );
    assert_eq!(
        t(Language::En, "hibernate_confirm_size"),
        "A dedicated {0} GiB swap file will be created on the encrypted root filesystem. Your existing system swap remains unchanged."
    );
    assert_eq!(
        t(Language::De, "hibernate_confirm_size"),
        "Es wird eine eigene {0}-GiB-Swap-Datei auf dem verschlüsselten Root-Dateisystem erstellt. Der bestehende System-Swap bleibt unverändert."
    );
    assert_eq!(
        t(Language::En, "hibernate_confirm_size_unverified"),
        "A dedicated {0} GiB swap file will be created. Your existing system swap remains unchanged."
    );
    assert_eq!(
        t(Language::De, "hibernate_confirm_size_unverified"),
        "Es wird eine eigene {0}-GiB-Swap-Datei erstellt. Der bestehende System-Swap bleibt unverändert."
    );
    for key in [
        "hibernate_info_ram_total",
        "hibernate_info_ram_usage",
        "hibernate_info_system_swap",
        "hibernate_info_disk_free",
        "hibernate_info_recommended",
        "hibernate_info_custom",
        "hibernate_dialog_body_productive",
        "hibernate_dialog_confirm_productive",
        "hibernate_disable_hint",
        "hibernate_technical_details",
        "hibernate_details_path",
        "hibernate_details_fstab",
        "hibernate_details_dracut",
        "hibernate_details_initramfs",
        "hibernate_details_boot",
        "hibernate_details_rollback",
        "hibernate_confirm_size_unverified",
        "hibernate_size_range",
        "hibernate_size_reset",
        "hibernate_size_invalid_range",
        "hibernate_size_insufficient_space",
        "hibernate_below_recommended_hint",
        "hibernate_confirm_size",
        "hibernate_configured_size",
    ] {
        for lang in [Language::En, Language::De] {
            let v = t(lang, key);
            assert_ne!(v, "?", "missing translation {key} for {lang:?}");
            assert!(!v.trim().is_empty());
        }
    }
    // The old host-specific 48 GiB / 8 GiB clarification must be gone.
    for lang in [Language::En, Language::De] {
        let clarify = t(lang, "hibernate_swap_clarify");
        assert!(
            !clarify.contains("48"),
            "hardcoded 48 GiB remains: {clarify}"
        );
        assert!(
            !clarify.contains("8 GiB"),
            "hardcoded 8 GiB remains: {clarify}"
        );
    }
}

#[test]
fn slider_numeric_input_reset_and_live_bounds_are_wired_in_the_dialog() {
    let overlay = APP
        .split("fn hibernate_overlay(")
        .nth(1)
        .unwrap()
        .split("fn hibernate_remove_overlay(")
        .next()
        .unwrap();
    for needle in [
        "hibernate_info_ram_total",
        "hibernate_info_ram_usage",
        "hibernate_info_system_swap",
        "hibernate_info_disk_free",
        "hibernate_info_recommended",
        "hibernate_info_custom",
        "hib-size-slider-hit",
        "Self::hibernate_slider_down",
        "Self::hibernate_slider_move",
        "Self::hibernate_slider_up",
        "hib-size-input",
        "Self::begin_hibernate_size_edit",
        "hib-size-reset",
        "reset_hibernate_size",
        "hibernate_below_recommended_hint",
        "hibernate_confirm_size",
        "hibernate_size_invalid_range",
        "hibernate_size_insufficient_space",
    ] {
        assert!(
            overlay.contains(needle),
            "hibernate dialog missing {needle}"
        );
    }
    // Buttons/confirm disabled unless the selected value is valid in live bounds.
    assert!(overlay.contains("let confirm_enabled ="));
    let confirm_line = overlay.split("let confirm_enabled").nth(1).unwrap();
    let confirm_expr = confirm_line.split(';').next().unwrap();
    assert!(confirm_expr.contains("selected_valid"));
    assert!(confirm_expr.contains("setup_allowed"));
    // No hardcoded 48 GiB fallback in the dialog itself.
    assert!(!overlay.contains("48u64 * 1024 * 1024 * 1024"));
    // Slider starts at the recommendation and reset restores it.
    let open = APP
        .split("fn open_hibernate_dialog(")
        .nth(1)
        .unwrap()
        .split("fn close_hibernate_dialog(")
        .next()
        .unwrap();
    assert!(open.contains("let (_, _, rec) = self.hibernate_size_limits();"));
    assert!(open.contains("self.hibernate_size_gib = rec;"));
    let reset = APP
        .split("fn reset_hibernate_size(")
        .nth(1)
        .unwrap()
        .split("fn hibernate_slider_update(")
        .next()
        .unwrap();
    assert!(reset.contains("self.hibernate_size_gib = rec;"));
    // Numeric input accepts only digits, commits on Enter and rejects invalid values.
    let keys = APP
        .split("pub fn on_key_down(")
        .nth(1)
        .unwrap()
        .split("fn on_rgb_hex_edited(")
        .next()
        .unwrap();
    assert!(keys.contains("TextFocus::HibernateSize => self.commit_hibernate_size(cx)"));
    assert!(keys.contains("target == TextFocus::HibernateSize"));
    let commit = APP
        .split("fn commit_hibernate_size(")
        .nth(1)
        .unwrap()
        .split("fn open_hibernate_dialog(")
        .next()
        .unwrap();
    assert!(commit.contains("v >= min && v <= max"));
    assert!(commit.contains("self.hibernate_size_invalid = true"));
    // Typed input must replace the prefilled value and be committed if the
    // user confirms while the field is still focused.
    assert!(keys.contains("self.hibernate_size_replace_on_input"));
    assert!(keys.contains("self.text_buffer.clear();"));
    assert!(APP.contains("hibernate_size_replace_on_input: bool"));
    let begin = APP
        .split("fn begin_hibernate_size_edit(")
        .nth(1)
        .unwrap()
        .split("fn commit_hibernate_size(")
        .next()
        .unwrap();
    assert!(begin.contains("self.hibernate_size_replace_on_input = true;"));
}

#[test]
fn confirm_validates_selected_size_and_passes_it_to_privileged_setup() {
    let confirm = APP
        .split("fn confirm_hibernate_setup(")
        .nth(1)
        .unwrap()
        .split("fn open_hibernate_remove_dialog(")
        .next()
        .unwrap();
    assert!(confirm.contains("self.hibernate_size_invalid"));
    assert!(confirm.contains("selected < min"));
    assert!(confirm.contains("selected > max"));
    assert!(confirm.contains("HardwareAction::HibernateSetup"));
    assert!(confirm.contains("self.request_hardware_action"));
    assert!(confirm.contains("if self.text_focus == Some(TextFocus::HibernateSize)"));
    assert!(confirm.contains("self.commit_hibernate_size(cx);"));
    assert!(!confirm.contains("run_helper("));
    let setup = APP
        .split("fn hibernate_setup_impl(")
        .nth(1)
        .unwrap()
        .split("fn hibernate_remove_impl(")
        .next()
        .unwrap();
    assert!(setup.contains("self.hibernate_selected_bytes()"));
    assert!(setup.contains("self.hibernate_size_gib >= min_gib"));
    assert!(setup.contains("self.hibernate_size_gib <= max_gib"));
    assert!(setup.contains("\"size_bytes\": size"));
    assert!(setup.contains("APPLY XMG HIBERNATE SWAP {target} {size}"));
    // Cancelling the dialog never calls hardware setup.
    let close = APP
        .split("fn close_hibernate_dialog(")
        .nth(1)
        .unwrap()
        .split("fn confirm_hibernate_setup(")
        .next()
        .unwrap();
    assert!(!close.contains("schedule("));
    assert!(!close.contains("request_hardware_action("));
    assert!(!close.contains("run_helper("));
    // Fully busy guard prevents parallel setup actions.
    assert!(setup.contains("if self.prod_hib_rx.is_some()"));
}

#[test]
fn configured_hibernate_size_is_displayed_without_offering_resize() {
    let settings = APP
        .split("fn settings_page(")
        .nth(1)
        .unwrap()
        .split("fn diagnostics_page(")
        .next()
        .unwrap();
    assert!(settings.contains("format_gib_value(h.swap_size_bytes)"));
    assert!(settings.contains("hibernate_status_configured"));
    assert!(settings.contains("hibernate_status_enabled"));
    assert!(settings.contains("\"/swap.hibernate\""));
    // No background auto-resize or automatic setup introduced.
    assert!(!APP.contains("resize_hibernate"));
    assert!(!APP.contains("auto_setup_hibernate"));
}

#[test]
fn backend_validates_dynamic_bounds_and_strict_size_parameters() {
    let gib = HIBERNATE_GIB;
    // 96 GiB RAM on a 200 GiB disk caps at 96 GiB RAM, not 184 GiB free disk.
    let (min, max, rec, raw) = setup_size_limits(96 * gib, 200 * gib, 39 * gib);
    assert_eq!((min, max, rec, raw), (gib, 96 * gib, 39 * gib, 39 * gib));
    // Less disk than RAM: disk minus 16 GiB reserve wins.
    let (min, max, rec, _) = setup_size_limits(96 * gib, 40 * gib, 39 * gib);
    assert_eq!((min, max, rec), (gib, 24 * gib, 24 * gib));
    // 91.8 GiB OS-usable RAM rounds up to 92 GiB, never multi-TB disk size.
    let mem_918 = (918 * gib) / 10;
    let (_, max, _, _) = setup_size_limits(mem_918, 2304 * gib, 37 * gib);
    assert_eq!(max, 92 * gib);
    assert!(COMPAT.contains("MIN_HIBERNATE_SWAP_SIZE_BYTES = 1 * GIB"));
    assert!(COMPAT.contains("def recommended_hibernate_swap_size_bytes("));
    assert!(COMPAT.contains("def setup_size_limits("));
    assert!(COMPAT.contains("def physical_ram_cap_bytes("));
    assert!(COMPAT.contains("requested_size_below_minimum"));
    assert!(COMPAT.contains("requested_size_above_maximum"));
    assert!(COMPAT.contains("selected_size_below_recommended"));
    assert!(SETUP.contains("type(size_bytes) is not int or size_bytes <= 0"));
    assert!(SETUP.contains("size_bytes % hc.GIB != 0"));
    assert!(SETUP.contains("if free < size_bytes + hc.SWAP_FS_RESERVE_BYTES:"));
    assert!(HELPER.contains("size <= 0 or size % (1024 ** 3) != 0"));
    assert!(!HELPER.contains("size < 48 * 1024 ** 3"));
}
