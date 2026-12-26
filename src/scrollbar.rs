// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Pure geometry for the shared visible vertical scrollbar component.
//!
//! No platform or GPUI dependency so the layout/position/drag arithmetic is
//! unit-testable without a window.

pub const SCROLLBAR_WIDTH: f32 = 8.0;
pub const SCROLLBAR_INSET: f32 = 2.0;
pub const MIN_THUMB_HEIGHT: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarGeometry {
    pub visible: bool,
    pub track_height: f32,
    pub thumb_height: f32,
    pub thumb_top: f32,
    pub max_scroll: f32,
    pub scroll_offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarDrag {
    pub grab_offset: f32,
    pub track_top: f32,
    pub track_height: f32,
    pub thumb_height: f32,
    pub max_scroll: f32,
}

/// Compute the visible thumb geometry. `offset_y` is the GPUI ScrollHandle
/// offset (0 at top, negative when scrolled down).
pub fn geometry(viewport_height: f32, max_offset_y: f32, offset_y: f32) -> ScrollbarGeometry {
    let track_height = (viewport_height - 2.0 * SCROLLBAR_INSET).max(0.0);
    let max_scroll = max_offset_y.max(0.0);
    if track_height < 1.0 || max_scroll < 0.5 {
        return ScrollbarGeometry {
            visible: false,
            track_height,
            thumb_height: 0.0,
            thumb_top: 0.0,
            max_scroll,
            scroll_offset: 0.0,
        };
    }
    let viewport = viewport_height.max(1.0);
    let content = viewport + max_scroll;
    let thumb_height = (track_height * (viewport / content))
        .clamp(MIN_THUMB_HEIGHT.min(track_height), track_height);
    let scroll_offset = (-offset_y).clamp(0.0, max_scroll);
    let travel = (track_height - thumb_height).max(0.0);
    let thumb_top = if max_scroll > 0.0 {
        (scroll_offset / max_scroll) * travel
    } else {
        0.0
    };
    ScrollbarGeometry {
        visible: true,
        track_height,
        thumb_height,
        thumb_top,
        max_scroll,
        scroll_offset,
    }
}

impl ScrollbarDrag {
    pub fn from_pointer(
        pointer_y: f32,
        viewport_height: f32,
        viewport_origin_y: f32,
        max_offset_y: f32,
        offset_y: f32,
    ) -> Option<Self> {
        let g = geometry(viewport_height, max_offset_y, offset_y);
        if !g.visible {
            return None;
        }
        let track_top = viewport_origin_y + SCROLLBAR_INSET;
        let thumb_top = track_top + g.thumb_top;
        let grab_offset = if pointer_y >= thumb_top && pointer_y <= thumb_top + g.thumb_height {
            pointer_y - thumb_top
        } else {
            g.thumb_height / 2.0
        };
        Some(Self {
            grab_offset,
            track_top,
            track_height: g.track_height,
            thumb_height: g.thumb_height,
            max_scroll: g.max_scroll,
        })
    }

    /// Returns the GPUI scroll offset (negative or zero) for a pointer position.
    pub fn offset_for_pointer(&self, pointer_y: f32) -> f32 {
        let travel = (self.track_height - self.thumb_height).max(0.0);
        if travel <= 0.0 || self.max_scroll <= 0.0 {
            return 0.0;
        }
        let thumb_top = (pointer_y - self.track_top - self.grab_offset).clamp(0.0, travel);
        -(thumb_top / travel) * self.max_scroll
    }
}
