// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

use lcc::config;
use lcc::i18n::t;
use lcc::model::*;
use lcc::tray::{APP_ID, TRAY_ICON_NAME, TrayLabels};
use std::path::PathBuf;

#[test]
fn tray_labels_are_localized_and_show_current_modes() {
    for lang in [Language::En, Language::De] {
        let loading = TrayLabels::loading(lang);
        for value in [
            &loading.open,
            &loading.fan,
            &loading.battery,
            &loading.suspend,
            &loading.hibernate,
            &loading.quit,
            &loading.title,
            &loading.tooltip,
        ] {
            assert!(!value.is_empty());
            assert!(!value.contains('?'));
        }
        let auto = TrayLabels::from_state(
            lang,
            FanMode::Automatic,
            true,
            BatteryProfile::Balanced,
            true,
            true,
            false,
            true,
        );
        let custom = TrayLabels::from_state(
            lang,
            FanMode::NativeCurve,
            true,
            BatteryProfile::Eco,
            true,
            true,
            true,
            true,
        );
        assert!(custom.boost_active);
        assert!(!auto.boost_active);
        assert!(auto.boost_enabled && custom.boost_enabled);
        assert_ne!(auto.fan, custom.fan);
        assert_ne!(auto.battery, custom.battery);
        assert!(auto.fan.contains(t(lang, "fan_auto")));
        assert!(auto.battery.contains(t(lang, "battery_balanced")));
        let unknown = TrayLabels::from_state(
            lang,
            FanMode::Automatic,
            false,
            BatteryProfile::Eco,
            false,
            false,
            true,
            true,
        );
        assert!(!unknown.boost_known);
        assert!(
            !unknown.boost_active,
            "unknown state must never show active"
        );
        assert!(!unknown.boost_enabled, "unknown state must disable toggle");
        assert_eq!(unknown.fan_boost, t(lang, "fan_boost"));
        assert!(unknown.fan.contains(t(lang, "unknown")));
        assert!(unknown.battery.contains(t(lang, "unknown")));
        assert!(unknown.fan != "?");
        assert_eq!(auto.open, t(lang, "tray_menu_open"));
        assert_eq!(auto.quit, t(lang, "tray_menu_quit"));
    }
    let en = TrayLabels::loading(Language::En);
    let de = TrayLabels::loading(Language::De);
    assert_ne!(en.open, de.open);
    assert_ne!(en.fan, de.fan);
    assert_eq!(en.suspend, "Suspend");
    assert_eq!(en.hibernate, "Hibernate");
    assert_eq!(de.suspend, "Bereitschaft");
    assert_eq!(de.hibernate, "Ruhezustand");
}

#[test]
fn tray_and_desktop_application_identity_is_consistent() {
    let app_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let desktop =
        std::fs::read_to_string(app_dir.join("packaging/linux-control-center-xmg.desktop"))
            .expect("desktop file present");
    assert_eq!(APP_ID, "linux-control-center-xmg");
    assert!(desktop.contains("Exec=lcc\n"));
    assert!(desktop.contains("Icon=linux-control-center-xmg\n"));
    assert!(desktop.contains("StartupWMClass=linux-control-center-xmg\n"));
    assert!(!desktop.contains("StartupWMClass=lcc\n"));
    assert!(
        app_dir
            .join("assets/linux-control-center-xmg-symbolic.svg")
            .is_file()
    );
    assert_eq!(TRAY_ICON_NAME, "linux-control-center-xmg-symbolic");
    assert!(desktop.contains("Name[de]="));
    assert!(desktop.contains("Comment[de]="));
}

#[test]
fn tray_settings_defaults_and_legacy_migration() {
    let default = AppConfig::default();
    assert!(default.show_tray_icon);
    assert!(!default.minimize_to_tray);
    assert!(!default.close_to_tray);
    assert!(default.legacy_close_behavior.is_none());

    let old_minimize: AppConfig = serde_json::from_str(
        r#"{
          "schema":"lcc-config-v1","safety_accepted_version":null,"read_only":false,
          "language":"en","start_at_login":false,"close_behavior":"Minimize",
          "temperature_unit":"Celsius","persist_fan_after_boot":false,
          "resume_reapply":false,"hibernate_behavior":"Never",
          "preserve_firmware_automatic":true,"saved_battery_profile":"HighCapacity",
          "saved_fan_mode":"Automatic","saved_fan_profile":null,"saved_turbo":true,
          "active_profile":null,"profiles":[],"rgb_profiles":[],
          "active_rgb_profile":"Fusion","fan_profiles":[]
        }"#,
    )
    .expect("legacy config parses");
    assert_eq!(
        old_minimize.legacy_close_behavior,
        Some(CloseBehavior::Minimize)
    );
    let migrated = config::sanitize_config(old_minimize);
    assert!(migrated.close_to_tray);
    assert!(migrated.show_tray_icon);
    let saved = serde_json::to_string(&migrated).unwrap();
    assert!(!saved.contains("close_behavior"));
    assert!(saved.contains("close_to_tray"));

    let old_quit: AppConfig = serde_json::from_str(
        r#"{
          "schema":"lcc-config-v1","safety_accepted_version":null,"read_only":false,
          "language":"en","start_at_login":false,"close_behavior":"Quit",
          "temperature_unit":"Celsius","persist_fan_after_boot":false,
          "resume_reapply":false,"hibernate_behavior":"Never",
          "preserve_firmware_automatic":true,"saved_battery_profile":"HighCapacity",
          "saved_fan_mode":"Automatic","saved_fan_profile":null,"saved_turbo":true,
          "active_profile":null,"profiles":[],"rgb_profiles":[],
          "active_rgb_profile":"Fusion","fan_profiles":[]
        }"#,
    )
    .expect("legacy quit parses");
    let migrated = config::sanitize_config(old_quit);
    assert!(!migrated.close_to_tray);
}

#[test]
fn autostart_entry_roundtrip_is_scoped_to_xdg_config_home() {
    let dir = std::env::temp_dir().join(format!("lcc-autostart-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &dir);
    }
    lcc::autostart::set_enabled(true).unwrap();
    let path = dir.join("autostart/linux-control-center-xmg.desktop");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("Exec=lcc --autostart\n"));
    assert!(text.contains("Icon=linux-control-center-xmg\n"));
    assert!(text.contains("Type=Application\n"));
    assert!(lcc::autostart::is_enabled());
    lcc::autostart::set_enabled(false).unwrap();
    assert!(!path.exists());
    assert!(!lcc::autostart::is_enabled());
    // Idempotent disable.
    lcc::autostart::set_enabled(false).unwrap();
    unsafe {
        std::env::remove_var("XDG_CONFIG_HOME");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn new_settings_and_tray_strings_exist_in_both_languages() {
    for key in [
        "show_tray_icon",
        "show_tray_icon_desc",
        "minimize_to_tray",
        "minimize_to_tray_desc",
        "close_to_tray",
        "close_to_tray_desc",
        "tray_unavailable",
        "tray_unavailable_desc",
        "tray_menu_open",
        "tray_menu_fan",
        "tray_menu_battery",
        "tray_menu_quit",
        "tray_menu_suspend",
        "tray_menu_hibernate",
        "tray_power_action_failed",
        "autostart_failed",
    ] {
        for lang in [Language::En, Language::De] {
            let value = t(lang, key);
            assert_ne!(value, "?", "missing {key}");
            assert!(!value.is_empty());
        }
    }
    assert!(!t(Language::En, "start_at_login_desc").contains("prototype"));
    assert!(!t(Language::De, "start_at_login_desc").contains("Prototyp"));
}

fn contains_local_user_path(source: &str) -> bool {
    ["/home/", "/Users/", "/root/", "C:\\Users\\", "C:/Users/"]
        .into_iter()
        .any(|prefix| source.contains(prefix))
}

#[test]
fn production_paths_do_not_reference_local_user_homes_or_usr_local() {
    let productive = include_str!("../src/productive.rs");
    let helper = include_str!("../helper/lcc-helper.py");
    assert!(
        !contains_local_user_path(productive),
        "productive.rs references a local user home path"
    );
    assert!(
        !contains_local_user_path(helper),
        "lcc-helper.py references a local user home path"
    );
    for needle in [
        "/usr/local/libexec/lcc/lcc-helper.py",
        "/usr/local/libexec/xmg-fan-lifecycle",
    ] {
        assert!(
            !productive.contains(needle),
            "productive.rs still references {needle}"
        );
    }
    assert!(productive.contains("/usr/lib/linux-control-center-xmg/lcc-helper.py"));
    assert!(helper.contains(r#"LIBDIR = Path("/usr/lib/linux-control-center-xmg")"#));
    assert!(!helper.contains("/usr/local/libexec"));
    assert!(helper.contains("/usr/lib/linux-control-center-xmg/lcc-rgb-bundle-setup.py"));
}

#[test]
fn battery_kernel_status_parser_handles_all_profiles_and_faults() {
    use lcc::productive::battery_profile_from_status;
    assert_eq!(
        battery_profile_from_status("mode=IDLE\ncommitted_profile_bits=0x00\n"),
        Some(BatteryProfile::HighCapacity)
    );
    assert_eq!(
        battery_profile_from_status("mode=HOLD_ACTIVE\ncommitted_profile_bits=0x10\n"),
        Some(BatteryProfile::Balanced)
    );
    assert_eq!(
        battery_profile_from_status("mode=FOREIGN_ACTIVE\ndesired_bits=0x20\n"),
        Some(BatteryProfile::Eco)
    );
    assert_eq!(
        battery_profile_from_status("mode=SUSPENDED_HOLD\ncommitted_profile_bits=0x20\n"),
        Some(BatteryProfile::Eco)
    );
    assert_eq!(
        battery_profile_from_status("mode=IDLE\ncommitted_profile_bits=0x30\n"),
        None
    );
    assert_eq!(
        battery_profile_from_status("mode=FAIL_CLOSED\ncommitted_profile_bits=0x00\n"),
        None
    );
    assert_eq!(battery_profile_from_status("garbage"), None);
}

#[test]
fn tray_menu_exposes_native_checkmark_fan_boost_toggle_via_dbusmenu() {
    let tray = include_str!("../src/tray.rs");
    assert!(tray.contains("TrayAction::ToggleFanBoost"));
    assert!(tray.contains("ITEM_FAN_BOOST"));
    assert!(tray.contains("\"toggle-type\""));
    assert!(tray.contains("s_value(\"checkmark\")"));
    assert!(tray.contains("\"toggle-state\""));
    assert!(tray.contains("ItemsPropertiesUpdated"));
    assert!(tray.contains("s_value(\"separator\")"));
    // Native menu item order per requested layout:
    // Open, Fan mode, Charging mode, separator, Fan Boost, separator,
    // Suspend, Hibernate, separator, Quit.
    let order = tray
        .split("const MENU_ITEMS: [i32; 10] = [")
        .nth(1)
        .unwrap()
        .split("];")
        .next()
        .unwrap();
    let pos = |name: &str| order.find(name).unwrap_or_else(|| panic!("missing {name}"));
    assert!(pos("ITEM_OPEN") < pos("ITEM_FAN"));
    assert!(pos("ITEM_FAN") < pos("ITEM_BATTERY"));
    assert!(pos("ITEM_BATTERY") < pos("ITEM_SEPARATOR_1"));
    assert!(pos("ITEM_SEPARATOR_1") < pos("ITEM_FAN_BOOST"));
    assert!(pos("ITEM_FAN_BOOST") < pos("ITEM_SEPARATOR_2"));
    assert!(pos("ITEM_SEPARATOR_2") < pos("ITEM_SUSPEND"));
    assert!(pos("ITEM_SUSPEND") < pos("ITEM_HIBERNATE"));
    assert!(pos("ITEM_HIBERNATE") < pos("ITEM_SEPARATOR_3"));
    assert!(pos("ITEM_SEPARATOR_3") < pos("ITEM_QUIT"));
    // The tray module stays presentation-only: no hardware/helper path.
    for forbidden in [
        "run_helper",
        "pkexec",
        "/sys/kernel",
        "/dev/hidraw",
        "xmg_fanctl",
    ] {
        assert!(
            !tray.contains(forbidden),
            "tray must not contain {forbidden}"
        );
    }
    // Wait for real initial labels before watcher registration (startup race).
    let run = tray
        .split("fn run_tray(")
        .nth(1)
        .unwrap()
        .split("pub fn watcher_available()")
        .next()
        .unwrap();
    let wait = run.find("Wait for the first real labels").unwrap();
    let register = run.find("RegisterStatusNotifierItem").unwrap();
    assert!(wait < register);
}

#[test]
fn tray_status_is_synced_from_confirmed_state_and_toggle_uses_central_path() {
    let app = include_str!("../src/app.rs");
    let main = include_str!("../src/main.rs");
    let sync = app
        .split("fn tray_fan_boost_state(")
        .nth(1)
        .unwrap()
        .split("fn titlebar_view(")
        .next()
        .unwrap();
    assert!(sync.contains("boost_telemetry_ok && f.boost_consistent"));
    assert!(sync.contains("f.boost_active"));
    assert!(sync.contains("self.pending.is_some()"));
    assert!(sync.contains("self.prod_op_rx.is_some()"));
    assert!(sync.contains("self.show_prod_consent"));
    assert!(sync.contains("self.can_request_write()"));
    assert!(sync.contains("tray::TrayLabels::from_state("));
    assert!(sync.contains("boost_known,"));
    // Toggle goes through the same schedule/central consent/qualified path.
    let toggle = app
        .split("fn toggle_fan_boost_inner(")
        .nth(1)
        .unwrap()
        .split("pub fn handle_tray_fan_boost(")
        .next()
        .unwrap();
    assert!(toggle.contains("self.schedule("));
    assert!(toggle.contains("HardwareRequest::SetFanBoost(!active)"));
    assert!(!toggle.contains("run_helper("));
    assert!(!toggle.contains("fan-boost-set"));
    // Tray clicks are routed into the existing app entity, including when
    // closed to tray; the hidden entity is retained so central polling stays
    // active without any extra polling loop.
    assert!(main.contains("app_holder"));
    assert!(main.contains("try_handle_tray_fan_boost_hidden"));
    assert!(main.contains("handle_tray_fan_boost"));
    assert!(main.contains("TrayAction::ToggleFanBoost"));
    // Labels are synchronized after state processing (productive early return
    // and mock end), not only before polling.
    let tick = app
        .split("pub fn tick(&mut self) -> bool {")
        .nth(1)
        .unwrap()
        .split("fn start_productive_op(")
        .next()
        .unwrap();
    assert!(tick.matches("self.sync_tray_labels();").count() >= 3);
}

#[test]
fn autostart_tray_mode_and_single_instance_activation_contract() {
    let autostart = include_str!("../src/autostart.rs");
    assert!(autostart.contains("Exec=lcc --autostart\\n"));
    let main = include_str!("../src/main.rs");
    assert!(main.contains("--autostart"));
    assert!(main.contains("new_headless"));
    assert!(main.contains("start_in_tray = autostart && show_tray"));
    assert!(main.contains("TrayAction::TrayUnavailable"));
    assert!(main.contains("TrayAction::TrayReady"));
    assert!(main.contains("request_activation"));
    assert!(main.contains("start_activation_listener"));
    let tray = include_str!("../src/tray.rs");
    assert!(tray.contains("wait_for_watcher"));
    assert!(tray.contains("TrayAction::TrayReady"));
    assert!(tray.contains("request_open"));
    assert!(tray.contains("WATCHER_WAIT"));
    let app = include_str!("../src/app.rs");
    assert!(app.contains("pub fn new_headless("));
    for lang in [Language::En, Language::De] {
        let desc = t(lang, "start_at_login_desc");
        let lower = desc.to_lowercase();
        assert!(
            lower.contains("system") && (lower.contains("tray") || lower.contains("hintergrund"))
        );
    }
    assert_eq!(
        t(Language::En, "start_at_login_desc"),
        "Automatically launch Linux Control Center when you sign in. Starts in the system tray when enabled."
    );
    assert_eq!(
        t(Language::De, "start_at_login_desc"),
        "Startet Linux Control Center automatisch bei der Anmeldung. Bei aktiviertem System-Tray erfolgt der Start im Hintergrund."
    );
}


#[test]
fn tray_power_actions_use_logind_minimal_polkit_and_no_duplicate_execution() {
    let tray = include_str!("../src/tray.rs");
    let power = include_str!("../src/power.rs");
    let main = include_str!("../src/main.rs");
    let app = include_str!("../src/app.rs");
    // Native logind D-Bus contract, interactive polkit-capable calls.
    assert!(power.contains("org.freedesktop.login1.Manager"));
    assert!(power.contains("CanSuspend"));
    assert!(power.contains("CanHibernate"));
    assert!(power.contains("Suspend"));
    assert!(power.contains("Hibernate"));
    assert!(power.contains("&(true,)"));
    assert!(power.contains("try_begin_action"));
    assert!(tray.contains("power::query_caps"));
    assert!(tray.contains("power::invoke"));
    assert!(tray.contains("refresh_power_caps"));
    assert!(tray.contains("TrayAction::PowerError"));
    assert!(main.contains("TrayAction::PowerError"));
    assert!(app.contains("tray_power_action_failed"));
    assert!(app.contains("refresh_power_caps"));
    // No sudo, direct kernel power state writes or external commands.
    for text in [tray, power] {
        for forbidden in ["Command::new", "/sys/power/state", "pkexec", "systemctl", "sudo "] {
            assert!(!text.contains(forbidden), "forbidden {forbidden} in tray/power path");
        }
    }
    // No periodic polling loop added: capability refresh is event/command driven.
    assert!(!tray.contains("spin_sleep"));
    assert!(!tray.contains("std::thread::sleep"));
    // Standard OS power functions are independent of notebook DMI identity.
    for text in [tray, power] {
        assert!(!text.contains("fingerprint"));
        assert!(!text.contains("DmiInfo"));
    }
    // Hibernate capability refresh is triggered after successful LCC setup/removal.
    let app = include_str!("../src/app.rs");
    let hib_branch = app
        .split("self.hibernate_checked = true;")
        .nth(1)
        .unwrap_or("");
    assert!(hib_branch.contains("tray.refresh_power_caps()"));
}

#[test]
fn tray_does_not_expose_noop_xdg_activation_token_method() {
    // GNOME's AppIndicator extension calls ProvideXdgActivationToken before
    // dispatching D-BusMenu Event and creates a startup-notification sequence.
    // A no-op success leaves that sequence pending until Mutter's startup
    // timeout and shows a busy cursor. The optional SNI method must therefore
    // be absent so the extension calls launch_failed() and caches support=false.
    let tray = include_str!("../src/tray.rs");
    assert!(!tray.contains("#[zbus(name = \"ProvideXdgActivationToken\")]"));
    assert!(!tray.contains("fn provide_xdg_activation_token"));
    // The existing explicit activation/listener path remains intact.
    assert!(tray.contains("#[zbus(name = \"Activate\")]"));
    assert!(tray.contains("TrayAction::Open"));
}
