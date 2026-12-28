// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

#![allow(
    clippy::collapsible_if,
    clippy::type_complexity,
    clippy::redundant_closure
)]
//! Native GPUI application shell, reusable components and page views.
//! This module never touches hardware directly; productive operations use the adapter/helper boundary.
use gpui::prelude::*;
use gpui::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::compat::{FeatureKey, FeatureState, PlatformStatus};
use crate::config;
use crate::consent::{
    ConsentController, WriteGateDecision, consent_version_valid, evaluate_write_gate,
};
use crate::i18n::{t, tf};
use crate::icons::icon;
use crate::keyboard_layout::KEYS;
use crate::lifecycle;
use crate::mock::{ApplyAck, HardwareRequest, MockBackend};
use crate::model::*;
use crate::power::{self, PowerCapabilities};
use crate::productive::{self, HelperError, ProductiveState};
use crate::rgb_inactivity::{
    IdleMonitorConfig, IdleMonitorEvent, InactivityAction, InactivityAvailability,
    InactivityHardwareOp, InactivityMonitorMode, MONITOR_RETRY_INTERVAL, RgbInactivityEngine,
    RgbInactivityTimeout, run_idle_monitor as run_rgb_idle_monitor,
};
use crate::rgb_mapping;
use crate::rgb_music;
use crate::scrollbar::{self, ScrollbarDrag};
use crate::state_view::{
    derive_fan_editor_view, derive_system_state_with_active_curve, profiles_equal,
    resolve_apply_profile_name, restored_custom_profile_name, FanModeState, FanStateView,
    HibernateState, SuspendState, SystemStateView,
};
use crate::theme;
use crate::tray;
use crate::update_center::{self, UpdateCenterState, UpdateKind};

static MUSIC_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ButtonKind {
    Primary,
    Normal,
    Quiet,
    Chip(bool),
    Danger,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub struct StatusMsg {
    pub key: &'static str,
    pub args: Vec<String>,
    pub kind: ToastKind,
    pub at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextFocus {
    NewProfile,
    RenameProfile,
    RgbHex,
    NewRgbProfile,
    FanName,
    FanSaveName,
    FanRenameName,
    RgbSaveName,
    RgbRenameName,
    LayoutName,
    LayoutLabel,
    LayoutHwId,
    HibernateSize,
}

#[derive(Clone, Debug)]
pub enum PendingOp {
    Hardware(HardwareRequest),
    ApplyProfile(usize),
}

/// A hardware action that can be deferred while the central consent dialog is
/// open and resumed exactly once after the user allows hardware control.
#[derive(Clone, Debug)]
enum HardwareAction {
    Pending(PendingOp),
    RgbMusicStart,
    HibernateSetup,
    HibernateRemove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HibernateOp {
    Setup,
    Remove,
}

#[derive(Clone, Copy, Debug)]
pub struct CurveDrag {
    pub point: usize,
    pub start_x: f32,
    pub start_y: f32,
    pub init_temp: u8,
    pub init_duty: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HistoryPoint {
    pub cpu_temp: f32,
    pub gpu_temp: f32,
    pub fan1: u32,
    pub fan2: u32,
    pub battery: u8,
}

#[derive(Clone, Debug)]
pub struct TelemetryHistory {
    pub cpu: [Option<f32>; 60],
    pub gpu: [Option<f32>; 60],
    pub fan1: [Option<f32>; 60],
    pub fan2: [Option<f32>; 60],
    pub battery: [Option<f32>; 60],
    pub len: usize,
    pub next: usize,
}
impl Default for TelemetryHistory {
    fn default() -> Self {
        Self {
            cpu: [None; 60],
            gpu: [None; 60],
            fan1: [None; 60],
            fan2: [None; 60],
            battery: [None; 60],
            len: 0,
            next: 0,
        }
    }
}
impl TelemetryHistory {
    /// Record only actually measured values. Missing sources remain `None`
    /// instead of storing fabricated/default values; measured zero is kept.
    pub fn push(&mut self, s: &TelemetrySample) {
        let i = self.next;
        let a = &s.availability;
        self.cpu[i] = a.cpu_temp.then_some(s.cpu_temp_c);
        self.gpu[i] = a.gpu_temp.then_some(s.gpu_temp_c);
        self.fan1[i] = a.fan1.then_some(s.fan1_rpm as f32);
        self.fan2[i] = a.fan2.then_some(s.fan2_rpm as f32);
        self.battery[i] = a.battery.then_some(s.battery_pct as f32);
        self.next = (self.next + 1) % 60;
        if self.len < 60 {
            self.len += 1;
        }
    }
    pub fn ordered(&self, series: &[Option<f32>; 60]) -> Vec<Option<f32>> {
        let start = if self.len < 60 { 0 } else { self.next };
        (0..self.len).map(|k| series[(start + k) % 60]).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct MusicRuntime {
    pub running: bool,
    pub starting: bool,
    pub finished: bool,
    pub rows_sent: u64,
    pub frames: u64,
    pub rms: f32,
    pub bands: [f32; 7],
    pub levels: [u8; 7],
    pub error: Option<String>,
    pub version: u64,
}

fn music_publish(rt: &Arc<Mutex<MusicRuntime>>, update: impl FnOnce(&mut MusicRuntime)) {
    let mut guard = rt.lock().unwrap_or_else(|e| e.into_inner());
    update(&mut guard);
    guard.version = guard.version.wrapping_add(1);
}

fn music_custom_grid(map: &BTreeMap<String, String>) -> [[[u8; 3]; 21]; 6] {
    let mut grid = [[[0u8; 3]; 21]; 6];
    for (ui_id, color) in map {
        if let Some(hw) = rgb_mapping::hardware_id_for_ui(ui_id) {
            let row = 5usize.saturating_sub((hw as usize) / 21);
            let col = (hw as usize) % 21;
            grid[row][col] = rgb_music::hex_to_rgb(color);
        }
    }
    grid
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseAction {
    HideToTray,
    MinimizeFallback,
    Quit,
}

pub struct LccApp {
    pub cfg: AppConfig,
    pub page: Page,
    pub mock: MockBackend,
    pub telemetry: TelemetrySample,
    pub history: TelemetryHistory,
    pub pending: Option<PendingOp>,
    pub status: Option<StatusMsg>,
    pub log: Vec<String>,
    pub show_safety_dialog: bool,
    pub show_hibernate_dialog: bool,
    pub show_hibernate_remove_dialog: bool,
    pub hibernate_size_gib: u64,
    pub hibernate_size_invalid: bool,
    pub hibernate_slider_drag: bool,
    pub show_hibernate_details: bool,
    pub hibernate_slider_geom: Rc<RefCell<(f32, f32)>>,
    pub focus_handle: FocusHandle,
    pub text_focus: Option<TextFocus>,
    pub text_buffer: String,
    pub selected_keys: BTreeSet<String>,
    pub rgb_preview: RgbProfile,
    pub rgb_chosen_color: String,
    pub rgb_hue: f32,
    pub rgb_sat: f32,
    pub rgb_val: f32,
    pub rgb_level_geom: Rc<RefCell<[(f32, f32); 2]>>,
    pub rgb_level_drag: Option<u8>,
    pub rgb_hex_invalid: bool,
    pub rgb_phase: u32,
    pub rgb_applied_summary: String,
    pub rgb_slot: Option<usize>,
    pub rgb_pending_summary: Option<String>,
    pub rgb_preview_animate: bool,
    pub rgb_lighting_baseline: RgbProfile,
    pub rgb_pending_config: Option<RgbProfile>,
    pub rgb_music_running: bool,
    pub rgb_music_viz: Arc<Mutex<MusicVisualization>>,
    pub rgb_music_colors: Arc<Mutex<[String; 3]>>,
    pub rgb_music_custom: Arc<Mutex<Option<[[[u8; 3]; 21]; 6]>>>,
    pub rgb_music_stop: Option<Arc<AtomicBool>>,
    pub rgb_music_thread: Option<std::thread::JoinHandle<()>>,
    pub rgb_music_runtime: Arc<Mutex<MusicRuntime>>,
    pub rgb_music_version: u64,
    pub rgb_music_child_pid: Arc<AtomicI32>,
    pub rgb_music_restore: Option<RgbProfile>,
    pub rgb_music_restore_flag: Option<Arc<AtomicBool>>,
    music_autoresume_pending: bool,
    music_autoresume_retry_at: Option<Instant>,
    music_autoresume_attempts: u8,
    pub rgb_inactivity: RgbInactivityEngine,
    rgb_inactivity_tx: async_channel::Sender<IdleMonitorEvent>,
    rgb_inactivity_monitor: Option<Task<()>>,
    rgb_inactivity_monitor_key: Option<(InactivityMonitorMode, u64)>,
    rgb_inactivity_generation: u64,
    rgb_inactivity_retry_at: Option<Instant>,
    rgb_inactivity_op_rx: Option<
        std::sync::mpsc::Receiver<(
            u64,
            InactivityHardwareOp,
            Result<serde_json::Value, HelperError>,
        )>,
    >,
    rgb_inactivity_op_meta: Option<(InactivityHardwareOp, u64)>,
    rgb_inactivity_deferred: Option<(InactivityHardwareOp, u64)>,
    rgb_inactivity_last_suspend_offset: Option<f64>,
    rgb_inactivity_shutting_down: bool,
    background_executor: BackgroundExecutor,
    pub show_rgb_inactivity_dropdown: bool,
    rgb_inactivity_scroll: ScrollHandle,
    rgb_inactivity_scroll_drag: Option<ScrollbarDrag>,
    pub show_rgb_mapping: bool,
    pub layout_scan_id: u8,
    pub layout_labels: BTreeMap<u8, String>,
    pub active_curve: ActiveScope,
    pub editor_name: String,
    pub editor_temps: [u8; 6],
    pub editor_gpu_temps: [u8; 6],
    pub editor_cpu: [u8; 6],
    pub editor_gpu: [u8; 6],
    pub editor_hyst_up: u8,
    pub editor_hyst_down: u8,
    pub drag: Option<CurveDrag>,
    pub selected_point: usize,
    pub selected_profile: usize,
    pub profile_editor: Profile,
    pub battery_ui: BatteryUiState,
    pub tick_count: u64,
    pub logo: Arc<Image>,
    pub hibernate_checked: bool,
    pub hibernate_check_failed: bool,
    hibernate_size_replace_on_input: bool,
    helper_status_generation: u64,
    prod_rx_generation: u64,
    pub last_export_path: Option<PathBuf>,
    pub window_initialized: bool,
    pub force_titlebar: bool,
    pub productive: Option<ProductiveState>,
    pub prod_polling: bool,
    pub prod_rx: Option<std::sync::mpsc::Receiver<ProductiveState>>,
    pub prod_op_rx: Option<
        std::sync::mpsc::Receiver<(
            Vec<ApplyAck>,
            Option<BackendError>,
            Option<serde_json::Value>,
        )>,
    >,
    pub prod_status_rx: Option<std::sync::mpsc::Receiver<Result<serde_json::Value, HelperError>>>,
    pub prod_hib_rx: Option<
        std::sync::mpsc::Receiver<(
            HibernateOp,
            Result<serde_json::Value, HelperError>,
            Option<serde_json::Value>,
        )>,
    >,
    pub show_prod_consent: bool,
    pub show_experimental_consent: bool,
    pub experimental_confirm_waiting: bool,
    pub experimental_granted: bool,
    pub experimental_rgb_tested: bool,
    pub experimental_result: Option<String>,
    pub show_rgb_mode_help: bool,
    pub show_rgb_profile_manager: bool,
    pub show_fan_profile_dialog: bool,
    pub show_fan_profile_dropdown: bool,
    pub fan_save_power_profile: UbuntuPowerMode,
    pub fan_rename_from: Option<String>,
    pub cursor_blink_on: bool,
    pub cursor_blink_ms: u64,
    pub layout_name: String,
    pub layout_unmapped: BTreeSet<u8>,
    pub show_layout_details: bool,
    pub show_rgb_profile_dropdown: bool,
    pub rgb_rename_from: Option<String>,
    pub diag_open: [bool; 6],
    pub prod_last_snapshot: HardwareSnapshot,
    pub prod_last_telemetry: TelemetrySample,
    pub tray: Option<tray::TrayHandle>,
    pub tray_available: bool,
    pub last_tray_labels: Option<tray::TrayLabels>,
    pub main_scroll: ScrollHandle,
    pub sidebar_scroll: ScrollHandle,
    pub scrollbar_drag: Option<ScrollbarDrag>,
    pub power_caps: Option<PowerCapabilities>,
    pub update_center: UpdateCenterState,
    pub update_check_rx: Option<std::sync::mpsc::Receiver<update_center::UpdateCheckOutcome>>,
    last_tick_wall: Instant,
    consent: ConsentController<HardwareAction>,
}

impl Drop for LccApp {
    fn drop(&mut self) {
        // Deterministic final cleanup: stop the row stream and restore the
        // previous non-Music effect before the process/entity disappears.
        self.shutdown_for_quit();
    }
}

impl LccApp {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        cfg: AppConfig,
        initial_page: Page,
        force_safety_dialog: bool,
        force_titlebar: bool,
        tray: Option<tray::TrayHandle>,
    ) -> Self {
        Self::new_inner(
            Some(window),
            cx,
            cfg,
            initial_page,
            force_safety_dialog,
            force_titlebar,
            tray,
        )
    }

    /// Start the central app entity without any platform window. Used for
    /// autostart in tray mode so the main window is never briefly mapped or
    /// flashed before tray availability is known.
    pub fn new_headless(
        cx: &mut Context<Self>,
        cfg: AppConfig,
        initial_page: Page,
        force_safety_dialog: bool,
        force_titlebar: bool,
        tray: Option<tray::TrayHandle>,
    ) -> Self {
        Self::new_inner(
            None,
            cx,
            cfg,
            initial_page,
            force_safety_dialog,
            force_titlebar,
            tray,
        )
    }

    fn new_inner(
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
        cfg: AppConfig,
        initial_page: Page,
        force_safety_dialog: bool,
        force_titlebar: bool,
        tray: Option<tray::TrayHandle>,
    ) -> Self {
        let cfg = config::sanitize_config(cfg);
        let migration_notices = cfg.migration_notices.clone();
        let tray_available = tray.as_ref().is_some_and(|t| t.is_available());
        let mock = MockBackend::new(cfg.mock_scenario);
        let editor = if cfg.saved_fan_profile.as_deref()
            == Some(crate::fan_curve::CUSTOM_PROFILE_ID)
        {
            cfg.custom_fan_profile.clone()
        } else {
            None
        }
        .or_else(|| {
            cfg.fan_profiles
                .iter()
                .find(|p| Some(&p.name) == cfg.saved_fan_profile.as_ref())
                .cloned()
        })
        .or_else(|| cfg.fan_profiles.iter().find(|p| p.name == "Balanced").cloned())
        .unwrap_or_else(|| cfg.fan_profiles[0].clone());
        let selected_profile = cfg
            .active_profile
            .as_ref()
            .and_then(|n| cfg.profiles.iter().position(|p| &p.name == n))
            .unwrap_or(0);
        let profile_editor = cfg
            .profiles
            .get(selected_profile)
            .cloned()
            .unwrap_or_else(|| cfg.profiles[0].clone());
        let active_rgb = cfg
            .last_rgb_preview
            .clone()
            .or_else(|| {
                cfg.rgb_profiles
                    .iter()
                    .find(|p| p.name == cfg.active_rgb_profile)
                    .cloned()
            })
            .unwrap_or_else(|| cfg.rgb_profiles[0].clone());
        let rgb_chosen_color = active_rgb.global_color.clone();
        let show_safety_dialog = force_safety_dialog
            || cfg.safety_accepted_version.as_deref() != Some(SAFETY_NOTICE_VERSION);
        let focus_handle = cx.focus_handle();
        let (cursor_blink_on, cursor_blink_ms) = read_cursor_blink_settings();
        if let Some(window) = window.as_deref_mut() {
            window.focus(&focus_handle, cx);
        }
        let logo = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/linux-control-center-128.png").to_vec(),
        ));
        let cfg_is_productive = cfg.backend_mode.is_productive();
        let (rgb_hue0, rgb_sat0, rgb_val0) = hex_to_hsv(&rgb_chosen_color);
        let initial_rgb_slot =
            if matches!(active_rgb.effect, RgbEffect::UserMode | RgbEffect::Rainbow) {
                None
            } else {
                Some(0)
            };
        let productive = if cfg.backend_mode.is_productive() {
            let mut p = ProductiveState::new();
            // Revalidate any persisted privileged verification against the
            // current unprivileged system facts before the first frame.
            p.set_hibernate_verification_cache(cfg.hibernate_verification.clone());
            Some(p)
        } else {
            None
        };
        let prod_last_snapshot = productive
            .as_ref()
            .map(|p| p.snapshot.clone())
            .unwrap_or_else(|| mock.snapshot.clone());
        let prod_last_telemetry = productive
            .as_ref()
            .map(|p| p.telemetry.clone())
            .unwrap_or_else(TelemetrySample::initial);
        let initial_battery_snapshot = if cfg_is_productive {
            prod_last_snapshot.clone()
        } else {
            mock.snapshot.clone()
        };
        let battery_ui = BatteryUiState::new(
            cfg.saved_battery_profile,
            initial_battery_snapshot.battery_profile,
            initial_battery_snapshot.battery_profile_known,
        );
        let rgb_lighting_baseline = active_rgb.clone();
        let (rgb_inactivity_tx, rgb_inactivity_rx) =
            async_channel::unbounded::<IdleMonitorEvent>();
        let rgb_inactivity = RgbInactivityEngine::new(
            RgbInactivityTimeout::from_config_seconds(cfg.rgb_inactivity_timeout_s),
            cfg.last_applied_rgb.clone(),
        );
        let background_executor = cx.background_executor().clone();
        let active_rgb_visualization = active_rgb.visualization;
        let active_rgb_music_colors = active_rgb.music_colors.clone();
        let active_rgb_music_custom = if active_rgb.effect == RgbEffect::Music
            && active_rgb.music_color_mode == MusicColorMode::Custom
        {
            Some(music_custom_grid(&active_rgb.music_custom_colors))
        } else {
            None
        };
        let music_autoresume_pending = cfg.resume_music_after_boot
            && cfg
                .last_rgb_preview
                .as_ref()
                .is_some_and(|p| p.effect == RgbEffect::Music);
        let mut app = Self {
            cfg,
            page: initial_page,
            mock,
            telemetry: TelemetrySample::initial(),
            history: TelemetryHistory::default(),
            pending: None,
            status: None,
            log: if cfg_is_productive {
                vec![format_log_line(&format!(
                    "INFO app {}",
                    t(Language::En, "diag_log_app_init")
                ))]
            } else {
                vec![
                    format_log_line(&format!("INFO app {}", t(Language::En, "diag_log_init"))),
                    format_log_line(&format!(
                        "INFO helper {}",
                        t(Language::En, "diag_log_no_backend")
                    )),
                    format_log_line(&format!(
                        "INFO app {}",
                        t(Language::En, "diag_log_no_writes")
                    )),
                ]
            },
            show_safety_dialog,
            show_hibernate_dialog: false,
            show_hibernate_remove_dialog: false,
            hibernate_size_gib: 0,
            hibernate_size_invalid: false,
            hibernate_slider_drag: false,
            show_hibernate_details: false,
            hibernate_slider_geom: Rc::new(RefCell::new((0.0, 0.0))),
            focus_handle,
            text_focus: None,
            text_buffer: String::new(),
            selected_keys: BTreeSet::new(),
            rgb_preview: active_rgb,
            rgb_chosen_color,
            rgb_hue: rgb_hue0,
            rgb_sat: rgb_sat0,
            rgb_val: rgb_val0,
            rgb_level_geom: Rc::new(RefCell::new([(0.0, 0.0); 2])),
            rgb_level_drag: None,
            rgb_hex_invalid: false,
            rgb_phase: 0,
            rgb_applied_summary: if cfg_is_productive {
                String::new()
            } else {
                "Not applied (mock)".into()
            },
            rgb_slot: initial_rgb_slot,
            rgb_pending_summary: None,
            rgb_preview_animate: false,
            rgb_lighting_baseline,
            rgb_pending_config: None,
            rgb_music_running: false,
            rgb_music_viz: Arc::new(Mutex::new(active_rgb_visualization)),
            rgb_music_colors: Arc::new(Mutex::new(active_rgb_music_colors)),
            rgb_music_custom: Arc::new(Mutex::new(active_rgb_music_custom)),
            rgb_music_stop: None,
            rgb_music_thread: None,
            rgb_music_runtime: Arc::new(Mutex::new(MusicRuntime::default())),
            rgb_music_version: 0,
            rgb_music_child_pid: Arc::new(AtomicI32::new(0)),
            rgb_music_restore: None,
            rgb_music_restore_flag: None,
            music_autoresume_pending,
            music_autoresume_retry_at: None,
            music_autoresume_attempts: 0,
            rgb_inactivity,
            rgb_inactivity_tx,
            rgb_inactivity_monitor: None,
            rgb_inactivity_monitor_key: None,
            rgb_inactivity_generation: 0,
            rgb_inactivity_retry_at: None,
            rgb_inactivity_op_rx: None,
            rgb_inactivity_op_meta: None,
            rgb_inactivity_deferred: None,
            rgb_inactivity_last_suspend_offset: read_boottime_monotonic_offset(),
            rgb_inactivity_shutting_down: false,
            background_executor,
            show_rgb_inactivity_dropdown: false,
            rgb_inactivity_scroll: ScrollHandle::new(),
            rgb_inactivity_scroll_drag: None,
            show_rgb_mapping: false,
            layout_scan_id: 0,
            layout_labels: BTreeMap::new(),
            active_curve: ActiveScope::Cpu,
            editor_name: editor.name.clone(),
            editor_temps: editor.temps,
            editor_gpu_temps: editor.effective_gpu_temps(),
            editor_cpu: editor.cpu_curve,
            editor_gpu: editor.gpu_curve,
            editor_hyst_up: editor.hysteresis_up,
            editor_hyst_down: editor.hysteresis_down,
            drag: None,
            selected_point: 2,
            selected_profile,
            profile_editor,
            battery_ui,
            tick_count: 0,
            logo,
            hibernate_checked: false,
            hibernate_check_failed: false,
            hibernate_size_replace_on_input: false,
            helper_status_generation: 0,
            prod_rx_generation: 0,
            last_export_path: None,
            window_initialized: true,
            force_titlebar,
            productive,
            prod_polling: false,
            prod_rx: None,
            prod_op_rx: None,
            prod_status_rx: None,
            prod_hib_rx: None,
            show_prod_consent: false,
            show_experimental_consent: false,
            experimental_confirm_waiting: false,
            experimental_granted: false,
            experimental_rgb_tested: false,
            experimental_result: None,
            show_rgb_mode_help: false,
            show_rgb_profile_manager: false,
            show_fan_profile_dialog: false,
            show_fan_profile_dropdown: false,
            fan_save_power_profile: UbuntuPowerMode::Balanced,
            fan_rename_from: None,
            cursor_blink_on,
            cursor_blink_ms,
            layout_name: String::new(),
            layout_unmapped: BTreeSet::new(),
            show_layout_details: false,
            show_rgb_profile_dropdown: false,
            rgb_rename_from: None,
            diag_open: [false; 6],
            prod_last_snapshot,
            prod_last_telemetry,
            tray,
            tray_available,
            last_tray_labels: None,
            main_scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
            scrollbar_drag: None,
            power_caps: None,
            update_center: UpdateCenterState::new(),
            update_check_rx: None,
            last_tick_wall: Instant::now(),
            consent: ConsentController::default(),
        };
        for notice in migration_notices {
            app.error_log(&format!("INFO config {}", notice));
        }
        if app.cfg.backend_mode.is_productive() {
            app.refresh_power_caps();
            app.error_log("productive backend active (unprivileged read-only telemetry)");
            app.error_log(
                "INFO app helper is managed separately; writes require explicit authorization",
            );
        } else if !app.mock.telemetry_available() {
            app.error_log("telemetry unavailable in selected mock scenario");
        }
        if let Err(e) = crate::autostart::set_enabled(app.cfg.start_at_login) {
            app.error_log(&format!("autostart sync failed: {e}"));
        }
        app.sync_tray_labels();
        if let Some(tray) = &app.tray {
            tray.set_visible(app.cfg.show_tray_icon);
        }
        if let Some(window) = window {
            app.attach_window_close_handler(window, cx);
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1000))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if lifecycle::shutdown_requested() {
                            this.shutdown_for_quit();
                            if let Some(tray) = &this.tray {
                                tray.shutdown();
                            }
                            cx.quit();
                            return false;
                        }
                        let mut changed = this.tick();
                        if this.try_autoresume_music(cx) {
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                        true
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if let Some(s) = &this.status
                            && s.at.elapsed() >= Duration::from_secs(2)
                        {
                            this.status = None;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        if app.cfg.backend_mode.is_productive() {
            app.history = TelemetryHistory::default();
        } else {
            app.seed_history();
        }
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rgb_inactivity_rx.recv().await {
                let alive = this
                    .update(cx, |app, cx| {
                        app.on_rgb_inactivity_event(event);
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        // Initialize the saved timeout immediately at app start, including
        // headless tray autostart and before Keyboard RGB is ever opened.
        app.sync_rgb_inactivity_monitor();
        app
    }

    pub fn is_productive(&self) -> bool {
        self.cfg.backend_mode.is_productive()
    }

    /// Attach the window close policy to the current (initial or re-opened)
    /// window without recreating the app entity. This is what keeps a hidden
    /// tray instance, including an active Music row stream, alive when the
    /// window is closed and later re-opened via tray/activation.
    pub fn attach_window_close_handler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let action = weak
                .read_with(cx, |app, _| app.close_action())
                .unwrap_or(CloseAction::Quit);
            match action {
                CloseAction::HideToTray => true,
                CloseAction::MinimizeFallback => {
                    window.minimize_window();
                    false
                }
                CloseAction::Quit => {
                    let _ = weak.update(cx, |app, _| app.shutdown_for_quit());
                    if let Some(tray) = weak
                        .read_with(cx, |app, _| app.tray.clone())
                        .ok()
                        .flatten()
                    {
                        tray.shutdown();
                    }
                    cx.defer(|cx| cx.quit());
                    true
                }
            }
        });
    }

    /// Stop an active Music session and deterministically restore the previous
    /// non-Music lighting before quitting/dropping the app entity. Safe to
    /// call multiple times.
    pub fn shutdown_for_quit(&mut self) {
        self.shutdown_rgb_inactivity_for_quit();
        if self.rgb_music_stop.is_some()
            || self.rgb_music_thread.is_some()
            || self.rgb_music_running
        {
            self.rgb_music_request_stop(true);
        }
    }
    fn start_update_check_internal(&mut self) -> bool {
        if self.update_check_rx.is_some() || self.update_center.in_flight {
            return false;
        }
        if !self.update_center.begin_check(SystemTime::now()) {
            return false;
        }
        let instance_id = self.update_center.instance_id.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_check_rx = Some(rx);
        // Short-lived unprivileged worker; never a permanent thread/process.
        // Network/TLS work is bounded and independent from hardware control.
        std::thread::spawn(move || {
            let outcome = update_center::run_update_check(&instance_id);
            let _ = tx.send(outcome);
        });
        true
    }

    fn check_for_updates_manual(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_check_rx.is_some() || self.update_center.in_flight {
            cx.notify();
            return;
        }
        self.start_update_check_internal();
        cx.notify();
    }

    fn open_update_about(
        &mut self,
        ev: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.goto(Page::Settings, ev, window, cx);
        // About is the final Settings section; scrolling to the bottom makes
        // it visible without adding a permanent navigation entry.
        self.main_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn open_update_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        let Some(valid) = url.and_then(|u| update_center::validate_https_url(&u)) else {
            cx.notify();
            return;
        };
        if update_center::open_external_url(&valid).is_err() {
            self.set_status("update_url_open_failed", vec![], ToastKind::Warning);
        }
        cx.notify();
    }

    fn open_update_notes(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = self
            .update_center
            .last_success
            .as_ref()
            .and_then(|s| s.notes_url.clone());
        self.open_update_url(url, cx);
    }

    fn open_update_link(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = self
            .update_center
            .last_success
            .as_ref()
            .and_then(|s| s.update_link.clone());
        self.open_update_url(url, cx);
    }

    fn sidebar_update_card(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let snapshot = self.update_center.known_update_snapshot()?;
        let lang = self.lang();
        let (fg, bg, border, icon_name, title_key) = match snapshot.kind {
            UpdateKind::UpdateAvailable => (
                theme::accent_soft(),
                theme::accent_dim(),
                theme::accent_border(),
                "update",
                "update_available",
            ),
            UpdateKind::CriticalUpdate => (
                theme::warning(),
                theme::warning_dim(),
                theme::warning().opacity(0.45),
                "warning",
                "update_critical_available",
            ),
            UpdateKind::Blocked => (
                theme::warning(),
                theme::warning_dim(),
                theme::warning().opacity(0.45),
                "warning",
                "update_blocked_title",
            ),
            UpdateKind::UpToDate => return None,
        };
        let channel = snapshot
            .latest_channel
            .as_deref()
            .unwrap_or(update_center::UPDATE_CHANNEL);
        let channel_key = if channel == "beta" {
            "update_beta_release"
        } else {
            "update_stable_release"
        };
        Some(
            div()
                .id("sidebar-update-card")
                .flex()
                .flex_col()
                .gap(px(4.))
                .w_full()
                .mb(px(10.))
                .p(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(border)
                .bg(bg)
                .cursor_pointer()
                .hover(|st| st.border_color(fg))
                .on_click(cx.listener(Self::open_update_about))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(7.))
                        .w_full()
                        .child(svg_icon(icon_name, 14.0, fg))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(t(lang, title_key)),
                        ),
                )
                .when_some(snapshot.latest_version.as_ref(), |el, v| {
                    el.child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(tf(lang, "update_version_line", &[v.as_str()])),
                    )
                })
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::muted())
                        .child(t(lang, channel_key)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .pt(px(2.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(t(lang, "update_view_update"))
                        .child(svg_icon("chevron", 13.0, fg)),
                ),
        )
    }

    fn settings_update_section(&self, lang: Language, cx: &mut Context<Self>) -> Div {
        let status = self.update_center.status_kind();
        let snapshot = self.update_center.last_success.as_ref();
        let (status_key, fg, bg, border, icon_name) = match status {
            update_center::UpdateStatusKind::NotChecked => (
                "update_not_checked",
                theme::muted(),
                theme::panel_alt(),
                theme::border(),
                "info",
            ),
            update_center::UpdateStatusKind::Checking => (
                "update_checking",
                theme::accent_soft(),
                theme::accent_dim(),
                theme::accent_border(),
                "refresh",
            ),
            update_center::UpdateStatusKind::UpToDate => (
                "update_up_to_date",
                theme::success(),
                theme::success_dim(),
                theme::success().opacity(0.45),
                "check",
            ),
            update_center::UpdateStatusKind::UpdateAvailable => (
                "update_available",
                theme::accent_soft(),
                theme::accent_dim(),
                theme::accent_border(),
                "update",
            ),
            update_center::UpdateStatusKind::CriticalUpdate => (
                "update_critical_available",
                theme::warning(),
                theme::warning_dim(),
                theme::warning().opacity(0.45),
                "warning",
            ),
            update_center::UpdateStatusKind::Blocked => (
                "update_blocked_title",
                theme::warning(),
                theme::warning_dim(),
                theme::warning().opacity(0.45),
                "warning",
            ),
            update_center::UpdateStatusKind::Unavailable => (
                "update_check_unavailable",
                theme::muted(),
                theme::panel_alt(),
                theme::border(),
                "warning",
            ),
        };
        let kv = |label_key: &'static str, value: String| {
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, label_key)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_align(TextAlign::Right)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(value),
                )
        };
        let checking = self.update_center.in_flight || self.update_check_rx.is_some();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .w_full()
            .pt(px(12.))
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "update_software_updates")),
            )
            .child(kv(
                "update_installed_version",
                update_center::current_app_version().to_string(),
            ));
        if let Some(s) = snapshot {
            if let Some(v) = &s.latest_version {
                section = section.child(kv("update_latest_version", v.clone()));
            }
            let channel = s
                .latest_channel
                .as_deref()
                .unwrap_or(update_center::UPDATE_CHANNEL);
            section = section.child(kv(
                "update_release_channel",
                t(
                    lang,
                    if channel == "beta" {
                        "update_channel_beta"
                    } else {
                        "update_channel_stable"
                    },
                )
                .to_string(),
            ));
            if let Some(date) = s
                .released_date
                .as_deref()
                .and_then(|d| update_center::format_release_date(lang, d))
            {
                section = section.child(kv("update_released", date));
            }
            if let Some(min) = &s.minimum_supported {
                section = section.child(kv("update_minimum_supported", min.clone()));
            }
        }
        section = section.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .child(svg_icon(icon_name, 14.0, fg))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(t(lang, status_key)),
                ),
        );
        if self.update_center.is_stale() {
            section = section.child(
                div()
                    .text_size(px(11.))
                    .text_color(theme::warning())
                    .child(t(lang, "update_check_unavailable_stale")),
            );
        }
        if let Some(msg) = snapshot.and_then(|s| s.message.as_ref()) {
            section = section.child(
                div()
                    .text_size(px(11.))
                    .text_color(theme::muted())
                    .child(msg.clone()),
            );
        }
        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(button(
                "update-check-now",
                t(lang, "update_check_for_updates"),
                ButtonKind::Normal,
                !checking,
                cx.listener(Self::check_for_updates_manual),
            ));
        if let Some(s) = snapshot {
            if s.notes_url.is_some() {
                actions = actions.child(button(
                    "update-notes",
                    t(lang, "update_view_release_notes"),
                    ButtonKind::Quiet,
                    true,
                    cx.listener(Self::open_update_notes),
                ));
            }
            if s.update_link.is_some() {
                actions = actions.child(button(
                    "update-get",
                    t(lang, "update_get_update"),
                    ButtonKind::Primary,
                    true,
                    cx.listener(Self::open_update_link),
                ));
            }
        }
        section.child(actions)
    }

    fn sync_battery_ui_from_snapshot(&mut self) {
        let known = self.snapshot().battery_profile_known;
        let applied = self.snapshot().battery_profile;
        self.battery_ui.sync_applied(applied, known);
        self.battery_ui.sync_saved(self.cfg.saved_battery_profile);
    }
    /// The root-owned helper's `stored_profile` is authoritative for the saved
    /// battery setting (for example after an explicit recovery reset to High
    /// Capacity). A stale local config preference must not keep showing the
    /// old saved mode. Only runs when a helper status containing stored_setting
    /// has actually been received; no automatic privileged query is added.
    fn sync_battery_saved_from_helper(&mut self) {
        if !self.is_productive() {
            return;
        }
        let Some((stored, _persist, _reapply, _matches)) =
            self.productive.as_ref().and_then(|p| p.saved_battery_setting())
        else {
            return;
        };
        if self.cfg.saved_battery_profile != stored {
            self.cfg.saved_battery_profile = stored;
            self.save_cfg();
        }
        self.battery_ui.sync_saved_authoritative(stored);
        self.sync_battery_ui_from_snapshot();
    }
    pub fn snapshot(&self) -> &HardwareSnapshot {
        if self.cfg.backend_mode.is_productive() {
            if let Some(p) = &self.productive {
                return &p.snapshot;
            }
            return &self.prod_last_snapshot;
        }
        &self.mock.snapshot
    }

    pub fn refresh_power_caps(&mut self) {
        self.power_caps = Some(power::query_capabilities());
    }

    /// Name of the confirmed applied curve when the active `custom_lcc_curve`
    /// table was applied from a named profile (for example Balanced/Quiet).
    /// Only trusted when the stored applied table exactly matches that profile.
    pub fn active_applied_curve_name(&self) -> Option<String> {
        let prod = self.productive.as_ref()?;
        let fs = prod.fan_status.as_ref()?;
        if fs.state != "controlled_active"
            || !crate::state_view::is_custom_profile_id(fs.active_profile.trim())
        {
            return None;
        }
        let applied = self.cfg.custom_fan_profile.as_ref()?;
        let name = applied.name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("Custom") || crate::state_view::is_custom_profile_id(name) {
            return None;
        }
        let preset = self
            .cfg
            .fan_profiles
            .iter()
            .find(|p| p.name == name && profiles_equal(p, applied))?;
        Some(preset.name.clone())
    }

    /// Linked Ubuntu power mode for a fan profile name: standard presets are
    /// fixed, saved custom profiles use their configured link, and unnamed or
    /// unknown custom curves default to Balanced.
    pub fn linked_power_mode_for_profile_name(&self, name: &str) -> UbuntuPowerMode {
        if let Some(mode) = UbuntuPowerMode::for_standard_fan_profile(name) {
            return mode;
        }
        if let Some(p) = self.cfg.fan_profiles.iter().find(|p| p.name == name) {
            return p.effective_linked_power_profile();
        }
        UbuntuPowerMode::Balanced
    }

    pub fn editor_linked_power_mode(&self) -> UbuntuPowerMode {
        let name = self.editor_name.trim();
        if let Some(mode) = UbuntuPowerMode::for_standard_fan_profile(name) {
            return mode;
        }
        if let Some(p) = self.cfg.fan_profiles.iter().find(|p| p.name == name) {
            return p.effective_linked_power_profile();
        }
        if let Some(p) = self
            .cfg
            .custom_fan_profile
            .as_ref()
            .filter(|p| p.name == name)
        {
            return p.effective_linked_power_profile();
        }
        UbuntuPowerMode::Balanced
    }

    fn ubuntu_mode_text(&self, lang: Language, mode: UbuntuPowerMode) -> String {
        t(lang, mode.label_key()).to_string()
    }

    pub fn actual_ubuntu_power_mode(&self) -> Option<UbuntuPowerMode> {
        self.productive.as_ref().and_then(|p| p.ubuntu_power_mode)
    }

    fn record_power_profile_result(&mut self, pp: &crate::power_profiles::PowerProfileSwitchResult) {
        if let Some(p) = &mut self.productive {
            if let Some(active) = pp.active {
                p.ubuntu_power_mode = Some(active);
            } else if !pp.ok {
                p.ubuntu_power_mode = None;
            }
            p.ubuntu_power_mode_error = if pp.ok {
                None
            } else {
                pp.error.clone()
            };
        }
        self.error_log(&format!(
            "Ubuntu power mode switch: ok={} requested={:?} active={:?} error={}",
            pp.ok, pp.requested, pp.active, pp.error.as_deref().unwrap_or("none")
        ));
    }

    fn power_profile_failure_status(
        &self,
        pp: &crate::power_profiles::PowerProfileSwitchResult,
    ) -> Option<(&'static str, Vec<String>, ToastKind)> {
        if pp.ok {
            return None;
        }
        let lang = self.lang();
        let requested = pp.requested.unwrap_or(UbuntuPowerMode::Balanced);
        let requested_label = self.ubuntu_mode_text(lang, requested);
        let actual_label = pp
            .active
            .map(|m| self.ubuntu_mode_text(lang, m))
            .unwrap_or_else(|| t(lang, "state_unknown").to_string());
        Some((
            "power_profile_switch_failed",
            vec![requested_label, actual_label],
            ToastKind::Warning,
        ))
    }

    /// Single central state used by Overview, Cooling, Diagnostics and tray.
    pub fn system_state(&self) -> SystemStateView {
        let prod = self.productive.as_ref();
        let fs = prod.and_then(|p| p.fan_status.as_ref());
        let ts = prod.and_then(|p| p.thermal_safety.as_ref());
        let hib = prod.map(|p| &p.hibernate);
        let active_curve_name = self.active_applied_curve_name();
        let mut state = derive_system_state_with_active_curve(
            self.snapshot(),
            fs,
            ts,
            hib,
            self.power_caps.as_ref(),
            self.is_productive(),
            active_curve_name.as_deref(),
        );
        if !self.is_productive() && self.mock.fan_boost_active && state.fan.underlying != FanModeState::Unknown && state.fan.underlying != FanModeState::FaultSafe {
            state.fan.boost_active = true;
        }
        state
    }

    fn fan_mode_text(&self, lang: Language, mode: &FanModeState) -> String {
        match mode {
            FanModeState::Unknown => t(lang, "state_unknown").to_string(),
            FanModeState::FirmwareAutomatic => t(lang, "fan_auto").to_string(),
            FanModeState::CustomCurve => t(lang, "fan_custom_curve").to_string(),
            FanModeState::NativeCurveProfile(id) | FanModeState::ManualProfile(id) => id.clone(),
            FanModeState::FaultSafe => t(lang, "fan_fault_safe").to_string(),
        }
    }

    fn fan_effective_text(&self, lang: Language, fan: &FanStateView) -> String {
        if fan.boost_active {
            t(lang, "fan_boost").to_string()
        } else if fan.is_fallback() {
            t(lang, "fan_safety_fallback").to_string()
        } else {
            self.fan_mode_text(lang, &fan.underlying)
        }
    }

    fn fan_profile_text(&self, lang: Language, fan: &FanStateView) -> String {
        if fan.fault_safe() {
            t(lang, "fan_fault_safe").to_string()
        } else if fan.boost_active {
            format!(
                "{} · {}",
                self.fan_mode_text(lang, &fan.underlying),
                t(lang, "fan_boost")
            )
        } else if fan.is_fallback() {
            t(lang, "fan_safety_fallback").to_string()
        } else {
            self.fan_mode_text(lang, &fan.underlying)
        }
    }

    fn suspend_text(&self, lang: Language, state: SuspendState) -> String {
        match state {
            SuspendState::Available => t(lang, "available").to_string(),
            SuspendState::AuthorizationRequired => t(lang, "authorization_required").to_string(),
            SuspendState::Unavailable => t(lang, "unavailable").to_string(),
            SuspendState::Unknown => t(lang, "state_unknown").to_string(),
        }
    }

    fn hibernate_text(&self, lang: Language, state: HibernateState) -> String {
        match state {
            HibernateState::Available => t(lang, "available").to_string(),
            HibernateState::ExternalConfigured => {
                t(lang, "hibernate_external_configured").to_string()
            }
            HibernateState::ConfiguredUnavailable => {
                t(lang, "hibernate_configured_unavailable").to_string()
            }
            HibernateState::AuthorizationRequired => {
                t(lang, "authorization_required").to_string()
            }
            HibernateState::NotConfigured => t(lang, "hibernate_not_configured").to_string(),
            HibernateState::Unknown => t(lang, "state_unknown").to_string(),
        }
    }

    fn unavailable_desc(&self) -> &'static str {
        if self.is_productive() {
            "prod_unavailable_desc"
        } else {
            "not_connected"
        }
    }
    pub fn telemetry_view(&self) -> &TelemetrySample {
        if self.cfg.backend_mode.is_productive() {
            if let Some(p) = &self.productive {
                return &p.telemetry;
            }
            return &self.prod_last_telemetry;
        }
        &self.telemetry
    }
    pub fn telemetry_available(&self) -> bool {
        if self.cfg.backend_mode.is_productive() {
            let a = &self.telemetry_view().availability;
            return a.cpu_temp
                || a.gpu_temp
                || a.cpu_usage
                || a.gpu_usage
                || a.fans
                || a.battery
                || a.ac
                || a.cpu_freq
                || a.cpu_power;
        }
        self.mock.telemetry_available()
    }
    pub fn hw_short_model(&self) -> String {
        if let Some(p) = &self.productive {
            p.dmi.product_name.clone()
        } else {
            t(self.lang(), "device_model").to_string()
        }
    }
    pub fn hw_model(&self) -> String {
        if let Some(p) = &self.productive {
            format!("{} {}", p.dmi.sys_vendor, p.dmi.product_name)
                .trim()
                .to_string()
        } else {
            HARDWARE_MODEL.to_string()
        }
    }
    pub fn hw_sku(&self) -> String {
        if let Some(p) = &self.productive {
            p.dmi.product_sku.clone()
        } else {
            HARDWARE_SKU.to_string()
        }
    }
    pub fn hw_board(&self) -> String {
        if let Some(p) = &self.productive {
            format!("{} / {}", p.dmi.board_vendor, p.dmi.board_name)
        } else {
            BOARD.to_string()
        }
    }
    pub fn hw_bios(&self) -> String {
        if let Some(p) = &self.productive {
            p.dmi.bios_version.clone()
        } else {
            BIOS.to_string()
        }
    }
    pub fn hw_ec(&self) -> String {
        if let Some(p) = &self.productive {
            p.dmi.ec_firmware.clone()
        } else {
            EC_VERSION.to_string()
        }
    }
    pub fn sys_os(&self) -> String {
        if let Some(p) = &self.productive {
            format!("{} · {}", p.os_name, p.kernel)
        } else {
            format!("{} · {}", OS_VERSION, KERNEL_VERSION)
        }
    }
    pub fn av(&self, f: fn(&TelemetryAvailability) -> bool) -> bool {
        if self.is_productive() {
            self.productive
                .as_ref()
                .map(|p| f(&p.telemetry.availability))
                .unwrap_or(false)
        } else {
            self.telemetry_available()
        }
    }
    pub fn metric_desc(&self, mock_key: &'static str) -> &'static str {
        if !self.is_productive() {
            return mock_key;
        }
        match mock_key {
            "cpu_temp_desc" => "prod_cpu_temp_desc",
            "gpu_temp_desc" => "prod_gpu_temp_desc",
            "fan_desc" => "prod_fan_desc",
            "battery_desc" => "prod_battery_desc",
            "usage_desc" => "prod_usage_desc",
            "battery_full_desc" => "prod_battery_full_desc",
            "battery_health_desc" => "prod_battery_health_desc",
            "battery_telemetry_desc" => "prod_battery_telemetry_desc",
            "cpu_model_desc" => "prod_cpu_model_desc",
            "cpu_turbo_desc" => "prod_cpu_turbo_desc",
            "cooling_mode_desc" => "prod_cooling_mode_desc",
            "suspend_desc" => "prod_suspend_desc",
            "hibernate_desc" => "prod_hibernate_desc",
            _ => mock_key,
        }
    }
    pub fn note_key(&self, mock_key: &'static str) -> &'static str {
        if !self.is_productive() {
            return mock_key;
        }
        match mock_key {
            "cooling_notice" => "prod_cooling_notice",
            "rgb_notice" => "prod_rgb_notice",
            "battery_notice" => "prod_battery_notice",
            "perf_notice" => "prod_perf_notice",
            "profiles_notice" => "prod_profiles_notice",
            "diag_notice" => "prod_diag_notice",
            "diag_phase_note" => "prod_diag_phase_note",
            "telemetry_history" => "prod_telemetry_history",
            "battery_charging_history" => "prod_battery_history",
            "diag_log" => "prod_diag_log",
            "hibernate_setup_desc" => "prod_hibernate_setup_desc",
            "battery_sim_note" => "battery_prod_note",
            "mock_id_note" => "prod_rgb_mapping_note",
            "rgb_physical_meta" => "prod_rgb_physical_meta",
            "lighting_live_note" => {
                if self
                    .productive
                    .as_ref()
                    .map(|p| p.helper_present)
                    .unwrap_or(false)
                    && self.cfg.productive_consent_version.as_deref()
                        == Some(PRODUCTIVE_CONSENT_VERSION)
                {
                    "lighting_live_note_productive"
                } else {
                    "lighting_live_note"
                }
            }
            _ => mock_key,
        }
    }
    pub fn prod_banner(&self) -> Option<Div> {
        if !self.is_productive() {
            return None;
        }
        let p = self.productive.as_ref()?;
        if p.helper_present {
            return None;
        }
        Some(notice(
            self.lang(),
            "productive_helper_missing",
            ToastKind::Warning,
        ))
    }

    fn seed_history(&mut self) {
        let base = TelemetrySample::initial();
        let mut h = TelemetryHistory::default();
        for k in 0..50 {
            let t = k as f32;
            let mut s = base.clone();
            s.cpu_temp_c =
                (54.0 + 2.1 * (t * 0.37).sin() + 0.9 * (t * 0.81).cos()).clamp(35.0, 92.0);
            s.gpu_temp_c =
                (46.0 + 1.5 * (t * 0.29 + 1.1).sin() + 0.6 * (t * 0.63).cos()).clamp(30.0, 86.0);
            s.cpu_usage_pct =
                (28.0 + 9.0 * (t * 0.43 + 0.4).sin() + 4.0 * (t * 0.9).cos()).clamp(2.0, 96.0);
            s.gpu_usage_pct =
                (18.0 + 6.5 * (t * 0.33).cos() + 3.0 * (t * 0.7).sin()).clamp(1.0, 90.0);
            s.fan1_rpm =
                (2480.0 + 260.0 * (t * 0.41).sin() + 120.0 * (t * 0.23).cos()).max(0.0) as u32;
            s.fan2_rpm = (2460.0 + 250.0 * (t * 0.39 + 0.5).sin() + 100.0 * (t * 0.21).cos())
                .max(0.0) as u32;
            s.battery_pct = (80.0 + k as f32 * 4.0 / 49.0).round() as u8;
            h.push(&s);
        }
        self.history = h;
    }

    pub fn lang(&self) -> Language {
        self.cfg.language
    }
    pub fn tr(&self, key: &str) -> &'static str {
        t(self.lang(), key)
    }
    pub fn trf(&self, key: &str, args: &[&str]) -> String {
        tf(self.lang(), key, args)
    }
    pub fn error_log(&mut self, msg: &str) {
        self.log.push(format_log_line(msg));
        if self.log.len() > 120 {
            self.log.remove(0);
        }
    }
    fn toggle_diag_section(
        &mut self,
        idx: usize,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.diag_open.get_mut(idx) {
            *v = !*v;
        }
        cx.notify();
    }
    pub fn set_status(&mut self, key: &'static str, args: Vec<String>, kind: ToastKind) {
        self.status = Some(StatusMsg {
            key,
            args,
            kind,
            at: Instant::now(),
        });
    }

    pub fn save_cfg(&self) {
        if let Err(e) = config::save_config(&self.cfg) {
            eprintln!("config save failed: {e}");
        }
    }
    /// Persist only when the privileged Hibernate verification snapshot
    /// actually changed (for example successful setup/check or removal).
    fn sync_hibernate_verification_cache(&mut self) {
        if !self.is_productive() {
            return;
        }
        let snapshot = self
            .productive
            .as_ref()
            .and_then(|p| p.hibernate_verification_snapshot());
        // Update the in-memory state too; a refresh thread that was already
        // in flight when the privileged response arrived must not leave the
        // running app detached from the freshly saved verification.
        if let Some(p) = self.productive.as_mut() {
            p.hibernate_verification_cache = snapshot.clone();
        }
        if self.cfg.hibernate_verification != snapshot {
            self.cfg.hibernate_verification = snapshot;
            self.save_cfg();
        }
    }
    /// Mirror the root-owned boot-restore preference reported by the privileged
    /// helper into the GUI preference. The helper's stored setting is
    /// authoritative; a stale local config flag must never claim persistence is
    /// active when the service will not restore anything.
    fn sync_persist_fan_after_boot_from_helper(&mut self) {
        if !self.is_productive() {
            return;
        }
        let enabled = {
            let Some(p) = &self.productive else {
                return;
            };
            let Some(br) = &p.boot_restore else {
                return;
            };
            let valid = br.get("valid").and_then(|v| v.as_bool()).unwrap_or(false);
            valid && br.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false)
        };
        if self.cfg.persist_fan_after_boot != enabled {
            self.cfg.persist_fan_after_boot = enabled;
            self.save_cfg();
        }
        self.sync_custom_fan_curve_from_boot_restore();
    }
    /// Repopulate the editor/custom profile from the root-owned custom table
    /// saved as boot-restore target. This keeps the visible curve identical to
    /// the curve the service actually applied after restart/shutdown, even if
    /// the user config was recreated or predates custom-curve persistence.
    fn sync_custom_fan_curve_from_boot_restore(&mut self) {
        if !self.is_productive() {
            return;
        }
        let (profile_id, hex) = {
            let Some(p) = &self.productive else {
                return;
            };
            let Some(br) = &p.boot_restore else {
                return;
            };
            let valid = br.get("valid").and_then(|v| v.as_bool()).unwrap_or(false);
            let enabled = valid && br.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            if !enabled {
                return;
            }
            (
                br.get("profile_id").and_then(|v| v.as_str()).map(str::to_string),
                br.get("custom_table_hex")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            )
        };
        if profile_id.as_deref() != Some(crate::fan_curve::CUSTOM_PROFILE_ID) {
            return;
        }
        let Some(hex) = hex else {
            return;
        };
        let Ok(table) = crate::fan_curve::parse_hex_table(&hex) else {
            return;
        };
        let Ok(native) = crate::fan_curve::decode_native_curve(&table) else {
            return;
        };
        let temps = native.temps;
        let restored_name = restored_custom_profile_name(
            &FanProfile {
                name: "Custom".into(),
                temps: temps[0],
                gpu_temps: Some(temps[1]),
                cpu_curve: native.curves[0],
                gpu_curve: native.curves[1],
                hysteresis_up: self
                    .cfg
                    .custom_fan_profile
                    .as_ref()
                    .map(|p| p.hysteresis_up)
                    .unwrap_or(3),
                hysteresis_down: native.hysteresis_down,
                linked_power_profile: None,
            },
            self.cfg.saved_fan_profile.as_deref(),
            &self.cfg.fan_profiles,
        );
        let named_saved = self
            .cfg
            .fan_profiles
            .iter()
            .find(|p| p.name == restored_name)
            .cloned();
        let decoded = FanProfile {
            name: restored_name,
            temps: temps[0],
            gpu_temps: Some(temps[1]),
            cpu_curve: native.curves[0],
            gpu_curve: native.curves[1],
            hysteresis_up: named_saved
                .as_ref()
                .map(|p| p.hysteresis_up)
                .or_else(|| self.cfg.custom_fan_profile.as_ref().map(|p| p.hysteresis_up))
                .unwrap_or(3),
            hysteresis_down: native.hysteresis_down,
            linked_power_profile: named_saved
                .as_ref()
                .and_then(|p| p.linked_power_profile)
                .or(Some(UbuntuPowerMode::Balanced)),
        };
        let same = self
            .cfg
            .custom_fan_profile
            .as_ref()
            .is_some_and(|p| {
                p.temps == decoded.temps
                    && p.effective_gpu_temps() == temps[1]
                    && p.cpu_curve == decoded.cpu_curve
                    && p.gpu_curve == decoded.gpu_curve
                    && p.hysteresis_down == decoded.hysteresis_down
            });
        let saved_custom = self.cfg.saved_fan_profile.as_deref()
            == Some(crate::fan_curve::CUSTOM_PROFILE_ID);
        let adopt = saved_custom || self.cfg.saved_fan_profile.is_none();
        if !same {
            self.cfg.custom_fan_profile = Some(decoded.clone());
            if adopt {
                self.cfg.saved_fan_profile =
                    Some(crate::fan_curve::CUSTOM_PROFILE_ID.to_string());
                self.cfg.saved_fan_mode = FanMode::NativeCurve;
                self.load_editor_from_profile(&decoded);
            }
            self.save_cfg();
        } else if adopt && !saved_custom {
            self.cfg.saved_fan_profile =
                Some(crate::fan_curve::CUSTOM_PROFILE_ID.to_string());
            self.cfg.saved_fan_mode = FanMode::NativeCurve;
            self.load_editor_from_profile(&decoded);
            self.save_cfg();
        }
    }
    fn load_editor_from_profile(&mut self, p: &FanProfile) {
        self.editor_name = p.name.clone();
        self.editor_temps = p.temps;
        self.editor_gpu_temps = p.effective_gpu_temps();
        self.editor_cpu = p.cpu_curve;
        self.editor_gpu = p.gpu_curve;
        self.editor_hyst_up = p.hysteresis_up;
        self.editor_hyst_down = p.hysteresis_down;
        self.editor_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
        self.editor_gpu_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
        self.editor_cpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
        self.editor_gpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
    }
    fn record_custom_fan_success(
        &mut self,
        temps: [u8; 6],
        gpu_temps: [u8; 6],
        cpu_curve: [u8; 6],
        gpu_curve: [u8; 6],
    ) {
        let p = FanProfile {
            name: "Custom".into(),
            temps,
            gpu_temps: Some(gpu_temps),
            cpu_curve,
            gpu_curve,
            hysteresis_up: self.editor_hyst_up,
            hysteresis_down: 2,
            linked_power_profile: Some(UbuntuPowerMode::Balanced),
        };
        self.cfg.custom_fan_profile = Some(p.clone());
        self.cfg.saved_fan_mode = FanMode::NativeCurve;
        self.cfg.saved_fan_profile = Some(crate::fan_curve::CUSTOM_PROFILE_ID.to_string());
        self.load_editor_from_profile(&p);
        self.save_cfg();
    }
    fn record_named_fan_success(
        &mut self,
        profile_name: &str,
        temps: [u8; 6],
        gpu_temps: [u8; 6],
        cpu_curve: [u8; 6],
        gpu_curve: [u8; 6],
    ) {
        let saved = self
            .cfg
            .fan_profiles
            .iter()
            .find(|p| p.name == profile_name)
            .cloned();
        let p = FanProfile {
            name: profile_name.to_string(),
            temps,
            gpu_temps: Some(gpu_temps),
            cpu_curve,
            gpu_curve,
            hysteresis_up: saved.as_ref().map(|x| x.hysteresis_up).unwrap_or(self.editor_hyst_up),
            hysteresis_down: saved
                .as_ref()
                .map(|x| x.hysteresis_down)
                .unwrap_or(self.editor_hyst_down),
            linked_power_profile: Some(
                saved
                    .as_ref()
                    .map(|x| x.effective_linked_power_profile())
                    .unwrap_or(UbuntuPowerMode::Balanced),
            ),
        };
        self.cfg.custom_fan_profile = Some(p.clone());
        self.cfg.saved_fan_mode = FanMode::NativeCurve;
        self.cfg.saved_fan_profile = Some(profile_name.to_string());
        self.load_editor_from_profile(&p);
        self.save_cfg();
    }
    /// Ask the existing unprivileged polling loop for an immediate refresh on
    /// relevant views. Never invokes the privileged helper automatically.
    fn request_unprivileged_hibernate_refresh(&mut self) {
        if self.is_productive() && self.prod_rx.is_none() {
            if let Some(p) = self.productive.as_mut() {
                p.last_refresh = None;
            }
        }
    }
    fn persist_last_rgb_preview(&mut self) {
        if self.rgb_preview.effect != RgbEffect::Music {
            self.cfg.last_non_music_rgb_preview = Some(self.rgb_preview.clone());
        }
        self.cfg.last_rgb_preview = Some(self.rgb_preview.clone());
        self.save_cfg();
    }

    fn clear_music_resume_after_boot(&mut self) {
        self.music_autoresume_pending = false;
        self.music_autoresume_retry_at = None;
        self.music_autoresume_attempts = 0;
        if self.cfg.resume_music_after_boot {
            self.cfg.resume_music_after_boot = false;
            self.save_cfg();
        }
    }

    /// Resume an explicitly applied Music session once after app start when
    /// the root service exposes its narrow Music socket (no pkexec prompt).
    /// Waits until the productive snapshot/consent gates allow the write.
    fn try_autoresume_music(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.music_autoresume_pending {
            return false;
        }
        if !self.is_productive() {
            self.music_autoresume_pending = false;
            self.music_autoresume_retry_at = None;
            return false;
        }
        if self.rgb_preview.effect != RgbEffect::Music {
            self.clear_music_resume_after_boot();
            return false;
        }
        if self
            .music_autoresume_retry_at
            .is_some_and(|at| Instant::now() < at)
        {
            return false;
        }
        if !productive::rgb_music_service_available() {
            return false;
        }
        if self.write_block().is_some() {
            return false;
        }
        if self.pending.is_some()
            || self.prod_op_rx.is_some()
            || self.rgb_inactivity_op_rx.is_some()
            || self.rgb_inactivity_deferred.is_some()
            || self.rgb_music_running
            || self
                .rgb_music_thread
                .as_ref()
                .is_some_and(|h| !h.is_finished())
        {
            return false;
        }
        self.music_autoresume_pending = false;
        self.music_autoresume_retry_at = None;
        self.music_autoresume_attempts = self.music_autoresume_attempts.saturating_add(1);
        self.request_hardware_action(HardwareAction::RgbMusicStart, cx)
    }

    fn sync_rgb_inactivity_applied(&mut self, music_active: bool) {
        let applied = self.cfg.last_applied_rgb.clone();
        self.rgb_inactivity_retry_at = None;
        let actions = self.rgb_inactivity.set_applied(applied, music_active);
        self.apply_rgb_inactivity_actions(actions);
    }

    fn on_rgb_inactivity_event(&mut self, event: IdleMonitorEvent) {
        let generation = self.rgb_inactivity_generation;
        match event {
            IdleMonitorEvent::Available { generation: g }
                if g == generation && self.rgb_inactivity_monitor_key.is_some() =>
            {
                self.rgb_inactivity.on_monitor_available();
                self.rgb_inactivity_retry_at = None;
            }
            IdleMonitorEvent::Unavailable { generation: g }
                if g == generation && self.rgb_inactivity_monitor_key.is_some() =>
            {
                let was = self.rgb_inactivity.availability;
                self.stop_rgb_inactivity_monitor();
                if self.rgb_inactivity.pending_off && self.rgb_inactivity_op_rx.is_none() {
                    let epoch = self.rgb_inactivity.op_epoch;
                    self.rgb_inactivity.on_timeout_off_rejected(epoch);
                    self.rgb_inactivity_deferred = None;
                }
                let actions = self.rgb_inactivity.on_monitor_unavailable();
                self.apply_rgb_inactivity_actions(actions);
                self.rgb_inactivity_retry_at = Some(Instant::now() + MONITOR_RETRY_INTERVAL);
                if was != InactivityAvailability::Unavailable {
                    self.error_log("RGB inactivity detection unavailable");
                }
            }
            IdleMonitorEvent::IdleTimeout { generation: g }
                if g == generation && self.rgb_inactivity_monitor_key.is_some() =>
            {
                let actions = self.rgb_inactivity.on_idle_timeout();
                self.apply_rgb_inactivity_actions(actions);
            }
            IdleMonitorEvent::UserActive { generation: g }
                if g == generation && self.rgb_inactivity_monitor_key.is_some() =>
            {
                let actions = self.rgb_inactivity.on_user_activity();
                self.apply_rgb_inactivity_actions(actions);
            }
            _ => {}
        }
    }

    fn apply_rgb_inactivity_actions(&mut self, actions: Vec<InactivityAction>) {
        for action in actions {
            match action {
                InactivityAction::MonitorChanged => self.sync_rgb_inactivity_monitor(),
                InactivityAction::StartHardware { op, epoch } => {
                    self.start_rgb_inactivity_hardware(op, epoch)
                }
            }
        }
    }

    fn stop_rgb_inactivity_monitor(&mut self) {
        if self.rgb_inactivity_monitor.take().is_some()
            || self.rgb_inactivity_monitor_key.take().is_some()
        {
            self.rgb_inactivity_generation = self.rgb_inactivity_generation.wrapping_add(1);
        }
        self.rgb_inactivity_monitor_key = None;
    }

    fn sync_rgb_inactivity_monitor(&mut self) {
        if self.rgb_inactivity_shutting_down {
            self.stop_rgb_inactivity_monitor();
            return;
        }
        let mode = self.rgb_inactivity.monitor_mode();
        let Some(timeout_s) = self
            .rgb_inactivity
            .timeout
            .seconds()
            .filter(|_| mode != InactivityMonitorMode::Stopped)
        else {
            self.stop_rgb_inactivity_monitor();
            return;
        };
        let key = (mode, timeout_s);
        if self.rgb_inactivity_monitor_key == Some(key)
            && self.rgb_inactivity_monitor.is_some()
        {
            return;
        }
        if self.rgb_inactivity.availability == InactivityAvailability::Unavailable
            && let Some(retry) = self.rgb_inactivity_retry_at
            && Instant::now() < retry
        {
            return;
        }
        self.start_rgb_inactivity_monitor(mode, timeout_s);
    }

    fn start_rgb_inactivity_monitor(&mut self, mode: InactivityMonitorMode, timeout_s: u64) {
        self.stop_rgb_inactivity_monitor();
        let generation = self.rgb_inactivity_generation.wrapping_add(1);
        self.rgb_inactivity_generation = generation;
        let config = IdleMonitorConfig {
            generation,
            mode,
            timeout_ms: timeout_s.saturating_mul(1000),
            events: self.rgb_inactivity_tx.clone(),
            background: self.background_executor.clone(),
        };
        let task = self
            .background_executor
            .spawn(async move { run_rgb_idle_monitor(config).await });
        self.rgb_inactivity_monitor = Some(task);
        self.rgb_inactivity_monitor_key = Some((mode, timeout_s));
        self.rgb_inactivity_retry_at = None;
    }

    fn rgb_inactivity_hardware_allowed(&self) -> bool {
        if !self.is_productive() || self.write_block().is_some() {
            return false;
        }
        let snap = self.snapshot();
        if !snap.available || snap.fault {
            return false;
        }
        let Some(p) = self.productive.as_ref() else {
            return false;
        };
        let rgb_ok = matches!(
            p.compat.feature_state(FeatureKey::KeyboardRgb),
            FeatureState::Verified
                | FeatureState::ExperimentalCandidate
                | FeatureState::ExperimentalTested
        );
        rgb_ok && productive::rgb_inactivity_service_available()
    }

    fn reject_rgb_inactivity_op(&mut self, op: InactivityHardwareOp, epoch: u64) {
        match op {
            InactivityHardwareOp::TurnOff => self.rgb_inactivity.on_timeout_off_rejected(epoch),
            InactivityHardwareOp::Restore => self.rgb_inactivity.on_restore_rejected(epoch),
        }
        self.rgb_inactivity_deferred = None;
    }

    fn start_rgb_inactivity_hardware(&mut self, op: InactivityHardwareOp, epoch: u64) {
        let pending = match op {
            InactivityHardwareOp::TurnOff => {
                self.rgb_inactivity.pending_off && epoch == self.rgb_inactivity.op_epoch
            }
            InactivityHardwareOp::Restore => {
                self.rgb_inactivity.pending_restore && epoch == self.rgb_inactivity.op_epoch
            }
        };
        if !pending {
            self.rgb_inactivity_deferred = None;
            return;
        }
        if self.rgb_inactivity_op_rx.is_some()
            || self.pending.is_some()
            || self.prod_op_rx.is_some()
            || self.rgb_music_running
            || self.rgb_music_thread.is_some()
        {
            // Serialize with any explicit hardware operation; retry from the
            // existing tick without sending a duplicate command.
            self.rgb_inactivity_deferred = Some((op, epoch));
            return;
        }
        if !self.rgb_inactivity_hardware_allowed() {
            self.reject_rgb_inactivity_op(op, epoch);
            return;
        }
        let Some(applied) = self.rgb_inactivity.applied.clone() else {
            self.reject_rgb_inactivity_op(op, epoch);
            return;
        };
        if applied.effect == RgbEffect::Music || !applied.power {
            self.reject_rgb_inactivity_op(op, epoch);
            return;
        }
        let command = match op {
            InactivityHardwareOp::TurnOff => "rgb-inactivity-off",
            InactivityHardwareOp::Restore => "rgb-inactivity-restore",
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.rgb_inactivity_op_rx = Some(rx);
        self.rgb_inactivity_op_meta = Some((op, epoch));
        self.rgb_inactivity_deferred = None;
        let timeout = Duration::from_secs(30);
        std::thread::spawn(move || {
            let res = productive::run_rgb_inactivity_command(command, timeout);
            let _ = tx.send((epoch, op, res));
        });
    }

    fn handle_rgb_inactivity_op_result(
        &mut self,
        epoch: u64,
        op: InactivityHardwareOp,
        res: Result<serde_json::Value, HelperError>,
    ) -> bool {
        let success = res.is_ok();
        if let Err(e) = &res {
            let name = match op {
                InactivityHardwareOp::TurnOff => "timeout off",
                InactivityHardwareOp::Restore => "activity restore",
            };
            self.error_log(&format!("RGB inactivity {} failed: {}", name, e.key()));
        }
        let actions = match op {
            InactivityHardwareOp::TurnOff => {
                self.rgb_inactivity.on_timeout_off_result(epoch, success)
            }
            InactivityHardwareOp::Restore => {
                self.rgb_inactivity.on_restore_result(epoch, success)
            }
        };
        self.apply_rgb_inactivity_actions(actions);
        true
    }

    fn detect_boottime_suspend(&mut self) -> bool {
        let now = read_boottime_monotonic_offset();
        let resumed = match (self.rgb_inactivity_last_suspend_offset, now) {
            (Some(prev), Some(cur)) => cur - prev > 2.0,
            _ => false,
        };
        self.rgb_inactivity_last_suspend_offset = now;
        resumed
    }

    fn handle_rgb_inactivity_resume(&mut self) {
        self.rgb_inactivity_retry_at = None;
        self.rgb_inactivity_deferred = None;
        let actions = self.rgb_inactivity.on_resume();
        self.apply_rgb_inactivity_actions(actions);
        if self.cfg.resume_music_after_boot
            && self.rgb_preview.effect == RgbEffect::Music
            && (self.rgb_music_running || self.rgb_music_thread.is_some())
        {
            // Suspend/hibernate power loss resets the ITE controller's
            // volatile initialization. The persistent Music backend keeps the
            // hidraw lock, so the sleep hook cannot reinitialize it. Stop the
            // stale Music session cleanly (releasing the lock/audio capture)
            // and let the next tick start a fresh initialized Music session.
            self.rgb_music_request_stop(true);
            self.music_autoresume_attempts = 0;
            self.music_autoresume_retry_at = None;
            self.music_autoresume_pending = true;
        }
    }

    fn tick_rgb_inactivity(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.rgb_inactivity_op_rx {
            match rx.try_recv() {
                Ok((epoch, op, res)) => {
                    self.rgb_inactivity_op_rx = None;
                    self.rgb_inactivity_op_meta = None;
                    changed |= self.handle_rgb_inactivity_op_result(epoch, op, res);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.rgb_inactivity_op_rx = None;
                    if let Some((op, epoch)) = self.rgb_inactivity_op_meta.take() {
                        changed |= self.handle_rgb_inactivity_op_result(
                            epoch,
                            op,
                            Err(HelperError::OperationFailed),
                        );
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((op, epoch)) = self.rgb_inactivity_deferred {
            let still_pending = match op {
                InactivityHardwareOp::TurnOff => {
                    self.rgb_inactivity.pending_off && epoch == self.rgb_inactivity.op_epoch
                }
                InactivityHardwareOp::Restore => {
                    self.rgb_inactivity.pending_restore && epoch == self.rgb_inactivity.op_epoch
                }
            };
            if !still_pending {
                self.rgb_inactivity_deferred = None;
            } else if self.rgb_inactivity_op_rx.is_none()
                && self.pending.is_none()
                && self.prod_op_rx.is_none()
                && !self.rgb_music_running
                && self.rgb_music_thread.is_none()
            {
                let deferred = self.rgb_inactivity_deferred.take();
                if let Some((op, epoch)) = deferred {
                    self.start_rgb_inactivity_hardware(op, epoch);
                    changed = true;
                }
            }
        }
        if self.rgb_inactivity_monitor_key.is_none()
            && self.rgb_inactivity.availability == InactivityAvailability::Unavailable
            && self.rgb_inactivity.monitor_mode() != InactivityMonitorMode::Stopped
            && self
                .rgb_inactivity_retry_at
                .map(|t| Instant::now() >= t)
                .unwrap_or(true)
        {
            self.rgb_inactivity_retry_at = None;
            self.sync_rgb_inactivity_monitor();
            changed = true;
        }
        changed
    }

    fn shutdown_rgb_inactivity_for_quit(&mut self) {
        self.stop_rgb_inactivity_monitor();
        self.rgb_inactivity_retry_at = None;
        self.rgb_inactivity_deferred = None;
        if self.rgb_inactivity_shutting_down {
            return;
        }
        self.rgb_inactivity_shutting_down = true;
        if self.rgb_inactivity_op_rx.is_some() {
            self.rgb_inactivity.op_epoch = self.rgb_inactivity.op_epoch.wrapping_add(1);
            self.rgb_inactivity.pending_off = false;
            self.rgb_inactivity.pending_restore = false;
            self.rgb_inactivity.temp_off = false;
            return;
        }
        if self.rgb_inactivity.temp_off
            && self.rgb_inactivity.applied_on()
            && !self.rgb_inactivity.music_active
            && self.rgb_inactivity_hardware_allowed()
        {
            let _ = productive::run_rgb_inactivity_command(
                "rgb-inactivity-restore",
                Duration::from_secs(5),
            );
        }
        self.rgb_inactivity.temp_off = false;
        self.rgb_inactivity.pending_off = false;
        self.rgb_inactivity.pending_restore = false;
        self.rgb_inactivity.op_epoch = self.rgb_inactivity.op_epoch.wrapping_add(1);
    }

    fn set_rgb_inactivity_timeout(
        &mut self,
        timeout: RgbInactivityTimeout,
        cx: &mut Context<Self>,
    ) {
        self.show_rgb_inactivity_dropdown = false;
        self.rgb_inactivity_scroll_drag = None;
        let seconds = timeout.config_seconds();
        if self.cfg.rgb_inactivity_timeout_s != seconds {
            self.cfg.rgb_inactivity_timeout_s = seconds;
            self.save_cfg();
            self.rgb_inactivity_retry_at = None;
            let actions = self.rgb_inactivity.set_timeout(timeout);
            self.apply_rgb_inactivity_actions(actions);
        }
        cx.notify();
    }

    /// Central write-gate evaluation used by every hardware action. Consent is
    /// requested only after safety, read-only, helper, hardware and fault
    /// preconditions have been checked.
    fn write_gate_decision(&self, consent_valid: bool) -> WriteGateDecision {
        let snap = self.snapshot();
        evaluate_write_gate(
            self.cfg.safety_accepted_version.as_deref() == Some(SAFETY_NOTICE_VERSION),
            self.cfg.read_only,
            self.cfg.backend_mode.is_productive(),
            consent_valid,
            productive::helper_present(),
            snap.supported,
            snap.available,
            snap.fault,
        )
    }
    pub fn write_block(&self) -> Option<BackendError> {
        let valid = consent_version_valid(
            self.cfg.productive_consent_version.as_deref(),
            PRODUCTIVE_CONSENT_VERSION,
        );
        match self.write_gate_decision(valid) {
            WriteGateDecision::Allow => None,
            WriteGateDecision::ConsentRequired => Some(BackendError::ProductiveConsentRequired),
            WriteGateDecision::Blocked(e) => Some(e),
        }
    }
    pub fn can_write(&self) -> bool {
        self.write_block().is_none()
    }
    /// True when control may be attempted if consent is granted (or is already
    /// valid). Used only to keep UI controls clickable so a click can open the
    /// central consent dialog; it never authorizes a hardware write.
    pub fn can_request_write(&self) -> bool {
        !matches!(
            self.write_gate_decision(true),
            WriteGateDecision::Blocked(_) | WriteGateDecision::ConsentRequired
        )
    }

    fn plan_productive_requests(
        &self,
        op: &PendingOp,
    ) -> Vec<Result<(&'static str, serde_json::Value, &'static str), BackendError>> {
        let Some(p) = &self.productive else {
            return vec![Err(BackendError::HardwareUnavailable)];
        };
        if !p.compat.application_available() {
            return vec![Err(BackendError::UnsupportedHardware)];
        }
        let mut reqs: Vec<HardwareRequest> = match op {
            PendingOp::Hardware(r) => vec![r.clone()],
            PendingOp::ApplyProfile(idx) => {
                let Some(profile) = self.cfg.profiles.get(*idx) else {
                    return vec![Err(BackendError::NotAvailable)];
                };
                let fan_curve = self
                    .cfg
                    .fan_profiles
                    .iter()
                    .find(|f| f.name == profile.fan_profile)
                    .cloned();
                let rgb = self
                    .cfg
                    .rgb_profiles
                    .iter()
                    .find(|r| r.name == profile.rgb_profile)
                    .cloned();
                let mut v = Vec::new();
                if profile.fan_mode == FanMode::Automatic {
                    v.push(HardwareRequest::RestoreFanAutomatic);
                } else if let Some(f) = &fan_curve {
                    v.push(HardwareRequest::ApplyFan {
                        mode: profile.fan_mode,
                        profile_name: Some(f.name.clone()),
                        temps: f.temps,
                        gpu_temps: f.effective_gpu_temps(),
                        cpu_curve: f.cpu_curve,
                        gpu_curve: f.gpu_curve,
                    });
                }
                v.push(HardwareRequest::SetBatteryProfile(profile.battery_profile));
                v.push(HardwareRequest::SetTurbo(profile.turbo));
                if let Some(r) = &rgb {
                    v.push(HardwareRequest::ApplyRgb {
                        profile: r.name.clone(),
                        effect: r.effect,
                        use_preview: false,
                    });
                }
                v
            }
        };
        let mut out = Vec::new();
        for req in reqs.drain(..) {
            let compat = &p.compat;
            let verified = |f: FeatureKey| compat.feature_state(f) == FeatureState::Verified;
            let blocked = match &req {
                HardwareRequest::RestoreFanAutomatic
                | HardwareRequest::ApplyFan { .. }
                | HardwareRequest::SetFanMode(_) => !verified(FeatureKey::FanControl),
                HardwareRequest::SetFanBoost(_) => !verified(FeatureKey::FanBoost),
                HardwareRequest::SetBatteryProfile(_)
                | HardwareRequest::SetBatteryPersistence { .. } => !verified(FeatureKey::BatteryHealth),
                HardwareRequest::SetFanResumeReapply(_)
                | HardwareRequest::SetFanBootRestore(_) => {
                    !verified(FeatureKey::AutomaticHardwareRestore)
                }
                HardwareRequest::ApplyRgb { .. } | HardwareRequest::RgbTestSlot { .. } => !matches!(
                    compat.feature_state(FeatureKey::KeyboardRgb),
                    FeatureState::Verified
                        | FeatureState::ExperimentalCandidate
                        | FeatureState::ExperimentalTested
                ),
                HardwareRequest::SetTurbo(_) => !matches!(
                    compat.feature_state(FeatureKey::CpuPerformance),
                    FeatureState::Available | FeatureState::Verified
                ),
                HardwareRequest::HibernateSetup
                | HardwareRequest::RgbCompatTest
                | HardwareRequest::ExperimentalTestConfirm { .. }
                | HardwareRequest::ExperimentalRevoke => false,
            };
            if blocked {
                out.push(Err(BackendError::UnsupportedHardware));
                continue;
            }
            let task = match &req {
                HardwareRequest::RestoreFanAutomatic
                | HardwareRequest::SetFanMode(FanMode::Automatic) => {
                    Ok(("fan-restore", serde_json::json!({}), "status_automatic"))
                }
                HardwareRequest::ApplyFan {
                    profile_name: Some(id),
                    temps,
                    gpu_temps,
                    cpu_curve,
                    gpu_curve,
                    mode: _,
                } if id == crate::fan_curve::CUSTOM_PROFILE_ID
                    || self.cfg.fan_profiles.iter().any(|p| p.name == *id) =>
                {
                    let linked = self.linked_power_mode_for_profile_name(id);
                    match crate::fan_curve::build_native_curve(
                        temps, gpu_temps, cpu_curve, gpu_curve, 2,
                    ) {
                        Ok(table) => Ok((
                            "fan-apply",
                            serde_json::json!({
                                "profile": crate::fan_curve::CUSTOM_PROFILE_ID,
                                "custom_table_hex": crate::fan_curve::hex_table(&table),
                                "linked_power_profile": linked.key()
                            }),
                            if id == crate::fan_curve::CUSTOM_PROFILE_ID {
                                "status_custom_active"
                            } else {
                                "status_curve_active"
                            },
                        )),
                        Err(k) => Err(BackendError::Validation(k)),
                    }
                }
                HardwareRequest::ApplyFan {
                    profile_name: Some(id),
                    ..
                } => match p.known_profiles.iter().find(|k| &k.id == id) {
                    Some(k) if k.physically_verified() => Ok((
                        "fan-apply",
                        serde_json::json!({
                            "profile": id,
                            "linked_power_profile": self
                                .linked_power_mode_for_profile_name(id)
                                .key()
                        }),
                        if k.is_native_curve() {
                            "status_custom_active"
                        } else {
                            "status_automatic"
                        },
                    )),
                    Some(_) => Err(BackendError::UnsupportedHardware),
                    None => Err(BackendError::UnsupportedHardware),
                },
                HardwareRequest::ApplyFan { .. } | HardwareRequest::SetFanMode(_) => {
                    Err(BackendError::UnsupportedHardware)
                }
                HardwareRequest::SetBatteryProfile(bp) => {
                    let name = match bp {
                        BatteryProfile::HighCapacity => "high_capacity",
                        BatteryProfile::Balanced => "balanced",
                        BatteryProfile::Eco => "eco",
                    };
                    Ok((
                        "battery-set-profile",
                        serde_json::json!({"profile": name}),
                        "battery_applied",
                    ))
                }
                HardwareRequest::SetBatteryPersistence {
                    persist_after_boot,
                    reapply_after_resume,
                } => Ok((
                    "battery-persistence",
                    serde_json::json!({"persist_after_boot": persist_after_boot, "reapply_after_resume": reapply_after_resume}),
                    "battery_persistence_saved",
                )),
                HardwareRequest::SetTurbo(enabled) => {
                    if p.turbo.supported {
                        Ok((
                            "turbo-set",
                            serde_json::json!({"enabled": enabled}),
                            "turbo_applied",
                        ))
                    } else {
                        Err(BackendError::UnsupportedHardware)
                    }
                }
                HardwareRequest::RgbTestSlot { hardware_id } => {
                    if *hardware_id >= 126 {
                        Err(BackendError::NotAvailable)
                    } else {
                        let mut slots: Vec<serde_json::Value> = vec![serde_json::Value::Null; 126];
                        slots[*hardware_id as usize] = serde_json::json!({"hardware_id": hardware_id, "ui_id": null, "color": "#FFFFFF"});
                        let mut params = rgb_mapping::rgb_request_params(&self.rgb_preview);
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert("profile".into(), serde_json::json!("Layout-Scan"));
                            obj.insert("effect".into(), serde_json::json!("UserMode"));
                            obj.insert("power".into(), serde_json::json!(true));
                            obj.insert("brightness_level".into(), serde_json::json!(3));
                            obj.insert("brightness_code".into(), serde_json::json!(36));
                            obj.insert("usermode_slots".into(), serde_json::json!(slots));
                        }
                        Ok(("rgb-apply", params, "layout_scan_sent"))
                    }
                }
                HardwareRequest::ApplyRgb {
                    profile,
                    effect,
                    use_preview,
                } => {
                    let source = if *use_preview {
                        self.rgb_preview.clone()
                    } else {
                        self.cfg
                            .rgb_profiles
                            .iter()
                            .find(|r| &r.name == profile)
                            .cloned()
                            .unwrap_or_else(|| self.rgb_preview.clone())
                    };
                    if *effect == RgbEffect::Music && source.power {
                        Err(BackendError::UnsupportedHardware)
                    } else {
                        let mut params = rgb_mapping::rgb_request_params(&source);
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert("profile".into(), serde_json::json!(profile));
                            obj.insert("effect".into(), serde_json::json!(effect.name()));
                        }
                        Ok(("rgb-apply", params, "rgb_status_applied"))
                    }
                }
                HardwareRequest::SetFanBoost(enabled) => Ok((
                    "fan-boost-set",
                    serde_json::json!({"enabled": enabled}),
                    if *enabled {
                        "fan_boost_enabled"
                    } else {
                        "fan_boost_disabled"
                    },
                )),
                HardwareRequest::SetFanResumeReapply(enabled) => Ok((
                    "fan-resume-reapply",
                    serde_json::json!({"enabled": enabled}),
                    "fan_resume_reapply_saved",
                )),
                HardwareRequest::SetFanBootRestore(enabled) => Ok((
                    "fan-boot-restore",
                    serde_json::json!({"enabled": enabled}),
                    "fan_boot_restore_saved",
                )),
                HardwareRequest::RgbCompatTest => Ok((
                    "rgb-compat-test",
                    serde_json::json!({"explicit_experimental_consent": true}),
                    "compat_rgb_test_sent",
                )),
                HardwareRequest::ExperimentalTestConfirm { visual_ok } => Ok((
                    "experimental-test-confirm",
                    serde_json::json!({"visual_ok": visual_ok}),
                    if *visual_ok { "compat_test_confirmed" } else { "compat_test_failed" },
                )),
                HardwareRequest::ExperimentalRevoke => Ok((
                    "experimental-revoke",
                    serde_json::json!({"feature": "keyboard_rgb"}),
                    "compat_consent_revoked",
                )),
                HardwareRequest::HibernateSetup => Err(BackendError::UnsupportedHardware),
            };
            out.push(task);
        }
        out
    }

    fn complete_productive_op(
        &mut self,
        acks: Vec<ApplyAck>,
        err: Option<BackendError>,
        raw: Option<serde_json::Value>,
    ) {
        let op = self.pending.take();
        let pp_result = raw
            .as_ref()
            .and_then(|v| v.get("_power_profile"))
            .and_then(crate::power_profiles::PowerProfileSwitchResult::from_json);
        if err.is_some() {
            self.rgb_pending_summary = None;
            if matches!(
                op,
                Some(PendingOp::Hardware(HardwareRequest::ApplyRgb { .. }))
            ) {
                self.rgb_applied_summary.clear();
                self.rgb_pending_config = None;
            }
        }
        if let Some(e) = err {
            if let Some(pp) = &pp_result {
                self.record_power_profile_result(pp);
            }
            if !acks.is_empty() {
                self.set_status(
                    "operation_partial_failed",
                    vec![t(self.lang(), e.key()).to_string(), acks.len().to_string()],
                    ToastKind::Error,
                );
                let detail = productive::take_last_helper_detail().unwrap_or_default();
                self.error_log(&format!(
                    "productive operation PARTIAL failure after {} acknowledged step(s): {} {}",
                    acks.len(),
                    e.key(),
                    detail
                ));
            } else {
                self.set_status(
                    "operation_failed",
                    vec![t(self.lang(), e.key()).to_string()],
                    ToastKind::Error,
                );
                let detail = productive::take_last_helper_detail().unwrap_or_default();
                self.error_log(&format!(
                    "productive operation failed: {} {}",
                    e.key(),
                    detail
                ));
            }
            return;
        }
        let Some(last) = acks.last() else {
            self.set_status(
                "operation_failed",
                vec![t(self.lang(), BackendError::ProductiveOperationFailed.key()).to_string()],
                ToastKind::Error,
            );
            return;
        };
        let mut profile_applied_rgb: Option<RgbProfile> = None;
        if let Some(PendingOp::ApplyProfile(idx)) = &op {
            if let Some(profile) = self.cfg.profiles.get(*idx).cloned() {
                self.cfg.active_profile = Some(profile.name.clone());
                self.cfg.saved_fan_mode = profile.fan_mode;
                self.cfg.saved_fan_profile = Some(profile.fan_profile.clone());
                self.cfg.saved_battery_profile = profile.battery_profile;
                self.battery_ui.sync_saved(profile.battery_profile);
                self.battery_ui.select(profile.battery_profile);
                self.battery_ui.sync_applied(profile.battery_profile, true);
                self.cfg.saved_turbo = profile.turbo;
                self.cfg.active_rgb_profile = profile.rgb_profile.clone();
                if let Some(rgb) = self
                    .cfg
                    .rgb_profiles
                    .iter()
                    .find(|r| r.name == profile.rgb_profile)
                    .cloned()
                    && rgb.effect != RgbEffect::Music
                {
                    self.cfg.last_applied_rgb = Some(rgb.clone());
                    self.cfg.resume_music_after_boot = false;
                    profile_applied_rgb = Some(rgb);
                }
                self.save_cfg();
            }
        }
        let mut applied_rgb_changed = false;
        if matches!(
            op,
            Some(PendingOp::Hardware(HardwareRequest::ApplyRgb { .. }))
        ) {
            let desc = self.rgb_pending_summary.take().unwrap_or_else(|| {
                format!(
                    "{} · {}",
                    self.rgb_preview.name,
                    self.rgb_preview.effect.name()
                )
            });
            self.rgb_applied_summary =
                format!("ACKNOWLEDGED (no physical color readback) · {desc}");
            if let Some(cfg) = self.rgb_pending_config.take() {
                if cfg.effect != RgbEffect::Music {
                    self.cfg.last_non_music_rgb_preview = Some(cfg.clone());
                    self.cfg.last_applied_rgb = Some(cfg.clone());
                    self.cfg.resume_music_after_boot = false;
                    applied_rgb_changed = true;
                    self.save_cfg();
                }
                self.rgb_lighting_baseline = cfg;
            }
        }
        if profile_applied_rgb.is_some() {
            applied_rgb_changed = true;
        }
        if applied_rgb_changed {
            let applied = profile_applied_rgb.or_else(|| self.cfg.last_applied_rgb.clone());
            self.rgb_inactivity_retry_at = None;
            let actions = self.rgb_inactivity.set_applied(applied, false);
            self.apply_rgb_inactivity_actions(actions);
        }
        if let Some(post) = raw
            .as_ref()
            .and_then(|r| r.get("result"))
            .and_then(|r| r.get("post_status"))
        {
            if let Some(p) = &mut self.productive {
                p.apply_helper_status(post);
                self.prod_last_snapshot = p.snapshot.clone();
                self.prod_last_telemetry = p.telemetry.clone();
            }
            self.helper_status_generation = self.helper_status_generation.wrapping_add(1);
            self.sync_hibernate_verification_cache();
            self.sync_persist_fan_after_boot_from_helper();
            self.sync_battery_saved_from_helper();
        }
        self.sync_battery_ui_from_snapshot();
        if let Some(PendingOp::Hardware(HardwareRequest::SetBatteryProfile(p))) = &op {
            self.cfg.saved_battery_profile = *p;
            self.battery_ui.select(*p);
            self.battery_ui.sync_saved(*p);
            self.battery_ui.commit_success();
            self.save_cfg();
            self.error_log(&format!("battery profile applied and saved: {}", p.name()));
        }
        match &op {
            Some(PendingOp::Hardware(HardwareRequest::SetTurbo(enabled))) => {
                self.cfg.saved_turbo = *enabled;
                self.save_cfg();
            }
            Some(PendingOp::Hardware(HardwareRequest::RestoreFanAutomatic)) => {
                self.cfg.saved_fan_mode = FanMode::Automatic;
                self.save_cfg();
            }
            Some(PendingOp::Hardware(HardwareRequest::SetFanResumeReapply(enabled))) => {
                self.cfg.restore_fan_after_suspend_hibernate = Some(*enabled);
                self.save_cfg();
            }
            Some(PendingOp::Hardware(HardwareRequest::SetFanBootRestore(enabled))) => {
                self.cfg.persist_fan_after_boot = *enabled;
                self.save_cfg();
            }
            Some(PendingOp::Hardware(HardwareRequest::ApplyFan {
                profile_name: Some(id),
                temps,
                gpu_temps,
                cpu_curve,
                gpu_curve,
                ..
            })) if id == crate::fan_curve::CUSTOM_PROFILE_ID => {
                self.record_custom_fan_success(*temps, *gpu_temps, *cpu_curve, *gpu_curve);
            }
            Some(PendingOp::Hardware(HardwareRequest::ApplyFan {
                profile_name: Some(id),
                temps,
                gpu_temps,
                cpu_curve,
                gpu_curve,
                ..
            })) if self.cfg.fan_profiles.iter().any(|p| p.name == *id) => {
                let id = id.clone();
                self.record_named_fan_success(
                    &id, *temps, *gpu_temps, *cpu_curve, *gpu_curve,
                );
            }
            _ => {}
        }
        if let Some(PendingOp::Hardware(req)) = &op {
            match req {
                HardwareRequest::RgbCompatTest => {
                    self.experimental_confirm_waiting = true;
                    self.experimental_result = Some("static RGB test command acknowledged — visual confirmation required".into());
                    self.error_log("compat: experimental RGB test static command acknowledged; waiting for visual confirmation");
                }
                HardwareRequest::ExperimentalTestConfirm { visual_ok } => {
                    self.experimental_confirm_waiting = false;
                    self.experimental_granted = *visual_ok;
                    self.experimental_rgb_tested = *visual_ok;
                    self.experimental_result = Some(if *visual_ok {
                        "visual confirmation: passed (same-boot RGB grant only; not official qualification)".into()
                    } else {
                        "visual confirmation: failed (experimental RGB grant revoked)".into()
                    });
                }
                HardwareRequest::ExperimentalRevoke => {
                    self.experimental_granted = false;
                    self.experimental_rgb_tested = false;
                    self.experimental_confirm_waiting = false;
                    self.experimental_result = Some("experimental RGB consent revoked".into());
                }
                _ => {}
            }
        }
        let mut final_status = (last.summary_key, Vec::new(), ToastKind::Success);
        if let Some(pp) = &pp_result {
            self.record_power_profile_result(pp);
            if let Some(status) = self.power_profile_failure_status(pp) {
                final_status = status;
            }
        }
        self.set_status(final_status.0, final_status.1, final_status.2);
        self.error_log(&format!(
            "productive helper acknowledged operation: {}",
            last.summary_key
        ));
    }

    fn request_helper_status(&mut self, cx: &mut Context<Self>) {
        if self.cfg.backend_mode != BackendMode::Productive || self.prod_status_rx.is_some() {
            return;
        }
        if !productive::helper_present() {
            self.set_status("err_helper_required", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.prod_status_rx = Some(rx);
        std::thread::spawn(move || {
            let res = productive::run_helper("status", serde_json::json!({}));
            let _ = tx.send(res);
        });
        self.set_status("helper_status_pending", vec![], ToastKind::Info);
        cx.notify();
    }
    fn recheck_compatibility(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.productive.as_mut() {
            p.refresh_compatibility();
            self.prod_last_snapshot = p.snapshot.clone();
            self.error_log("compat: passive hardware compatibility recheck completed");
        }
        cx.notify();
    }
    fn request_rgb_compat_test(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_productive() || self.pending.is_some() {
            return;
        }
        let allowed = self
            .productive
            .as_ref()
            .map(|p| p.compat.rgb_experimental())
            .unwrap_or(false);
        if !allowed {
            self.set_status("compat_rgb_test_not_available", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.experimental_confirm_waiting = false;
        self.experimental_result = None;
        self.show_experimental_consent = true;
        cx.notify();
    }
    fn close_experimental_consent(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_experimental_consent = false;
        cx.notify();
    }
    fn accept_experimental_consent(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_experimental_consent = false;
        self.schedule(PendingOp::Hardware(HardwareRequest::RgbCompatTest), cx);
    }
    fn confirm_experimental_rgb_test(
        &mut self,
        visual_ok: bool,
        cx: &mut Context<Self>,
    ) {
        self.schedule(
            PendingOp::Hardware(HardwareRequest::ExperimentalTestConfirm { visual_ok }),
            cx,
        );
    }
    fn revoke_experimental_consent(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.schedule(PendingOp::Hardware(HardwareRequest::ExperimentalRevoke), cx);
    }
    fn accept_productive_consent(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.show_prod_consent {
            return;
        }
        self.cfg.productive_consent_version = Some(PRODUCTIVE_CONSENT_VERSION.into());
        self.show_prod_consent = false;
        self.save_cfg();
        let resume = self.consent.take_resume();
        self.set_status("productive_consent_accepted", vec![], ToastKind::Info);
        if let Some(action) = resume {
            // Re-check every precondition after consent was granted, then run
            // the originally requested action exactly once through the
            // existing qualified hardware path.
            match self.write_block() {
                None => {
                    let _ = self.execute_hardware_action(action, cx);
                }
                Some(err) => {
                    self.set_status(
                        "operation_blocked",
                        vec![t(self.lang(), err.key()).to_string()],
                        ToastKind::Warning,
                    );
                }
            }
        }
        cx.notify();
    }
    fn open_prod_consent(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Manual management from Settings never resumes a stale deferred action.
        self.consent.reject();
        self.rgb_pending_summary = None;
        self.rgb_pending_config = None;
        self.show_prod_consent = true;
        cx.notify();
    }
    fn close_prod_consent(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let had_valid_consent = consent_version_valid(
            self.cfg.productive_consent_version.as_deref(),
            PRODUCTIVE_CONSENT_VERSION,
        );
        self.show_prod_consent = false;
        self.consent.reject();
        self.rgb_pending_summary = None;
        self.rgb_pending_config = None;
        if !had_valid_consent {
            self.set_status("productive_consent_declined", vec![], ToastKind::Info);
        }
        self.sync_tray_labels();
        cx.notify();
    }
    fn open_rgb_mode_help(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_rgb_mode_help = true;
        cx.notify();
    }
    fn close_rgb_mode_help(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_rgb_mode_help = false;
        cx.notify();
    }
    fn open_rgb_profile_manager(&mut self, _: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.show_rgb_profile_manager = true;
        self.show_rgb_profile_dropdown = false;
        self.rgb_rename_from = None;
        self.text_buffer = self.rgb_preview.name.trim().to_string();
        self.text_focus = Some(TextFocus::RgbSaveName);
        w.focus(&self.focus_handle, cx);
        self.status = None;
        cx.notify();
    }
    fn close_rgb_profile_manager(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_rgb_profile_manager = false;
        self.rgb_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    pub fn tick(&mut self) -> bool {
        self.tick_count += 1;
        let tick_now = Instant::now();
        let resumed = tick_now.duration_since(self.last_tick_wall) > Duration::from_secs(5);
        self.last_tick_wall = tick_now;
        let suspend_resumed = self.detect_boottime_suspend();
        if resumed && self.is_productive() {
            // Event-based refresh after suspend/hibernate wake; no polling.
            self.refresh_power_caps();
        }
        self.sync_tray_labels();
        let tray_available = self.tray.as_ref().is_some_and(|t| t.is_available());
        let tray_changed = tray_available != self.tray_available;
        if tray_changed {
            self.tray_available = tray_available;
        }
        let mut changed = tray_changed;
        if suspend_resumed {
            self.handle_rgb_inactivity_resume();
            changed = true;
        }
        changed |= self.tick_rgb_inactivity();
        // Update Center: process the single in-flight result and schedule the
        // next check in this existing 1 s tick (GUI and tray-only/headless).
        // State/results live exclusively in RAM; nothing is persisted.
        let update_poll = self.update_check_rx.as_ref().map(|rx| rx.try_recv());
        match update_poll {
            Some(Ok(outcome)) => {
                self.update_check_rx = None;
                if let Err(failure) = &outcome {
                    let code = failure.log_code();
                    self.error_log(&format!("update check unavailable ({code})"));
                }
                self.update_center.finish(outcome, SystemTime::now());
                changed = true;
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                self.update_check_rx = None;
                self.update_center.finish(
                    Err(update_center::UpdateFailure::CheckerUnavailable),
                    SystemTime::now(),
                );
                changed = true;
            }
            _ => {}
        }
        if self.update_check_rx.is_none()
            && self.update_center.is_due(SystemTime::now())
            && self.start_update_check_internal()
        {
            changed = true;
        }
        if self.cfg.backend_mode.is_productive() {
            if let Some(rx) = &self.prod_op_rx {
                if let Ok((acks, err, raw)) = rx.try_recv() {
                    self.prod_op_rx = None;
                    self.complete_productive_op(acks, err, raw);
                    changed = true;
                }
            }
            if let Some(rx) = &self.prod_status_rx {
                if let Ok(res) = rx.try_recv() {
                    self.prod_status_rx = None;
                    match res {
                        Ok(v) => {
                            if let Some(p) = &mut self.productive {
                                p.apply_helper_status(&v);
                                self.prod_last_snapshot = p.snapshot.clone();
                                self.prod_last_telemetry = p.telemetry.clone();
                            }
                            self.helper_status_generation =
                                self.helper_status_generation.wrapping_add(1);
                            self.hibernate_check_failed = false;
                            self.sync_hibernate_verification_cache();
                            self.sync_persist_fan_after_boot_from_helper();
                            self.sync_battery_saved_from_helper();
                            self.set_status("helper_status_refreshed", vec![], ToastKind::Success);
                        }
                        Err(e) => {
                            if let Some(p) = &mut self.productive {
                                p.privileged_error = Some(e.key().into());
                            }
                            self.hibernate_check_failed = true;
                            self.set_status(e.key(), vec![], ToastKind::Warning);
                        }
                    }
                    changed = true;
                }
            }
            if let Some(rx) = &self.prod_hib_rx {
                if let Ok((kind, res, status)) = rx.try_recv() {
                    self.prod_hib_rx = None;
                    match res {
                        Ok(_) => {
                            if let Some(st) = status {
                                if let Some(p) = &mut self.productive {
                                    p.apply_helper_status(&st);
                                    self.prod_last_snapshot = p.snapshot.clone();
                                    self.prod_last_telemetry = p.telemetry.clone();
                                }
                                self.helper_status_generation =
                                    self.helper_status_generation.wrapping_add(1);
                            }
                            self.hibernate_check_failed = false;
                            self.sync_hibernate_verification_cache();
                            self.sync_persist_fan_after_boot_from_helper();
                            self.sync_battery_saved_from_helper();
                            self.hibernate_checked = true;
                            self.refresh_power_caps();
                            if let Some(tray) = &self.tray {
                                tray.refresh_power_caps();
                            }
                            let key = match kind {
                                HibernateOp::Setup => "hibernate_setup_applied",
                                HibernateOp::Remove => "hibernate_removed",
                            };
                            self.set_status(key, vec![], ToastKind::Success);
                        }
                        Err(e) => {
                            let key = match kind {
                                HibernateOp::Setup => "hibernate_setup_failed",
                                HibernateOp::Remove => "hibernate_remove_failed",
                            };
                            self.set_status(
                                key,
                                vec![t(self.lang(), e.key()).to_string()],
                                ToastKind::Error,
                            );
                        }
                    }
                    changed = true;
                }
            }
            if let Some(rx) = &self.prod_rx {
                if let Ok(mut p) = rx.try_recv() {
                    let stale_refresh = self.prod_rx_generation != self.helper_status_generation;
                    self.prod_rx = None;
                    self.prod_polling = false;
                    if stale_refresh {
                        // This refresh clone was created before a newer
                        // privileged helper response arrived. Discard it so its
                        // stale privileged_status or pre-setup/removal markers
                        // cannot overwrite the authoritative helper state.
                        if let Some(cur) = self.productive.as_mut() {
                            cur.last_refresh = None;
                        }
                        changed = true;
                    } else {
                        // If this refresh clone was created before a privileged
                        // helper response arrived, it has no privileged_status.
                        // Reapply the current persisted verification cache so the
                        // in-flight unprivileged refresh cannot erase the result.
                        if p.privileged_status.is_none() {
                            p.set_hibernate_verification_cache(
                                self.cfg.hibernate_verification.clone(),
                            );
                        }
                        self.history.push(&p.telemetry);
                        self.prod_last_snapshot = p.snapshot.clone();
                        self.prod_last_telemetry = p.telemetry.clone();
                        self.productive = Some(p);
                        self.sync_battery_ui_from_snapshot();
                        changed = true;
                    }
                }
            }
            let due = self
                .productive
                .as_ref()
                .map(|p| {
                    p.last_refresh
                        .map(|t| t.elapsed() > Duration::from_millis(1200))
                        .unwrap_or(true)
                })
                .unwrap_or(false);
            if !self.prod_polling && due {
                if let Some(mut p) = self.productive.as_ref().cloned() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    self.prod_rx = Some(rx);
                    self.prod_polling = true;
                    self.prod_rx_generation = self.helper_status_generation;
                    std::thread::spawn(move || {
                        p.refresh();
                        let _ = tx.send(p);
                    });
                }
            }
            let music_snapshot = {
                let g = self
                    .rgb_music_runtime
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if g.version != self.rgb_music_version {
                    Some((g.version,
                          g.running && !g.finished,
                          g.running && !g.starting && !g.finished,
                          g.finished && g.error.is_some()))
                } else {
                    None
                }
            };
            if let Some((version, running, started, failed)) = music_snapshot {
                self.rgb_music_version = version;
                self.rgb_music_running = running;
                if started && self.rgb_preview.effect == RgbEffect::Music
                    && !self.cfg.resume_music_after_boot
                {
                    self.cfg.resume_music_after_boot = true;
                    self.save_cfg();
                }
                if started && self.rgb_preview.effect == RgbEffect::Music {
                    self.music_autoresume_retry_at = None;
                }
                if failed
                    && self.cfg.resume_music_after_boot
                    && self.rgb_preview.effect == RgbEffect::Music
                    && self.music_autoresume_attempts < 5
                {
                    // Resume race with the root sleep restore or a transient
                    // device/audio failure: retry the fresh Music session.
                    self.music_autoresume_pending = true;
                    self.music_autoresume_retry_at =
                        Some(Instant::now() + Duration::from_secs(2));
                }
                if running && self.rgb_preview.effect == RgbEffect::Music {
                    if let Some(cfg) = self.rgb_pending_config.take() {
                        self.rgb_lighting_baseline = cfg.clone();
                        let summary = format!(
                            "{} · {} · {}%",
                            cfg.name,
                            cfg.effect.name(),
                            (cfg.brightness_level + 1) * 20
                        );
                        self.rgb_applied_summary = format!("ACKNOWLEDGED (streaming) · {summary}");
                    }
                }
                if running {
                    if !self.rgb_inactivity.music_active {
                        self.sync_rgb_inactivity_applied(true);
                    }
                } else if self.rgb_inactivity.music_active {
                    // Final worker cleanup already stopped Music and attempted
                    // to restore the previous non-Music applied state.
                    self.sync_rgb_inactivity_applied(false);
                }
                changed = true;
            }
            if !self.rgb_music_running
                && self
                    .rgb_music_thread
                    .as_ref()
                    .map(|h| h.is_finished())
                    .unwrap_or(false)
            {
                if let Some(h) = self.rgb_music_thread.take() {
                    let _ = h.join();
                }
                self.rgb_music_stop = None;
                changed = true;
            }
            if self.page == Page::KeyboardRgb
                && self.rgb_preview.power
                && self.rgb_preview_animate
                && self.rgb_preview.effect.is_animated()
            {
                self.rgb_phase = self.rgb_phase.wrapping_add(1);
                changed = true;
            }
            self.sync_tray_labels();
            return changed;
        }
        if matches!(
            self.page,
            Page::Overview | Page::Cooling | Page::Performance | Page::BatteryHealth
        ) && self.telemetry_available()
        {
            changed = true;
            let t = self.tick_count as f32;
            let s = &mut self.telemetry;
            s.cpu_temp_c =
                (54.0 + 2.1 * (t * 0.37).sin() + 0.9 * (t * 0.81).cos()).clamp(35.0, 92.0);
            s.gpu_temp_c =
                (46.0 + 1.5 * (t * 0.29 + 1.1).sin() + 0.6 * (t * 0.63).cos()).clamp(30.0, 86.0);
            s.cpu_usage_pct =
                (28.0 + 9.0 * (t * 0.43 + 0.4).sin() + 4.0 * (t * 0.9).cos()).clamp(2.0, 96.0);
            s.gpu_usage_pct =
                (18.0 + 6.5 * (t * 0.33).cos() + 3.0 * (t * 0.7).sin()).clamp(1.0, 90.0);
            s.fan1_rpm =
                (2480.0 + 260.0 * (t * 0.41).sin() + 120.0 * (t * 0.23).cos()).max(0.0) as u32;
            s.fan2_rpm = (2460.0 + 250.0 * (t * 0.39 + 0.5).sin() + 100.0 * (t * 0.21).cos())
                .max(0.0) as u32;
            let fan_factor = 0.80 + 0.20 * ((s.cpu_temp_c - 40.0) / 35.0).clamp(0.0, 1.0);
            s.fan1_pwm_pct =
                ((s.fan1_rpm as f32 / 4200.0) * 100.0 * fan_factor).clamp(15.0, 100.0) as u8;
            s.fan2_pwm_pct =
                ((s.fan2_rpm as f32 / 4200.0) * 100.0 * fan_factor).clamp(15.0, 100.0) as u8;
            let drain = 0.003 * (s.cpu_usage_pct + s.gpu_usage_pct);
            if s.ac_online {
                if s.battery_pct < 100 {
                    s.battery_pct = s.battery_pct.min(100);
                }
            } else {
                s.battery_pct = (s.battery_pct as f32 - drain).max(5.0) as u8;
            }
            s.cpu_freq_mhz = (3850.0 + 280.0 * (t * 0.5).sin() + 110.0 * (t * 0.9).cos()) as u32;
            s.cpu_power_w =
                (28.0 + 4.5 * (t * 0.41).sin() + 2.0 * (t * 0.8).cos()).clamp(8.0, 60.0);
            self.history.push(s);
        }
        if self.page == Page::KeyboardRgb
            && self.rgb_preview.power
            && self.rgb_preview.effect.is_animated()
        {
            self.rgb_phase = self.rgb_phase.wrapping_add(1);
            changed = true;
        }
        self.sync_tray_labels();
        changed
    }

    fn start_productive_op(&mut self, op: PendingOp) -> bool {
        if self.pending.is_some() || self.prod_op_rx.is_some() {
            return false;
        }
        let tasks = self.plan_productive_requests(&op);
        self.pending = Some(op);
        let (tx, rx) = std::sync::mpsc::channel();
        self.prod_op_rx = Some(rx);
        std::thread::spawn(move || {
            let mut acks: Vec<ApplyAck> = Vec::new();
            let mut err: Option<BackendError> = None;
            let mut raw: Option<serde_json::Value> = None;
            let mut power_profile: Option<serde_json::Value> = None;
            for task in tasks {
                match task {
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                    Ok((cmd, params, key)) => match productive::run_helper(cmd, params) {
                        Ok(v) => {
                            if let Some(pp) = v
                                .get("result")
                                .and_then(|r| r.get("power_profile"))
                                .or_else(|| v.get("power_profile"))
                            {
                                power_profile = Some(pp.clone());
                            }
                            raw = Some(v);
                            acks.push(ApplyAck { summary_key: key });
                        }
                        Err(e) => {
                            err = Some(e.backend_error());
                            break;
                        }
                    },
                }
            }
            if let Some(pp) = power_profile
                && let Some(obj) = raw.as_mut().and_then(|r| r.as_object_mut())
            {
                obj.insert("_power_profile".to_string(), pp);
            }
            let _ = tx.send((acks, err, raw));
        });
        true
    }
    /// Route every PendingOp hardware request through the central consent and
    /// safety gate. Returns true only when the operation actually started.
    fn schedule(&mut self, op: PendingOp, cx: &mut Context<Self>) -> bool {
        if self.pending.is_some() {
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return false;
        }
        self.request_hardware_action(HardwareAction::Pending(op), cx)
    }

    /// Central consent/safety gate for all hardware-writing actions. A missing
    /// or outdated consent opens the hardware-control dialog and stores the
    /// action for a single, rechecked continuation after approval. Nothing is
    /// executed while consent is missing.
    fn request_hardware_action(&mut self, action: HardwareAction, cx: &mut Context<Self>) -> bool {
        match self.write_block() {
            Some(BackendError::ProductiveConsentRequired) => {
                self.consent.defer(action);
                self.show_prod_consent = true;
                self.status = None;
                self.sync_tray_labels();
                cx.notify();
                return false;
            }
            Some(err) => {
                self.set_status(
                    "operation_blocked",
                    vec![t(self.lang(), err.key()).to_string()],
                    ToastKind::Warning,
                );
                self.sync_tray_labels();
                cx.notify();
                return false;
            }
            None => {}
        }
        self.execute_hardware_action(action, cx)
    }

    fn execute_hardware_action(&mut self, action: HardwareAction, cx: &mut Context<Self>) -> bool {
        match action {
            HardwareAction::Pending(op) => self.execute_pending_action(op, cx),
            HardwareAction::RgbMusicStart => self.rgb_music_start_impl(cx),
            HardwareAction::HibernateSetup => self.hibernate_setup_impl(cx),
            HardwareAction::HibernateRemove => self.hibernate_remove_impl(cx),
        }
    }

    fn execute_pending_action(&mut self, op: PendingOp, cx: &mut Context<Self>) -> bool {
        if self.pending.is_some() {
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return false;
        }
        if self.rgb_inactivity_op_rx.is_some() || self.rgb_inactivity_deferred.is_some() {
            // Let an automatic RGB off/restore transition finish first so no
            // stale restore can overwrite a new explicit Apply.
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return false;
        }
        if let PendingOp::Hardware(HardwareRequest::ApplyFan { .. }) = &op
            && self.snapshot().thermal_stabilization
        {
            self.set_status(
                "operation_failed",
                vec![t(self.lang(), BackendError::ThermalStabilization.key()).to_string()],
                ToastKind::Error,
            );
            cx.notify();
            return false;
        }
        let is_rgb_apply = matches!(&op, PendingOp::Hardware(HardwareRequest::ApplyRgb { .. }));
        if self.cfg.backend_mode.is_productive() {
            if is_rgb_apply {
                let summary = self.rgb_pending_summary.clone().unwrap_or_else(|| {
                    format!(
                        "{} · {} · {}%",
                        self.rgb_preview.name,
                        self.rgb_preview.effect.name(),
                        (self.rgb_preview.brightness_level + 1) * 20
                    )
                });
                self.rgb_pending_summary = Some(summary.clone());
                self.rgb_applied_summary = format!("REQUESTED (pending helper) · {summary}");
                if self.rgb_pending_config.is_none() {
                    self.rgb_pending_config = Some(self.rgb_preview.clone());
                }
            }
            self.status = Some(StatusMsg {
                key: "pending_operation_productive",
                args: vec![],
                kind: ToastKind::Info,
                at: Instant::now(),
            });
            if !self.start_productive_op(op) {
                if is_rgb_apply {
                    self.rgb_pending_summary = None;
                    self.rgb_pending_config = None;
                    self.rgb_applied_summary.clear();
                }
                self.set_status("pending_operation", vec![], ToastKind::Info);
                self.sync_tray_labels();
                cx.notify();
                return false;
            }
            self.sync_tray_labels();
            cx.notify();
            return true;
        }
        self.pending = Some(op);
        self.status = Some(StatusMsg {
            key: "pending_operation",
            args: vec![],
            kind: ToastKind::Info,
            at: Instant::now(),
        });
        self.sync_tray_labels();
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(550))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_pending();
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn finish_pending(&mut self) {
        let Some(op) = self.pending.take() else {
            return;
        };
        if let Some(err) = self.write_block() {
            self.set_status(
                "operation_failed",
                vec![t(self.lang(), err.key()).to_string()],
                ToastKind::Error,
            );
            self.error_log(&format!("operation blocked: {}", err.key()));
            return;
        }
        let mut last_error: Option<BackendError> = None;
        let mut last_ack: Option<ApplyAck> = None;
        let op_snapshot = op.clone();
        let battery_target = match &op {
            PendingOp::Hardware(HardwareRequest::SetBatteryProfile(p)) => Some(*p),
            _ => None,
        };
        match op {
            PendingOp::Hardware(req) => match self.mock.execute(req) {
                Ok(ack) => {
                    last_ack = Some(ack);
                }
                Err(e) => last_error = Some(e),
            },
            PendingOp::ApplyProfile(idx) => {
                let Some(profile) = self.cfg.profiles.get(idx).cloned() else {
                    self.set_status(
                        "operation_failed",
                        vec![t(self.lang(), BackendError::NotAvailable.key()).to_string()],
                        ToastKind::Error,
                    );
                    return;
                };
                let fan_curve = self
                    .cfg
                    .fan_profiles
                    .iter()
                    .find(|p| p.name == profile.fan_profile)
                    .cloned();
                let rgb = self
                    .cfg
                    .rgb_profiles
                    .iter()
                    .find(|p| p.name == profile.rgb_profile)
                    .cloned();
                let mut reqs: Vec<HardwareRequest> = Vec::new();
                if profile.fan_mode == FanMode::Automatic {
                    reqs.push(HardwareRequest::RestoreFanAutomatic);
                } else if let Some(f) = &fan_curve {
                    reqs.push(HardwareRequest::ApplyFan {
                        mode: profile.fan_mode,
                        profile_name: Some(f.name.clone()),
                        temps: f.temps,
                        gpu_temps: f.effective_gpu_temps(),
                        cpu_curve: f.cpu_curve,
                        gpu_curve: f.gpu_curve,
                    });
                }
                reqs.push(HardwareRequest::SetBatteryProfile(profile.battery_profile));
                reqs.push(HardwareRequest::SetTurbo(profile.turbo));
                if let Some(r) = &rgb {
                    reqs.push(HardwareRequest::ApplyRgb {
                        profile: r.name.clone(),
                        effect: r.effect,
                        use_preview: false,
                    });
                }
                for req in reqs {
                    match self.mock.execute(req) {
                        Ok(ack) => last_ack = Some(ack),
                        Err(e) => {
                            last_error = Some(e);
                            break;
                        }
                    }
                }
                if last_error.is_none() {
                    self.cfg.active_profile = Some(profile.name.clone());
                    self.cfg.saved_fan_mode = profile.fan_mode;
                    self.cfg.saved_fan_profile = Some(profile.fan_profile.clone());
                    self.cfg.saved_battery_profile = profile.battery_profile;
                    self.battery_ui.sync_saved(profile.battery_profile);
                    self.battery_ui.select(profile.battery_profile);
                    self.battery_ui.sync_applied(profile.battery_profile, true);
                    self.cfg.saved_turbo = profile.turbo;
                    self.cfg.active_rgb_profile = profile.rgb_profile.clone();
                    self.save_cfg();
                }
            }
        }
        if last_error.is_none() {
            if let Some(p) = battery_target {
                self.cfg.saved_battery_profile = p;
                self.battery_ui.select(p);
                self.battery_ui.sync_saved(p);
                self.battery_ui.commit_success();
                self.save_cfg();
            }
            match &op_snapshot {
                PendingOp::Hardware(HardwareRequest::SetTurbo(enabled)) => {
                    self.cfg.saved_turbo = *enabled;
                    self.save_cfg();
                }
                PendingOp::Hardware(HardwareRequest::RestoreFanAutomatic) => {
                    self.cfg.saved_fan_mode = FanMode::Automatic;
                    self.save_cfg();
                }
                PendingOp::Hardware(HardwareRequest::ApplyFan {
                    profile_name: Some(id),
                    temps,
                    gpu_temps,
                    cpu_curve,
                    gpu_curve,
                    ..
                }) if id == crate::fan_curve::CUSTOM_PROFILE_ID => {
                    self.record_custom_fan_success(*temps, *gpu_temps, *cpu_curve, *gpu_curve);
                }
                _ => {}
            }
            self.sync_battery_ui_from_snapshot();
        }
        if let Some(e) = last_error {
            self.set_status(
                "operation_failed",
                vec![t(self.lang(), e.key()).to_string()],
                ToastKind::Error,
            );
            self.error_log(&format!("mock operation failed: {}", e.key()));
        } else if let Some(ack) = last_ack {
            let msg_key = if matches!(self.pending, Some(PendingOp::ApplyProfile(_))) {
                "profile_applied"
            } else {
                ack.summary_key
            };
            // ApplyProfile completion sets active profile above; prefer explicit key.
            let _ = msg_key;
            self.set_status(ack.summary_key, vec![], ToastKind::Success);
            self.error_log(&format!("mock operation applied: {}", ack.summary_key));
        }
    }

    // ---- navigation / basic actions ----
    pub fn goto(&mut self, page: Page, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if page == Page::BatteryHealth || self.page == Page::BatteryHealth {
            self.sync_battery_ui_from_snapshot();
            self.battery_ui.discard_unapplied();
        }
        self.page = page;
        if self.is_productive() && matches!(page, Page::Overview | Page::Settings) {
            self.refresh_power_caps();
        }
        if page == Page::Settings {
            // Opening Settings refreshes the read-only hibernate probe through
            // the existing polling loop; no privileged helper is invoked.
            self.request_unprivileged_hibernate_refresh();
        }
        cx.notify();
    }
    fn select_profile_row(
        &mut self,
        idx: usize,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = self.cfg.profiles.get(idx).cloned() {
            self.selected_profile = idx;
            self.profile_editor = p;
            self.text_focus = None;
            cx.notify();
        }
    }
    fn accept_safety(
        &mut self,
        read_only: bool,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cfg.safety_accepted_version = Some(SAFETY_NOTICE_VERSION.into());
        self.cfg.read_only = read_only;
        self.show_safety_dialog = false;
        self.error_log("safety notice acknowledged");
        self.set_status(
            if read_only {
                "safety_readonly_selected"
            } else {
                "safety_accepted"
            },
            vec![],
            ToastKind::Info,
        );
        self.save_cfg();
        cx.notify();
    }
    fn show_safety_notice(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_safety_dialog = true;
        cx.notify();
    }
    fn close_safety_dialog_if_allowed(&mut self) {
        if self.cfg.safety_accepted_version.as_deref() == Some(SAFETY_NOTICE_VERSION) {
            self.show_safety_dialog = false;
        }
    }

    pub fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.text_focus else {
            return;
        };
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            self.text_focus = None;
            self.rgb_hex_invalid = false;
            self.hibernate_size_invalid = false;
            self.hibernate_size_replace_on_input = false;
            self.text_buffer.clear();
            cx.notify();
            return;
        }
        if key == "enter" {
            match target {
                TextFocus::RgbHex => {
                    let _ = self.apply_rgb_color_preview(cx);
                }
                TextFocus::FanName => {
                    let n = self.text_buffer.trim().to_string();
                    if !n.is_empty() {
                        self.editor_name = n;
                    }
                    self.text_focus = None;
                }
                TextFocus::FanSaveName => self.commit_save_fan_profile(cx),
                TextFocus::FanRenameName => self.commit_rename_fan_profile(cx),
                TextFocus::RgbSaveName => self.commit_save_rgb_profile(cx),
                TextFocus::RgbRenameName => self.commit_rename_rgb_profile(cx),
                TextFocus::LayoutName => self.commit_layout_name(cx),
                TextFocus::RenameProfile => self.commit_rename(cx),
                TextFocus::NewProfile => self.commit_create_profile(cx),
                TextFocus::NewRgbProfile => self.commit_save_rgb_profile(cx),
                TextFocus::LayoutLabel => self.commit_layout_label(cx),
                TextFocus::LayoutHwId => {
                    if let Ok(v) = self.text_buffer.trim().parse::<u8>() {
                        if v < 126 {
                            self.layout_scan_id = v;
                            self.set_status(
                                "layout_id_changed",
                                vec![v.to_string()],
                                ToastKind::Info,
                            );
                        } else {
                            self.set_status("layout_id_invalid", vec![], ToastKind::Warning);
                        }
                    } else {
                        self.set_status("layout_id_invalid", vec![], ToastKind::Warning);
                    }
                    self.text_focus = None;
                }
                TextFocus::HibernateSize => self.commit_hibernate_size(cx),
            }
            cx.notify();
            return;
        }
        if key == "backspace" {
            if target == TextFocus::HibernateSize && self.hibernate_size_replace_on_input {
                self.text_buffer.clear();
                self.hibernate_size_replace_on_input = false;
            } else {
                self.text_buffer.pop();
            }
            if target == TextFocus::RgbHex {
                self.on_rgb_hex_edited();
            }
            cx.notify();
            return;
        }
        if ev.keystroke.modifiers.control
            || ev.keystroke.modifiers.platform
            || ev.keystroke.modifiers.alt
        {
            return;
        }
        let ch = ev.keystroke.key_char.clone().or_else(|| {
            if key.chars().count() == 1 {
                Some(key.to_string())
            } else {
                None
            }
        });
        if let Some(ch) = ch {
            if target == TextFocus::RgbHex {
                if self.text_buffer.len() < 16 {
                    self.text_buffer.push_str(&ch);
                    self.on_rgb_hex_edited();
                }
            } else if target == TextFocus::LayoutHwId {
                if ch.chars().all(|c| c.is_ascii_digit()) && self.text_buffer.len() < 3 {
                    self.text_buffer.push_str(&ch);
                }
            } else if target == TextFocus::HibernateSize {
                if ch.chars().all(|c| c.is_ascii_digit()) {
                    // First typed digit replaces the prefilled value instead of
                    // appending to it (typing "20gb" therefore yields 20).
                    if self.hibernate_size_replace_on_input {
                        self.text_buffer.clear();
                        self.hibernate_size_replace_on_input = false;
                    }
                    if self.text_buffer.len() < 7 {
                        self.text_buffer.push_str(&ch);
                    }
                }
            } else if self.text_buffer.chars().count() < 40 {
                self.text_buffer.push_str(&ch);
            }
            cx.notify();
        }
    }
    fn on_rgb_hex_edited(&mut self) {
        let s = self.text_buffer.trim().to_string();
        if valid_hex(&s) {
            let c = s.to_uppercase();
            let (h, sat, v) = hex_to_hsv(&c);
            self.rgb_hue = h;
            self.rgb_sat = sat;
            self.rgb_val = v;
            self.rgb_chosen_color = c;
            self.rgb_hex_invalid = false;
        } else {
            self.rgb_hex_invalid = true;
        }
    }
    fn begin_text(
        &mut self,
        target: TextFocus,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_focus = Some(target);
        self.text_buffer = initial;
        if target == TextFocus::RgbHex {
            self.rgb_hex_invalid = false;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
    fn commit_create_profile(&mut self, cx: &mut Context<Self>) {
        let name = self.text_buffer.trim().to_string();
        if name.is_empty() {
            self.set_status("profile_name_required", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self
            .cfg
            .profiles
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name))
        {
            self.set_status("err_duplicate_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        let mut p = self.profile_editor.clone();
        p.name = name;
        self.cfg.profiles.push(p);
        self.selected_profile = self.cfg.profiles.len() - 1;
        self.profile_editor = self.cfg.profiles[self.selected_profile].clone();
        self.text_buffer.clear();
        self.text_focus = None;
        self.set_status("profile_created", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn create_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_create_profile(cx);
    }
    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let name = self.text_buffer.trim().to_string();
        if name.is_empty() {
            self.set_status("err_empty_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self
            .cfg
            .profiles
            .iter()
            .enumerate()
            .any(|(i, p)| i != self.selected_profile && p.name.eq_ignore_ascii_case(&name))
        {
            self.set_status("err_duplicate_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if let Some(p) = self.cfg.profiles.get_mut(self.selected_profile) {
            let old = p.name.clone();
            p.name = name.clone();
            if self.cfg.active_profile.as_deref() == Some(old.as_str()) {
                self.cfg.active_profile = Some(name.clone());
            }
        }
        if let Some(p) = self.cfg.profiles.get(self.selected_profile) {
            self.profile_editor = p.clone();
        }
        self.text_focus = None;
        self.set_status("profile_renamed", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn duplicate_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let base = self
            .cfg
            .profiles
            .get(self.selected_profile)
            .cloned()
            .unwrap_or_else(|| self.cfg.profiles[0].clone());
        let mut n = format!("{}{}", base.name, self.tr("profile_copy_suffix"));
        let mut i = 2;
        while self.cfg.profiles.iter().any(|p| p.name == n) {
            n = format!("{}{} {i}", base.name, self.tr("profile_copy_suffix"));
            i += 1;
        }
        let mut p = base;
        p.name = n;
        self.cfg.profiles.push(p);
        self.selected_profile = self.cfg.profiles.len() - 1;
        self.profile_editor = self.cfg.profiles[self.selected_profile].clone();
        self.set_status("profile_duplicated", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn rename_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_rename(cx);
    }
    fn delete_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.cfg.profiles.len() <= 1 {
            self.set_status("err_profile_last", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self.selected_profile >= self.cfg.profiles.len() {
            return;
        }
        if self.cfg.active_profile.as_deref()
            == Some(self.cfg.profiles[self.selected_profile].name.as_str())
        {
            self.set_status("err_profile_active", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.cfg.profiles.remove(self.selected_profile);
        self.selected_profile = self.selected_profile.min(self.cfg.profiles.len() - 1);
        self.profile_editor = self.cfg.profiles[self.selected_profile].clone();
        self.set_status("profile_deleted", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn save_profile_edit(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.cfg.profiles.get_mut(self.selected_profile) {
            let old = p.name.clone();
            let new_name = self.profile_editor.name.trim().to_string();
            let final_name = if new_name.is_empty() {
                old.clone()
            } else {
                new_name
            };
            let mut ed = self.profile_editor.clone();
            ed.name = final_name.clone();
            *p = ed;
            if self.cfg.active_profile.as_deref() == Some(old.as_str()) {
                self.cfg.active_profile = Some(final_name);
            }
        }
        self.profile_editor = self.cfg.profiles[self.selected_profile].clone();
        self.set_status("profile_saved_msg", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn apply_selected_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.schedule(PendingOp::ApplyProfile(self.selected_profile), cx);
    }

    // ---- battery actions ----
    fn select_battery_profile(
        &mut self,
        p: BatteryProfile,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Selection is temporary UI state only: no persistence, no hardware write.
        self.battery_ui.select(p);
        self.status = None;
        cx.notify();
    }
    fn apply_battery_profile(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let p = self.battery_ui.selected;
        self.schedule(
            PendingOp::Hardware(HardwareRequest::SetBatteryProfile(p)),
            cx,
        );
    }
    fn restore_battery_default(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.battery_ui.select(BatteryProfile::HighCapacity);
        self.schedule(
            PendingOp::Hardware(HardwareRequest::SetBatteryProfile(
                BatteryProfile::HighCapacity,
            )),
            cx,
        );
    }

    // ---- performance ----
    fn toggle_turbo(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let next = if self.is_productive() && self.snapshot().turbo_known {
            !self.snapshot().turbo_enabled
        } else {
            !self.cfg.saved_turbo
        };
        // Persist only after the operation succeeds (not while consent is
        // pending or after a rejection/failure).
        self.schedule(PendingOp::Hardware(HardwareRequest::SetTurbo(next)), cx);
    }

    // ---- cooling actions ----
    fn select_fan_preset(
        &mut self,
        name: String,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = self
            .cfg
            .fan_profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
        {
            self.cfg.saved_fan_profile = Some(p.name.clone());
            self.cfg.saved_fan_mode = FanMode::NativeCurve;
            let gpu_temps = p.effective_gpu_temps();
            self.editor_name = p.name;
            self.editor_temps = p.temps;
            self.editor_gpu_temps = gpu_temps;
            self.editor_cpu = p.cpu_curve;
            self.editor_gpu = p.gpu_curve;
            self.editor_hyst_up = p.hysteresis_up;
            self.editor_hyst_down = p.hysteresis_down;
            self.editor_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
            self.editor_gpu_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
            self.editor_cpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
            self.editor_gpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
            self.show_fan_profile_dropdown = false;
            self.status = None;
            self.save_cfg();
            cx.notify();
        }
    }
    fn open_fan_profile_dialog(&mut self, _: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.show_fan_profile_dropdown = false;
        self.show_fan_profile_dialog = true;
        self.fan_rename_from = None;
        let name = self.editor_name.trim().to_string();
        let existing_custom = self
            .cfg
            .fan_profiles
            .iter()
            .find(|p| {
                p.name.eq_ignore_ascii_case(&name)
                    && !is_standard_fan_profile(&p.name)
                    && !is_internal_test_fan_profile(&p.name)
            });
        self.fan_save_power_profile = existing_custom
            .map(|p| p.effective_linked_power_profile())
            .unwrap_or(UbuntuPowerMode::Balanced);
        self.text_buffer = if name.is_empty()
            || is_standard_fan_profile(&name)
            || is_internal_test_fan_profile(&name)
        {
            String::new()
        } else {
            name
        };
        self.text_focus = Some(TextFocus::FanSaveName);
        w.focus(&self.focus_handle, cx);
        self.status = None;
        cx.notify();
    }
    fn close_fan_profile_dialog(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_fan_profile_dialog = false;
        self.fan_rename_from = None;
        self.fan_save_power_profile = UbuntuPowerMode::Balanced;
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    fn commit_save_fan_profile(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = self.curve_validation_error() {
            self.set_status(
                "fan_curve_invalid",
                vec![t(self.lang(), e).to_string()],
                ToastKind::Warning,
            );
            cx.notify();
            return;
        }
        let name = self.text_buffer.trim().to_string();
        if name.is_empty() {
            self.set_status("fan_profile_name_required", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if is_standard_fan_profile(&name) || is_internal_test_fan_profile(&name) {
            self.set_status("fan_profile_standard_protected", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        let p = FanProfile {
            name: name.clone(),
            temps: self.editor_temps,
            gpu_temps: Some(self.editor_gpu_temps),
            cpu_curve: self.editor_cpu,
            gpu_curve: self.editor_gpu,
            hysteresis_up: self.editor_hyst_up,
            hysteresis_down: self.editor_hyst_down,
            linked_power_profile: Some(self.fan_save_power_profile),
        };
        if let Some(existing) = self
            .cfg
            .fan_profiles
            .iter_mut()
            .find(|x| x.name.eq_ignore_ascii_case(&name))
        {
            *existing = p;
        } else {
            self.cfg.fan_profiles.push(p);
        }
        self.editor_name = name.clone();
        self.cfg.saved_fan_profile = Some(name.clone());
        self.cfg.saved_fan_mode = FanMode::NativeCurve;
        self.set_status("curve_saved_named", vec![name], ToastKind::Success);
        self.text_buffer.clear();
        self.text_focus = None;
        self.fan_rename_from = None;
        self.show_fan_profile_dialog = false;
        self.save_cfg();
        cx.notify();
    }
    fn fan_rename_start(
        &mut self,
        name: String,
        _: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_standard_fan_profile(&name) || is_internal_test_fan_profile(&name) {
            self.set_status("fan_profile_standard_protected", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.fan_rename_from = Some(name.clone());
        self.begin_text(TextFocus::FanRenameName, name, w, cx);
    }
    fn cancel_fan_rename(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.fan_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    fn commit_rename_fan_profile(&mut self, cx: &mut Context<Self>) {
        let Some(old) = self.fan_rename_from.clone() else {
            self.text_focus = None;
            return;
        };
        if is_standard_fan_profile(&old) {
            self.fan_rename_from = None;
            self.text_focus = None;
            self.set_status("fan_profile_standard_protected", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        let new_name = self.text_buffer.trim().to_string();
        if new_name.is_empty() {
            self.set_status("fan_profile_name_required", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if is_standard_fan_profile(&new_name) || is_internal_test_fan_profile(&new_name) {
            self.set_status("fan_profile_standard_protected", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self
            .cfg
            .fan_profiles
            .iter()
            .any(|p| p.name != old && p.name.eq_ignore_ascii_case(&new_name))
        {
            self.set_status("fan_profile_name_exists", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if let Some(p) = self.cfg.fan_profiles.iter_mut().find(|p| p.name == old) {
            p.name = new_name.clone();
        }
        if self.editor_name == old {
            self.editor_name = new_name.clone();
        }
        if self.cfg.saved_fan_profile.as_deref() == Some(old.as_str()) {
            self.cfg.saved_fan_profile = Some(new_name);
        }
        self.fan_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        self.set_status("fan_profile_renamed", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn fan_delete_profile(
        &mut self,
        name: String,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_standard_fan_profile(&name) || is_internal_test_fan_profile(&name) {
            self.set_status("fan_profile_standard_protected", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.cfg.fan_profiles.retain(|p| p.name != name);
        if self.editor_name == name {
            self.editor_name.clear();
        }
        if self.cfg.saved_fan_profile.as_deref() == Some(name.as_str()) {
            self.cfg.saved_fan_profile = None;
        }
        if self.fan_rename_from.as_deref() == Some(name.as_str()) {
            self.fan_rename_from = None;
            self.text_focus = None;
            self.text_buffer.clear();
        }
        self.set_status("fan_profile_deleted", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn curve_validation_error(&self) -> Option<&'static str> {
        if let Err(e) = crate::fan_curve::validate_cpu_temps(&self.editor_temps) {
            return Some(e);
        }
        if let Err(e) = crate::fan_curve::validate_gpu_temps(&self.editor_gpu_temps) {
            return Some(e);
        }
        if self.is_productive() {
            return crate::fan_curve::validate_productive_curves(
                &self.editor_cpu,
                &self.editor_gpu,
            )
            .err();
        }
        curve_validation(&self.editor_temps, &self.editor_cpu)
            .err()
            .or_else(|| curve_validation_gpu(&self.editor_gpu_temps, &self.editor_gpu).err())
    }
    fn apply_curve(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(e) = self.curve_validation_error() {
            self.set_status(
                "fan_curve_invalid",
                vec![t(self.lang(), e).to_string()],
                ToastKind::Warning,
            );
            cx.notify();
            return;
        }
        let editor_profile = FanProfile {
            name: self.editor_name.clone(),
            temps: self.editor_temps,
            gpu_temps: Some(self.editor_gpu_temps),
            cpu_curve: self.editor_cpu,
            gpu_curve: self.editor_gpu,
            hysteresis_up: self.editor_hyst_up,
            hysteresis_down: self.editor_hyst_down,
            linked_power_profile: Some(self.editor_linked_power_mode()),
        };
        let resolved_name = resolve_apply_profile_name(
            &self.editor_name,
            &editor_profile,
            &self.cfg.fan_profiles,
        );
        let name = Some(if self.is_productive() {
            resolved_name.unwrap_or_else(|| crate::fan_curve::CUSTOM_PROFILE_ID.to_string())
        } else {
            resolved_name.unwrap_or_else(|| "Custom".to_string())
        });
        let req = HardwareRequest::ApplyFan {
            mode: FanMode::NativeCurve,
            profile_name: name,
            temps: self.editor_temps,
            gpu_temps: self.editor_gpu_temps,
            cpu_curve: self.editor_cpu,
            gpu_curve: self.editor_gpu,
        };
        self.schedule(PendingOp::Hardware(req), cx);
    }
    fn restore_fan_automatic(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.restore_fan_automatic_inner(cx);
    }
    fn restore_fan_automatic_inner(&mut self, cx: &mut Context<Self>) {
        // Persist only after confirmed success; rejecting consent must not
        // mark Firmware Automatic as saved/applied.
        self.schedule(
            PendingOp::Hardware(HardwareRequest::RestoreFanAutomatic),
            cx,
        );
    }
    fn toggle_fan_boost(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_fan_boost_inner(cx);
    }

    fn toggle_fan_boost_inner(&mut self, cx: &mut Context<Self>) {
        let (known, active, enabled) = self.tray_fan_boost_state();
        if !known || !enabled {
            return;
        }
        // Never optimistically flip the UI/tray: both reflect the confirmed
        // kernel hardware status; the helper/service returns actual state.
        self.schedule(
            PendingOp::Hardware(HardwareRequest::SetFanBoost(!active)),
            cx,
        );
        self.sync_tray_labels();
    }

    /// Tray Fan Boost click while the main window exists. Uses the same
    /// central consent/safety gate and qualified helper path as the GUI.
    pub fn handle_tray_fan_boost(&mut self, cx: &mut Context<Self>) {
        self.toggle_fan_boost_inner(cx);
    }

    /// Tray Fan Boost click while the window is closed to the tray but the
    /// existing central app state/tick loop is kept alive. Returns false only
    /// when the main window is required to show the hardware-consent dialog.
    pub fn try_handle_tray_fan_boost_hidden(&mut self, cx: &mut Context<Self>) -> bool {
        let (known, _, enabled) = self.tray_fan_boost_state();
        if !known || !enabled {
            return true;
        }
        if self.is_productive()
            && !consent_version_valid(
                self.cfg.productive_consent_version.as_deref(),
                PRODUCTIVE_CONSENT_VERSION,
            )
        {
            return false;
        }
        self.toggle_fan_boost_inner(cx);
        true
    }
    fn cycle_active_curve(
        &mut self,
        scope: ActiveScope,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_curve = scope;
        cx.notify();
    }
    fn reset_editor_curve(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.editor_temps = CURVE_TEMPS;
        self.editor_gpu_temps = CURVE_GPU_TEMPS;
        self.editor_cpu = [25, 30, 38, 50, 68, 100];
        self.editor_gpu = [25, 28, 35, 47, 65, 100];
        self.editor_hyst_up = 3;
        self.editor_hyst_down = 2;
        self.status = None;
        cx.notify();
    }
    fn start_curve_drag(
        &mut self,
        point: usize,
        ev: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let temps = self.editor_temps;
        let curve = if self.active_curve == ActiveScope::Cpu {
            self.editor_cpu
        } else {
            self.editor_gpu
        };
        if point == 0 {
            self.drag = None;
            cx.notify();
            return;
        }
        if point < 6 {
            self.drag = Some(CurveDrag {
                point,
                start_x: f32::from(ev.position.x),
                start_y: f32::from(ev.position.y),
                init_temp: temps[point],
                init_duty: curve[point],
            });
            cx.notify();
        }
    }
    fn on_curve_drag_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        let dx = f32::from(ev.position.x) - drag.start_x;
        let dy = f32::from(ev.position.y) - drag.start_y;
        // Chart plot width 680 px corresponds to 80 °C range; height 230 px corresponds to 100 %.
        let dt = (dx / 540.0 * 80.0).round() as i32;
        let dd = (-dy / 214.0 * 100.0).round() as i32;
        let i = drag.point;
        if i == 0 {
            // First point stays anchored for both CPU and GPU curves.
            self.editor_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
            self.editor_gpu_temps[0] = crate::fan_curve::ANCHOR_TEMP_C;
            self.editor_cpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
            self.editor_gpu[0] = crate::fan_curve::ANCHOR_DUTY_PCT;
            self.status = None;
            cx.notify();
            return;
        }
        let (temps, max_end) = match self.active_curve {
            ActiveScope::Cpu => (&mut self.editor_temps, crate::fan_curve::MAX_CPU_END_TEMP_C),
            ActiveScope::Gpu => (
                &mut self.editor_gpu_temps,
                crate::fan_curve::MAX_GPU_END_TEMP_C,
            ),
        };
        let min_t = temps[i - 1] as i32 + crate::fan_curve::MIN_POINT_GAP_C as i32;
        let max_t = if i == 5 {
            max_end as i32
        } else {
            temps[i + 1] as i32 - crate::fan_curve::MIN_POINT_GAP_C as i32
        };
        if min_t <= max_t {
            temps[i] = (drag.init_temp as i32 + dt).clamp(min_t, max_t) as u8;
        }
        // The vertical position of the last point is locked at 100%; its
        // horizontal position remains editable within the per-channel limit.
        let duty = if i == 5 {
            crate::fan_curve::END_DUTY_PCT
        } else {
            (drag.init_duty as i32 + dd).clamp(crate::fan_curve::MIN_DUTY_PCT as i32, 100) as u8
        };
        match self.active_curve {
            ActiveScope::Cpu => self.editor_cpu[i] = duty,
            ActiveScope::Gpu => self.editor_gpu[i] = duty,
        }
        self.status = None;
        cx.notify();
    }
    fn end_curve_drag(&mut self, _ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }
    // ---- RGB actions ----
    fn click_key(&mut self, id: String, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let per_key = self.rgb_preview.effect == RgbEffect::UserMode
            || (self.rgb_preview.effect == RgbEffect::Music
                && self.rgb_preview.music_color_mode == MusicColorMode::Custom);
        if !per_key {
            self.set_status(
                if self.is_productive() {
                    "rgb_status_effect_productive"
                } else {
                    "rgb_status_effect"
                },
                vec![],
                ToastKind::Info,
            );
            cx.notify();
            return;
        }
        let chosen = self.rgb_chosen_color.to_uppercase();
        if !valid_hex(&chosen) {
            self.set_status("err_invalid_hex", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        let music_custom = self.rgb_preview.effect == RgbEffect::Music;
        let current = if music_custom {
            self.rgb_preview
                .music_custom_colors
                .get(&id)
                .cloned()
                .unwrap_or_else(|| "#000000".into())
        } else {
            self.rgb_preview
                .colors
                .get(&id)
                .cloned()
                .unwrap_or_else(|| "#000000".into())
        };
        let (new_color, turned_off) = if current.eq_ignore_ascii_case(&chosen) {
            ("#000000".to_string(), true)
        } else {
            (chosen.clone(), false)
        };
        if music_custom {
            self.rgb_preview
                .music_custom_colors
                .insert(id.clone(), new_color.clone());
        } else {
            self.rgb_preview
                .colors
                .insert(id.clone(), new_color.clone());
        }
        // Direct painting clears any previous group selection so "Apply color"
        // sends the painted per-key map instead of overwriting selected keys.
        self.selected_keys.clear();
        if music_custom {
            if self.rgb_preview.music_color_mode == MusicColorMode::Custom {
                self.ensure_music_custom_colors();
            }
            self.sync_music_shared();
        }
        self.persist_last_rgb_preview();
        if turned_off {
            self.set_status("rgb_status_key_off", vec![id], ToastKind::Info);
        } else {
            self.set_status(
                "rgb_status_key_painted",
                vec![id, new_color],
                ToastKind::Success,
            );
        }
        cx.notify();
    }
    fn rgb_group(
        &mut self,
        ids: Vec<String>,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_keys.clear();
        for id in ids {
            self.selected_keys.insert(id);
        }
        cx.notify();
    }
    fn rgb_group_wasd(&mut self, ev: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.rgb_group(
            ["KeyW", "KeyA", "KeyS", "KeyD"]
                .into_iter()
                .map(String::from)
                .collect(),
            ev,
            w,
            cx,
        );
    }
    fn rgb_group_arrows(&mut self, ev: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.rgb_group(
            KEYS.iter()
                .filter(|k| k.id.starts_with("Arrow"))
                .map(|k| k.id.to_string())
                .collect(),
            ev,
            w,
            cx,
        );
    }
    fn rgb_group_numpad(&mut self, ev: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.rgb_group(
            KEYS.iter()
                .filter(|k| k.id.starts_with("Numpad") || k.id == "NumLock")
                .map(|k| k.id.to_string())
                .collect(),
            ev,
            w,
            cx,
        );
    }
    fn rgb_group_all(&mut self, ev: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.rgb_group(KEYS.iter().map(|k| k.id.to_string()).collect(), ev, w, cx);
    }
    fn rgb_clear(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.selected_keys.clear();
        cx.notify();
    }
    fn rgb_choose_color(&mut self, color: &str) {
        let c = color.to_uppercase();
        if valid_hex(&c) {
            let (h, s, v) = hex_to_hsv(&c);
            self.rgb_hue = h;
            self.rgb_sat = s;
            self.rgb_val = v;
        }
        self.rgb_chosen_color = c.clone();
        self.text_buffer = c;
        self.rgb_hex_invalid = false;
    }
    fn rgb_level_update(&mut self, idx: u8, xpos: f32, cx: &mut Context<Self>) {
        let (x0, w) = self.rgb_level_geom.borrow()[idx as usize];
        if w <= 1.0 {
            return;
        }
        let frac = ((xpos - x0) / w).clamp(0.0, 1.0);
        let step = (frac * 4.0).round() as u8;
        match idx {
            0 => self.rgb_preview.brightness_level = step.min(4),
            1 => self.rgb_preview.speed_level = step.min(4) + 1,
            _ => return,
        }
        self.rgb_lighting_changed(cx);
        cx.notify();
    }
    fn rgb_level_down(
        &mut self,
        idx: u8,
        ev: &MouseDownEvent,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rgb_level_drag = Some(idx);
        self.rgb_level_update(idx, f32::from(ev.position.x), cx);
    }
    fn rgb_level_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(idx) = self.rgb_level_drag {
            self.rgb_level_update(idx, f32::from(ev.position.x), cx);
        }
    }
    fn rgb_level_up(&mut self, _ev: &MouseUpEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if self.rgb_level_drag.take().is_some() {
            self.rgb_lighting_changed(cx);
        }
    }
    fn rgb_slider_set(&mut self, idx: u8, frac: f32, cx: &mut Context<Self>) {
        let frac = frac.clamp(0.0, 1.0);
        match idx {
            0 => self.rgb_hue = frac * 359.999,
            1 => self.rgb_sat = frac,
            2 => self.rgb_val = frac,
            _ => return,
        }
        let hex = hsv_to_hex(self.rgb_hue, self.rgb_sat, self.rgb_val);
        self.rgb_chosen_color = hex.clone();
        self.text_buffer = hex;
        self.rgb_hex_invalid = false;
        let _ = self.rgb_preview_color_silent(cx);
        cx.notify();
    }
    fn rgb_slot_color(&self, i: usize) -> String {
        match self.rgb_preview.effect {
            RgbEffect::Single => self.rgb_preview.global_color.clone(),
            RgbEffect::Music => self
                .rgb_preview
                .music_colors
                .get(i)
                .cloned()
                .unwrap_or_else(|| self.rgb_preview.global_color.clone()),
            RgbEffect::Gaming => self
                .rgb_preview
                .gaming_colors
                .get(i)
                .cloned()
                .unwrap_or_else(|| "#000000".into()),
            RgbEffect::Breathing => self.rgb_preview.global_color.clone(),
            RgbEffect::Wave
            | RgbEffect::Reactive
            | RgbEffect::Ripple
            | RgbEffect::Raindrop
            | RgbEffect::Marquee
            | RgbEffect::Spark
            | RgbEffect::Aurora => self
                .rgb_preview
                .reactive_slots
                .get(i)
                .cloned()
                .unwrap_or_else(|| self.rgb_preview.global_color.clone()),
            _ => self.rgb_preview.global_color.clone(),
        }
    }
    fn rgb_select_slot(
        &mut self,
        i: usize,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rgb_slot = Some(i);
        let c = self.rgb_slot_color(i);
        self.rgb_choose_color(&c);
        cx.notify();
    }
    fn set_effect(
        &mut self,
        effect: RgbEffect,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if effect != self.rgb_preview.effect {
            if effect == RgbEffect::Music && self.rgb_preview.effect != RgbEffect::Music {
                let previous = self.rgb_preview.clone();
                self.rgb_music_restore = Some(previous.clone());
                self.cfg.last_non_music_rgb_preview = Some(previous);
            }
            if self.rgb_preview.effect == RgbEffect::Music
                && effect != RgbEffect::Music
                && (self.rgb_music_running || self.rgb_music_thread.is_some())
            {
                self.clear_music_resume_after_boot();
                self.rgb_music_request_stop(true);
                self.set_status("music_stopped", vec![], ToastKind::Info);
            }
        }
        self.rgb_preview.effect = effect;
        match effect {
            RgbEffect::UserMode => {
                if let Some(id) = self.selected_keys.iter().next() {
                    if let Some(c) = self.rgb_preview.colors.get(id).cloned() {
                        self.rgb_choose_color(&c);
                    }
                }
            }
            RgbEffect::Rainbow => {
                self.rgb_slot = None;
                self.rgb_choose_color(&self.rgb_preview.global_color.clone());
            }
            RgbEffect::Music => {
                self.rgb_slot = Some(0);
                if self.rgb_preview.music_color_mode == MusicColorMode::Custom {
                    self.ensure_music_custom_colors();
                }
                self.sync_music_shared();
                let c = self.rgb_preview.music_colors[0].clone();
                self.rgb_choose_color(&c);
            }
            RgbEffect::Breathing => {
                self.rgb_preview.reactive_slots =
                    std::array::from_fn(|_| self.rgb_preview.global_color.clone());
                self.rgb_slot = Some(0);
                let c = self.rgb_preview.global_color.clone();
                self.rgb_choose_color(&c);
            }
            _ => {
                self.rgb_slot = Some(0);
                let c = self.rgb_slot_color(0);
                self.rgb_choose_color(&c);
            }
        }
        match effect.direction_options() {
            DirectionKind::None => self.rgb_preview.direction = Direction::Right,
            DirectionKind::Wave => {
                if !matches!(
                    self.rgb_preview.direction,
                    Direction::Right | Direction::Left | Direction::Up | Direction::Down
                ) {
                    self.rgb_preview.direction = Direction::Right;
                }
            }
            DirectionKind::HandMode => {
                if !matches!(self.rgb_preview.direction, Direction::X | Direction::Hand) {
                    self.rgb_preview.direction = Direction::X;
                }
            }
        }
        self.set_status(
            if self.is_productive() {
                "rgb_status_effect_productive"
            } else {
                "rgb_status_effect"
            },
            vec![],
            ToastKind::Info,
        );
        self.persist_last_rgb_preview();
        if effect == RgbEffect::Music {
            self.sync_music_shared();
        }
        cx.notify();
    }
    fn set_rgb_direction(
        &mut self,
        dir: Direction,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rgb_preview.direction = dir;
        self.persist_last_rgb_preview();
        cx.notify();
    }
    fn toggle_rgb_power(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.rgb_preview.power = !self.rgb_preview.power;
        if !self.rgb_preview.power
            && self.rgb_preview.effect == RgbEffect::Music
            && (self.rgb_music_running || self.rgb_music_thread.is_some())
        {
            self.clear_music_resume_after_boot();
            self.rgb_music_request_stop(true);
        }
        self.persist_last_rgb_preview();
        cx.notify();
    }
    fn rgb_lighting_changed(&mut self, cx: &mut Context<Self>) {
        self.persist_last_rgb_preview();
        cx.notify();
    }
    fn apply_rgb_color_preview(&mut self, cx: &mut Context<Self>) -> bool {
        self.apply_rgb_color_preview_impl(cx, true)
    }
    fn rgb_preview_color_silent(&mut self, cx: &mut Context<Self>) -> bool {
        self.apply_rgb_color_preview_impl(cx, false)
    }
    fn apply_rgb_color_preview_impl(&mut self, cx: &mut Context<Self>, notify: bool) -> bool {
        let color = self.rgb_chosen_color.to_uppercase();
        if !valid_hex(&color) {
            self.rgb_hex_invalid = true;
            self.set_status("err_invalid_hex", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        match self.rgb_preview.effect {
            RgbEffect::UserMode => {
                if !self.selected_keys.is_empty() {
                    let n = self.selected_keys.len();
                    for id in &self.selected_keys {
                        self.rgb_preview.colors.insert(id.clone(), color.clone());
                    }
                    if notify {
                        self.set_status(
                            "rgb_status_color_applied",
                            vec![color.clone(), n.to_string()],
                            ToastKind::Success,
                        );
                    }
                }
            }
            RgbEffect::Single | RgbEffect::Rainbow => {
                self.rgb_preview.global_color = color.clone();
                if notify {
                    self.set_status("rgb_status_color_global", vec![], ToastKind::Success);
                }
            }
            RgbEffect::Music => {
                if self.rgb_preview.music_color_mode == MusicColorMode::Custom {
                    if !self.selected_keys.is_empty() {
                        let n = self.selected_keys.len();
                        for id in &self.selected_keys {
                            self.rgb_preview
                                .music_custom_colors
                                .insert(id.clone(), color.clone());
                        }
                        self.sync_music_shared();
                        if notify {
                            self.set_status(
                                "rgb_status_color_applied",
                                vec![color.clone(), n.to_string()],
                                ToastKind::Success,
                            );
                        }
                    }
                } else {
                    let idx = self.rgb_slot.unwrap_or(0).min(2);
                    self.rgb_preview.music_colors[idx] = color.clone();
                    if idx == 0 {
                        self.rgb_preview.global_color = color.clone();
                    }
                    self.sync_music_shared();
                    if notify {
                        self.set_status(
                            "rgb_status_color_slot",
                            vec![color.clone(), (idx + 1).to_string()],
                            ToastKind::Success,
                        );
                    }
                }
            }
            RgbEffect::Breathing => {
                // One saved color for a pure on/off breathing pulse: keep the
                // palette monochrome so neither preview nor hardware cycles hues.
                self.rgb_preview.global_color = color.clone();
                self.rgb_preview.reactive_slots.fill(color.clone());
                if notify {
                    self.set_status("rgb_status_color_global", vec![], ToastKind::Success);
                }
            }
            RgbEffect::Gaming => {
                let idx = self.rgb_slot.unwrap_or(0).min(3);
                self.rgb_preview.gaming_colors[idx] = color.clone();
                if notify {
                    self.set_status(
                        "rgb_status_color_slot",
                        vec![color.clone(), (idx + 1).to_string()],
                        ToastKind::Success,
                    );
                }
            }
            _ => {
                let idx = self.rgb_slot.unwrap_or(0).min(6);
                self.rgb_preview.reactive_slots[idx] = color.clone();
                if idx == 0 {
                    self.rgb_preview.global_color = color.clone();
                }
                if notify {
                    self.set_status(
                        "rgb_status_color_slot",
                        vec![color.clone(), (idx + 1).to_string()],
                        ToastKind::Success,
                    );
                }
            }
        }
        self.persist_last_rgb_preview();
        cx.notify();
        true
    }
    fn rgb_reset(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.rgb_preview = self.rgb_lighting_baseline.clone();
        let effect = self.rgb_preview.effect;
        self.selected_keys.clear();
        self.rgb_slot = if matches!(effect, RgbEffect::Rainbow) {
            None
        } else {
            Some(0)
        };
        self.rgb_pending_summary = None;
        self.rgb_pending_config = None;
        let chosen = if effect == RgbEffect::Music {
            self.rgb_preview.music_colors[0].clone()
        } else {
            self.rgb_preview.global_color.clone()
        };
        self.rgb_choose_color(&chosen);
        if effect == RgbEffect::Music {
            if self.rgb_preview.music_color_mode == MusicColorMode::Custom {
                self.ensure_music_custom_colors();
            }
            self.sync_music_shared();
        } else if self.rgb_music_running || self.rgb_music_thread.is_some() {
            self.clear_music_resume_after_boot();
            self.rgb_music_request_stop(true);
        }
        self.persist_last_rgb_preview();
        self.set_status("rgb_status_reset", vec![], ToastKind::Info);
        cx.notify();
    }
    fn sync_music_shared(&self) {
        if let Ok(mut v) = self.rgb_music_viz.lock() {
            *v = self.rgb_preview.visualization;
        }
        if let Ok(mut c) = self.rgb_music_colors.lock() {
            *c = self.rgb_preview.music_colors.clone();
        }
        let grid = if self.rgb_preview.effect == RgbEffect::Music
            && self.rgb_preview.music_color_mode == MusicColorMode::Custom
        {
            Some(music_custom_grid(&self.rgb_preview.music_custom_colors))
        } else {
            None
        };
        if let Ok(mut g) = self.rgb_music_custom.lock() {
            *g = grid;
        }
    }
    fn ensure_music_custom_colors(&mut self) {
        for k in KEYS {
            let fallback = self
                .rgb_preview
                .colors
                .get(k.id)
                .cloned()
                .unwrap_or_else(|| "#000000".into());
            self.rgb_preview
                .music_custom_colors
                .entry(k.id.to_string())
                .or_insert(fallback);
        }
    }
    fn set_music_color_mode(
        &mut self,
        mode: MusicColorMode,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rgb_preview.effect != RgbEffect::Music {
            return;
        }
        self.rgb_preview.music_color_mode = mode;
        if mode == MusicColorMode::Custom {
            self.ensure_music_custom_colors();
        }
        self.sync_music_shared();
        self.persist_last_rgb_preview();
        cx.notify();
    }
    fn rgb_music_run_cleanup(&mut self) {
        self.rgb_music_running = false;
        self.rgb_music_stop = None;
        self.rgb_music_restore_flag = None;
    }
    fn rgb_music_request_stop(&mut self, restore: bool) {
        let had_session = self.rgb_music_stop.is_some()
            || self.rgb_music_thread.is_some()
            || self.rgb_music_running;
        if let Some(flag) = &self.rgb_music_restore_flag {
            flag.store(restore, Ordering::Relaxed);
        }
        if let Some(stop) = self.rgb_music_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        let pid = self.rgb_music_child_pid.swap(0, Ordering::Relaxed);
        if pid > 1 {
            rgb_music::kill_pid(pid as u32);
        }
        if let Some(handle) = self.rgb_music_thread.take() {
            let _ = handle.join();
        }
        self.rgb_music_running = false;
        self.rgb_music_restore_flag = None;
        if had_session && (self.rgb_inactivity.music_active || self.rgb_inactivity_monitor_key.is_some())
        {
            self.sync_rgb_inactivity_applied(false);
        }
    }
    fn rgb_music_start(&mut self, cx: &mut Context<Self>) {
        if self.rgb_preview.effect != RgbEffect::Music {
            return;
        }
        if !self.is_productive() {
            return;
        }
        if let Some(handle) = self.rgb_music_thread.take() {
            if handle.is_finished() {
                let _ = handle.join();
                self.rgb_music_run_cleanup();
            } else {
                self.rgb_music_thread = Some(handle);
                return;
            }
        }
        if self.rgb_music_running {
            return;
        }
        let _ = self.request_hardware_action(HardwareAction::RgbMusicStart, cx);
    }

    fn rgb_music_start_impl(&mut self, cx: &mut Context<Self>) -> bool {
        if self.rgb_preview.effect != RgbEffect::Music || !self.is_productive() {
            return false;
        }
        if self.rgb_inactivity_op_rx.is_some() || self.rgb_inactivity_deferred.is_some() {
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return false;
        }
        if self.rgb_music_running {
            return false;
        }
        if self
            .rgb_music_thread
            .as_ref()
            .is_some_and(|h| !h.is_finished())
        {
            return false;
        }
        if let Some(handle) = self.rgb_music_thread.take() {
            let _ = handle.join();
            self.rgb_music_run_cleanup();
        }
        if !productive::helper_present() {
            self.set_status("err_helper_required", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        let profile = self.rgb_preview.clone();
        let previous_non_music = self
            .rgb_music_restore
            .clone()
            .filter(|p| p.effect != RgbEffect::Music)
            .or_else(|| {
                self.cfg
                    .last_non_music_rgb_preview
                    .clone()
                    .filter(|p| p.effect != RgbEffect::Music)
            });
        let restore_is_fallback = previous_non_music.is_none();
        let restore_profile = previous_non_music.unwrap_or_else(|| {
            let mut off = RgbProfile::initial();
            off.power = false;
            off
        });
        let session_id = format!(
            "{}-{}",
            std::process::id(),
            MUSIC_SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let start_params = serde_json::json!({
            "profile": profile.name,
            "effect": "Music",
            "brightness_level": profile.brightness_level,
            "brightness_code": rgb_mapping::brightness_code(profile.brightness_level),
            "speed_level": profile.speed_level,
            "speed_code": rgb_mapping::speed_code(profile.speed_level),
            "direction": profile.direction,
            "music_colors": profile.music_colors,
            "visualization": match profile.visualization {
                MusicVisualization::Spectrum => "Spectrum",
                MusicVisualization::Volume => "Volume",
            },
            "explicit_audio_capture_permission": true,
            "session_id": session_id,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let restore_flag = Arc::new(AtomicBool::new(true));
        let child_pid = Arc::new(AtomicI32::new(0));
        self.sync_music_shared();
        let rt = self.rgb_music_runtime.clone();
        let viz_shared = self.rgb_music_viz.clone();
        let colors_shared = self.rgb_music_colors.clone();
        let custom_shared = self.rgb_music_custom.clone();
        let lang = self.lang();
        {
            let mut g = rt.lock().unwrap_or_else(|e| e.into_inner());
            *g = MusicRuntime {
                running: true,
                starting: true,
                version: g.version.wrapping_add(1),
                ..Default::default()
            };
            self.rgb_music_version = g.version;
        }
        self.rgb_pending_config = Some(profile.clone());
        self.rgb_music_running = true;
        self.rgb_music_stop = Some(stop.clone());
        self.rgb_music_restore_flag = Some(restore_flag.clone());
        self.rgb_music_child_pid = child_pid.clone();
        let stop2 = stop.clone();
        let restore_flag2 = restore_flag.clone();
        let child_pid2 = child_pid.clone();
        let rt2 = rt.clone();
        let handle = std::thread::spawn(move || {
            let mut start_attempted = false;
            let mut local_rows = 0u64;
            let mut local_frames = 0u64;
            let mut last_rms = 0.0f32;
            let mut last_bands = [0.0f32; 7];
            let mut last_levels = [0u8; 7];
            let res: Result<(), String> = (|| {
                start_attempted = true;
                productive::run_music_helper("music-start", start_params)
                    .map_err(|e| t(lang, e.key()).to_string())?;
                let mut capture = rgb_music::MusicCapture::open()?;
                child_pid2.store(capture.pid() as i32, Ordering::Relaxed);
                music_publish(&rt2, |s| {
                    s.starting = false;
                    s.running = true;
                });
                let analyzer = rgb_music::SpectrumAnalyzer::new();
                let mut spectrum = rgb_music::SpectrumVisualizer::new(&[]);
                let mut volume = rgb_music::RowVisualizer::new(&[]);
                let mut current_colors: Option<[[u8; 3]; 3]> = None;
                let mut current_custom: Option<[[[u8; 3]; 21]; 6]> = None;
                let period = Duration::from_millis(50);
                let mut next = Instant::now();
                let mut next_brightness_keepalive = Instant::now() + Duration::from_secs(15);
                while !stop2.load(Ordering::Relaxed) {
                    let now = Instant::now();
                    if now >= next_brightness_keepalive {
                        // The ITE controller's built-in key-idle off can drop
                        // brightness while Music owns the HID session. Refresh
                        // the session brightness without disturbing rows/audio.
                        let _ = productive::run_music_helper(
                            "music-keepalive",
                            serde_json::json!({"session_id": session_id}),
                        );
                        next_brightness_keepalive = now + Duration::from_secs(15);
                    }
                    if now < next {
                        let wait = (next - now).min(Duration::from_millis(15));
                        std::thread::sleep(wait);
                        continue;
                    }
                    next = Instant::now() + period;
                    let frame = match capture.read_frame(&analyzer, &stop2)? {
                        Some(f) => f,
                        None => break,
                    };
                    let hex_now = colors_shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let rgb_now = [
                        rgb_music::hex_to_rgb(&hex_now[0]),
                        rgb_music::hex_to_rgb(&hex_now[1]),
                        rgb_music::hex_to_rgb(&hex_now[2]),
                    ];
                    if current_colors != Some(rgb_now) {
                        spectrum.set_colors(&rgb_now);
                        volume.set_colors(&rgb_now);
                        current_colors = Some(rgb_now);
                    }
                    let custom_now = *custom_shared.lock().unwrap_or_else(|e| e.into_inner());
                    if current_custom != custom_now {
                        spectrum.set_custom_grid(custom_now);
                        volume.set_custom_grid(custom_now);
                        current_custom = custom_now;
                    }
                    let viz_now = *viz_shared.lock().unwrap_or_else(|e| e.into_inner());
                    let changed = match viz_now {
                        MusicVisualization::Spectrum => spectrum.render(&frame),
                        MusicVisualization::Volume => volume.render(frame.rms),
                    };
                    for (row, payload) in changed {
                        if stop2.load(Ordering::Relaxed) {
                            break;
                        }
                        let hex = rgb_music::payload_hex(&payload);
                        productive::run_music_helper(
                            "music-row",
                            serde_json::json!({
                                "row_index": row,
                                "payload_hex": hex,
                                "session_id": session_id
                            }),
                        )
                        .map_err(|e| t(lang, e.key()).to_string())?;
                        local_rows += 1;
                    }
                    local_frames += 1;
                    match viz_now {
                        MusicVisualization::Spectrum => {
                            last_rms = spectrum.last_rms;
                            last_bands = spectrum.last_bands;
                            last_levels = spectrum.last_levels;
                        }
                        MusicVisualization::Volume => {
                            last_rms = volume.last_rms;
                            last_bands = [0.0; 7];
                            last_levels = [volume.last_levels, 0, 0, 0, 0, 0, 0];
                        }
                    }
                    music_publish(&rt2, |s| {
                        s.rows_sent = local_rows;
                        s.frames = local_frames;
                        s.rms = last_rms;
                        s.bands = last_bands;
                        s.levels = last_levels;
                    });
                }
                drop(capture);
                child_pid2.store(0, Ordering::Relaxed);
                Ok(())
            })();
            if start_attempted {
                // Session-tagged stop: a stale worker must never kill a newer
                // Music backend or overwrite its row stream with the previous
                // effect. The helper applies the same guard to row/restore.
                let stop = productive::run_music_helper(
                    "music-stop",
                    serde_json::json!({"session_id": session_id}),
                );
                let stop_ignored = stop
                    .as_ref()
                    .ok()
                    .is_some_and(|v| {
                        v.get("result")
                            .and_then(|r| r.get("ignored"))
                            .or_else(|| v.get("ignored"))
                            .and_then(|x| x.as_str())
                            == Some("stale_music_session")
                    });
                if restore_flag2.load(Ordering::Relaxed) && !stop_ignored {
                    let restored_via_service = if productive::rgb_inactivity_service_available() {
                        productive::run_rgb_inactivity_command(
                            "rgb-inactivity-restore",
                            Duration::from_secs(25),
                        )
                        .is_ok()
                    } else {
                        false
                    };
                    if !restored_via_service && !productive::rgb_inactivity_service_available() {
                        // Authenticated helper fallback when the root service
                        // socket is unavailable. The synthetic off fallback
                        // must never replace the root boot snapshot.
                        let mut params = rgb_mapping::rgb_request_params(&restore_profile);
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert(
                                "music_restore_session_id".into(),
                                serde_json::json!(session_id),
                            );
                            if restore_is_fallback {
                                obj.insert(
                                    "preserve_applied_snapshot".into(),
                                    serde_json::json!(true),
                                );
                            }
                        }
                        let _ = productive::run_helper("rgb-apply", params);
                    }
                }
            }
            child_pid2.store(0, Ordering::Relaxed);
            let err = res.err();
            music_publish(&rt2, |s| {
                s.starting = false;
                s.running = false;
                s.finished = true;
                s.rows_sent = local_rows;
                s.frames = local_frames;
                s.rms = last_rms;
                s.bands = last_bands;
                s.levels = last_levels;
                s.error = err;
            });
        });
        self.rgb_music_thread = Some(handle);
        self.set_status("music_starting", vec![], ToastKind::Info);
        cx.notify();
        true
    }

    fn rgb_select_profile(
        &mut self,
        name: String,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = self
            .cfg
            .rgb_profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
        {
            if p.effect == RgbEffect::Music && self.rgb_preview.effect != RgbEffect::Music {
                let previous = self.rgb_preview.clone();
                self.rgb_music_restore = Some(previous.clone());
                self.cfg.last_non_music_rgb_preview = Some(previous);
            }
            if p.effect != RgbEffect::Music
                && (self.rgb_music_running || self.rgb_music_thread.is_some())
            {
                self.clear_music_resume_after_boot();
                self.rgb_music_request_stop(true);
            }
            self.rgb_preview = p;
            if self.rgb_preview.effect != RgbEffect::Music {
                self.cfg.last_non_music_rgb_preview = Some(self.rgb_preview.clone());
            }
            if self.rgb_preview.effect == RgbEffect::Music {
                if self.rgb_preview.music_color_mode == MusicColorMode::Custom {
                    self.ensure_music_custom_colors();
                }
                self.sync_music_shared();
            }
            self.rgb_lighting_baseline = self.rgb_preview.clone();
            self.cfg.active_rgb_profile = name;
            self.cfg.last_rgb_preview = Some(self.rgb_preview.clone());
            self.rgb_choose_color(&self.rgb_preview.global_color.clone());
            self.set_status("rgb_profile_loaded", vec![], ToastKind::Info);
            self.save_cfg();
            cx.notify();
        }
    }
    fn commit_save_rgb_profile(&mut self, cx: &mut Context<Self>) {
        let name = self.text_buffer.trim().to_string();
        if name.is_empty() {
            self.set_status("err_empty_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.rgb_preview.name = name.clone();
        self.cfg.active_rgb_profile = name.clone();
        if let Some(existing) = self
            .cfg
            .rgb_profiles
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name))
        {
            *existing = self.rgb_preview.clone();
        } else {
            self.cfg.rgb_profiles.push(self.rgb_preview.clone());
        }
        self.rgb_lighting_baseline = self.rgb_preview.clone();
        if self.rgb_preview.effect != RgbEffect::Music {
            self.cfg.last_non_music_rgb_preview = Some(self.rgb_preview.clone());
        }
        self.cfg.last_rgb_preview = Some(self.rgb_preview.clone());
        self.show_rgb_profile_manager = false;
        self.rgb_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        self.set_status("curve_saved_named", vec![name], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn rgb_rename_start(
        &mut self,
        name: String,
        _: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rgb_rename_from = Some(name.clone());
        self.begin_text(TextFocus::RgbRenameName, name, w, cx);
    }
    fn cancel_rgb_rename(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.rgb_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    fn commit_rename_rgb_profile(&mut self, cx: &mut Context<Self>) {
        let Some(old) = self.rgb_rename_from.clone() else {
            self.text_focus = None;
            return;
        };
        let new_name = self.text_buffer.trim().to_string();
        if new_name.is_empty() {
            self.set_status("err_empty_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self
            .cfg
            .rgb_profiles
            .iter()
            .any(|p| p.name != old && p.name.eq_ignore_ascii_case(&new_name))
        {
            self.set_status("err_duplicate_name", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if let Some(p) = self.cfg.rgb_profiles.iter_mut().find(|p| p.name == old) {
            p.name = new_name.clone();
        }
        if self.cfg.active_rgb_profile == old {
            self.cfg.active_rgb_profile = new_name.clone();
        }
        if self.rgb_preview.name == old {
            self.rgb_preview.name = new_name;
        }
        self.rgb_rename_from = None;
        self.text_focus = None;
        self.text_buffer.clear();
        self.set_status("rgb_profile_renamed", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn rgb_delete_profile(
        &mut self,
        name: String,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cfg.rgb_profiles.len() <= 1 {
            self.set_status("rgb_err_last_profile", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        self.cfg.rgb_profiles.retain(|p| p.name != name);
        if self.cfg.active_rgb_profile == name {
            self.cfg.active_rgb_profile = String::new();
        }
        if self.rgb_preview.name == name {
            self.rgb_preview.name.clear();
        }
        if self.rgb_rename_from.as_deref() == Some(name.as_str()) {
            self.rgb_rename_from = None;
            self.text_focus = None;
            self.text_buffer.clear();
        }
        self.set_status("rgb_profile_deleted", vec![], ToastKind::Success);
        self.save_cfg();
        cx.notify();
    }
    fn rgb_apply_backend(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.rgb_hex_invalid {
            self.set_status("err_invalid_hex", vec![], ToastKind::Warning);
            cx.notify();
            return;
        }
        if self.is_productive() {
            if self.rgb_preview.effect == RgbEffect::Music {
                self.persist_last_rgb_preview();
                self.rgb_music_start(cx);
                return;
            }
            if self.rgb_music_running || self.rgb_music_thread.is_some() {
                self.clear_music_resume_after_boot();
                self.rgb_music_request_stop(true);
            }
        }
        self.persist_last_rgb_preview();
        let req = HardwareRequest::ApplyRgb {
            profile: self.rgb_preview.name.clone(),
            effect: self.rgb_preview.effect,
            use_preview: true,
        };
        let summary = format!(
            "{} · {} · {}%",
            self.rgb_preview.name,
            self.rgb_preview.effect.name(),
            (self.rgb_preview.brightness_level + 1) * 20
        );
        if self.is_productive() {
            self.rgb_pending_summary = Some(summary.clone());
            self.rgb_pending_config = Some(self.rgb_preview.clone());
        }
        let started = self.schedule(PendingOp::Hardware(req), cx);
        if self.is_productive() {
            if !started && !self.show_prod_consent {
                // Blocked for a non-consent reason: do not leave a requested
                // presentation or pending RGB metadata behind.
                self.rgb_pending_summary = None;
                self.rgb_pending_config = None;
            }
        } else if started {
            self.rgb_pending_summary = None;
            self.rgb_applied_summary = summary;
        }
    }
    fn toggle_rgb_animation(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.rgb_preview_animate = !self.rgb_preview_animate;
        cx.notify();
    }
    fn toggle_rgb_mapping(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_rgb_mapping = !self.show_rgb_mapping;
        cx.notify();
    }
    fn commit_layout_name(&mut self, cx: &mut Context<Self>) {
        let v = self.text_buffer.trim().to_string();
        if !v.is_empty() {
            self.layout_name = v;
        }
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    fn commit_layout_label(&mut self, cx: &mut Context<Self>) {
        let v = self.text_buffer.trim().to_string();
        if v.is_empty() {
            self.layout_labels.remove(&self.layout_scan_id);
        } else {
            self.layout_labels.insert(self.layout_scan_id, v);
            self.layout_unmapped.remove(&self.layout_scan_id);
        }
        self.text_focus = None;
        self.text_buffer.clear();
        self.set_status(
            "layout_label_saved",
            vec![self.layout_scan_id.to_string()],
            ToastKind::Success,
        );
        cx.notify();
    }
    fn toggle_layout_unmapped(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let id = self.layout_scan_id;
        if self.layout_unmapped.contains(&id) {
            self.layout_unmapped.remove(&id);
        } else {
            self.layout_unmapped.insert(id);
            self.layout_labels.remove(&id);
        }
        self.text_focus = None;
        self.text_buffer.clear();
        cx.notify();
    }
    fn toggle_layout_details(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_layout_details = !self.show_layout_details;
        cx.notify();
    }
    fn rgb_layout_step(
        &mut self,
        delta: i16,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_focus == Some(TextFocus::LayoutLabel) {
            self.commit_layout_label(cx);
        } else if self.text_focus == Some(TextFocus::LayoutHwId) {
            if let Ok(v) = self.text_buffer.trim().parse::<u8>() {
                if v < 126 {
                    self.layout_scan_id = v;
                }
            }
            self.text_focus = None;
            self.text_buffer.clear();
        } else if self.text_focus == Some(TextFocus::LayoutName) {
            self.commit_layout_name(cx);
        }
        let next = (self.layout_scan_id as i16 + delta).clamp(0, 125) as u8;
        self.layout_scan_id = next;
        cx.notify();
    }
    fn rgb_layout_begin_id(&mut self, _: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        let init = self.layout_scan_id.to_string();
        self.begin_text(TextFocus::LayoutHwId, init, w, cx);
    }
    fn rgb_layout_begin_label(&mut self, _: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        let init = self
            .layout_labels
            .get(&self.layout_scan_id)
            .cloned()
            .unwrap_or_default();
        self.begin_text(TextFocus::LayoutLabel, init, w, cx);
    }
    fn rgb_layout_begin_name(&mut self, _: &ClickEvent, w: &mut Window, cx: &mut Context<Self>) {
        let init = self.layout_name.clone();
        self.begin_text(TextFocus::LayoutName, init, w, cx);
    }
    fn rgb_layout_light(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_productive() {
            self.set_status("layout_scan_productive_only", vec![], ToastKind::Info);
            cx.notify();
            return;
        }
        self.schedule(
            PendingOp::Hardware(HardwareRequest::RgbTestSlot {
                hardware_id: self.layout_scan_id,
            }),
            cx,
        );
    }
    fn rgb_layout_export(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut entries = Vec::new();
        for hw in 0..126u8 {
            let default_ui = rgb_mapping::ui_id_for_hardware(hw);
            entries.push(serde_json::json!({
                "hardware_id": hw,
                "active_in_verified_table": rgb_mapping::ACTIVE_PHYSICAL_KEYS.contains(&hw),
                "default_ui_id_de_iso": default_ui,
                "unmapped_keine_funktion": rgb_mapping::UNMAPPED_ACTIVE_PHYSICAL_KEYS.contains(&hw),
                "inactive_position": rgb_mapping::INACTIVE_PHYSICAL_IDS.contains(&hw),
                "padding": rgb_mapping::PADDING_PHYSICAL_IDS.contains(&hw),
                "user_label": self.layout_labels.get(&hw).cloned(),
                "user_marked_no_function": self.layout_unmapped.contains(&hw),
            }));
        }
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let data = serde_json::json!({
            "schema": "lcc-layout-mapping-proposal-v1",
            "exported_unix_s": now_unix,
            "base_layout": "de-DE German ISO 102-key",
            "user_layout_name": self.layout_name.trim(),
            "mapping_version": "rgb_native_protocol_physical_key_ids_v1",
            "note": "User-scanned hardware-ID mapping proposal. Light individual hardware IDs on the keyboard to identify physical keys, record labels, then send this file to the maintainer for a future layout integration.",
            "user_label_count": self.layout_labels.len(),
            "entries": entries,
        });
        match serde_json::to_string_pretty(&data)
            .map_err(|e| e.to_string())
            .and_then(|j| config::write_export("layout-mapping-proposal.json", &j))
        {
            Ok(path) => {
                self.last_export_path = Some(path.clone());
                self.set_status(
                    "layout_exported",
                    vec![path.display().to_string()],
                    ToastKind::Success,
                );
            }
            Err(e) => self.set_status("operation_failed", vec![e], ToastKind::Error),
        }
        cx.notify();
    }
    // ---- settings actions ----
    fn set_language(
        &mut self,
        lang: Language,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cfg.language = lang;
        self.save_cfg();
        self.sync_tray_labels();
        cx.notify();
    }
    fn toggle_start_login(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.start_at_login = !self.cfg.start_at_login;
        if let Err(e) = crate::autostart::set_enabled(self.cfg.start_at_login) {
            self.error_log(&format!("autostart toggle failed: {e}"));
            self.set_status("autostart_failed", vec![e], ToastKind::Warning);
        }
        self.save_cfg();
        cx.notify();
    }
    fn toggle_close_to_tray(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.close_to_tray = !self.cfg.close_to_tray;
        self.save_cfg();
        cx.notify();
    }
    fn toggle_minimize_to_tray(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.minimize_to_tray = !self.cfg.minimize_to_tray;
        self.save_cfg();
        cx.notify();
    }
    fn toggle_show_tray_icon(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.show_tray_icon = !self.cfg.show_tray_icon;
        if let Some(tray) = &self.tray {
            tray.set_visible(self.cfg.show_tray_icon);
        }
        self.save_cfg();
        cx.notify();
    }
    fn set_temp_unit(
        &mut self,
        unit: TemperatureUnit,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cfg.temperature_unit = unit;
        self.save_cfg();
        cx.notify();
    }
    fn toggle_persist_boot(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let next = !self.cfg.persist_fan_after_boot;
        if !self.is_productive() {
            self.cfg.persist_fan_after_boot = next;
            self.save_cfg();
            cx.notify();
            return;
        }
        if self.pending.is_some() || self.prod_op_rx.is_some() {
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return;
        }
        // Explicit opt-in preference stored by the root fan service; routed
        // through the central consent/safety gate. It only records whether the
        // service should restore the saved profile after the next boot.
        let _ = self.schedule(
            PendingOp::Hardware(HardwareRequest::SetFanBootRestore(next)),
            cx,
        );
    }
    fn toggle_restore_fan_after_pm(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = !self.cfg.restore_fan_after_pm();
        if !self.is_productive() {
            self.cfg.restore_fan_after_suspend_hibernate = Some(next);
            self.save_cfg();
            cx.notify();
            return;
        }
        if self.pending.is_some() || self.prod_op_rx.is_some() {
            self.set_status("pending_operation", vec![], ToastKind::Info);
            cx.notify();
            return;
        }
        // Shared preference for both suspend and hibernate profile restore.
        // Routed through the central consent/safety gate and the existing
        // fan-service resume-reapply setting command (no direct EC write).
        let _ = self.schedule(
            PendingOp::Hardware(HardwareRequest::SetFanResumeReapply(next)),
            cx,
        );
    }
    fn toggle_preserve_fw_auto(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.preserve_firmware_automatic = !self.cfg.preserve_firmware_automatic;
        self.save_cfg();
        cx.notify();
    }
    fn toggle_read_only(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.read_only = !self.cfg.read_only;
        self.save_cfg();
        cx.notify();
    }
    fn retry_hibernate_check(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.hibernate_checked = true;
        if self.is_productive() {
            // User-initiated contextual privileged check (only offered after a
            // configured status could not be confirmed automatically).
            self.request_helper_status(cx);
            return;
        }
        self.set_status("hibernate_check_result", vec![], ToastKind::Info);
        cx.notify();
    }
    fn hibernate_size_limits(&self) -> (u64, u64, u64) {
        let Some(p) = self.productive.as_ref() else {
            return (1, 0, 1);
        };
        let h = &p.hibernate;
        let min = (h.minimum_swap_bytes / productive::HIBERNATE_GIB).max(1);
        let max = h.maximum_swap_bytes / productive::HIBERNATE_GIB;
        let rec = (h.recommended_swap_bytes / productive::HIBERNATE_GIB).max(1);
        let rec = if max >= min { rec.clamp(min, max) } else { rec };
        (min, max, rec)
    }
    fn hibernate_selected_bytes(&self) -> u64 {
        self.hibernate_size_gib
            .saturating_mul(productive::HIBERNATE_GIB)
    }
    fn toggle_hibernate_details(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hibernate_details = !self.show_hibernate_details;
        cx.notify();
    }
    fn reset_hibernate_size(&mut self, cx: &mut Context<Self>) {
        let (_, _, rec) = self.hibernate_size_limits();
        self.hibernate_size_gib = rec;
        self.hibernate_size_invalid = false;
        self.hibernate_slider_drag = false;
        if self.text_focus == Some(TextFocus::HibernateSize) {
            self.text_focus = None;
            self.text_buffer.clear();
            self.hibernate_size_replace_on_input = false;
        }
        cx.notify();
    }
    fn hibernate_slider_update(&mut self, xpos: f32, cx: &mut Context<Self>) {
        let (x0, w) = *self.hibernate_slider_geom.borrow();
        let (min, max, _) = self.hibernate_size_limits();
        if w <= 1.0 || max <= min {
            return;
        }
        let frac = ((xpos - x0) / w).clamp(0.0, 1.0);
        let span = max.saturating_sub(min);
        let gib = min.saturating_add((frac * span as f32).round() as u64);
        self.hibernate_size_gib = gib.clamp(min, max);
        self.hibernate_size_invalid = false;
        self.hibernate_size_replace_on_input = false;
        if self.text_focus == Some(TextFocus::HibernateSize) {
            self.text_focus = None;
            self.text_buffer.clear();
        }
        cx.notify();
    }
    fn hibernate_slider_down(
        &mut self,
        ev: &MouseDownEvent,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hibernate_slider_drag = true;
        self.hibernate_slider_update(f32::from(ev.position.x), cx);
    }
    fn hibernate_slider_move(
        &mut self,
        ev: &MouseMoveEvent,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.hibernate_slider_drag {
            self.hibernate_slider_update(f32::from(ev.position.x), cx);
        }
    }
    fn hibernate_slider_up(
        &mut self,
        _ev: &MouseUpEvent,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.hibernate_slider_drag = false;
    }
    fn begin_hibernate_size_edit(
        &mut self,
        _: &ClickEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let init = self.hibernate_size_gib.to_string();
        self.begin_text(TextFocus::HibernateSize, init, w, cx);
        self.hibernate_size_invalid = false;
        self.hibernate_size_replace_on_input = true;
        cx.notify();
    }
    fn commit_hibernate_size(&mut self, cx: &mut Context<Self>) {
        let (min, max, _) = self.hibernate_size_limits();
        let parsed = self.text_buffer.trim().parse::<u64>();
        match parsed {
            Ok(v) if max >= min && v >= min && v <= max => {
                self.hibernate_size_gib = v;
                self.hibernate_size_invalid = false;
            }
            _ => {
                self.hibernate_size_invalid = true;
            }
        }
        self.text_focus = None;
        self.text_buffer.clear();
        self.hibernate_size_replace_on_input = false;
        cx.notify();
    }
    fn open_hibernate_dialog(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hibernate_details = false;
        if self.is_productive() {
            let (_, _, rec) = self.hibernate_size_limits();
            self.hibernate_size_gib = rec;
            self.hibernate_size_invalid = false;
            self.hibernate_slider_drag = false;
            if self.text_focus == Some(TextFocus::HibernateSize) {
                self.text_focus = None;
                self.text_buffer.clear();
            }
            self.hibernate_size_replace_on_input = false;
        }
        self.show_hibernate_dialog = true;
        cx.notify();
    }
    fn close_hibernate_dialog(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hibernate_dialog = false;
        self.hibernate_size_invalid = false;
        self.hibernate_slider_drag = false;
        self.show_hibernate_details = false;
        if self.text_focus == Some(TextFocus::HibernateSize) {
            self.text_focus = None;
            self.text_buffer.clear();
        }
        self.hibernate_size_replace_on_input = false;
        cx.notify();
    }
    fn confirm_hibernate_setup(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_productive() {
            self.show_hibernate_dialog = false;
            self.schedule(PendingOp::Hardware(HardwareRequest::HibernateSetup), cx);
            return;
        }
        // Apply a still-focused numeric edit before validating/confirming so a
        // typed value is never silently replaced by the previous slider value.
        if self.text_focus == Some(TextFocus::HibernateSize) {
            self.commit_hibernate_size(cx);
        }
        let (min, max, _) = self.hibernate_size_limits();
        let selected = self.hibernate_size_gib;
        let Some(p) = self.productive.as_ref() else {
            return;
        };
        let helper_ok = p.helper_present;
        let available = p.hibernate.available;
        let setup_allowed = p.hibernate.setup_allowed();
        let busy = self.prod_hib_rx.is_some();
        if self.hibernate_size_invalid
            || max < min
            || selected < min
            || selected > max
            || !helper_ok
            || self.cfg.read_only
            || available
            || busy
            || !setup_allowed
        {
            if self.hibernate_size_invalid || max < min || selected < min || selected > max {
                self.set_status(
                    "hibernate_size_invalid_range",
                    vec![min.to_string(), max.to_string()],
                    ToastKind::Warning,
                );
            } else if !available {
                self.set_status("hibernate_setup_not_safe", vec![], ToastKind::Warning);
            }
            cx.notify();
            return;
        }
        self.show_hibernate_dialog = false;
        self.hibernate_size_invalid = false;
        self.hibernate_slider_drag = false;
        if self.text_focus == Some(TextFocus::HibernateSize) {
            self.text_focus = None;
            self.text_buffer.clear();
        }
        self.hibernate_size_replace_on_input = false;
        let _ = self.request_hardware_action(HardwareAction::HibernateSetup, cx);
    }
    fn open_hibernate_remove_dialog(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_hibernate_remove_dialog = true;
        cx.notify();
    }
    fn close_hibernate_remove_dialog(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_hibernate_remove_dialog = false;
        cx.notify();
    }
    fn confirm_hibernate_remove(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hibernate_remove_dialog = false;
        let _ = self.request_hardware_action(HardwareAction::HibernateRemove, cx);
    }

    fn hibernate_setup_impl(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.productive.as_ref() else {
            return false;
        };
        if !p.helper_present {
            self.set_status("err_helper_required", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        if self.prod_hib_rx.is_some() {
            return false;
        }
        let target = p
            .hibernate
            .setup_target_path
            .clone()
            .unwrap_or_else(|| "/swap.hibernate".to_string());
        let size = self.hibernate_selected_bytes();
        let (min_gib, max_gib, _) = self.hibernate_size_limits();
        let valid_range = max_gib >= min_gib
            && self.hibernate_size_gib >= min_gib
            && self.hibernate_size_gib <= max_gib;
        if size == 0
            || !size.is_multiple_of(productive::HIBERNATE_GIB)
            || !valid_range
            || !p.hibernate.setup_allowed()
        {
            self.set_status("hibernate_setup_not_safe", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        let confirm = format!("APPLY XMG HIBERNATE SWAP {target} {size}");
        let (tx, rx) = std::sync::mpsc::channel();
        self.prod_hib_rx = Some(rx);
        std::thread::spawn(move || {
            let res = productive::run_helper(
                "hibernate-setup",
                serde_json::json!({"target_path": target, "size_bytes": size, "confirm": confirm}),
            );
            let status = if res.is_ok() {
                productive::run_helper("status", serde_json::json!({})).ok()
            } else {
                None
            };
            let _ = tx.send((HibernateOp::Setup, res, status));
        });
        self.set_status("hibernate_setup_pending", vec![], ToastKind::Info);
        cx.notify();
        true
    }

    fn hibernate_remove_impl(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.productive.as_ref() else {
            return false;
        };
        if !p.helper_present {
            self.set_status("err_helper_required", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        if self.prod_hib_rx.is_some() {
            return false;
        }
        if !p.hibernate.removal_offered() {
            self.set_status("hibernate_remove_not_available", vec![], ToastKind::Warning);
            cx.notify();
            return false;
        }
        let target = "/swap.hibernate".to_string();
        let confirm = format!("ROLLBACK XMG HIBERNATE SWAP {target}");
        let (tx, rx) = std::sync::mpsc::channel();
        self.prod_hib_rx = Some(rx);
        std::thread::spawn(move || {
            let res = productive::run_helper(
                "hibernate-rollback",
                serde_json::json!({"confirm": confirm}),
            );
            let status = if res.is_ok() {
                productive::run_helper("status", serde_json::json!({})).ok()
            } else {
                None
            };
            let _ = tx.send((HibernateOp::Remove, res, status));
        });
        self.set_status("hibernate_remove_pending", vec![], ToastKind::Info);
        cx.notify();
        true
    }

    fn export_diagnostics(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let productive = self.is_productive();
        let data = if productive {
            let p = self.productive.as_ref();
            serde_json::json!({
                "schema": "lcc-diagnostics-productive-v1", "simulation": false, "app_version": APP_VERSION,
                "hardware": {"model": self.hw_model(), "sku": self.hw_sku(), "board": self.hw_board(), "bios": self.hw_bios(), "ec": self.hw_ec(), "os": p.map(|x| x.os_name.clone()), "kernel": p.map(|x| x.kernel.clone()), "cpu": p.map(|x| x.cpu_model.clone()), "fingerprint_matches": p.map(|x| x.dmi.fingerprint_matches())},
                "backend": {"kind": "productive", "helper_present": p.map(|x| x.helper_present), "supported": self.snapshot().supported, "available": self.snapshot().available, "fault": self.snapshot().fault},
                "snapshot": self.snapshot(), "telemetry": p.map(|x| serde_json::json!({"cpu_temp_c": x.telemetry.cpu_temp_c, "gpu_temp_c": x.telemetry.gpu_temp_c, "cpu_usage_pct": x.telemetry.cpu_usage_pct, "gpu_usage_pct": x.telemetry.gpu_usage_pct, "fan1_rpm": x.telemetry.fan1_rpm, "fan2_rpm": x.telemetry.fan2_rpm, "fan1_pwm_pct": x.telemetry.fan1_pwm_pct, "fan2_pwm_pct": x.telemetry.fan2_pwm_pct, "battery_pct": x.telemetry.battery_pct, "battery_current_ma": x.telemetry.battery_current_ma, "battery_voltage_mv": x.telemetry.battery_voltage_mv, "battery_power_w": x.telemetry.battery_power_w, "ac_online": x.telemetry.ac_online, "cpu_freq_mhz": x.telemetry.cpu_freq_mhz, "cpu_power_w": x.telemetry.cpu_power_w, "availability": {"cpu_temp": x.telemetry.availability.cpu_temp, "gpu_temp": x.telemetry.availability.gpu_temp, "cpu_usage": x.telemetry.availability.cpu_usage, "gpu_usage": x.telemetry.availability.gpu_usage, "fans": x.telemetry.availability.fans, "fan_pwm": x.telemetry.availability.fan_pwm, "battery": x.telemetry.availability.battery, "ac": x.telemetry.availability.ac, "cpu_freq": x.telemetry.availability.cpu_freq, "cpu_power": x.telemetry.availability.cpu_power}})), "known_profiles": p.map(|x| x.known_profiles.iter().map(|k| serde_json::json!({"id": k.id, "category": k.category, "physical_status": k.physical_status, "sha256": k.table_sha256})).collect::<Vec<_>>()),
                "fan_status": p.and_then(|x| x.fan_status.as_ref()).map(|f| serde_json::json!({"state": f.state, "last_code": f.last_code, "active_profile": f.active_profile, "retained_profile": f.retained_profile, "fault": f.fault, "session_active": f.session_active, "lease_armed": f.lease_armed, "total_writes": f.total_writes, "raw": f.raw})),
                "turbo": p.map(|x| serde_json::json!({"known": x.turbo.known, "enabled": x.turbo.enabled, "pstate_status": x.turbo.pstate_status, "supported": x.turbo.supported})),
                "hibernate": p.map(|x| serde_json::json!({"status_code": x.hibernate.status_code, "available": x.hibernate.available, "issues": x.hibernate.issues, "swap_path": x.hibernate.swap_path, "swap_size_bytes": x.hibernate.swap_size_bytes, "recommended_swap_bytes": x.hibernate.recommended_swap_bytes, "disk_free_bytes": x.hibernate.disk_free_bytes, "fstab_entry": x.hibernate.fstab_entry, "dracut_resume_config": x.hibernate.dracut_resume_config, "initrd_present": x.hibernate.initrd_present, "privileged_verified": x.hibernate.privileged_verified, "managed": x.hibernate.managed, "restart_required": x.hibernate.restart_required, "verification_stale": x.hibernate.verification_stale, "logind_can_hibernate": x.hibernate.logind_can_hibernate})),
                "rgb": p.map(|x| serde_json::json!({"usb_present": x.rgb.usb_present, "vendor_id": x.rgb.vendor_id, "product_id": x.rgb.product_id, "bundle_deployed": x.rgb.bundle_deployed, "verification_level": x.rgb.verification_level})),
                "compatibility": p.map(|x| serde_json::to_value(&x.compat).unwrap_or(serde_json::Value::Null)),
                "experimental_test_results": {
                    "keyboard_rgb": {
                        "runtime_result": self.experimental_result,
                        "visual_confirmation_passed": self.experimental_rgb_tested,
                        "grant_active_same_boot": self.experimental_granted,
                        "automatic_restore_disabled_for_experimental": true,
                    }
                },
                "privileged_status_present": p.and_then(|x| x.privileged_status.as_ref()).is_some(),
                "backend_mode": self.cfg.backend_mode.key(), "read_only": self.cfg.read_only, "language": self.lang().code(),
                "safety_accepted_version": self.cfg.safety_accepted_version, "productive_consent_version": self.cfg.productive_consent_version,
                "frozen_master_reference_v3_sha256": FROZEN_REF_SHA,
                "capabilities": capability_matrix().iter().map(|c| serde_json::json!({
                    "id": c.key, "area": c.area,
                    "status": format!("{:?}", c.status),
                    "detail_key": c.detail_key,
                    "technical_detail": c.technical_detail,
                })).collect::<Vec<_>>(),
                "log": self.log,
            })
        } else {
            serde_json::json!({
                "schema": "lcc-diagnostics-mock-v1", "simulation": true, "app_version": APP_VERSION,
                "hardware": {"model": self.hw_model(), "sku": self.hw_sku(), "board": self.hw_board(), "bios": self.hw_bios(), "ec": self.hw_ec(), "os": self.sys_os()},
                "backend": {"kind": "mock", "scenario": format!("{:?}", self.mock.scenario), "available": self.snapshot().available, "supported": self.snapshot().supported, "fault": self.snapshot().fault},
                "snapshot": self.snapshot(), "read_only": self.cfg.read_only, "language": self.lang().code(),
                "safety_accepted_version": self.cfg.safety_accepted_version,
                "frozen_master_reference_v3_sha256": FROZEN_REF_SHA, "log": self.log,
            })
        };
        let export_name = if productive {
            "diagnostics-productive.json"
        } else {
            "diagnostics-mock.json"
        };
        match serde_json::to_string_pretty(&data)
            .map_err(|e| e.to_string())
            .and_then(|j| config::write_export(export_name, &j))
        {
            Ok(path) => {
                self.last_export_path = Some(path.clone());
                self.set_status(
                    if self.is_productive() {
                        "diag_exported_productive"
                    } else {
                        "diag_exported"
                    },
                    vec![path.display().to_string()],
                    ToastKind::Success,
                );
            }
            Err(e) => self.set_status("operation_failed", vec![e], ToastKind::Error),
        }
        cx.notify();
    }
    fn apply_profile_field_fan(
        &mut self,
        mode: FanMode,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.profile_editor.fan_mode = mode;
        cx.notify();
    }
    fn apply_profile_field_battery(
        &mut self,
        p: BatteryProfile,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.profile_editor.battery_profile = p;
        cx.notify();
    }
    fn apply_profile_field_turbo(
        &mut self,
        _: &ClickEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.profile_editor.turbo = !self.profile_editor.turbo;
        cx.notify();
    }
    fn cycle_profile_fan_name(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = if self.is_productive() {
            self.productive
                .as_ref()
                .map(|p| {
                    p.known_profiles
                        .iter()
                        .filter(|k| k.physically_verified())
                        .map(|k| k.id.clone())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            self.cfg
                .fan_profiles
                .iter()
                .map(|p| p.name.clone())
                .collect()
        };
        if names.is_empty() {
            return;
        }
        let idx = names
            .iter()
            .position(|n| n == &self.profile_editor.fan_profile)
            .map(|i| (i + 1) % names.len())
            .unwrap_or(0);
        self.profile_editor.fan_profile = names[idx].clone();
        cx.notify();
    }
    fn cycle_profile_rgb_name(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = self
            .cfg
            .rgb_profiles
            .iter()
            .map(|p| p.name.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        let idx = names
            .iter()
            .position(|n| n == &self.profile_editor.rgb_profile)
            .map(|i| (i + 1) % names.len())
            .unwrap_or(0);
        self.profile_editor.rgb_profile = names[idx].clone();
        cx.notify();
    }
}

// ---- reusable UI components ----
fn scale_hex(hex: &str, factor: f32) -> Rgba {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0xA18BFF);
    let r = (((v >> 16) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let g = (((v >> 8) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    let b = ((v & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u32;
    rgb((r << 16) | (g << 8) | b)
}
fn hsv_to_rgb_u8(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |q: f32| ((q + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}
fn hsv_color(h: f32, s: f32, v: f32) -> Rgba {
    let (r, g, b) = hsv_to_rgb_u8(h, s, v);
    rgb(((r as u32) << 16) | ((g as u32) << 8) | b as u32)
}
fn hsv_to_hex(h: f32, s: f32, v: f32) -> String {
    let (r, g, b) = hsv_to_rgb_u8(h, s, v);
    format!("#{r:02X}{g:02X}{b:02X}")
}
/// Linux CLOCK_BOOTTIME includes suspend/hibernate time while CLOCK_MONOTONIC
/// pauses. Their difference therefore jumps only on a real system sleep/resume
/// boundary, allowing the inactivity timeout to reset stale idle timing
/// without treating an ordinary GUI stall or wall-clock adjustment as resume.
fn read_boottime_monotonic_offset() -> Option<f64> {
    fn clock_secs(clk: libc::clockid_t) -> Option<f64> {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let rc = unsafe { libc::clock_gettime(clk, &mut ts) };
        if rc == 0 {
            Some(ts.tv_sec as f64 + ts.tv_nsec as f64 / 1_000_000_000.0)
        } else {
            None
        }
    }
    let boot = clock_secs(libc::CLOCK_BOOTTIME)?;
    let mono = clock_secs(libc::CLOCK_MONOTONIC)?;
    Some(boot - mono)
}

fn hex_to_hsv(hex: &str) -> (f32, f32, f32) {
    let t = hex.trim().trim_start_matches('#');
    let v = u32::from_str_radix(t, 16).unwrap_or(0xA18BFF);
    let r = ((v >> 16) & 0xFF) as f32 / 255.0;
    let g = ((v >> 8) & 0xFF) as f32 / 255.0;
    let b = (v & 0xFF) as f32 / 255.0;
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = mx - mn;
    let h = if d <= f32::EPSILON {
        0.0
    } else if (mx - r).abs() <= f32::EPSILON {
        60.0 * (((g - b) / d) % 6.0)
    } else if (mx - g).abs() <= f32::EPSILON {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if mx <= f32::EPSILON { 0.0 } else { d / mx };
    (h.rem_euclid(360.0), s, mx)
}
fn hsl_color(h: f32, s: f32, l: f32) -> Rgba {
    let h = h.rem_euclid(360.0) / 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = if h < 1.0 / 6.0 {
        (c, x, 0.0)
    } else if h < 2.0 / 6.0 {
        (x, c, 0.0)
    } else if h < 3.0 / 6.0 {
        (0.0, c, x)
    } else if h < 4.0 / 6.0 {
        (0.0, x, c)
    } else if h < 5.0 / 6.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to = |v: f32| ((v + m) * 255.0).clamp(0.0, 255.0) as u32;
    rgb((to(r) << 16) | (to(g) << 8) | to(b))
}
struct TipView {
    text: SharedString,
}
impl Render for TipView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(9.))
            .py(px(5.))
            .bg(theme::panel_alt())
            .border_1()
            .border_color(theme::accent_border())
            .rounded(px(6.))
            .text_size(px(11.))
            .text_color(theme::text())
            .child(self.text.clone())
    }
}
fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| TipView { text: text.clone() }).into()
}
fn svg_icon(name: &'static str, size: f32, color: Rgba) -> Svg {
    svg()
        .data(icon(name))
        .size(px(size))
        .flex_none()
        .text_color(color)
}
fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .p(px(16.))
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
        .rounded(px(15.))
}
fn section_title(lang: Language, key: &str) -> Div {
    div()
        .text_size(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(t(lang, key))
}
fn small_text(lang: Language, key: &str) -> Div {
    div()
        .text_size(px(12.))
        .text_color(theme::muted())
        .child(t(lang, key))
}
fn notice(lang: Language, key: &str, tone: ToastKind) -> Div {
    let (bg, border, fg, icon_name) = match tone {
        ToastKind::Error => (
            theme::danger_dim(),
            theme::danger().opacity(0.45),
            theme::danger(),
            "warning",
        ),
        ToastKind::Warning => (
            theme::warning_dim(),
            theme::warning().opacity(0.45),
            theme::warning(),
            "warning",
        ),
        ToastKind::Success => (
            theme::success_dim(),
            theme::success().opacity(0.45),
            theme::success(),
            "check",
        ),
        ToastKind::Info => (
            theme::accent_dim(),
            theme::accent_border().opacity(0.65),
            theme::accent_soft(),
            "info",
        ),
    };
    div()
        .flex()
        .flex_row()
        .gap(px(10.))
        .items_start()
        .w_full()
        .px(px(15.))
        .py(px(12.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .rounded(px(8.))
        .child(svg_icon(icon_name, 15.0, fg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.5))
                .text_color(fg)
                .child(t(lang, key)),
        )
}
fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .px(px(11.))
        .py(px(8.))
        .rounded(px(8.))
        .border_1()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .child(label.into());
    let styled = match kind {
        ButtonKind::Primary => base
            .bg(theme::accent())
            .border_color(theme::accent())
            .text_color(theme::accent_text())
            .hover(|s| s.opacity(0.9)),
        ButtonKind::Normal => base
            .bg(theme::button_bg())
            .border_color(theme::border())
            .text_color(theme::text())
            .hover(|s| s.border_color(theme::accent())),
        ButtonKind::Quiet => base
            .bg(theme::panel())
            .border_color(theme::border())
            .text_color(theme::muted())
            .hover(|s| {
                s.text_color(theme::text())
                    .border_color(theme::accent_border())
            }),
        ButtonKind::Danger => base
            .bg(theme::danger_dim())
            .border_color(theme::danger().opacity(0.5))
            .text_color(theme::danger())
            .hover(|s| s.border_color(theme::danger())),
        ButtonKind::Chip(sel) => {
            if sel {
                base.bg(theme::accent())
                    .border_color(theme::accent())
                    .text_color(theme::accent_text())
            } else {
                base.bg(theme::button_bg())
                    .border_color(theme::border())
                    .text_color(theme::muted())
                    .hover(|s| {
                        s.text_color(theme::text())
                            .border_color(theme::accent_border())
                    })
            }
        }
    };
    if enabled {
        styled.on_click(on_click)
    } else {
        styled.opacity(0.42).cursor_default()
    }
}
fn toggle_switch(
    id: impl Into<ElementId>,
    on: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w(px(42.))
        .h(px(23.))
        .px(px(2.5))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .bg(if on { theme::accent() } else { theme::track() })
        .border_color(if on { theme::accent() } else { theme::border() });
    let base = if on {
        base.justify_end()
    } else {
        base.justify_start()
    };
    let knob = div().size(px(16.)).rounded_full().bg(if on {
        theme::accent_text()
    } else {
        theme::muted()
    });
    let styled = base.child(knob).hover(|s| s.opacity(0.9));
    if enabled {
        styled.on_click(on_click)
    } else {
        styled.opacity(0.42).cursor_default()
    }
}
fn format_gib_value(bytes: u64) -> String {
    let gib = bytes as f64 / productive::HIBERNATE_GIB as f64;
    if (gib - gib.round()).abs() < 0.05 {
        format!("{:.0}", gib.round())
    } else {
        format!("{:.1}", gib)
    }
}

fn hibernate_issue_key(h: &productive::HibernateInfo) -> &'static str {
    let issue = |needle: &str| h.issues.iter().any(|i| i.contains(needle));
    if h.status_code == "system_blocked"
        || issue("kernel_hibernation_not_supported")
        || issue("kernel_hibernation_unsupported")
        || issue("sys_power_state_without_disk")
        || issue("systemd_sleep_hibernation_disabled")
        || issue("kernel_cmdline_noresume")
        || issue("kernel_lockdown_")
    {
        "hibernate_issue_system_blocked"
    } else if h.status_code == "missing_resume_configuration"
        || h.status_code == "unknown_or_unsupported"
        || issue("initramfs")
        || issue("systemd_hibernate_resume_tools_missing")
    {
        "hibernate_issue_missing_resume"
    } else if h.status_code == "insufficient_swap"
        || issue("insufficient_swap")
        || issue("swap_below_recommended")
        || issue("no_suitable_active_swap")
        || h.issues.iter().any(|i| i == "no_swap_selected")
    {
        "hibernate_issue_insufficient_swap"
    } else if issue("efivarfs") {
        "hibernate_issue_efi"
    } else {
        "hibernate_issue_not_ready"
    }
}

fn row_with_text<C: IntoElement>(
    lang: Language,
    title_key: &str,
    desc_text: impl Into<SharedString>,
    control: C,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(18.))
        .py(px(9.))
        .border_b_1()
        .border_color(theme::border())
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(140.))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(t(lang, title_key)),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(desc_text.into()),
                ),
        )
        .child(div().flex().flex_none().items_center().child(control))
}

fn row<C: IntoElement>(lang: Language, title_key: &str, desc_key: &str, control: C) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(18.))
        .py(px(9.))
        .border_b_1()
        .border_color(theme::border())
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(140.))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(t(lang, title_key)),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, desc_key)),
                ),
        )
        .child(div().flex().flex_none().items_center().child(control))
}
fn row_wrap<C: IntoElement>(lang: Language, title_key: &str, desc_key: &str, control: C) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(14.))
        .py(px(13.))
        .border_b_1()
        .border_color(theme::border())
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(130.))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(t(lang, title_key)),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, desc_key)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .w(px(250.))
                .flex_row()
                .flex_wrap()
                .justify_end()
                .items_center()
                .gap(px(6.))
                .child(control),
        )
}
fn pill(text: impl Into<SharedString>, active: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .py(px(4.))
        .rounded(px(6.))
        .border_1()
        .bg(if active {
            theme::accent_dim()
        } else {
            theme::panel_alt()
        })
        .border_color(if active {
            theme::accent_border()
        } else {
            theme::border()
        })
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if active {
            theme::accent_soft()
        } else {
            theme::muted()
        })
        .child(text.into())
}
fn metric_card(
    lang: Language,
    title_key: &str,
    value: String,
    unit: &str,
    pct: f32,
    desc_key: &str,
    accent: Rgba,
) -> Div {
    panel()
        .gap(px(8.))
        .p(px(18.))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(theme::muted())
                .child(t(lang, title_key)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(28.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(value),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::muted())
                        .child(unit.to_string()),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(5.))
                .rounded_full()
                .bg(theme::track())
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(pct.clamp(0.0, 100.0) / 100.0))
                        .bg(accent)
                        .rounded_full(),
                ),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(theme::muted())
                .child(t(lang, desc_key)),
        )
}
fn line_chart(
    series: Vec<(Vec<Option<f32>>, Rgba)>,
    min: f32,
    max: f32,
    height: f32,
) -> impl IntoElement {
    canvas(
        move |_, _, _| {},
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let left = 6.0;
            let right = w - 6.0;
            let top = 6.0;
            let bottom = h - 6.0;
            for i in 0..4 {
                let y = top + (bottom - top) * i as f32 / 3.0;
                let b = Bounds {
                    origin: point(bounds.origin.x + px(left), bounds.origin.y + px(y)),
                    size: size(px(right - left), px(1.0)),
                };
                window.paint_quad(quad(
                    b,
                    px(0.),
                    rgb(0x292d37).opacity(0.55),
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            }
            for (vals, color) in series {
                let measured = vals.iter().flatten().count();
                if measured < 2 {
                    continue;
                }
                let mut builder = PathBuilder::stroke(px(2.0));
                let mut drew = 0usize;
                let mut pen_down = false;
                let denom = (vals.len().saturating_sub(1)).max(1) as f32;
                for (i, v) in vals.iter().enumerate() {
                    let Some(v) = v else {
                        pen_down = false;
                        continue;
                    };
                    let x = left + (right - left) * i as f32 / denom;
                    let norm = ((v - min) / (max - min)).clamp(0.0, 1.0);
                    let y = bottom - norm * (bottom - top);
                    let p = point(bounds.origin.x + px(x), bounds.origin.y + px(y));
                    if pen_down {
                        builder.line_to(p);
                    } else {
                        builder.move_to(p);
                        pen_down = true;
                    }
                    drew += 1;
                }
                if drew >= 2 && let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .w_full()
    .h(px(height))
}
fn bar_chart(vals: &[f32], max: f32, color: Rgba, height: f32) -> impl IntoElement {
    let vals = vals.to_vec();
    canvas(
        move |_, _, _| {},
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let n = vals.len().max(1) as f32;
            let gap = 8.0;
            let bw = ((w - gap * (n + 1.0)) / n).max(4.0);
            for (i, v) in vals.iter().enumerate() {
                let norm = (v / max).clamp(0.0, 1.0);
                let bh = (h - 12.0) * norm;
                let x = gap + i as f32 * (bw + gap);
                let b = Bounds {
                    origin: point(bounds.origin.x + px(x), bounds.origin.y + px(h - 6.0 - bh)),
                    size: size(px(bw), px(bh)),
                };
                window.paint_quad(quad(
                    b,
                    px(3.),
                    color,
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            }
        },
    )
    .w_full()
    .h(px(height))
}

impl LccApp {
    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let lang = self.lang();
        let mut nav = div().flex().flex_col().gap(px(3.));
        let mut current_group = "";
        for page in Page::ALL {
            let group = if page.is_device() {
                t(lang, "group_device")
            } else {
                t(lang, "group_system")
            };
            if group != current_group {
                current_group = group;
                nav = nav.child(
                    div()
                        .mt(px(22.))
                        .mb(px(6.))
                        .px(px(12.))
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::muted())
                        .child(group.to_string()),
                );
            }
            let active = self.page == page;
            let item = div()
                .id(("nav", page.index()))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(11.))
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .cursor_pointer()
                .bg(if active {
                    theme::accent_dim()
                } else {
                    rgba(0x00000000)
                })
                .border_color(if active {
                    theme::accent_border()
                } else {
                    rgba(0x00000000)
                })
                .text_color(if active {
                    theme::accent_soft()
                } else {
                    theme::muted()
                })
                .hover(move |s| {
                    if active {
                        s
                    } else {
                        s.bg(theme::panel()).text_color(theme::text())
                    }
                })
                .child(svg_icon(
                    page.icon(),
                    17.0,
                    if active {
                        theme::accent_soft()
                    } else {
                        theme::muted()
                    },
                ))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .child(t(lang, &format!("nav_{}", page.key()))),
                )
                .tooltip(tip(t(lang, &format!("sub_{}", page.key())).to_string()))
                .on_click(
                    cx.listener(move |this, ev: &ClickEvent, w, cx| this.goto(page, ev, w, cx)),
                );
            nav = nav.child(item);
        }
        let brand = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(11.))
            .px(px(6.))
            .pb(px(24.))
            .child(img(self.logo.clone()).size(px(40.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(15.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text())
                            .child(t(lang, "app_name")),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::muted())
                            .child(t(lang, "app_sub")),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(230.))
            .h_full()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .px(px(15.))
            .py(px(26.))
            .child(brand)
            .child(
                div()
                    .id("sidebar-nav-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_y_scroll()
                    .scrollbar_width(px(6.))
                    .track_scroll(&self.sidebar_scroll)
                    .child(nav),
            )
            .when_some(self.sidebar_update_card(cx), |el, card| el.child(card))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .px(px(8.))
                    .pt(px(16.))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(div().size(px(8.)).rounded_full().bg(
                                match self.productive.as_ref().map(|p| p.compat.platform_status) {
                                    Some(PlatformStatus::VerifiedHardware) => theme::accent(),
                                    Some(PlatformStatus::ExperimentalCompatibility) => theme::warning(),
                                    Some(PlatformStatus::UnknownHardware) => theme::muted(),
                                    None if self.snapshot().available && self.snapshot().supported => theme::accent(),
                                    None => theme::danger(),
                                },
                            ))
                            .child(self.hw_short_model()),
                    ),
            )
    }

    fn header(&self) -> Div {
        let lang = self.lang();
        let crumb = if self.page.is_device() {
            t(lang, "group_device")
        } else {
            t(lang, "group_system")
        };
        div()
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(16.))
            .w_full()
            .mb(px(16.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .min_w(px(0.))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::muted())
                            .child(format!(
                                "{} / {}",
                                crumb,
                                t(lang, &format!("nav_{}", self.page.key())).to_uppercase()
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(27.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(t(lang, &format!("nav_{}", self.page.key()))),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .text_color(theme::muted())
                            .child(t(lang, &format!("sub_{}", self.page.key()))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .when(self.cfg.read_only, |el| {
                        el.child(pill(t(lang, "read_only_badge"), true))
                    })
                    .when(!self.is_productive(), |el| {
                        el.child(
                            div()
                                .px(px(11.))
                                .py(px(7.))
                                .rounded(px(8.))
                                .bg(theme::accent_dim())
                                .border_1()
                                .border_color(theme::accent_border())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::accent_soft())
                                .child(t(lang, "simulated_data")),
                        )
                        .child(pill(t(lang, "backend_mock"), false))
                    }),
            )
    }

    fn status_bar(&self) -> Div {
        if let Some(s) = &self.status {
            let lang = self.lang();
            let (bg, border, fg) = match s.kind {
                ToastKind::Error => (
                    theme::danger_dim(),
                    theme::danger().opacity(0.45),
                    theme::danger(),
                ),
                ToastKind::Warning => (
                    theme::warning_dim(),
                    theme::warning().opacity(0.45),
                    theme::warning(),
                ),
                ToastKind::Success => (
                    theme::success_dim(),
                    theme::success().opacity(0.45),
                    theme::success(),
                ),
                ToastKind::Info => (
                    theme::accent_dim(),
                    theme::accent_border(),
                    theme::accent_soft(),
                ),
            };
            let args: Vec<&str> = s.args.iter().map(|x| x.as_str()).collect();
            let text = tf(lang, s.key, &args);
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .w_full()
                .px(px(14.))
                .py(px(9.))
                .mb(px(16.))
                .rounded(px(8.))
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(px(12.5))
                .text_color(fg)
                .child(svg_icon(
                    match s.kind {
                        ToastKind::Success => "check",
                        ToastKind::Error | ToastKind::Warning => "warning",
                        ToastKind::Info => "info",
                    },
                    14.0,
                    fg,
                ))
                .child(text)
        } else {
            div()
        }
    }

    fn footer(&self) -> Div {
        div()
            .mt(px(24.))
            .text_size(px(11.5))
            .text_color(theme::muted())
            .child(t(self.lang(), "footer"))
    }

    fn scenario_banner(&self) -> Option<Div> {
        if self.is_productive() {
            return None;
        }
        if self.cfg.mock_scenario == Scenario::Normal {
            return None;
        }
        let key = match self.cfg.mock_scenario {
            Scenario::Normal => "scenario_banner_normal",
            Scenario::HardwareUnavailable => "scenario_banner_unavailable",
            Scenario::UnsupportedHardware => "scenario_banner_unsupported",
            Scenario::FaultDetected => "scenario_banner_fault",
            Scenario::ThermalStabilization => "scenario_banner_thermal",
            Scenario::DivergedProfile => "scenario_banner_diverged",
        };
        let tone = match self.cfg.mock_scenario {
            Scenario::HardwareUnavailable | Scenario::FaultDetected => ToastKind::Warning,
            _ => ToastKind::Info,
        };
        Some(notice(self.lang(), key, tone))
    }
    fn read_only_banner(&self) -> Option<Div> {
        if self.cfg.read_only {
            Some(notice(
                self.lang(),
                if self.is_productive() {
                    "prod_read_only_banner"
                } else {
                    "read_only_banner"
                },
                ToastKind::Warning,
            ))
        } else {
            None
        }
    }

    fn temp_parts(&self, c: f32) -> (String, &'static str) {
        match self.cfg.temperature_unit {
            TemperatureUnit::Celsius => (format!("{c:.0}"), "°C"),
            TemperatureUnit::Fahrenheit => (format!("{:.0}", c * 9.0 / 5.0 + 32.0), "°F"),
        }
    }

    fn overview(&self, _cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let s = self.telemetry_view();
        let avail = self.telemetry_available();
        let avail_cpu = self.av(|a| a.cpu_temp);
        let avail_gpu = self.av(|a| a.gpu_temp);
        let avail_fan1 = self.av(|a| a.fan1);
        let avail_fan2 = self.av(|a| a.fan2);
        let avail_bat = self.av(|a| a.battery);
        let (cpu_val, cpu_unit) = self.temp_parts(s.cpu_temp_c);
        let (gpu_val, gpu_unit) = self.temp_parts(s.gpu_temp_c);
        let sys_state = self.system_state();
        let fan_effective_text = self.fan_effective_text(lang, &sys_state.fan);
        let fan_profile_text = self.fan_profile_text(lang, &sys_state.fan);
        let fan_active_accent = sys_state.fan.applies_curve() || sys_state.fan.boost_active;
        let hero = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(20.))
            .p(px(24.))
            .min_h(px(132.))
            .rounded(px(15.))
            .border_1()
            .border_color(theme::accent_border().opacity(0.65))
            .bg(theme::panel())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::accent_soft())
                            .child(if self.is_productive() {
                                t(lang, "overview_device_label")
                            } else {
                                t(lang, "device_connected")
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(25.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(if self.is_productive() {
                                self.hw_model()
                            } else {
                                t(lang, "device_model").to_string()
                            }),
                    )
                    .child(div().text_size(px(12.5)).text_color(theme::muted()).child(
                        if self.is_productive() {
                            format!(
                                "{} · BIOS {} · EC {} · {}",
                                self.hw_board(),
                                self.hw_bios(),
                                self.hw_ec(),
                                self.sys_os()
                            )
                        } else {
                            t(lang, "device_meta").to_string()
                        },
                    )),
            )
            .child(pill(fan_effective_text.clone(), fan_active_accent));
        let metric_placeholder = |title: &str, desc: &str| {
            let _ = (title, desc);
            panel().p(px(18.)).gap(px(8.))
        };
        let _ = metric_placeholder;
        let cpu_card = if avail_cpu {
            metric_card(
                lang,
                "cpu_temp",
                cpu_val.clone(),
                cpu_unit,
                (s.cpu_temp_c - 30.0) / 65.0 * 100.0,
                self.metric_desc("cpu_temp_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "cpu_temp",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let gpu_card = if avail_gpu {
            metric_card(
                lang,
                "gpu_temp",
                gpu_val.clone(),
                gpu_unit,
                (s.gpu_temp_c - 25.0) / 60.0 * 100.0,
                self.metric_desc("gpu_temp_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "gpu_temp",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let fan1 = if avail_fan1 {
            metric_card(
                lang,
                "primary_fan",
                format!("{}", s.fan1_rpm),
                "RPM",
                s.fan1_rpm as f32 / 4500.0 * 100.0,
                self.metric_desc("fan_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "primary_fan",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let fan2 = if avail_fan2 {
            metric_card(
                lang,
                "secondary_fan",
                format!("{}", s.fan2_rpm),
                "RPM",
                s.fan2_rpm as f32 / 4500.0 * 100.0,
                self.metric_desc("fan_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "secondary_fan",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let bat = if avail_bat {
            metric_card(
                lang,
                "battery",
                format!("{}", s.battery_pct),
                "%",
                s.battery_pct as f32,
                self.metric_desc("battery_desc"),
                theme::cyan(),
            )
        } else {
            metric_card(
                lang,
                "battery",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let metrics = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(14.))
            .w_full()
            .children([
                cpu_card.flex_1().min_w(px(155.)),
                gpu_card.flex_1().min_w(px(155.)),
                fan1.flex_1().min_w(px(155.)),
                fan2.flex_1().min_w(px(155.)),
                bat.flex_1().min_w(px(155.)),
            ]);
        let active_bat = sys_state.battery_profile;
        let suspend_text = self.suspend_text(lang, sys_state.suspend);
        let hibernate_text = self.hibernate_text(lang, sys_state.hibernate);
        let suspend_active = matches!(sys_state.suspend, SuspendState::Available);
        let hibernate_active = matches!(
            sys_state.hibernate,
            HibernateState::Available
                | HibernateState::ExternalConfigured
                | HibernateState::AuthorizationRequired
        );
        let config = panel()
            .child(section_title(lang, "system_config"))
            .child(row(
                lang,
                "cooling_mode",
                self.metric_desc("cooling_mode_desc"),
                pill(fan_effective_text.clone(), fan_active_accent),
            ))
            .when(self.is_productive(), |el| {
                let actual = self.actual_ubuntu_power_mode();
                let actual_text = actual
                    .map(|m| self.ubuntu_mode_text(lang, m))
                    .unwrap_or_else(|| t(lang, "state_unknown").to_string());
                el.child(row(
                    lang,
                    "ubuntu_power_mode",
                    "ubuntu_power_mode_desc",
                    pill(actual_text, actual.is_some()),
                ))
            })
            .child(row(
                lang,
                "cpu_turbo",
                self.metric_desc("cpu_turbo_desc"),
                if self.is_productive() {
                    if sys_state.turbo_known {
                        pill(
                            t(
                                lang,
                                if sys_state.turbo_enabled {
                                    "enabled"
                                } else {
                                    "disabled"
                                },
                            ),
                            sys_state.turbo_enabled,
                        )
                    } else {
                        pill(t(lang, "prod_turbo_unknown"), false)
                    }
                } else {
                    pill(
                        if self.cfg.saved_turbo {
                            t(lang, "enabled")
                        } else {
                            t(lang, "disabled")
                        },
                        self.cfg.saved_turbo,
                    )
                },
            ))
            .child(row(
                lang,
                "suspend",
                self.metric_desc("suspend_desc"),
                pill(suspend_text, suspend_active),
            ))
            .child(row(
                lang,
                "hibernate",
                self.metric_desc("hibernate_desc"),
                pill(hibernate_text, hibernate_active),
            ))
            .child(row(
                lang,
                "active_battery_profile",
                "battery_profile_desc",
                if sys_state.battery_known {
                    pill(t(lang, active_bat.key()), true)
                } else {
                    pill(t(lang, "state_unknown"), false)
                },
            ))
            .child(row(
                lang,
                "active_fan_profile",
                "fan_profile_desc",
                pill(fan_profile_text, fan_active_accent),
            ));
        let chart_panel = if avail {
            let cpu_vals = self.history.ordered(&self.history.cpu);
            let gpu_vals = self.history.ordered(&self.history.gpu);
            let fan1_vals = self.history.ordered(&self.history.fan1);
            let fan2_vals = self.history.ordered(&self.history.fan2);
            let measured_points = cpu_vals
                .iter()
                .chain(gpu_vals.iter())
                .chain(fan1_vals.iter())
                .chain(fan2_vals.iter())
                .flatten()
                .count();
            let waiting_history = measured_points < 2;
            let cpu_display = if avail_cpu {
                format!("CPU {} {}", cpu_val, cpu_unit)
            } else {
                format!("CPU {}", "—")
            };
            let gpu_display = if avail_gpu {
                format!("GPU {} {}", gpu_val, gpu_unit)
            } else {
                format!("GPU {}", "—")
            };
            let fan1_display = if avail_fan1 {
                format!("Fan 1 {} RPM", s.fan1_rpm)
            } else {
                "Fan 1 —".to_string()
            };
            let fan2_display = if avail_fan2 {
                format!("Fan 2 {} RPM", s.fan2_rpm)
            } else {
                "Fan 2 —".to_string()
            };
            panel()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(section_title(lang, self.note_key("telemetry_history")))
                        .child(small_text(lang, "history_desc")),
                )
                .when(waiting_history, |el| {
                    el.child(notice(lang, "chart_waiting", ToastKind::Info))
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(18.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .flex_1()
                                .min_w(px(280.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(14.))
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(theme::muted())
                                                .child(t(lang, "temp_chart")),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap(px(5.))
                                                .items_center()
                                                .child(
                                                    div()
                                                        .size(px(7.))
                                                        .rounded_full()
                                                        .bg(theme::accent()),
                                                )
                                                .child(cpu_display),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap(px(5.))
                                                .items_center()
                                                .child(
                                                    div()
                                                        .size(px(7.))
                                                        .rounded_full()
                                                        .bg(theme::cyan()),
                                                )
                                                .child(gpu_display),
                                        ),
                                )
                                .child(line_chart(
                                    vec![(cpu_vals, theme::accent()), (gpu_vals, theme::cyan())],
                                    30.0,
                                    95.0,
                                    120.0,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .flex_1()
                                .min_w(px(280.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(14.))
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(theme::muted())
                                                .child(t(lang, "fan_chart")),
                                        )
                                        .child(fan1_display)
                                        .child(fan2_display),
                                )
                                .child(line_chart(
                                    vec![(fan1_vals, theme::accent()), (fan2_vals, theme::cyan())],
                                    1200.0,
                                    3400.0,
                                    120.0,
                                )),
                        ),
                )
        } else {
            panel()
                .child(section_title(lang, self.note_key("telemetry_history")))
                .child(notice(
                    lang,
                    if self.is_productive() {
                        "prod_unavailable_notice"
                    } else {
                        "not_connected"
                    },
                    ToastKind::Warning,
                ))
        };
        let avail_use = self.av(|a| a.cpu_usage);
        let avail_guse = self.av(|a| a.gpu_usage);
        let usage = if avail_use || avail_guse {
            div()
                .flex()
                .flex_row()
                .gap(px(14.))
                .w_full()
                .child(
                    metric_card(
                        lang,
                        "cpu_usage",
                        if avail_use {
                            format!("{:.0}", s.cpu_usage_pct)
                        } else {
                            "—".into()
                        },
                        if avail_use { "%" } else { "" },
                        if avail_use { s.cpu_usage_pct } else { 0.0 },
                        self.metric_desc("usage_desc"),
                        theme::accent(),
                    )
                    .flex_1(),
                )
                .child(
                    metric_card(
                        lang,
                        "gpu_usage",
                        if avail_guse {
                            format!("{:.0}", s.gpu_usage_pct)
                        } else {
                            "—".into()
                        },
                        if avail_guse { "%" } else { "" },
                        if avail_guse { s.gpu_usage_pct } else { 0.0 },
                        self.metric_desc("usage_desc"),
                        theme::cyan(),
                    )
                    .flex_1(),
                )
        } else {
            div()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(hero)
            .child(metrics)
            .child(usage)
            .child(config)
            .child(chart_panel)
            .into_any_element()
    }
    fn caret_element(&self) -> AnyElement {
        let bar = div()
            .w(px(1.5))
            .h(px(16.))
            .flex_none()
            .rounded(px(1.))
            .bg(theme::text());
        if !self.cursor_blink_on {
            return bar.into_any_element();
        }
        let half_ms = self.cursor_blink_ms.max(200);
        bar.with_animation(
            "text-caret-blink",
            Animation::new(Duration::from_millis(half_ms * 2))
                .repeat()
                .with_steps(2),
            |el, delta| {
                if delta < 0.25 {
                    el.opacity(1.0)
                } else {
                    el.opacity(0.0)
                }
            },
        )
        .into_any_element()
    }

    fn text_content(
        &self,
        value: &str,
        placeholder: &str,
        focused: bool,
        text_color: Rgba,
        placeholder_color: Rgba,
        size: f32,
    ) -> Div {
        let empty = value.is_empty();
        let text = div()
            .min_w(px(0.))
            .text_size(px(size))
            .text_color(if empty { placeholder_color } else { text_color })
            .truncate()
            .child(if empty {
                placeholder.to_string()
            } else {
                value.to_string()
            });
        if !focused {
            return div().flex().flex_row().items_center().child(text);
        }
        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(1.))
            .min_w(px(0.));
        if empty {
            row.child(self.caret_element()).child(text)
        } else {
            row.child(text).child(self.caret_element())
        }
    }

    fn fan_profile_selector(&self, lang: Language, cx: &mut Context<Self>) -> Div {
        let selected_display = if self.editor_name.trim().is_empty() {
            t(lang, "fan_profile_custom_unsaved").to_string()
        } else {
            self.editor_name.clone()
        };
        let standard_names: Vec<String> = self
            .cfg
            .fan_profiles
            .iter()
            .filter(|p| is_standard_fan_profile(&p.name) && !is_internal_test_fan_profile(&p.name))
            .map(|p| p.name.clone())
            .collect();
        let custom_names: Vec<String> = self
            .cfg
            .fan_profiles
            .iter()
            .filter(|p| !is_standard_fan_profile(&p.name) && !is_internal_test_fan_profile(&p.name))
            .map(|p| p.name.clone())
            .collect();
        let std_rows = standard_names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let selected = self.editor_name == *name;
                let click_name = name.clone();
                div()
                    .id(("fan-opt-std", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .truncate()
                            .child(name.clone()),
                    )
                    .when(selected, |el| {
                        el.child(svg_icon("check", 12.0, theme::accent_soft()))
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.select_fan_preset(click_name.clone(), ev, w, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let custom_rows = custom_names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let selected = self.editor_name == *name;
                let click_name = name.clone();
                div()
                    .id(("fan-opt-cus", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .truncate()
                            .child(name.clone()),
                    )
                    .when(selected, |el| {
                        el.child(svg_icon("check", 12.0, theme::accent_soft()))
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.select_fan_preset(click_name.clone(), ev, w, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let menu = div()
            .id("fan-profile-menu")
            .occlude()
            .absolute()
            .left(px(0.))
            .bottom(px(42.))
            .w(px(280.))
            .max_h(px(300.))
            .overflow_scroll()
            .scrollbar_width(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(10.))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .child(
                div()
                    .px(px(6.))
                    .pt(px(2.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t(lang, "fan_profile_standard_section")),
            )
            .children(std_rows)
            .child(
                div()
                    .px(px(6.))
                    .pt(px(4.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t(lang, "fan_profile_custom_section")),
            )
            .when(custom_rows.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(11.))
                        .text_color(theme::faint())
                        .child(t(lang, "fan_profile_none_custom")),
                )
            })
            .children(custom_rows);
        div()
            .relative()
            .w(px(230.))
            .flex_none()
            .child(
                div()
                    .id("fan-profile-select")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(theme::input_bg())
                    .border_1()
                    .border_color(if self.show_fan_profile_dropdown {
                        theme::accent()
                    } else {
                        theme::border_strong()
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.5))
                            .text_color(if self.editor_name.trim().is_empty() {
                                theme::faint()
                            } else {
                                theme::text()
                            })
                            .truncate()
                            .child(selected_display),
                    )
                    .child(svg_icon("chevron", 12.0, theme::muted()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_fan_profile_dropdown = !this.show_fan_profile_dropdown;
                        cx.notify();
                    })),
            )
            .when(self.show_fan_profile_dropdown, |el| {
                el.child(deferred(menu).with_priority(1000))
            })
    }

    fn fan_profile_dialog_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let save_display = if self.text_focus == Some(TextFocus::FanSaveName) {
            self.text_buffer.clone()
        } else {
            String::new()
        };
        let save_field = div()
            .id("fan-save-name")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(140.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if self.text_focus == Some(TextFocus::FanSaveName) {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &save_display,
                t(lang, "fan_profile_name_placeholder"),
                self.text_focus == Some(TextFocus::FanSaveName),
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                let init = if this.text_focus == Some(TextFocus::FanSaveName) {
                    this.text_buffer.clone()
                } else {
                    String::new()
                };
                this.begin_text(TextFocus::FanSaveName, init, w, cx)
            }));
        let custom_profiles: Vec<(String, UbuntuPowerMode)> = self
            .cfg
            .fan_profiles
            .iter()
            .filter(|p| !is_standard_fan_profile(&p.name) && !is_internal_test_fan_profile(&p.name))
            .map(|p| (p.name.clone(), p.effective_linked_power_profile()))
            .collect();
        let custom_rows = custom_profiles
            .iter()
            .enumerate()
            .map(|(i, (name, linked))| {
                let rename_name = name.clone();
                let delete_name = name.clone();
                div()
                    .id(("fan-dialog-row", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(theme::panel_alt())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme::muted())
                                    .child(format!(
                                        "{}: {}",
                                        t(lang, "ubuntu_power_mode"),
                                        t(lang, linked.label_key())
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .flex_none()
                            .child(button(
                                ("fan-rename-btn", i),
                                t(lang, "rename_profile"),
                                ButtonKind::Quiet,
                                true,
                                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                    this.fan_rename_start(rename_name.clone(), ev, w, cx)
                                }),
                            ))
                            .child(button(
                                ("fan-delete-btn", i),
                                t(lang, "fan_profile_delete_confirm"),
                                ButtonKind::Danger,
                                true,
                                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                    this.fan_delete_profile(delete_name.clone(), ev, w, cx)
                                }),
                            )),
                    )
            })
            .collect::<Vec<_>>();
        let linked_buttons = UbuntuPowerMode::ALL
            .iter()
            .copied()
            .enumerate()
            .map(|(i, mode)| {
                button(
                    ("fan-save-power-mode", i),
                    t(lang, mode.label_key()),
                    ButtonKind::Chip(self.fan_save_power_profile == mode),
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.fan_save_power_profile = mode;
                        cx.notify();
                    }),
                )
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let linked_selector = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .w_full()
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(t(lang, "fan_profile_linked_power")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(linked_buttons),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::faint())
                    .child(t(lang, "fan_profile_link_desc")),
            );
        let rename_row = if let Some(old) = &self.fan_rename_from {
            let display = if self.text_focus == Some(TextFocus::FanRenameName) {
                self.text_buffer.clone()
            } else {
                old.clone()
            };
            let init = old.clone();
            let field = div()
                .id("fan-rename-name")
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(140.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme::input_bg())
                .border_1()
                .border_color(theme::accent())
                .cursor_pointer()
                .child(self.text_content(
                    &display,
                    t(lang, "fan_profile_name_placeholder"),
                    self.text_focus == Some(TextFocus::FanRenameName),
                    theme::text(),
                    theme::faint(),
                    12.5,
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                    let start = if this.text_focus == Some(TextFocus::FanRenameName) {
                        this.text_buffer.clone()
                    } else {
                        init.clone()
                    };
                    this.begin_text(TextFocus::FanRenameName, start, w, cx)
                }));
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, "fan_profile_rename_title")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(field)
                        .child(button(
                            "fan-rename-confirm",
                            t(lang, "fan_profile_rename_confirm"),
                            ButtonKind::Primary,
                            true,
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.commit_rename_fan_profile(cx)
                            }),
                        ))
                        .child(button(
                            "fan-rename-cancel",
                            t(lang, "cancel"),
                            ButtonKind::Quiet,
                            true,
                            cx.listener(Self::cancel_fan_rename),
                        )),
                )
        } else {
            div()
        };
        let status_el = match &self.status {
            Some(st) => {
                let args: Vec<&str> = st.args.iter().map(|x| x.as_str()).collect();
                div()
                    .flex()
                    .w_full()
                    .justify_center()
                    .child(compact_notice_fmt(lang, st.key, &args, st.kind))
            }
            None => div(),
        };
        let card = panel()
            .w(px(560.))
            .p(px(24.))
            .gap(px(12.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "fan_profile_dialog_title")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(t(lang, "fan_profile_standard_protected")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(save_field)
                    .child(button(
                        "fan-do-save",
                        t(lang, "save_curve"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| this.commit_save_fan_profile(cx)),
                    )),
            )
            .child(linked_selector)
            .when(self.fan_rename_from.is_some(), |el| el.child(rename_row))
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t(lang, "fan_profile_custom_section")),
            )
            .when(custom_rows.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::faint())
                        .child(t(lang, "fan_profile_none_custom")),
                )
            })
            .children(custom_rows)
            .child(status_el)
            .child(div().flex().justify_end().w_full().child(button(
                "fan-dialog-close",
                t(lang, "close"),
                ButtonKind::Normal,
                true,
                cx.listener(Self::close_fan_profile_dialog),
            )));
        div()
            .id("fan-profile-dialog-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn rgb_profile_selector(&self, lang: Language, cx: &mut Context<Self>) -> Div {
        let selected_display = if self.rgb_preview.name.trim().is_empty() {
            t(lang, "rgb_no_profile").to_string()
        } else {
            self.rgb_preview.name.clone()
        };
        let rows = self
            .cfg
            .rgb_profiles
            .iter()
            .enumerate()
            .map(|(i, rp)| {
                let selected = rp.name == self.rgb_preview.name;
                let name = rp.name.clone();
                let label = format!("{} · {}", rp.name, t(lang, rp.effect.key()));
                div()
                    .id(("rgb-opt", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_1()
                    .border_color(if selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .truncate()
                            .child(label),
                    )
                    .when(selected, |el| {
                        el.child(svg_icon("check", 12.0, theme::accent_soft()))
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.rgb_select_profile(name.clone(), ev, w, cx);
                        this.show_rgb_profile_dropdown = false;
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let menu = div()
            .id("rgb-profile-menu")
            .occlude()
            .absolute()
            .left(px(0.))
            .bottom(px(42.))
            .w(px(300.))
            .max_h(px(280.))
            .overflow_scroll()
            .scrollbar_width(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(10.))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .children(rows);
        div()
            .relative()
            .w(px(250.))
            .flex_none()
            .child(
                div()
                    .id("rgb-profile-select")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(theme::input_bg())
                    .border_1()
                    .border_color(if self.show_rgb_profile_dropdown {
                        theme::accent()
                    } else {
                        theme::border_strong()
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.5))
                            .text_color(if self.rgb_preview.name.trim().is_empty() {
                                theme::faint()
                            } else {
                                theme::text()
                            })
                            .truncate()
                            .child(selected_display),
                    )
                    .child(svg_icon("chevron", 12.0, theme::muted()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_rgb_profile_dropdown = !this.show_rgb_profile_dropdown;
                        cx.notify();
                    })),
            )
            .when(self.show_rgb_profile_dropdown, |el| {
                el.child(deferred(menu).with_priority(1000))
            })
    }

    fn fan_live_panel(&self, lang: Language, cx: &mut Context<Self>) -> Div {
        const FAN_SVG: &[u8] = include_bytes!("../assets/fan.svg");
        let tel = self.telemetry_view();
        let has_fan = self.av(|a| a.fan1);
        let has_pwm = self.av(|a| a.fan1_pwm);
        let rpm = if has_fan { tel.fan1_rpm } else { 0 };
        let pwm = if has_pwm { tel.fan1_pwm_pct } else { 0 };
        let cpu = tel.cpu_temp_c;
        let gpu = tel.gpu_temp_c;
        let fs_boost = if self.is_productive() {
            self.productive.as_ref().and_then(|p| p.fan_status.as_ref())
        } else {
            None
        };
        let boost_available = if self.is_productive() {
            fs_boost.map(|f| f.boost_telemetry_ok).unwrap_or(false)
        } else {
            true
        };
        let boost_consistent = if self.is_productive() {
            fs_boost.map(|f| f.boost_consistent).unwrap_or(false)
        } else {
            true
        };
        let boost_active = if self.is_productive() {
            fs_boost.map(|f| f.boost_active).unwrap_or(false)
        } else {
            self.mock.fan_boost_active
        };
        let boost_control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if !boost_available || !boost_consistent {
                        theme::muted()
                    } else if boost_active {
                        theme::accent()
                    } else {
                        theme::muted()
                    })
                    .child(if !boost_available || !boost_consistent {
                        t(lang, "prod_unknown").to_string()
                    } else if boost_active {
                        t(lang, "fan_boost_on").to_string()
                    } else {
                        t(lang, "fan_boost_off").to_string()
                    }),
            )
            .child(toggle_switch(
                "fan-boost-toggle",
                boost_active && boost_consistent,
                self.can_request_write()
                    && self.pending.is_none()
                    && boost_available
                    && boost_consistent,
                cx.listener(Self::toggle_fan_boost),
            ));
        let accent = if pwm >= 70 {
            theme::danger()
        } else if pwm >= 45 {
            theme::warning()
        } else {
            theme::accent()
        };
        let period_ms = if rpm > 0 {
            (60_000.0 / rpm as f32 * 22.0).clamp(180.0, 1600.0)
        } else if pwm > 0 {
            1400.0
        } else {
            0.0
        };
        let rotor: AnyElement = if period_ms > 0.0 {
            let dur = Duration::from_millis(period_ms as u64);
            svg()
                .data(FAN_SVG)
                .size(px(124.))
                .flex_none()
                .text_color(accent)
                .with_animation(
                    "fan-live-spin",
                    Animation::new(dur).repeat().with_max_fps(10.0),
                    |svg, delta| {
                        svg.with_transformation(Transformation::rotate(radians(
                            delta * std::f32::consts::TAU,
                        )))
                    },
                )
                .into_any_element()
        } else {
            svg()
                .data(FAN_SVG)
                .size(px(124.))
                .flex_none()
                .text_color(theme::muted())
                .into_any_element()
        };
        let live_row = |title_key: &'static str, control: Div| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .py(px(7.))
                .border_b_1()
                .border_color(theme::border())
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .truncate()
                        .child(t(lang, title_key)),
                )
                .child(div().flex().flex_none().items_center().child(control))
        };
        panel()
            .w(px(270.))
            .flex_none()
            .items_center()
            .child(section_title(lang, "fan_live_title"))
            .child(
                div()
                    .relative()
                    .size(px(156.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .border_color(accent.opacity(0.45))
                    .bg(theme::panel_alt())
                    .child(rotor),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(32.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(accent)
                            .child(if has_pwm {
                                format!("{pwm} %")
                            } else {
                                t(lang, "prod_unknown").to_string()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(t(lang, "fan_live_fan_power")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(px(4.))
                    .child(live_row(
                        "cpu_temp",
                        pill(
                            if self.av(|a| a.cpu_temp) {
                                format!("{cpu:.0} °C")
                            } else {
                                t(lang, "prod_unknown").to_string()
                            },
                            self.av(|a| a.cpu_temp),
                        ),
                    ))
                    .child(live_row(
                        "gpu_temp",
                        pill(
                            if self.av(|a| a.gpu_temp) {
                                format!("{gpu:.0} °C")
                            } else {
                                t(lang, "prod_unknown").to_string()
                            },
                            self.av(|a| a.gpu_temp),
                        ),
                    ))
                    .child(live_row(
                        "primary_fan",
                        pill(
                            if has_fan {
                                format!("{rpm} RPM")
                            } else {
                                t(lang, "prod_unknown").to_string()
                            },
                            has_fan,
                        ),
                    ))
                    .child(live_row(
                        "secondary_fan",
                        pill(
                            if has_fan {
                                format!("{} RPM", tel.fan2_rpm)
                            } else {
                                t(lang, "prod_unknown").to_string()
                            },
                            has_fan,
                        ),
                    ))
                    .child(live_row("fan_boost", boost_control)),
            )
    }

    fn cooling(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        // fan curve editor
        let plot_w = 540.0f32;
        let plot_h = 214.0f32;
        let left = 44.0f32;
        let top = 16.0f32;
        let x_of = |temp: u8| left + ((temp as f32 - 20.0) / 80.0).clamp(0.0, 1.0) * plot_w;
        let y_of = |duty: u8| top + (1.0 - duty as f32 / 100.0) * plot_h;
        let temps = self.editor_temps;
        let gpu_temps = self.editor_gpu_temps;
        let cpu_curve = self.editor_cpu;
        let gpu_curve = self.editor_gpu;
        let chart_temps = if self.active_curve == ActiveScope::Cpu {
            temps
        } else {
            gpu_temps
        };
        let cpu_pts: Vec<(f32, f32)> = temps
            .iter()
            .zip(cpu_curve.iter())
            .map(|(t, d)| (x_of(*t), y_of(*d)))
            .collect();
        let gpu_pts: Vec<(f32, f32)> = gpu_temps
            .iter()
            .zip(gpu_curve.iter())
            .map(|(t, d)| (x_of(*t), y_of(*d)))
            .collect();
        let obs_cpu = self.telemetry_view().cpu_temp_c;
        let obs_gpu = self.telemetry_view().gpu_temp_c;
        let cpu_pts_c = cpu_pts.clone();
        let gpu_pts_c = gpu_pts.clone();
        let chart_canvas = canvas(
            move |_, _, _| {},
            move |bounds, _, window, _| {
                let ox = bounds.origin.x;
                let oy = bounds.origin.y;
                for i in 0..=4 {
                    let y = top + plot_h * i as f32 / 4.0;
                    let b = Bounds {
                        origin: point(ox + px(left), oy + px(y)),
                        size: size(px(plot_w), px(1.0)),
                    };
                    window.paint_quad(quad(
                        b,
                        px(0.),
                        rgb(0x353b45),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                }
                for temp in chart_temps {
                    let x = left + ((temp as f32 - 20.0) / 80.0).clamp(0.0, 1.0) * plot_w;
                    let b = Bounds {
                        origin: point(ox + px(x), oy + px(top)),
                        size: size(px(1.0), px(plot_h)),
                    };
                    window.paint_quad(quad(
                        b,
                        px(0.),
                        rgb(0x292d37),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                }
                let mut draw_line = |pts: &Vec<(f32, f32)>, color: Rgba| {
                    if pts.len() < 2 {
                        return;
                    }
                    let mut builder = PathBuilder::stroke(px(2.5));
                    for (i, (x, y)) in pts.iter().enumerate() {
                        let p = point(ox + px(*x), oy + px(*y));
                        if i == 0 {
                            builder.move_to(p);
                        } else {
                            builder.line_to(p);
                        }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, color);
                    }
                };
                draw_line(&gpu_pts_c, theme::cyan().opacity(0.85));
                draw_line(&cpu_pts_c, theme::accent());
                for (temp, color) in [(obs_cpu, theme::accent()), (obs_gpu, theme::cyan())] {
                    let x = left + ((temp - 20.0) / 80.0).clamp(0.0, 1.0) * plot_w;
                    let b = Bounds {
                        origin: point(ox + px(x), oy + px(top)),
                        size: size(px(1.2), px(plot_h)),
                    };
                    window.paint_quad(quad(
                        b,
                        px(0.),
                        color.opacity(0.5),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                }
            },
        )
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(600.))
        .h(px(260.));
        let active_pts = if self.active_curve == ActiveScope::Cpu {
            cpu_pts.clone()
        } else {
            gpu_pts.clone()
        };
        let active_color = if self.active_curve == ActiveScope::Cpu {
            theme::accent()
        } else {
            theme::cyan()
        };
        let points: Vec<AnyElement> = (0..6)
            .map(|i| {
                let (x, y) = active_pts[i];
                let selected = self.selected_point == i;
                div()
                    .id(("curve-point", i))
                    .absolute()
                    .left(px(x - 8.))
                    .top(px(y - 8.))
                    .size(px(16.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if selected {
                        rgb(0xffffff)
                    } else {
                        active_color
                    })
                    .border_2()
                    .border_color(if selected {
                        active_color
                    } else {
                        rgb(0x0e1014)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                            this.selected_point = i;
                            this.start_curve_drag(i, ev, w, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(Self::on_curve_drag_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::end_curve_drag))
                    .into_any_element()
            })
            .collect();
        let y_labels = [
            ("100", top),
            ("75", top + plot_h * 0.25),
            ("50", top + plot_h * 0.5),
            ("25", top + plot_h * 0.75),
            ("0", top + plot_h),
        ];
        let mut labels = div()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .w(px(600.))
            .h(px(260.));
        for (txt, y) in y_labels {
            labels = labels.child(
                div()
                    .absolute()
                    .left(px(8.))
                    .top(px(y - 7.))
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!("{txt}%")),
            );
        }
        for (i, temp) in chart_temps.iter().enumerate() {
            let x = x_of(*temp);
            labels = labels.child(
                div()
                    .absolute()
                    .left(px((x - 13.).max(30.)))
                    .top(px(236.))
                    .w(px(34.))
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!("{temp}°")),
            );
            let _ = i;
        }
        let chart = div()
            .id("fan-chart")
            .relative()
            .w(px(600.))
            .h(px(260.))
            .child(chart_canvas)
            .child(labels)
            .children(points)
            .on_mouse_move(cx.listener(Self::on_curve_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_curve_drag));
        let sel_i = self.selected_point;
        let point_chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.))
            .flex_1()
            .min_w(px(0.))
            .children((0..6).map(|i| {
                let temp = if self.active_curve == ActiveScope::Cpu {
                    temps[i]
                } else {
                    gpu_temps[i]
                };
                let duty = if self.active_curve == ActiveScope::Cpu {
                    cpu_curve[i]
                } else {
                    gpu_curve[i]
                };
                div()
                    .id(("curve-chip", i))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(2.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .border_1()
                    .cursor_pointer()
                    .bg(if sel_i == i {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_color(if sel_i == i {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::muted())
                            .child(format!("{} °C", temp)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(format!("{duty} %")),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.selected_point = i;
                        cx.notify();
                    }))
                    .into_any_element()
            }));
        let status_slot: AnyElement = match &self.status {
            Some(st) => {
                let args: Vec<&str> = st.args.iter().map(|x| x.as_str()).collect();
                compact_notice_fmt(lang, st.key, &args, st.kind).into_any_element()
            }
            None => div().into_any_element(),
        };
        let sys_state = self.system_state();
        let fan_state = &sys_state.fan;
        let active_custom = fan_state.applies_curve() || fan_state.boost_active;
        let active_mode_text = self.fan_effective_text(lang, fan_state);
        let active_label = tf(lang, "fan_active_value", &[&active_mode_text]);
        let selected_editor_profile = FanProfile {
            name: self.editor_name.clone(),
            temps: self.editor_temps,
            gpu_temps: Some(self.editor_gpu_temps),
            cpu_curve: self.editor_cpu,
            gpu_curve: self.editor_gpu,
            hysteresis_up: self.editor_hyst_up,
            hysteresis_down: self.editor_hyst_down,
            linked_power_profile: Some(self.editor_linked_power_mode()),
        };
        let editor_view = derive_fan_editor_view(
            &self.editor_name,
            &selected_editor_profile,
            self.cfg.custom_fan_profile.as_ref(),
            &self.cfg.fan_profiles,
            fan_state,
        );
        let editor_status_pill = if editor_view.dirty {
            pill(t(lang, "profile_unapplied_changes"), false)
        } else if !editor_view.applied {
            pill(t(lang, "profile_not_applied"), false)
        } else {
            pill(t(lang, "profile_is_applied"), true)
        };
        let mut header_right = div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.))
            .child(pill(active_label, active_custom));
        let actual_ubuntu = self.actual_ubuntu_power_mode();
        if self.is_productive() {
            let actual_text = actual_ubuntu
                .map(|m| self.ubuntu_mode_text(lang, m))
                .unwrap_or_else(|| t(lang, "state_unknown").to_string());
            header_right = header_right.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!("{}: {}", t(lang, "ubuntu_power_mode"), actual_text)),
            );
        }
        if fan_state.boost_active {
            header_right = header_right.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!(
                        "{}: {}",
                        t(lang, "base_profile"),
                        self.fan_mode_text(lang, &fan_state.underlying)
                    )),
            );
        }
        if let Some(fb) = &fan_state.thermal_fallback {
            header_right = header_right.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::warning())
                    .child(format!(
                        "{}: {}",
                        t(lang, "thermal_fallback_reason"),
                        t(lang, fb.reason_key)
                    )),
            );
            if let Some(actual) = actual_ubuntu
                && actual != UbuntuPowerMode::Balanced
            {
                header_right = header_right.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::warning())
                        .child(tf(
                            lang,
                            "power_profile_switch_failed",
                            &[
                                t(lang, UbuntuPowerMode::Balanced.label_key()),
                                t(lang, actual.label_key()),
                            ],
                        )),
                );
            }
        }
        let linked_mode = self.editor_linked_power_mode();
        let profile_selector = div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(t(lang, "selected_profile")),
            )
            .child(self.fan_profile_selector(lang, cx))
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!(
                        "{}: {}",
                        t(lang, "fan_profile_linked_power"),
                        t(lang, linked_mode.label_key())
                    )),
            );
        let editors = panel()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .w_full()
                    .child(section_title(lang, "curve_editor"))
                    .child(header_right),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(t(lang, "curve_editor_desc")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .h(px(36.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.))
                            .flex_none()
                            .child(button(
                                "curve-cpu",
                                t(lang, "curve_cpu"),
                                ButtonKind::Chip(self.active_curve == ActiveScope::Cpu),
                                true,
                                cx.listener(|this, ev: &ClickEvent, w, cx| {
                                    this.cycle_active_curve(ActiveScope::Cpu, ev, w, cx)
                                }),
                            ))
                            .child(button(
                                "curve-gpu",
                                t(lang, "curve_gpu"),
                                ButtonKind::Chip(self.active_curve == ActiveScope::Gpu),
                                true,
                                cx.listener(|this, ev: &ClickEvent, w, cx| {
                                    this.cycle_active_curve(ActiveScope::Gpu, ev, w, cx)
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.))
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(status_slot),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .items_center()
                            .w(px(190.))
                            .flex_none()
                            .child(button(
                                "reset-curve",
                                t(lang, "reset_curve"),
                                ButtonKind::Quiet,
                                true,
                                cx.listener(Self::reset_editor_curve),
                            )),
                    ),
            )
            .child(div().flex().w_full().justify_center().child(chart))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(point_chips),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(profile_selector)
                    .child(editor_status_pill)
                    .child(button(
                        "save-curve",
                        t(lang, "save_curve"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::open_fan_profile_dialog),
                    ))
                    .child(button(
                        "apply-curve",
                        t(lang, "apply_curve"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(Self::apply_curve),
                    ))
                    .child(button(
                        "restore-auto",
                        t(lang, "restore_firmware_auto"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::restore_fan_automatic),
                    )),
            );
        let fan_fault = self.snapshot().fault
            || self
                .productive
                .as_ref()
                .and_then(|p| p.fan_status.as_ref())
                .map(|f| f.fault)
                .unwrap_or(false);
        let fault_notice = if fan_fault {
            Some(notice(lang, "fan_fault_notice", ToastKind::Warning))
        } else {
            None
        };
        let thermal_notice = if self.is_productive() {
            self.productive
                .as_ref()
                .and_then(|p| p.thermal_safety_notice_key())
                .map(|k| notice(lang, k, ToastKind::Warning))
        } else {
            None
        };
        let hw_unavailable = !self.snapshot().available || !self.snapshot().supported;
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .when_some(fault_notice, |el, b| el.child(b))
            .when_some(thermal_notice, |el, b| el.child(b))
            .when(hw_unavailable, |el| {
                el.child(notice(
                    lang,
                    "status_hardware_unavailable",
                    ToastKind::Warning,
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(16.))
                    .items_start()
                    .w_full()
                    .child(editors.flex_1().min_w(px(632.)))
                    .child(self.fan_live_panel(lang, cx)),
            )
            .into_any_element()
    }
}
fn format_log_line(msg: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    let ts = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    let low = msg.to_lowercase();
    let sev = if [
        "failed", "error", "blocked", "rejected", "hazard", "denied", "fault",
    ]
    .iter()
    .any(|k| low.contains(k))
        && !low.contains("no fault")
        && !low.contains("0 fault")
    {
        "ERROR"
    } else if ["warning", "warn", "partial", "refused", "unavailable"]
        .iter()
        .any(|k| low.contains(k))
    {
        "WARN"
    } else {
        "INFO"
    };
    let comp = if low.contains("rgb") || low.contains("music") || low.contains("keyboard") {
        "rgb"
    } else if low.contains("fan") || low.contains("cooling") {
        "cooling"
    } else if low.contains("battery") {
        "battery"
    } else if low.contains("hibernate") {
        "hibernate"
    } else if low.contains("turbo") || low.contains("performance") {
        "performance"
    } else if low.contains("helper") || low.contains("pkexec") {
        "helper"
    } else {
        "app"
    };
    let body = msg
        .strip_prefix("INFO ")
        .or_else(|| msg.strip_prefix("WARN "))
        .or_else(|| msg.strip_prefix("ERROR "))
        .map(|rest| rest.split_once(' ').map(|(_, b)| b).unwrap_or(rest))
        .unwrap_or(msg);
    format!("[{ts}] [{sev}] [{comp}] {body}")
}

fn read_cursor_blink_settings() -> (bool, u64) {
    let on = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "cursor-blink"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| !s.trim().eq_ignore_ascii_case("false"))
        .unwrap_or(true);
    let ms = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "cursor-blink-time"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1200)
        .clamp(200, 4000);
    (on, ms)
}

fn is_standard_fan_profile(name: &str) -> bool {
    ["Quiet", "Balanced", "Performance"]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name.trim()))
}

fn is_internal_test_fan_profile(name: &str) -> bool {
    ["Test Sanft", "Test Mittel", "Test Warm"]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name.trim()))
}

fn compact_notice_fmt(lang: Language, key: &str, args: &[&str], tone: ToastKind) -> Div {
    let (bg, border, fg, icon_name) = match tone {
        ToastKind::Error => (
            theme::danger_dim(),
            theme::danger().opacity(0.45),
            theme::danger(),
            "warning",
        ),
        ToastKind::Warning => (
            theme::warning_dim(),
            theme::warning().opacity(0.45),
            theme::warning(),
            "warning",
        ),
        ToastKind::Success => (
            theme::success_dim(),
            theme::success().opacity(0.45),
            theme::success(),
            "check",
        ),
        ToastKind::Info => (
            theme::accent_dim(),
            theme::accent_border().opacity(0.65),
            theme::accent_soft(),
            "info",
        ),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .min_w(px(0.))
        .max_w(px(460.))
        .px(px(10.))
        .py(px(4.))
        .rounded(px(7.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .child(svg_icon(icon_name, 13.0, fg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(11.5))
                .text_color(fg)
                .truncate()
                .child(tf(lang, key, args)),
        )
}

impl LccApp {
    fn preview_key_color(&self, k: &crate::keyboard_layout::KeyDef, idx: usize) -> Rgba {
        let p = &self.rgb_preview;
        if !p.power {
            return rgb(0x0a0c10);
        }
        let level = (p.brightness_level.min(4) + 1) as f32 / 5.0;
        let phase = self.rgb_phase as f32 * 0.16 * (p.speed_level as f32);
        let slots = &p.reactive_slots;
        match p.effect {
            RgbEffect::UserMode => scale_hex(
                p.colors.get(k.id).map(|s| s.as_str()).unwrap_or("#000000"),
                0.5 + 0.5 * level,
            ),
            RgbEffect::Single => scale_hex(&p.global_color, 0.55 + 0.45 * level),
            RgbEffect::Breathing => {
                // Breathing is a smooth brightness pulse on the saved single color;
                // it must not cycle through palette slots or change hue per breath.
                let b = 0.55 + 0.35 * (phase * 0.7).sin();
                scale_hex(&p.global_color, (b * level).clamp(0.08, 1.0))
            }
            RgbEffect::Wave => {
                let axis = match p.direction {
                    Direction::Left => -k.x,
                    Direction::Up => -k.y * 2.0,
                    Direction::Down => k.y * 2.0,
                    _ => k.x,
                };
                let pos =
                    (axis * 0.22 - phase * 0.8).rem_euclid(p.reactive_slots.len() as f32) as usize;
                let c = &p.reactive_slots[pos % p.reactive_slots.len()];
                scale_hex(c, (0.45 + 0.55 * level).clamp(0.15, 1.0))
            }
            RgbEffect::Rainbow => hsl_color(
                k.x * 19.0 + k.y * 7.0 + phase * 24.0,
                0.82,
                0.20 + 0.34 * level,
            ),
            RgbEffect::Reactive | RgbEffect::Ripple | RgbEffect::Spark | RgbEffect::Aurora => {
                let c = slots[(idx + (phase as usize)) % slots.len()].clone();
                scale_hex(&c, 0.55 + 0.45 * level)
            }
            RgbEffect::Raindrop | RgbEffect::Marquee => {
                let c = slots[((k.x as usize) / 3 + (phase as usize)) % slots.len()].clone();
                scale_hex(&c, 0.55 + 0.45 * level)
            }
            RgbEffect::Music => {
                let Some(hw_id) = rgb_mapping::hardware_id_for_ui(k.id) else {
                    return rgb(0x07090d);
                };
                // Static editing preview: show the configured colors for every
                // key, never the live equalizer frames streaming to the keyboard.
                // Hardware row 0 = physical bottom row, row 5 = top.
                let hw_row = 5usize.saturating_sub((hw_id as usize) / 21);
                let base = if p.music_color_mode == MusicColorMode::Custom {
                    p.music_custom_colors
                        .get(k.id)
                        .cloned()
                        .unwrap_or_else(|| "#000000".into())
                } else {
                    let n = p.music_colors.len();
                    let color_idx = ((hw_row * n) / 6).min(n - 1);
                    p.music_colors[color_idx].clone()
                };
                scale_hex(&base, 0.55 + 0.45 * level)
            }
            RgbEffect::Gaming => {
                // Native Gaming pattern: WASD and arrow keys lit, all other keys off.
                let slot = match k.id {
                    "KeyW" | "ArrowUp" => Some(0),
                    "KeyA" | "ArrowLeft" => Some(1),
                    "KeyS" | "ArrowDown" => Some(2),
                    "KeyD" | "ArrowRight" => Some(3),
                    _ => None,
                };
                match slot {
                    Some(i) => scale_hex(&p.gaming_colors[i], 0.55 + 0.45 * level),
                    None => rgb(0x07090d),
                }
            }
        }
    }

    fn rgb_inactivity_timeout_selector(
        &self,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = self.rgb_inactivity.timeout;
        let rows = RgbInactivityTimeout::ALL
            .into_iter()
            .enumerate()
            .map(|(i, option)| {
                let is_selected = option == selected;
                div()
                    .id(("rgb-inactivity-opt", i))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if is_selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_1()
                    .border_color(if is_selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::text())
                            .child(t(lang, option.label_key())),
                    )
                    .when(is_selected, |el| {
                        el.child(svg_icon("check", 12.0, theme::accent_soft()))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_rgb_inactivity_timeout(option, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let scroll_handle = self.rgb_inactivity_scroll.clone();
        let dragging = self.rgb_inactivity_scroll_drag.is_some();
        let thumb_color = if dragging {
            theme::muted()
        } else {
            theme::muted().opacity(0.6)
        };
        let bar_canvas = canvas(
            move |_, _, _| {},
            move |bounds, _, window, _| {
                let viewport_h = f32::from(scroll_handle.bounds().size.height);
                let g = scrollbar::geometry(
                    viewport_h,
                    f32::from(scroll_handle.max_offset().y),
                    f32::from(scroll_handle.offset().y),
                );
                if !g.visible {
                    return;
                }
                let x = f32::from(bounds.origin.x);
                let y = f32::from(bounds.origin.y) + scrollbar::SCROLLBAR_INSET + g.thumb_top;
                let w = f32::from(bounds.size.width).max(1.0);
                let thumb = Bounds {
                    origin: point(px(x), px(y)),
                    size: size(px(w), px(g.thumb_height)),
                };
                window.paint_quad(quad(
                    thumb,
                    px(scrollbar::SCROLLBAR_WIDTH / 2.0),
                    thumb_color,
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            },
        )
        .w_full()
        .h_full();
        let scrollbar = div()
            .id("rgb-inactivity-scrollbar")
            .occlude()
            .absolute()
            .right(px(0.))
            .top(px(0.))
            .bottom(px(0.))
            .w(px(scrollbar::SCROLLBAR_WIDTH))
            .cursor_pointer()
            .hover(|st| st.bg(rgba(0xffffff0d)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::rgb_inactivity_scrollbar_down),
            )
            .child(bar_canvas);
        // Four rows of 30px plus three 4px gaps = 132px viewport. The other
        // four options are reachable via wheel/touchpad or the visible bar.
        let scroll_viewport = div()
            .relative()
            .w_full()
            .h(px(132.))
            .child(
                div()
                    .id("rgb-inactivity-scroll")
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .overflow_y_scroll()
                    .scrollbar_width(px(8.))
                    .track_scroll(&self.rgb_inactivity_scroll)
                    .children(rows),
            )
            .child(scrollbar);
        let menu = div()
            .id("rgb-inactivity-menu")
            .occlude()
            .absolute()
            .right(px(0.))
            .top(px(42.))
            .w(px(210.))
            .flex()
            .flex_col()
            .p(px(8.))
            .rounded(px(10.))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border_strong())
            .child(scroll_viewport);
        div()
            .relative()
            .w(px(150.))
            .flex_none()
            .child(
                div()
                    .id("rgb-inactivity-select")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(theme::input_bg())
                    .border_1()
                    .border_color(if self.show_rgb_inactivity_dropdown {
                        theme::accent()
                    } else {
                        theme::border_strong()
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(12.5))
                            .text_color(theme::text())
                            .truncate()
                            .child(t(lang, selected.label_key())),
                    )
                    .child(svg_icon("chevron", 12.0, theme::muted()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_rgb_inactivity_dropdown(cx);
                    })),
            )
            .when(self.show_rgb_inactivity_dropdown, |el| {
                el.child(deferred(menu).with_priority(1000))
            })
    }

    fn toggle_rgb_inactivity_dropdown(&mut self, cx: &mut Context<Self>) {
        let opening = !self.show_rgb_inactivity_dropdown;
        self.show_rgb_inactivity_dropdown = opening;
        if opening {
            let selected = self.rgb_inactivity.timeout;
            let idx = RgbInactivityTimeout::ALL
                .iter()
                .position(|option| *option == selected)
                .unwrap_or(0);
            self.rgb_inactivity_scroll_drag = None;
            self.rgb_inactivity_scroll.scroll_to_item(idx);
        } else {
            self.rgb_inactivity_scroll_drag = None;
        }
        cx.notify();
    }

    fn rgb_inactivity_scrollbar_down(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let h = &self.rgb_inactivity_scroll;
        let bounds = h.bounds();
        let viewport_y = f32::from(bounds.origin.y);
        let viewport_h = f32::from(bounds.size.height);
        let max_y = f32::from(h.max_offset().y);
        let offset_y = f32::from(h.offset().y);
        let pointer_y = f32::from(ev.position.y);
        if let Some(drag) = ScrollbarDrag::from_pointer(
            pointer_y,
            viewport_h,
            viewport_y,
            max_y,
            offset_y,
        ) {
            self.rgb_inactivity_scroll_drag = Some(drag);
            let next_offset = drag.offset_for_pointer(pointer_y);
            h.set_offset(point(px(0.), px(next_offset)));
            cx.notify();
        }
    }

    fn rgb_inactivity_scrollbar_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.rgb_inactivity_scroll_drag else {
            return;
        };
        let next_offset = drag.offset_for_pointer(f32::from(ev.position.y));
        self.rgb_inactivity_scroll
            .set_offset(point(px(0.), px(next_offset)));
        cx.notify();
    }

    fn rgb_inactivity_scrollbar_drag_end(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rgb_inactivity_scroll_drag.take().is_some() {
            cx.notify();
        }
    }

    fn keyboard_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let p = &self.rgb_preview;
        let inactivity_selector = self.rgb_inactivity_timeout_selector(lang, cx);
        let custom = p.effect == RgbEffect::UserMode
            || (p.effect == RgbEffect::Music && p.music_color_mode == MusicColorMode::Custom);
        // The deck keeps its exact 19.2 x 6.54 design units and proportional key
        // spacing/text at the reference 48 px unit, but scales uniformly down to
        // the available container width on narrower windows. Container queries
        // use logical pixels, so Wayland scale factors and different resolutions
        // work without any fixed pixel assumptions. Hit targets, tooltips and
        // click listeners stay on the same key elements/IDs.
        let max_deck_w = crate::keyboard_layout::DECK_WIDTH_UNITS
            * crate::keyboard_layout::MAX_KEY_UNIT_PX;
        let deck_aspect = crate::keyboard_layout::DECK_WIDTH_UNITS
            / crate::keyboard_layout::DECK_HEIGHT_UNITS;
        let key_visuals: Vec<(Rgba, bool, Rgba)> = KEYS
            .iter()
            .enumerate()
            .map(|(idx, k)| {
                let bg = self.preview_key_color(k, idx);
                let selected = custom && self.selected_keys.contains(k.id);
                let label_color = if p.power {
                    text_on_rgb(bg)
                } else {
                    theme::faint()
                };
                (bg, selected, label_color)
            })
            .collect();
        let key_clicks: Vec<_> = KEYS
            .iter()
            .map(|k| {
                let key_id = k.id;
                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                    this.click_key(key_id.to_string(), ev, w, cx)
                })
            })
            .collect();
        let deck = container_query(move |size, _window, _cx| {
            let (deck_w, unit, scale) =
                crate::keyboard_layout::deck_layout_for_width(f32::from(size.width));
            let gap = crate::keyboard_layout::KEY_GAP_PX * scale;
            let keys: Vec<AnyElement> = KEYS
                .iter()
                .enumerate()
                .zip(key_visuals)
                .zip(key_clicks)
                .map(|(((idx, k), (bg, selected, label_color)), click)| {
                    div()
                        .id(("key", idx))
                        .absolute()
                        .left(px(k.x * unit + gap * 0.5))
                        .top(px(k.y * unit + gap * 0.5))
                        .w(px((k.w * unit - gap).max(12. * scale)))
                        .h(px((k.h * unit - gap).max(12. * scale)))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .rounded(px(6. * scale))
                        .border_1()
                        .cursor_pointer()
                        .bg(bg)
                        .border_color(if selected {
                            selection_border_on(bg)
                        } else {
                            rgb(0x46505e).opacity(0.75)
                        })
                        .when(selected, |el| el.border_2())
                        .when(k.kind == "mod" || k.kind == "iso", |el| {
                            el.bg(bg.opacity(0.92))
                        })
                        .child(if !k.secondary.is_empty() {
                            div()
                                .w_full()
                                .px(px(4. * scale))
                                .text_size(px(7.5 * scale))
                                .text_color(label_color.opacity(0.78))
                                .child(k.secondary.to_string())
                        } else {
                            div()
                        })
                        .child(
                            div()
                                .text_size(px(if k.label.chars().count() > 4 {
                                    8.5 * scale
                                } else {
                                    10.5 * scale
                                }))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(label_color)
                                .child(k.label.to_string()),
                        )
                        .tooltip(tip(format!("{} · {}", k.label, k.id)))
                        .on_click(click)
                        .into_any_element()
                })
                .collect();
            let deck_h = crate::keyboard_layout::DECK_HEIGHT_UNITS * unit;
            div()
                .relative()
                .w(px(deck_w))
                .h(px(deck_h))
                .rounded(px(10. * scale))
                .bg(rgb(0x0b0d11))
                .border_1()
                .border_color(theme::border())
                .children(keys)
                .into_any_element()
        })
        .w_full()
        .h_auto()
        .max_w(px(max_deck_w))
        .aspect_ratio(deck_aspect);
        let toolbar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.))
            .items_center()
            .w_full()
            .child(div().flex_1())
            .child(button(
                "rgb-wasd",
                t(lang, "group_wasd"),
                ButtonKind::Quiet,
                custom,
                cx.listener(Self::rgb_group_wasd),
            ))
            .child(button(
                "rgb-arrows",
                t(lang, "group_arrows"),
                ButtonKind::Quiet,
                custom,
                cx.listener(Self::rgb_group_arrows),
            ))
            .child(button(
                "rgb-numpad",
                t(lang, "group_numpad"),
                ButtonKind::Quiet,
                custom,
                cx.listener(Self::rgb_group_numpad),
            ))
            .child(button(
                "rgb-all",
                t(lang, "all"),
                ButtonKind::Normal,
                custom,
                cx.listener(Self::rgb_group_all),
            ))
            .child(button(
                "rgb-clear",
                t(lang, "clear"),
                ButtonKind::Quiet,
                custom,
                cx.listener(Self::rgb_clear),
            ));
        let status_slot: AnyElement = match &self.status {
            Some(st) => {
                let args: Vec<&str> = st.args.iter().map(|x| x.as_str()).collect();
                compact_notice_fmt(lang, st.key, &args, st.kind).into_any_element()
            }
            None => div().into_any_element(),
        };
        let keyboard_panel = panel()
            .p(px(20.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .h(px(36.))
                    .w_full()
                    .child(section_title(lang, "rgb_layout_title"))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.))
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(status_slot),
                    )
                    .when(custom, |el| {
                        el.child(pill(
                            tf(
                                lang,
                                "keys_selected",
                                &[&self.selected_keys.len().to_string()],
                            ),
                            true,
                        ))
                    })
                    .child(button(
                        "rgb-layout-open",
                        t(lang, "layout_mapping_show"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::toggle_rgb_mapping),
                    )),
            )
            .child(toolbar)
            .child(div().flex().w_full().justify_center().child(deck))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(14.))
                    .items_center()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.))
                            .items_center()
                            .child(
                                div()
                                    .size(px(9.))
                                    .rounded(px(2.))
                                    .bg(theme::accent())
                                    .border_1()
                                    .border_color(rgb(0xffffff)),
                            )
                            .child(t(lang, "legend_selected")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.))
                            .items_center()
                            .child(div().size(px(9.)).rounded(px(2.)).bg(theme::cyan()))
                            .child(t(lang, "legend_lit")),
                    ),
            );

        // color panel
        let palette = [
            "#FF0000", "#FF8000", "#FFFF00", "#80FF00", "#00FF00", "#00FF80", "#00FFFF", "#0080FF",
            "#0000FF", "#8000FF", "#FF00FF", "#FF0080", "#FFFFFF", "#A18BFF", "#49BAFF", "#42E1C1",
            "#97E86A", "#FFB05D", "#FF647C", "#E986F9",
        ];
        let swatches =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(7.))
                .children(palette.iter().map(|c| {
                    let color_str = c.to_string();
                    let chosen = self.rgb_chosen_color.eq_ignore_ascii_case(c);
                    div()
                        .id(format!("swatch-{}", c))
                        .size(px(26.))
                        .rounded(px(7.))
                        .bg(rgb_parse(c))
                        .border_2()
                        .border_color(if chosen {
                            selection_border_on(rgb_parse(c))
                        } else {
                            theme::border()
                        })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.rgb_choose_color(&color_str);
                            this.rgb_preview_color_silent(cx);
                            cx.notify();
                        }))
                }));
        let hex_display = if self.text_focus == Some(TextFocus::RgbHex) {
            self.text_buffer.clone()
        } else {
            self.rgb_chosen_color.clone()
        };
        let hex_field = div()
            .id("rgb-hex")
            .flex()
            .flex_row()
            .items_center()
            .w(px(118.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if self.rgb_hex_invalid {
                theme::danger()
            } else if self.text_focus == Some(TextFocus::RgbHex) {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &hex_display,
                "",
                self.text_focus == Some(TextFocus::RgbHex),
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                this.begin_text(TextFocus::RgbHex, "#".into(), w, cx);
            }));
        let color_panel = panel()
            .p(px(18.))
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(section_title(
                        lang,
                        if custom { "key_color" } else { "effect_color" },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("rgb-color-preview")
                            .tooltip(tip(t(lang, "rgb_color_tooltip")))
                            .size(px(34.))
                            .rounded(px(8.))
                            .bg(rgb_parse(&self.rgb_chosen_color))
                            .border_1()
                            .border_color(theme::border_strong()),
                    )
                    .child(hex_field),
            )
            .child(swatches)
            .child({
                let hue = self.rgb_hue;
                let sat = self.rgb_sat;
                let val = self.rgb_val;
                let make_slider = |idx: u8, value: f32, label_key: &'static str| -> Div {
                    let n = 36usize;
                    let selected_idx = ((value.clamp(0.0, 0.9999)) * n as f32).floor() as usize;
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .w_full()
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme::muted())
                                        .child(t(lang, label_key)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_family("DejaVu Sans Mono")
                                        .text_color(theme::text())
                                        .child(if idx == 0 {
                                            format!("{:.0}°", value * 360.0)
                                        } else {
                                            format!("{:.0}%", value * 100.0)
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .w_full()
                                .h(px(20.))
                                .rounded(px(5.))
                                .overflow_hidden()
                                .cursor_pointer()
                                .children((0..n).map(|i| {
                                    let t = (i as f32 + 0.5) / n as f32;
                                    let c = match idx {
                                        0 => hsv_color(t * 359.999, 1.0, 1.0),
                                        1 => hsv_color(hue, t, val),
                                        2 => hsv_color(hue, sat, t),
                                        _ => rgb(0),
                                    };
                                    div()
                                        .id(format!("hsv-{idx}-{i}"))
                                        .flex()
                                        .flex_1()
                                        .h_full()
                                        .bg(c)
                                        .cursor_pointer()
                                        .when(i == selected_idx, |el| {
                                            el.border_2().border_color(rgb(0xffffff))
                                        })
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _w, cx| {
                                                this.rgb_slider_set(idx, t, cx);
                                            },
                                        ))
                                })),
                        )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .child(make_slider(0, hue / 359.999, "color_hue"))
                    .child(make_slider(1, sat, "color_saturation"))
                    .child(make_slider(2, val, "color_value"))
            });

        // lighting panel
        let make_level_slider = |is_speed: bool, current: u8, label_key: &'static str| -> Div {
            let level = if is_speed {
                current.clamp(1, 5)
            } else {
                current.min(4)
            };
            let frac = if is_speed {
                (level - 1) as f32 / 4.0
            } else {
                level as f32 / 4.0
            };
            let idx = if is_speed { 1u8 } else { 0u8 };
            let geom = self.rgb_level_geom.clone();
            let value_text = if is_speed {
                format!("{}%", level * 20)
            } else {
                format!("{}%", (level + 1) * 20)
            };
            let track = canvas(
                move |_, _, _| {},
                move |bounds, _, window, _| {
                    let x = f32::from(bounds.origin.x);
                    let y = f32::from(bounds.origin.y);
                    let w = f32::from(bounds.size.width).max(1.0);
                    let h = f32::from(bounds.size.height).max(1.0);
                    geom.borrow_mut()[idx as usize] = (x, w);
                    let bg = Bounds {
                        origin: point(px(x), px(y)),
                        size: size(px(w), px(h)),
                    };
                    window.paint_quad(quad(
                        bg,
                        px(4.),
                        rgb(0x2b2f3a),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                    let fw = (w * frac).max(2.0);
                    let fg = Bounds {
                        origin: point(px(x), px(y)),
                        size: size(px(fw), px(h)),
                    };
                    window.paint_quad(quad(
                        fg,
                        px(4.),
                        theme::accent(),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                    for k in 0..=4 {
                        let xk = x + w * k as f32 / 4.0;
                        let tick = Bounds {
                            origin: point(px((xk - 0.5).max(x)), px(y + h - 6.0)),
                            size: size(px(1.0), px(5.0)),
                        };
                        window.paint_quad(quad(
                            tick,
                            px(0.),
                            rgb(0xffffff).opacity(0.45),
                            px(0.),
                            transparent_black(),
                            Default::default(),
                        ));
                    }
                    let tx = x + w * frac;
                    let thumb = Bounds {
                        origin: point(px((tx - 2.5).clamp(x, x + w - 5.0)), px(y)),
                        size: size(px(5.0), px(h)),
                    };
                    window.paint_quad(quad(
                        thumb,
                        px(2.),
                        rgb(0xffffff),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                },
            )
            .w_full()
            .h_full();
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::muted())
                                .child(t(lang, label_key)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::text())
                                .child(value_text),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(22.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .left(px(0.))
                                .size_full()
                                .child(track),
                        )
                        .child(
                            div()
                                .id(format!("lvl-hit-{idx}"))
                                .absolute()
                                .top(px(0.))
                                .left(px(0.))
                                .size_full()
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                                        this.rgb_level_down(idx, ev, w, cx)
                                    }),
                                )
                                .on_mouse_move(cx.listener(Self::rgb_level_move))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, ev: &MouseUpEvent, w, cx| {
                                        this.rgb_level_up(ev, w, cx)
                                    }),
                                ),
                        ),
                )
        };
        let lighting_panel = panel()
            .p(px(18.))
            .gap(px(12.))
            .child(section_title(lang, "lighting"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(t(lang, "lighting_power")),
                    )
                    .child(toggle_switch(
                        "rgb-power",
                        p.power,
                        true,
                        cx.listener(Self::toggle_rgb_power),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(t(lang, "preview_animation")),
                    )
                    .child(toggle_switch(
                        "rgb-animate",
                        self.rgb_preview_animate,
                        true,
                        cx.listener(Self::toggle_rgb_animation),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(t(lang, "inactivity_timeout")),
                    )
                    .child(inactivity_selector),
            )
            .when(self.rgb_inactivity.temp_off, |el| {
                el.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme::accent_soft())
                        .child(t(lang, "inactivity_lighting_temporarily_off")),
                )
            })
            .when(
                !self.rgb_inactivity.timeout.is_off()
                    && self.rgb_inactivity.monitor_mode() != InactivityMonitorMode::Stopped
                    && self.rgb_inactivity.availability == InactivityAvailability::Unavailable,
                |el| {
                    el.child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::warning())
                            .child(t(lang, "inactivity_detection_unavailable")),
                    )
                },
            )
            .child(make_level_slider(false, p.brightness_level, "brightness"))
            .when(p.effect.supports_speed(), |el| {
                el.child(make_level_slider(true, p.speed_level, "effect_speed"))
            });

        // mode panel
        let effect_buttons = div().grid().grid_cols(3).gap(px(6.)).w_full().children(
            RgbEffect::ALL.into_iter().enumerate().map(|(i, e)| {
                button(
                    ("effect", i),
                    t(lang, e.key()),
                    ButtonKind::Chip(p.effect == e),
                    true,
                    cx.listener(move |this, ev: &ClickEvent, w, cx| this.set_effect(e, ev, w, cx)),
                )
            }),
        );
        let dir_block = match p.effect.direction_options() {
            DirectionKind::None => div(),
            DirectionKind::Wave => {
                let dirs = [
                    Direction::Right,
                    Direction::Left,
                    Direction::Up,
                    Direction::Down,
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(t(lang, "direction")),
                    )
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.)).children(
                        dirs.into_iter().enumerate().map(|(i, d)| {
                            let glyph = match d {
                                Direction::Right => "→",
                                Direction::Left => "←",
                                Direction::Up => "↑",
                                Direction::Down => "↓",
                                _ => "?",
                            };
                            button(
                                ("wave-dir", i),
                                glyph,
                                ButtonKind::Chip(p.direction == d),
                                true,
                                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                    this.set_rgb_direction(d, ev, w, cx)
                                }),
                            )
                            .tooltip(tip(t(lang, d.label_key())))
                        }),
                    ))
            }
            DirectionKind::HandMode => {
                let dirs = [Direction::X, Direction::Hand];
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme::muted())
                            .child(t(lang, "mode")),
                    )
                    .child(div().flex().flex_row().flex_wrap().gap(px(6.)).children(
                        dirs.into_iter().enumerate().map(|(i, d)| {
                            div()
                                .relative()
                                .child(button(
                                    ("mode-dir", i),
                                    t(lang, d.label_key()),
                                    ButtonKind::Chip(p.direction == d),
                                    true,
                                    cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                        this.set_rgb_direction(d, ev, w, cx)
                                    }),
                                ))
                                .child(
                                    div()
                                        .id(("mode-help", i))
                                        .occlude()
                                        .absolute()
                                        .top(px(1.))
                                        .right(px(2.))
                                        .size(px(13.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_full()
                                        .bg(theme::panel_alt())
                                        .border_1()
                                        .border_color(theme::accent_border())
                                        .cursor_pointer()
                                        .text_size(px(9.))
                                        .text_color(theme::muted())
                                        .child("?")
                                        .on_click(cx.listener(Self::open_rgb_mode_help)),
                                )
                        }),
                    ))
            }
        };
        let music_block = if p.effect == RgbEffect::Music {
            let productive = self.is_productive();
            let rt = self
                .rgb_music_runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let bars: Vec<f32> = if productive && (rt.running || rt.finished) {
                rt.bands
                    .iter()
                    .map(|b| (b * 100.0).clamp(0.0, 100.0))
                    .collect()
            } else {
                (0..7)
                    .map(|b| music_bar_level(b, self.rgb_phase) * 100.0)
                    .collect()
            };
            let mut block = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::muted())
                        .child(t(lang, "music_visual")),
                )
                .child(div().flex().flex_row().gap(px(6.)).children(
                    MusicVisualization::iter().enumerate().map(|(i, v)| {
                        button(
                            ("music-vis", i),
                            t(lang, v.label_key()),
                            ButtonKind::Chip(p.visualization == v),
                            true,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.rgb_preview.visualization = v;
                                this.sync_music_shared();
                                this.persist_last_rgb_preview();
                                cx.notify();
                            }),
                        )
                    }),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::muted())
                                .child(t(lang, "music_color_mode_label")),
                        )
                        .child(div().flex().flex_row().flex_wrap().gap(px(6.)).children(
                            MusicColorMode::iter().enumerate().map(|(i, mode)| {
                                button(
                                    ("music-color-mode", i),
                                    t(lang, mode.label_key()),
                                    ButtonKind::Chip(p.music_color_mode == mode),
                                    true,
                                    cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                        this.set_music_color_mode(mode, ev, w, cx)
                                    }),
                                )
                            }),
                        )),
                )
                .child(bar_chart(&bars, 100.0, theme::cyan(), 90.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(8.5))
                        .text_color(theme::faint())
                        .children(
                            [
                                "20-60", "60-250", "250-500", "0.5-2k", "2-4k", "4-8k", "8-16k",
                            ]
                            .map(|s| div().child(s)),
                        ),
                );
            if productive {
                let rows_s = rt.rows_sent.to_string();
                let rms_s = format!("{:.3}", rt.rms);
                let frames_s = rt.frames.to_string();
                let status_line = if rt.starting {
                    t(lang, "music_starting").to_string()
                } else if rt.running {
                    tf(lang, "music_running", &[&rows_s, &rms_s, &frames_s])
                } else if let Some(err) = &rt.error {
                    tf(lang, "music_error", &[err])
                } else if rt.finished {
                    t(lang, "music_stopped").to_string()
                } else {
                    String::new()
                };
                if !status_line.is_empty() {
                    block = block.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if rt.error.is_some() {
                                theme::danger()
                            } else if rt.running {
                                theme::cyan()
                            } else {
                                theme::muted()
                            })
                            .child(status_line),
                    );
                }
            }
            block
        } else {
            div()
        };
        let music_custom_mode =
            p.effect == RgbEffect::Music && p.music_color_mode == MusicColorMode::Custom;
        let slot_block = if matches!(
            p.effect,
            RgbEffect::Gaming
                | RgbEffect::Breathing
                | RgbEffect::Wave
                | RgbEffect::Reactive
                | RgbEffect::Ripple
                | RgbEffect::Raindrop
                | RgbEffect::Marquee
                | RgbEffect::Spark
                | RgbEffect::Aurora
                | RgbEffect::Music
        ) && !music_custom_mode
        {
            let slot_colors: Vec<(usize, String)> = if p.effect == RgbEffect::Gaming {
                p.gaming_colors
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, c.clone()))
                    .collect()
            } else if p.effect == RgbEffect::Music {
                p.music_colors
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, c.clone()))
                    .collect()
            } else if p.effect == RgbEffect::Breathing {
                vec![(0, p.global_color.clone())]
            } else {
                p.reactive_slots
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, c.clone()))
                    .collect()
            };
            let title = if p.effect == RgbEffect::Gaming {
                "gaming_slots"
            } else if p.effect == RgbEffect::Music {
                "music_color_slots"
            } else if p.effect == RgbEffect::Breathing {
                "breathing_color_slot"
            } else {
                "effect_color_slots"
            };
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::muted())
                        .child(t(lang, title)),
                )
                .child(div().flex().flex_row().flex_wrap().gap(px(6.)).children(
                    slot_colors.into_iter().map(|(i, c)| {
                        let selected = self.rgb_slot == Some(i);
                        div()
                            .id(format!("rgb-slot-{i}"))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(3.))
                            .cursor_pointer()
                            .child(
                                div()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .bg(rgb_parse(&c))
                                    .border_2()
                                    .border_color(if selected {
                                        selection_border_on(rgb_parse(&c))
                                    } else {
                                        theme::border_strong()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(9.))
                                    .text_color(if selected {
                                        theme::text()
                                    } else {
                                        theme::muted()
                                    })
                                    .child(format!("{}", i + 1)),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                this.rgb_select_slot(i, ev, w, cx)
                            }))
                    }),
                ))
        } else {
            div()
        };
        let mode_panel = panel()
            .p(px(18.))
            .gap(px(12.))
            .child(section_title(lang, "lighting_mode"))
            .child(effect_buttons)
            .child(dir_block)
            .child(slot_block)
            .child(music_block);
        let applied_text = if self.rgb_applied_summary.starts_with("ACKNOWLEDGED") {
            Some(t(lang, "rgb_applied_sent").to_string())
        } else if self.rgb_applied_summary.starts_with("REQUESTED") {
            Some(t(lang, "rgb_applying").to_string())
        } else {
            None
        };
        let profile_selector = self.rgb_profile_selector(lang, cx);
        let profile_panel = panel()
            .p(px(18.))
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .w_full()
                    .child(section_title(lang, "rgb_profiles"))
                    .when_some(applied_text, |el, text| el.child(pill(text, true))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .w_full()
                    .child(profile_selector)
                    .child(button(
                        "rgb-save",
                        t(lang, "rgb_save_profile"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::open_rgb_profile_manager),
                    ))
                    .child(button(
                        "rgb-apply",
                        t(
                            lang,
                            if self.is_productive() {
                                "rgb_apply_productive"
                            } else {
                                "rgb_apply_preview"
                            },
                        ),
                        ButtonKind::Primary,
                        self.can_request_write(),
                        cx.listener(Self::rgb_apply_backend),
                    ))
                    .child(button(
                        "rgb-reset",
                        t(lang, "reset"),
                        ButtonKind::Quiet,
                        true,
                        cx.listener(Self::rgb_reset),
                    )),
            );
        let controls = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(16.))
            .items_start()
            .w_full()
            .child(color_panel.flex_1().min_w(px(350.)))
            .child(lighting_panel.flex_1().min_w(px(350.)))
            .child(mode_panel.flex_1().min_w(px(350.)));
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(keyboard_panel)
            .child(controls)
            .child(profile_panel)
            .into_any_element()
    }

    fn battery_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let s = self.telemetry_view();
        let avail = self.av(|a| a.battery);
        let avail_ac = self.av(|a| a.ac);
        let avail_cur = self.av(|a| a.battery_current);
        let avail_volt = self.av(|a| a.battery_voltage);
        let avail_pow = self.av(|a| a.battery_power);
        let health = s.battery_health_pct();
        let selected = self.battery_ui.selected;
        let saved = self.battery_ui.saved;
        let applied = self.battery_ui.applied;
        let applied_known = self.battery_ui.applied_known;
        let selection_applied = self.battery_ui.selection_applied();
        let selection_status_key = if !applied_known {
            "state_unknown"
        } else if selection_applied {
            "profile_is_applied"
        } else {
            "profile_not_applied"
        };
        let charge_card = if avail {
            metric_card(
                lang,
                "battery_charge",
                format!("{}", s.battery_pct),
                "%",
                s.battery_pct as f32,
                self.metric_desc("battery_desc"),
                theme::cyan(),
            )
        } else {
            metric_card(
                lang,
                "battery_charge",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let health_card = if avail && s.charge_full_mah > 0 && s.charge_design_mah > 0 {
            metric_card(
                lang,
                "battery_health",
                format!("{:.0}", health),
                "%",
                health,
                self.metric_desc("battery_health_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "battery_health",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let full_card = if avail && s.charge_full_mah > 0 {
            metric_card(
                lang,
                "battery_full_capacity",
                format!("{:.2}", s.charge_full_mah as f32 / 1000.0),
                "Ah",
                health,
                self.metric_desc("battery_full_desc"),
                theme::accent(),
            )
        } else {
            metric_card(
                lang,
                "battery_full_capacity",
                "—".into(),
                "",
                0.0,
                self.unavailable_desc(),
                theme::muted(),
            )
        };
        let metrics = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(14.))
            .w_full()
            .children([
                charge_card.flex_1().min_w(px(180.)),
                health_card.flex_1().min_w(px(180.)),
                full_card.flex_1().min_w(px(180.)),
            ]);
        let profile_cards = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(10.))
            .w_full()
            .children(BatteryProfile::ALL.into_iter().map(|bp| {
                let is_selected = selected == bp;
                let is_applied = applied_known && applied == bp;
                div()
                    .id(format!("battery-profile-{}", bp.name()))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .flex_1()
                    .min_w(px(210.))
                    .p(px(14.))
                    .rounded(px(12.))
                    .border_1()
                    .cursor_pointer()
                    .bg(if is_selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_color(if is_selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .w_full()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(t(lang, bp.key())),
                            )
                            .child(if is_applied {
                                pill(t(lang, "battery_active_tag"), true)
                            } else {
                                div()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, bp.desc_key())),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.select_battery_profile(bp, ev, w, cx)
                    }))
                    .into_any_element()
            }));
        let active_text = if applied_known {
            format!(
                "{}: {}",
                t(lang, "battery_active_hardware"),
                t(lang, applied.key())
            )
        } else {
            t(lang, "battery_active_unknown").to_string()
        };
        let profiles = panel()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .w_full()
                    .child(section_title(lang, "battery_profiles"))
                    .child(pill(active_text, applied_known)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(format!(
                                "{}: {}",
                                t(lang, "selected_profile"),
                                t(lang, selected.key())
                            )),
                    )
                    .child(pill(t(lang, selection_status_key), selection_applied)),
            )
            .child(profile_cards)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .w_full()
                    .child(button(
                        "battery-apply",
                        t(lang, "battery_apply"),
                        ButtonKind::Primary,
                        self.can_request_write() && self.battery_ui.apply_needed(),
                        cx.listener(Self::apply_battery_profile),
                    ))
                    .child(button(
                        "battery-restore",
                        t(lang, "battery_restore_default"),
                        ButtonKind::Normal,
                        self.can_request_write(),
                        cx.listener(Self::restore_battery_default),
                    ))
                    .child(div().flex_1())
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "battery_saved_selection"),
                            t(lang, saved.key())
                        ),
                        saved == applied && applied_known,
                    )),
            );
        let info_item = |label_key: &'static str, value: String| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border())
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::muted())
                        .child(t(lang, label_key)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(value),
                )
        };
        let battery_info = panel()
            .child(section_title(lang, "battery_telemetry"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_x(px(24.))
                    .gap_y(px(0.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(260.))
                            .child(info_item(
                                "battery_status",
                                if avail {
                                    t(lang, s.battery_status.key()).to_string()
                                } else {
                                    t(lang, "unavailable").to_string()
                                },
                            ))
                            .child(info_item(
                                "battery_ac",
                                if !avail_ac {
                                    t(lang, "prod_unknown").to_string()
                                } else if s.ac_online {
                                    t(lang, "ac_connected").to_string()
                                } else {
                                    t(lang, "ac_disconnected").to_string()
                                },
                            ))
                            .child(info_item(
                                "battery_current",
                                if avail_cur {
                                    format!("{:+.0} mA", s.battery_current_ma)
                                } else {
                                    "—".into()
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(260.))
                            .child(info_item(
                                "battery_voltage",
                                if avail_volt {
                                    format!("{:.2} V", s.battery_voltage_mv as f32 / 1000.0)
                                } else {
                                    "—".into()
                                },
                            ))
                            .child(info_item(
                                "battery_power",
                                if avail_pow {
                                    format!("{:.1} W", s.battery_power_w)
                                } else {
                                    "—".into()
                                },
                            ))
                            .child(info_item(
                                "battery_design_capacity",
                                if avail && s.charge_design_mah > 0 {
                                    format!("{:.2} Ah", s.charge_design_mah as f32 / 1000.0)
                                } else {
                                    "—".into()
                                },
                            )),
                    ),
            );
        let history_panel = if avail {
            let vals = self.history.ordered(&self.history.battery);
            let measured = vals.iter().flatten().count();
            panel()
                .child(section_title(lang, "battery_charging_history"))
                .when(measured < 2, |el| {
                    el.child(notice(lang, "chart_waiting", ToastKind::Info))
                })
                .child(line_chart(vec![(vals, theme::cyan())], 0.0, 100.0, 110.0))
        } else {
            panel()
                .child(section_title(lang, "battery_charging_history"))
                .child(notice(
                    lang,
                    if self.is_productive() {
                        "prod_unavailable_notice"
                    } else {
                        "not_connected"
                    },
                    ToastKind::Warning,
                ))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(metrics)
            .child(profiles)
            .child(battery_info)
            .child(history_panel)
            .into_any_element()
    }
}
fn rgb_parse(hex: &str) -> Rgba {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0xA18BFF);
    rgb(v & 0xFF_FFFF)
}
fn text_on_rgb(bg: Rgba) -> Rgba {
    let lum = 0.2126 * bg.r + 0.7152 * bg.g + 0.0722 * bg.b;
    if lum > 0.55 {
        rgb(0x0e1014)
    } else {
        rgb(0xf2f4f8)
    }
}
/// Pick a dark or white selection border with the higher contrast against the
/// filled key/swatch, so selected white keys remain clearly distinguishable.
fn selection_border_on(bg: Rgba) -> Rgba {
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * lin(bg.r) + 0.7152 * lin(bg.g) + 0.0722 * lin(bg.b);
    let white = rgb(0xffffff);
    let dark = rgb(0x0b0d11);
    let dark_lum = 0.2126 * lin(dark.r) + 0.7152 * lin(dark.g) + 0.0722 * lin(dark.b);
    let white_contrast = (1.0 + 0.05) / (lum + 0.05);
    let dark_contrast = (lum + 0.05) / (dark_lum + 0.05);
    if dark_contrast >= white_contrast {
        dark
    } else {
        white
    }
}
fn music_bar_level(band: usize, phase: u32) -> f32 {
    let p = phase as f32 * 0.16;
    let base = [0.78, 0.62, 0.52, 0.70, 0.46, 0.58, 0.68][band.min(6)];
    let wobble = 0.26 * ((p * (0.8 + band as f32 * 0.13)) + band as f32 * 1.7).sin();
    (base + wobble).clamp(0.08, 1.0)
}

impl LccApp {
    fn performance_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let s = self.telemetry_view();
        let avail_use = self.av(|a| a.cpu_usage);
        let avail_temp = self.av(|a| a.cpu_temp);
        let avail_freq = self.av(|a| a.cpu_freq);
        let avail_pow = self.av(|a| a.cpu_power);
        let (temp_val, temp_unit) = self.temp_parts(s.cpu_temp_c);
        let cpu_cards = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(14.))
            .w_full()
            .children([
                metric_card(
                    lang,
                    "cpu_usage",
                    if avail_use {
                        format!("{:.0}", s.cpu_usage_pct)
                    } else {
                        "—".into()
                    },
                    "%",
                    if avail_use { s.cpu_usage_pct } else { 0.0 },
                    self.metric_desc("usage_desc"),
                    theme::accent(),
                )
                .flex_1()
                .min_w(px(150.)),
                metric_card(
                    lang,
                    "cpu_temp",
                    if avail_temp {
                        temp_val.clone()
                    } else {
                        "—".into()
                    },
                    if avail_temp { temp_unit } else { "" },
                    if avail_temp {
                        (s.cpu_temp_c - 30.0) / 65.0 * 100.0
                    } else {
                        0.0
                    },
                    self.metric_desc("cpu_temp_desc"),
                    theme::accent(),
                )
                .flex_1()
                .min_w(px(150.)),
                metric_card(
                    lang,
                    "cpu_frequency",
                    if avail_freq {
                        format!("{:.2}", s.cpu_freq_mhz as f32 / 1000.0)
                    } else {
                        "—".into()
                    },
                    "GHz",
                    if avail_freq {
                        (s.cpu_freq_mhz as f32 - 800.0) / 4800.0 * 100.0
                    } else {
                        0.0
                    },
                    self.metric_desc("usage_desc"),
                    theme::cyan(),
                )
                .flex_1()
                .min_w(px(150.)),
                metric_card(
                    lang,
                    "cpu_power",
                    if avail_pow {
                        format!("{:.1}", s.cpu_power_w)
                    } else {
                        "—".into()
                    },
                    "W",
                    if avail_pow {
                        s.cpu_power_w / 60.0 * 100.0
                    } else {
                        0.0
                    },
                    self.metric_desc("usage_desc"),
                    theme::accent(),
                )
                .flex_1()
                .min_w(px(150.)),
            ]);
        let info = panel()
            .child(section_title(lang, "system_config"))
            .child(row(
                lang,
                "cpu_model",
                self.metric_desc("cpu_model_desc"),
                pill(
                    if self.is_productive() {
                        self.productive
                            .as_ref()
                            .map(|p| p.cpu_model.clone())
                            .unwrap_or_else(|| t(lang, "prod_unknown").into())
                    } else {
                        t(lang, "cpu_model_value").into()
                    },
                    false,
                ),
            ))
            .child(row(
                lang,
                "thermal_state",
                "thermal_limits",
                pill(
                    if avail_temp {
                        t(lang, "thermal_ok")
                    } else {
                        t(lang, "unavailable")
                    },
                    avail_temp,
                ),
            ));
        let turbo_known = self.snapshot().turbo_known;
        let turbo_enabled_confirmed = self.snapshot().turbo_enabled;
        let turbo_matches = if self.is_productive() {
            turbo_known && self.cfg.saved_turbo == turbo_enabled_confirmed
        } else {
            self.cfg.saved_turbo == turbo_enabled_confirmed
        };
        let turbo_supported = if self.is_productive() {
            self.productive
                .as_ref()
                .map(|p| p.turbo.supported)
                .unwrap_or(false)
        } else {
            true
        };
        let turbo_panel = panel()
            .child(section_title(lang, "performance_controls"))
            .child(row(
                lang,
                "cpu_turbo",
                "turbo_toggle_desc",
                toggle_switch(
                    "perf-turbo",
                    if self.is_productive() {
                        turbo_enabled_confirmed
                    } else {
                        self.cfg.saved_turbo
                    },
                    self.can_request_write() && turbo_supported,
                    cx.listener(Self::toggle_turbo),
                ),
            ))
            .when(self.is_productive() && !turbo_supported, |el| {
                el.child(notice(lang, "prod_turbo_unknown", ToastKind::Warning))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "stored_profile"),
                            if self.cfg.saved_turbo {
                                t(lang, "enabled")
                            } else {
                                t(lang, "disabled")
                            }
                        ),
                        true,
                    ))
                    .child(if self.is_productive() && !turbo_known {
                        pill(t(lang, "prod_turbo_unknown"), false)
                    } else {
                        pill(
                            format!(
                                "{}: {}",
                                t(lang, "applied_hardware"),
                                if turbo_enabled_confirmed {
                                    t(lang, "enabled")
                                } else {
                                    t(lang, "disabled")
                                }
                            ),
                            turbo_matches,
                        )
                    }),
            )
            .when(
                !turbo_matches && !(self.is_productive() && !turbo_known),
                |el| {
                    el.child(notice(
                        lang,
                        if self.is_productive() {
                            "prod_turbo_mismatch"
                        } else {
                            "scenario_banner_diverged"
                        },
                        ToastKind::Warning,
                    ))
                },
            );
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(cpu_cards)
            .child(info)
            .child(turbo_panel)
            .into_any_element()
    }

    fn profiles_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let active_name = self.cfg.active_profile.clone().unwrap_or_default();
        let prof_rows: Vec<AnyElement> = self
            .cfg
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let selected = self.selected_profile == i;
                let active = active_name == p.name;
                div()
                    .id(("profile-row", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(12.))
                    .py(px(11.))
                    .rounded(px(9.))
                    .border_1()
                    .cursor_pointer()
                    .bg(if selected {
                        theme::accent_dim()
                    } else {
                        theme::panel_alt()
                    })
                    .border_color(if selected {
                        theme::accent_border()
                    } else {
                        theme::border()
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(p.name.clone()),
                            )
                            .child(div().text_size(px(10.5)).text_color(theme::muted()).child(
                                format!(
                                    "{} · {} · {} · Turbo {}",
                                    t(
                                        lang,
                                        match p.fan_mode {
                                            FanMode::Automatic => "fan_auto",
                                            FanMode::Manual => "fan_manual",
                                            FanMode::NativeCurve => "fan_native_curve",
                                        }
                                    ),
                                    t(lang, p.battery_profile.key()),
                                    p.rgb_profile,
                                    if p.turbo {
                                        t(lang, "on")
                                    } else {
                                        t(lang, "off")
                                    }
                                ),
                            )),
                    )
                    .child(if active {
                        pill(t(lang, "profile_active"), true)
                    } else {
                        div()
                    })
                    .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.select_profile_row(i, ev, w, cx)
                    }))
                    .into_any_element()
            })
            .collect();
        let new_name_display = if self.text_focus == Some(TextFocus::NewProfile) {
            self.text_buffer.clone()
        } else {
            String::new()
        };
        let new_field = div()
            .id("new-profile-name")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(140.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if self.text_focus == Some(TextFocus::NewProfile) {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &new_name_display,
                t(lang, "new_profile_name"),
                self.text_focus == Some(TextFocus::NewProfile),
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                this.begin_text(TextFocus::NewProfile, String::new(), w, cx)
            }));
        let list_panel = panel()
            .child(section_title(lang, "local_profiles"))
            .child(div().flex().flex_col().gap(px(6.)).children(prof_rows))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(new_field)
                    .child(button(
                        "create-profile",
                        t(lang, "create_profile"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::create_profile),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(button(
                        "dup-profile",
                        t(lang, "copy_profile"),
                        ButtonKind::Quiet,
                        true,
                        cx.listener(Self::duplicate_profile),
                    ))
                    .child(button(
                        "del-profile",
                        t(lang, "delete_profile"),
                        ButtonKind::Danger,
                        true,
                        cx.listener(Self::delete_profile),
                    )),
            );
        let p = &self.profile_editor;
        let rename_display = if self.text_focus == Some(TextFocus::RenameProfile) {
            self.text_buffer.clone()
        } else {
            p.name.clone()
        };
        let rename_field = div()
            .id("rename-profile-field")
            .flex()
            .flex_row()
            .items_center()
            .w(px(220.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if self.text_focus == Some(TextFocus::RenameProfile) {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &rename_display,
                t(lang, "profile_name"),
                self.text_focus == Some(TextFocus::RenameProfile),
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                let init = this.profile_editor.name.clone();
                this.begin_text(TextFocus::RenameProfile, init, w, cx);
            }));
        let fan_mode_buttons =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.))
                .children(FanMode::ALL.into_iter().map(|m| {
                    button(
                        format!("prof-fanmode-{}", m as usize),
                        t(lang, m.key()),
                        ButtonKind::Chip(p.fan_mode == m),
                        true,
                        cx.listener(move |this, ev: &ClickEvent, w, cx| {
                            this.apply_profile_field_fan(m, ev, w, cx)
                        }),
                    )
                }));
        let battery_buttons = div().flex().flex_row().flex_wrap().gap(px(6.)).children(
            BatteryProfile::ALL.into_iter().map(|bp| {
                button(
                    format!("prof-bat-{}", bp.name()),
                    t(lang, bp.key()),
                    ButtonKind::Chip(p.battery_profile == bp),
                    true,
                    cx.listener(move |this, ev: &ClickEvent, w, cx| {
                        this.apply_profile_field_battery(bp, ev, w, cx)
                    }),
                )
            }),
        );
        let editor_panel = panel()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .w_full()
                    .child(section_title(lang, "profile_components"))
                    .child(rename_field),
            )
            .child(row(
                lang,
                "profile_name",
                "profile_rename_hint",
                button(
                    "rename-profile",
                    t(lang, "rename_profile"),
                    ButtonKind::Quiet,
                    true,
                    cx.listener(Self::rename_profile),
                ),
            ))
            .child(row_wrap(
                lang,
                "cooling_mode",
                "cooling_mode_desc",
                fan_mode_buttons,
            ))
            .child(row(
                lang,
                "active_fan_profile",
                "fan_profile_desc",
                button(
                    "prof-cycle-fan",
                    p.fan_profile.clone(),
                    ButtonKind::Normal,
                    true,
                    cx.listener(Self::cycle_profile_fan_name),
                ),
            ))
            .child(row_wrap(
                lang,
                "active_battery_profile",
                "battery_profile_desc",
                battery_buttons,
            ))
            .child(row(
                lang,
                "active_rgb_profile",
                "rgb_effect_note",
                button(
                    "prof-cycle-rgb",
                    p.rgb_profile.clone(),
                    ButtonKind::Normal,
                    true,
                    cx.listener(Self::cycle_profile_rgb_name),
                ),
            ))
            .child(row(
                lang,
                "cpu_turbo",
                "cpu_turbo_desc",
                toggle_switch(
                    "prof-turbo",
                    p.turbo,
                    true,
                    cx.listener(Self::apply_profile_field_turbo),
                ),
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(button(
                        "prof-save",
                        t(lang, "save_profile"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::save_profile_edit),
                    ))
                    .child(button(
                        "prof-apply",
                        t(lang, "apply_named"),
                        ButtonKind::Primary,
                        self.can_request_write(),
                        cx.listener(Self::apply_selected_profile),
                    )),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(16.))
                    .items_start()
                    .w_full()
                    .child(list_panel.flex_1().min_w(px(300.)))
                    .child(editor_panel.flex_1().min_w(px(420.))),
            )
            .into_any_element()
    }
}

impl LccApp {
    fn settings_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let prod_consent =
            self.cfg.productive_consent_version.as_deref() == Some(PRODUCTIVE_CONSENT_VERSION);
        let general = panel()
            .child(section_title(lang, "settings_general"))
            .child(row(
                lang,
                "theme",
                "theme_desc",
                pill(t(lang, "theme_dark"), true),
            ))
            .child(row(
                lang,
                "language",
                "language_desc",
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(button(
                        "lang-en",
                        t(lang, "lang_en"),
                        ButtonKind::Chip(self.cfg.language == Language::En),
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.set_language(Language::En, ev, w, cx)
                        }),
                    ))
                    .child(button(
                        "lang-de",
                        t(lang, "lang_de"),
                        ButtonKind::Chip(self.cfg.language == Language::De),
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.set_language(Language::De, ev, w, cx)
                        }),
                    )),
            ))
            .child(row(
                lang,
                "temperature_unit",
                "temperature_unit_desc",
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .child(button(
                        "unit-c",
                        t(lang, "unit_celsius"),
                        ButtonKind::Chip(self.cfg.temperature_unit == TemperatureUnit::Celsius),
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.set_temp_unit(TemperatureUnit::Celsius, ev, w, cx)
                        }),
                    ))
                    .child(button(
                        "unit-f",
                        t(lang, "unit_fahrenheit"),
                        ButtonKind::Chip(self.cfg.temperature_unit == TemperatureUnit::Fahrenheit),
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.set_temp_unit(TemperatureUnit::Fahrenheit, ev, w, cx)
                        }),
                    )),
            ));
        let application = panel()
            .child(section_title(lang, "settings_application"))
            .child(row(
                lang,
                "start_at_login",
                "start_at_login_desc",
                toggle_switch(
                    "start-login",
                    self.cfg.start_at_login,
                    true,
                    cx.listener(Self::toggle_start_login),
                ),
            ))
            .child(row(
                lang,
                "show_tray_icon",
                "show_tray_icon_desc",
                toggle_switch(
                    "show-tray-icon",
                    self.cfg.show_tray_icon,
                    true,
                    cx.listener(Self::toggle_show_tray_icon),
                ),
            ))
            .child(row(
                lang,
                "minimize_to_tray",
                "minimize_to_tray_desc",
                toggle_switch(
                    "minimize-to-tray",
                    self.cfg.minimize_to_tray,
                    true,
                    cx.listener(Self::toggle_minimize_to_tray),
                ),
            ))
            .child(row(
                lang,
                "close_to_tray",
                "close_to_tray_desc",
                toggle_switch(
                    "close-to-tray",
                    self.cfg.close_to_tray,
                    true,
                    cx.listener(Self::toggle_close_to_tray),
                ),
            ))
            .when(!self.tray_available, |el| {
                el.child(row(
                    lang,
                    "tray_unavailable",
                    "tray_unavailable_desc",
                    pill(t(lang, "tray_unavailable"), false),
                ))
            })
            .child(row(
                lang,
                "productive_consent_title",
                "settings_consent_desc",
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .items_center()
                    .child(button(
                        "prod-consent-open",
                        t(lang, "prod_consent_manage"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::open_prod_consent),
                    ))
                    .child(pill(
                        t(
                            lang,
                            if prod_consent {
                                "status_active"
                            } else {
                                "none"
                            },
                        ),
                        prod_consent,
                    )),
            ))
            .child(row(
                lang,
                "safety_read_only",
                "safety_read_only_desc",
                toggle_switch(
                    "readonly-toggle",
                    self.cfg.read_only,
                    true,
                    cx.listener(Self::toggle_read_only),
                ),
            ))
            .child(row(
                lang,
                "safety_first_start",
                "safety_dialog_note",
                button(
                    "show-safety",
                    t(lang, "safety_show_notice"),
                    ButtonKind::Normal,
                    true,
                    cx.listener(Self::show_safety_notice),
                ),
            ));
        let hib_p = self.productive.as_ref();
        let hib_available = self.snapshot().hibernate_available;
        let hib_h = hib_p.map(|p| &p.hibernate);
        let hib_configured = hib_h.map(|h| h.configured_present()).unwrap_or(false);
        let hib_markers = hib_h
            .map(|h| h.configuration_markers_present())
            .unwrap_or(false);
        let hib_verified = hib_h.map(|h| h.privileged_verified).unwrap_or(false);
        let hib_managed = hib_h.map(|h| h.managed).unwrap_or(false);
        let hib_restart = hib_h.map(|h| h.restart_required).unwrap_or(false);
        let hib_stale = hib_h.map(|h| h.verification_stale).unwrap_or(false);
        let hib_enabled = hib_available && !hib_restart;
        let hib_has_setup = if self.is_productive() {
            hib_configured
                || hib_markers
                || hib_available
                || hib_managed
                || hib_h.map(|h| h.lcc_managed_candidate()).unwrap_or(false)
        } else {
            hib_available
        };
        let hib_setup_allowed = if self.is_productive() {
            !hib_has_setup && hib_h.map(|h| h.setup_allowed()).unwrap_or(false)
        } else {
            !hib_available
        };
        let hib_removal_offered =
            self.is_productive() && hib_h.map(|h| h.removal_offered()).unwrap_or(false);
        let hib_busy = self.prod_hib_rx.is_some() || self.prod_status_rx.is_some();
        let hib_helper_ok = hib_p.map(|p| p.helper_present).unwrap_or(false);
        let hib_size_text = hib_h.and_then(|h| {
            if h.swap_size_bytes > 0 {
                Some(format_gib_value(h.swap_size_bytes))
            } else {
                None
            }
        });
        let hib_dedicated = hib_h.and_then(|h| h.swap_path.as_deref()) == Some("/swap.hibernate");
        let hib_status_text = if !self.is_productive() {
            if hib_available {
                t(lang, "hibernate_status_enabled_nosize").to_string()
            } else {
                t(lang, "hibernate_status_not_configured").to_string()
            }
        } else if hib_enabled {
            match (hib_size_text.as_deref(), hib_dedicated) {
                (Some(size), true) => tf(lang, "hibernate_status_enabled", &[size]),
                (Some(size), false) => tf(lang, "hibernate_status_enabled_external", &[size]),
                _ => t(lang, "hibernate_status_enabled_nosize").to_string(),
            }
        } else if hib_has_setup {
            match (hib_size_text.as_deref(), hib_dedicated) {
                (Some(size), true) => tf(lang, "hibernate_status_configured", &[size]),
                (Some(size), false) => tf(lang, "hibernate_status_configured_external", &[size]),
                _ => t(lang, "hibernate_status_configured_nosize").to_string(),
            }
        } else {
            t(lang, "hibernate_status_not_configured").to_string()
        };
        let hib_check_needed = self.is_productive()
            && hib_has_setup
            && (!hib_verified || !hib_available || self.hibernate_check_failed);
        let hib_explanation_key: Option<&'static str> =
            if !self.is_productive() || !hib_has_setup || hib_enabled {
                None
            } else if hib_restart {
                Some("hibernate_status_restart_required")
            } else if self.hibernate_check_failed {
                Some("hibernate_status_check_failed")
            } else if !hib_verified {
                if hib_stale {
                    Some("hibernate_status_changed")
                } else {
                    Some("hibernate_status_verify_required")
                }
            } else if let Some(h) = hib_h {
                Some(hibernate_issue_key(h))
            } else {
                Some("hibernate_issue_not_ready")
            };
        let persistence = panel()
            .child(section_title(lang, "settings_profiles"))
            .child(row(
                lang,
                "persist_fan_after_boot",
                "persist_fan_after_boot_desc",
                toggle_switch(
                    "persist-boot",
                    self.cfg.persist_fan_after_boot,
                    !self.cfg.read_only
                        && self.pending.is_none()
                        && self.prod_op_rx.is_none()
                        && (!self.is_productive() || self.can_request_write()),
                    cx.listener(Self::toggle_persist_boot),
                ),
            ))
            .child(row(
                lang,
                "restore_fan_after_suspend_hibernate",
                "restore_fan_after_suspend_hibernate_desc",
                toggle_switch(
                    "restore-fan-pm",
                    self.cfg.restore_fan_after_pm(),
                    !self.cfg.read_only
                        && self.pending.is_none()
                        && self.prod_op_rx.is_none()
                        && (!self.is_productive() || self.can_request_write()),
                    cx.listener(Self::toggle_restore_fan_after_pm),
                ),
            ))
            .child(row(
                lang,
                "preserve_firmware_automatic",
                "preserve_firmware_automatic_desc",
                toggle_switch(
                    "preserve-fw",
                    self.cfg.preserve_firmware_automatic,
                    true,
                    cx.listener(Self::toggle_preserve_fw_auto),
                ),
            ))
            .child(row_with_text(
                lang,
                "hibernate_status",
                hib_status_text,
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .when(hib_check_needed, |el| {
                        el.child(button(
                            "hib-retry",
                            t(lang, "hibernate_retry_check"),
                            ButtonKind::Quiet,
                            self.is_productive() && !hib_busy,
                            cx.listener(Self::retry_hibernate_check),
                        ))
                    })
                    .when(hib_setup_allowed, |el| {
                        el.child(button(
                            "hib-prepare",
                            t(lang, "hibernate_setup_confirm_productive"),
                            ButtonKind::Normal,
                            if self.is_productive() {
                                hib_helper_ok && !self.cfg.read_only && !hib_busy
                            } else {
                                self.can_write()
                            },
                            cx.listener(Self::open_hibernate_dialog),
                        ))
                    })
                    .when(hib_removal_offered, |el| {
                        el.child(button(
                            "hib-remove",
                            t(lang, "hibernate_remove"),
                            ButtonKind::Normal,
                            hib_helper_ok && !self.cfg.read_only && !hib_busy,
                            cx.listener(Self::open_hibernate_remove_dialog),
                        ))
                    }),
            ))
            .when_some(hib_explanation_key, |el, key| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, key)),
                )
            })
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(t(lang, "hibernate_swap_clarify")),
            );
        let about = panel()
            .child(section_title(lang, "settings_about"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.))
                    .child(img(self.logo.clone()).size(px(52.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(t(lang, "app_full")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::muted())
                                    .child(format!("LCC · Version {}", APP_VERSION)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::muted())
                                    .child("Copyright © 2026 Gerald Hasani"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::muted())
                                    .child("Licensed under GPL-2.0-or-later"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::muted())
                                    .child("https://gerald-hasani.com/"),
                            ),
                    ),
            )
            .child(self.settings_update_section(lang, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "safety_dialog_unoff")),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .child(general)
            .child(application)
            .child(persistence)
            .child(about)
            .into_any_element()
    }

    fn diagnostics_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let p = self.productive.as_ref();
        let fs = p.and_then(|x| x.fan_status.as_ref());
        let kv = |label_key: &str, value: String, mono: bool| {
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(14.))
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border())
                .w_full()
                .child(
                    div()
                        .flex_none()
                        .w(px(150.))
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, label_key)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_align(TextAlign::Right)
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .when(mono, |el| el.font_family("DejaVu Sans Mono"))
                        .child(value),
                )
        };
        let section = |idx: usize, title_key: &'static str, content: Div| -> AnyElement {
            let open = self.diag_open.get(idx).copied().unwrap_or(false);
            panel()
                .gap(px(8.))
                .p(px(16.))
                .child(
                    div()
                        .id(("diag-section", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .w_full()
                        .cursor_pointer()
                        .child(section_title(lang, title_key))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(theme::muted())
                                .child(if open { "▾" } else { "▸" }),
                        )
                        .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                            this.toggle_diag_section(idx, ev, w, cx)
                        })),
                )
                .when(open, |el| el.child(content))
                .into_any_element()
        };
        let compat_panel = if let Some(prod) = p {
            let report = &prod.compat;
            let mut rows: Vec<Div> = vec![
                kv("compat_platform_status", t(lang, report.platform_status.key()).to_string(), false),
                kv("compat_platform_class", t(lang, report.platform_class.key()).to_string(), false),
            ];
            for feat in FeatureKey::ALL {
                let st = report.feature_state(feat);
                let reason = report.feature_reason(feat);
                rows.push(kv(
                    feat.key(),
                    if reason.is_empty() {
                        t(lang, st.key()).to_string()
                    } else {
                        format!("{} — {}", t(lang, st.key()), reason)
                    },
                    false,
                ));
            }
            if let Some(rgb) = &report.rgb_controller {
                rows.push(kv(
                    "compat_rgb_controller",
                    format!(
                        "{} · {} · usage_page={} · feature={:?} · input={:?} · output={:?} · numbered={} · match={} · id={}",
                        rgb.hid_id, rgb.usb_id, rgb.usage_page.map(|v| format!("0x{v:04x}")).unwrap_or_else(|| "?".into()),
                        rgb.feature_bytes, rgb.input_bytes, rgb.output_bytes, rgb.numbered_reports,
                        rgb.protocol_match, rgb.component_id.clone().unwrap_or_else(|| "none".into())
                    ),
                    true,
                ));
            } else {
                rows.push(kv("compat_rgb_controller", t(lang, "compat_no_rgb_controller").to_string(), false));
            }
            if !report.reference_differences.is_empty() {
                rows.push(kv(
                    "compat_reference_differences",
                    report.reference_differences.join(" · "),
                    true,
                ));
            }
            let rgb_state = report.feature_state(FeatureKey::KeyboardRgb);
            let rgb_experimental = matches!(
                rgb_state,
                FeatureState::ExperimentalCandidate | FeatureState::ExperimentalTested
            );
            let mut controls = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.))
                .items_center()
                .child(button(
                    "compat-recheck",
                    t(lang, "compat_recheck"),
                    ButtonKind::Quiet,
                    true,
                    cx.listener(Self::recheck_compatibility),
                ));
            if rgb_experimental {
                controls = controls.child(button(
                    "compat-rgb-test",
                    t(lang, "compat_rgb_test_button"),
                    ButtonKind::Normal,
                    self.pending.is_none(),
                    cx.listener(Self::request_rgb_compat_test),
                ));
            }
            if self.experimental_confirm_waiting {
                controls = controls
                    .child(button(
                        "compat-rgb-confirm-yes",
                        t(lang, "compat_rgb_confirm_yes"),
                        ButtonKind::Primary,
                        self.pending.is_none(),
                        cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                            this.confirm_experimental_rgb_test(true, cx)
                        }),
                    ))
                    .child(button(
                        "compat-rgb-confirm-no",
                        t(lang, "compat_rgb_confirm_no"),
                        ButtonKind::Normal,
                        self.pending.is_none(),
                        cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                            this.confirm_experimental_rgb_test(false, cx)
                        }),
                    ));
            }
            if self.experimental_granted {
                controls = controls.child(button(
                    "compat-rgb-revoke",
                    t(lang, "compat_revoke"),
                    ButtonKind::Quiet,
                    self.pending.is_none(),
                    cx.listener(Self::revoke_experimental_consent),
                ));
            }
            panel()
                .p(px(16.))
                .gap(px(8.))
                .child(section_title(lang, "compat_section"))
                .children(rows)
                .when(self.experimental_confirm_waiting, |el| {
                    el.child(notice(lang, "compat_rgb_confirm_prompt", ToastKind::Info))
                })
                .when_some(self.experimental_result.clone(), |el, res| {
                    el.child(pill(res, self.experimental_rgb_tested))
                })
                .child(controls)
        } else {
            div()
        };
        // Compact status overview
        let sys_state = self.system_state();
        let diag_fan_text = self.fan_profile_text(lang, &sys_state.fan);
        let diag_fan_accent = sys_state.fan.applies_curve() || sys_state.fan.boost_active;
        let fan_ok = !self.snapshot().fault && fs.map(|f| !f.fault).unwrap_or(true);
        let rgb_ok = p
            .map(|x| x.rgb.usb_present && x.rgb.helper_present && x.rgb.bundle_deployed)
            .unwrap_or(false);
        let overview = panel()
            .p(px(16.))
            .child(section_title(lang, "diag_overview"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .w_full()
                    .child(pill(
                        format!("{}: {}", t(lang, "diag_model"), self.hw_model()),
                        self.snapshot().available && self.snapshot().supported,
                    ))
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "nav_cooling"),
                            self.fan_effective_text(lang, &sys_state.fan)
                        ),
                        fan_ok,
                    ))
                    .child(pill(
                        format!("{}: {}", t(lang, "fan_active_mode"), diag_fan_text),
                        diag_fan_accent,
                    ))
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "battery_active_hardware"),
                            if sys_state.battery_known {
                                t(lang, sys_state.battery_profile.key()).to_string()
                            } else {
                                t(lang, "state_unknown").to_string()
                            }
                        ),
                        sys_state.battery_known,
                    ))
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "rgb"),
                            if rgb_ok {
                                t(lang, "diag_state_ready").to_string()
                            } else {
                                t(lang, "diag_state_unavailable").to_string()
                            }
                        ),
                        rgb_ok,
                    ))
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "diag_helper"),
                            if p.map(|x| x.helper_present).unwrap_or(false) {
                                t(lang, "diag_state_ready")
                            } else {
                                t(lang, "diag_state_missing")
                            }
                        ),
                        p.map(|x| x.helper_present).unwrap_or(false),
                    ))
                    .child(pill(
                        format!(
                            "{}: {}",
                            t(lang, "diag_fault"),
                            if self.snapshot().fault || fs.map(|f| f.fault).unwrap_or(false) {
                                t(lang, "diag_fault_active")
                            } else {
                                t(lang, "diag_no_fault")
                            }
                        ),
                        !(self.snapshot().fault || fs.map(|f| f.fault).unwrap_or(false)),
                    ))
                    .child(button(
                        "diag-refresh-status",
                        t(lang, "diag_refresh_status"),
                        ButtonKind::Quiet,
                        self.is_productive(),
                        cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                            this.request_helper_status(cx)
                        }),
                    )),
            );
        // 0: Hardware information
        let hardware = panel()
            .gap(px(0.))
            .p(px(4.))
            .child(kv("diag_model", self.hw_model(), false))
            .child(kv("diag_sku", self.hw_sku(), true))
            .child(kv("diag_mainboard", self.hw_board(), true))
            .child(kv("diag_bios", self.hw_bios(), true))
            .child(kv("diag_ec", self.hw_ec(), true))
            .child(kv("diag_os", self.sys_os(), false))
            .child(kv(
                "diag_kernel",
                p.map(|x| x.kernel.clone())
                    .unwrap_or_else(|| KERNEL_VERSION.to_string()),
                true,
            ));
        // 1: Backend & services
        let backend = if self.is_productive() {
            panel()
                .gap(px(0.))
                .p(px(4.))
                .child(kv(
                    "diag_backend_mode_label",
                    t(lang, "backend_productive").to_string(),
                    false,
                ))
                .child(kv(
                    "diag_helper",
                    if p.map(|x| x.helper_present).unwrap_or(false) {
                        t(lang, "diag_state_ready").into()
                    } else {
                        t(lang, "diag_state_missing").into()
                    },
                    false,
                ))
                .child(kv(
                    "diag_privileged_status",
                    if p.and_then(|x| x.privileged_status.as_ref()).is_some() {
                        t(lang, "diag_state_ready").into()
                    } else {
                        t(lang, "diag_state_missing").into()
                    },
                    false,
                ))
                .child(kv(
                    "diag_modules",
                    format!(
                        "xmg_fan_lifecycle={} · xmg_battery_lifecycle={}",
                        p.map(|x| x.fan_module_loaded).unwrap_or(false),
                        p.map(|x| x.battery_module_loaded).unwrap_or(false)
                    ),
                    true,
                ))
                .child(kv(
                    "diag_services",
                    format!(
                        "xmg-fan-lifecycle.service={}",
                        p.map(|x| x.fan_service_active).unwrap_or(false)
                    ),
                    true,
                ))
        } else {
            panel().p(px(4.)).child(kv(
                "diag_backend_mode_label",
                t(lang, "diag_state_unavailable").to_string(),
                false,
            ))
        };
        // 2: Capability matrix
        let caps = capability_matrix();
        let cap_rows = div()
            .flex()
            .flex_col()
            .gap(px(0.))
            .w_full()
            .children(caps.into_iter().map(|c| {
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(14.))
                    .py(px(7.))
                    .border_b_1()
                    .border_color(theme::border())
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(t(lang, &c.key)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme::muted())
                                    .child(t(lang, &c.detail_key)),
                            ),
                    )
                    .child(pill(
                        t(lang, c.status.display_label_key()),
                        c.status.display_is_supported(),
                    ))
            }));
        let capabilities = panel()
            .gap(px(4.))
            .child(notice(
                lang,
                "unknown_capability_warning",
                ToastKind::Warning,
            ))
            .child(cap_rows);
        // 3: Advanced hardware diagnostics
        let advanced = if self.is_productive() {
            let bat_raw = p.and_then(|x| x.battery_product.as_ref());
            let bat_hw = bat_raw.and_then(|b| b.get("hardware"));
            panel()
                .gap(px(0.))
                .p(px(4.))
                .child(kv(
                    "diag_ec_telemetry",
                    fs.map(|f| {
                        format!(
                            "EC {} raw · GPU {} raw · PWM {}/{} · RPM {}/{}",
                            f.ec_temp_raw.unwrap_or(-1),
                            f.ec_gpu_candidate_raw.unwrap_or(-1),
                            f.pwm_primary.unwrap_or(0),
                            f.pwm_secondary.unwrap_or(0),
                            f.rpm_primary.unwrap_or(0),
                            f.rpm_secondary.unwrap_or(0)
                        )
                    })
                    .unwrap_or_else(|| "—".into()),
                    true,
                ))
                .child(kv("diag_known_profiles", p.map(|x| x.known_profiles.iter().map(|k| format!("{}:{}:{}", k.id, k.physical_status, k.table_sha256.chars().take(12).collect::<String>())).collect::<Vec<_>>().join(" · ")).unwrap_or_default(), true))
                .child(kv("diag_rgb", p.map(|x| format!("usb={} bundle={} owner_marker={} helper={}", x.rgb.usb_present, x.rgb.bundle_deployed, x.rgb.owner_marker_present, x.rgb.helper_present)).unwrap_or_default(), true))
                .child(kv(
                    "diag_hibernate",
                    p.map(|x| {
                        format!(
                            "{} · available={} verified={} managed={} restart_required={} verification_stale={} logind={} · issues={}",
                            x.hibernate.status_code,
                            x.hibernate.available,
                            x.hibernate.privileged_verified,
                            x.hibernate.managed,
                            x.hibernate.restart_required,
                            x.hibernate.verification_stale,
                            x.hibernate.logind_can_hibernate.as_deref().unwrap_or("unknown"),
                            x.hibernate.issues.join(","),
                        )
                    })
                    .unwrap_or_default(),
                    true,
                ))
                .child(kv(
                    "diag_battery_raw",
                    bat_raw.map(|b| {
                        format!(
                            "mode={} ownership={} invariants={} writes={} stored={} persist={} reapply={} flags={} thresholds={}",
                            bat_hw.and_then(|h| h.get("mode")).and_then(|x| x.as_str()).unwrap_or("—"),
                            bat_hw.and_then(|h| h.get("ownership_active")).and_then(|x| x.as_bool()).unwrap_or(false),
                            bat_hw.and_then(|h| h.get("invariants_ok")).and_then(|x| x.as_bool()).map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
                            bat_raw.and_then(|b| b.get("writes_total")).and_then(|x| x.as_u64()).unwrap_or(0),
                            b.get("stored_setting").and_then(|s| s.get("stored_profile")).and_then(|x| x.as_str()).unwrap_or("—"),
                            b.get("stored_setting").and_then(|s| s.get("persist_after_boot")).and_then(|x| x.as_bool()).unwrap_or(false),
                            b.get("stored_setting").and_then(|s| s.get("reapply_after_resume")).and_then(|x| x.as_bool()).unwrap_or(false),
                            b.get("flags").map(|f| f.to_string()).unwrap_or_default(),
                            b.get("capabilities").map(|c| c.to_string()).unwrap_or_default(),
                        )
                    })
                    .unwrap_or_else(|| "—".into()),
                    true,
                ))
                .child(kv("diag_saved_telemetry", p.map(|x| format!("cpu_temp={} gpu_temp={} fans={} battery={} ac={} cpu_usage={} gpu_usage={} cpu_freq={} cpu_power={}", x.telemetry.availability.cpu_temp, x.telemetry.availability.gpu_temp, x.telemetry.availability.fans, x.telemetry.availability.battery, x.telemetry.availability.ac, x.telemetry.availability.cpu_usage, x.telemetry.availability.gpu_usage, x.telemetry.availability.cpu_freq, x.telemetry.availability.cpu_power)).unwrap_or_default(), false))
        } else {
            panel().p(px(4.)).child(kv(
                "diag_state",
                t(lang, "diag_state_unavailable").to_string(),
                false,
            ))
        };
        // 4: Ownership, watchdog & recovery
        let recovery = if self.is_productive() {
            panel()
                .gap(px(0.))
                .p(px(4.))
                .child(kv(
                    "diag_hw_mode",
                    format!(
                        "{} · {}",
                        self.snapshot().fan_mode.key(),
                        fs.map(|f| f.state.clone())
                            .unwrap_or_else(|| "unavailable".into())
                    ),
                    false,
                ))
                .child(kv(
                    "diag_last_code",
                    fs.map(|f| f.last_code.clone())
                        .unwrap_or_else(|| "—".into()),
                    true,
                ))
                .child(kv(
                    "diag_profiles",
                    fs.map(|f| {
                        format!(
                            "{} / {}",
                            if f.active_profile.is_empty() {
                                "—"
                            } else {
                                &f.active_profile
                            },
                            if f.retained_profile.is_empty() {
                                "—"
                            } else {
                                &f.retained_profile
                            }
                        )
                    })
                    .unwrap_or_else(|| "—".into()),
                    true,
                ))
                .child(kv(
                    "diag_ownership",
                    fs.map(|f| {
                        format!(
                            "session={} lease={} ref={} release_pending={} watchdog={} writes={}",
                            f.session_active,
                            f.lease_armed,
                            f.module_ref_held,
                            f.raw
                                .get("release_ref_pending")
                                .map(|v| v.as_str())
                                .unwrap_or("?"),
                            f.raw
                                .get("watchdog_claimed")
                                .map(|v| v.as_str())
                                .unwrap_or("?"),
                            f.total_writes
                        )
                    })
                    .unwrap_or_else(|| "—".into()),
                    true,
                ))
                .child(kv(
                    "diag_watchdog",
                    fs.map(|f| {
                        format!(
                            "state={} session={} lease={} ref={} writes={} fault={}",
                            f.state,
                            f.session_active,
                            f.lease_armed,
                            f.module_ref_held,
                            f.total_writes,
                            f.fault
                        )
                    })
                    .unwrap_or_else(|| t(lang, "prod_unknown").to_string()),
                    false,
                ))
                .child(kv(
                    "diag_fault",
                    if self.snapshot().fault {
                        format!(
                            "{} · {}",
                            t(lang, "diag_fault_active"),
                            fs.map(|f| f.fault_reason.clone()).unwrap_or_default()
                        )
                    } else {
                        t(lang, "diag_no_fault").to_string()
                    },
                    false,
                ))
        } else {
            panel().p(px(4.)).child(kv(
                "diag_fault",
                t(lang, "diag_no_fault").to_string(),
                false,
            ))
        };
        // 5: Application log
        let log_lines = self
            .log
            .iter()
            .rev()
            .cloned()
            .map(|l| {
                div()
                    .text_size(px(10.5))
                    .text_color(if l.contains("[ERROR]") {
                        theme::danger()
                    } else if l.contains("[WARN]") {
                        theme::warning()
                    } else {
                        theme::muted()
                    })
                    .font_family("DejaVu Sans Mono")
                    .child(l)
            })
            .collect::<Vec<_>>();
        let logs = panel()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .w_full()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(rgb(0x0b0d11))
                    .border_1()
                    .border_color(theme::border())
                    .children(log_lines),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(button(
                        "diag-export",
                        t(lang, "diag_export"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(Self::export_diagnostics),
                    ))
                    .when_some(self.last_export_path.clone(), |el, path| {
                        el.child(pill(path.display().to_string(), false))
                    }),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .when_some(self.scenario_banner(), |el, b| el.child(b))
            .when_some(self.read_only_banner(), |el, b| el.child(b))
            .child(overview)
            .child(compat_panel)
            .child(section(0, "diag_section_hardware", hardware))
            .child(section(1, "diag_section_backend", backend))
            .child(section(2, "diag_section_capabilities", capabilities))
            .child(section(3, "diag_section_advanced", advanced))
            .child(section(4, "diag_section_recovery", recovery))
            .child(section(5, "diag_section_log", logs))
            .into_any_element()
    }

    fn safety_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let already = self.cfg.safety_accepted_version.as_deref() == Some(SAFETY_NOTICE_VERSION);
        let mut card = panel()
            .w(px(700.))
            .max_w(px(700.))
            .p(px(28.))
            .gap(px(14.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.))
                    .child(img(self.logo.clone()).size(px(52.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(21.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(t(lang, "safety_dialog_title")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme::muted())
                                    .child(t(lang, "app_full")),
                            ),
                    ),
            )
            .child(notice(lang, "safety_dialog_unoff", ToastKind::Warning))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::text())
                    .child(t(lang, "safety_dialog_hardware")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::muted())
                    .child(t(lang, "safety_dialog_compat")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::muted())
                    .child(t(lang, "safety_dialog_risk")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme::muted())
                    .child(t(lang, "safety_dialog_disclaimer")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::faint())
                    .child(t(lang, "safety_dialog_note")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.))
                    .items_center()
                    .child(button(
                        "safety-accept",
                        t(lang, "safety_dialog_accept_button"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.accept_safety(false, ev, w, cx)
                        }),
                    ))
                    .child(button(
                        "safety-readonly",
                        t(lang, "safety_dialog_readonly_button"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.accept_safety(true, ev, w, cx)
                        }),
                    ))
                    .when(already, |el| {
                        el.child(div().flex_1()).child(button(
                            "safety-close",
                            t(lang, "close"),
                            ButtonKind::Quiet,
                            true,
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.close_safety_dialog_if_allowed();
                                cx.notify();
                            }),
                        ))
                    }),
            );
        let _ = &mut card;
        div()
            .id("safety-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn hibernate_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        if !self.is_productive() {
            let card = panel()
                .w(px(620.))
                .p(px(26.))
                .gap(px(14.))
                .border_color(theme::accent_border())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(t(lang, "hibernate_dialog_title")),
                        )
                        .child(pill(t(lang, "hibernate_setup_simulated_badge"), false)),
                )
                .child(notice(lang, "hibernate_dialog_body", ToastKind::Warning))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::text())
                        .child(t(lang, "hibernate_dialog_path")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::muted())
                        .child(t(lang, "hibernate_planned_desc")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::muted())
                        .child(t(lang, "hibernate_boot_impact_desc")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::muted())
                        .child(t(lang, "hibernate_rollback_desc")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(10.))
                        .justify_end()
                        .child(button(
                            "hib-cancel",
                            t(lang, "cancel"),
                            ButtonKind::Normal,
                            true,
                            cx.listener(Self::close_hibernate_dialog),
                        ))
                        .child(button(
                            "hib-confirm",
                            t(lang, "hibernate_dialog_confirm"),
                            ButtonKind::Primary,
                            self.can_write(),
                            cx.listener(Self::confirm_hibernate_setup),
                        )),
                );
            return div()
                .id("hibernate-overlay")
                .occlude()
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x05070be8))
                .px(px(20.))
                .child(card)
                .into_any_element();
        }

        let p = self.productive.as_ref();
        let target = p
            .and_then(|x| x.hibernate.setup_target_path.clone())
            .unwrap_or_else(|| "/swap.hibernate".to_string());
        let (min_gib, max_gib, rec_gib) = self.hibernate_size_limits();
        let selected_gib = self.hibernate_size_gib;
        let selected_valid = !self.hibernate_size_invalid
            && max_gib >= min_gib
            && selected_gib >= min_gib
            && selected_gib <= max_gib;
        let below_recommended = selected_valid && selected_gib < rec_gib;
        let mem_total_gib = p
            .map(|x| x.hibernate.mem_total_kib as f64 * 1024.0 / productive::HIBERNATE_GIB as f64)
            .unwrap_or(0.0);
        let active_anon_gib = p
            .map(|x| x.hibernate.active_anon_kib as f64 * 1024.0 / productive::HIBERNATE_GIB as f64)
            .unwrap_or(0.0);
        let active_pct = if mem_total_gib > 0.0 {
            active_anon_gib / mem_total_gib * 100.0
        } else {
            0.0
        };
        let system_swap_gib = p
            .map(|x| x.hibernate.system_swap_size_bytes as f64 / productive::HIBERNATE_GIB as f64)
            .unwrap_or(0.0);
        let disk_free_gib = p
            .map(|x| x.hibernate.disk_free_bytes as f64 / productive::HIBERNATE_GIB as f64)
            .unwrap_or(0.0);
        let blockers = p
            .map(|x| x.hibernate.setup_blockers.join(", "))
            .unwrap_or_default();
        let helper_ok = p.map(|x| x.helper_present).unwrap_or(false);
        let available = p.map(|x| x.hibernate.available).unwrap_or(false);
        let setup_allowed = p.map(|x| x.hibernate.setup_allowed()).unwrap_or(false);
        let target_encrypted = p.map(|x| x.hibernate.target_encrypted).unwrap_or(false);
        let busy = self.prod_hib_rx.is_some();
        let selected_text = selected_gib.to_string();
        let confirm_enabled = helper_ok
            && !self.cfg.read_only
            && !available
            && !busy
            && selected_valid
            && setup_allowed;
        let info_row = |label_key: &'static str, value: String| -> Div {
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .gap(px(12.))
                .w_full()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme::muted())
                        .child(t(lang, label_key)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_family("DejaVu Sans Mono")
                        .text_color(theme::text())
                        .child(value),
                )
        };
        let editing = self.text_focus == Some(TextFocus::HibernateSize);
        let input_display = if editing {
            self.text_buffer.clone()
        } else {
            selected_gib.to_string()
        };
        let slider_enabled = max_gib > min_gib && !busy;
        let frac = if max_gib > min_gib {
            ((selected_gib.saturating_sub(min_gib)) as f32 / (max_gib - min_gib) as f32)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let geom = self.hibernate_slider_geom.clone();
        let track = canvas(
            move |_, _, _| {},
            move |bounds, _, window, _| {
                let x = f32::from(bounds.origin.x);
                let y = f32::from(bounds.origin.y);
                let w = f32::from(bounds.size.width).max(1.0);
                let h = f32::from(bounds.size.height).max(1.0);
                *geom.borrow_mut() = (x, w);
                let bg = Bounds {
                    origin: point(px(x), px(y)),
                    size: size(px(w), px(h)),
                };
                window.paint_quad(quad(
                    bg,
                    px(5.),
                    rgb(0x2b2f3a),
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
                let fw = (w * frac).max(2.0);
                let fg = Bounds {
                    origin: point(px(x), px(y)),
                    size: size(px(fw), px(h)),
                };
                window.paint_quad(quad(
                    fg,
                    px(5.),
                    theme::accent(),
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
                let tx = x + w * frac;
                let thumb = Bounds {
                    origin: point(px((tx - 3.0).clamp(x, x + w - 6.0)), px(y)),
                    size: size(px(6.0), px(h)),
                };
                window.paint_quad(quad(
                    thumb,
                    px(3.),
                    rgb(0xffffff),
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            },
        )
        .w_full()
        .h_full();
        let slider = div()
            .relative()
            .w_full()
            .h(px(22.))
            .rounded(px(5.))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .size_full()
                    .child(track),
            )
            .when(slider_enabled, |el| {
                el.child(
                    div()
                        .id("hib-size-slider-hit")
                        .absolute()
                        .top(px(0.))
                        .left(px(0.))
                        .size_full()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::hibernate_slider_down))
                        .on_mouse_move(cx.listener(Self::hibernate_slider_move))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::hibernate_slider_up)),
                )
            });
        let range_line = tf(
            lang,
            "hibernate_size_range",
            &[&min_gib.to_string(), &max_gib.to_string()],
        );
        let summary_key = if target_encrypted {
            "hibernate_confirm_size"
        } else {
            "hibernate_confirm_size_unverified"
        };
        let summary = tf(lang, summary_key, &[&selected_text]);
        let details_toggle_label = t(lang, "hibernate_technical_details");

        let mut content = div()
            .id("hib-dialog-content")
            .flex()
            .flex_col()
            .gap(px(10.))
            .max_h(px(510.))
            .overflow_scroll()
            .scrollbar_width(px(8.))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(theme::text())
                    .child(t(lang, "hibernate_dialog_body_productive")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(theme::panel_alt())
                    .child(info_row(
                        "hibernate_info_ram_total",
                        format!("{:.1} GiB", mem_total_gib),
                    ))
                    .child(info_row(
                        "hibernate_info_ram_usage",
                        format!("{:.1} GiB · {:.1}%", active_anon_gib, active_pct),
                    ))
                    .child(info_row(
                        "hibernate_info_system_swap",
                        format!("{:.1} GiB", system_swap_gib),
                    ))
                    .child(info_row(
                        "hibernate_info_disk_free",
                        format!("{:.1} GiB", disk_free_gib),
                    ))
                    .child(info_row(
                        "hibernate_info_recommended",
                        format!("{} GiB", rec_gib),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(t(lang, "hibernate_info_custom")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .id("hib-size-input")
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.))
                                            .px(px(10.))
                                            .py(px(6.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(if editing {
                                                theme::accent()
                                            } else {
                                                theme::border_strong()
                                            })
                                            .cursor_pointer()
                                            .on_click(cx.listener(Self::begin_hibernate_size_edit))
                                            .child(
                                                div()
                                                    .font_family("DejaVu Sans Mono")
                                                    .text_size(px(13.))
                                                    .text_color(theme::text())
                                                    .child(input_display),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(theme::muted())
                                                    .child("GiB"),
                                            ),
                                    )
                                    .child(button(
                                        "hib-size-reset",
                                        t(lang, "hibernate_size_reset"),
                                        ButtonKind::Normal,
                                        !busy,
                                        cx.listener(|this, _: &ClickEvent, _w, cx| {
                                            this.reset_hibernate_size(cx)
                                        }),
                                    )),
                            ),
                    )
                    .child(slider)
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child(range_line),
                    ),
            );
        if self.hibernate_size_invalid {
            content = content.child(div().text_size(px(12.)).text_color(theme::danger()).child(
                tf(
                    lang,
                    "hibernate_size_invalid_range",
                    &[&min_gib.to_string(), &max_gib.to_string()],
                ),
            ));
        }
        if max_gib < min_gib {
            content = content.child(notice(
                lang,
                "hibernate_size_insufficient_space",
                ToastKind::Warning,
            ));
        }
        if below_recommended {
            content = content.child(
                div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(theme::warning_dim())
                    .text_size(px(11.5))
                    .text_color(theme::text())
                    .child(t(lang, "hibernate_below_recommended_hint")),
            );
        }
        if selected_valid {
            content = content.child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(theme::accent_dim())
                    .text_size(px(12.5))
                    .text_color(theme::text())
                    .child(summary),
            );
        }
        content = content.child(
            div()
                .text_size(px(11.5))
                .text_color(theme::muted())
                .child(t(lang, "hibernate_disable_hint")),
        );
        if !blockers.is_empty() {
            content = content.child(
                div()
                    .text_size(px(12.))
                    .text_color(theme::danger())
                    .child(tf(lang, "hibernate_dialog_blockers", &[&blockers])),
            );
        }
        content = content.child(
            div()
                .id("hib-technical-details-toggle")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .on_click(cx.listener(Self::toggle_hibernate_details))
                .child(div().text_size(px(12.)).text_color(theme::muted()).child(
                    if self.show_hibernate_details {
                        "▾"
                    } else {
                        "▸"
                    },
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(details_toggle_label),
                ),
        );
        if self.show_hibernate_details {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(theme::panel_alt())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(tf(lang, "hibernate_details_path", &[&target])),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "hibernate_details_fstab")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "hibernate_details_dracut")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "hibernate_details_initramfs")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "hibernate_details_boot")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "hibernate_details_rollback")),
                    ),
            );
        }

        let card = panel()
            .w(px(700.))
            .max_h(px(640.))
            .p(px(24.))
            .gap(px(10.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "hibernate_dialog_title_productive")),
            )
            .child(content)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .gap(px(10.))
                    .justify_end()
                    .child(button(
                        "hib-cancel",
                        t(lang, "cancel"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::close_hibernate_dialog),
                    ))
                    .child(button(
                        "hib-confirm",
                        t(lang, "hibernate_dialog_confirm_productive"),
                        ButtonKind::Primary,
                        confirm_enabled,
                        cx.listener(Self::confirm_hibernate_setup),
                    )),
            );
        div()
            .id("hibernate-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn hibernate_remove_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let helper_ok = self
            .productive
            .as_ref()
            .map(|p| p.helper_present)
            .unwrap_or(false);
        let busy = self.prod_hib_rx.is_some();
        let confirm_enabled = helper_ok && !self.cfg.read_only && !busy;
        let card = panel()
            .w(px(620.))
            .p(px(26.))
            .gap(px(14.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "hibernate_remove_dialog_title")),
            )
            .child(notice(
                lang,
                "hibernate_remove_dialog_body",
                ToastKind::Warning,
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(t(lang, "hibernate_swap_clarify")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .justify_end()
                    .child(button(
                        "hib-remove-cancel",
                        t(lang, "cancel"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::close_hibernate_remove_dialog),
                    ))
                    .child(button(
                        "hib-remove-confirm",
                        t(lang, "hibernate_remove_dialog_confirm"),
                        ButtonKind::Primary,
                        confirm_enabled,
                        cx.listener(Self::confirm_hibernate_remove),
                    )),
            );
        div()
            .id("hibernate-remove-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn experimental_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let card = panel()
            .w(px(640.))
            .p(px(26.))
            .gap(px(14.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "compat_exp_title")),
            )
            .child(notice(lang, "compat_exp_body", ToastKind::Warning))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .justify_end()
                    .child(button(
                        "compat-exp-cancel",
                        t(lang, "compat_exp_cancel"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::close_experimental_consent),
                    ))
                    .child(button(
                        "compat-exp-continue",
                        t(lang, "compat_exp_continue"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(Self::accept_experimental_consent),
                    )),
            );
        div()
            .id("experimental-consent-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn prod_consent_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let card = panel()
            .w(px(620.))
            .p(px(26.))
            .gap(px(14.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "productive_consent_title")),
            )
            .child(notice(lang, "productive_consent_body", ToastKind::Warning))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .justify_end()
                    .child(button(
                        "prod-consent-cancel",
                        t(lang, "productive_consent_decline"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::close_prod_consent),
                    ))
                    .child(button(
                        "prod-consent-accept",
                        t(lang, "productive_consent_accept"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(Self::accept_productive_consent),
                    )),
            );
        div()
            .id("prod-consent-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn rgb_profile_manager_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let save_display = if self.text_focus == Some(TextFocus::RgbSaveName) {
            self.text_buffer.clone()
        } else {
            String::new()
        };
        let save_field = div()
            .id("rgb-save-name")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(140.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if self.text_focus == Some(TextFocus::RgbSaveName) {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &save_display,
                t(lang, "rgb_profile_name_placeholder"),
                self.text_focus == Some(TextFocus::RgbSaveName),
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| {
                let init = if this.text_focus == Some(TextFocus::RgbSaveName) {
                    this.text_buffer.clone()
                } else {
                    String::new()
                };
                this.begin_text(TextFocus::RgbSaveName, init, w, cx)
            }));
        let rows = self
            .cfg
            .rgb_profiles
            .iter()
            .enumerate()
            .map(|(i, rp)| {
                let rename_name = rp.name.clone();
                let delete_name = rp.name.clone();
                div()
                    .id(("rgb-dialog-row", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(theme::panel_alt())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(rp.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(t(lang, rp.effect.key())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .flex_none()
                            .child(button(
                                ("rgb-rename-btn", i),
                                t(lang, "rename_profile"),
                                ButtonKind::Quiet,
                                true,
                                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                    this.rgb_rename_start(rename_name.clone(), ev, w, cx)
                                }),
                            ))
                            .child(button(
                                ("rgb-delete-btn", i),
                                t(lang, "rgb_profile_delete_confirm"),
                                ButtonKind::Danger,
                                true,
                                cx.listener(move |this, ev: &ClickEvent, w, cx| {
                                    this.rgb_delete_profile(delete_name.clone(), ev, w, cx)
                                }),
                            )),
                    )
            })
            .collect::<Vec<_>>();
        let rename_row = if let Some(old) = &self.rgb_rename_from {
            let focused = self.text_focus == Some(TextFocus::RgbRenameName);
            let display = if focused {
                self.text_buffer.clone()
            } else {
                old.clone()
            };
            let init = old.clone();
            let field = div()
                .id("rgb-rename-name")
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(140.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme::input_bg())
                .border_1()
                .border_color(theme::accent())
                .cursor_pointer()
                .child(self.text_content(
                    &display,
                    t(lang, "rgb_profile_name_placeholder"),
                    focused,
                    theme::text(),
                    theme::faint(),
                    12.5,
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                    let start = if this.text_focus == Some(TextFocus::RgbRenameName) {
                        this.text_buffer.clone()
                    } else {
                        init.clone()
                    };
                    this.begin_text(TextFocus::RgbRenameName, start, w, cx)
                }));
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::muted())
                        .child(t(lang, "rgb_profile_rename_title")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(field)
                        .child(button(
                            "rgb-rename-confirm",
                            t(lang, "rgb_profile_rename_confirm"),
                            ButtonKind::Primary,
                            true,
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.commit_rename_rgb_profile(cx)
                            }),
                        ))
                        .child(button(
                            "rgb-rename-cancel",
                            t(lang, "cancel"),
                            ButtonKind::Quiet,
                            true,
                            cx.listener(Self::cancel_rgb_rename),
                        )),
                )
        } else {
            div()
        };
        let status_el = match &self.status {
            Some(st) => {
                let args: Vec<&str> = st.args.iter().map(|x| x.as_str()).collect();
                div()
                    .flex()
                    .w_full()
                    .justify_center()
                    .child(compact_notice_fmt(lang, st.key, &args, st.kind))
            }
            None => div(),
        };
        let card = panel()
            .w(px(560.))
            .p(px(24.))
            .gap(px(12.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "rgb_profile_dialog_title")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(save_field)
                    .child(button(
                        "rgb-do-save",
                        t(lang, "rgb_save_profile"),
                        ButtonKind::Primary,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| this.commit_save_rgb_profile(cx)),
                    )),
            )
            .when(self.rgb_rename_from.is_some(), |el| el.child(rename_row))
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t(lang, "rgb_profile_saved_section")),
            )
            .when(rows.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::faint())
                        .child(t(lang, "rgb_no_profiles")),
                )
            })
            .children(rows)
            .child(status_el)
            .child(div().flex().justify_end().w_full().child(button(
                "rgb-profile-dialog-close",
                t(lang, "close"),
                ButtonKind::Normal,
                true,
                cx.listener(Self::close_rgb_profile_manager),
            )));
        div()
            .id("rgb-profile-manager-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn rgb_layout_dialog_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let hw = self.layout_scan_id;
        let active = rgb_mapping::ACTIVE_PHYSICAL_KEYS.contains(&hw);
        let unmapped_constant = rgb_mapping::UNMAPPED_ACTIVE_PHYSICAL_KEYS.contains(&hw);
        let inactive = rgb_mapping::INACTIVE_PHYSICAL_IDS.contains(&hw);
        let user_unmapped = self.layout_unmapped.contains(&hw);
        let default_ui = rgb_mapping::ui_id_for_hardware(hw);
        let cur_label = self.layout_labels.get(&hw).cloned().unwrap_or_default();
        let id_focused = self.text_focus == Some(TextFocus::LayoutHwId);
        let id_display = if id_focused {
            self.text_buffer.clone()
        } else {
            hw.to_string()
        };
        let label_placeholder = t(lang, "layout_label_placeholder").to_string();
        let label_focused = self.text_focus == Some(TextFocus::LayoutLabel);
        let label_value = if label_focused {
            self.text_buffer.clone()
        } else {
            cur_label.clone()
        };
        let name_focused = self.text_focus == Some(TextFocus::LayoutName);
        let name_value = if name_focused {
            self.text_buffer.clone()
        } else {
            self.layout_name.clone()
        };
        let name_field = div()
            .id("layout-name")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(160.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if name_focused {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &name_value,
                t(lang, "layout_name_placeholder"),
                name_focused,
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(Self::rgb_layout_begin_name));
        let id_field = div()
            .id("layout-hw-id")
            .flex()
            .flex_row()
            .items_center()
            .w(px(84.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if id_focused {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &id_display,
                "",
                id_focused,
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(Self::rgb_layout_begin_id));
        let label_field = div()
            .id("layout-key-label")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(160.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(theme::input_bg())
            .border_1()
            .border_color(if label_focused {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .cursor_pointer()
            .child(self.text_content(
                &label_value,
                &label_placeholder,
                label_focused,
                theme::text(),
                theme::faint(),
                12.5,
            ))
            .on_click(cx.listener(Self::rgb_layout_begin_label));
        let recorded: BTreeSet<u8> = self
            .layout_labels
            .iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(k, _)| *k)
            .chain(self.layout_unmapped.iter().copied())
            .collect();
        let done = recorded.len();
        let total = rgb_mapping::USERMODE_SLOT_COUNT;
        let pct = done * 100 / total;
        let progress_text = tf(
            lang,
            "layout_progress",
            &[&done.to_string(), &total.to_string(), &pct.to_string()],
        );
        let status_pill = if user_unmapped {
            pill(t(lang, "layout_no_function_marked").to_string(), false)
        } else if inactive {
            pill(t(lang, "layout_id_inactive").to_string(), false)
        } else if unmapped_constant {
            pill(
                format!(
                    "{} · {}",
                    t(lang, "layout_id_active"),
                    t(lang, "layout_id_no_function")
                ),
                false,
            )
        } else if active {
            pill(
                format!(
                    "{} · {}",
                    t(lang, "layout_id_active"),
                    default_ui.unwrap_or("—")
                ),
                true,
            )
        } else {
            pill(t(lang, "layout_id_inactive").to_string(), false)
        };
        let details = if self.show_layout_details {
            let cols: Vec<AnyElement> = rgb_mapping::UI_TO_HARDWARE
                .iter()
                .map(|(ui, hw_id)| {
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .gap(px(6.))
                        .w(px(120.))
                        .py(px(2.))
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme::muted())
                                .child((*ui).to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .font_family("DejaVu Sans Mono")
                                .text_color(theme::text())
                                .child(format!("→ {hw_id}")),
                        )
                        .into_any_element()
                })
                .collect();
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_x(px(10.))
                .gap_y(px(2.))
                .w_full()
                .children(cols)
        } else {
            div()
        };
        let status_el = match &self.status {
            Some(st) => {
                let args: Vec<&str> = st.args.iter().map(|x| x.as_str()).collect();
                div()
                    .flex()
                    .w_full()
                    .justify_center()
                    .child(compact_notice_fmt(lang, st.key, &args, st.kind))
            }
            None => div(),
        };
        let card = panel()
            .id("rgb-layout-dialog-card")
            .w(px(640.))
            .max_h(px(780.))
            .overflow_scroll()
            .scrollbar_width(px(10.))
            .p(px(24.))
            .gap(px(12.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "layout_mapping_title")),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme::muted())
                    .child(format!(
                        "{}: {}",
                        t(lang, "layout_supported_layout"),
                        t(lang, "layout_supported_layout_value")
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "layout_name_label")),
                    )
                    .child(name_field),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(progress_text),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .rounded(px(3.))
                            .bg(theme::panel_alt())
                            .child(
                                div()
                                    .h_full()
                                    .rounded(px(3.))
                                    .bg(theme::accent())
                                    .w(px((560.0 * pct as f32 / 100.0).max(4.))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(button(
                        "layout-prev",
                        "−",
                        ButtonKind::Quiet,
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.rgb_layout_step(-1, ev, w, cx)
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "layout_hw_id_label")),
                    )
                    .child(id_field)
                    .child(button(
                        "layout-next",
                        "+",
                        ButtonKind::Quiet,
                        true,
                        cx.listener(|this, ev: &ClickEvent, w, cx| {
                            this.rgb_layout_step(1, ev, w, cx)
                        }),
                    ))
                    .child(status_pill),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(button(
                        "layout-light",
                        t(lang, "layout_light_button"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::rgb_layout_light),
                    ))
                    .child(button(
                        "layout-toggle-unmapped",
                        t(lang, "layout_mark_unmapped"),
                        ButtonKind::Chip(user_unmapped),
                        true,
                        cx.listener(Self::toggle_layout_unmapped),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::muted())
                            .child(t(lang, "layout_key_label_hint")),
                    )
                    .child(label_field)
                    .child(button(
                        "layout-save-label",
                        t(lang, "layout_commit_label"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| this.commit_layout_label(cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .child(button(
                        "layout-export",
                        t(lang, "layout_export_button"),
                        ButtonKind::Normal,
                        true,
                        cx.listener(Self::rgb_layout_export),
                    ))
                    .child(button(
                        "layout-details-toggle",
                        t(
                            lang,
                            if self.show_layout_details {
                                "layout_toggle_details_hide"
                            } else {
                                "layout_toggle_details_show"
                            },
                        ),
                        ButtonKind::Quiet,
                        true,
                        cx.listener(Self::toggle_layout_details),
                    )),
            )
            .when(self.show_layout_details, |el| el.child(details))
            .child(status_el)
            .child(div().flex().justify_end().w_full().child(button(
                "layout-dialog-close",
                t(lang, "close"),
                ButtonKind::Primary,
                true,
                cx.listener(Self::toggle_rgb_mapping),
            )));
        div()
            .id("rgb-layout-dialog-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn rgb_mode_help_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let card = panel()
            .w(px(540.))
            .p(px(26.))
            .gap(px(14.))
            .border_color(theme::accent_border())
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(lang, "rgb_mode_help_title")),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(theme::muted())
                    .child(t(lang, "rgb_mode_help_body")),
            )
            .child(div().flex().flex_row().justify_end().child(button(
                "rgb-mode-help-close",
                t(lang, "rgb_mode_help_close"),
                ButtonKind::Primary,
                true,
                cx.listener(Self::close_rgb_mode_help),
            )));
        div()
            .id("rgb-mode-help-overlay")
            .occlude()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x05070be8))
            .px(px(20.))
            .child(card)
            .into_any_element()
    }

    fn titlebar_drag(&mut self, ev: &MouseDownEvent, window: &mut Window, _cx: &mut Context<Self>) {
        if ev.click_count >= 2 {
            window.zoom_window();
        } else {
            window.start_window_move();
        }
    }
    fn titlebar_minimize(&mut self, _: &ClickEvent, window: &mut Window, _cx: &mut Context<Self>) {
        if self.tray_can_hide() && self.cfg.minimize_to_tray {
            window.remove_window();
        } else {
            window.minimize_window();
        }
    }
    fn titlebar_maximize(&mut self, _: &ClickEvent, window: &mut Window, _cx: &mut Context<Self>) {
        window.zoom_window();
    }
    fn titlebar_close(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        match self.close_action() {
            CloseAction::HideToTray => window.remove_window(),
            CloseAction::MinimizeFallback => window.minimize_window(),
            CloseAction::Quit => {
                self.shutdown_for_quit();
                if let Some(tray) = &self.tray {
                    tray.shutdown();
                }
                cx.quit();
            }
        }
    }
    fn tray_can_hide(&self) -> bool {
        self.cfg.show_tray_icon && self.tray.as_ref().is_some_and(|t| t.is_available())
    }
    fn close_action(&self) -> CloseAction {
        if !self.cfg.close_to_tray {
            CloseAction::Quit
        } else if self.tray_can_hide() {
            CloseAction::HideToTray
        } else {
            CloseAction::MinimizeFallback
        }
    }
    pub fn navigate_to_page(&mut self, page: Page, _window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        if self.is_productive() && matches!(page, Page::Overview | Page::Settings) {
            self.refresh_power_caps();
        }
        if page == Page::Settings {
            self.request_unprivileged_hibernate_refresh();
        }
        cx.notify();
    }
    fn tray_fan_boost_state(&self) -> (bool, bool, bool) {
        let busy = self.pending.is_some()
            || self.prod_op_rx.is_some()
            || self.show_prod_consent
            || self.prod_hib_rx.is_some();
        if self.is_productive() {
            let fs = self.productive.as_ref().and_then(|p| p.fan_status.as_ref());
            let known = self.snapshot().fan_known
                && !self.snapshot().fault
                && fs
                    .map(|f| f.boost_telemetry_ok && f.boost_consistent)
                    .unwrap_or(false);
            let active = known && fs.map(|f| f.boost_active).unwrap_or(false);
            let enabled = known && !busy && self.can_request_write();
            (known, active, enabled)
        } else {
            let known = self.telemetry_available();
            let active = known && self.mock.fan_boost_active;
            let enabled = known && !busy && self.can_request_write();
            (known, active, enabled)
        }
    }

    pub fn handle_tray_power_error(&mut self, cx: &mut Context<Self>) -> bool {
        self.set_status("tray_power_action_failed", vec![], ToastKind::Error);
        self.error_log("tray: suspend/hibernate via org.freedesktop.login1 failed or was denied");
        cx.notify();
        true
    }
    fn sync_tray_labels(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let snap = self.snapshot();
        let state = self.system_state();
        let lang = self.lang();
        let (boost_known, boost_active, boost_enabled) = self.tray_fan_boost_state();
        let fan_value = if state.fan.is_fallback() {
            t(lang, "fan_safety_fallback").to_string()
        } else if state.fan.fault_safe() {
            t(lang, "fan_fault_safe").to_string()
        } else {
            self.fan_mode_text(lang, &state.fan.underlying)
        };
        let battery_value = if state.battery_known {
            t(lang, state.battery_profile.key()).to_string()
        } else {
            t(lang, "unknown").to_string()
        };
        let labels = tray::TrayLabels::from_state(
            lang,
            snap.fan_mode,
            snap.fan_known,
            snap.battery_profile,
            snap.battery_profile_known,
            boost_known,
            boost_active,
            boost_enabled,
        )
        .with_state_texts(lang, &fan_value, &battery_value);
        if self.last_tray_labels.as_ref() != Some(&labels) {
            tray.update_labels(labels.clone());
            self.last_tray_labels = Some(labels);
        }
    }
    fn titlebar_view(&self, is_maximized: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let title_drag = div()
            .id("lcc-titlebar-drag")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .pl(px(12.))
            .gap(px(9.))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::titlebar_drag))
            .child(img(self.logo.clone()).size(px(22.)))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(t(self.lang(), "app_name")),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::muted())
                    .child(format!("— {}", t(self.lang(), "app_full"))),
            );
        let btn = |id: &'static str, icon_name: &'static str, close: bool| {
            let base = div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(44.))
                .h_full()
                .cursor_pointer()
                .hover(move |st| {
                    if close {
                        st.bg(rgb(0xc0394a))
                    } else {
                        st.bg(theme::panel_alt())
                    }
                });
            base.child(svg_icon(
                icon_name,
                14.0,
                if close { theme::muted() } else { theme::text() },
            ))
        };
        div()
            .id("lcc-titlebar")
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .w_full()
            .h(px(38.))
            .bg(theme::sidebar())
            .border_b_1()
            .border_color(theme::border())
            .child(title_drag)
            .child(btn("tb-min", "minimize", false).on_click(cx.listener(Self::titlebar_minimize)))
            .child(
                btn(
                    "tb-max",
                    if is_maximized { "restore" } else { "maximize" },
                    false,
                )
                .on_click(cx.listener(Self::titlebar_maximize)),
            )
            .child(btn("tb-close", "close", true).on_click(cx.listener(Self::titlebar_close)))
    }
    fn resize_handles(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let edges: [(&'static str, ResizeEdge, f32, f32, f32, f32, &'static str); 8] = [
            (
                "resize-n",
                ResizeEdge::Top,
                10.,
                0.,
                10.,
                5.,
                "cursor_ns_resize",
            ),
            (
                "resize-s",
                ResizeEdge::Bottom,
                10.,
                0.,
                10.,
                5.,
                "cursor_ns_resize",
            ),
            (
                "resize-w",
                ResizeEdge::Left,
                0.,
                10.,
                5.,
                10.,
                "cursor_ew_resize",
            ),
            (
                "resize-e",
                ResizeEdge::Right,
                0.,
                10.,
                5.,
                10.,
                "cursor_ew_resize",
            ),
            (
                "resize-nw",
                ResizeEdge::TopLeft,
                0.,
                0.,
                10.,
                10.,
                "cursor_nwse_resize",
            ),
            (
                "resize-ne",
                ResizeEdge::TopRight,
                0.,
                0.,
                10.,
                10.,
                "cursor_nesw_resize",
            ),
            (
                "resize-sw",
                ResizeEdge::BottomLeft,
                0.,
                0.,
                10.,
                10.,
                "cursor_nesw_resize",
            ),
            (
                "resize-se",
                ResizeEdge::BottomRight,
                0.,
                0.,
                10.,
                10.,
                "cursor_nwse_resize",
            ),
        ];
        edges
            .into_iter()
            .map(|(id, edge, l, t, w, h, cur)| {
                let mut el = div().id(id).absolute().w(px(w)).h(px(h));
                el = match cur {
                    "cursor_ns_resize" => el.cursor_ns_resize(),
                    "cursor_ew_resize" => el.cursor_ew_resize(),
                    "cursor_nwse_resize" => el.cursor_nwse_resize(),
                    _ => el.cursor_nesw_resize(),
                };
                let (pos_l, pos_r, pos_t, pos_b) = match id {
                    "resize-n" => (Some(l), None, Some(t), None),
                    "resize-s" => (Some(l), None, None, Some(t)),
                    "resize-w" => (Some(l), None, Some(t), Some(t)),
                    "resize-e" => (None, Some(l), Some(t), Some(t)),
                    "resize-nw" => (Some(l), None, Some(t), None),
                    "resize-ne" => (None, Some(l), Some(t), None),
                    "resize-sw" => (Some(l), None, None, Some(t)),
                    "resize-se" => (None, Some(l), None, Some(t)),
                    _ => (None, None, None, None),
                };
                if let Some(v) = pos_l {
                    el = el.left(px(v));
                }
                if let Some(v) = pos_r {
                    el = el.right(px(v));
                }
                if let Some(v) = pos_t {
                    el = el.top(px(v));
                }
                if let Some(v) = pos_b {
                    el = el.bottom(px(v));
                }
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_this, _ev: &MouseDownEvent, window, _cx| {
                        window.start_window_resize(edge);
                    }),
                )
                .into_any_element()
            })
            .collect()
    }

    fn main_scrollbar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let handle = self.main_scroll.clone();
        let dragging = self.scrollbar_drag.is_some();
        let thumb_color = if dragging {
            theme::muted()
        } else {
            theme::muted().opacity(0.55)
        };
        let bar_canvas = canvas(
            move |_, _, _| {},
            move |bounds, _, window, _| {
                let viewport_h = f32::from(handle.bounds().size.height);
                let g = scrollbar::geometry(
                    viewport_h,
                    f32::from(handle.max_offset().y),
                    f32::from(handle.offset().y),
                );
                if !g.visible {
                    return;
                }
                let x = f32::from(bounds.origin.x);
                let y = f32::from(bounds.origin.y) + scrollbar::SCROLLBAR_INSET + g.thumb_top;
                let w = f32::from(bounds.size.width).max(1.0);
                let thumb = Bounds {
                    origin: point(px(x), px(y)),
                    size: size(px(w), px(g.thumb_height)),
                };
                window.paint_quad(quad(
                    thumb,
                    px(scrollbar::SCROLLBAR_WIDTH / 2.0),
                    thumb_color,
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            },
        )
        .w_full()
        .h_full();
        div()
            .id("main-scrollbar")
            .occlude()
            .absolute()
            .right(px(1.))
            .top(px(0.))
            .bottom(px(0.))
            .w(px(scrollbar::SCROLLBAR_WIDTH))
            .cursor_pointer()
            .hover(|st| st.bg(rgba(0xffffff0d)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::scrollbar_mouse_down),
            )
            .child(bar_canvas)
    }

    fn scrollbar_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let h = &self.main_scroll;
        let bounds = h.bounds();
        let viewport_y = f32::from(bounds.origin.y);
        let viewport_h = f32::from(bounds.size.height);
        let max_y = f32::from(h.max_offset().y);
        let offset_y = f32::from(h.offset().y);
        let pointer_y = f32::from(ev.position.y);
        if let Some(drag) = ScrollbarDrag::from_pointer(
            pointer_y,
            viewport_h,
            viewport_y,
            max_y,
            offset_y,
        ) {
            self.scrollbar_drag = Some(drag);
            let next_offset = drag.offset_for_pointer(pointer_y);
            h.set_offset(point(px(0.), px(next_offset)));
            cx.notify();
        }
    }

    fn scrollbar_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.scrollbar_drag else {
            return;
        };
        let next_offset = drag.offset_for_pointer(f32::from(ev.position.y));
        self.main_scroll
            .set_offset(point(px(0.), px(next_offset)));
        cx.notify();
    }

    fn scrollbar_drag_end(
        &mut self,
        _ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_drag.take().is_some() {
            cx.notify();
        }
    }

    fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.page {
            Page::Overview => self.overview(cx),
            Page::Cooling => self.cooling(cx),
            Page::KeyboardRgb => self.keyboard_page(cx),
            Page::BatteryHealth => self.battery_page(cx),
            Page::Performance => self.performance_page(cx),
            Page::Profiles => self.profiles_page(cx),
            Page::Settings => self.settings_page(cx),
            Page::Diagnostics => self.diagnostics_page(cx),
        }
    }
}

impl Render for LccApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.render_page(cx);
        let scrollbar = self.main_scrollbar(cx);
        let main = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .on_mouse_move(cx.listener(Self::scrollbar_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::scrollbar_drag_end))
            .child(
                div()
                    .id("main-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_scroll()
                    .scrollbar_width(px(10.))
                    .track_scroll(&self.main_scroll)
                    .child(
                        div().flex().flex_row().justify_center().w_full().child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .max_w(px(1510.))
                                .px(px(26.))
                                .py(px(20.))
                                .when_some(self.prod_banner(), |el, b| el.child(b))
                                .child(self.header())
                                .when(
                                    self.page != Page::Cooling && self.page != Page::KeyboardRgb,
                                    |el| el.child(self.status_bar()),
                                )
                                .child(page)
                                .child(self.footer()),
                        ),
                    ),
            )
            .child(scrollbar);
        let show_titlebar = self.force_titlebar
            || matches!(window.window_decorations(), Decorations::Client { .. });
        let is_maximized = window.is_maximized();
        let body = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .child(self.sidebar(cx))
            .child(main);
        div()
            .id("lcc-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::rgb_inactivity_scrollbar_drag_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(Self::rgb_inactivity_scrollbar_drag_end),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .text_color(theme::text())
            .font_family("Noto Sans")
            .when(show_titlebar, |el| {
                el.child(self.titlebar_view(is_maximized, cx))
            })
            .child(body)
            .children(self.resize_handles(cx))
            .when(self.show_safety_dialog, |el| {
                el.child(self.safety_overlay(cx))
            })
            .when(self.show_hibernate_dialog, |el| {
                el.child(self.hibernate_overlay(cx))
            })
            .when(self.show_hibernate_remove_dialog, |el| {
                el.child(self.hibernate_remove_overlay(cx))
            })
            .when(self.show_prod_consent, |el| {
                el.child(self.prod_consent_overlay(cx))
            })
            .when(self.show_experimental_consent, |el| {
                el.child(self.experimental_overlay(cx))
            })
            .when(self.show_rgb_mode_help, |el| {
                el.child(self.rgb_mode_help_overlay(cx))
            })
            .when(self.show_rgb_profile_manager, |el| {
                el.child(self.rgb_profile_manager_overlay(cx))
            })
            .when(self.show_rgb_mapping, |el| {
                el.child(self.rgb_layout_dialog_overlay(cx))
            })
            .when(self.show_fan_profile_dialog, |el| {
                el.child(self.fan_profile_dialog_overlay(cx))
            })
    }
}
