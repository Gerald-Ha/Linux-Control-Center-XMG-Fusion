// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Simulated backend. No EC, HID, kernel module, or system service access.
use crate::model::*;

#[derive(Clone, Debug)]
pub enum HardwareRequest {
    SetFanMode(FanMode),
    ApplyFan {
        mode: FanMode,
        profile_name: Option<String>,
        temps: [u8; 6],
        gpu_temps: [u8; 6],
        cpu_curve: [u8; 6],
        gpu_curve: [u8; 6],
    },
    RestoreFanAutomatic,
    SetFanBoost(bool),
    SetFanResumeReapply(bool),
    SetFanBootRestore(bool),
    SetBatteryProfile(BatteryProfile),
    SetTurbo(bool),
    ApplyRgb {
        profile: String,
        effect: RgbEffect,
        use_preview: bool,
    },
    RgbTestSlot {
        hardware_id: u8,
    },
    RgbCompatTest,
    ExperimentalTestConfirm { visual_ok: bool },
    ExperimentalRevoke,
    SetBatteryPersistence {
        persist_after_boot: bool,
        reapply_after_resume: bool,
    },
    HibernateSetup,
}
#[derive(Clone, Debug)]
pub struct ApplyAck {
    pub summary_key: &'static str,
}

#[derive(Clone, Debug)]
pub struct MockBackend {
    pub scenario: Scenario,
    pub snapshot: HardwareSnapshot,
    pub fan_boost_active: bool,
}

impl MockBackend {
    pub fn new(scenario: Scenario) -> Self {
        let mut b = Self {
            scenario,
            snapshot: Self::base_snapshot(),
            fan_boost_active: false,
        };
        b.reset_for_scenario(scenario);
        b
    }
    fn base_snapshot() -> HardwareSnapshot {
        HardwareSnapshot {
            available: true,
            supported: true,
            fault: false,
            thermal_stabilization: false,
            fan_mode: FanMode::Automatic,
            fan_profile: None,
            cpu_curve: [20, 30, 45, 65, 85, 100],
            gpu_curve: [20, 28, 42, 60, 80, 96],
            battery_profile: BatteryProfile::HighCapacity,
            battery_profile_known: true,
            turbo_enabled: true,
            turbo_known: true,
            fan_known: true,
            hibernate_available: true,
            rgb_summary: Some("UserMode preview".into()),
            diverged: false,
        }
    }
    pub fn reset_for_scenario(&mut self, scenario: Scenario) {
        self.scenario = scenario;
        self.fan_boost_active = false;
        let mut s = Self::base_snapshot();
        match scenario {
            Scenario::Normal => {}
            Scenario::HardwareUnavailable => {
                s.available = false;
                s.supported = true;
                s.hibernate_available = false;
            }
            Scenario::UnsupportedHardware => {
                s.available = false;
                s.supported = false;
                s.hibernate_available = false;
            }
            Scenario::FaultDetected => {
                s.fault = true;
            }
            Scenario::ThermalStabilization => {
                s.thermal_stabilization = true;
            }
            Scenario::DivergedProfile => {
                s.diverged = true;
                s.fan_mode = FanMode::Automatic;
                s.fan_profile = None;
                s.battery_profile = BatteryProfile::HighCapacity;
            }
        }
        self.snapshot = s;
    }
    pub fn telemetry_available(&self) -> bool {
        self.snapshot.available && self.snapshot.supported
    }
    fn preflight(&self) -> Result<(), BackendError> {
        if !self.snapshot.supported {
            return Err(BackendError::UnsupportedHardware);
        }
        if !self.snapshot.available {
            return Err(BackendError::HardwareUnavailable);
        }
        if self.snapshot.fault {
            return Err(BackendError::FaultDetected);
        }
        Ok(())
    }
    pub fn execute(&mut self, req: HardwareRequest) -> Result<ApplyAck, BackendError> {
        match req {
            HardwareRequest::SetFanMode(mode) => {
                self.preflight()?;
                if self.snapshot.thermal_stabilization {
                    return Err(BackendError::ThermalStabilization);
                }
                self.snapshot.fan_mode = mode;
                if mode == FanMode::Automatic {
                    self.snapshot.fan_profile = None;
                }
                self.snapshot.diverged = false;
                Ok(ApplyAck {
                    summary_key: if mode == FanMode::Automatic {
                        "status_automatic"
                    } else {
                        "status_custom_active"
                    },
                })
            }
            HardwareRequest::ApplyFan {
                mode,
                profile_name,
                temps,
                gpu_temps,
                cpu_curve,
                gpu_curve,
            } => {
                self.preflight()?;
                if self.snapshot.thermal_stabilization {
                    return Err(BackendError::ThermalStabilization);
                }
                curve_validation(&temps, &cpu_curve).map_err(BackendError::Validation)?;
                curve_validation_gpu(&gpu_temps, &gpu_curve).map_err(BackendError::Validation)?;
                self.snapshot.fan_mode = mode;
                self.snapshot.fan_profile = profile_name;
                self.snapshot.cpu_curve = cpu_curve;
                self.snapshot.gpu_curve = gpu_curve;
                self.snapshot.diverged = false;
                Ok(ApplyAck {
                    summary_key: "status_custom_active",
                })
            }
            HardwareRequest::RestoreFanAutomatic => {
                self.preflight()?;
                self.snapshot.fan_mode = FanMode::Automatic;
                self.snapshot.fan_profile = None;
                self.snapshot.diverged = false;
                self.fan_boost_active = false;
                Ok(ApplyAck {
                    summary_key: "status_automatic",
                })
            }
            HardwareRequest::SetFanBoost(enabled) => {
                self.preflight()?;
                self.fan_boost_active = enabled;
                Ok(ApplyAck {
                    summary_key: if enabled {
                        "fan_boost_enabled"
                    } else {
                        "fan_boost_disabled"
                    },
                })
            }
            HardwareRequest::SetFanResumeReapply(_) => {
                self.preflight()?;
                Ok(ApplyAck {
                    summary_key: "fan_resume_reapply_saved",
                })
            }
            HardwareRequest::SetFanBootRestore(_) => {
                self.preflight()?;
                Ok(ApplyAck {
                    summary_key: "fan_boot_restore_saved",
                })
            }
            HardwareRequest::SetBatteryProfile(p) => {
                self.preflight()?;
                self.snapshot.battery_profile = p;
                self.snapshot.diverged = false;
                Ok(ApplyAck {
                    summary_key: "battery_applied",
                })
            }
            HardwareRequest::SetTurbo(on) => {
                self.preflight()?;
                self.snapshot.turbo_enabled = on;
                self.snapshot.diverged = false;
                Ok(ApplyAck {
                    summary_key: "turbo_applied",
                })
            }
            HardwareRequest::SetBatteryPersistence { .. } => {
                self.preflight()?;
                Ok(ApplyAck {
                    summary_key: "battery_persistence_saved",
                })
            }
            HardwareRequest::ApplyRgb {
                profile, effect, ..
            } => {
                self.preflight()?;
                self.snapshot.rgb_summary = Some(format!("{profile} · {}", effect.name()));
                Ok(ApplyAck {
                    summary_key: "rgb_status_applied",
                })
            }
            HardwareRequest::RgbTestSlot { hardware_id } => {
                self.preflight()?;
                if hardware_id >= 126 {
                    return Err(BackendError::NotAvailable);
                }
                Ok(ApplyAck {
                    summary_key: "layout_scan_sent",
                })
            }
            HardwareRequest::RgbCompatTest => {
                self.preflight()?;
                Ok(ApplyAck { summary_key: "compat_rgb_test_sent" })
            }
            HardwareRequest::ExperimentalTestConfirm { visual_ok } => {
                self.preflight()?;
                Ok(ApplyAck {
                    summary_key: if visual_ok { "compat_test_confirmed" } else { "compat_test_failed" },
                })
            }
            HardwareRequest::ExperimentalRevoke => {
                self.preflight()?;
                Ok(ApplyAck { summary_key: "compat_consent_revoked" })
            }
            HardwareRequest::HibernateSetup => {
                self.preflight()?;
                Ok(ApplyAck {
                    summary_key: "hibernate_setup_done",
                })
            }
        }
    }
    pub fn recover_to_normal(&mut self) {
        self.reset_for_scenario(Scenario::Normal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_apply_and_turbo_and_battery() {
        let mut b = MockBackend::new(Scenario::Normal);
        assert!(
            b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Eco))
                .is_ok()
        );
        assert_eq!(b.snapshot.battery_profile, BatteryProfile::Eco);
        assert!(b.execute(HardwareRequest::SetTurbo(false)).is_ok());
        assert!(!b.snapshot.turbo_enabled);
    }
    #[test]
    fn scenarios_block_or_fail_safely() {
        let mut b = MockBackend::new(Scenario::HardwareUnavailable);
        assert_eq!(
            b.execute(HardwareRequest::SetTurbo(false)).unwrap_err(),
            BackendError::HardwareUnavailable
        );
        let mut b = MockBackend::new(Scenario::UnsupportedHardware);
        assert_eq!(
            b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Eco))
                .unwrap_err(),
            BackendError::UnsupportedHardware
        );
        let mut b = MockBackend::new(Scenario::FaultDetected);
        assert_eq!(
            b.execute(HardwareRequest::RestoreFanAutomatic).unwrap_err(),
            BackendError::FaultDetected
        );
        let mut b = MockBackend::new(Scenario::ThermalStabilization);
        assert_eq!(
            b.execute(HardwareRequest::SetFanMode(FanMode::Manual))
                .unwrap_err(),
            BackendError::ThermalStabilization
        );
        assert!(b.execute(HardwareRequest::RestoreFanAutomatic).is_ok());
        assert!(
            b.execute(HardwareRequest::SetBatteryProfile(BatteryProfile::Balanced))
                .is_ok()
        );
    }
    #[test]
    fn validation_rejects_non_monotonic_curve() {
        let mut b = MockBackend::new(Scenario::Normal);
        let err = b
            .execute(HardwareRequest::ApplyFan {
                mode: FanMode::NativeCurve,
                profile_name: None,
                temps: CURVE_TEMPS,
                gpu_temps: CURVE_GPU_TEMPS,
                cpu_curve: [20, 30, 45, 40, 85, 100],
                gpu_curve: [20, 28, 42, 60, 80, 96],
            })
            .unwrap_err();
        assert!(matches!(
            err,
            BackendError::Validation("curve_err_monotonic")
        ));
    }
}
