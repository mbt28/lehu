// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! Rows picked in place (`Bridge.pick`), built for the knob: on Settings,
//! Night (day, night, auto), Power (reboot or power off, each asked first,
//! or cancel: a knob has no Back) and Volume, whose level the knob turns;
//! on Audio, the streams' levels, Audio buffer and Output; on Video, the
//! frame rate and the resolution; on Access point, Band, Width, Channel and Country; on the
//! Phones screen, a phone's row (`devices`). Turns and arrows move along
//! the options, stopping at the ends so a fast spin cannot land anywhere
//! unexpected; Enter takes the one shown, Back leaves. A level applies at
//! each step -- a fast turn of the knob moving a 0-100 % level
//! `FAST_PERCENT` a detent -- a list stepped through (Output, Channel,
//! Country) only when Enter takes it.

use lehu_core::settings::{BUFFER_MAX_MS, CursorSize, NightMode, Turning, UiSize};
use slint::SharedString;
use toml::Value;

use super::{
    ACCESS_POINT, AUDIO, Ask, BUFFER_SAVE_MS, BUFFER_STEP_MS, Bridge, DEVICES, FAST_DETENT_MS,
    FAST_PERCENT, Host, MAP_SETTINGS, SETTINGS, SYSTEM, State, VIDEO,
};
use crate::host::UpdateStage;
use crate::keys::OsdKey;

/// Which row is picking, as `Bridge.pick` numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    None,
    Night,
    Power,
    Volume,
    Buffer,
    /// A phone's row on the Devices screen; `device_id` says which.
    Device,
    /// A stream's level: music, navigation, alerts, calls.
    Level(usize),
    Output,
    Band,
    Width,
    Channel,
    Country,
    /// The phone's frame rate (Video).
    Fps,
    /// The phone's resolution (Video): Auto, 480p, 720p, 1080p.
    Resolution,
    /// The density the phone draws for (Video): Auto and `DPIS`.
    Dpi,
    /// The map's region (Settings > Map).
    Region,
    /// The spoken prompts' voice (Settings > Map).
    Voice,
    /// The arrow's size on the hardware cursor (Settings > Map).
    CursorSize,
    /// How the map is made while it turns (Settings > Map).
    Turning,
    /// How large the screens are drawn (Video).
    UiSize,
}

impl Pick {
    pub(super) fn from_row(row: i32) -> Self {
        match row {
            2 => Pick::Night,
            3 => Pick::Power,
            4 => Pick::Volume,
            5 => Pick::Buffer,
            7..=10 => Pick::Level((row - 7) as usize),
            11 => Pick::Output,
            12 => Pick::Band,
            13 => Pick::Width,
            14 => Pick::Channel,
            15 => Pick::Country,
            16 => Pick::Fps,
            17 => Pick::Region,
            18 => Pick::Voice,
            19 => Pick::CursorSize,
            20 => Pick::Turning,
            21 => Pick::Resolution,
            22 => Pick::Dpi,
            23 => Pick::UiSize,
            _ => Pick::None,
        }
    }

    fn id(self) -> i32 {
        match self {
            Pick::None => 0,
            Pick::Night => 2,
            Pick::Power => 3,
            Pick::Volume => 4,
            Pick::Buffer => 5,
            Pick::Device => 6,
            Pick::Level(i) => 7 + i as i32,
            Pick::Output => 11,
            Pick::Band => 12,
            Pick::Width => 13,
            Pick::Channel => 14,
            Pick::Country => 15,
            Pick::Fps => 16,
            Pick::Region => 17,
            Pick::Voice => 18,
            Pick::CursorSize => 19,
            Pick::Turning => 20,
            Pick::Resolution => 21,
            Pick::Dpi => 22,
            Pick::UiSize => 23,
        }
    }

    /// Stepped with - / + (a level, or a list shown one at a time) rather
    /// than chosen from options side by side.
    pub(super) fn steps(self) -> bool {
        matches!(
            self,
            Pick::Volume
                | Pick::Buffer
                | Pick::Level(_)
                | Pick::Output
                | Pick::Channel
                | Pick::Country
                | Pick::Region
                | Pick::Voice
        )
    }

    /// Stepped through a list (`State::pick_list`).
    fn listed(self) -> bool {
        matches!(
            self,
            Pick::Output | Pick::Channel | Pick::Country | Pick::Region | Pick::Voice
        )
    }

    /// A level from 0 to 100 %: turned fast, it moves further a detent.
    fn percent(self) -> bool {
        matches!(self, Pick::Volume | Pick::Level(_))
    }
}

pub(super) fn night_label(mode: NightMode) -> &'static str {
    match mode {
        NightMode::Day => "Day",
        NightMode::Night => "Night",
        NightMode::Auto => "Auto",
    }
}

/// The Night row's options, in order.
/// The densities the Video screen offers after Auto.
pub(super) const DPIS: [u32; 4] = [120, 160, 200, 240];

/// The Density row's option for a setting: Auto for 0, else the nearest
/// offered (a file may name any).
pub(super) fn dpi_index(dpi: u32) -> i32 {
    if dpi == 0 {
        return 0;
    }
    let nearest = (0..DPIS.len())
        .min_by_key(|&i| DPIS[i].abs_diff(dpi))
        .unwrap_or(0);
    nearest as i32 + 1
}

pub(super) fn night_index(mode: NightMode) -> i32 {
    match mode {
        NightMode::Day => 0,
        NightMode::Night => 1,
        NightMode::Auto => 2,
    }
}

/// The Cursor size row's options, in order.
pub(super) fn cursor_size_index(size: CursorSize) -> i32 {
    match size {
        CursorSize::Small => 0,
        CursorSize::Medium => 1,
        CursorSize::Large => 2,
    }
}

/// The Screen size row's options, in order.
pub(super) fn ui_size_index(size: UiSize) -> i32 {
    match size {
        UiSize::Auto => 0,
        UiSize::Normal => 1,
        UiSize::Large => 2,
        UiSize::Larger => 3,
    }
}

fn ui_size_of(index: i32) -> UiSize {
    match index {
        1 => UiSize::Normal,
        2 => UiSize::Large,
        3 => UiSize::Larger,
        _ => UiSize::Auto,
    }
}

/// The While turning row's options, in order.
pub(super) fn turning_index(turning: Turning) -> i32 {
    match turning {
        Turning::Sharp => 0,
        Turning::SoftColour => 1,
        Turning::Half => 2,
    }
}

fn turning_of(index: i32) -> Turning {
    match index {
        0 => Turning::Sharp,
        1 => Turning::SoftColour,
        _ => Turning::Half,
    }
}

fn cursor_size_of(index: i32) -> CursorSize {
    match index {
        0 => CursorSize::Small,
        1 => CursorSize::Medium,
        _ => CursorSize::Large,
    }
}

fn night_of(index: i32) -> NightMode {
    match index {
        0 => NightMode::Day,
        1 => NightMode::Night,
        _ => NightMode::Auto,
    }
}

impl<H: Host> State<H> {
    pub(super) fn show_pick(&mut self, bridge: &Bridge<'_>) {
        bridge.set_pick(self.pick.id());
        bridge.set_pick_choice(self.pick_choice);
        let device = if self.pick == Pick::Device {
            self.device_id.as_str()
        } else {
            ""
        };
        if bridge.get_device_pick().as_str() != device {
            bridge.set_device_pick(SharedString::from(device));
        }
        let value = if self.pick.listed() {
            usize::try_from(self.pick_choice)
                .ok()
                .and_then(|i| self.pick_list.get(i))
                .map_or("", String::as_str)
        } else {
            ""
        };
        if bridge.get_pick_value().as_str() != value {
            bridge.set_pick_value(super::clean(&mut self.scratch, value));
        }
        self.pick_last_ms = self.now();
    }

    /// The screen the picking row is on: a pick ends off it, and only there
    /// are the keys its own.
    pub(super) fn pick_screen(&self) -> i32 {
        match self.pick {
            Pick::Device => DEVICES,
            Pick::Volume | Pick::Buffer | Pick::Level(_) | Pick::Output => AUDIO,
            Pick::Band | Pick::Width | Pick::Channel | Pick::Country => ACCESS_POINT,
            Pick::Night | Pick::Fps | Pick::Resolution | Pick::Dpi | Pick::UiSize => VIDEO,
            Pick::Power => SYSTEM,
            Pick::Region | Pick::Voice | Pick::CursorSize | Pick::Turning => MAP_SETTINGS,
            _ => SETTINGS,
        }
    }

    /// The Resolution row's option in force: Auto first, then the sizes;
    /// the largest the decoder takes when the setting is beyond it.
    pub(super) fn resolution_index(&self) -> i32 {
        let tiers = self.host.android_tiers().clamp(1, 3);
        self.host.settings().android_auto.resolution.min(tiers) as i32
    }

    /// How many options the picking row has side by side.
    fn options(&self) -> i32 {
        match self.pick {
            Pick::Device => self.device_options(),
            Pick::Band | Pick::Fps => 2,
            Pick::Resolution => self.host.android_tiers().clamp(1, 3) as i32 + 1,
            Pick::Dpi => DPIS.len() as i32 + 1,
            Pick::UiSize => 4,
            Pick::Width => self.ap_widths().len() as i32,
            _ if self.pick.listed() => self.pick_list.len() as i32,
            _ => 3,
        }
    }

    /// Enter (or a tap) on a picked row: starts it, or takes what it shows.
    pub(super) fn pick_press(&mut self, bridge: &Bridge<'_>, row: Pick) {
        if row == Pick::None {
            return;
        }
        // Going down now would cut an update off.
        if row == Pick::Power
            && matches!(
                self.host.update().stage,
                UpdateStage::Installing | UpdateStage::Restarting
            )
        {
            return;
        }
        // A phone's row starts from its own callback, with its id.
        if row == Pick::Device {
            self.device_take(bridge);
            return;
        }
        let night = self.host.settings().display.night_mode;
        if self.pick != row {
            // A list with nothing in it, or an access point whose config
            // could not be read, has nothing to pick: said, not started.
            let start = match row {
                Pick::Output => self.output_start(),
                Pick::Region => self.region_start(),
                Pick::Voice => self.voice_start(),
                Pick::Band | Pick::Width | Pick::Channel | Pick::Country => self.ap_start(row),
                Pick::Night => Some(night_index(night)),
                Pick::Fps => Some(i32::from(self.host.settings().android_auto.fps >= 60)),
                Pick::Resolution => Some(self.resolution_index()),
                Pick::Dpi => Some(dpi_index(self.host.settings().android_auto.dpi)),
                Pick::CursorSize => Some(cursor_size_index(self.host.settings().map.cursor_size)),
                Pick::Turning => Some(turning_index(self.host.settings().map.turning)),
                Pick::UiSize => Some(ui_size_index(self.host.settings().display.ui_size)),
                Pick::Power => Some(2), // Cancel: nothing goes down by accident
                _ => Some(0),
            };
            let Some(choice) = start else {
                return;
            };
            self.detent_dir = 0; // a fresh start is never a fast turn
            self.pick = row;
            self.pick_choice = choice;
        } else {
            let taken = self.pick_choice;
            self.pick = Pick::None;
            match row {
                Pick::Night => {
                    if taken != night_index(night) {
                        match Value::try_from(night_of(taken)) {
                            Ok(value) => {
                                self.persist("display.night-mode", value);
                                // A running session switches at once.
                                self.host.night_mode_changed();
                            }
                            Err(e) => log::error!("night mode: {e}"),
                        }
                    }
                }
                Pick::Power => {
                    if taken < 2 {
                        // Asked first.
                        self.system_ask = if taken == 0 {
                            Ask::Reboot
                        } else {
                            Ask::Shutdown
                        };
                        self.dialog_dirty = true;
                    }
                }
                Pick::Fps => {
                    let fps = self.host.settings().android_auto.fps;
                    let want = if taken == 1 { 60 } else { 30 };
                    if (fps >= 60) != (want == 60) {
                        self.persist("android-auto.fps", Value::Integer(want));
                    }
                }
                Pick::Resolution => {
                    let want = i64::from(taken.clamp(0, 3));
                    if i64::from(self.host.settings().android_auto.resolution) != want {
                        self.persist("android-auto.resolution", Value::Integer(want));
                    }
                }
                Pick::Dpi => {
                    let dpi = self.host.settings().android_auto.dpi;
                    // The option in force stands, so a density a file
                    // names between two of them is not rounded by a tap.
                    if taken != dpi_index(dpi) {
                        let want = match taken {
                            1..=4 => DPIS[taken as usize - 1],
                            _ => 0,
                        };
                        self.persist("android-auto.dpi", Value::Integer(i64::from(want)));
                    }
                }
                Pick::CursorSize => {
                    let size = cursor_size_of(taken);
                    if size != self.host.settings().map.cursor_size {
                        match Value::try_from(size) {
                            // The map takes it at its next tick.
                            Ok(value) => self.persist("map.cursor-size", value),
                            Err(e) => log::error!("cursor size: {e}"),
                        }
                    }
                }
                Pick::UiSize => {
                    let size = ui_size_of(taken);
                    if size != self.host.settings().display.ui_size {
                        match Value::try_from(size) {
                            // Taken when LEHU starts again.
                            Ok(value) => self.persist("display.ui-size", value),
                            Err(e) => log::error!("screen size: {e}"),
                        }
                    }
                }
                Pick::Turning => {
                    let turning = turning_of(taken);
                    if turning != self.host.settings().map.turning {
                        match Value::try_from(turning) {
                            // The map takes it at its next tick.
                            Ok(value) => self.persist("map.turning", value),
                            Err(e) => log::error!("turning: {e}"),
                        }
                    }
                }
                Pick::Buffer => self.save_buffer(),
                Pick::Output => self.output_take(taken),
                Pick::Region => self.region_take(bridge, taken),
                Pick::Voice => self.voice_take(bridge, taken),
                Pick::Band | Pick::Width | Pick::Channel | Pick::Country => {
                    self.ap_take(row, taken)
                }
                // The levels: each step applied at once.
                Pick::Volume | Pick::Level(_) | Pick::None | Pick::Device => {}
            }
        }
        self.show_pick(bridge);
    }

    pub(super) fn pick_key(&mut self, bridge: &Bridge<'_>, nav: OsdKey, repeat: bool) {
        let level = self.pick.steps();
        let direction = match nav {
            OsdKey::Next | OsdKey::Right => 1,
            OsdKey::Prev | OsdKey::Left => -1,
            // Up is more on a level, back along the options elsewhere.
            OsdKey::Up => {
                if level {
                    1
                } else {
                    -1
                }
            }
            OsdKey::Down => {
                if level {
                    -1
                } else {
                    1
                }
            }
            OsdKey::Ok => {
                if !repeat {
                    let pick = self.pick;
                    self.pick_press(bridge, pick);
                }
                return;
            }
            OsdKey::Back | OsdKey::Erase => {
                if repeat {
                    return;
                }
                self.pick = Pick::None;
                self.show_pick(bridge);
                return;
            }
            _ => return,
        };
        // A knob turned fast moves a level further: detents close together
        // in the same direction. Arrows and touch always step once.
        let mut steps = 1;
        if matches!(nav, OsdKey::Next | OsdKey::Prev) && self.pick.percent() {
            let now = self.now();
            if self.detent_dir == direction && now.saturating_sub(self.detent_ms) < FAST_DETENT_MS {
                steps = self.fast_steps();
            }
            self.detent_ms = now;
            self.detent_dir = direction;
        }
        for _ in 0..steps {
            self.pick_step(bridge, direction);
        }
    }

    /// How many of the picking level's steps make `FAST_PERCENT`.
    fn fast_steps(&self) -> u32 {
        let step = match self.pick {
            Pick::Volume => self.host.settings().audio.volume_step,
            _ => super::audio::LEVEL_STEP,
        };
        (FAST_PERCENT / step.max(1)).max(1)
    }

    /// One step of the picking row, from a turn, an arrow or a - / + tap.
    pub(super) fn pick_step(&mut self, bridge: &Bridge<'_>, direction: i32) {
        match self.pick {
            Pick::None => return,
            Pick::Volume => self.host.volume_step(direction),
            Pick::Buffer => self.step_buffer(direction),
            Pick::Level(i) => self.step_level(i, direction),
            _ => {
                let last = (self.options() - 1).max(0);
                self.pick_choice = (self.pick_choice + direction).clamp(0, last);
            }
        }
        self.show_pick(bridge);
    }

    /// The music buffer one step deeper (+1) or shallower (-1). The mixer
    /// follows the setting at once; the file is written once turning stops.
    pub(super) fn step_buffer(&mut self, direction: i32) {
        let now_ms = self.host.settings().audio.buffer_ms as i32;
        let next =
            ((now_ms / BUFFER_STEP_MS + direction) * BUFFER_STEP_MS).clamp(0, BUFFER_MAX_MS as i32);
        if next == now_ms {
            return;
        }
        self.host.apply_audio_buffer(next as u32);
        let now = self.now();
        self.buffer_save_at = now + BUFFER_SAVE_MS;
        self.pick_last_ms = now;
    }

    pub(super) fn save_buffer(&mut self) {
        if self.buffer_save_at == 0 {
            return;
        }
        self.buffer_save_at = 0;
        let ms = self.host.settings().audio.buffer_ms;
        self.persist("audio.buffer-ms", Value::Integer(i64::from(ms)));
    }
}
