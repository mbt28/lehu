// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The screens: the head unit's own Slint UI, ported from FastCarPlay as it
//! is -- the knob-first lists with Back on top, the rows picked in place, the
//! on-screen keyboard, the camera column, the volume bar -- and the
//! controller that drives them.
//!
//! [`Osd`] renders the screens in software into one RGB565 frame and hands
//! the rows that changed to a [`Surface`] (the DRM overlay plane); touch and
//! keys reach it from any thread through [`Input`]; everything it needs from
//! the rest of the program goes through [`Host`]. The platform under it (the
//! plane, evdev) is the program's.

slint::include_modules!();

pub mod host;
mod input;
pub mod keys;
pub mod osd;
mod platform;
#[cfg(test)]
pub(crate) mod test_host;
pub mod text;

pub use host::{
    ART_SIZE, ART_SIZE_WIDE, Art, AudioOutput, BtDevice, CameraLevel, CameraRequest, Destination,
    Host, KnownDevice, MapRegion, MapSlot, MapVoice, Media, MediaKey, NavArrow, NavCard, Nearby,
    Power, Prompt, PromptKind, RegionState, RoutePreview, RouteStage, SystemNames, Update,
    UpdateOutcome, UpdateStage,
};
pub use input::Input;
pub use keys::OsdKey;
pub use osd::{Osd, Rect, Surface};

/// A wide panel: 2.4 times as wide as it is tall or more, and tall enough
/// for the screens laid out for one (1600 x 600, 1920 x 720). The screens
/// then use the width -- Home's tiles in four columns, Settings' sections
/// beside the one shown, the keyboard beside what it finds -- and keep a
/// side panel `SIDE_PANEL` wide at the right for the navigation card and
/// the map's bar. Every other panel has the screens as they always were.
pub fn wide(width: u32, height: u32) -> bool {
    height >= WIDE_MIN_HEIGHT && u64::from(width) * 5 >= u64::from(height) * 12
}

/// The least a wide panel is tall: its side panel's rows need this much.
const WIDE_MIN_HEIGHT: u32 = 600;

/// A wide panel's side panel, pixels across (the screens' `Screen.side`).
pub const SIDE_PANEL: u32 = 440;

/// The part of a `width` x `height` panel the map shows in, from its top
/// left: beside the side panel on a wide one, else all of it (the map's
/// bar then lies over its foot).
pub fn map_area(width: u32, height: u32) -> (u32, u32) {
    if wide(width, height) {
        (width - SIDE_PANEL, height)
    } else {
        (width, height)
    }
}

/// The album art's longest side on a `width` x `height` panel's Media
/// page, in pixels: what it is decoded to.
pub fn art_size(width: u32, height: u32) -> u32 {
    if wide(width, height) {
        ART_SIZE_WIDE
    } else {
        ART_SIZE
    }
}

/// The pixel the screens are rendered in, as the plane takes it.
pub use slint::platform::software_renderer::Rgb565Pixel;

/// How long until Slint's next timer or animation step wants a tick;
/// `None` when nothing is pending. The main loop's poll timeout.
pub fn next_timer_due() -> Option<std::time::Duration> {
    slint::platform::duration_until_next_timer_update()
}
