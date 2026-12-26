// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! XDG autostart integration for the "Start at login" setting.
//! Writes only the per-user desktop entry; never performs privileged actions.

use crate::config::autostart_path;
use std::fs;

pub fn desktop_entry() -> String {
    "[Desktop Entry]\n\
Type=Application\n\
Name=Linux Control Center for XMG\n\
Name[de]=Linux Control Center für XMG\n\
Comment=Start Linux Control Center for XMG at login\n\
Comment[de]=Linux Control Center für XMG beim Anmelden starten\n\
Exec=lcc --autostart\n\
Icon=linux-control-center-xmg\n\
Terminal=false\n\
X-GNOME-Autostart-enabled=true\n\
X-GNOME-UsesNotifications=false\n"
        .to_string()
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let path = autostart_path();
    if enabled {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("autostart dir: {e}"))?;
        }
        let tmp = path.with_extension("desktop.tmp");
        fs::write(&tmp, desktop_entry()).map_err(|e| format!("write autostart entry: {e}"))?;
        fs::rename(&tmp, &path).map_err(|e| format!("install autostart entry: {e}"))?;
        return Ok(());
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove autostart entry: {e}")),
    }
}

pub fn is_enabled() -> bool {
    autostart_path().is_file()
}
