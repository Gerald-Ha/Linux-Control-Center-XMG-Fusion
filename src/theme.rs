// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Central V2 Fusion design tokens (dark technical palette).
use gpui::{Rgba, rgb};

pub const BG: u32 = 0x0e1014;
pub const SIDEBAR: u32 = 0x111319;
pub const PANEL: u32 = 0x15181f;
pub const PANEL_ALT: u32 = 0x191d24;
pub const INPUT_BG: u32 = 0x101319;
pub const BORDER: u32 = 0x292d37;
pub const BORDER_STRONG: u32 = 0x3a4050;
pub const TEXT: u32 = 0xeef1f6;
pub const MUTED: u32 = 0x929bab;
pub const FAINT: u32 = 0x6f7888;
pub const ACCENT: u32 = 0xb4aaff;
pub const ACCENT_SOFT: u32 = 0xd7d0ff;
pub const ACCENT_DIM: u32 = 0x27243b;
pub const ACCENT_BORDER: u32 = 0x3e385b;
pub const ACCENT_TEXT: u32 = 0x171426;
pub const SUCCESS: u32 = 0x69d6a5;
pub const SUCCESS_DIM: u32 = 0x1b2d27;
pub const WARNING: u32 = 0xe6c27a;
pub const WARNING_DIM: u32 = 0x2a261b;
pub const DANGER: u32 = 0xff7d87;
pub const DANGER_DIM: u32 = 0x301e24;
pub const INFO: u32 = 0x75c8ff;
pub const INFO_DIM: u32 = 0x1a2835;
pub const CYAN: u32 = 0x55dfc1;
pub const BUTTON_BG: u32 = 0x222730;
pub const TRACK: u32 = 0x303640;

pub fn bg() -> Rgba {
    rgb(BG)
}
pub fn sidebar() -> Rgba {
    rgb(SIDEBAR)
}
pub fn panel() -> Rgba {
    rgb(PANEL)
}
pub fn panel_alt() -> Rgba {
    rgb(PANEL_ALT)
}
pub fn input_bg() -> Rgba {
    rgb(INPUT_BG)
}
pub fn border() -> Rgba {
    rgb(BORDER)
}
pub fn border_strong() -> Rgba {
    rgb(BORDER_STRONG)
}
pub fn text() -> Rgba {
    rgb(TEXT)
}
pub fn muted() -> Rgba {
    rgb(MUTED)
}
pub fn faint() -> Rgba {
    rgb(FAINT)
}
pub fn accent() -> Rgba {
    rgb(ACCENT)
}
pub fn accent_soft() -> Rgba {
    rgb(ACCENT_SOFT)
}
pub fn accent_dim() -> Rgba {
    rgb(ACCENT_DIM)
}
pub fn accent_border() -> Rgba {
    rgb(ACCENT_BORDER)
}
pub fn accent_text() -> Rgba {
    rgb(ACCENT_TEXT)
}
pub fn success() -> Rgba {
    rgb(SUCCESS)
}
pub fn success_dim() -> Rgba {
    rgb(SUCCESS_DIM)
}
pub fn warning() -> Rgba {
    rgb(WARNING)
}
pub fn warning_dim() -> Rgba {
    rgb(WARNING_DIM)
}
pub fn danger() -> Rgba {
    rgb(DANGER)
}
pub fn danger_dim() -> Rgba {
    rgb(DANGER_DIM)
}
pub fn info() -> Rgba {
    rgb(INFO)
}
pub fn info_dim() -> Rgba {
    rgb(INFO_DIM)
}
pub fn cyan() -> Rgba {
    rgb(CYAN)
}
pub fn button_bg() -> Rgba {
    rgb(BUTTON_BG)
}
pub fn track() -> Rgba {
    rgb(TRACK)
}
