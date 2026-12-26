// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Read-only observation of the Ubuntu power-profiles-daemon (PPD) state.
//!
//! PPD/GNOME remains authoritative. LCC switches the mode only through the
//! privileged fan service (official `powerprofilesctl` interface) after a
//! confirmed fan activation; this module only observes the actual active
//! profile over D-Bus for display and parses service results. It never writes
//! sysfs, EPP, governors or battery charging profiles.
use crate::model::UbuntuPowerMode;
use serde_json::Value;
use std::sync::{Mutex, OnceLock};
use zbus::blocking::{Connection, Proxy};

pub const PPD_SERVICE: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub const PPD_INTERFACE: &str = "org.freedesktop.UPower.PowerProfiles";
pub const HADESS_SERVICE: &str = "net.hadess.PowerProfiles";
pub const HADESS_PATH: &str = "/net/hadess/PowerProfiles";
pub const HADESS_INTERFACE: &str = "net.hadess.PowerProfiles";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerProfileQueryError {
    BusUnavailable,
    ServiceUnavailable,
    InvalidResponse,
}
impl PowerProfileQueryError {
    pub fn key(self) -> &'static str {
        match self {
            Self::BusUnavailable => "power_profiles_bus_unavailable",
            Self::ServiceUnavailable => "power_profiles_unavailable",
            Self::InvalidResponse => "power_profiles_invalid_response",
        }
    }
}

/// Result returned by the root fan service after attempting a PPD switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PowerProfileSwitchResult {
    pub ok: bool,
    pub requested: Option<UbuntuPowerMode>,
    pub active: Option<UbuntuPowerMode>,
    pub error: Option<String>,
    pub skipped: Option<String>,
    pub changed: bool,
}

impl PowerProfileSwitchResult {
    /// Parse the `power_profile` object of a helper/service response.
    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let ok = obj.get("ok")?.as_bool()?;
        let parse_mode = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .and_then(UbuntuPowerMode::from_key)
        };
        Some(Self {
            ok,
            requested: parse_mode("requested"),
            active: parse_mode("active"),
            error: obj
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string),
            skipped: obj
                .get("skipped")
                .and_then(Value::as_str)
                .map(str::to_string),
            changed: obj
                .get("changed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

pub fn parse_active_profile(raw: &str) -> Result<UbuntuPowerMode, PowerProfileQueryError> {
    UbuntuPowerMode::from_key(raw).ok_or(PowerProfileQueryError::InvalidResponse)
}

static PPD_CONNECTION: OnceLock<Mutex<Option<(String, Connection)>>> = OnceLock::new();

fn with_connection<T>(
    f: impl Fn(&Connection) -> Result<T, PowerProfileQueryError>,
) -> Result<T, PowerProfileQueryError> {
    let cell = PPD_CONNECTION.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let current_bus = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap_or_default();
    let cached_result = if let Some((saved_bus, conn)) = guard.as_ref()
        && *saved_bus == current_bus
    {
        Some(f(conn))
    } else {
        None
    };
    match cached_result {
        Some(Ok(r)) => return Ok(r),
        Some(Err(_)) => *guard = None,
        None => {}
    }
    let conn = Connection::system().map_err(|_| PowerProfileQueryError::BusUnavailable)?;
    let result = f(&conn);
    if result.is_ok() {
        *guard = Some((current_bus, conn));
    }
    result
}

/// Query the actual active PPD profile (read-only). Tries the current UPower
/// object path first and the legacy hadess path second.
pub fn query_active_profile() -> Result<UbuntuPowerMode, PowerProfileQueryError> {
    with_connection(|conn| {
        let mut last = PowerProfileQueryError::ServiceUnavailable;
        for (dest, path, iface) in [
            (PPD_SERVICE, PPD_PATH, PPD_INTERFACE),
            (HADESS_SERVICE, HADESS_PATH, HADESS_INTERFACE),
        ] {
            let proxy = match Proxy::new(conn, dest, path, iface) {
                Ok(p) => p,
                Err(_) => continue,
            };
            match proxy.get_property::<String>("ActiveProfile") {
                Ok(raw) => match parse_active_profile(&raw) {
                    Ok(mode) => return Ok(mode),
                    Err(e) => last = e,
                },
                Err(_) => continue,
            }
        }
        Err(last)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_switch_result_and_actual_state() {
        let ok = PowerProfileSwitchResult::from_json(&json!({
            "ok": true, "requested": "performance", "active": "performance", "changed": true
        }))
        .unwrap();
        assert!(ok.ok);
        assert_eq!(ok.requested, Some(UbuntuPowerMode::Performance));
        assert_eq!(ok.active, Some(UbuntuPowerMode::Performance));
        assert!(ok.changed);

        let failed = PowerProfileSwitchResult::from_json(&json!({
            "ok": false, "requested": "power-saver", "active": "balanced",
            "error": "power_profiles_command_failed"
        }))
        .unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.requested, Some(UbuntuPowerMode::PowerSaver));
        assert_eq!(failed.active, Some(UbuntuPowerMode::Balanced));
        assert_eq!(failed.error.as_deref(), Some("power_profiles_command_failed"));
        assert_eq!(PowerProfileSwitchResult::from_json(&json!({"ok": true})).unwrap().active, None);
        assert!(PowerProfileSwitchResult::from_json(&json!({})).is_none());
        assert_eq!(
            parse_active_profile("power-saver"),
            Ok(UbuntuPowerMode::PowerSaver)
        );
        assert_eq!(
            parse_active_profile("bogus"),
            Err(PowerProfileQueryError::InvalidResponse)
        );
    }
}
