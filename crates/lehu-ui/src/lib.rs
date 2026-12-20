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

/// The factors the screens are drawn at (Settings > Video > Screen size):
/// their text is embedded at each (`build.rs`), so no other is used.
pub const SCALES: [f32; 3] = [1.0, 1.25, 1.5];

/// The factor a `width` x `height` panel's screens are drawn at, for the
/// size chosen: Auto takes the largest of `SCALES` the panel fits -- the
/// screens laid out for 800 x 480 (1600 x 600 on a wide panel), give or
/// take a twentieth -- and a size chosen larger than that is taken down
/// to it. 1024 x 600 and 1024 x 768 come out at 1.25, 1280 x 720 at 1.5,
/// 1920 x 720 at 1.25 (wide).
pub fn scale(width: u32, height: u32, size: lehu_core::settings::UiSize) -> f32 {
    let (w, h) = if wide_shape(width, height) {
        (1520.0, 570.0)
    } else {
        (760.0, 456.0)
    };
    let fits = |s: f32| width as f32 >= w * s && height as f32 >= h * s;
    let most = SCALES
        .iter()
        .rev()
        .copied()
        .find(|&s| fits(s))
        .unwrap_or(1.0);
    size.factor().map_or(most, |s| s.min(most))
}

/// 2.4 times as wide as tall or more: the shape of a wide panel.
fn wide_shape(width: u32, height: u32) -> bool {
    u64::from(width) * 5 >= u64::from(height) * 12
}

/// The screens' size on a `width` x `height` panel drawn at `scale`.
fn logical(width: u32, height: u32, scale: f32) -> (f32, f32) {
    (width as f32 / scale, height as f32 / scale)
}

/// A wide panel: 2.4 times as wide as it is tall or more, and tall enough
/// at `scale` for the screens laid out for one (1600 x 600, 1920 x 720 at
/// 1.25). The screens then use the width -- Home's tiles in four columns,
/// Settings' sections beside the one shown, the keyboard beside what it
/// finds -- and keep a side panel `SIDE_PANEL` wide at the right for the
/// navigation card and the map's bar. Every other panel has the screens
/// as they always were.
pub fn wide(width: u32, height: u32, scale: f32) -> bool {
    let (_, h) = logical(width, height, scale);
    h >= WIDE_MIN_HEIGHT && wide_shape(width, height)
}

/// The least a wide panel's screens are tall: its side panel's rows need
/// this much.
const WIDE_MIN_HEIGHT: f32 = 570.0;

/// A wide panel's side panel, across, at 1:1 (the screens' `Screen.side`).
pub const SIDE_PANEL: u32 = 440;

/// `px` of the screens at `scale`, in the panel's pixels.
pub fn scaled(px: u32, scale: f32) -> u32 {
    (px as f32 * scale).round() as u32
}

/// The part of a `width` x `height` panel the map shows in, from its top
/// left: beside the side panel on a wide one, else all of it (the map's
/// bar then lies over its foot).
pub fn map_area(width: u32, height: u32, scale: f32) -> (u32, u32) {
    if wide(width, height, scale) {
        (width - scaled(SIDE_PANEL, scale), height)
    } else {
        (width, height)
    }
}

/// The album art's longest side on a `width` x `height` panel's Media
/// page, in the panel's pixels: what it is decoded to.
pub fn art_size(width: u32, height: u32, scale: f32) -> u32 {
    scaled(
        if wide(width, height, scale) {
            ART_SIZE_WIDE
        } else {
            ART_SIZE
        },
        scale,
    )
}

/// The pixel the screens are rendered in, as the plane takes it.
pub use slint::platform::software_renderer::Rgb565Pixel;

/// How long until Slint's next timer or animation step wants a tick;
/// `None` when nothing is pending. The main loop's poll timeout.
pub fn next_timer_due() -> Option<std::time::Duration> {
    slint::platform::duration_until_next_timer_update()
}
