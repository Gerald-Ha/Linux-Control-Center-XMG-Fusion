// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

#![allow(
    clippy::collapsible_if,
    clippy::type_complexity,
    clippy::manual_div_ceil,
    clippy::let_unit_value
)]
//! Productive (real hardware) backend adapter.
//!
//! Read-only telemetry uses only unprivileged, documented kernel interfaces
//! (DMI, power_supply, hwmon, thermal, cpufreq/intel_pstate, /proc, world-readable
//! fan kernel status, nvidia-smi read-only query, USB sysfs). Privileged
//! operations are routed through a narrowly allowlisted root helper; this
//! module never opens EC/HID devices, never writes sysfs directly and never
//! runs arbitrary shell commands.
use crate::compat::CompatibilityReport;
use crate::mock::HardwareRequest;
use crate::model::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const DEFAULT_HELPER_PATH: &str = "/usr/lib/linux-control-center-xmg/lcc-helper.py";
pub const FAN_SYSFS_STATUS: &str = "/sys/kernel/xmg_fan_lifecycle/status";
pub const BATTERY_SYSFS_STATUS: &str = "/sys/kernel/xmg_battery_lifecycle/status";
pub const HIBERNATE_GIB: u64 = 1024 * 1024 * 1024;
pub const HIBERNATE_MIN_SWAP_BYTES: u64 = HIBERNATE_GIB;
pub const HIBERNATE_SWAP_RESERVE_BYTES: u64 = 16 * HIBERNATE_GIB;
pub const HIBERNATE_FALLBACK_SWAP_BYTES: u64 = 48 * HIBERNATE_GIB;
pub const KNOWN_PROFILES_PATHS: [&str; 1] =
    ["/usr/lib/linux-control-center-xmg/known_profiles_20261221.json"];
pub const EMBEDDED_KNOWN_PROFILES: &str = include_str!("../resources/known_profiles_20261221.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperError {
    NotInstalled,
    Denied,
    Timeout,
    InvalidResponse,
    RgbServiceMissing,
    RgbAuthorizationRequired,
    OperationFailed,
}

static LAST_HELPER_DETAIL: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn set_last_helper_detail(detail: Option<String>) {
    if let Some(m) = LAST_HELPER_DETAIL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .as_mut()
    {
        **m = detail;
    }
}

pub fn take_last_helper_detail() -> Option<String> {
    LAST_HELPER_DETAIL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|mut g| g.take())
}

impl HelperError {
    pub fn backend_error(self) -> BackendError {
        match self {
            HelperError::NotInstalled => BackendError::PrivilegedHelperRequired,
            HelperError::Denied => BackendError::PrivilegedHelperDenied,
            HelperError::RgbServiceMissing => BackendError::RgbServiceMissing,
            HelperError::RgbAuthorizationRequired => BackendError::RgbAuthorizationRequired,
            HelperError::Timeout | HelperError::InvalidResponse | HelperError::OperationFailed => {
                BackendError::ProductiveOperationFailed
            }
        }
    }
    pub fn key(self) -> &'static str {
        self.backend_error().key()
    }
}

#[derive(Clone, Debug, Default)]
pub struct DmiInfo {
    pub sys_vendor: String,
    pub product_name: String,
    pub product_sku: String,
    pub board_vendor: String,
    pub board_name: String,
    pub bios_version: String,
    pub bios_date: String,
    pub ec_firmware: String,
}
impl DmiInfo {
    pub fn fingerprint_matches(&self) -> bool {
        self.sys_vendor == "SchenkerTechnologiesGmbH"
            && self.product_name == "XMG FUSION (E24)"
            && self.product_sku == "XFU15E24"
            && self.board_vendor == "NB02"
            && self.board_name == "GM5IXxA"
            && self.bios_version == "N.1.07A08"
            && self.bios_date == "11/06/2024"
            && self.ec_firmware == "1.23"
    }
    pub fn summary(&self) -> String {
        if self.product_name.is_empty() {
            "Unavailable".into()
        } else {
            format!(
                "{} {} · {} / {} · BIOS {} · EC {}",
                self.sys_vendor,
                self.product_name,
                self.board_vendor,
                self.board_name,
                self.bios_version,
                self.ec_firmware
            )
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct KnownFanProfile {
    pub id: String,
    pub category: String,
    pub layout: String,
    pub physical_status: String,
    pub table_sha256: String,
    pub table_hex: String,
    pub table_len: usize,
}
impl KnownFanProfile {
    pub fn is_native_curve(&self) -> bool {
        self.category == "temperature_dependent_curve"
    }
    pub fn fan_mode(&self) -> FanMode {
        if self.is_native_curve() {
            FanMode::NativeCurve
        } else {
            FanMode::Manual
        }
    }
    /// Only fully physically verified profiles are sent by the productive backend.
    pub fn physically_verified(&self) -> bool {
        self.physical_status == "physically_verified_fixed_duty_layout"
    }
}

#[derive(Clone, Debug, Default)]
pub struct FanKernelStatus {
    pub raw: BTreeMap<String, String>,
    pub state: String,
    pub last_code: String,
    pub active_profile: String,
    pub retained_profile: String,
    pub fault: bool,
    pub fault_reason: String,
    pub session_active: bool,
    pub lease_armed: bool,
    pub module_ref_held: bool,
    pub hardware_auto_verified: bool,
    pub activation_blocked: bool,
    pub resume_pending: bool,
    pub pm_generation: u64,
    pub total_writes: u64,
    pub ec_temp_raw: Option<i32>,
    pub ec_gpu_candidate_raw: Option<i32>,
    pub pwm_primary: Option<u8>,
    pub pwm_secondary: Option<u8>,
    pub rpm_primary: Option<u32>,
    pub rpm_secondary: Option<u32>,
    pub boost_telemetry_ok: bool,
    pub boost_active: bool,
    pub boost_consistent: bool,
    pub boost_control_raw: Option<u8>,
    pub boost_status_raw: Option<u8>,
    pub boost_trigger_raw: Option<u8>,
}
impl FanKernelStatus {
    pub fn parse(text: &str) -> Self {
        let mut raw = BTreeMap::new();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                raw.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let get = |k: &str| raw.get(k).cloned().unwrap_or_default();
        let b = |k: &str| matches!(get(k).as_str(), "1" | "true" | "yes");
        let n = |k: &str| get(k).parse::<i64>().ok();
        let h = |k: &str| {
            let v = get(k);
            let t = v.trim().trim_start_matches("0x").trim_start_matches("0X");
            if t.is_empty() {
                None
            } else {
                u8::from_str_radix(t, 16).ok()
            }
        };
        let state = get("state");
        let fault = b("fault_requires_review") || state == "fault_safe";
        Self {
            state: state.clone(),
            last_code: get("last_code"),
            active_profile: get("active_profile"),
            retained_profile: get("retained_profile"),
            fault,
            fault_reason: get("fault_reason"),
            session_active: b("session_active"),
            lease_armed: b("lease_armed"),
            module_ref_held: b("module_ref_held"),
            hardware_auto_verified: b("hardware_auto_verified"),
            activation_blocked: b("activation_blocked"),
            resume_pending: b("resume_pending"),
            pm_generation: n("pm_transition_generation").unwrap_or(0) as u64,
            total_writes: n("total_writes").unwrap_or(0) as u64,
            ec_temp_raw: n("ec_temp_raw").map(|v| v as i32),
            ec_gpu_candidate_raw: n("ec_gpu_candidate_raw").map(|v| v as i32),
            pwm_primary: n("pwm_primary")
                .filter(|v| *v >= 0 && *v <= 255)
                .map(|v| v as u8),
            pwm_secondary: n("pwm_secondary")
                .filter(|v| *v >= 0 && *v <= 255)
                .map(|v| v as u8),
            rpm_primary: n("rpm_primary").filter(|v| *v >= 0).map(|v| v as u32),
            rpm_secondary: n("rpm_secondary").filter(|v| *v >= 0).map(|v| v as u32),
            boost_telemetry_ok: get("boost_telemetry_status") == "ok",
            boost_active: b("boost_active"),
            boost_consistent: b("boost_consistent"),
            boost_control_raw: h("boost_control_raw"),
            boost_status_raw: h("boost_status_raw"),
            boost_trigger_raw: h("boost_trigger_raw"),
            raw,
        }
    }
    pub fn from_kernel_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let mut text = String::new();
        for (k, val) in obj {
            let sv = match val {
                Value::String(s) => s.clone(),
                Value::Bool(bb) => {
                    if *bb {
                        "1".to_string()
                    } else {
                        "0".to_string()
                    }
                }
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            text.push_str(k);
            text.push('=');
            text.push_str(&sv);
            text.push('\n');
        }
        if !text.contains("state=") {
            return None;
        }
        Some(Self::parse(&text))
    }
    pub fn automatic(&self) -> bool {
        matches!(
            self.state.as_str(),
            "loaded_automatic" | "recovered_automatic"
        ) || self.state.starts_with("automatic_observed")
    }
    pub fn controlled(&self) -> bool {
        self.state == "controlled_active"
    }
}

#[derive(Clone, Debug, Default)]
pub struct TurboInfo {
    pub known: bool,
    pub enabled: bool,
    pub no_turbo_raw: String,
    pub pstate_status: String,
    pub supported: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct HibernateInfo {
    pub status_code: String,
    pub available: bool,
    pub issues: Vec<String>,
    pub kernel_supported: bool,
    pub mem_total_kib: u64,
    pub active_anon_kib: u64,
    pub image_size_bytes: u64,
    pub swap_path: Option<String>,
    pub swap_size_bytes: u64,
    pub swap_priority: i32,
    pub swap_available_kib: u64,
    pub system_swap_size_bytes: u64,
    pub recommended_swap_bytes: u64,
    pub minimum_swap_bytes: u64,
    pub maximum_swap_bytes: u64,
    pub disk_free_bytes: u64,
    pub fstab_entry: bool,
    pub dracut_resume_config: bool,
    pub initrd_present: bool,
    pub initrd_path: String,
    pub efi_hibernate_location_present: bool,
    pub pending_image_state: bool,
    pub setup_possible: bool,
    pub privileged_verified: bool,
    pub setup_target_path: Option<String>,
    pub setup_required_bytes: Option<u64>,
    pub setup_safe: bool,
    pub setup_blockers: Vec<String>,
    /// True only after the privileged backend confirmed encryption for the
    /// target filesystem; unprivileged previews stay false.
    pub target_encrypted: bool,
    /// True only when the privileged backend (live or matching persisted
    /// verification) confirmed the LCC-managed setup record exists.
    pub managed: bool,
    /// Initramfs was regenerated after the current boot; a restart is needed
    /// before the resume-capable initrd is actually used by the kernel.
    pub restart_required: bool,
    /// A persisted privileged verification exists but current unprivileged
    /// system facts no longer match it (configuration changed).
    pub verification_stale: bool,
    /// Metadata of the current initrd used to validate a persisted
    /// privileged verification without another administrator authentication.
    pub initrd_mtime_secs: u64,
    pub initrd_size_bytes: u64,
    pub boot_time_secs: u64,
    /// systemd-logind CanHibernate result when reported by the helper
    /// (technical readiness vs desktop user authorization distinction).
    pub logind_can_hibernate: Option<String>,
    /// Unprivileged ownership markers for the LCC-managed Hibernate recipe
    /// (exact dracut file plus exact new or legacy managed fstab line). Only
    /// used to make Remove Hibernate reachable before verification; the
    /// privileged rollback still validates the root-owned managed record.
    pub lcc_dracut_conf_present: bool,
    pub lcc_fstab_line_present: bool,
}
impl HibernateInfo {
    pub fn required_gib(&self) -> f64 {
        self.recommended_swap_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
    pub fn disk_free_gib(&self) -> f64 {
        self.disk_free_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
    /// Unprivileged markers that a dedicated `/swap.hibernate` configuration
    /// exists. The initrd contents still require the privileged helper; this
    /// only distinguishes "configured, verification pending" from "not set up".
    pub fn configured_present(&self) -> bool {
        self.swap_path.as_deref() == Some("/swap.hibernate")
            && self.fstab_entry
            && self.dracut_resume_config
            && self.initrd_present
    }
    /// Unprivileged candidate for an LCC-managed Hibernate setup: dedicated
    /// `/swap.hibernate` file, the exact LCC dracut marker and one of the
    /// exact LCC fstab lines (new automatic-priority line or legacy pri=10
    /// line from previous releases), plus the initramfs. This is only a UI
    /// ownership candidate; the privileged backend still verifies the
    /// root-owned managed installation record before removing anything.
    pub fn lcc_managed_candidate(&self) -> bool {
        let target_present = self.swap_path.as_deref() == Some("/swap.hibernate")
            || Path::new("/swap.hibernate").is_file();
        target_present
            && self.lcc_fstab_line_present
            && self.lcc_dracut_conf_present
            && self.initrd_present
    }
    /// Generic unprivileged markers that some hibernation configuration exists
    /// (including a foreign/external setup). Never used to offer removal.
    pub fn configuration_markers_present(&self) -> bool {
        self.configured_present()
            || self.lcc_managed_candidate()
            || (self.swap_path.is_some()
                && self.fstab_entry
                && self.dracut_resume_config
                && self.initrd_present)
    }
    /// Whether the GUI may offer the Hibernate setup dialog. Before privileged
    /// verification it uses the unprivileged heuristic; afterwards only the
    /// helper-verified setup plan decides.
    pub fn setup_allowed(&self) -> bool {
        if self.available || self.configuration_markers_present() {
            return false;
        }
        if self.privileged_verified {
            // A verified helper status with a safe plan allows setup. If the
            // helper returned no plan and no blockers, keep setup reachable so
            // the user is not left without an action; the privileged backend
            // still revalidates the full plan and every safety condition.
            self.setup_safe || self.setup_blockers.is_empty()
        } else {
            self.setup_possible
        }
    }
    /// Whether the GUI may offer removal of the managed Hibernate setup.
    pub fn removal_offered(&self) -> bool {
        // Remove visibility must not depend on readiness verification. It is
        // offered when the privileged backend confirmed LCC ownership, or
        // before verification when the exact LCC-managed markers exist. If the
        // backend explicitly verified ownership as false (foreign setup), it
        // is never offered. Rollback always re-validates the root-owned record.
        if self.managed {
            true
        } else if self.privileged_verified {
            false
        } else {
            self.lcc_managed_candidate()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RgbDeviceInfo {
    pub usb_present: bool,
    pub vendor_id: String,
    pub product_id: String,
    pub interface_usage: String,
    pub helper_present: bool,
    pub bundle_deployed: bool,
    pub owner_marker_present: bool,
    pub capture_permission_required: bool,
    pub summary: String,
    pub apply_result: Option<String>,
    pub verification_level: String,
}

#[derive(Clone, Debug)]
pub struct ProductiveState {
    pub helper_path: PathBuf,
    pub helper_present: bool,
    pub telemetry: TelemetrySample,
    pub snapshot: HardwareSnapshot,
    pub dmi: DmiInfo,
    pub compat: CompatibilityReport,
    pub supported: bool,
    pub available: bool,
    pub os_name: String,
    pub kernel: String,
    pub cpu_model: String,
    pub fan_status: Option<FanKernelStatus>,
    pub known_profiles: Vec<KnownFanProfile>,
    pub turbo: TurboInfo,
    pub hibernate: HibernateInfo,
    pub rgb: RgbDeviceInfo,
    pub fan_service_active: bool,
    pub fan_module_loaded: bool,
    pub battery_module_loaded: bool,
    pub battery_product: Option<Value>,
    pub rgb_status_verified: bool,
    pub privileged_status: Option<Value>,
    pub boot_restore: Option<Value>,
    pub thermal_safety: Option<Value>,
    pub privileged_error: Option<String>,
    pub ubuntu_power_mode: Option<UbuntuPowerMode>,
    pub ubuntu_power_mode_error: Option<String>,
    pub last_refresh_error: Option<String>,
    pub hibernate_verification_cache: Option<HibernateVerification>,
    cpu_prev: Option<(u64, u64)>,
    power_prev: Option<(u64, Instant)>,
    gpu_prev: Option<(Instant, Option<f32>, Option<f32>)>,
    pub last_refresh: Option<Instant>,
}

fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}
fn read_first_line(path: &str) -> Option<String> {
    read_trim(path).and_then(|s| s.lines().next().map(|l| l.to_string()))
}
fn read_u64(path: &str) -> Option<u64> {
    read_trim(path).and_then(|s| s.parse().ok())
}

/// Parse the world-readable battery kernel status into the committed charging
/// profile. Returns None for fault/invalid states so the UI keeps "Unknown".
pub fn battery_profile_from_status(text: &str) -> Option<BatteryProfile> {
    let mut mode = "";
    let mut committed: Option<u32> = None;
    let mut desired: Option<u32> = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        if k == "mode" {
            mode = v;
        } else if k == "committed_profile_bits" || k == "desired_bits" {
            let parsed = v
                .strip_prefix("0x")
                .or_else(|| v.strip_prefix("0X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok());
            if k == "committed_profile_bits" {
                committed = parsed;
            } else {
                desired = parsed;
            }
        }
    }
    if !matches!(
        mode,
        "IDLE" | "HOLD_ACTIVE" | "FOREIGN_ACTIVE" | "SUSPENDED_HOLD"
    ) {
        return None;
    }
    let bits = committed.or(desired)?;
    match bits & 0x30 {
        0x10 => Some(BatteryProfile::Balanced),
        0x20 => Some(BatteryProfile::Eco),
        0x00 => Some(BatteryProfile::HighCapacity),
        _ => None,
    }
}

pub fn helper_path() -> PathBuf {
    if let Ok(v) = std::env::var("LCC_HELPER_PATH") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(DEFAULT_HELPER_PATH)
}
pub fn helper_present() -> bool {
    helper_path().is_file()
}

pub fn rgb_bundle_deployed() -> bool {
    Path::new("/run/xmg-rgb-native/protected/rgb_native_privileged_backend.py").is_file()
}

fn run_cmd_timeout(cmd: &mut Command, timeout: Duration) -> Option<(i32, String, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut err);
                }
                return Some((status.code().unwrap_or(-1), out, err));
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Run one allowlisted command through the fixed privileged helper.
///
/// In the real application the first call authenticates via pkexec and keeps a
/// narrow root helper session alive (allowlisted JSON-line commands only, idle
/// timeout 900 s, same idea as a sudo timestamp). Subsequent changes reuse the
/// session without repeated polkit prompts. `LCC_HELPER_PATH` is reserved for
/// offline tests and uses one-shot execution.
pub fn run_helper(command: &str, params: Value) -> Result<Value, HelperError> {
    let path = helper_path();
    if !path.is_file() {
        return Err(HelperError::NotInstalled);
    }
    let payload = json!({"command": command, "params": params}).to_string();
    if std::env::var_os("LCC_HELPER_PATH").is_some() {
        return run_helper_oneshot(&path, &payload);
    }
    run_helper_session(&path, &payload)
}

fn run_helper_oneshot(path: &Path, payload: &str) -> Result<Value, HelperError> {
    let mut cmd = Command::new(path);
    cmd.arg("--once");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| HelperError::Denied)?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() > Duration::from_secs(120) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(HelperError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return Err(HelperError::OperationFailed),
        }
    };
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut err);
    }
    if let Some(line) = out.lines().rev().find(|l| l.trim_start().starts_with('{')) {
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            return helper_response(v, Some((&err, &status)));
        }
    }
    if acl_denied(&err, &status) {
        return Err(HelperError::Denied);
    }
    Err(HelperError::InvalidResponse)
}

fn helper_response(
    v: Value,
    io: Option<(&str, &std::process::ExitStatus)>,
) -> Result<Value, HelperError> {
    if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
        set_last_helper_detail(None);
        return Ok(v);
    }
    let code = v.get("code").and_then(|x| x.as_str()).unwrap_or("");
    let detail = v.get("detail").and_then(|x| x.as_str()).unwrap_or("");
    set_last_helper_detail(Some(if detail.is_empty() {
        code.to_string()
    } else {
        format!("{code}: {detail}")
    }));
    Err(match code {
        "authorization_required" if detail.contains("RGB") => HelperError::RgbAuthorizationRequired,
        "authorization_denied" | "authorization_required" | "not_root" | "permission_denied" => {
            HelperError::Denied
        }
        "operation_failed" if detail.contains("privileged RGB bundle not deployed") => {
            HelperError::RgbServiceMissing
        }
        "error" if io.map(|(err, st)| acl_denied(err, st)).unwrap_or(false) => HelperError::Denied,
        _ => HelperError::OperationFailed,
    })
}

struct HelperSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    last_used: Instant,
}

static HELPER_SESSION: OnceLock<Mutex<Option<HelperSession>>> = OnceLock::new();
const HELPER_SESSION_PROACTIVE_RENEW_S: u64 = 880;

fn run_helper_session(path: &Path, payload: &str) -> Result<Value, HelperError> {
    let mutex = HELPER_SESSION.get_or_init(|| Mutex::new(None));
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    for attempt in 0..2 {
        let stale = guard
            .as_ref()
            .map(|s| s.last_used.elapsed() > Duration::from_secs(HELPER_SESSION_PROACTIVE_RENEW_S))
            .unwrap_or(false);
        if stale {
            if let Some(mut old) = guard.take() {
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
        }
        if guard.is_none() {
            // Invoke the root-owned helper script directly so the polkit rule
            // can match the exact installed program path. The helper's shebang
            // selects /usr/bin/python3 and its RGB backend is still launched
            // with python3 -I internally.
            let mut cmd = Command::new("/usr/bin/pkexec");
            cmd.arg(path).arg("--session");
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut child = cmd.spawn().map_err(|_| HelperError::Denied)?;
            let stdin = child.stdin.take().ok_or(HelperError::InvalidResponse)?;
            let stdout = child.stdout.take().ok_or(HelperError::InvalidResponse)?;
            *guard = Some(HelperSession {
                child,
                stdin,
                stdout: BufReader::new(stdout),
                last_used: Instant::now(),
            });
        }
        let sess = guard.as_mut().ok_or(HelperError::InvalidResponse)?;
        let write_res = sess
            .stdin
            .write_all(payload.as_bytes())
            .and_then(|_| sess.stdin.write_all(b"\n"))
            .and_then(|_| sess.stdin.flush());
        if write_res.is_err() {
            if let Some(mut old) = guard.take() {
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
            if attempt == 0 {
                continue;
            }
            return Err(HelperError::OperationFailed);
        }
        let fd = sess.stdout.get_ref().as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, 600_000) };
        if prc == 0 {
            if let Some(mut old) = guard.take() {
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
            return Err(HelperError::Timeout);
        }
        if prc < 0 {
            guard.take();
            return Err(HelperError::InvalidResponse);
        }
        let mut line = String::new();
        match sess.stdout.read_line(&mut line) {
            Ok(0) => {
                let status = sess.child.wait().ok();
                guard.take();
                let code = status.and_then(|s| s.code());
                if attempt == 0 && code == Some(0) {
                    // Session exited due to idle timeout: re-authenticate once (sudo-like).
                    continue;
                }
                return Err(if matches!(code, Some(126) | Some(127)) {
                    HelperError::Denied
                } else {
                    HelperError::OperationFailed
                });
            }
            Ok(_) => {
                sess.last_used = Instant::now();
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    return helper_response(v, None);
                }
                return Err(HelperError::InvalidResponse);
            }
            Err(_) => {
                guard.take();
                return Err(HelperError::InvalidResponse);
            }
        }
    }
    Err(HelperError::OperationFailed)
}

pub const DEFAULT_RGB_MUSIC_SOCKET: &str = "/run/xmg-fan-lifecycle/rgb-music.sock";

pub fn rgb_music_socket_path() -> PathBuf {
    if let Ok(v) = std::env::var("LCC_RGB_MUSIC_SOCKET") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(DEFAULT_RGB_MUSIC_SOCKET)
}

/// True when the root lifecycle service exposes its narrow Music stream
/// socket. No connection or helper authentication is attempted here.
pub fn rgb_music_service_available() -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::symlink_metadata(rgb_music_socket_path())
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Run one allowlisted Music stream command through the narrow root service
/// socket (no pkexec password prompt). When the socket is not present the
/// existing authenticated helper session path is used as fallback; explicit
/// tests using LCC_HELPER_PATH keep that path.
pub fn run_music_helper(command: &str, params: Value) -> Result<Value, HelperError> {
    if std::env::var_os("LCC_HELPER_PATH").is_some() {
        return run_helper(command, params);
    }
    let path = rgb_music_socket_path();
    if rgb_music_service_available() {
        return run_rgb_music_command_at(&path, command, params, Duration::from_secs(30));
    }
    run_helper(command, params)
}

fn run_rgb_music_command_at(
    path: &Path,
    command: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, HelperError> {
    if !matches!(
        command,
        "music-start" | "music-row" | "music-keepalive" | "music-stop"
    ) {
        return Err(HelperError::OperationFailed);
    }
    if !params.is_object() {
        return Err(HelperError::OperationFailed);
    }
    let mut stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|_| HelperError::OperationFailed)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| HelperError::OperationFailed)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| HelperError::OperationFailed)?;
    let payload = json!({"cmd": command, "params": params}).to_string();
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|_| HelperError::OperationFailed)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return Err(HelperError::InvalidResponse),
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Err(HelperError::Timeout)
        }
        Err(_) => return Err(HelperError::InvalidResponse),
    }
    let v: Value = serde_json::from_str(line.trim()).map_err(|_| HelperError::InvalidResponse)?;
    helper_response(v, None)
}

pub const DEFAULT_RGB_INACTIVITY_SOCKET: &str = "/run/xmg-fan-lifecycle/rgb-inactivity.sock";

pub fn rgb_inactivity_socket_path() -> PathBuf {
    if let Ok(v) = std::env::var("LCC_RGB_INACTIVITY_SOCKET") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(DEFAULT_RGB_INACTIVITY_SOCKET)
}

/// True when the existing root lifecycle service exposes its narrow
/// RGB-inactivity command socket. No connection or helper authentication is
/// attempted here.
pub fn rgb_inactivity_service_available() -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::symlink_metadata(rgb_inactivity_socket_path())
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Send one of the two exact allowlisted RGB inactivity commands to the
/// existing root lifecycle service. No user-supplied effect/colour/HID
/// parameters are accepted; the service runs the same root RGB helper /
/// snapshot authorization path used by boot and suspend/hibernate restore.
pub fn run_rgb_inactivity_command(
    command: &str,
    timeout: Duration,
) -> Result<Value, HelperError> {
    run_rgb_inactivity_command_at(&rgb_inactivity_socket_path(), command, timeout)
}

fn run_rgb_inactivity_command_at(
    path: &Path,
    command: &str,
    timeout: Duration,
) -> Result<Value, HelperError> {
    if !matches!(
        command,
        "rgb-inactivity-off" | "rgb-inactivity-restore"
    ) {
        return Err(HelperError::OperationFailed);
    }
    let mut stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|_| HelperError::OperationFailed)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| HelperError::OperationFailed)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| HelperError::OperationFailed)?;
    let payload = json!({"cmd": command}).to_string();
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|_| HelperError::OperationFailed)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return Err(HelperError::InvalidResponse),
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            return Err(HelperError::Timeout)
        }
        Err(_) => return Err(HelperError::InvalidResponse),
    }
    let v: Value = serde_json::from_str(line.trim()).map_err(|_| HelperError::InvalidResponse)?;
    if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
        set_last_helper_detail(None);
        return Ok(v);
    }
    let error = v.get("error").and_then(|x| x.as_str()).unwrap_or("");
    let detail = v.get("detail").and_then(|x| x.as_str()).unwrap_or("");
    set_last_helper_detail(Some(if detail.is_empty() {
        error.to_string()
    } else {
        format!("{error}: {detail}")
    }));
    Err(match error {
        "authorization_required"
        | "authorization_denied"
        | "experimental_consent_required"
        | "experimental_visual_confirmation_required" => HelperError::RgbAuthorizationRequired,
        "busy" | "request_error" | "request_not_object" | "invalid_request"
        | "unknown_command" | "rgb_setup_unavailable" | "snapshot_missing"
        | "snapshot_refused" | "helper_failed" | "timeout" | "invalid_response" => {
            HelperError::OperationFailed
        }
        _ => HelperError::OperationFailed,
    })
}

fn acl_denied(stderr: &str, status: &std::process::ExitStatus) -> bool {
    let code = status.code().unwrap_or(-1);
    if code == 126 || code == 127 {
        return true;
    }
    let low = stderr.to_lowercase();
    [
        "dismissed",
        "not authorized",
        "error executing command as another user",
        "access denied",
        "authentication",
    ]
    .iter()
    .any(|p| low.contains(p))
}

pub fn collect_dmi() -> DmiInfo {
    DmiInfo {
        sys_vendor: read_trim("/sys/class/dmi/id/sys_vendor").unwrap_or_default(),
        product_name: read_trim("/sys/class/dmi/id/product_name").unwrap_or_default(),
        product_sku: read_trim("/sys/class/dmi/id/product_sku").unwrap_or_default(),
        board_vendor: read_trim("/sys/class/dmi/id/board_vendor").unwrap_or_default(),
        board_name: read_trim("/sys/class/dmi/id/board_name").unwrap_or_default(),
        bios_version: read_trim("/sys/class/dmi/id/bios_version").unwrap_or_default(),
        bios_date: read_trim("/sys/class/dmi/id/bios_date").unwrap_or_default(),
        ec_firmware: read_trim("/sys/class/dmi/id/ec_firmware_release").unwrap_or_default(),
    }
}

pub fn load_known_profiles() -> Vec<KnownFanProfile> {
    let source = KNOWN_PROFILES_PATHS
        .iter()
        .find_map(|p| fs::read_to_string(p).ok())
        .unwrap_or_else(|| EMBEDDED_KNOWN_PROFILES.to_string());
    let Ok(v) = serde_json::from_str::<Value>(&source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(map) = v.get("profiles").and_then(|x| x.as_object()) {
        for (id, p) in map {
            out.push(KnownFanProfile {
                id: id.clone(),
                category: p
                    .get("category")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .into(),
                layout: p
                    .get("layout")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .into(),
                physical_status: p
                    .get("physical_status")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .into(),
                table_sha256: p
                    .get("sha256")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .into(),
                table_hex: p
                    .get("table_hex")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .into(),
                table_len: p.get("table_len").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn read_os_name() -> String {
    if let Ok(s) = fs::read_to_string("/etc/os-release") {
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("PRETTY_NAME=") {
                return v.trim_matches('"').to_string();
            }
        }
    }
    "Unknown".into()
}

fn read_cpu_model() -> String {
    if let Ok(s) = fs::read_to_string("/proc/cpuinfo") {
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("model name") {
                if let Some((_, val)) = v.split_once(':') {
                    return val.trim().to_string();
                }
            }
        }
    }
    "Unknown".into()
}

fn read_cpu_usage(prev: Option<(u64, u64)>) -> (Option<f32>, Option<(u64, u64)>) {
    let Some(line) = read_first_line("/proc/stat") else {
        return (None, prev);
    };
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    if vals.len() < 4 {
        return (None, prev);
    }
    let total: u64 = vals.iter().sum();
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let busy = total.saturating_sub(idle);
    let usage = match prev {
        Some((pt, pb)) if total > pt && busy >= pb => {
            Some((((busy - pb) as f64 / (total - pt) as f64) * 100.0).clamp(0.0, 100.0) as f32)
        }
        _ => None,
    };
    (usage, Some((total, busy)))
}

fn read_cpu_temp() -> Option<f32> {
    let mut package: Option<f32> = None;
    let mut max_core: Option<f32> = None;
    if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
        for entry in entries.flatten() {
            let dir = entry.path();
            if read_trim(&format!("{}/name", dir.display())).as_deref() != Some("coretemp") {
                continue;
            }
            if let Ok(files) = fs::read_dir(&dir) {
                for f in files.flatten() {
                    let name = f.file_name().to_string_lossy().to_string();
                    if let Some(stem) = name.strip_suffix("_label") {
                        let label =
                            read_trim(&format!("{}/{name}", dir.display())).unwrap_or_default();
                        if let Some(milli) = read_u64(&format!("{}/{stem}_input", dir.display())) {
                            let c = milli as f32 / 1000.0;
                            if label == "Package id 0" {
                                package = Some(c);
                            }
                            max_core = Some(max_core.map_or(c, |m: f32| m.max(c)));
                        }
                    }
                }
            }
        }
    }
    package.or(max_core)
}

fn read_cpu_freq_mhz() -> Option<u32> {
    let entries = fs::read_dir("/sys/devices/system/cpu").ok()?;
    let mut total = 0u64;
    let mut count = 0u64;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with("cpu") || !name[3..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Some(khz) = read_u64(&format!("{}/cpufreq/scaling_cur_freq", e.path().display())) {
            total += khz;
            count += 1;
        }
    }
    total.checked_div(count).map(|v| (v / 1000) as u32)
}

fn read_cpu_power_w(prev: Option<(u64, Instant)>) -> (Option<f32>, Option<(u64, Instant)>) {
    let Some(uj) = read_u64("/sys/class/powercap/intel-rapl:0/energy_uj") else {
        return (None, prev);
    };
    let now = Instant::now();
    let watts = match prev {
        Some((puj, pt)) => {
            let dt = now.duration_since(pt).as_secs_f64();
            if dt >= 0.2 && uj >= puj {
                Some((((uj - puj) as f64 / 1_000_000.0) / dt) as f32)
            } else {
                None
            }
        }
        None => None,
    };
    (watts, Some((uj, now)))
}

fn query_gpu(
    prev: Option<(Instant, Option<f32>, Option<f32>)>,
) -> (
    Option<f32>,
    Option<f32>,
    Option<(Instant, Option<f32>, Option<f32>)>,
) {
    if let Some((at, t, u)) = prev {
        if at.elapsed() < Duration::from_secs(2) {
            return (t, u, prev);
        }
    }
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=temperature.gpu,utilization.gpu",
        "--format=csv,noheader,nounits",
    ]);
    let mut temp = None;
    let mut util = None;
    if let Some((0, out, _)) = run_cmd_timeout(&mut cmd, Duration::from_millis(900)) {
        if let Some(line) = out.lines().next() {
            let vals: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
            if vals.len() >= 2 {
                temp = vals[0].parse::<f32>().ok();
                util = vals[1].parse::<f32>().ok();
            }
        }
    }
    (temp, util, Some((Instant::now(), temp, util)))
}

fn read_battery(t: &mut TelemetrySample) {
    let mut ab = false;
    let mut ac = false;
    let mut acur = false;
    let mut avolt = false;
    let mut apow = false;
    if let Some(cap) =
        read_trim("/sys/class/power_supply/BAT0/capacity").and_then(|s| s.parse::<u8>().ok())
    {
        t.battery_pct = cap;
        ab = true;
    }
    match read_trim("/sys/class/power_supply/BAT0/status").as_deref() {
        Some("Charging") => t.battery_status = BatteryStatus::Charging,
        Some("Discharging") => t.battery_status = BatteryStatus::Discharging,
        Some("Full") => t.battery_status = BatteryStatus::Full,
        Some("Not charging") => t.battery_status = BatteryStatus::NotCharging,
        _ => {
            t.battery_status = BatteryStatus::NotCharging;
            ab = false;
        }
    }
    if let Some(ua) =
        read_trim("/sys/class/power_supply/BAT0/current_now").and_then(|s| s.parse::<i64>().ok())
    {
        let mut ma = (ua / 1000) as i32;
        if t.battery_status == BatteryStatus::Discharging && ma > 0 {
            ma = -ma;
        }
        t.battery_current_ma = ma;
        acur = true;
    }
    if let Some(uv) =
        read_trim("/sys/class/power_supply/BAT0/voltage_now").and_then(|s| s.parse::<u64>().ok())
    {
        t.battery_voltage_mv = (uv / 1000) as u32;
        avolt = true;
    }
    if acur && avolt {
        t.battery_power_w =
            (t.battery_voltage_mv as f32 * t.battery_current_ma as f32) / 1_000_000.0;
        apow = true;
    }
    if let Some(uf) =
        read_trim("/sys/class/power_supply/BAT0/charge_full").and_then(|s| s.parse::<u64>().ok())
    {
        t.charge_full_mah = (uf / 1000) as u32;
    }
    if let Some(ud) = read_trim("/sys/class/power_supply/BAT0/charge_full_design")
        .and_then(|s| s.parse::<u64>().ok())
    {
        t.charge_design_mah = (ud / 1000) as u32;
    }
    if let Some(un) =
        read_trim("/sys/class/power_supply/BAT0/charge_now").and_then(|s| s.parse::<u64>().ok())
    {
        t.charge_now_mah = (un / 1000) as u32;
    }
    if let Some(v) = read_trim("/sys/class/power_supply/AC0/online") {
        t.ac_online = v == "1";
        ac = true;
    }
    t.availability.battery = ab;
    t.availability.battery_current = acur;
    t.availability.battery_voltage = avolt;
    t.availability.battery_power = apow;
    t.availability.ac = ac;
}

fn parse_proc_meminfo(text: &str) -> (u64, u64) {
    let mut total = 0u64;
    let mut anon = 0u64;
    for l in text.lines() {
        let mut it = l.split_whitespace();
        match (it.next(), it.next()) {
            (Some("MemTotal:"), Some(v)) => total = v.parse().unwrap_or(0),
            (Some("Active(anon):"), Some(v)) => anon = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    (total, anon)
}

fn read_disk_free_bytes(path: &str) -> u64 {
    use std::ffi::CString;
    let Ok(c) = CString::new(path) else {
        return 0;
    };
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) == 0 {
            (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
        } else {
            0
        }
    }
}

/// Dynamic swap recommendation: round-up-1GiB(max(image_size, 40% RAM)).
/// The former fixed 48 GiB floor is only fallback when both inputs are unknown,
/// so 8..128 GiB machines receive proportional recommendations.
pub fn recommended_swap_bytes(mem_total_kib: u64, image_size_bytes: u64) -> u64 {
    let mem_total_bytes = mem_total_kib.saturating_mul(1024);
    let fraction = (mem_total_bytes as f64 * 0.40).ceil() as u64;
    let mut base = image_size_bytes.max(fraction);
    if base == 0 {
        base = HIBERNATE_FALLBACK_SWAP_BYTES;
    }
    base.max(HIBERNATE_MIN_SWAP_BYTES).div_ceil(HIBERNATE_GIB) * HIBERNATE_GIB
}

/// 100% of OS-detected physical RAM, rounded up to whole GiB (0 if unknown).
pub fn physical_ram_cap_bytes(mem_total_bytes: u64) -> u64 {
    if mem_total_bytes == 0 {
        0
    } else {
        mem_total_bytes.div_ceil(HIBERNATE_GIB) * HIBERNATE_GIB
    }
}

/// Dynamic setup size bounds in bytes: (minimum, maximum, recommended_clamped,
/// recommended_raw). Maximum = min(ceil(physical RAM), free SSD space minus
/// 16 GiB OS reserve), both in whole GiB. If less than 1 GiB fits, maximum=0.
pub fn setup_size_limits(
    mem_total_bytes: u64,
    free_bytes: u64,
    recommended_raw: u64,
) -> (u64, u64, u64, u64) {
    let disk_maximum =
        free_bytes.saturating_sub(HIBERNATE_SWAP_RESERVE_BYTES) / HIBERNATE_GIB * HIBERNATE_GIB;
    let maximum = physical_ram_cap_bytes(mem_total_bytes).min(disk_maximum);
    let minimum = HIBERNATE_MIN_SWAP_BYTES;
    let recommended = if maximum >= minimum {
        recommended_raw.clamp(minimum, maximum)
    } else {
        recommended_raw
    };
    (minimum, maximum, recommended, recommended_raw)
}

fn read_hibernate_info() -> HibernateInfo {
    let state = read_trim("/sys/power/state").unwrap_or_default();
    let kernel_supported = state.split_whitespace().any(|t| t == "disk");
    let image_size_bytes = read_u64("/sys/power/image_size").unwrap_or(0);
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let (mem_total_kib, active_anon_kib) = parse_proc_meminfo(&meminfo);
    let mut swap_path = None;
    let mut swap_size_bytes = 0u64;
    let mut system_swap_size_bytes = 0u64;
    let mut swap_priority = -1000000i32;
    let mut swap_available_kib = 0u64;
    if let Ok(text) = fs::read_to_string("/proc/swaps") {
        for line in text.lines().skip(1) {
            let p: Vec<&str> = line.split_whitespace().collect();
            if p.len() < 5 {
                continue;
            }
            let size_kib: u64 = p[2].parse().unwrap_or(0);
            let used_kib: u64 = p[3].parse().unwrap_or(0);
            let prio: i32 = p[4].parse().unwrap_or(-1000000);
            if p[1] != "file" && p[1] != "partition" {
                continue;
            }
            if p[0] != "/swap.hibernate" {
                system_swap_size_bytes = system_swap_size_bytes.saturating_add(size_kib * 1024);
            }
            let candidate_is_hibernate = p[0] == "/swap.hibernate";
            let current_is_hibernate = swap_path.as_deref() == Some("/swap.hibernate");
            let better = swap_path.is_none()
                || (candidate_is_hibernate && !current_is_hibernate)
                || (candidate_is_hibernate == current_is_hibernate
                    && (prio > swap_priority
                        || (prio == swap_priority
                            && size_kib.saturating_sub(used_kib) > swap_available_kib)));
            if better {
                swap_path = Some(p[0].to_string());
                swap_size_bytes = size_kib * 1024;
                swap_available_kib = size_kib.saturating_sub(used_kib);
                swap_priority = prio;
            }
        }
    }
    let recommended_raw = recommended_swap_bytes(mem_total_kib, image_size_bytes);
    // /swap.hibernate is created at the filesystem root; query that exact
    // filesystem so the displayed free space matches apply_setup().
    let target_parent = Path::new("/swap.hibernate")
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("/");
    let disk_free_bytes = read_disk_free_bytes(target_parent);
    let mem_total_bytes = mem_total_kib.saturating_mul(1024);
    let (minimum_swap_bytes, maximum_swap_bytes, recommended, _) =
        setup_size_limits(mem_total_bytes, disk_free_bytes, recommended_raw);
    let fstab_text = fs::read_to_string("/etc/fstab").unwrap_or_default();
    let fstab_entry = fstab_text.lines().any(|l| {
        let t = l.trim();
        !t.starts_with('#') && t.split_whitespace().next() == Some("/swap.hibernate")
    });
    let lcc_fstab_line_present = fstab_text.lines().any(|l| {
        let t = l.trim();
        t == "/swap.hibernate none swap sw 0 0" || t == "/swap.hibernate none swap sw,pri=10 0 0"
    });
    let dracut_resume_config = fs::read_dir("/etc/dracut.conf.d")
        .ok()
        .map(|entries| {
            entries.flatten().any(|e| {
                let p = e.path();
                p.extension().and_then(|x| x.to_str()) == Some("conf")
                    && fs::read_to_string(&p)
                        .map(|s| s.contains("resume"))
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    let lcc_dracut_conf_present = fs::read_to_string("/etc/dracut.conf.d/99-xmg-hibernate.conf")
        .map(|s| s.trim() == "force_add_dracutmodules+=\" resume \"")
        .unwrap_or(false);
    let initrd_path = format!(
        "/boot/initrd.img-{}",
        read_trim("/proc/sys/kernel/osrelease").unwrap_or_default()
    );
    let initrd_present = Path::new(&initrd_path).is_file();
    let initrd_meta = fs::metadata(&initrd_path).ok();
    let initrd_size_bytes = initrd_meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let initrd_mtime_secs = initrd_meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let boot_time_secs = fs::read_to_string("/proc/stat")
        .ok()
        .map(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("btime "))
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let restart_required =
        initrd_present && boot_time_secs > 0 && initrd_mtime_secs > boot_time_secs + 1;
    let efi_hibernate_location_present = fs::read_dir("/sys/firmware/efi/efivars")
        .ok()
        .map(|entries| {
            entries.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("HibernateLocation-")
            })
        })
        .unwrap_or(false);
    let resume_cmdline = read_trim("/proc/cmdline")
        .map(|s| s.split_whitespace().any(|t| t.starts_with("resume=")))
        .unwrap_or(false);
    let mut issues: Vec<String> = Vec::new();
    if !kernel_supported {
        issues.push("kernel_hibernation_unsupported".into());
    }
    let dedicated_swap = swap_path.as_deref() == Some("/swap.hibernate");
    if swap_path.is_none() {
        issues.push("no_swap_selected".into());
    } else if !dedicated_swap && swap_size_bytes < recommended_raw {
        issues.push("swap_below_recommended_minimum".into());
    }
    if !fstab_entry {
        issues.push("fstab_swap_entry_missing".into());
    }
    if !dracut_resume_config {
        issues.push("dracut_resume_config_missing".into());
    }
    if !initrd_present {
        issues.push("initrd_missing".into());
    }
    // Unprivileged cannot read initrd contents to verify the resume generator; be honest.
    issues.push("initrd_contents_require_privileged_helper".into());
    let status_code = if !kernel_supported {
        "system_blocked".to_string()
    } else if swap_path.is_none()
        || (!dedicated_swap && swap_size_bytes.saturating_add(64 * 1024 * 1024) < recommended_raw)
    {
        "insufficient_swap".to_string()
    } else if !fstab_entry || !dracut_resume_config || !initrd_present {
        "missing_resume_configuration".to_string()
    } else {
        "unknown_or_unsupported".to_string()
    };
    let setup_possible =
        status_code == "insufficient_swap" || status_code == "missing_resume_configuration";
    HibernateInfo {
        status_code,
        available: false,
        issues,
        kernel_supported,
        mem_total_kib,
        active_anon_kib,
        image_size_bytes,
        swap_path,
        swap_size_bytes,
        swap_priority,
        swap_available_kib,
        system_swap_size_bytes,
        recommended_swap_bytes: recommended,
        minimum_swap_bytes,
        maximum_swap_bytes,
        disk_free_bytes,
        fstab_entry,
        dracut_resume_config,
        initrd_present,
        initrd_path,
        efi_hibernate_location_present,
        pending_image_state: efi_hibernate_location_present || resume_cmdline,
        setup_possible,
        privileged_verified: false,
        setup_target_path: None,
        setup_required_bytes: None,
        setup_safe: false,
        setup_blockers: Vec::new(),
        target_encrypted: false,
        managed: false,
        restart_required,
        verification_stale: false,
        initrd_mtime_secs,
        initrd_size_bytes,
        boot_time_secs,
        logind_can_hibernate: None,
        lcc_dracut_conf_present,
        lcc_fstab_line_present,
    }
}

fn detect_rgb_usb() -> (bool, String, String, String) {
    let mut present = false;
    let mut vid = String::new();
    let mut pid = String::new();
    let mut usage = String::new();
    if let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") {
        for e in entries.flatten() {
            let dir = e.path();
            let v = read_trim(&format!("{}/idVendor", dir.display()))
                .unwrap_or_default()
                .to_lowercase();
            let p = read_trim(&format!("{}/idProduct", dir.display()))
                .unwrap_or_default()
                .to_lowercase();
            if v == "048d" && p == "600b" {
                present = true;
                vid = v;
                pid = p;
                // Search interface children for usage 0xff03 (vendor HID).
                if let Ok(children) = fs::read_dir(&dir) {
                    for c in children.flatten() {
                        let usage_file = c.path().join("report_descriptor");
                        if usage_file.is_file() {
                            usage = "vendor_hid_candidate".into();
                        }
                    }
                }
                if usage.is_empty() {
                    usage = "usb_device_present_interface_not_bound".into();
                }
                break;
            }
        }
    }
    (present, vid, pid, usage)
}

fn check_service(name: &str) -> bool {
    let mut cmd = Command::new("systemctl");
    cmd.args(["is-active", name]);
    matches!(run_cmd_timeout(&mut cmd, Duration::from_millis(700)), Some((0, out, _)) if out.trim() == "active")
}

impl Default for ProductiveState {
    fn default() -> Self {
        Self::new()
    }
}

impl ProductiveState {
    pub fn refresh_compatibility(&mut self) {
        self.compat = crate::compat::assess(&self.dmi);
        self.supported = self.compat.application_available();
        self.snapshot.supported = self.supported;
        if let Some(rgb) = &self.compat.rgb_controller {
            self.rgb.interface_usage = if rgb.protocol_match {
                "vendor_hid_protocol_match".into()
            } else {
                "vendor_hid_protocol_mismatch".into()
            };
        }
    }

    pub fn new() -> Self {
        let helper_path = helper_path();
        let helper_present = helper_path.is_file();
        let dmi = collect_dmi();
        let compat = crate::compat::assess(&dmi);
        let supported = compat.application_available();
        let mut s = Self {
            helper_path,
            helper_present,
            telemetry: TelemetrySample::unavailable(),
            snapshot: HardwareSnapshot {
                available: false,
                supported,
                fault: false,
                thermal_stabilization: false,
                fan_mode: FanMode::Automatic,
                fan_profile: None,
                cpu_curve: [20, 30, 45, 65, 85, 100],
                gpu_curve: [20, 28, 42, 60, 80, 96],
                battery_profile: BatteryProfile::HighCapacity,
                battery_profile_known: false,
                turbo_enabled: false,
                turbo_known: false,
                fan_known: false,
                hibernate_available: false,
                rgb_summary: None,
                diverged: false,
            },
            dmi,
            compat,
            supported,
            available: false,
            os_name: read_os_name(),
            kernel: read_trim("/proc/sys/kernel/osrelease").unwrap_or_else(|| "Unknown".into()),
            cpu_model: read_cpu_model(),
            fan_status: None,
            known_profiles: load_known_profiles(),
            turbo: TurboInfo::default(),
            hibernate: HibernateInfo::default(),
            rgb: RgbDeviceInfo::default(),
            fan_service_active: false,
            fan_module_loaded: false,
            battery_module_loaded: false,
            battery_product: None,
            rgb_status_verified: false,
            privileged_status: None,
            boot_restore: None,
            thermal_safety: None,
            privileged_error: None,
            ubuntu_power_mode: None,
            ubuntu_power_mode_error: None,
            last_refresh_error: None,
            hibernate_verification_cache: None,
            cpu_prev: None,
            power_prev: None,
            gpu_prev: None,
            last_refresh: None,
        };
        s.refresh();
        // Take a short second sample so CPU usage and package power are real
        // on the first painted frame instead of "unavailable" for one tick.
        std::thread::sleep(Duration::from_millis(260));
        if let Some(c) = s.productive_initial_sample() {
            let _ = c;
        }
        s
    }
    fn productive_initial_sample(&mut self) -> Option<()> {
        let (usage, prev) = read_cpu_usage(self.cpu_prev);
        self.cpu_prev = prev;
        if let Some(u) = usage {
            self.telemetry.cpu_usage_pct = u;
            self.telemetry.availability.cpu_usage = true;
        }
        let (power, pprev) = read_cpu_power_w(self.power_prev);
        self.power_prev = pprev;
        if let Some(w) = power {
            self.telemetry.cpu_power_w = w;
            self.telemetry.availability.cpu_power = true;
        }
        Some(())
    }

    /// Refresh all real unprivileged read-only telemetry and status. No writes.
    pub fn refresh(&mut self) {
        self.telemetry = TelemetrySample::unavailable();
        let mut a = TelemetryAvailability {
            cpu_temp: false,
            gpu_temp: false,
            cpu_usage: false,
            gpu_usage: false,
            fans: false,
            fan_pwm: false,
            fan1: false,
            fan2: false,
            fan1_pwm: false,
            fan2_pwm: false,
            battery: false,
            battery_current: false,
            battery_voltage: false,
            battery_power: false,
            ac: false,
            cpu_freq: false,
            cpu_power: false,
        };
        // CPU
        let (usage, prev) = read_cpu_usage(self.cpu_prev);
        self.cpu_prev = prev;
        if let Some(u) = usage {
            self.telemetry.cpu_usage_pct = u;
            a.cpu_usage = true;
        } else {
            a.cpu_usage = false;
        }
        if let Some(f) = read_cpu_freq_mhz() {
            self.telemetry.cpu_freq_mhz = f;
            a.cpu_freq = true;
        } else {
            a.cpu_freq = false;
        }
        if let Some(t) = read_cpu_temp() {
            self.telemetry.cpu_temp_c = t;
            a.cpu_temp = true;
        } else {
            a.cpu_temp = false;
        }
        let (power, pprev) = read_cpu_power_w(self.power_prev);
        self.power_prev = pprev;
        if let Some(w) = power {
            self.telemetry.cpu_power_w = w;
            a.cpu_power = true;
        } else {
            a.cpu_power = false;
        }
        // GPU (read-only vendor query; cached 2 s)
        let (gt, gu, gprev) = query_gpu(self.gpu_prev);
        self.gpu_prev = gprev;
        if let Some(v) = gt {
            self.telemetry.gpu_temp_c = v;
            a.gpu_temp = true;
        } else {
            a.gpu_temp = false;
        }
        if let Some(v) = gu {
            self.telemetry.gpu_usage_pct = v;
            a.gpu_usage = true;
        } else {
            a.gpu_usage = false;
        }
        // Battery / AC
        read_battery(&mut self.telemetry);
        a.battery = self.telemetry.availability.battery;
        a.battery_current = self.telemetry.availability.battery_current;
        a.battery_voltage = self.telemetry.availability.battery_voltage;
        a.battery_power = self.telemetry.availability.battery_power;
        a.ac = self.telemetry.availability.ac;
        // Fan kernel status (world-readable) and real fan telemetry
        if let Ok(text) = fs::read_to_string(FAN_SYSFS_STATUS) {
            let fs = FanKernelStatus::parse(&text);
            if let Some(rpm) = fs.rpm_primary {
                self.telemetry.fan1_rpm = rpm;
                a.fan1 = true;
            }
            if let Some(rpm) = fs.rpm_secondary {
                self.telemetry.fan2_rpm = rpm;
                a.fan2 = true;
            }
            a.fans = a.fan1 || a.fan2;
            if let Some(p) = fs.pwm_primary {
                self.telemetry.fan1_pwm_pct = (p as u16 / 2).min(100) as u8;
                a.fan1_pwm = true;
            }
            if let Some(p) = fs.pwm_secondary {
                self.telemetry.fan2_pwm_pct = (p as u16 / 2).min(100) as u8;
                a.fan2_pwm = true;
            }
            a.fan_pwm = a.fan1_pwm || a.fan2_pwm;
            let snap = &mut self.snapshot;
            snap.fan_known = true;
            if fs.controlled() {
                snap.fan_mode = self
                    .known_profiles
                    .iter()
                    .find(|p| p.id == fs.active_profile)
                    .map(|p| p.fan_mode())
                    .unwrap_or(FanMode::NativeCurve);
                snap.fan_profile = if fs.active_profile.is_empty() {
                    None
                } else {
                    Some(fs.active_profile.clone())
                };
            } else {
                snap.fan_mode = FanMode::Automatic;
                snap.fan_profile = None;
            }
            snap.fault = fs.fault;
            snap.diverged = false;
            self.fan_status = Some(fs);
        } else {
            self.fan_status = None;
            self.snapshot.fan_known = false;
        }
        // Battery kernel status is read-only telemetry (0444); it lets the
        // unprivileged GUI and tray show the current charging mode without
        // invoking the privileged helper or opening a second control path.
        if let Ok(text) = fs::read_to_string(BATTERY_SYSFS_STATUS) {
            if let Some(profile) = battery_profile_from_status(&text) {
                self.snapshot.battery_profile = profile;
                self.snapshot.battery_profile_known = true;
            } else {
                self.snapshot.battery_profile_known = false;
            }
        } else if self.privileged_status.is_none() {
            self.snapshot.battery_profile_known = false;
        }
        // Turbo read-only
        let no_turbo = read_trim("/sys/devices/system/cpu/intel_pstate/no_turbo");
        let pstate = read_trim("/sys/devices/system/cpu/intel_pstate/status").unwrap_or_default();
        let supported_turbo = self.supported
            && pstate == "active"
            && matches!(no_turbo.as_deref(), Some("0") | Some("1"));
        self.turbo = TurboInfo {
            known: supported_turbo,
            enabled: no_turbo.as_deref() == Some("0"),
            no_turbo_raw: no_turbo.clone().unwrap_or_default(),
            pstate_status: pstate.clone(),
            supported: supported_turbo,
            reason: if supported_turbo {
                None
            } else {
                Some("intel_pstate/no_turbo not readable or intel_pstate not active".into())
            },
        };
        self.snapshot.turbo_known = supported_turbo;
        if supported_turbo {
            self.snapshot.turbo_enabled = self.turbo.enabled;
        }
        // Hibernate real read-only probe. Unprivileged initrd inspection is
        // intentionally unavailable, so re-apply the last privileged helper
        // capability (or a still-matching persisted verification) instead of
        // overwriting verified availability with false. The unprivileged probe
        // always refreshes swap activation/size, markers and initrd metadata.
        self.hibernate = read_hibernate_info();
        let actual_swap_path = self.hibernate.swap_path.clone();
        let actual_swap_size = self.hibernate.swap_size_bytes;
        if let Some(v) = self.privileged_status.clone() {
            self.merge_hibernate_status_value(&v);
        }
        self.reconcile_hibernate_snapshot(actual_swap_path, actual_swap_size);
        self.snapshot.hibernate_available = self.hibernate.available;
        // Service / module availability
        self.fan_service_active = check_service("xmg-fan-lifecycle.service");
        self.fan_module_loaded = Path::new("/sys/module/xmg_fan_lifecycle").exists();
        self.battery_module_loaded = Path::new("/sys/module/xmg_battery_lifecycle").exists();
        // RGB USB capability (no HID access attempted)
        let (present, vid, pid, usage) = detect_rgb_usb();
        let helper_present = self.helper_path.is_file();
        let direct_bundle = rgb_bundle_deployed();
        let bundle = if self.privileged_status.is_some() {
            self.rgb.bundle_deployed || direct_bundle
        } else {
            direct_bundle
        };
        self.rgb = RgbDeviceInfo {
            usb_present: present,
            vendor_id: vid,
            product_id: pid,
            interface_usage: usage,
            helper_present,
            bundle_deployed: bundle,
            owner_marker_present: self.rgb.owner_marker_present,
            capture_permission_required: true,
            summary: if present {
                "ITE 048d:600b present · privileged RGB helper required for HID I/O".into()
            } else {
                "RGB device not detected".into()
            },
            apply_result: self.rgb.apply_result.clone(),
            verification_level: "capability_only_no_readback".into(),
        };
        // Compatibility is assessed passively at startup and explicit recheck;
        // unknown platforms remain usable for independent/standard features.
        self.supported = self.compat.application_available();
        self.snapshot.supported = self.supported;
        self.snapshot.available = !self.os_name.is_empty() && !self.kernel.is_empty();
        self.helper_present = helper_present;
        self.telemetry.availability = a;
        // Actual Ubuntu PPD mode (read-only, bounded refresh) for display;
        // never drives writes or competes with external GNOME changes.
        self.refresh_ubuntu_power_mode();
        self.last_refresh = Some(Instant::now());
    }

    /// Read-only PPD observation. Query at most every few seconds through the
    /// existing refresh thread; failures display as Unknown, never invented.
    pub fn refresh_ubuntu_power_mode(&mut self) {
        let due = self
            .last_refresh
            .map(|t| t.elapsed() >= Duration::from_secs(4))
            .unwrap_or(true);
        if !due {
            return;
        }
        match crate::power_profiles::query_active_profile() {
            Ok(mode) => {
                self.ubuntu_power_mode = Some(mode);
                self.ubuntu_power_mode_error = None;
            }
            Err(e) => {
                self.ubuntu_power_mode = None;
                self.ubuntu_power_mode_error = Some(e.key().into());
            }
        }
    }

    /// Validate a privileged/helper status snapshot against the freshly read
    /// unprivileged system facts. A mismatch invalidates the verified state
    /// instead of continuing to claim availability after a system change.
    fn reconcile_hibernate_snapshot(
        &mut self,
        actual_swap_path: Option<String>,
        actual_swap_size: u64,
    ) {
        let mut invalidated_privileged = false;
        if self.privileged_status.is_some() {
            let swap_matches = actual_swap_path.is_some()
                && actual_swap_path == self.hibernate.swap_path
                && actual_swap_size == self.hibernate.swap_size_bytes;
            let managed_markers_missing = self.hibernate.managed
                && self.hibernate.swap_path.as_deref() == Some("/swap.hibernate")
                && !self.hibernate.configured_present();
            if self.hibernate.available && (!swap_matches || managed_markers_missing) {
                invalidated_privileged = true;
            }
        }
        if invalidated_privileged {
            self.privileged_status = None;
            self.hibernate.available = false;
            self.hibernate.privileged_verified = false;
            self.hibernate.managed = false;
            self.hibernate.verification_stale = true;
            self.hibernate.setup_safe = false;
            self.hibernate.setup_possible = false;
            self.hibernate.setup_blockers.clear();
            self.hibernate.swap_path = actual_swap_path;
            self.hibernate.swap_size_bytes = actual_swap_size;
        } else if self.privileged_status.is_none() {
            self.apply_cached_hibernate_verification();
        }
    }
    /// Load the persisted privileged verification cache (from app config) and
    /// revalidate it against current unprivileged system facts.
    pub fn set_hibernate_verification_cache(&mut self, cache: Option<HibernateVerification>) {
        self.hibernate_verification_cache = cache;
        if self.privileged_status.is_none() {
            self.apply_cached_hibernate_verification();
            self.snapshot.hibernate_available = self.hibernate.available;
        }
    }
    /// Matching snapshot of a live privileged verification that is safe to
    /// persist so a later app start does not require recurring admin auth.
    pub fn hibernate_verification_snapshot(&self) -> Option<HibernateVerification> {
        if !self.hibernate.privileged_verified || !self.hibernate.available {
            return None;
        }
        let swap_path = self.hibernate.swap_path.clone()?;
        if swap_path.is_empty() || self.hibernate.swap_size_bytes == 0 {
            return None;
        }
        Some(HibernateVerification {
            kernel_release: self.kernel.clone(),
            initrd_path: self.hibernate.initrd_path.clone(),
            initrd_mtime_secs: self.hibernate.initrd_mtime_secs,
            initrd_size_bytes: self.hibernate.initrd_size_bytes,
            swap_path,
            swap_size_bytes: self.hibernate.swap_size_bytes,
            managed: self.hibernate.managed,
            status_code: self.hibernate.status_code.clone(),
            available: true,
        })
    }
    fn hibernate_cache_matches(&self, cache: &HibernateVerification) -> bool {
        if !cache.available
            || cache.kernel_release != self.kernel
            || cache.initrd_path != self.hibernate.initrd_path
            || cache.initrd_mtime_secs != self.hibernate.initrd_mtime_secs
            || cache.initrd_size_bytes != self.hibernate.initrd_size_bytes
            || cache.swap_path.is_empty()
            || self.hibernate.swap_path.as_deref() != Some(cache.swap_path.as_str())
            || cache.swap_size_bytes != self.hibernate.swap_size_bytes
        {
            return false;
        }
        if cache.managed {
            self.hibernate.configured_present()
        } else {
            self.hibernate.configuration_markers_present()
        }
    }
    fn apply_cached_hibernate_verification(&mut self) {
        self.hibernate.privileged_verified = false;
        self.hibernate.available = false;
        self.hibernate.managed = false;
        self.hibernate.verification_stale = false;
        // Do not clear unprivileged setup_possible here: it is recomputed by
        // read_hibernate_info() and is needed to keep Set up Hibernate
        // reachable when no privileged verification cache exists.
        let Some(cache) = self.hibernate_verification_cache.clone() else {
            return;
        };
        if self.hibernate_cache_matches(&cache) {
            self.hibernate.privileged_verified = true;
            self.hibernate.available = cache.available;
            self.hibernate.status_code = cache.status_code.clone();
            self.hibernate.managed = cache.managed;
        } else if self.hibernate.configuration_markers_present() {
            self.hibernate.verification_stale = true;
        }
    }
    /// Merge normalized privileged helper status (read-only status query).
    /// Real helper responses are wrapped as {"ok":true,"command":...,"result":{...}};
    /// unwrap the result object centrally so status polling/actions apply it.
    pub fn apply_helper_status(&mut self, v: &Value) {
        let normalized = v
            .get("result")
            .filter(|r| r.is_object())
            .cloned()
            .unwrap_or_else(|| v.clone());
        self.privileged_status = Some(normalized.clone());
        self.privileged_error = None;
        if normalized.get("rgb").is_some() {
            self.rgb_status_verified = true;
        }
        if let Some(br) = normalized
            .get("fan_status")
            .and_then(|f| f.get("boot_restore"))
            .or_else(|| normalized.get("boot_restore"))
        {
            self.boot_restore = Some(br.clone());
        }
        if let Some(ts) = normalized
            .get("fan_status")
            .and_then(|f| f.get("thermal_safety"))
            .or_else(|| normalized.get("thermal_safety"))
        {
            self.thermal_safety = Some(ts.clone());
        }
        // Refresh the cheap unprivileged hibernate facts (fstab/dracut/initrd/
        // active swap) before merging the helper result so stale markers from
        // before setup/removal cannot hide the next action in the UI.
        self.hibernate = read_hibernate_info();
        self.privileged_status_received(&normalized);
        // Keep the in-memory cache field synchronized with the fresh privileged
        // result so an already in-flight unprivileged refresh clone cannot
        // permanently discard it.
        self.hibernate_verification_cache = self.hibernate_verification_snapshot();
    }
    /// Localized inline status key for an actually confirmed thermal safety
    /// state reported by the privileged fan service. Never inferred.
    pub fn thermal_safety_notice_key(&self) -> Option<&'static str> {
        let ts = self.thermal_safety.as_ref()?;
        if ts.get("active").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        match ts.get("state").and_then(|v| v.as_str()) {
            Some("profile_temporarily_suspended") => Some("thermal_safety_temporary"),
            Some("firmware_automatic_fallback") => Some("thermal_safety_fallback"),
            _ => None,
        }
    }

    /// Apply the privileged helper's hibernate capability/setup-plan to the
    /// current HibernateInfo. Shared by helper-status receipt and unprivileged
    /// refresh so verified availability survives background polling.
    fn merge_hibernate_status_value(&mut self, v: &Value) {
        let Some(hib) = v.get("hibernate") else {
            return;
        };
        let Some(h) = hib.get("capability") else {
            return;
        };
        let Some(code) = h.get("status_code").and_then(|c| c.as_str()) else {
            return;
        };
        self.hibernate.privileged_verified = true;
        self.hibernate.verification_stale = false;
        self.hibernate.status_code = code.to_string();
        self.hibernate.available = h
            .get("available")
            .and_then(|x| x.as_bool())
            .unwrap_or(code == "available");
        self.hibernate.managed = hib
            .get("managed")
            .and_then(|m| m.get("managed"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        self.hibernate.restart_required = h
            .get("restart_required")
            .and_then(|x| x.as_bool())
            .or_else(|| {
                hib.get("probe")
                    .and_then(|p| p.get("initramfs"))
                    .and_then(|i| i.get("generated_after_boot"))
                    .and_then(|x| x.as_bool())
            })
            .unwrap_or(self.hibernate.restart_required);
        self.hibernate.logind_can_hibernate = hib
            .get("probe")
            .and_then(|p| p.get("logind_can_hibernate"))
            .and_then(|x| x.as_str())
            .map(String::from);
        // The helper probe verifies the freshly regenerated initramfs after
        // setup; keep the local metadata used by the verification cache in
        // sync with that privileged snapshot until the next refresh.
        if let Some(initramfs) = hib.get("probe").and_then(|p| p.get("initramfs")) {
            if let Some(path) = initramfs.get("path").and_then(|x| x.as_str()) {
                self.hibernate.initrd_path = path.to_string();
            }
            if let Some(mtime) = initramfs.get("mtime_epoch").and_then(|x| x.as_f64()) {
                self.hibernate.initrd_mtime_secs = mtime as u64;
            }
            if let Some(size) = initramfs.get("size_bytes").and_then(|x| x.as_u64()) {
                self.hibernate.initrd_size_bytes = size;
            }
            if let Some(boot) = initramfs.get("boot_time_epoch").and_then(|x| x.as_f64()) {
                self.hibernate.boot_time_secs = boot as u64;
            }
        }
        self.hibernate.issues = h
            .get("issues")
            .and_then(|i| i.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .or_else(|| {
                h.get("details").and_then(|i| i.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
            })
            .unwrap_or_default();
        self.hibernate.setup_safe = false;
        self.hibernate.setup_possible = false;
        self.hibernate.setup_blockers.clear();
        self.hibernate.setup_target_path = None;
        self.hibernate.setup_required_bytes = None;
        if let Some(plan) = hib.get("setup_plan").and_then(|p| p.as_object()) {
            if let Some(t) = plan.get("target_path").and_then(|x| x.as_str()) {
                self.hibernate.setup_target_path = Some(t.to_string());
            }
            if let Some(bytes) = plan.get("required_space_bytes").and_then(|x| x.as_u64()) {
                self.hibernate.setup_required_bytes = Some(bytes);
                self.hibernate.recommended_swap_bytes = bytes;
            }
            self.hibernate.setup_safe = plan
                .get("safe_to_apply")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            self.hibernate.setup_blockers = plan
                .get("blockers")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            self.hibernate.setup_possible = self.hibernate.setup_safe;
        }
        if let Some(bytes) = h
            .get("recommended_hibernate_swap_size_bytes")
            .and_then(|x| x.as_u64())
            .or_else(|| {
                hib.get("setup_plan")
                    .and_then(|p| p.get("required_space_bytes"))
                    .and_then(|x| x.as_u64())
            })
        {
            self.hibernate.recommended_swap_bytes = bytes;
        }
        if let Some(bytes) = h.get("minimum_swap_size_bytes").and_then(|x| x.as_u64()) {
            self.hibernate.minimum_swap_bytes = bytes;
        }
        if let Some(bytes) = h.get("maximum_swap_size_bytes").and_then(|x| x.as_u64()) {
            self.hibernate.maximum_swap_bytes = bytes;
        }
        if let Some(bytes) = h.get("existing_system_swap_bytes").and_then(|x| x.as_u64()) {
            self.hibernate.system_swap_size_bytes = bytes;
        }
        self.hibernate.target_encrypted = hib
            .get("setup_plan")
            .and_then(|p| p.get("encrypted_root_detected"))
            .and_then(|v| v.as_bool())
            .or_else(|| {
                hib.get("probe")
                    .and_then(|p| p.get("disk"))
                    .and_then(|d| d.get("encrypted_root_detected"))
                    .and_then(|v| v.as_bool())
            })
            .unwrap_or(false);
        if let Some(swap) = h.get("swap_selected") {
            if let Some(p) = swap.get("path").and_then(|x| x.as_str()) {
                self.hibernate.swap_path = Some(p.to_string());
            }
            if let Some(sz) = swap.get("size_bytes").and_then(|x| x.as_u64()) {
                self.hibernate.swap_size_bytes = sz;
            }
        }
        self.snapshot.hibernate_available = self.hibernate.available;
        self.snapshot.supported = self.supported;
    }
    fn privileged_status_received(&mut self, v: &Value) {
        if let Some(bat) = v.get("battery_status").and_then(|b| b.get("battery")) {
            self.merge_battery_status(bat);
        }
        if v.get("hibernate").is_some() {
            self.merge_hibernate_status_value(v);
        }
        if let Some(fan) = v.get("fan_status") {
            if let Some(fs) = fan
                .get("kernel")
                .and_then(FanKernelStatus::from_kernel_json)
            {
                self.snapshot.fan_known = true;
                self.snapshot.fault = fs.fault;
                self.fan_status = Some(fs);
            }
            if let Some(hw) = fan.get("hardware_observation") {
                if let Some(kernel_state) = hw.get("kernel_state").and_then(|s| s.as_str()) {
                    self.snapshot.fan_known = true;
                    if kernel_state == "controlled_active" {
                        let prof = hw
                            .get("active_profile")
                            .and_then(|x| x.as_str())
                            .filter(|x| !x.is_empty());
                        self.snapshot.fan_mode = if let Some(id) = prof {
                            self.known_profiles
                                .iter()
                                .find(|p| p.id == id)
                                .map(|p| p.fan_mode())
                                .unwrap_or(FanMode::NativeCurve)
                        } else {
                            FanMode::NativeCurve
                        };
                        self.snapshot.fan_profile = prof.map(String::from);
                    } else {
                        self.snapshot.fan_mode = FanMode::Automatic;
                        self.snapshot.fan_profile = None;
                    }
                    self.snapshot.fault = fan
                        .get("fault")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(self.snapshot.fault);
                }
            }
        }
        if let Some(t) = v.get("turbo") {
            let nested = t
                .get("observed")
                .and_then(|o| o.get("observed"))
                .unwrap_or_else(|| t.get("observed").unwrap_or(t));
            if let Some(en) = nested.get("turbo_enabled").and_then(|x| x.as_bool()) {
                self.snapshot.turbo_known = true;
                self.snapshot.turbo_enabled = en;
                self.turbo.known = true;
                self.turbo.enabled = en;
            }
            if let Some(sup) = t
                .get("capabilities")
                .and_then(|c| c.get("supported"))
                .and_then(|x| x.as_bool())
            {
                self.turbo.supported = sup;
                if sup {
                    self.snapshot.turbo_known = true;
                    self.turbo.known = true;
                }
            }
        }
        if let Some(rgb) = v.get("rgb") {
            if let Some(sum) = rgb.get("summary").and_then(|s| s.as_str()) {
                self.rgb.summary = sum.to_string();
            }
            if let Some(deployed) = rgb.get("bundle_deployed").and_then(|b| b.as_bool()) {
                self.rgb.bundle_deployed = deployed;
            }
            if let Some(marker) = rgb
                .get("owner_authorization_marker")
                .and_then(|b| b.as_bool())
            {
                self.rgb.owner_marker_present = marker;
                if marker {
                    self.rgb.summary =
                        format!("{} · owner RGB session marker present", self.rgb.summary);
                }
            }
        }
    }
    fn parse_battery_profile(s: &str) -> Option<BatteryProfile> {
        match s {
            "high_capacity" | "high" => Some(BatteryProfile::HighCapacity),
            "balanced" => Some(BatteryProfile::Balanced),
            "eco" => Some(BatteryProfile::Eco),
            _ => None,
        }
    }
    pub fn merge_battery_status(&mut self, bat: &Value) {
        self.battery_product = Some(bat.clone());
        if let Some(hw) = bat.get("hardware") {
            if let Some(p) = hw
                .get("actual_profile")
                .and_then(|x| x.as_str())
                .and_then(Self::parse_battery_profile)
            {
                self.snapshot.battery_profile = p;
                self.snapshot.battery_profile_known = true;
            }
            if let Some(fault) = bat.get("fault").and_then(|x| x.as_bool()) {
                if fault {
                    self.snapshot.fault = true;
                }
            }
        }
        if self.snapshot.battery_profile_known {
            if let Some(ss) = bat.get("stored_setting") {
                if let Some(sp) = ss
                    .get("stored_profile")
                    .and_then(|x| x.as_str())
                    .and_then(Self::parse_battery_profile)
                {
                    // stored_setting is exposed for UI via battery_product; hardware profile remains snapshot.
                    let _ = sp;
                }
            }
        }
    }
    pub fn saved_battery_setting(&self) -> Option<(BatteryProfile, bool, bool, bool)> {
        let ss = self.battery_product.as_ref()?.get("stored_setting")?;
        Some((
            Self::parse_battery_profile(ss.get("stored_profile")?.as_str()?)?,
            ss.get("persist_after_boot")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            ss.get("reapply_after_resume")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            ss.get("matches_verified_hardware")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
        ))
    }
    pub fn fan_has_fault(&self) -> bool {
        self.snapshot.fault
    }
}

pub fn helper_command_for_request(
    req: &HardwareRequest,
    rgb_hw_ids: Option<&[(String, u8)]>,
) -> Option<(&'static str, Value)> {
    match req {
        HardwareRequest::SetFanMode(m) if *m == FanMode::Automatic => {
            Some(("fan-restore", json!({})))
        }
        HardwareRequest::RestoreFanAutomatic => Some(("fan-restore", json!({}))),
        HardwareRequest::ApplyFan { profile_name, .. } => profile_name
            .as_ref()
            .filter(|n| !n.is_empty())
            .map(|id| ("fan-apply", json!({"profile": id}))),
        HardwareRequest::SetFanMode(_) => None,
        HardwareRequest::SetFanBoost(enabled) => {
            Some(("fan-boost-set", json!({"enabled": enabled})))
        }
        HardwareRequest::SetFanResumeReapply(enabled) => {
            Some(("fan-resume-reapply", json!({"enabled": enabled})))
        }
        HardwareRequest::SetFanBootRestore(enabled) => {
            Some(("fan-boot-restore", json!({"enabled": enabled})))
        }
        HardwareRequest::SetBatteryProfile(p) => Some((
            "battery-set-profile",
            json!({"profile": p.name().to_lowercase().replace(' ', "_")}),
        )),
        HardwareRequest::SetBatteryPersistence {
            persist_after_boot,
            reapply_after_resume,
        } => Some((
            "battery-persistence",
            json!({"persist_after_boot": persist_after_boot, "reapply_after_resume": reapply_after_resume}),
        )),
        HardwareRequest::SetTurbo(enabled) => Some(("turbo-set", json!({"enabled": enabled}))),
        HardwareRequest::ApplyRgb {
            profile, effect, ..
        } => {
            let _ = rgb_hw_ids;
            Some((
                "rgb-apply",
                json!({"profile": profile, "effect": effect.name()}),
            ))
        }
        HardwareRequest::RgbTestSlot { .. } => None,
        HardwareRequest::RgbCompatTest => Some((
            "rgb-compat-test",
            json!({"explicit_experimental_consent": true}),
        )),
        HardwareRequest::ExperimentalTestConfirm { visual_ok } => Some((
            "experimental-test-confirm",
            json!({"visual_ok": visual_ok}),
        )),
        HardwareRequest::ExperimentalRevoke => Some((
            "experimental-revoke",
            json!({"feature": "keyboard_rgb"}),
        )),
        HardwareRequest::HibernateSetup => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn swap_recommendation_scales_with_ram_and_image_size() {
        let gib = 1024u64 * 1024 * 1024;
        for (ram_gib, expected_gib) in [
            (8u64, 4u64),
            (16, 7),
            (32, 13),
            (64, 26),
            (96, 39),
            (128, 52),
        ] {
            let mem_kib = ram_gib * 1024 * 1024;
            assert_eq!(
                recommended_swap_bytes(mem_kib, 0),
                expected_gib * gib,
                "RAM {ram_gib} GiB"
            );
        }
        assert_eq!(recommended_swap_bytes(16 * 1024 * 1024, 49 * gib), 49 * gib);
        assert_eq!(
            recommended_swap_bytes(16 * 1024 * 1024, 49 * gib + 1),
            50 * gib
        );
        assert_eq!(recommended_swap_bytes(0, 0), HIBERNATE_FALLBACK_SWAP_BYTES);
    }
    #[test]
    fn dynamic_swap_limits_cap_at_physical_ram_and_disk_reserve() {
        let gib = HIBERNATE_GIB;
        // 96 GiB RAM caps the maximum at 96 GiB even on a 2 TiB free disk.
        assert_eq!(
            setup_size_limits(96 * gib, 2048 * gib, 39 * gib),
            (gib, 96 * gib, 39 * gib, 39 * gib)
        );
        // 91.8 GiB usable RAM -> ceil to 92 GiB; never 2000+ GiB disk size.
        let usable_918 = (918 * gib) / 10;
        assert_eq!(
            setup_size_limits(usable_918, 2304 * gib, 37 * gib),
            (gib, 92 * gib, 37 * gib, 37 * gib)
        );
        // Less free disk than RAM -> lower disk limit wins (free - 16 GiB reserve).
        assert_eq!(
            setup_size_limits(96 * gib, 40 * gib, 39 * gib),
            (gib, 24 * gib, 24 * gib, 39 * gib)
        );
        // Less than 1 GiB after reserve -> no valid setup size.
        assert_eq!(
            setup_size_limits(96 * gib, 16 * gib + gib / 2, 39 * gib),
            (gib, 0, 39 * gib, 39 * gib)
        );
        // Unknown RAM fails closed.
        assert_eq!(
            setup_size_limits(0, 2048 * gib, 39 * gib),
            (gib, 0, 39 * gib, 39 * gib)
        );
    }
    #[test]
    fn fan_status_parser_reads_documented_sysfs_fields() {
        let text = "state=controlled_active\nlast_code=applied\nactive_profile=fixed_80_80\nretained_profile=zero_table\nfault_requires_review=0\nsession_active=1\nlease_armed=1\nmodule_ref_held=1\ntotal_writes=7\npwm_primary=128\nrpm_primary=2450\necrw_garbage=1\nboost_telemetry_status=ok\nboost_active=1\nboost_consistent=1\nboost_control_raw=0x50\nboost_status_raw=0x04\nboost_trigger_raw=0x00\n";
        let fs = FanKernelStatus::parse(text);
        assert_eq!(fs.state, "controlled_active");
        assert!(fs.controlled());
        assert!(!fs.automatic());
        assert_eq!(fs.active_profile, "fixed_80_80");
        assert_eq!(fs.pwm_primary, Some(128));
        assert_eq!(fs.rpm_primary, Some(2450));
        assert!(fs.session_active && fs.lease_armed && fs.module_ref_held);
        assert!(!fs.fault);
        assert!(fs.boost_telemetry_ok && fs.boost_active && fs.boost_consistent);
        assert_eq!(fs.boost_control_raw, Some(0x50));
        assert_eq!(fs.boost_status_raw, Some(0x04));
        assert_eq!(fs.boost_trigger_raw, Some(0x00));
    }
    #[test]
    fn helper_command_maps_fan_boost_set_only_from_confirmed_status() {
        let (cmd, params) =
            helper_command_for_request(&HardwareRequest::SetFanBoost(true), None).unwrap();
        assert_eq!(cmd, "fan-boost-set");
        assert_eq!(params["enabled"], true);
        let (cmd, params) =
            helper_command_for_request(&HardwareRequest::SetFanBoost(false), None).unwrap();
        assert_eq!(cmd, "fan-boost-set");
        assert_eq!(params["enabled"], false);
    }
    #[test]
    fn known_profiles_registry_restricts_productive_apply() {
        let profiles = load_known_profiles();
        assert!(
            profiles
                .iter()
                .any(|p| p.id == "fixed_100_100" && p.physically_verified())
        );
        assert!(
            profiles
                .iter()
                .any(|p| p.id == "diagnostic_xmg_v3" && !p.physically_verified())
        );
        assert!(
            profiles
                .iter()
                .any(|p| p.id == "diagnostic_xmg_v4_cpu64_60"
                    && p.physical_status.contains("pending"))
        );
        assert!(profiles.iter().all(|p| p.table_len == 96));
    }
    #[test]
    fn helper_verified_status_survives_refresh_and_mismatch_invalidates() {
        let mut p = ProductiveState::new();
        p.apply_helper_status(&json!({
            "ok": true, "command": "status",
            "result": {"hibernate": {
                "capability": {"status_code": "available", "available": true, "issues": [],
                               "swap_selected": {"path": "/swap.hibernate", "size_bytes": 21474832384u64}},
                "setup_plan": null,
                "managed": {"managed": true}
            }}
        }));
        p.hibernate.swap_path = Some("/swap.hibernate".into());
        p.hibernate.swap_size_bytes = 20 * HIBERNATE_GIB;
        p.hibernate.fstab_entry = true;
        p.hibernate.dracut_resume_config = true;
        p.hibernate.initrd_present = true;
        p.reconcile_hibernate_snapshot(Some("/swap.hibernate".into()), 20 * HIBERNATE_GIB);
        assert!(p.hibernate.privileged_verified);
        assert!(p.hibernate.available);
        assert!(p.hibernate.managed);
        assert!(!p.hibernate.verification_stale);
        // Fresh unprivileged facts changed (swap size/markers) -> invalidate.
        p.reconcile_hibernate_snapshot(Some("/swap.hibernate".into()), 16 * HIBERNATE_GIB);
        assert!(!p.hibernate.available);
        assert!(!p.hibernate.privileged_verified);
        assert!(p.hibernate.verification_stale);
    }

    #[test]
    fn rgb_inactivity_command_uses_exact_allowlisted_socket_payload() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        let path = std::env::temp_dir().join(format!(
            "lcc-rgb-inactivity-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), r#"{"cmd":"rgb-inactivity-off"}"#);
            stream.write_all(b"{\"ok\":true,\"action\":\"off\"}\n").unwrap();
        });
        let res = run_rgb_inactivity_command_at(&path, "rgb-inactivity-off", Duration::from_secs(2));
        handle.join().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(res.unwrap()["ok"].as_bool().unwrap());
        assert!(
            run_rgb_inactivity_command_at(&path, "rgb-apply", Duration::from_secs(1)).is_err()
        );
    }

    #[test]
    fn rgb_music_command_uses_exact_allowlisted_socket_payload() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        let path = std::env::temp_dir().join(format!(
            "lcc-rgb-music-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            for (expected, reply) in [
                (
                    r#"{"cmd":"music-start","params":{"brightness_code":50}}"#,
                    r#"{"ok":true,"command":"music-start","result":{"confirmed":"music_effect_active_row_streaming_required"}}"#,
                ),
                (
                    r#"{"cmd":"music-row","params":{"row_index":2,"payload_hex":"00","session_id":"s"}}"#,
                    r#"{"ok":true,"command":"music-row","result":{"row_index":2}}"#,
                ),
                (
                    r#"{"cmd":"music-keepalive","params":{"session_id":"s"}}"#,
                    r#"{"ok":true,"command":"music-keepalive","result":{"brightness":50}}"#,
                ),
                (
                    r#"{"cmd":"music-stop","params":{"session_id":"s"}}"#,
                    r#"{"ok":true,"command":"music-stop","result":{"stopped":true}}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                assert_eq!(line.trim(), expected);
                stream.write_all(reply.as_bytes()).unwrap();
                stream.write_all(b"\n").unwrap();
            }
        });
        for (command, params, want) in [
            ("music-start", json!({"brightness_code": 50}), true),
            (
                "music-row",
                json!({"row_index": 2, "payload_hex": "00", "session_id": "s"}),
                true,
            ),
            ("music-keepalive", json!({"session_id": "s"}), true),
            ("music-stop", json!({"session_id": "s"}), true),
        ] {
            let res = run_rgb_music_command_at(&path, command, params, Duration::from_secs(2));
            assert!(res.is_ok(), "{command}: {res:?}");
            assert_eq!(res.unwrap()["ok"].as_bool(), Some(want));
        }
        handle.join().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(run_rgb_music_command_at(
            &path,
            "rgb-apply",
            json!({}),
            Duration::from_secs(1)
        )
        .is_err());
    }
}
