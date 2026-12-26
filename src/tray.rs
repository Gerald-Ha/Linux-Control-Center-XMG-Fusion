// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Native system tray integration via StatusNotifierItem + com.canonical.dbusmenu.
//!
//! This module only presents UI actions and read-only mode labels supplied by
//! the main application. It never talks to hardware, the privileged helper or
//! the lifecycle service. If no StatusNotifierWatcher is available (for
//! example a desktop without an AppIndicator host), registration fails safely
//! and the GUI remains the primary, fully accessible interface.

use crate::i18n::t;
use crate::model::{BatteryProfile, FanMode, Language};
use crate::power::{self, PowerAction, PowerCaps};
use crate::tray_icon::{TRAY_22_ARGB, TRAY_22_H, TRAY_22_W, TRAY_32_ARGB, TRAY_32_H, TRAY_32_W};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub const APP_ID: &str = "linux-control-center-xmg";
pub const TRAY_ICON_NAME: &str = "linux-control-center-xmg-symbolic";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const ITEM_OPEN: i32 = 1;
const ITEM_FAN: i32 = 2;
const ITEM_BATTERY: i32 = 3;
const ITEM_SEPARATOR_1: i32 = 4;
const ITEM_FAN_BOOST: i32 = 5;
const ITEM_SEPARATOR_2: i32 = 6;
const ITEM_SUSPEND: i32 = 7;
const ITEM_HIBERNATE: i32 = 8;
const ITEM_SEPARATOR_3: i32 = 9;
const ITEM_QUIT: i32 = 10;
const MENU_ITEMS: [i32; 10] = [
    ITEM_OPEN,
    ITEM_FAN,
    ITEM_BATTERY,
    ITEM_SEPARATOR_1,
    ITEM_FAN_BOOST,
    ITEM_SEPARATOR_2,
    ITEM_SUSPEND,
    ITEM_HIBERNATE,
    ITEM_SEPARATOR_3,
    ITEM_QUIT,
];
const WATCHER_BUS: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";

type Pixmap = (i32, i32, Vec<u8>);
type ToolTip = (String, Vec<Pixmap>, String, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayLabels {
    pub open: String,
    pub fan: String,
    pub battery: String,
    pub fan_boost: String,
    pub suspend: String,
    pub hibernate: String,
    pub quit: String,
    pub title: String,
    pub tooltip: String,
    /// Fan Boost is checkable only when the confirmed kernel state is known.
    pub boost_known: bool,
    /// Confirmed hardware state (`boost_active && boost_consistent`).
    pub boost_active: bool,
    /// False while unknown, unavailable, read-only, blocked or a transaction
    /// (including an open consent dialog) is in progress.
    pub boost_enabled: bool,
}

impl TrayLabels {
    pub fn loading(lang: Language) -> Self {
        Self {
            open: t(lang, "tray_menu_open").to_string(),
            fan: format!("{}: {}", t(lang, "tray_menu_fan"), t(lang, "unknown")),
            battery: format!("{}: {}", t(lang, "tray_menu_battery"), t(lang, "unknown")),
            fan_boost: t(lang, "fan_boost").to_string(),
            suspend: t(lang, "tray_menu_suspend").to_string(),
            hibernate: t(lang, "tray_menu_hibernate").to_string(),
            quit: t(lang, "tray_menu_quit").to_string(),
            title: t(lang, "app_name").to_string(),
            tooltip: t(lang, "app_full").to_string(),
            boost_known: false,
            boost_active: false,
            boost_enabled: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_state(
        lang: Language,
        fan_mode: FanMode,
        fan_known: bool,
        battery: BatteryProfile,
        battery_known: bool,
        boost_known: bool,
        boost_active: bool,
        boost_enabled: bool,
    ) -> Self {
        let fan_value = if fan_known {
            t(lang, fan_mode.key())
        } else {
            t(lang, "unknown")
        };
        let battery_value = if battery_known {
            t(lang, battery.key())
        } else {
            t(lang, "unknown")
        };
        Self {
            open: t(lang, "tray_menu_open").to_string(),
            fan: format!("{}: {}", t(lang, "tray_menu_fan"), fan_value),
            battery: format!("{}: {}", t(lang, "tray_menu_battery"), battery_value),
            fan_boost: t(lang, "fan_boost").to_string(),
            suspend: t(lang, "tray_menu_suspend").to_string(),
            hibernate: t(lang, "tray_menu_hibernate").to_string(),
            quit: t(lang, "tray_menu_quit").to_string(),
            title: t(lang, "app_name").to_string(),
            tooltip: t(lang, "app_full").to_string(),
            boost_known,
            boost_active: boost_known && boost_active,
            boost_enabled: boost_known && boost_enabled,
        }
    }

    /// Replace the fan and battery value texts with the central state view so
    /// the tray, Overview and Cooling always show the same actual state.
    pub fn with_state_texts(mut self, lang: Language, fan_value: &str, battery_value: &str) -> Self {
        self.fan = format!("{}: {}", t(lang, "tray_menu_fan"), fan_value);
        self.battery = format!("{}: {}", t(lang, "tray_menu_battery"), battery_value);
        self
    }

    fn boost_toggle_state(&self) -> i32 {
        if self.boost_known && self.boost_active {
            1
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    ShowFan,
    ShowBattery,
    ToggleFanBoost,
    Quit,
    /// Power action via logind failed (localized toast is shown by the app).
    PowerError,
    /// Internal startup notification: tray registered and is usable.
    TrayReady,
    /// Internal startup notification: tray unavailable after bounded wait.
    TrayUnavailable,
}

struct TrayShared {
    available: AtomicBool,
    visible: AtomicBool,
    revision: AtomicU32,
    labels: Mutex<TrayLabels>,
    power: Mutex<PowerCaps>,
}

impl TrayShared {
    fn new(labels: TrayLabels, visible: bool) -> Self {
        Self {
            available: AtomicBool::new(false),
            visible: AtomicBool::new(visible),
            revision: AtomicU32::new(1),
            labels: Mutex::new(labels),
            power: Mutex::new(PowerCaps::default()),
        }
    }
    fn labels(&self) -> TrayLabels {
        self.labels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    fn power_caps(&self) -> PowerCaps {
        *self.power.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set_power_caps(&self, caps: PowerCaps) -> bool {
        let mut guard = self.power.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == caps {
            return false;
        }
        *guard = caps;
        self.revision.fetch_add(1, Ordering::Relaxed);
        true
    }
    fn set_labels(&self, labels: TrayLabels) -> bool {
        let mut guard = self.labels.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == labels {
            return false;
        }
        *guard = labels;
        self.revision.fetch_add(1, Ordering::Relaxed);
        true
    }
}

enum TrayCommand {
    SetLabels(Box<TrayLabels>),
    SetVisible(bool),
    RefreshPowerCaps,
    Stop,
}

#[derive(Clone)]
pub struct TrayHandle {
    shared: Arc<TrayShared>,
    cmd_tx: mpsc::Sender<TrayCommand>,
    action_tx: async_channel::Sender<TrayAction>,
}

impl TrayHandle {
    pub fn is_available(&self) -> bool {
        self.shared.available.load(Ordering::Relaxed)
    }
    /// Ask the existing single-instance main loop to open/activate the main
    /// window (used by a manual second launch and tray activation).
    pub fn request_open(&self) {
        let _ = self.action_tx.try_send(TrayAction::Open);
    }
    pub fn update_labels(&self, labels: TrayLabels) {
        let _ = self.cmd_tx.send(TrayCommand::SetLabels(Box::new(labels)));
    }
    pub fn set_visible(&self, visible: bool) {
        self.shared.visible.store(visible, Ordering::Relaxed);
        let _ = self.cmd_tx.send(TrayCommand::SetVisible(visible));
    }
    /// Event-driven refresh after LCC changes hibernate configuration (no polling).
    pub fn refresh_power_caps(&self) {
        let _ = self.cmd_tx.send(TrayCommand::RefreshPowerCaps);
    }
    /// End the tray thread and release the D-Bus service name so the
    /// StatusNotifierItem disappears cleanly on quit/package upgrade.
    pub fn shutdown(&self) {
        self.shared.available.store(false, Ordering::Relaxed);
        let _ = self.cmd_tx.send(TrayCommand::Stop);
    }
}

/// Start the tray thread. Returns a handle for the GUI and the event receiver
/// owned by the application-level tray controller.
pub fn start(
    initial_labels: TrayLabels,
    visible: bool,
) -> (TrayHandle, async_channel::Receiver<TrayAction>) {
    let shared = Arc::new(TrayShared::new(initial_labels, visible));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (action_tx, action_rx) = async_channel::unbounded();
    let shared_thread = Arc::clone(&shared);
    let action_for_err = action_tx.clone();
    let action_for_spawn_err = action_tx.clone();
    let action_for_handle = action_tx.clone();
    let spawned = std::thread::Builder::new()
        .name("lcc-status-tray".into())
        .spawn(move || {
            if let Err(e) = run_tray(shared_thread, cmd_rx, action_tx) {
                let _ = action_for_err.try_send(TrayAction::TrayUnavailable);
                eprintln!("lcc: system tray unavailable: {e}");
            }
        });
    if spawned.is_err() {
        eprintln!("lcc: could not start system tray thread");
        let _ = action_for_spawn_err.try_send(TrayAction::TrayUnavailable);
    }
    (
        TrayHandle {
            shared,
            cmd_tx,
            action_tx: action_for_handle,
        },
        action_rx,
    )
}

fn icon_path() -> OwnedObjectPath {
    OwnedObjectPath::try_from(MENU_PATH.to_string()).expect("static menu path")
}

fn s_value(value: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(value)).expect("owned string")
}

struct StatusNotifierItem {
    shared: Arc<TrayShared>,
    actions: async_channel::Sender<TrayAction>,
}

impl StatusNotifierItem {
    fn send(&self, action: TrayAction) {
        let _ = self.actions.try_send(action);
    }
}

fn icon_pixmaps() -> Vec<Pixmap> {
    vec![
        (TRAY_22_W, TRAY_22_H, TRAY_22_ARGB.to_vec()),
        (TRAY_32_W, TRAY_32_H, TRAY_32_ARGB.to_vec()),
    ]
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItem {
    #[zbus(property, name = "Category")]
    fn category(&self) -> String {
        "ApplicationStatus".into()
    }
    #[zbus(property, name = "Id")]
    fn id(&self) -> String {
        APP_ID.into()
    }
    #[zbus(property, name = "Title")]
    fn title(&self) -> String {
        self.shared.labels().title
    }
    #[zbus(property, name = "Status")]
    fn status(&self) -> String {
        if self.shared.visible.load(Ordering::Relaxed) {
            "Active".into()
        } else {
            "Passive".into()
        }
    }
    #[zbus(property, name = "WindowId")]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property, name = "IconThemePath")]
    fn icon_theme_path(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "Menu")]
    fn menu(&self) -> OwnedObjectPath {
        icon_path()
    }
    #[zbus(property, name = "ItemIsMenu")]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property, name = "IconName")]
    fn icon_name(&self) -> String {
        TRAY_ICON_NAME.into()
    }
    #[zbus(property, name = "IconPixmap")]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        icon_pixmaps()
    }
    #[zbus(property, name = "OverlayIconName")]
    fn overlay_icon_name(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "OverlayIconPixmap")]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }
    #[zbus(property, name = "AttentionIconName")]
    fn attention_icon_name(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "AttentionIconPixmap")]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }
    #[zbus(property, name = "AttentionMovieName")]
    fn attention_movie_name(&self) -> String {
        String::new()
    }
    #[zbus(property, name = "ToolTip")]
    fn tool_tip(&self) -> ToolTip {
        let labels = self.shared.labels();
        (String::new(), icon_pixmaps(), labels.title, labels.tooltip)
    }

    #[zbus(name = "Activate")]
    fn activate(&self, _x: i32, _y: i32) {
        self.send(TrayAction::Open);
    }
    #[zbus(name = "SecondaryActivate")]
    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.send(TrayAction::Open);
    }
    #[zbus(name = "XAyatanaSecondaryActivate")]
    fn x_ayatana_secondary_activate(&self, _timestamp: u32) {
        self.send(TrayAction::Open);
    }
    #[zbus(name = "ContextMenu")]
    fn context_menu(&self, _x: i32, _y: i32) {}
    #[zbus(name = "Scroll")]
    fn scroll(&self, _delta: i32, _orientation: String) {}
    // Deliberately no ProvideXdgActivationToken: this GPUI/single-instance
    // application does not consume XDG activation tokens or complete GNOME
    // startup-notification sequences. Returning success from a no-op method
    // made GNOME Shell's AppIndicator menu handler keep a startup sequence
    // pending for the full Mutter startup timeout (~15 s) on every menu click,
    // showing a busy cursor. Omitting the optional SNI method makes the
    // extension receive UnknownMethod, call launch_failed() and cache that the
    // token method is unsupported. Tray/window opening uses the existing
    // single-instance activation socket instead.
}

type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

struct MenuBar {
    shared: Arc<TrayShared>,
    actions: async_channel::Sender<TrayAction>,
}

impl MenuBar {
    fn root_layout(&self, depth: i32, property_names: &[String]) -> Layout {
        let mut props = HashMap::new();
        if wants(property_names, "children-display") {
            props.insert("children-display".into(), s_value("submenu"));
        }
        if wants(property_names, "visible") {
            props.insert("visible".into(), OwnedValue::from(true));
        }
        let mut children = Vec::new();
        if depth != 0 {
            let labels = self.shared.labels();
            let caps = self.shared.power_caps();
            for id in MENU_ITEMS {
                let child = item_layout(&labels, id, property_names, caps);
                if let Ok(owned) = OwnedValue::try_from(Value::new(child)) {
                    children.push(owned);
                }
            }
        }
        (0, props, children)
    }

    fn properties_for(&self, id: i32, property_names: &[String]) -> HashMap<String, OwnedValue> {
        let labels = self.shared.labels();
        menu_item_props_with_caps(&labels, id, property_names, self.shared.power_caps())
    }
}

fn wants(property_names: &[String], name: &str) -> bool {
    property_names.is_empty() || property_names.iter().any(|p| p == name)
}

fn standard_props(
    label: &str,
    enabled: bool,
    property_names: &[String],
) -> HashMap<String, OwnedValue> {
    let mut p = HashMap::new();
    if wants(property_names, "type") {
        p.insert("type".into(), s_value("standard"));
    }
    if wants(property_names, "label") {
        p.insert("label".into(), s_value(label));
    }
    if wants(property_names, "enabled") {
        p.insert("enabled".into(), OwnedValue::from(enabled));
    }
    if wants(property_names, "visible") {
        p.insert("visible".into(), OwnedValue::from(true));
    }
    p
}

fn separator_props(property_names: &[String]) -> HashMap<String, OwnedValue> {
    let mut p = HashMap::new();
    if wants(property_names, "type") {
        p.insert("type".into(), s_value("separator"));
    }
    if wants(property_names, "visible") {
        p.insert("visible".into(), OwnedValue::from(true));
    }
    p
}

fn menu_item_props_with_caps(
    labels: &TrayLabels,
    id: i32,
    property_names: &[String],
    caps: PowerCaps,
) -> HashMap<String, OwnedValue> {
    match id {
        ITEM_OPEN => standard_props(&labels.open, true, property_names),
        ITEM_FAN => standard_props(&labels.fan, true, property_names),
        ITEM_BATTERY => standard_props(&labels.battery, true, property_names),
        ITEM_SEPARATOR_1 | ITEM_SEPARATOR_2 | ITEM_SEPARATOR_3 => separator_props(property_names),
        ITEM_SUSPEND => standard_props(&labels.suspend, caps.suspend, property_names),
        ITEM_HIBERNATE => standard_props(&labels.hibernate, caps.hibernate, property_names),
        ITEM_FAN_BOOST => {
            let mut p = standard_props(&labels.fan_boost, labels.boost_enabled, property_names);
            if wants(property_names, "toggle-type") {
                p.insert("toggle-type".into(), s_value("checkmark"));
            }
            if wants(property_names, "toggle-state") {
                p.insert(
                    "toggle-state".into(),
                    OwnedValue::from(labels.boost_toggle_state()),
                );
            }
            p
        }
        ITEM_QUIT => standard_props(&labels.quit, true, property_names),
        _ => HashMap::new(),
    }
}

#[cfg(test)]
fn menu_item_props(
    labels: &TrayLabels,
    id: i32,
    property_names: &[String],
) -> HashMap<String, OwnedValue> {
    menu_item_props_with_caps(labels, id, property_names, PowerCaps::default())
}

fn item_layout(labels: &TrayLabels, id: i32, property_names: &[String], caps: PowerCaps) -> Layout {
    (id, menu_item_props_with_caps(labels, id, property_names, caps), Vec::new())
}

#[interface(name = "com.canonical.dbusmenu")]
impl MenuBar {
    #[zbus(property, name = "Version")]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property, name = "TextDirection")]
    fn text_direction(&self) -> String {
        "ltr".into()
    }
    #[zbus(property, name = "Status")]
    fn status(&self) -> String {
        "normal".into()
    }
    #[zbus(property, name = "IconThemePath")]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(name = "GetLayout")]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        if parent_id == 0 {
            refresh_power_caps(&self.shared);
        }
        let revision = self.shared.revision.load(Ordering::Relaxed);
        if parent_id != 0 {
            return Ok((revision, (parent_id, HashMap::new(), Vec::new())));
        }
        Ok((revision, self.root_layout(recursion_depth, &property_names)))
    }

    #[zbus(name = "GetGroupProperties")]
    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        ids.into_iter()
            .map(|id| (id, self.properties_for(id, &property_names)))
            .collect()
    }

    #[zbus(name = "GetProperty")]
    fn get_property(&self, id: i32, name: String) -> OwnedValue {
        self.properties_for(id, &[name])
            .into_iter()
            .next()
            .map(|(_, v)| v)
            .unwrap_or_else(|| s_value(""))
    }

    #[zbus(name = "Event")]
    fn event(
        &self,
        id: i32,
        event_id: String,
        _data: OwnedValue,
        _timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        if event_id != "clicked" {
            return Ok(());
        }
        let action = match id {
            ITEM_OPEN => Some(TrayAction::Open),
            ITEM_FAN => Some(TrayAction::ShowFan),
            ITEM_BATTERY => Some(TrayAction::ShowBattery),
            ITEM_FAN_BOOST => Some(TrayAction::ToggleFanBoost),
            ITEM_QUIT => Some(TrayAction::Quit),
            _ => None,
        };
        if let Some(action) = action {
            let _ = self.actions.try_send(action);
        }
        let caps = self.shared.power_caps();
        if id == ITEM_SUSPEND && caps.suspend {
            trigger_power_action(PowerAction::Suspend, self.actions.clone());
        } else if id == ITEM_HIBERNATE && caps.hibernate {
            trigger_power_action(PowerAction::Hibernate, self.actions.clone());
        }
        Ok(())
    }

    #[zbus(name = "EventGroup")]
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, data, timestamp) in events {
            let _ = self.event(id, event_id, data, timestamp);
        }
        Vec::new()
    }

    #[zbus(name = "AboutToShow")]
    fn about_to_show(&self, _id: i32) -> bool {
        refresh_power_caps(&self.shared);
        true
    }

    #[zbus(name = "AboutToShowGroup")]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        refresh_power_caps(&self.shared);
        (ids, Vec::new())
    }
}

fn refresh_power_caps(shared: &Arc<TrayShared>) {
    let caps = power::query_caps();
    shared.set_power_caps(caps);
}

fn trigger_power_action(action: PowerAction, actions: async_channel::Sender<TrayAction>) {
    if !power::try_begin_action() {
        return;
    }
    let actions_err = actions.clone();
    let spawn = std::thread::Builder::new()
        .name("lcc-logind-action".into())
        .spawn(move || {
            let res = power::invoke(action);
            power::finish_action();
            if let Err(e) = res {
                eprintln!("lcc: tray power action failed: {e}");
                let _ = actions.try_send(TrayAction::PowerError);
            }
        });
    if spawn.is_err() {
        power::finish_action();
        eprintln!("lcc: could not start logind action thread");
        let _ = actions_err.try_send(TrayAction::PowerError);
    }
}

fn service_name() -> String {
    format!("org.kde.StatusNotifierItem-{}-1", std::process::id())
}

fn status_property_changed(conn: &Connection, visible: bool) -> zbus::Result<()> {
    let mut changed: HashMap<String, OwnedValue> = HashMap::new();
    changed.insert(
        "Status".into(),
        s_value(if visible { "Active" } else { "Passive" }),
    );
    let body = ("org.kde.StatusNotifierItem", changed, Vec::<String>::new());
    conn.emit_signal(
        None::<&str>,
        ITEM_PATH,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &body,
    )
}

fn layout_updated(conn: &Connection, revision: u32) -> zbus::Result<()> {
    conn.emit_signal(
        None::<&str>,
        MENU_PATH,
        "com.canonical.dbusmenu",
        "LayoutUpdated",
        &(revision, 0i32),
    )
}

/// GNOME's AppIndicator extension requests only `type`/`children-display`
/// via GetLayout and relies on ItemsPropertiesUpdated to refresh dynamic
/// labels/toggle state of existing menu items.
fn items_properties_updated_with_caps(
    conn: &Connection,
    labels: &TrayLabels,
    caps: PowerCaps,
) -> zbus::Result<()> {
    let names: Vec<String> = ["label", "enabled", "toggle-type", "toggle-state"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut updated: Vec<(i32, HashMap<String, OwnedValue>)> = Vec::new();
    for id in MENU_ITEMS {
        let props = menu_item_props_with_caps(labels, id, &names, caps);
        if !props.is_empty() {
            updated.push((id, props));
        }
    }
    let removed: Vec<(i32, Vec<String>)> = Vec::new();
    conn.emit_signal(
        None::<&str>,
        MENU_PATH,
        "com.canonical.dbusmenu",
        "ItemsPropertiesUpdated",
        &(updated, removed),
    )
}

#[cfg(test)]
fn items_properties_updated(conn: &Connection, labels: &TrayLabels) -> zbus::Result<()> {
    items_properties_updated_with_caps(conn, labels, PowerCaps::default())
}

const WATCHER_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

fn watcher_owner(conn: &Connection) -> bool {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(WATCHER_BUS,),
    )
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

fn wait_for_watcher(
    conn: &Connection,
    cmd_rx: &mpsc::Receiver<TrayCommand>,
    shared: &Arc<TrayShared>,
) -> zbus::Result<bool> {
    if watcher_owner(conn) {
        return Ok(true);
    }
    let deadline = std::time::Instant::now() + WATCHER_WAIT;
    loop {
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(150)) {
            Ok(TrayCommand::SetLabels(labels)) => {
                shared.set_labels(*labels);
            }
            Ok(TrayCommand::SetVisible(visible)) => {
                shared.visible.store(visible, Ordering::Relaxed);
            }
            Ok(TrayCommand::RefreshPowerCaps) => {}
            Ok(TrayCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(zbus::Error::Failure(
                    "tray stopped before availability".into(),
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if watcher_owner(conn) {
            return Ok(true);
        }
    }
}

fn run_tray(
    shared: Arc<TrayShared>,
    cmd_rx: mpsc::Receiver<TrayCommand>,
    actions: async_channel::Sender<TrayAction>,
) -> zbus::Result<()> {
    let ready_actions = actions.clone();
    // Without a session bus or StatusNotifierWatcher (e.g. a desktop without
    // an AppIndicator host), the tray simply stays unavailable. The window is
    // never hidden or closed into a non-existent tray.
    let conn = zbus::blocking::connection::Builder::session()?
        .name(service_name())?
        .serve_at(
            ITEM_PATH,
            StatusNotifierItem {
                shared: Arc::clone(&shared),
                actions: actions.clone(),
            },
        )?
        .serve_at(
            MENU_PATH,
            MenuBar {
                shared: Arc::clone(&shared),
                actions,
            },
        )?
        .build()?;

    // Wait for the first real labels from the application before registering
    // with the watcher. This removes the startup race where GNOME could cache
    // the temporary "loading/Unknown" labels and never refresh them.
    loop {
        match cmd_rx.recv() {
            Ok(TrayCommand::SetLabels(labels)) => {
                shared.set_labels(*labels);
                break;
            }
            Ok(TrayCommand::SetVisible(visible)) => {
                shared.visible.store(visible, Ordering::Relaxed);
            }
            Ok(TrayCommand::RefreshPowerCaps) => {}
            Ok(TrayCommand::Stop) => return Ok(()),
            Err(_) => return Ok(()),
        }
    }

    // GNOME's AppIndicator extension can own the StatusNotifierWatcher a
    // little after login. Wait for it (event/poll only while absent, bounded),
    // processing label/stop commands meanwhile; never delay when it already
    // exists. If it does not appear, report unavailable so autostart can open
    // the safe visible-window fallback.
    let has_watcher = wait_for_watcher(&conn, &cmd_rx, &shared)?;
    if !has_watcher {
        return Err(zbus::Error::Failure(
            "org.kde.StatusNotifierWatcher is not available".into(),
        ));
    }
    let name = service_name();
    conn.call_method(
        Some(WATCHER_BUS),
        WATCHER_PATH,
        Some(WATCHER_IFACE),
        "RegisterStatusNotifierItem",
        &(name.as_str(),),
    )?;
    shared.available.store(true, Ordering::Relaxed);
    refresh_power_caps(&shared);
    let _ = ready_actions.try_send(TrayAction::TrayReady);

    while let Ok(command) = cmd_rx.recv() {
        match command {
            TrayCommand::SetLabels(labels) => {
                if shared.set_labels(*labels) {
                    let revision = shared.revision.load(Ordering::Relaxed);
                    if let Err(e) = layout_updated(&conn, revision) {
                        eprintln!("lcc: tray LayoutUpdated signal failed: {e}");
                    }
                    if let Err(e) = items_properties_updated_with_caps(&conn, &shared.labels(), shared.power_caps()) {
                        eprintln!("lcc: tray ItemsPropertiesUpdated signal failed: {e}");
                    }
                }
            }
            TrayCommand::SetVisible(visible) => {
                let changed = shared.visible.swap(visible, Ordering::Relaxed) != visible;
                if changed {
                    let _ = status_property_changed(&conn, visible);
                }
            }
            TrayCommand::RefreshPowerCaps => {
                let before = shared.revision.load(Ordering::Relaxed);
                refresh_power_caps(&shared);
                if shared.revision.load(Ordering::Relaxed) != before {
                    let revision = shared.revision.load(Ordering::Relaxed);
                    let _ = layout_updated(&conn, revision);
                    let _ = items_properties_updated_with_caps(&conn, &shared.labels(), shared.power_caps());
                }
            }
            TrayCommand::Stop => {
                shared.available.store(false, Ordering::Relaxed);
                break;
            }
        }
    }
    Ok(())
}

/// Returns true when the session offers a StatusNotifierWatcher host.
pub fn watcher_available() -> bool {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return false;
    }
    let Ok(conn) = Connection::session() else {
        return false;
    };
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(WATCHER_BUS,),
    )
    .ok()
    .and_then(|reply| reply.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

/// Ensure the symbolic tray icon name can be resolved through the installed
/// icon theme or the current source checkout (used by packaging tests).
pub fn icon_name_installed_in(root: &Path) -> bool {
    root.join(format!(
        "usr/share/icons/hicolor/scalable/status/{TRAY_ICON_NAME}.svg"
    ))
    .is_file()
        || root.join(format!("assets/{TRAY_ICON_NAME}.svg")).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(
        lang: Language,
        fan_known: bool,
        battery_known: bool,
        boost_known: bool,
        boost_active: bool,
        boost_enabled: bool,
    ) -> TrayLabels {
        TrayLabels::from_state(
            lang,
            FanMode::Automatic,
            fan_known,
            BatteryProfile::HighCapacity,
            battery_known,
            boost_known,
            boost_active,
            boost_enabled,
        )
    }

    #[test]
    fn fan_boost_menu_item_props_use_native_checkmark_and_confirmed_state() {
        let known_off = labels(Language::En, true, true, true, false, true);
        let props = menu_item_props(&known_off, ITEM_FAN_BOOST, &[]);
        assert_eq!(props.get("type").unwrap(), &s_value("standard"));
        assert_eq!(props.get("label").unwrap(), &s_value("Fan Boost"));
        assert_eq!(props.get("toggle-type").unwrap(), &s_value("checkmark"));
        assert_eq!(props.get("toggle-state").unwrap(), &OwnedValue::from(0i32));
        assert_eq!(props.get("enabled").unwrap(), &OwnedValue::from(true));

        let known_on = labels(Language::De, true, true, true, true, true);
        let props = menu_item_props(&known_on, ITEM_FAN_BOOST, &[]);
        assert_eq!(props.get("toggle-state").unwrap(), &OwnedValue::from(1i32));
        assert_eq!(props.get("enabled").unwrap(), &OwnedValue::from(true));

        let unknown = labels(Language::En, false, false, false, true, true);
        let props = menu_item_props(&unknown, ITEM_FAN_BOOST, &[]);
        assert_eq!(props.get("toggle-state").unwrap(), &OwnedValue::from(0i32));
        assert_eq!(props.get("enabled").unwrap(), &OwnedValue::from(false));
    }

    #[test]
    fn power_items_are_visible_and_enabled_only_when_logind_capability_allows() {
        let labels = labels(Language::En, true, true, true, false, true);
        let enabled = PowerCaps { suspend: true, hibernate: true };
        let s = menu_item_props_with_caps(&labels, ITEM_SUSPEND, &[], enabled);
        let h = menu_item_props_with_caps(&labels, ITEM_HIBERNATE, &[], enabled);
        assert_eq!(s.get("label").unwrap(), &s_value("Suspend"));
        assert_eq!(s.get("enabled").unwrap(), &OwnedValue::from(true));
        assert_eq!(s.get("visible").unwrap(), &OwnedValue::from(true));
        assert_eq!(h.get("label").unwrap(), &s_value("Hibernate"));
        assert_eq!(h.get("enabled").unwrap(), &OwnedValue::from(true));
        let disabled = PowerCaps { suspend: false, hibernate: false };
        let s2 = menu_item_props_with_caps(&labels, ITEM_SUSPEND, &[], disabled);
        let h2 = menu_item_props_with_caps(&labels, ITEM_HIBERNATE, &[], disabled);
        assert_eq!(s2.get("visible").unwrap(), &OwnedValue::from(true));
        assert_eq!(s2.get("enabled").unwrap(), &OwnedValue::from(false));
        assert_eq!(h2.get("visible").unwrap(), &OwnedValue::from(true));
        assert_eq!(h2.get("enabled").unwrap(), &OwnedValue::from(false));
    }

    #[test]
    fn menu_separators_have_separator_type_and_requested_properties_only() {
        let props = separator_props(&["type".to_string(), "visible".to_string()]);
        assert_eq!(props.get("type").unwrap(), &s_value("separator"));
        assert!(!props.contains_key("label"));
        assert_eq!(props.get("visible").unwrap(), &OwnedValue::from(true));
    }

    #[test]
    fn layout_and_items_signals_serialize_on_session_bus_when_available() {
        let Ok(conn) = zbus::blocking::Connection::session() else {
            return;
        };
        let labels = labels(Language::En, true, true, true, false, true);
        // Verifies the exact zbus signature for GNOME's ItemsPropertiesUpdated
        // consumer: a(ia{sv}) updated, a(ias) removed.
        items_properties_updated(&conn, &labels).expect("ItemsPropertiesUpdated serializes");
        layout_updated(&conn, 2).expect("LayoutUpdated serializes");
    }
}
