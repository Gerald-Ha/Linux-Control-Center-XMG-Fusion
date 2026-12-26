// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Verified UI logical key -> physical RGB hardware ID mapping.
//!
//! Source of truth: qualified `rgb_native_protocol.py` physical logical IDs
//! 0..125 (116 active physical keys, 10 unmapped "keine Funktion" positions,
//! padding 126/127). The 102 German ISO UI keys map explicitly to the 102
//! active keys. No positional guessing: mappings are declared and tested.
use crate::model::{Direction, RgbEffect, RgbProfile};
use serde_json::{Value, json};

/// UI logical key id -> physical logical hardware ID (0..=125).
pub const UI_TO_HARDWARE: &[(&str, u8)] = &[
    ("Escape", 0),
    ("F1", 1),
    ("F2", 2),
    ("F3", 3),
    ("F4", 4),
    ("F5", 5),
    ("F6", 6),
    ("F7", 7),
    ("F8", 8),
    ("F9", 9),
    ("F10", 10),
    ("F11", 11),
    ("F12", 12),
    ("PrintScreen", 13),
    ("Insert", 14),
    ("Delete", 15),
    ("Home", 16),
    ("End", 17),
    ("PageUp", 18),
    ("PageDown", 19),
    ("Backquote", 21),
    ("Digit1", 22),
    ("Digit2", 23),
    ("Digit3", 24),
    ("Digit4", 25),
    ("Digit5", 26),
    ("Digit6", 27),
    ("Digit7", 28),
    ("Digit8", 29),
    ("Digit9", 30),
    ("Digit0", 31),
    ("Minus", 32),
    ("Equal", 33),
    ("Backspace", 35),
    ("Tab", 42),
    ("KeyQ", 44),
    ("KeyW", 45),
    ("KeyE", 46),
    ("KeyR", 47),
    ("KeyT", 48),
    ("KeyY", 49),
    ("KeyU", 50),
    ("KeyI", 51),
    ("KeyO", 52),
    ("KeyP", 53),
    ("BracketLeft", 54),
    ("BracketRight", 55),
    ("Enter", 56),
    ("CapsLock", 63),
    ("KeyA", 65),
    ("KeyS", 66),
    ("KeyD", 67),
    ("KeyF", 68),
    ("KeyG", 69),
    ("KeyH", 70),
    ("KeyJ", 71),
    ("KeyK", 72),
    ("KeyL", 73),
    ("Semicolon", 74),
    ("Quote", 75),
    ("Backslash", 76),
    ("ShiftLeft", 85),
    ("IntlBackslash", 86),
    ("KeyZ", 87),
    ("KeyX", 88),
    ("KeyC", 89),
    ("KeyV", 90),
    ("KeyB", 91),
    ("KeyN", 92),
    ("KeyM", 93),
    ("Comma", 94),
    ("Period", 95),
    ("Slash", 96),
    ("ShiftRight", 98),
    ("ControlLeft", 105),
    ("Fn", 107),
    ("MetaLeft", 108),
    ("AltLeft", 109),
    ("Space", 112),
    ("AltRight", 115),
    ("ControlRight", 117),
    ("ArrowUp", 119),
    ("ArrowLeft", 118),
    ("ArrowDown", 123),
    ("ArrowRight", 120),
    ("NumLock", 36),
    ("NumpadDivide", 37),
    ("NumpadMultiply", 38),
    ("NumpadSubtract", 39),
    ("Numpad7", 57),
    ("Numpad8", 58),
    ("Numpad9", 59),
    ("NumpadAdd", 60),
    ("Numpad4", 78),
    ("Numpad5", 79),
    ("Numpad6", 80),
    ("Numpad1", 99),
    ("Numpad2", 100),
    ("Numpad3", 101),
    ("Numpad0", 121),
    ("NumpadDecimal", 122),
    ("NumpadEnter", 102),
];
/// Active physical keys (116) = 102 mapped UI keys + 14 "keine Funktion" active keys.
pub const ACTIVE_PHYSICAL_KEYS: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49,
    50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73,
    74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97,
    98, 99, 100, 101, 102, 105, 107, 108, 109, 112, 115, 117, 118, 119, 120, 121, 122, 123,
];
/// Active physical keys without a 102-key German ISO UI position ("keine Funktion").
pub const UNMAPPED_ACTIVE_PHYSICAL_KEYS: &[u8] =
    &[20, 34, 40, 41, 43, 61, 62, 64, 77, 81, 82, 83, 84, 97];
/// Physical logical IDs with no active key/function in the verified protocol table.
pub const INACTIVE_PHYSICAL_IDS: &[u8] = &[103, 104, 106, 110, 111, 113, 114, 116, 124, 125];
/// Logical IDs reserved for padding; never addressable.
pub const PADDING_PHYSICAL_IDS: &[u8] = &[126, 127];
/// UserMode buffer contains 126 slots (physical IDs 0..=125), 8 reports x 64 bytes.
pub const USERMODE_SLOT_COUNT: usize = 126;
/// UI brightness indices (20/40/60/80/100 %) -> canonical brightness bytes.
pub const BRIGHTNESS_CODES: [u8; 5] = [0, 8, 22, 36, 50];
/// UI speed indices (slowest..fastest) -> canonical speed codes (1 = fastest).
pub const SPEED_CODES: [u8; 5] = [10, 7, 5, 3, 1];

pub fn hardware_id_for_ui(ui_id: &str) -> Option<u8> {
    UI_TO_HARDWARE
        .iter()
        .find(|(id, _)| *id == ui_id)
        .map(|(_, hw)| *hw)
}
pub fn ui_id_for_hardware(hw_id: u8) -> Option<&'static str> {
    UI_TO_HARDWARE
        .iter()
        .find(|(_, hw)| *hw == hw_id)
        .map(|(id, _)| *id)
}
pub fn brightness_code(level: u8) -> u8 {
    BRIGHTNESS_CODES[level.min(4) as usize]
}
pub fn speed_code(level: u8) -> u8 {
    // UI speed levels are 1..=5 (20%..100%); level 1 is slowest code 10, level 5 fastest code 1.
    let idx = if level == 0 {
        2
    } else {
        level.saturating_sub(1).min(4)
    };
    SPEED_CODES[idx as usize]
}
pub fn direction_code(d: Direction) -> u8 {
    match d {
        Direction::Right => 1,
        Direction::Left => 2,
        Direction::Up => 3,
        Direction::Down => 4,
        Direction::X | Direction::Hand => 1,
    }
}
pub fn hand_mode(d: Direction) -> bool {
    matches!(d, Direction::Hand)
}

/// Canonical, protocol-parameter JSON for the qualified RGB backend. It does
/// NOT invent hardware packet bytes; it carries the verified mapping and
/// canonical parameters (brightness/speed codes, direction/mode, per-hardware-ID
/// colors, UserMode slots). The privileged helper translates via the qualified
/// canonical protocol implementation only.
pub fn rgb_request_params(profile: &RgbProfile) -> Value {
    let mut usermode_slots: Vec<Value> = vec![Value::Null; USERMODE_SLOT_COUNT];
    for (ui_id, hw) in UI_TO_HARDWARE {
        if let Some(color) = profile.colors.get(*ui_id) {
            let idx = *hw as usize;
            if idx < USERMODE_SLOT_COUNT {
                usermode_slots[idx] = json!({"hardware_id": hw, "ui_id": ui_id, "color": color});
            }
        }
    }
    let uses_hand = matches!(
        profile.effect,
        RgbEffect::Reactive | RgbEffect::Ripple | RgbEffect::Spark | RgbEffect::Aurora
    ) && hand_mode(profile.direction);
    // Breathing is a smooth brightness pulse on one saved color. Repeating that
    // color across all seven palette slots prevents the controller from cycling hues.
    let reactive_slots: Vec<String> = if profile.effect == RgbEffect::Breathing {
        vec![profile.global_color.clone(); 7]
    } else {
        profile.reactive_slots.to_vec()
    };
    json!({
        "profile": profile.name,
        "effect": profile.effect.name(),
        "power": profile.power,
        "brightness_level": profile.brightness_level.min(4),
        "brightness_code": brightness_code(profile.brightness_level),
        "speed_level": profile.speed_level.min(4),
        "speed_code": speed_code(profile.speed_level),
        "direction": profile.direction,
        "wave_direction_byte6": direction_code(profile.direction),
        "mode_byte": if uses_hand { 1 } else { 0 },
        "global_color": profile.global_color,
        "music_colors": profile.music_colors,
        "gaming_colors": profile.gaming_colors,
        "reactive_slots": reactive_slots,
        "usermode_slot_count": USERMODE_SLOT_COUNT,
        "usermode_slots": usermode_slots,
        "physical_mapping_version": "rgb_native_protocol_physical_key_ids_v1",
        "explicit_audio_capture_permission": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard_layout::KEYS;
    use std::collections::BTreeSet;
    #[test]
    fn mapping_is_complete_explicit_and_unique() {
        assert_eq!(UI_TO_HARDWARE.len(), 102);
        assert_eq!(KEYS.len(), 102);
        let mut hw = BTreeSet::new();
        for k in KEYS {
            let id = hardware_id_for_ui(k.id).unwrap_or_else(|| panic!("unmapped UI key {}", k.id));
            assert!(hw.insert(id), "duplicate hardware id {id} for {}", k.id);
            assert!(ACTIVE_PHYSICAL_KEYS.contains(&id));
            assert!(!UNMAPPED_ACTIVE_PHYSICAL_KEYS.contains(&id));
            assert!(!PADDING_PHYSICAL_IDS.contains(&id));
            assert_eq!(ui_id_for_hardware(id), Some(k.id));
        }
        for (ui, _) in UI_TO_HARDWARE {
            assert!(KEYS.iter().any(|k| k.id == *ui), "extra UI key {ui}");
        }
        assert_eq!(ACTIVE_PHYSICAL_KEYS.len(), 116);
        assert_eq!(UNMAPPED_ACTIVE_PHYSICAL_KEYS.len(), 14);
        assert_eq!(
            ACTIVE_PHYSICAL_KEYS.len(),
            UI_TO_HARDWARE.len() + UNMAPPED_ACTIVE_PHYSICAL_KEYS.len()
        );
        let mut active = BTreeSet::new();
        for id in ACTIVE_PHYSICAL_KEYS {
            assert!(*id < 126);
            assert!(active.insert(*id));
        }
        for i in 0..126u8 {
            assert!(
                active.contains(&i) || INACTIVE_PHYSICAL_IDS.contains(&i),
                "physical id {i} unclassified"
            );
        }
        assert_eq!(INACTIVE_PHYSICAL_IDS.len(), 10);
        for id in UNMAPPED_ACTIVE_PHYSICAL_KEYS {
            assert!(
                active.contains(id),
                "active physical set must include kein-Funktion id {id}"
            );
        }
        for i in UNMAPPED_ACTIVE_PHYSICAL_KEYS
            .iter()
            .chain(INACTIVE_PHYSICAL_IDS.iter())
        {
            assert!(!UI_TO_HARDWARE.iter().any(|(_, hw)| hw == i));
        }
        assert_eq!(BRIGHTNESS_CODES, [0, 8, 22, 36, 50]);
        assert_eq!(SPEED_CODES, [10, 7, 5, 3, 1]);
        assert_eq!(speed_code(1), 10);
        assert_eq!(speed_code(3), 5);
        assert_eq!(speed_code(5), 1);
        assert_eq!(brightness_code(0), 0);
        assert_eq!(brightness_code(4), 50);
    }
    #[test]
    fn effect_parameters_match_canonical_specs() {
        let mut p = RgbProfile::initial();
        p.effect = RgbEffect::Breathing;
        p.brightness_level = 2;
        p.speed_level = 4;
        let v = rgb_request_params(&p);
        assert_eq!(v["brightness_code"], 22);
        assert_eq!(v["speed_code"], 3);
        assert_eq!(v["reactive_slots"].as_array().unwrap().len(), 7);
        assert!(
            v["reactive_slots"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c == &serde_json::json!(p.global_color))
        );
        p.effect = RgbEffect::Wave;
        p.direction = Direction::Up;
        let v = rgb_request_params(&p);
        assert_eq!(v["wave_direction_byte6"], 3);
        p.effect = RgbEffect::Reactive;
        p.direction = Direction::Hand;
        let v = rgb_request_params(&p);
        assert_eq!(v["mode_byte"], 1);
        p.effect = RgbEffect::Gaming;
        let v = rgb_request_params(&p);
        assert_eq!(v["gaming_colors"].as_array().unwrap().len(), 4);
        assert_eq!(
            v["gaming_colors"],
            serde_json::json!(["#FF0000", "#FF0000", "#FF0000", "#FF0000"])
        );
        assert_eq!(v["explicit_audio_capture_permission"], false);
    }
    #[test]
    fn usermode_slots_use_hardware_ids() {
        let p = RgbProfile::initial();
        let v = rgb_request_params(&p);
        let slots = v["usermode_slots"].as_array().unwrap();
        assert_eq!(slots.len(), 126);
        let esc = &slots[0];
        assert_eq!(esc["ui_id"], "Escape");
        assert_eq!(esc["hardware_id"], 0);
        assert!(slots[20].is_null());
        assert!(slots[126 - 1].is_null() || slots[125].is_null());
    }
}
