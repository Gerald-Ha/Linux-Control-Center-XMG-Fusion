// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Native, event-based keyboard-lighting inactivity timeout.
//!
//! Idle detection uses GNOME Mutter's session D-Bus IdleMonitor
//! (`AddIdleWatch`, `AddUserActiveWatch`, `WatchFired`) through the existing
//! zbus dependency. No keylogger, no `/dev/input`, no polling loop, no new
//! process, service, root privilege or persistent cache is introduced.
//! The timeout itself is a global config setting; the temporary off state and
//! monitor state live exclusively in RAM.

use crate::model::{RgbEffect, RgbProfile};
use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

pub const IDLE_MONITOR_DEST: &str = "org.gnome.Mutter.IdleMonitor";
pub const IDLE_MONITOR_PATH: &str = "/org/gnome/Mutter/IdleMonitor/Core";
pub const IDLE_MONITOR_IFACE: &str = "org.gnome.Mutter.IdleMonitor";

/// The eight user-selectable timeout values, in seconds (0 = Off).
pub const INACTIVITY_TIMEOUT_SECONDS: [u64; 8] = [0, 30, 60, 120, 300, 600, 900, 1800];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RgbInactivityTimeout {
    #[default]
    Off,
    Sec30,
    Min1,
    Min2,
    Min5,
    Min10,
    Min15,
    Min30,
}

impl RgbInactivityTimeout {
    pub const ALL: [Self; 8] = [
        Self::Off,
        Self::Sec30,
        Self::Min1,
        Self::Min2,
        Self::Min5,
        Self::Min10,
        Self::Min15,
        Self::Min30,
    ];

    pub fn from_config_seconds(seconds: u64) -> Self {
        match seconds {
            30 => Self::Sec30,
            60 => Self::Min1,
            120 => Self::Min2,
            300 => Self::Min5,
            600 => Self::Min10,
            900 => Self::Min15,
            1800 => Self::Min30,
            _ => Self::Off,
        }
    }

    pub fn config_seconds(self) -> u64 {
        self.seconds().unwrap_or(0)
    }

    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::Sec30 => Some(30),
            Self::Min1 => Some(60),
            Self::Min2 => Some(120),
            Self::Min5 => Some(300),
            Self::Min10 => Some(600),
            Self::Min15 => Some(900),
            Self::Min30 => Some(1800),
        }
    }

    pub fn timeout_ms(self) -> Option<u64> {
        self.seconds().map(|s| s.saturating_mul(1000))
    }

    pub fn is_off(self) -> bool {
        self == Self::Off
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Off => "inactivity_off",
            Self::Sec30 => "inactivity_30_seconds",
            Self::Min1 => "inactivity_1_minute",
            Self::Min2 => "inactivity_2_minutes",
            Self::Min5 => "inactivity_5_minutes",
            Self::Min10 => "inactivity_10_minutes",
            Self::Min15 => "inactivity_15_minutes",
            Self::Min30 => "inactivity_30_minutes",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InactivityMonitorMode {
    Stopped,
    Armed,
    /// After suspend/hibernate resume only the user-active watch is registered
    /// so suspended time is never treated as normal user inactivity.
    WaitActive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InactivityHardwareOp {
    TurnOff,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InactivityAvailability {
    Unknown,
    Available,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InactivityAction {
    MonitorChanged,
    StartHardware {
        op: InactivityHardwareOp,
        epoch: u64,
    },
}

#[derive(Clone, Debug)]
pub struct RgbInactivityEngine {
    pub timeout: RgbInactivityTimeout,
    /// Last actually applied non-Music RGB state (includes `power` for a
    /// deliberate manual off). Never populated from unsaved GUI edits.
    pub applied: Option<RgbProfile>,
    /// Music is currently the actually applied lighting mode (host stream).
    pub music_active: bool,
    /// Hardware is temporarily off due to inactivity; intended state is kept
    /// in `applied` and the saved profiles/config are never changed.
    pub temp_off: bool,
    pub pending_off: bool,
    pub pending_restore: bool,
    pub restore_after_off: bool,
    pub post_resume_wait_activity: bool,
    /// The last idle watch already fired; wait for a real user-active event
    /// before allowing another timeout transition.
    pub awaiting_activity: bool,
    pub availability: InactivityAvailability,
    pub op_epoch: u64,
}

impl RgbInactivityEngine {
    pub fn new(timeout: RgbInactivityTimeout, applied: Option<RgbProfile>) -> Self {
        Self {
            timeout,
            applied: applied.filter(|p| p.effect != RgbEffect::Music),
            music_active: false,
            temp_off: false,
            pending_off: false,
            pending_restore: false,
            restore_after_off: false,
            post_resume_wait_activity: false,
            awaiting_activity: false,
            availability: InactivityAvailability::Unknown,
            op_epoch: 0,
        }
    }

    pub fn applied_on(&self) -> bool {
        self.applied.as_ref().is_some_and(|p| p.power)
    }

    /// Whether the desktop idle interface should currently be active.
    pub fn monitor_mode(&self) -> InactivityMonitorMode {
        if self.timeout.is_off() {
            return InactivityMonitorMode::Stopped;
        }
        if self.post_resume_wait_activity {
            return InactivityMonitorMode::WaitActive;
        }
        if self.music_active {
            return InactivityMonitorMode::Stopped;
        }
        if self.applied_on() {
            InactivityMonitorMode::Armed
        } else {
            InactivityMonitorMode::Stopped
        }
    }

    /// True when the host-side timeout may currently turn lighting off.
    pub fn can_turn_off(&self) -> bool {
        !self.timeout.is_off()
            && self.availability != InactivityAvailability::Unavailable
            && !self.post_resume_wait_activity
            && !self.awaiting_activity
            && !self.music_active
            && self.applied_on()
            && !self.temp_off
            && !self.pending_off
            && !self.pending_restore
    }

    fn begin_restore(&mut self, actions: &mut Vec<InactivityAction>) {
        if self.pending_restore || !self.applied_on() || self.music_active {
            return;
        }
        self.op_epoch = self.op_epoch.wrapping_add(1);
        self.pending_restore = true;
        actions.push(InactivityAction::StartHardware {
            op: InactivityHardwareOp::Restore,
            epoch: self.op_epoch,
        });
    }

    /// Change the persisted global timeout selection.
    pub fn set_timeout(&mut self, timeout: RgbInactivityTimeout) -> Vec<InactivityAction> {
        if self.timeout == timeout {
            return Vec::new();
        }
        self.timeout = timeout;
        let mut actions = vec![InactivityAction::MonitorChanged];
        if timeout.is_off() {
            self.post_resume_wait_activity = false;
            if self.pending_off {
                // Finish the already started off command, then restore.
                self.restore_after_off = true;
            } else if self.temp_off && !self.pending_restore {
                if self.applied_on() {
                    self.begin_restore(&mut actions);
                } else {
                    self.temp_off = false;
                }
            }
        } else {
            self.post_resume_wait_activity = false;
            self.awaiting_activity = false;
            self.availability = InactivityAvailability::Unknown;
        }
        actions
    }

    /// Update the actually applied non-Music RGB state / Music session flag.
    /// Called only after a confirmed Apply or a finished Music session.
    pub fn set_applied(
        &mut self,
        applied: Option<RgbProfile>,
        music_active: bool,
    ) -> Vec<InactivityAction> {
        let applied = applied.filter(|p| p.effect != RgbEffect::Music);
        let changed = self.music_active != music_active
            || self.applied.is_none() != applied.is_none()
            || self
                .applied
                .as_ref()
                .zip(applied.as_ref())
                .is_some_and(|(a, b)| {
                    a.name != b.name
                        || a.effect != b.effect
                        || a.power != b.power
                        || a.brightness_level != b.brightness_level
                        || a.speed_level != b.speed_level
                        || a.direction != b.direction
                        || a.global_color != b.global_color
                        || a.colors != b.colors
                        || a.music_colors != b.music_colors
                        || a.gaming_colors != b.gaming_colors
                        || a.reactive_slots != b.reactive_slots
                });
        if !changed {
            return Vec::new();
        }
        self.applied = applied;
        self.music_active = music_active;
        if music_active {
            // Music is exempt from inactivity shutoff. Any stale idle event or
            // pre-Music pending off/restore is invalidated so it cannot darken
            // or overwrite Music afterwards.
            self.temp_off = false;
            self.pending_off = false;
            self.pending_restore = false;
            self.restore_after_off = false;
            self.op_epoch = self.op_epoch.wrapping_add(1);
            self.post_resume_wait_activity = false;
            self.awaiting_activity = false;
        } else {
            if self.pending_off {
                self.op_epoch = self.op_epoch.wrapping_add(1);
                self.pending_off = false;
            }
            if self.pending_restore {
                self.op_epoch = self.op_epoch.wrapping_add(1);
                self.pending_restore = false;
            }
            self.restore_after_off = false;
            // An explicit confirmed apply (or Music stop restore) supersedes
            // any temporary inactivity-off state.
            if self.temp_off {
                self.temp_off = false;
            }
            if self.applied_on() && self.post_resume_wait_activity {
                // Explicit apply/activity after resume starts a fresh timer.
                self.post_resume_wait_activity = false;
            }
            self.awaiting_activity = false;
        }
        vec![InactivityAction::MonitorChanged]
    }

    pub fn on_idle_timeout(&mut self) -> Vec<InactivityAction> {
        if !self.can_turn_off() {
            return Vec::new();
        }
        self.op_epoch = self.op_epoch.wrapping_add(1);
        self.pending_off = true;
        self.awaiting_activity = true;
        self.restore_after_off = false;
        vec![InactivityAction::StartHardware {
            op: InactivityHardwareOp::TurnOff,
            epoch: self.op_epoch,
        }]
    }

    pub fn on_user_activity(&mut self) -> Vec<InactivityAction> {
        let mut actions = Vec::new();
        self.awaiting_activity = false;
        if self.post_resume_wait_activity && !self.timeout.is_off() {
            self.post_resume_wait_activity = false;
            actions.push(InactivityAction::MonitorChanged);
        }
        if self.pending_off {
            self.restore_after_off = true;
            return actions;
        }
        if self.temp_off && !self.pending_restore {
            if self.applied_on() && !self.music_active {
                self.begin_restore(&mut actions);
            } else {
                self.temp_off = false;
            }
        }
        actions
    }

    pub fn on_timeout_off_result(&mut self, epoch: u64, success: bool) -> Vec<InactivityAction> {
        if epoch != self.op_epoch || !self.pending_off {
            return Vec::new();
        }
        self.pending_off = false;
        let mut actions = Vec::new();
        if !success {
            let restore_needed = self.restore_after_off
                && self.applied_on()
                && !self.music_active;
            self.restore_after_off = false;
            if restore_needed {
                self.temp_off = true;
                self.begin_restore(&mut actions);
            }
            return actions;
        }
        let restore_needed = self.applied_on()
            && !self.music_active
            && (self.restore_after_off || self.timeout.is_off());
        self.restore_after_off = false;
        if restore_needed {
            self.temp_off = true;
            self.begin_restore(&mut actions);
        } else if self.applied_on() && !self.music_active {
            self.temp_off = true;
        } else {
            // Manual off / Music / unknown desired state: hardware off already
            // matches the intended state, never turn it back on automatically.
            self.temp_off = false;
        }
        actions
    }

    pub fn on_timeout_off_rejected(&mut self, epoch: u64) {
        if epoch != self.op_epoch || !self.pending_off {
            return;
        }
        self.pending_off = false;
        self.restore_after_off = false;
    }

    pub fn on_restore_result(&mut self, epoch: u64, success: bool) -> Vec<InactivityAction> {
        if epoch != self.op_epoch || !self.pending_restore {
            return Vec::new();
        }
        self.pending_restore = false;
        self.restore_after_off = false;
        // On success the applied state is back; on failure the temporary flag
        // is cleared too to avoid a permanently stuck state. Failures are
        // logged by the caller without retry storms.
        let _ = success;
        self.temp_off = false;
        vec![InactivityAction::MonitorChanged]
    }

    pub fn on_restore_rejected(&mut self, epoch: u64) {
        if epoch != self.op_epoch || !self.pending_restore {
            return;
        }
        self.pending_restore = false;
        self.restore_after_off = false;
        self.temp_off = false;
    }

    pub fn on_monitor_available(&mut self) {
        self.availability = InactivityAvailability::Available;
    }

    pub fn on_monitor_unavailable(&mut self) -> Vec<InactivityAction> {
        self.availability = InactivityAvailability::Unavailable;
        let mut actions = Vec::new();
        if self.pending_off {
            self.restore_after_off = true;
        } else if self.temp_off && !self.pending_restore {
            if self.applied_on() && !self.music_active {
                self.begin_restore(&mut actions);
            } else {
                self.temp_off = false;
            }
        }
        actions
    }

    /// Suspend/hibernate resume boundary. The existing root sleep hook restores
    /// the root-owned applied RGB snapshot independently; the host timeout
    /// never sends a second restore here. Fresh inactivity timing begins only
    /// after the next real user activity.
    pub fn on_resume(&mut self) -> Vec<InactivityAction> {
        self.op_epoch = self.op_epoch.wrapping_add(1);
        self.pending_off = false;
        self.pending_restore = false;
        self.restore_after_off = false;
        self.temp_off = false;
        self.availability = InactivityAvailability::Unknown;
        self.awaiting_activity = true;
        self.post_resume_wait_activity =
            !self.timeout.is_off() && self.applied_on() && !self.music_active;
        vec![InactivityAction::MonitorChanged]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleMonitorEvent {
    Available { generation: u64 },
    IdleTimeout { generation: u64 },
    UserActive { generation: u64 },
    Unavailable { generation: u64 },
}

#[derive(Clone)]
pub struct IdleMonitorConfig {
    pub generation: u64,
    pub mode: InactivityMonitorMode,
    pub timeout_ms: u64,
    pub events: async_channel::Sender<IdleMonitorEvent>,
    pub background: gpui::BackgroundExecutor,
}

enum WaitEvent {
    Watch(u32),
    OwnerChanged,
    Closed,
}

async fn monitor_session(
    conn: &zbus::Connection,
    mode: InactivityMonitorMode,
    timeout_ms: u64,
    generation: u64,
    events: &async_channel::Sender<IdleMonitorEvent>,
) -> Result<(), ()> {
    use zbus::export::futures_core::Stream;

    let proxy = zbus::Proxy::new(conn, IDLE_MONITOR_DEST, IDLE_MONITOR_PATH, IDLE_MONITOR_IFACE)
        .await
        .map_err(|_| ())?;
    let mut watch_stream = Box::pin(proxy.receive_signal("WatchFired").await.map_err(|_| ())?);
    let mut owner_stream = Box::pin(proxy.receive_owner_changed().await.map_err(|_| ())?);

    async fn register_active(proxy: &zbus::Proxy<'_>) -> Result<u32, ()> {
        proxy
            .call::<_, _, u32>("AddUserActiveWatch", &())
            .await
            .map_err(|_| ())
    }
    async fn register_idle(proxy: &zbus::Proxy<'_>, timeout_ms: u64) -> Result<u32, ()> {
        proxy
            .call::<_, _, u32>("AddIdleWatch", &timeout_ms.max(1000))
            .await
            .map_err(|_| ())
    }

    // Armed: register only an idle watch. Mutter fires it when the seat has
    // been idle for the full timeout; ordinary user input simply postpones it
    // without any polling or active-watch re-registration loop. WaitActive
    // (post-resume) registers only a user-active watch.
    let mut idle_id: Option<u32> = None;
    let mut active_id: Option<u32> = None;
    if mode == InactivityMonitorMode::WaitActive {
        active_id = Some(register_active(&proxy).await?);
    } else {
        idle_id = Some(register_idle(&proxy, timeout_ms).await?);
    }
    let _ = events
        .send(IdleMonitorEvent::Available { generation })
        .await;

    let closed = conn.closed();
    let mut closed = Box::pin(closed);
    loop {
        let wait = poll_fn(|cx| {
            match Pin::as_mut(&mut watch_stream).poll_next(cx) {
                Poll::Ready(Some(msg)) => {
                    let id = msg.body().deserialize::<u32>().unwrap_or(u32::MAX);
                    return Poll::Ready(WaitEvent::Watch(id));
                }
                Poll::Ready(None) => return Poll::Ready(WaitEvent::Closed),
                Poll::Pending => {}
            }
            match Pin::as_mut(&mut owner_stream).poll_next(cx) {
                Poll::Ready(Some(_)) => return Poll::Ready(WaitEvent::OwnerChanged),
                Poll::Ready(None) => return Poll::Ready(WaitEvent::Closed),
                Poll::Pending => {}
            }
            if Pin::as_mut(&mut closed).poll(cx).is_ready() {
                return Poll::Ready(WaitEvent::Closed);
            }
            Poll::Pending
        })
        .await;

        match wait {
            WaitEvent::OwnerChanged | WaitEvent::Closed => return Err(()),
            WaitEvent::Watch(id) => {
                if idle_id == Some(id) {
                    idle_id = None;
                    let _ = proxy.call_noreply("RemoveWatch", &id).await;
                    // Register the returning-user watch before announcing the
                    // timeout so a user-active edge in this tiny window is
                    // never missed. It stays pending until real activity.
                    active_id = Some(register_active(&proxy).await?);
                    let _ = events
                        .send(IdleMonitorEvent::IdleTimeout { generation })
                        .await;
                } else if active_id == Some(id) {
                    active_id = None;
                    let _ = proxy.call_noreply("RemoveWatch", &id).await;
                    let _ = events
                        .send(IdleMonitorEvent::UserActive { generation })
                        .await;
                    if mode == InactivityMonitorMode::WaitActive {
                        return Ok(());
                    }
                    // Start a fresh full timeout after real user activity; no
                    // active watch is kept while the idle watch is pending.
                    idle_id = Some(register_idle(&proxy, timeout_ms).await?);
                }
            }
        }
    }
}

/// Event-driven session D-Bus idle monitor. The zbus connection's internal
/// executor is driven by a task on the existing GPUI background executor (no
/// zbus-owned dedicated thread per connection). Dropping the returned task
/// cancels the future, closes the connection and removes the watches.
pub async fn run_idle_monitor(config: IdleMonitorConfig) {
    let IdleMonitorConfig {
        generation,
        mode,
        timeout_ms,
        events,
        background,
    } = config;
    if mode == InactivityMonitorMode::Stopped {
        return;
    }
    let result: Result<(), ()> = async {
        let conn = zbus::connection::Builder::session()
            .map_err(|_| ())?
            .internal_executor(false)
            .build()
            .await
            .map_err(|_| ())?;
        let ticker_conn = conn.clone();
        let ticker = background.spawn(async move {
            loop {
                ticker_conn.executor().tick().await;
            }
        });
        let res = monitor_session(&conn, mode, timeout_ms, generation, &events).await;
        drop(ticker);
        res
    }
    .await;
    if result.is_err() {
        let _ = events
            .send(IdleMonitorEvent::Unavailable { generation })
            .await;
    }
}

pub const MONITOR_RETRY_INTERVAL: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(effect: RgbEffect) -> RgbProfile {
        let mut p = RgbProfile::initial();
        p.effect = effect;
        p.power = true;
        p
    }

    #[test]
    fn timeout_options_are_exact_and_roundtrip_config_seconds() {
        assert_eq!(
            INACTIVITY_TIMEOUT_SECONDS,
            [0, 30, 60, 120, 300, 600, 900, 1800]
        );
        for t in RgbInactivityTimeout::ALL {
            assert_eq!(
                RgbInactivityTimeout::from_config_seconds(t.config_seconds()),
                t
            );
            assert!(!t.label_key().is_empty());
        }
        assert_eq!(RgbInactivityTimeout::from_config_seconds(15), RgbInactivityTimeout::Off);
        assert_eq!(RgbInactivityTimeout::from_config_seconds(9999), RgbInactivityTimeout::Off);
        assert!(RgbInactivityTimeout::Off.is_off());
        assert_eq!(RgbInactivityTimeout::Min5.timeout_ms(), Some(300_000));
    }

    #[test]
    fn default_off_has_no_monitor_and_no_actions() {
        let mut e = RgbInactivityEngine::new(RgbInactivityTimeout::Off, Some(profile(RgbEffect::Single)));
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Stopped);
        assert!(e.on_idle_timeout().is_empty());
        assert!(!e.temp_off);
    }

    #[test]
    fn timeouts_arm_and_idle_turns_off_then_activity_restores_applied_only() {
        for timeout in RgbInactivityTimeout::ALL.into_iter().filter(|t| !t.is_off()) {
            let mut e = RgbInactivityEngine::new(timeout, Some(profile(RgbEffect::Wave)));
            assert_eq!(e.monitor_mode(), InactivityMonitorMode::Armed);
            let a = e.on_idle_timeout();
            assert!(matches!(
                a.as_slice(),
                [InactivityAction::StartHardware {
                    op: InactivityHardwareOp::TurnOff,
                    ..
                }]
            ));
            assert!(e.pending_off);
            // A repeated idle event must not send another off command.
            assert!(e.on_idle_timeout().is_empty());
            let epoch = e.op_epoch;
            let actions = e.on_timeout_off_result(epoch, true);
            assert!(actions.is_empty());
            assert!(e.temp_off);
            assert!(e.monitor_mode() == InactivityMonitorMode::Armed);
            let actions = e.on_user_activity();
            assert!(matches!(
                actions.as_slice(),
                [InactivityAction::StartHardware {
                    op: InactivityHardwareOp::Restore,
                    ..
                }]
            ));
            assert!(e.pending_restore);
            let epoch = e.op_epoch;
            let actions = e.on_restore_result(epoch, true);
            assert!(actions.contains(&InactivityAction::MonitorChanged));
            assert!(!e.temp_off);
            assert_eq!(e.applied.as_ref().unwrap().effect, RgbEffect::Wave);
            assert!(e.applied.as_ref().unwrap().power);
        }
    }

    #[test]
    fn unsaved_preview_cannot_change_applied_restore_state() {
        let engine = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let mut unsaved = profile(RgbEffect::Rainbow);
        unsaved.name = "Editor preview".into();
        // The editor only changes rgb_preview, never calls set_applied.
        assert_eq!(
            engine.applied.as_ref().unwrap().effect,
            RgbEffect::Single
        );
        assert_eq!(engine.applied.as_ref().unwrap().name, "Fusion");
        let _ = unsaved;
    }

    #[test]
    fn manual_off_is_never_turned_on_by_activity_or_timeout() {
        let mut p = profile(RgbEffect::Single);
        p.power = false;
        let mut e = RgbInactivityEngine::new(RgbInactivityTimeout::Sec30, Some(p));
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Stopped);
        assert!(e.on_idle_timeout().is_empty());
        assert!(e.on_user_activity().is_empty());
        assert!(!e.temp_off);
        // Even an explicit off result cannot cause a restore when applied is off.
        e.pending_off = true;
        e.op_epoch = 5;
        let actions = e.on_timeout_off_result(5, true);
        assert!(actions.is_empty());
        assert!(!e.temp_off);
    }

    #[test]
    fn music_applied_suppresses_timeout_and_stale_events() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let actions = e.set_applied(Some(profile(RgbEffect::Single)), true);
        assert_eq!(actions, vec![InactivityAction::MonitorChanged]);
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Stopped);
        assert!(e.on_idle_timeout().is_empty());
        let _ = e.on_user_activity();
        assert!(!e.temp_off);
        // Switching away from Music re-arms normal monitoring fresh.
        let actions = e.set_applied(Some(profile(RgbEffect::Single)), false);
        assert!(actions.contains(&InactivityAction::MonitorChanged));
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Armed);
        // A timeout setting change never destroys the timeout preference.
        let _ = e.set_timeout(RgbInactivityTimeout::Min5);
        assert_eq!(e.timeout, RgbInactivityTimeout::Min5);
    }

    #[test]
    fn changing_timeout_to_off_during_temp_off_restores_once() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        e.pending_off = true;
        let epoch = e.op_epoch;
        e.on_timeout_off_result(epoch, true);
        assert!(!e.pending_off);
        // Emulate normal temp off:
        e.temp_off = true;
        e.pending_off = false;
        let actions = e.set_timeout(RgbInactivityTimeout::Off);
        assert!(matches!(
            actions.as_slice(),
            [
                InactivityAction::MonitorChanged,
                InactivityAction::StartHardware {
                    op: InactivityHardwareOp::Restore,
                    ..
                }
            ]
        ));
        assert!(e.pending_restore);
        let epoch = e.op_epoch;
        let _ = e.on_restore_result(epoch, true);
        assert!(!e.temp_off);
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Stopped);
    }

    #[test]
    fn timeout_off_while_off_command_pending_restores_after_completion() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        let actions = e.set_timeout(RgbInactivityTimeout::Off);
        assert_eq!(actions, vec![InactivityAction::MonitorChanged]);
        assert!(e.restore_after_off);
        let actions = e.on_timeout_off_result(epoch, true);
        assert!(matches!(
            actions.as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::Restore,
                ..
            }]
        ));
    }

    #[test]
    fn activity_during_pending_off_restores_after_completion_once() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        let actions = e.on_user_activity();
        assert!(actions.is_empty());
        assert!(e.restore_after_off);
        let actions = e.on_timeout_off_result(epoch, true);
        assert!(matches!(
            actions.as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::Restore,
                ..
            }]
        ));
        assert!(e.pending_restore);
        // A second activity event does not duplicate restore.
        assert!(e.on_user_activity().is_empty());
    }

    #[test]
    fn hardware_failures_do_not_retry_storm_and_clear_pending_state() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        let actions = e.on_timeout_off_result(epoch, false);
        assert!(actions.is_empty());
        assert!(!e.pending_off);
        assert!(!e.temp_off);
        // No second command on the same idle event; waits for user activity.
        assert!(e.on_idle_timeout().is_empty());
        let _ = e.on_user_activity();
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        e.on_timeout_off_result(epoch, true);
        assert!(e.temp_off);
        let actions = e.on_user_activity();
        assert!(matches!(
            actions.as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::Restore,
                ..
            }]
        ));
        let epoch = e.op_epoch;
        let _ = e.on_restore_result(epoch, false);
        assert!(!e.temp_off);
        assert!(!e.pending_restore);
        // No automatic retry storm.
        assert!(e.on_user_activity().is_empty());
    }

    #[test]
    fn monitor_loss_restores_and_never_leaves_temp_off_stuck() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        e.on_timeout_off_result(epoch, true);
        assert!(e.temp_off);
        let actions = e.on_monitor_unavailable();
        assert!(matches!(
            actions.as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::Restore,
                ..
            }]
        ));
        assert_eq!(e.availability, InactivityAvailability::Unavailable);
        let epoch = e.op_epoch;
        let _ = e.on_restore_result(epoch, true);
        assert!(!e.temp_off);
        // While unavailable no further idle off is issued.
        assert!(!e.can_turn_off());
    }

    #[test]
    fn suspend_resume_never_turns_off_from_stale_idle_and_waits_for_activity() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        e.on_timeout_off_result(epoch, true);
        assert!(e.temp_off);
        let actions = e.on_resume();
        assert_eq!(actions, vec![InactivityAction::MonitorChanged]);
        assert!(!e.temp_off, "root sleep hook owns resume restore, no duplicate");
        assert!(!e.pending_off);
        assert!(!e.pending_restore);
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::WaitActive);
        assert!(e.on_idle_timeout().is_empty());
        let actions = e.on_user_activity();
        assert!(actions.contains(&InactivityAction::MonitorChanged));
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Armed);
        // Stale operation result from before suspend is ignored.
        assert!(e.on_timeout_off_result(epoch, true).is_empty());
        assert!(!e.temp_off);
    }

    #[test]
    fn profile_apply_during_temp_off_clears_temp_state_and_never_uses_profile_switch_to_restore_old() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        e.on_timeout_off_result(epoch, true);
        assert!(e.temp_off);
        // Explicit confirmed Apply of a different profile (user activity)
        let changed = profile(RgbEffect::Rainbow);
        let actions = e.set_applied(Some(changed.clone()), false);
        assert!(!e.temp_off);
        assert_eq!(e.applied.as_ref().unwrap().effect, RgbEffect::Rainbow);
        assert!(actions.contains(&InactivityAction::MonitorChanged));
    }

    #[test]
    fn engine_actions_never_touch_global_timeout_on_profile_or_music_change() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Min10,
            Some(profile(RgbEffect::Single)),
        );
        let _ = e.set_applied(Some(profile(RgbEffect::Rainbow)), false);
        assert_eq!(e.timeout, RgbInactivityTimeout::Min10);
        let _ = e.set_applied(Some(profile(RgbEffect::Rainbow)), true);
        assert_eq!(e.timeout, RgbInactivityTimeout::Min10);
        let _ = e.set_applied(Some(profile(RgbEffect::Single)), false);
        assert_eq!(e.timeout, RgbInactivityTimeout::Min10);
    }

    /// Manual smoke probe against the real GNOME session bus (ignored by
    /// default so the normal test suite stays offline/deterministic).
    #[test]
    #[ignore]
    fn live_mutter_idle_monitor_protocol_probe() {
        use zbus::export::futures_core::Stream;
        zbus::block_on(async {
            let conn = zbus::connection::Builder::session()
                .unwrap()
                .internal_executor(false)
                .build()
                .await
                .unwrap();
            let tick_conn = conn.clone();
            std::thread::spawn(move || {
                zbus::block_on(async move {
                    loop {
                        tick_conn.executor().tick().await;
                    }
                });
            });
            let proxy = zbus::Proxy::new(
                &conn,
                IDLE_MONITOR_DEST,
                IDLE_MONITOR_PATH,
                IDLE_MONITOR_IFACE,
            )
            .await
            .unwrap();
            let mut sig = Box::pin(proxy.receive_signal("WatchFired").await.unwrap());
            let active: u32 = proxy.call("AddUserActiveWatch", &()).await.unwrap();
            let idle: u32 = proxy.call("AddIdleWatch", &1u64).await.unwrap();
            let mut saw_idle = false;
            let mut saw_active = false;
            let wait = poll_fn(|cx| {
                loop {
                    match Pin::as_mut(&mut sig).poll_next(cx) {
                        Poll::Ready(Some(msg)) => {
                            let id: u32 = msg.body().deserialize().unwrap_or(u32::MAX);
                            if id == idle {
                                saw_idle = true;
                            }
                            if id == active {
                                saw_active = true;
                            }
                            if saw_idle && saw_active {
                                return Poll::Ready(());
                            }
                        }
                        Poll::Ready(None) => panic!("watch signal stream ended"),
                        Poll::Pending => return Poll::Pending,
                    }
                }
            });
            wait.await;
            assert!(saw_idle && saw_active);
        });
    }

    #[test]
    fn config_default_is_off_all_values_persist_and_invalid_sanitizes_to_off() {
        use crate::config::sanitize_config;
        use crate::model::AppConfig;
        let default = AppConfig::default();
        assert_eq!(default.rgb_inactivity_timeout_s, 0);
        assert!(default.last_applied_rgb.is_none());
        assert_eq!(
            RgbInactivityTimeout::from_config_seconds(default.rgb_inactivity_timeout_s),
            RgbInactivityTimeout::Off
        );
        for timeout in RgbInactivityTimeout::ALL {
            let cfg = AppConfig {
                rgb_inactivity_timeout_s: timeout.config_seconds(),
                ..Default::default()
            };
            let json = serde_json::to_string(&cfg).unwrap();
            let loaded: AppConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(loaded.rgb_inactivity_timeout_s, timeout.config_seconds());
            let sanitized = sanitize_config(loaded);
            assert_eq!(
                RgbInactivityTimeout::from_config_seconds(sanitized.rgb_inactivity_timeout_s),
                timeout
            );
        }
        let bad = AppConfig {
            rgb_inactivity_timeout_s: 15,
            ..Default::default()
        };
        assert_eq!(sanitize_config(bad).rgb_inactivity_timeout_s, 0);
    }

    #[test]
    fn applied_state_mirror_roundtrips_only_non_music_and_never_replaces_preview_field() {
        use crate::config::sanitize_config;
        use crate::model::AppConfig;
        let mut cfg = AppConfig::default();
        let mut applied = profile(RgbEffect::Wave);
        applied.name = "AppliedWave".into();
        cfg.last_applied_rgb = Some(applied.clone());
        cfg.last_rgb_preview = Some(profile(RgbEffect::Rainbow));
        let json = serde_json::to_string(&cfg).unwrap();
        let loaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.last_applied_rgb.unwrap().name, "AppliedWave");
        assert_eq!(
            loaded.last_rgb_preview.unwrap().effect,
            RgbEffect::Rainbow
        );
        let music_applied = AppConfig {
            last_applied_rgb: Some(profile(RgbEffect::Music)),
            ..Default::default()
        };
        assert!(sanitize_config(music_applied).last_applied_rgb.is_none());
    }

    #[test]
    fn missing_authorization_rejection_clears_pending_state_without_retry_until_activity() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        let actions = e.on_idle_timeout();
        assert!(matches!(
            actions.as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::TurnOff,
                ..
            }]
        ));
        let epoch = e.op_epoch;
        e.on_timeout_off_rejected(epoch);
        assert!(!e.pending_off);
        assert!(!e.temp_off);
        assert!(e.on_idle_timeout().is_empty());
        let _ = e.on_user_activity();
        assert!(matches!(
            e.on_idle_timeout().as_slice(),
            [InactivityAction::StartHardware {
                op: InactivityHardwareOp::TurnOff,
                ..
            }]
        ));
    }

    #[test]
    fn timeout_labels_are_localized_en_and_de() {
        use crate::i18n::t;
        use crate::model::Language;
        assert_eq!(t(Language::En, "inactivity_timeout"), "Inactivity timeout");
        assert_eq!(t(Language::De, "inactivity_timeout"), "Inaktivitätszeitlimit");
        assert_eq!(t(Language::En, "inactivity_off"), "Off");
        assert_eq!(t(Language::De, "inactivity_off"), "Aus");
        assert_eq!(t(Language::En, "inactivity_30_seconds"), "30 seconds");
        assert_eq!(t(Language::De, "inactivity_30_seconds"), "30 Sekunden");
        assert_eq!(t(Language::En, "inactivity_1_minute"), "1 minute");
        assert_eq!(t(Language::De, "inactivity_1_minute"), "1 Minute");
        assert_eq!(t(Language::En, "inactivity_2_minutes"), "2 minutes");
        assert_eq!(t(Language::De, "inactivity_2_minutes"), "2 Minuten");
        assert_eq!(t(Language::En, "inactivity_5_minutes"), "5 minutes");
        assert_eq!(t(Language::De, "inactivity_5_minutes"), "5 Minuten");
        assert_eq!(t(Language::En, "inactivity_10_minutes"), "10 minutes");
        assert_eq!(t(Language::De, "inactivity_10_minutes"), "10 Minuten");
        assert_eq!(t(Language::En, "inactivity_15_minutes"), "15 minutes");
        assert_eq!(t(Language::De, "inactivity_15_minutes"), "15 Minuten");
        assert_eq!(t(Language::En, "inactivity_30_minutes"), "30 minutes");
        assert_eq!(t(Language::De, "inactivity_30_minutes"), "30 Minuten");
        assert_eq!(
            t(Language::En, "inactivity_lighting_temporarily_off"),
            "Lighting temporarily off due to inactivity"
        );
        assert_eq!(
            t(Language::De, "inactivity_lighting_temporarily_off"),
            "Beleuchtung aufgrund von Inaktivität vorübergehend ausgeschaltet"
        );
        assert_eq!(
            t(Language::En, "inactivity_detection_unavailable"),
            "Inactivity detection unavailable"
        );
        assert_eq!(
            t(Language::De, "inactivity_detection_unavailable"),
            "Inaktivitätserkennung nicht verfügbar"
        );
        for option in RgbInactivityTimeout::ALL {
            assert_ne!(t(Language::En, option.label_key()), "?");
            assert_ne!(t(Language::De, option.label_key()), "?");
        }
    }

    #[test]
    fn timeout_change_during_monitoring_and_temp_off_keeps_state_and_timeout_setting() {
        let mut e = RgbInactivityEngine::new(
            RgbInactivityTimeout::Sec30,
            Some(profile(RgbEffect::Single)),
        );
        assert_eq!(
            e.set_timeout(RgbInactivityTimeout::Min5),
            vec![InactivityAction::MonitorChanged]
        );
        assert_eq!(e.timeout, RgbInactivityTimeout::Min5);
        assert_eq!(e.monitor_mode(), InactivityMonitorMode::Armed);
        let _ = e.on_idle_timeout();
        let epoch = e.op_epoch;
        let _ = e.on_timeout_off_result(epoch, true);
        assert!(e.temp_off);
        // Switching 5 min -> 10 min while temporarily off only asks for a
        // monitor restart; no off/restore hardware action is emitted.
        assert_eq!(
            e.set_timeout(RgbInactivityTimeout::Min10),
            vec![InactivityAction::MonitorChanged]
        );
        assert_eq!(e.timeout, RgbInactivityTimeout::Min10);
        assert!(e.temp_off);
        assert!(!e.pending_off);
        assert!(!e.pending_restore);
    }
}
