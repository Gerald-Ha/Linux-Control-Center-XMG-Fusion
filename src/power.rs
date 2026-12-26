// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Standard systemd-logind D-Bus power actions for the tray.
//!
//! No sudo, no direct kernel power-state writes, no polkit bypass. `challenge`
//! is treated as available so logind can trigger the normal interactive polkit
//! authentication flow.
use std::sync::atomic::{AtomicBool, Ordering};
use zbus::blocking::Connection;

pub const LOGIND_DEST: &str = "org.freedesktop.login1";
pub const LOGIND_PATH: &str = "/org/freedesktop/login1";
pub const LOGIND_IFACE: &str = "org.freedesktop.login1.Manager";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerCaps {
    pub suspend: bool,
    pub hibernate: bool,
}

/// Detailed logind capability values. `None` means the capability query
/// itself failed; `Some(Unknown)` means the reply was not a known logind
/// capability value. Both are displayed as Unknown, never as available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerCapability {
    Yes,
    Challenge,
    No,
    Na,
    Unknown,
}

impl PowerCapability {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "yes" => Self::Yes,
            "challenge" => Self::Challenge,
            "no" => Self::No,
            "na" => Self::Na,
            _ => Self::Unknown,
        }
    }
    pub fn is_available(self) -> bool {
        matches!(self, Self::Yes | Self::Challenge)
    }
    pub fn authorization_required(self) -> bool {
        matches!(self, Self::Challenge)
    }
    pub fn is_negative(self) -> bool {
        matches!(self, Self::No | Self::Na)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PowerCapabilities {
    pub suspend: Option<PowerCapability>,
    pub hibernate: Option<PowerCapability>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Suspend,
    Hibernate,
}

impl PowerAction {
    pub fn method(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Hibernate => "Hibernate",
        }
    }
}

static ACTION_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// `yes` is directly allowed; `challenge` remains available through logind's
/// regular interactive polkit flow; `no`, `na` and unknown values fail closed.
pub fn capability_enabled(value: &str) -> bool {
    matches!(value.trim(), "yes" | "challenge")
}

pub fn parse_caps(can_suspend: &str, can_hibernate: &str) -> PowerCaps {
    PowerCaps {
        suspend: capability_enabled(can_suspend),
        hibernate: capability_enabled(can_hibernate),
    }
}

pub fn parse_capabilities(
    can_suspend: Option<&str>,
    can_hibernate: Option<&str>,
) -> PowerCapabilities {
    PowerCapabilities {
        suspend: can_suspend.map(PowerCapability::parse),
        hibernate: can_hibernate.map(PowerCapability::parse),
    }
}

pub fn try_begin_action() -> bool {
    !ACTION_IN_FLIGHT.swap(true, Ordering::SeqCst)
}

pub fn finish_action() {
    ACTION_IN_FLIGHT.store(false, Ordering::SeqCst);
}

pub fn action_in_flight() -> bool {
    ACTION_IN_FLIGHT.load(Ordering::SeqCst)
}

fn query_string(conn: &Connection, method: &str) -> Option<String> {
    let reply = conn
        .call_method(
            Some(LOGIND_DEST),
            LOGIND_PATH,
            Some(LOGIND_IFACE),
            method,
            &(),
        )
        .ok()?;
    reply.body().deserialize::<String>().ok()
}

/// Detailed read-only capability query against systemd-logind. A failed
/// method call is reported as `None` (unknown), never as an affirmative reply.
pub fn query_capabilities() -> PowerCapabilities {
    let Ok(conn) = Connection::system() else {
        return PowerCapabilities::default();
    };
    let s = query_string(&conn, "CanSuspend");
    let h = query_string(&conn, "CanHibernate");
    parse_capabilities(s.as_deref(), h.as_deref())
}

/// Read-only capability query against systemd-logind. Any D-Bus error or
/// malformed reply fails closed (both actions disabled).
pub fn query_caps() -> PowerCaps {
    let detailed = query_capabilities();
    PowerCaps {
        suspend: detailed
            .suspend
            .is_some_and(PowerCapability::is_available),
        hibernate: detailed
            .hibernate
            .is_some_and(PowerCapability::is_available),
    }
}

/// Invoke logind with interactive=true so `challenge` can use the normal
/// polkit authentication dialog. Never falls back to sudo/kernel writes.
pub fn invoke(action: PowerAction) -> Result<(), String> {
    let conn = Connection::system().map_err(|e| format!("logind bus unavailable: {e}"))?;
    conn.call_method(
        Some(LOGIND_DEST),
        LOGIND_PATH,
        Some(LOGIND_IFACE),
        action.method(),
        &(true,),
    )
    .map(|_| ())
    .map_err(|e| format!("{} failed: {e}", action.method()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_values_cover_yes_no_challenge_na_and_unknown() {
        assert!(capability_enabled("yes"));
        assert!(capability_enabled("challenge"));
        assert!(capability_enabled(" challenge "));
        assert!(!capability_enabled("no"));
        assert!(!capability_enabled("na"));
        assert!(!capability_enabled(""));
        assert!(!capability_enabled("yes-ish"));
        assert_eq!(parse_caps("yes", "challenge"), PowerCaps { suspend: true, hibernate: true });
        assert_eq!(parse_caps("no", "na"), PowerCaps { suspend: false, hibernate: false });
        assert_eq!(parse_caps("garbage", ""), PowerCaps { suspend: false, hibernate: false });
    }

    #[test]
    fn detailed_capabilities_distinguish_yes_challenge_no_na_and_unknown() {
        let d = parse_capabilities(Some("yes"), Some("challenge"));
        assert_eq!(d.suspend, Some(PowerCapability::Yes));
        assert_eq!(d.hibernate, Some(PowerCapability::Challenge));
        assert!(d.hibernate.unwrap().authorization_required());
        let d = parse_capabilities(Some("no"), Some("na"));
        assert!(d.suspend.unwrap().is_negative());
        assert!(d.hibernate.unwrap().is_negative());
        assert!(!d.suspend.unwrap().is_available());
        let d = parse_capabilities(None, Some("garbage"));
        assert_eq!(d.suspend, None);
        assert_eq!(d.hibernate, Some(PowerCapability::Unknown));
        assert!(!d.hibernate.unwrap().is_available());
    }

    #[test]
    fn duplicate_action_guard_rejects_second_request_and_recovers() {
        // Clear possible state left by another test in this process.
        finish_action();
        assert!(!action_in_flight());
        assert!(try_begin_action());
        assert!(action_in_flight());
        assert!(!try_begin_action());
        finish_action();
        assert!(!action_in_flight());
        assert!(try_begin_action());
        finish_action();
    }
}
