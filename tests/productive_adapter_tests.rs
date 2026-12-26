// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

use lcc::mock::HardwareRequest;
use lcc::model::*;
use lcc::productive::{self, HelperError};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

#[test]
fn productive_consent_is_separate_from_mock_safety_ack() {
    let mut cfg = AppConfig::default();
    assert_eq!(cfg.backend_mode, BackendMode::Productive);
    cfg.safety_accepted_version = Some(SAFETY_NOTICE_VERSION.into());
    assert_ne!(PRODUCTIVE_CONSENT_VERSION, SAFETY_NOTICE_VERSION);
    assert_ne!(
        Some(PRODUCTIVE_CONSENT_VERSION),
        cfg.productive_consent_version.as_deref()
    );
    cfg.backend_mode = BackendMode::Mock;
    assert_eq!(cfg.backend_mode.key(), "backend_mock");
    assert_eq!(cfg.backend_mode.config_value(), "mock");
}

#[test]
fn helper_path_missing_and_fake_helper_protocol() {
    // Single test owns LCC_HELPER_PATH to avoid parallel environment races.
    unsafe {
        std::env::set_var("LCC_HELPER_PATH", "/nonexistent/lcc-helper.py");
    }
    assert_eq!(
        productive::run_helper("fan-restore", serde_json::json!({})),
        Err(HelperError::NotInstalled)
    );
    let dir = std::env::temp_dir().join(format!("lcc-fake-helper-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("fake-helper.py");
    let script = r#"#!/usr/bin/python3
import json, sys
req = json.loads(sys.stdin.readline())
if req.get("command") == "fan-restore":
    print(json.dumps({"ok": True, "command": "fan-restore", "result": {"fake": True}}))
elif req.get("command") == "denied":
    print(json.dumps({"ok": False, "code": "authorization_denied", "detail": "fake"}))
else:
    print(json.dumps({"ok": False, "code": "operation_failed", "detail": "fake"}))
"#;
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(script.as_bytes()).unwrap();
    drop(f);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    unsafe {
        std::env::set_var("LCC_HELPER_PATH", &path);
    }
    let ok = productive::run_helper("fan-restore", serde_json::json!({})).unwrap();
    assert_eq!(ok["result"]["fake"], true);
    assert_eq!(
        productive::run_helper("denied", serde_json::json!({})),
        Err(HelperError::Denied)
    );
    assert_eq!(
        productive::run_helper("other", serde_json::json!({})),
        Err(HelperError::OperationFailed)
    );
    unsafe {
        std::env::remove_var("LCC_HELPER_PATH");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn real_readonly_probe_reports_unavailable_honestly() {
    let p = productive::ProductiveState::new();
    // Real host read-only telemetry: no fake zeros for missing sources.
    assert!(!p.kernel.is_empty());
    assert!(!p.os_name.is_empty());
    if p.dmi.product_name == "XMG FUSION (E24)" {
        assert!(
            p.supported,
            "expected qualified fingerprint on research host"
        );
        assert!(
            p.telemetry.availability.cpu_temp,
            "coretemp/hwmon expected readable"
        );
        assert!(
            p.telemetry.availability.fans,
            "world-readable fan status expected"
        );
        assert!(
            p.telemetry.availability.battery,
            "BAT0 sysfs expected readable"
        );
    }
    // Hibernate must never be marked available from unprivileged probe alone.
    assert!(!p.hibernate.privileged_verified);
    assert!(!p.hibernate.available);
    assert!(p.hibernate.minimum_swap_bytes == productive::HIBERNATE_MIN_SWAP_BYTES);
    assert!(p.hibernate.maximum_swap_bytes >= p.hibernate.minimum_swap_bytes);
    assert!(p.hibernate.recommended_swap_bytes >= p.hibernate.minimum_swap_bytes);
    assert!(p.hibernate.recommended_swap_bytes <= p.hibernate.maximum_swap_bytes);
}

#[test]
fn helper_verified_hibernate_status_survives_background_refresh() {
    let mut p = productive::ProductiveState::new();
    assert!(!p.hibernate.privileged_verified);
    assert!(!p.snapshot.hibernate_available);
    let status = serde_json::json!({
        "hibernate": {
            "capability": {
                "status_code": "available",
                "available": true,
                "issues": [],
                "swap_selected": {"path": "/swap.hibernate", "size_bytes": 51539603456u64}
            },
            "setup_plan": null,
            "managed": {"managed": true}
        }
    });
    p.apply_helper_status(&status);
    assert!(p.hibernate.privileged_verified);
    assert!(p.hibernate.available);
    assert!(p.snapshot.hibernate_available);
    assert!(
        !p.hibernate.setup_allowed(),
        "available Hibernate must not offer setup"
    );
    assert!(p.hibernate.removal_offered());
    // Live helper-verified status remains available to the snapshot and
    // provides a persistable verification snapshot (refresh reconciliation is
    // covered by productive unit tests with synthetic system facts).
    assert!(p.hibernate.privileged_verified);
    assert!(p.hibernate.available);
    assert!(p.snapshot.hibernate_available);
    assert!(!p.hibernate.setup_allowed());
    assert!(p.hibernate.removal_offered());
}

#[test]
fn helper_setup_plan_survives_refresh_and_stale_availability_is_cleared() {
    let mut p = productive::ProductiveState::new();
    let safe_plan = serde_json::json!({
        "hibernate": {
            "capability": {
                "status_code": "insufficient_swap",
                "available": false,
                "issues": ["insufficient_swap_for_active_anonymous_memory"]
            },
            "setup_plan": {
                "target_path": "/swap.hibernate",
                "required_space_bytes": 51539607552u64,
                "safe_to_apply": true,
                "blockers": []
            }
        }
    });
    p.apply_helper_status(&safe_plan);
    assert!(!p.hibernate.available);
    assert!(p.hibernate.setup_safe);
    // Simulate an unconfigured system regardless of the host's markers.
    p.hibernate.swap_path = Some("/swap.img".into());
    p.hibernate.fstab_entry = false;
    p.hibernate.dracut_resume_config = false;
    p.hibernate.initrd_present = false;
    p.hibernate.lcc_fstab_line_present = false;
    p.hibernate.lcc_dracut_conf_present = false;
    assert!(p.hibernate.setup_allowed());
    p.refresh();
    assert!(p.hibernate.privileged_verified);
    assert!(p.hibernate.setup_safe);
    // On a configured host setup is not offered; it stays offered on an
    // unconfigured host. The verified helper plan survives either way.
    assert_eq!(
        p.hibernate.setup_allowed(),
        !p.hibernate.configuration_markers_present()
    );

    // A later helper status that reports available must clear stale setup
    // permission even if the plan is now absent.
    let available = serde_json::json!({
        "hibernate": {
            "capability": {"status_code": "available", "available": true, "issues": []},
            "setup_plan": null
        }
    });
    p.apply_helper_status(&available);
    assert!(p.hibernate.available);
    assert!(!p.hibernate.setup_safe);
    assert!(!p.hibernate.setup_allowed());
}

#[test]
fn hibernate_encryption_is_only_reported_after_privileged_confirmation() {
    let mut p = productive::ProductiveState::new();
    assert!(!p.hibernate.target_encrypted);
    let status = serde_json::json!({
        "hibernate": {
            "capability": {"status_code": "available", "available": true, "issues": []},
            "setup_plan": null,
            "probe": {"disk": {"encrypted_root_detected": true}}
        }
    });
    p.apply_helper_status(&status);
    assert!(p.hibernate.target_encrypted);
    p.refresh();
    assert!(
        p.hibernate.target_encrypted,
        "privileged encryption confirmation survives refresh"
    );
}

fn synthetic_available_hibernate_payload(restart: bool, managed: bool) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "command": "status",
        "result": {
            "hibernate": {
                "probe": {
                    "initramfs": {
                        "path": "/boot/initrd.img-test",
                        "mtime_epoch": 1000.0,
                        "size_bytes": 4242,
                        "boot_time_epoch": 900.0,
                        "generated_after_boot": restart
                    },
                    "logind_can_hibernate": "no"
                },
                "capability": {
                    "status_code": "available",
                    "available": true,
                    "restart_required": restart,
                    "issues": [],
                    "swap_selected": {"path": "/swap.hibernate", "size_bytes": 21474832384u64}
                },
                "setup_plan": null,
                "managed": {"managed": managed}
            }
        }
    })
}

#[test]
fn wrapped_helper_status_is_normalized_and_marks_managed_restart_required() {
    let mut p = productive::ProductiveState::new();
    p.apply_helper_status(&synthetic_available_hibernate_payload(true, true));
    assert!(p.hibernate.privileged_verified);
    assert!(p.hibernate.available);
    assert!(p.hibernate.managed);
    assert!(p.hibernate.restart_required);
    assert!(p.hibernate.removal_offered());
    assert_eq!(p.hibernate.initrd_mtime_secs, 1000);
    assert_eq!(p.hibernate.initrd_size_bytes, 4242);
    assert_eq!(p.hibernate.logind_can_hibernate.as_deref(), Some("no"));
    let snap = p
        .hibernate_verification_snapshot()
        .expect("verified snapshot");
    assert!(snap.managed);
    assert_eq!(snap.swap_size_bytes, 21474832384);
    assert_eq!(snap.initrd_mtime_secs, 1000);
}

#[test]
fn persisted_verification_is_revalidated_against_unprivileged_facts_without_auth() {
    let mut p = productive::ProductiveState::new();
    p.kernel = "test-kernel".into();
    p.hibernate.swap_path = Some("/swap.hibernate".into());
    p.hibernate.swap_size_bytes = 20 * productive::HIBERNATE_GIB;
    p.hibernate.fstab_entry = true;
    p.hibernate.dracut_resume_config = true;
    p.hibernate.initrd_present = true;
    p.hibernate.lcc_dracut_conf_present = true;
    p.hibernate.lcc_fstab_line_present = true;
    p.hibernate.initrd_path = "/boot/initrd.img-test".into();
    p.hibernate.initrd_mtime_secs = 1000;
    p.hibernate.initrd_size_bytes = 4242;
    p.hibernate.available = false;
    p.hibernate.privileged_verified = false;
    let cache = HibernateVerification {
        kernel_release: "test-kernel".into(),
        initrd_path: "/boot/initrd.img-test".into(),
        initrd_mtime_secs: 1000,
        initrd_size_bytes: 4242,
        swap_path: "/swap.hibernate".into(),
        swap_size_bytes: 20 * productive::HIBERNATE_GIB,
        managed: true,
        status_code: "available".into(),
        available: true,
    };
    p.set_hibernate_verification_cache(Some(cache.clone()));
    assert!(p.hibernate.privileged_verified);
    assert!(p.hibernate.available);
    assert!(p.hibernate.managed);
    assert!(!p.hibernate.verification_stale);
    assert!(p.hibernate.removal_offered());
    assert_eq!(p.hibernate_verification_snapshot().unwrap(), cache);

    // Any changed initrd metadata invalidates the cached verification and
    // requires a new user-triggered check instead of claiming success.
    p.hibernate.privileged_verified = false;
    p.hibernate.available = false;
    p.hibernate.managed = false;
    p.hibernate.initrd_size_bytes = 9999;
    p.set_hibernate_verification_cache(Some(cache));
    assert!(!p.hibernate.privileged_verified);
    assert!(!p.hibernate.available);
    assert!(p.hibernate.verification_stale);
    // Remove Hibernate stays reachable without verification when the exact
    // LCC-managed markers exist; the privileged backend still validates ownership.
    assert!(p.hibernate.removal_offered());
    // A foreign configuration without LCC markers is never offered for removal
    // while unverified.
    p.hibernate.lcc_dracut_conf_present = false;
    p.hibernate.lcc_fstab_line_present = false;
    assert!(!p.hibernate.removal_offered());
}

#[test]
fn external_hibernate_configuration_is_never_offered_for_removal() {
    let mut p = productive::ProductiveState::new();
    p.apply_helper_status(&synthetic_available_hibernate_payload(false, false));
    assert!(p.hibernate.available);
    assert!(p.hibernate.privileged_verified);
    assert!(!p.hibernate.managed);
    assert!(!p.hibernate.removal_offered());
    let snap = p
        .hibernate_verification_snapshot()
        .expect("external snapshot");
    assert!(!snap.managed);
}

#[test]
fn unconfigured_after_removal_offers_setup_and_not_removal() {
    let mut h = productive::HibernateInfo {
        available: false,
        privileged_verified: true,
        setup_safe: true,
        swap_path: Some("/swap.img".into()),
        swap_size_bytes: 8 * 1024 * 1024 * 1024,
        fstab_entry: false,
        dracut_resume_config: false,
        initrd_present: true,
        lcc_fstab_line_present: false,
        lcc_dracut_conf_present: false,
        ..Default::default()
    };
    assert!(!h.configuration_markers_present());
    assert!(h.setup_allowed());
    assert!(!h.removal_offered());

    // Even without a helper setup plan, no blockers must not leave the user
    // without a next action; the privileged backend revalidates the plan.
    h.setup_safe = false;
    assert!(h.setup_allowed());
    h.setup_blockers.push("root_encryption_not_detected".into());
    assert!(!h.setup_allowed());
}

#[test]
fn setting_empty_cache_keeps_unprivileged_setup_available() {
    let mut p = productive::ProductiveState::new();
    p.hibernate.available = false;
    p.hibernate.privileged_verified = false;
    p.hibernate.managed = false;
    p.hibernate.setup_possible = true;
    p.hibernate.setup_safe = false;
    p.hibernate.fstab_entry = false;
    p.hibernate.dracut_resume_config = false;
    p.hibernate.lcc_fstab_line_present = false;
    p.hibernate.lcc_dracut_conf_present = false;
    p.hibernate.swap_path = Some("/swap.img".into());
    p.privileged_status = None;
    p.set_hibernate_verification_cache(None);
    assert!(p.hibernate.setup_possible);
    assert!(p.hibernate.setup_allowed());
}

#[test]
fn boot_restore_helper_status_and_command_mapping() {
    let mut p = productive::ProductiveState::new();
    p.apply_helper_status(&serde_json::json!({
        "ok": true,
        "command": "status",
        "result": {
            "fan_status": {
                "ok": true,
                "boot_restore": {
                    "valid": true,
                    "enabled": true,
                    "profile_id": "custom_lcc_curve",
                    "has_custom_table": true,
                    "source": "user_setting"
                }
            }
        }
    }));
    let br = p.boot_restore.as_ref().expect("boot restore parsed");
    assert_eq!(br["enabled"], true);
    assert_eq!(br["profile_id"], "custom_lcc_curve");
    assert_eq!(
        productive::helper_command_for_request(&HardwareRequest::SetFanBootRestore(true), None),
        Some(("fan-boot-restore", serde_json::json!({"enabled": true})))
    );
    assert_eq!(
        productive::helper_command_for_request(&HardwareRequest::SetFanBootRestore(false), None),
        Some(("fan-boot-restore", serde_json::json!({"enabled": false})))
    );
}

#[test]
fn thermal_safety_status_is_parsed_and_only_confirmed_states_map_to_notice() {
    let mut p = productive::ProductiveState::new();
    p.apply_helper_status(&serde_json::json!({
        "ok": true, "command": "status",
        "result": {"fan_status": {"ok": true, "thermal_safety": {
            "active": true, "state": "profile_temporarily_suspended",
            "profile_id": "custom_lcc_curve", "return_threshold_c": 78.0,
            "stability_required_s": 30.0
        }}}
    }));
    assert_eq!(
        p.thermal_safety_notice_key(),
        Some("thermal_safety_temporary")
    );
    p.apply_helper_status(&serde_json::json!({
        "ok": true, "command": "status",
        "result": {"fan_status": {"ok": true, "thermal_safety": {
            "active": true, "state": "firmware_automatic_fallback",
            "profile_id": "custom_lcc_curve"
        }}}
    }));
    assert_eq!(
        p.thermal_safety_notice_key(),
        Some("thermal_safety_fallback")
    );
    p.apply_helper_status(&serde_json::json!({
        "ok": true, "command": "status",
        "result": {"fan_status": {"ok": true, "thermal_safety": {
            "active": false, "state": "none"
        }}}
    }));
    assert_eq!(p.thermal_safety_notice_key(), None);
    p.apply_helper_status(&serde_json::json!({
        "ok": true, "command": "status",
        "result": {"fan_status": {"ok": true, "thermal_safety": {
            "active": true, "state": "unknown_speculative"
        }}}
    }));
    assert_eq!(p.thermal_safety_notice_key(), None);
}
