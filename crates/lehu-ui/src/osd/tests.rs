// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The controller against the recording host. Each test instantiates its
//! own screens: Slint's platform is per thread, and the test harness gives
//! every test a thread.

use slint::{ComponentHandle, Model};

use super::*;
use crate::host::{
    AudioOutput, BtDevice, CameraLevel, CameraRequest, KnownDevice, Power, Prompt, PromptKind,
};
use crate::keys::OsdKey;
use crate::test_host::{Call, TestHost};

const W: u32 = 800;
const H: u32 = 480;

thread_local! {
    /// How wide this test's panel is: `W`, or a wide one's (`wide_osd`).
    static WIDTH: std::cell::Cell<u32> = const { std::cell::Cell::new(W) };
}

/// A surface that remembers the bands it was given.
#[derive(Default)]
struct Sink(Vec<(u32, u32)>);

impl Surface for Sink {
    fn write_rect(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[Rgb565Pixel],
        stride: usize,
    ) {
        assert_eq!(stride, WIDTH.get() as usize);
        assert!(width > 0 && height > 0 && x + width <= WIDTH.get());
        assert_eq!(
            pixels.len(),
            (height as usize - 1) * stride + width as usize
        );
        self.0.push((y, y + height));
    }
}

fn osd(host: TestHost) -> Osd<TestHost> {
    let mut osd = Osd::new(host, W, H, Rotate::None).expect("the screens start");
    tick(&mut osd); // the first tick: everything pushed, no ring
    osd
}

fn tick(osd: &mut Osd<TestHost>) -> bool {
    osd.tick(false, &mut Sink::default())
}

fn press(osd: &mut Osd<TestHost>, nav: OsdKey) {
    osd.key(nav, None, 1);
    tick(osd);
}

fn repeat(osd: &mut Osd<TestHost>, nav: OsdKey) {
    osd.key(nav, None, 2);
    tick(osd);
}

fn typed(osd: &mut Osd<TestHost>, c: char) {
    osd.key(OsdKey::None, Some(c), 1);
    tick(osd);
}

fn goto(osd: &mut Osd<TestHost>, screen: i32) {
    osd.ui.global::<Bridge<'_>>().set_screen(screen);
    tick(osd);
}

fn screen(osd: &Osd<TestHost>) -> i32 {
    osd.ui.global::<Bridge<'_>>().get_screen()
}

fn ring(osd: &Osd<TestHost>) -> String {
    osd.ui.global::<Bridge<'_>>().get_ring_row().to_string()
}

fn prompt_kind(osd: &Osd<TestHost>) -> i32 {
    osd.ui.global::<Bridge<'_>>().get_prompt_kind()
}

fn prompt_focus(osd: &Osd<TestHost>) -> i32 {
    osd.ui.global::<Bridge<'_>>().get_prompt_focus()
}

fn pick(osd: &Osd<TestHost>) -> (i32, i32) {
    let b = osd.ui.global::<Bridge<'_>>();
    (b.get_pick(), b.get_pick_choice())
}

fn pick_press(osd: &mut Osd<TestHost>, row: i32) {
    osd.ui.global::<Bridge<'_>>().invoke_pick_press(row);
    tick(osd);
}

fn editor_text(osd: &Osd<TestHost>) -> String {
    osd.ui.global::<Bridge<'_>>().get_editor_text().to_string()
}

fn edit(osd: &mut Osd<TestHost>, field: i32) {
    osd.ui.global::<Bridge<'_>>().invoke_edit_field(field);
    tick(osd);
}

fn osk_pos(osd: &Osd<TestHost>) -> (i32, i32) {
    let osk = osd.ui.global::<crate::Osk<'_>>();
    (osk.get_row(), osk.get_col())
}

fn advance(osd: &mut Osd<TestHost>, ms: u64) {
    osd.st.skew += ms;
}

fn question(title: &str) -> Prompt {
    Prompt {
        kind: PromptKind::Question,
        title: title.into(),
        code: String::new(),
        hint: "Pair?".into(),
        accept: "Pair".into(),
    }
}

fn bt_question(osd: &mut Osd<TestHost>) {
    let host = osd.host_mut();
    host.bt_prompt = question("Keyboard");
    host.bt_gen += 1;
    tick(osd);
    assert_eq!(prompt_kind(osd), 2);
}

fn with_camera() -> TestHost {
    let mut host = TestHost::new();
    host.camera_present = true;
    host.camera_inputs = 2;
    host.camera_standard = Some("Auto".into());
    host.camera_levels = vec![
        CameraLevel {
            label: "Brightness".into(),
            value: "50".into(),
        },
        CameraLevel {
            label: "Contrast".into(),
            value: "60".into(),
        },
    ];
    host
}

// ── keys on the list screens ─────────────────────────────────────────────

#[test]
fn tab_and_backtab_move_the_ring_and_enter_activates() {
    let mut host = TestHost::new();
    host.backgrounded = true;
    let mut osd = osd(host);
    assert_eq!(ring(&osd), "");
    press(&mut osd, OsdKey::Down); // Tab from nothing: the first tile, the phone's
    assert_eq!(ring(&osd), "resume");
    press(&mut osd, OsdKey::Next); // a detent is a Tab too
    assert_eq!(ring(&osd), "phones");
    press(&mut osd, OsdKey::Up); // Backtab
    assert_eq!(ring(&osd), "resume");
    press(&mut osd, OsdKey::Ok); // Return on the focused tile
    assert!(osd.host().has(&Call::RequestResume));
}

#[test]
fn back_walks_the_chain_and_leaves_the_home_screen_for_the_session() {
    let mut host = TestHost::new();
    host.backgrounded = true;
    host.bt_paired = vec![BtDevice {
        id: "/dev/b".into(),
        name: "Remote".into(),
        ..Default::default()
    }];
    let mut osd = osd(host);
    osd.ui
        .global::<Bridge<'_>>()
        .invoke_bt_open("/dev/b".into());
    goto(&mut osd, BT_DEVICE);
    assert_eq!(screen(&osd), BT_DEVICE);
    for expected in [BLUETOOTH, WIRELESS, CONNECTION, SETTINGS, HOME] {
        press(&mut osd, OsdKey::Back);
        assert_eq!(screen(&osd), expected);
    }
    assert!(!osd.host().has(&Call::RequestResume));
    press(&mut osd, OsdKey::Back);
    assert_eq!(osd.host().count(&Call::RequestResume), 1);
    // Left and Erase are Back too; a repeat is not.
    goto(&mut osd, VIDEO);
    press(&mut osd, OsdKey::Left);
    assert_eq!(screen(&osd), SETTINGS);
    repeat(&mut osd, OsdKey::Erase);
    assert_eq!(screen(&osd), SETTINGS);
    press(&mut osd, OsdKey::Erase);
    assert_eq!(screen(&osd), HOME);
}

#[test]
fn home_and_menu() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, 3);
    press(&mut osd, OsdKey::Home);
    assert_eq!(screen(&osd), HOME);
    goto(&mut osd, SETTINGS);
    press(&mut osd, OsdKey::Menu);
    assert_eq!(screen(&osd), HOME);
    // Menu on the home screen: nothing to resume, nothing happens.
    press(&mut osd, OsdKey::Menu);
    assert!(!osd.host().has(&Call::RequestResume));
    osd.host_mut().backgrounded = true;
    tick(&mut osd);
    press(&mut osd, OsdKey::Menu);
    assert!(osd.host().has(&Call::RequestResume));
    // Home closes the editor and cancels a dialog on the way.
    goto(&mut osd, 3);
    edit(&mut osd, 0);
    assert_eq!(osd.st.editing, 0);
    press(&mut osd, OsdKey::Home);
    assert_eq!(osd.st.editing, -1);
    assert_eq!(screen(&osd), HOME);
    goto(&mut osd, 3);
    bt_question(&mut osd);
    press(&mut osd, OsdKey::Home);
    assert!(osd.host().has(&Call::BtPromptCancel));
    assert_eq!(screen(&osd), HOME);
}

#[test]
fn the_ring_is_reseeded_only_for_a_recent_keyboard_user() {
    let mut host = TestHost::new();
    host.backgrounded = true;
    let mut osd = osd(host);
    // Touch-style navigation: no key was ever used, so no ring.
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(ring(&osd), "");
    // A key was used: every switch puts the ring on the first row.
    press(&mut osd, OsdKey::Down);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(ring(&osd), "resume");
    // Ten seconds later the keyboard is forgotten again.
    advance(&mut osd, KEY_RECENT_MS + 1);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(ring(&osd), "");
}

#[test]
fn a_ringed_row_that_goes_away_puts_the_ring_back_on_the_first_row() {
    let mut host = TestHost::new();
    host.backgrounded = true;
    let mut osd = osd(host);
    press(&mut osd, OsdKey::Down);
    assert_eq!(ring(&osd), "resume");
    osd.host_mut().backgrounded = false;
    tick(&mut osd);
    assert_eq!(ring(&osd), "");
    assert!(osd.st.ring_lost);
    tick(&mut osd); // Tab from nothing lands on the first tile: Connect
    assert!(!osd.st.ring_lost);
    assert_eq!(ring(&osd), "connect");
    // The session back: its tile takes Connect's place, and the ring.
    osd.host_mut().backgrounded = true;
    tick(&mut osd);
    assert_eq!(ring(&osd), "");
    tick(&mut osd);
    assert_eq!(ring(&osd), "resume");
}

#[test]
fn a_denser_panel_has_the_screens_larger_and_its_touch_follows() {
    // 1280 x 720: the screens at 1.5, laid out in 853 x 480.
    WIDTH.set(1280);
    let mut osd = Osd::new(TestHost::new(), 1280, 720, Rotate::None).expect("the screens start");
    tick(&mut osd);
    let panel = osd.ui.global::<Screen<'_>>();
    assert!((panel.get_width() - 1280.0 / 1.5).abs() < 0.01);
    assert_eq!(panel.get_height(), 480.0);
    assert!(!panel.get_wide());
    // A window over video in the panel's pixels: the volume bar, 360 x 56
    // in the pages' bar, is 540 x 84.
    osd.host_mut().volume_gen += 1;
    let bar = osd.over_video().expect("the bar");
    assert_eq!((bar.y, bar.width, bar.height), (0, 540, 84));
    advance(&mut osd, VOLUME_BAR_MS + 1);
    // Home's Settings tile, the bottom right, is at the panel's (900, 560).
    osd.pointer(900, 560, true);
    tick(&mut osd);
    osd.pointer(900, 560, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), SETTINGS);
    // Back, 48 x 56 at the bar's left, is 72 x 84: (60, 70) is on it.
    osd.pointer(60, 70, true);
    osd.pointer(60, 70, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), HOME);
}

#[test]
fn a_tap_reaches_a_row_even_between_two_ticks() {
    let mut osd = osd(TestHost::new());
    // Home: the bar, then the tiles; Settings is the bottom right one.
    osd.pointer(600, 370, true);
    tick(&mut osd);
    osd.pointer(600, 370, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), SETTINGS);
    // Settings: the back key, at the bar's left.
    osd.pointer(32, 28, true);
    osd.pointer(32, 28, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), HOME);
    assert_eq!(ring(&osd), ""); // touch never shows a ring
}

// ── rows picked in place ─────────────────────────────────────────────────

#[test]
fn the_phone_row_opens_the_devices_screen() {
    let mut osd = osd(with_phones());
    goto(&mut osd, CONNECTION);
    // By the knob: Back, Phones.
    for _ in 0..2 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "phones");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEVICES);
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), CONNECTION);
    // Back where it was opened from, the ring on the row that opened it.
    assert_eq!(ring(&osd), "phones");
    // By touch: the first row, from y 64.
    advance(&mut osd, KEY_RECENT_MS);
    osd.pointer(400, 100, true);
    osd.pointer(400, 100, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), DEVICES);
    assert_eq!(ring(&osd), "");
}

/// The home tiles' words: the phone's tile (its protocol, the phone and
/// the link) and the note under Connect.
fn home_words(osd: &Osd<TestHost>) -> (String, String, String) {
    let b = osd.ui.global::<Bridge<'_>>();
    (
        b.get_phone_title().to_string(),
        b.get_phone_detail().to_string(),
        b.get_status_note().to_string(),
    )
}

#[test]
fn the_phones_tile_follows_the_session_and_its_link() {
    let mut osd = osd(TestHost::new());
    assert_eq!(home_words(&osd), ("".into(), "".into(), "".into()));
    assert!(!osd.ui.global::<Bridge<'_>>().get_session_waiting());
    let host = osd.host_mut();
    host.status = "CarPlay: Alex\u{2019}s iPhone".into();
    host.backgrounded = true;
    host.link_usb = true;
    tick(&mut osd);
    assert!(osd.ui.global::<Bridge<'_>>().get_session_waiting());
    assert_eq!(
        home_words(&osd),
        ("CarPlay".into(), "Alex's iPhone - wired".into(), "".into())
    );
    // A cable wins over Wi-Fi.
    osd.host_mut().link_wifi = true;
    tick(&mut osd);
    assert_eq!(home_words(&osd).1, "Alex's iPhone - wired");
    osd.host_mut().link_usb = false;
    tick(&mut osd);
    assert_eq!(home_words(&osd).1, "Alex's iPhone - wireless");
    // No session: what a phone does, under Connect a phone; nothing for
    // no phone at all.
    let host = osd.host_mut();
    host.status = "iPhone plugged in".into();
    host.backgrounded = false;
    host.link_wifi = false;
    tick(&mut osd);
    assert_eq!(
        home_words(&osd),
        ("".into(), "".into(), "iPhone plugged in".into())
    );
    osd.host_mut().status = "No phone".into();
    tick(&mut osd);
    assert_eq!(home_words(&osd), ("".into(), "".into(), "".into()));
    // An unchanged home writes nothing: the frame stays as it is.
    let mut sink = Sink::default();
    assert!(!osd.tick(false, &mut sink));
    assert!(sink.0.is_empty());
}

#[test]
fn night_is_taken_at_once_and_a_tap_takes_the_tapped_option() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, VIDEO);
    pick_press(&mut osd, 2);
    assert_eq!(pick(&osd), (2, 2)); // Auto, the default
    press(&mut osd, OsdKey::Up); // back along the options
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("display.night-mode"),
        Some(&toml::Value::String("night".into()))
    );
    assert!(osd.host().has(&Call::NightModeChanged));
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_night_label().as_str(),
        "Night"
    );
    pick_press(&mut osd, 2);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(0);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("display.night-mode"),
        Some(&toml::Value::String("day".into()))
    );
    assert_eq!(pick(&osd), (0, 0));
}

#[test]
fn power_opens_on_cancel_and_a_double_press_never_takes_the_unit_down() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    pick_press(&mut osd, 3);
    assert_eq!(pick(&osd), (3, 2)); // Cancel
    press(&mut osd, OsdKey::Ok); // takes Cancel: nothing asked
    assert_eq!(pick(&osd), (0, 2));
    assert_eq!(prompt_kind(&osd), 0);

    pick_press(&mut osd, 3);
    press(&mut osd, OsdKey::Left); // Power off
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_prompt_title().as_str(),
        "Shut down the head unit?"
    );
    assert!(osd.ui.global::<Bridge<'_>>().get_prompt_danger());
    // Keys in use: the ring is already on Cancel.
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Ok); // Cancel
    assert_eq!(prompt_kind(&osd), 0);
    assert!(!osd.host().has(&Call::RequestPower(Power::Shutdown)));

    pick_press(&mut osd, 3);
    press(&mut osd, OsdKey::Left);
    press(&mut osd, OsdKey::Left); // Reboot
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Left); // Cancel is the leftmost
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Right); // to Reboot
    assert_eq!(prompt_focus(&osd), 0);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::RequestPower(Power::Reboot)));
    assert_eq!(prompt_kind(&osd), 0);

    // Opened by touch, the dialog shows no ring, and a press with none
    // only shows it: a double press never takes the unit down.
    advance(&mut osd, KEY_RECENT_MS);
    pick_press(&mut osd, 3);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(1);
    tick(&mut osd);
    assert_eq!(prompt_focus(&osd), -1);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Ok);
    assert!(!osd.host().has(&Call::RequestPower(Power::Shutdown)));
}

#[test]
fn the_power_question_does_not_wait_behind_the_video() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    pick_press(&mut osd, 3);
    press(&mut osd, OsdKey::Left);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 2);
    osd.hidden();
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 0);
    assert!(!osd.host().has(&Call::RequestPower(Power::Shutdown)));
    // Bluetooth's dialog stays.
    bt_question(&mut osd);
    osd.hidden();
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 2);
    assert!(!osd.host().has(&Call::BtPromptCancel));
}

#[test]
fn the_level_rows_turn_and_the_buffer_is_saved_once_turning_stops() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, AUDIO);
    pick_press(&mut osd, 4);
    assert_eq!(pick(&osd), (4, 0));
    press(&mut osd, OsdKey::Up);
    assert!(osd.host().has(&Call::VolumeStep(1)));
    press(&mut osd, OsdKey::Down);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(osd.host().count(&Call::VolumeStep(-1)), 2);
    press(&mut osd, OsdKey::Back);
    assert_eq!(pick(&osd), (0, 0));

    // The buffer is on the Audio screen.
    goto(&mut osd, AUDIO);
    pick_press(&mut osd, 5);
    press(&mut osd, OsdKey::Up);
    assert!(osd.host().has(&Call::ApplyAudioBuffer(550)));
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_buffer_label().as_str(),
        "550 ms"
    );
    assert!(osd.host().persisted("audio.buffer-ms").is_none());
    advance(&mut osd, BUFFER_SAVE_MS);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("audio.buffer-ms"),
        Some(&toml::Value::Integer(550))
    );
    // Enter ends it and saves what is left unsaved.
    press(&mut osd, OsdKey::Down);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("audio.buffer-ms"),
        Some(&toml::Value::Integer(500))
    );
    assert_eq!(pick(&osd), (0, 0));
}

#[test]
fn a_pick_ends_when_left_alone_or_off_its_screen() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, VIDEO);
    pick_press(&mut osd, 2);
    advance(&mut osd, PICK_MS / 2);
    tick(&mut osd);
    assert_eq!(pick(&osd).0, 2);
    advance(&mut osd, PICK_MS / 2);
    tick(&mut osd);
    assert_eq!(pick(&osd).0, 0);
    pick_press(&mut osd, 2);
    goto(&mut osd, HOME);
    assert_eq!(pick(&osd).0, 0);
}

// ── the dialog ───────────────────────────────────────────────────────────

#[test]
fn a_knob_goes_round_the_dialog_and_enter_accepts_without_a_ring() {
    let mut osd = osd(TestHost::new());
    bt_question(&mut osd);
    assert_eq!(prompt_focus(&osd), -1);
    press(&mut osd, OsdKey::Next);
    assert_eq!(prompt_focus(&osd), 0);
    press(&mut osd, OsdKey::Next);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Next);
    assert_eq!(prompt_focus(&osd), 0);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(prompt_focus(&osd), 1);
    // Cancel left, the accept right.
    press(&mut osd, OsdKey::Right);
    assert_eq!(prompt_focus(&osd), 0);
    press(&mut osd, OsdKey::Left);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Left);
    assert_eq!(prompt_focus(&osd), 1);
    assert!(!osd.ui.global::<Bridge<'_>>().get_prompt_danger());
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::BtPromptCancel));
    assert_eq!(prompt_kind(&osd), 0);

    bt_question(&mut osd);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::BtPromptAccept));

    // A code dialog has only Cancel.
    let host = osd.host_mut();
    host.bt_prompt = Prompt {
        kind: PromptKind::Code,
        title: "Type on the keyboard".into(),
        code: "123456".into(),
        ..Default::default()
    };
    host.bt_gen += 1;
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 1);
    press(&mut osd, OsdKey::Next);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Left);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Back);
    assert_eq!(osd.host().count(&Call::BtPromptCancel), 2);
}

#[test]
fn a_dialog_over_the_camera_view_leaves_it() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    bt_question(&mut osd);
    tick(&mut osd); // the dialog is pumped last; the next tick sees it
    assert_eq!(screen(&osd), VIDEO);
}

// ── the editor and the on-screen keyboard ────────────────────────────────

#[test]
fn typing_arrows_and_the_knob_in_the_editor() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, 3);
    edit(&mut osd, 0);
    assert_eq!(osd.st.editing, 0);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_editor_label().as_str(),
        "Name"
    );
    assert_eq!(editor_text(&osd), "LEHU");
    typed(&mut osd, 'a');
    assert_eq!(editor_text(&osd), "LEHUa");
    press(&mut osd, OsdKey::Erase);
    assert_eq!(editor_text(&osd), "LEHU");
    // The first arrow only shows the ring, on the first letter.
    press(&mut osd, OsdKey::Down);
    assert_eq!(osk_pos(&osd), (1, 0));
    press(&mut osd, OsdKey::Right);
    assert_eq!(osk_pos(&osd), (1, 1));
    press(&mut osd, OsdKey::Ok); // presses the ringed key
    assert_eq!(editor_text(&osd), "LEHUw");
    typed(&mut osd, 'x'); // typing hides the ring
    assert_eq!(osk_pos(&osd).0, -1);
    assert_eq!(editor_text(&osd), "LEHUwx");
    press(&mut osd, OsdKey::Next);
    assert_eq!(osk_pos(&osd), (1, 0));
    press(&mut osd, OsdKey::Prev); // wraps back to Cancel
    assert_eq!(osk_pos(&osd), (0, 0));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(osd.st.editing, -1);
    assert!(!osd.host().has(&Call::ConfigureAccessPoint(
        "LEHUwx".into(),
        "lehu1234".into()
    )));
}

#[test]
fn the_editor_validates_before_it_saves() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, 3);
    edit(&mut osd, 0);
    for _ in 0..4 {
        press(&mut osd, OsdKey::Erase);
    }
    assert_eq!(editor_text(&osd), "");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(osd.st.editing, 0);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_editor_error().as_str(),
        "Needs 1-32 characters"
    );
    for c in "Car".chars() {
        typed(&mut osd, c);
    }
    press(&mut osd, OsdKey::Ok);
    assert_eq!(osd.st.editing, -1);
    // Written on the tick after the one that says "Restarting...".
    assert!(
        !osd.host()
            .has(&Call::ConfigureAccessPoint("Car".into(), "lehu1234".into()))
    );
    tick(&mut osd);
    assert!(
        osd.host()
            .has(&Call::ConfigureAccessPoint("Car".into(), "lehu1234".into()))
    );
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_wifi_ssid().as_str(),
        "Car"
    );
    // The limit holds while typing.
    edit(&mut osd, 0);
    for _ in 0..40 {
        typed(&mut osd, 'z');
    }
    assert_eq!(editor_text(&osd).len(), 32);
    press(&mut osd, OsdKey::Back);
    assert_eq!(osd.st.editing, -1);
    // The Bluetooth name is a setting; the program renames the adapter.
    edit(&mut osd, 2);
    typed(&mut osd, '2');
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("bluetooth.name"),
        Some(&toml::Value::String("LEHU2".into()))
    );
}

#[test]
fn a_held_backspace_deletes_only_when_pressed_in_the_editor() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, 3);
    edit(&mut osd, 0);
    bt_question(&mut osd);
    press(&mut osd, OsdKey::Erase); // cancels the dialog
    assert_eq!(prompt_kind(&osd), 0);
    assert_eq!(osd.st.editing, 0);
    repeat(&mut osd, OsdKey::Erase); // still held: the text stays
    assert_eq!(editor_text(&osd), "LEHU");
    press(&mut osd, OsdKey::Erase);
    repeat(&mut osd, OsdKey::Erase);
    assert_eq!(editor_text(&osd), "LE");
}

// ── the pump ─────────────────────────────────────────────────────────────

#[test]
fn the_first_tick_pushes_the_whole_frame_and_an_unchanged_tick_nothing() {
    let mut osd = Osd::new(TestHost::new(), W, H, Rotate::None).expect("the screens start");
    let mut sink = Sink::default();
    assert!(osd.tick(false, &mut sink));
    assert_eq!(sink.0, vec![(0, H)]);
    let mut sink = Sink::default();
    assert!(!osd.tick(false, &mut sink));
    assert!(!osd.tick(false, &mut sink));
    assert!(sink.0.is_empty());
    // A status change repaints the band of its words, not the frame.
    osd.host_mut().status = "Alex\u{2019}s iPhone plugged in".into();
    assert!(osd.tick(false, &mut sink));
    assert_eq!(sink.0.len(), 1);
    let (y0, y1) = sink.0[0];
    assert!(y1 > y0 && y1 - y0 < H / 4, "band {y0}..{y1}");
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_status_note().as_str(),
        "Alex's iPhone plugged in"
    );
    assert!(!osd.tick(false, &mut sink));
}

#[test]
fn the_frame_rests_while_video_covers_the_panel_and_comes_back_whole() {
    let mut osd = osd(TestHost::new());
    let frame = (W * H * 2) as usize;
    assert_eq!(osd.frame_bytes(), frame);
    // The phone's picture has the panel and nothing of ours is over it.
    let mut sink = Sink::default();
    assert!(!osd.tick(true, &mut sink));
    assert_eq!(osd.frame_bytes(), 0);
    // What changes meanwhile is not drawn, and nothing is pushed.
    osd.host_mut().status = "phone".into();
    advance(&mut osd, 60_000);
    assert!(!osd.tick(true, &mut sink));
    assert_eq!(osd.frame_bytes(), 0);
    assert!(sink.0.is_empty());
    // The volume bar over the picture: the frame is back for it, drawn
    // whole, so the bar's window shows all of the bar.
    osd.host_mut().volume_gen += 1;
    let bar = osd.over_video().expect("the bar");
    assert!(osd.tick(true, &mut sink));
    assert_eq!(osd.frame_bytes(), frame);
    assert_eq!(sink.0, vec![(0, H)]);
    let at = |osd: &Osd<TestHost>, x: u32, y: u32| osd.buffer[(y * W + x) as usize];
    let inside = at(&osd, bar.x + bar.width / 2, bar.y + 4);
    assert_ne!(inside, Rgb565Pixel::default(), "the bar is drawn");
    // While it is up the frame stays, and only what changes is drawn.
    sink.0.clear();
    osd.host_mut().volume_level = 70;
    osd.host_mut().volume_gen += 1;
    osd.tick(true, &mut sink);
    osd.tick(true, &mut sink);
    assert_eq!(osd.frame_bytes(), frame);
    sink.0.clear();
    osd.host_mut().volume_level = 80;
    osd.host_mut().volume_gen += 1;
    assert!(osd.tick(true, &mut sink));
    assert!(!sink.0.is_empty());
    // (Home's Settings tile under it says the volume too: drawn, never
    // shown over the picture.)
    assert!(
        sink.0
            .iter()
            .any(|&(y0, y1)| y0 >= bar.y && y1 <= bar.y + bar.height),
        "{:?}",
        sink.0
    );
    // The bar gone: it rests again.
    advance(&mut osd, VOLUME_BAR_MS + 1);
    assert_eq!(osd.over_video(), None);
    osd.tick(true, &mut sink);
    assert_eq!(osd.frame_bytes(), 0);
    // The screens back: the whole frame, drawn anew, as it would have been
    // had it never gone.
    osd.invalidate();
    sink.0.clear();
    assert!(osd.tick(false, &mut sink));
    assert_eq!(osd.frame_bytes(), frame);
    assert_eq!(sink.0, vec![(0, H)]);
    let back = osd.buffer.clone();
    let mut kept = self::osd(TestHost::new());
    kept.host_mut().status = "phone".into();
    kept.host_mut().volume_level = 80;
    kept.host_mut().volume_gen += 3;
    tick(&mut kept);
    advance(&mut kept, 60_000 + VOLUME_BAR_MS + 1);
    tick(&mut kept);
    tick(&mut kept);
    assert!(
        back == kept.buffer,
        "the frame differs from one never let go"
    );
    // And from there on only what changes.
    sink.0.clear();
    assert!(!osd.tick(false, &mut sink));
}

#[test]
fn a_frame_there_is_no_memory_for_is_tried_again() {
    let mut osd = osd(TestHost::new());
    let mut sink = Sink::default();
    osd.tick(true, &mut sink);
    assert_eq!(osd.frame_bytes(), 0);
    // As after a failed attempt: nothing drawn, no panic, asked again.
    let now = osd.st.now();
    osd.frame_retry = Some(now + FRAME_RETRY_MS);
    osd.invalidate();
    assert!(!osd.tick(false, &mut sink));
    assert_eq!(osd.frame_bytes(), 0);
    assert!(
        osd.next_due()
            .is_some_and(|d| d.as_millis() <= u128::from(FRAME_RETRY_MS))
    );
    advance(&mut osd, FRAME_RETRY_MS);
    assert!(osd.tick(false, &mut sink));
    assert_eq!(osd.frame_bytes(), (W * H * 2) as usize);
    assert_eq!(sink.0, vec![(0, H)]);
    assert_eq!(osd.frame_retry, None);
}

#[test]
fn invalidate_pushes_everything_but_waits_over_video() {
    let mut osd = osd(TestHost::new());
    osd.invalidate();
    let mut sink = Sink::default();
    assert!(!osd.tick(true, &mut sink));
    assert!(sink.0.is_empty());
    assert!(osd.tick(false, &mut sink));
    assert_eq!(sink.0, vec![(0, H)]);
}

#[test]
fn settings_and_links_reach_the_screens_on_change() {
    let mut osd = osd(TestHost::new());
    let host = osd.host_mut();
    host.link_usb = true;
    host.bt_phone = true;
    host.bt_gen += 1;
    host.settings.camera.key = 88;
    host.settings.camera.fast_switch = true;
    tick(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_link_usb());
    assert!(!b.get_link_wifi());
    assert!(b.get_link_bt());
    assert_eq!(b.get_camera_key_label().as_str(), "F12");
    assert!(b.get_camera_fastswitch());
    // Enter, set by mistake, is no camera key: it moves around the screens.
    osd.host_mut().settings.camera.key = 28;
    tick(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_camera_key_label().as_str(), "None");
    assert_eq!(b.get_fps_label().as_str(), "30 fps");
    assert_eq!(b.get_night_label().as_str(), "Auto");
    assert_eq!(b.get_volume_label().as_str(), "60%");
    assert_eq!(b.get_bt_name().as_str(), "LEHU");
    assert!(b.get_bt_available());
    let host = osd.host_mut();
    host.bt_available = false;
    host.bt_gen += 1;
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_bt_available());
}

#[test]
fn the_system_rows_switch_the_mouse_and_its_auto_hide() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_mouse_available());
    assert!(!b.get_mouse_on(), "off unless asked");
    b.invoke_mouse_toggle();
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("mouse.enabled"),
        Some(&toml::Value::Boolean(true))
    );
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_mouse_on());
    assert!(b.get_mouse_autohide(), "the pointer hides unless asked");
    b.invoke_mouse_autohide_toggle();
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("mouse.autohide"),
        Some(&toml::Value::Boolean(false))
    );
    assert!(!osd.ui.global::<Bridge<'_>>().get_mouse_autohide());
}

#[test]
fn the_map_row_picks_how_the_map_turns() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP_SETTINGS);
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_turning_choice(), 0);
    // A tap on Soft colour takes it at once.
    osd.ui.global::<Bridge<'_>>().invoke_pick_press(20);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(1);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("map.turning"),
        Some(&toml::Value::String("soft-colour".into()))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_turning_choice(), 1);
    // By the knob: on to Half.
    pick_press(&mut osd, 20);
    assert_eq!(pick(&osd), (20, 1));
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.turning"),
        Some(&toml::Value::String("half".into()))
    );
}

#[test]
fn the_map_rows_switch_the_hardware_cursor_and_pick_its_size() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP_SETTINGS);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_cursor_available());
    assert!(b.get_map_cursor(), "on unless asked");
    assert_eq!(b.get_cursor_size_choice(), 1, "medium unless asked");
    // A tap on Large takes it at once.
    b.invoke_pick_press(19);
    b.invoke_pick_option(2);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("map.cursor-size"),
        Some(&toml::Value::String("large".into()))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_cursor_size_choice(), 2);
    // By the knob: Enter starts on the size in force, a turn, Enter takes.
    pick_press(&mut osd, 19);
    assert_eq!(pick(&osd), (19, 2));
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.cursor-size"),
        Some(&toml::Value::String("small".into()))
    );
    // Off: the size row goes with it.
    osd.ui.global::<Bridge<'_>>().invoke_map_cursor_toggle();
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("map.cursor"),
        Some(&toml::Value::Boolean(false))
    );
    assert!(!osd.ui.global::<Bridge<'_>>().get_map_cursor());
}

#[test]
fn the_resolution_row_offers_what_the_decoder_takes() {
    // A decoder to 720p, the setting beyond it: 720p shown as in force,
    // 1080p not offered.
    let mut host = TestHost::new();
    host.android_tiers = 2;
    host.settings.android_auto.resolution = 3;
    let mut osd = osd(host);
    goto(&mut osd, VIDEO);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(
        (b.get_resolution_choice(), b.get_resolution_tiers()),
        (2, 2)
    );
    assert_eq!(
        round(&mut osd),
        ["back", "night", "ui-size", "fps", "resolution", "dpi"]
    );
    pick_press(&mut osd, 21);
    assert_eq!(pick(&osd), (21, 2));
    press(&mut osd, OsdKey::Next);
    assert_eq!(pick(&osd), (21, 2));
    // Taking the one shown writes what is in force.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("android-auto.resolution"),
        Some(&toml::Value::Integer(2))
    );
    // Auto on a wide panel, which the decoder holds to 720p.
    let mut host = TestHost::new();
    host.android_tiers = 2;
    host.android_auto_tier = 3;
    let osd = self::osd(host);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_resolution_choice(), 0);
    assert_eq!(b.get_resolution_detail().as_str(), "Auto: 720p");
    // One size only: nothing to choose, no row.
    let mut host = TestHost::new();
    host.android_tiers = 1;
    let mut osd = self::osd(host);
    goto(&mut osd, VIDEO);
    assert_eq!(round(&mut osd), ["back", "night", "ui-size", "fps", "dpi"]);
}

#[test]
fn the_density_row_offers_auto_and_four_densities() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, VIDEO);
    // Auto as shipped, and the row says what it comes to on this panel.
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_dpi_choice(), 0);
    assert_eq!(b.get_dpi_detail().as_str(), "Auto: 134 dpi");
    // A tap on 160 takes it.
    b.invoke_pick_press(22);
    b.invoke_pick_option(2);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("android-auto.dpi"),
        Some(&toml::Value::Integer(160))
    );
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_dpi_choice(), 2);
    assert_eq!(b.get_dpi_detail().as_str(), "");
    // By the knob: it starts on the one in force and stops at the ends.
    pick_press(&mut osd, 22);
    assert_eq!(pick(&osd), (22, 2));
    for _ in 0..6 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(pick(&osd), (22, 4));
    for _ in 0..6 {
        press(&mut osd, OsdKey::Prev);
    }
    assert_eq!(pick(&osd), (22, 0));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("android-auto.dpi"),
        Some(&toml::Value::Integer(0))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_dpi_choice(), 0);
    // The nearest option for a density a file names between two.
    assert_eq!(super::pick::dpi_index(135), 1);
    assert_eq!(super::pick::dpi_index(185), 3);
    assert_eq!(super::pick::dpi_index(400), 4);
}

#[test]
fn the_video_rows_cycle_the_frame_rate_and_the_fast_switch() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    assert!(osd.ui.global::<Bridge<'_>>().get_camera_available());
    // A tap on 60 fps takes it: the segment row starts and takes at once.
    osd.ui.global::<Bridge<'_>>().invoke_pick_press(16);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(1);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("android-auto.fps"),
        Some(&toml::Value::Integer(60))
    );
    assert_eq!(pick(&osd).0, 0);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_fps_label().as_str(), "60 fps");
    assert_eq!(b.get_fps_choice(), 1);
    // By the knob: Enter starts on the rate in force, a turn moves, Enter
    // takes.
    pick_press(&mut osd, 16);
    assert_eq!(pick(&osd), (16, 1));
    press(&mut osd, OsdKey::Prev);
    assert_eq!(pick(&osd), (16, 0));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("android-auto.fps"),
        Some(&toml::Value::Integer(30))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_fps_choice(), 0);
    // The resolution the same way. Auto as shipped, and the row says
    // which size that is here; a tap on 1080p takes it.
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(
        (b.get_resolution_choice(), b.get_resolution_tiers()),
        (0, 3)
    );
    assert_eq!(b.get_resolution_detail().as_str(), "Auto: 480p");
    b.invoke_pick_press(21);
    b.invoke_pick_option(3);
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("android-auto.resolution"),
        Some(&toml::Value::Integer(3))
    );
    assert_eq!(pick(&osd).0, 0);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_resolution_choice(), 3);
    assert_eq!(b.get_resolution_detail().as_str(), "");
    // By the knob: it starts on the one in force and stops at the ends.
    pick_press(&mut osd, 21);
    assert_eq!(pick(&osd), (21, 3));
    press(&mut osd, OsdKey::Next);
    assert_eq!(pick(&osd), (21, 3));
    press(&mut osd, OsdKey::Prev);
    assert_eq!(pick(&osd), (21, 2));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("android-auto.resolution"),
        Some(&toml::Value::Integer(2))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_resolution_choice(), 2);
    // Back to Auto, the first.
    pick_press(&mut osd, 21);
    for _ in 0..4 {
        press(&mut osd, OsdKey::Prev);
    }
    assert_eq!(pick(&osd), (21, 0));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("android-auto.resolution"),
        Some(&toml::Value::Integer(0))
    );
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_resolution_choice(), 0);
    osd.ui
        .global::<Bridge<'_>>()
        .invoke_camera_fastswitch_toggle();
    tick(&mut osd);
    assert_eq!(
        osd.host().persisted("camera.fast-switch"),
        Some(&toml::Value::Boolean(true))
    );
    // The camera key: asked for, learned, and cleared.
    osd.ui.global::<Bridge<'_>>().invoke_camera_key();
    tick(&mut osd);
    assert!(osd.host().has(&Call::SetKeyLearning(true)));
    assert_eq!(prompt_kind(&osd), 2);
    osd.host_mut().learned_key = Some(59);
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 0);
    assert_eq!(
        osd.host().persisted("camera.key"),
        Some(&toml::Value::Integer(59))
    );
    assert_eq!(
        osd.ui
            .global::<Bridge<'_>>()
            .get_camera_key_label()
            .as_str(),
        "F1"
    );
    osd.ui.global::<Bridge<'_>>().invoke_camera_key();
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_prompt_danger());
    assert_eq!(prompt_focus(&osd), 1); // keys in use: on Cancel
    press(&mut osd, OsdKey::Right);
    press(&mut osd, OsdKey::Ok); // Clear
    assert!(osd.host().has(&Call::SetKeyLearning(false)));
    assert_eq!(
        osd.host().persisted("camera.key"),
        Some(&toml::Value::Integer(0))
    );
}

// ── the volume bar ───────────────────────────────────────────────────────

#[test]
fn the_volume_bar_shows_for_two_seconds_after_a_change() {
    let mut osd = osd(TestHost::new());
    assert_eq!(osd.over_video(), None); // the first look is no change
    osd.host_mut().volume_gen += 1;
    // Pending, not yet ticked in: the window is already asked for.
    let bar = osd.over_video().expect("the bar");
    assert_eq!(
        bar,
        Rect {
            x: 180,
            y: 0,
            width: 360,
            height: 56
        }
    );
    tick(&mut osd);
    assert!(osd.ui.global::<Bridge<'_>>().get_volume_bar());
    advance(&mut osd, VOLUME_BAR_MS / 2);
    assert!(osd.over_video().is_some());
    advance(&mut osd, VOLUME_BAR_MS / 2);
    assert_eq!(osd.over_video(), None);
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_volume_bar());
    // 0% is muted.
    let host = osd.host_mut();
    host.volume_level = 0;
    host.volume_gen += 1;
    tick(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_volume_label().as_str(), "Muted");
    assert!(b.get_volume_muted());
}

// ── the camera view ──────────────────────────────────────────────────────

#[test]
fn the_camera_column_has_two_pages_and_keys_walk_them() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    assert!(osd.host().has(&Call::SetCameraRunning(true)));
    let rows = osd.st.cam_rows.clone();
    let labels = |rows: &VecModel<CameraRow>| -> Vec<String> {
        (0..rows.row_count())
            .filter_map(|i| rows.row_data(i))
            .map(|r| r.label.to_string())
            .collect()
    };
    assert_eq!(
        labels(&rows),
        ["Back", "Input 1", "Input 2", "Standard", "Picture"]
    );
    assert_eq!(rows.row_data(1).map(|r| r.active), Some(true));
    assert_eq!(
        osd.over_video(),
        Some(Rect {
            x: 620,
            y: 0,
            width: 180,
            height: 5 * 44 + 12
        })
    );
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!((b.get_camera_page(), b.get_camera_row()), (0, 0));

    press(&mut osd, OsdKey::Down);
    press(&mut osd, OsdKey::Ok); // Input 1
    assert!(osd.host().has(&Call::CameraSelectInput(0)));
    press(&mut osd, OsdKey::Next); // turning never changes the input
    press(&mut osd, OsdKey::Next); // Standard
    assert!(!osd.host().has(&Call::CameraCycleStandard(1)));
    press(&mut osd, OsdKey::Right);
    assert!(osd.host().has(&Call::CameraCycleStandard(1)));
    press(&mut osd, OsdKey::Down); // Picture
    press(&mut osd, OsdKey::Ok);
    assert_eq!(labels(&rows), ["Back", "Brightness", "Contrast"]);
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!((b.get_camera_page(), b.get_camera_row()), (1, 1));
    press(&mut osd, OsdKey::Ok); // start turning Brightness
    assert!(osd.ui.global::<Bridge<'_>>().get_camera_editing());
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Up);
    press(&mut osd, OsdKey::Left);
    assert_eq!(osd.host().count(&Call::CameraAdjustLevel(0, 1)), 2);
    assert_eq!(osd.host().count(&Call::CameraAdjustLevel(0, -1)), 1);
    press(&mut osd, OsdKey::Back); // stop turning
    assert!(!osd.ui.global::<Bridge<'_>>().get_camera_editing());
    press(&mut osd, OsdKey::Back); // the menu, the ring on Picture
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!((b.get_camera_page(), b.get_camera_row()), (0, 4));
    press(&mut osd, OsdKey::Back); // out
    assert_eq!(screen(&osd), VIDEO);
    assert!(osd.host().has(&Call::SetCameraRunning(false)));
}

#[test]
fn the_camera_column_hides_and_comes_back() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    advance(&mut osd, CAMERA_PANEL_MS);
    tick(&mut osd);
    assert_eq!(osd.over_video(), None);
    press(&mut osd, OsdKey::Down); // only brings the column back
    assert!(osd.over_video().is_some());
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_camera_row(), 0);
    // A tap on the picture hides it; a touch while hidden only brings it
    // back, and that tap reaches nothing.
    osd.ui.global::<Bridge<'_>>().invoke_camera_picture();
    tick(&mut osd);
    assert_eq!(osd.over_video(), None);
    osd.pointer(100, 100, true);
    tick(&mut osd);
    assert!(osd.st.touch_swallow);
    osd.pointer(100, 100, false);
    tick(&mut osd);
    assert!(osd.over_video().is_some());
    assert_eq!(screen(&osd), CAMERA);
    // Hidden, Back leaves.
    advance(&mut osd, CAMERA_PANEL_MS);
    tick(&mut osd);
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), VIDEO);
}

#[test]
fn the_camera_key_switches_from_anywhere_without_the_column() {
    let mut osd = osd(with_camera());
    goto(&mut osd, SETTINGS);
    osd.host_mut().camera_request = CameraRequest::Toggle;
    osd.camera_requests();
    assert_eq!(screen(&osd), CAMERA);
    assert!(osd.host().has(&Call::SetCameraRunning(true)));
    tick(&mut osd);
    assert_eq!(osd.over_video(), None);
    let stops = osd.host().count(&Call::SetCameraRunning(false));
    osd.host_mut().camera_request = CameraRequest::Toggle;
    osd.camera_requests();
    assert_eq!(screen(&osd), SETTINGS);
    // Stopped at once, not only when the screens are next ticked.
    assert_eq!(osd.host().count(&Call::SetCameraRunning(false)), stops + 1);
    tick(&mut osd);
    osd.host_mut().camera_request = CameraRequest::Off;
    osd.camera_requests();
    assert_eq!(screen(&osd), SETTINGS);
}

#[test]
fn entering_the_camera_view_holds_the_plane_until_the_picture_is_up() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    osd.ui.global::<Bridge<'_>>().set_screen(CAMERA);
    let mut sink = Sink::default();
    assert!(!osd.tick(false, &mut sink)); // drawn, not pushed
    assert!(sink.0.is_empty());
    assert!(osd.st.held);
    osd.release_held();
    assert!(osd.tick(false, &mut sink));
    assert_eq!(sink.0.len(), 1);
    // Without a release, the hold ends on its own.
    goto(&mut osd, VIDEO);
    osd.ui.global::<Bridge<'_>>().set_screen(CAMERA);
    assert!(!osd.tick(false, &mut sink));
    advance(&mut osd, HOLD_MAX_MS);
    assert!(osd.tick(false, &mut sink));
}

#[test]
fn a_camera_that_fails_goes_back_to_video_saying_why() {
    let mut osd = osd(with_camera());
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    osd.host_mut().camera_failure = Some("No signal on /dev/video1".into());
    tick(&mut osd);
    assert_eq!(screen(&osd), VIDEO);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_camera_error().as_str(),
        "No signal on /dev/video1"
    );
}

// ── bluetooth ────────────────────────────────────────────────────────────

fn device(id: &str, name: &str) -> BtDevice {
    BtDevice {
        id: id.into(),
        name: name.into(),
        detail: String::new(),
        connected: false,
    }
}

#[test]
fn device_rows_are_synced_in_place_by_id() {
    let mut host = TestHost::new();
    host.bt_paired = vec![device("/a", "Keyboard"), device("/b", "Remote")];
    host.bt_found = vec![device("/c", "Zo\u{EB} \u{1F4F1}")];
    let mut osd = osd(host);
    let paired = osd.st.bt_paired.clone();
    let found = osd.st.bt_found.clone();
    assert_eq!(paired.row_count(), 2);
    assert_eq!(
        found.row_data(0).map(|r| r.name.to_string()),
        Some("Zoe".into())
    );
    let host = osd.host_mut();
    host.bt_paired[1].detail = "Connected".into();
    host.bt_paired[1].connected = true;
    host.bt_gen += 1;
    tick(&mut osd);
    let row = paired.row_data(1).expect("row 1");
    assert_eq!(row.detail.as_str(), "Connected");
    assert!(row.connected);
    assert!(Rc::ptr_eq(&paired, &osd.st.bt_paired));

    // The ring on a device that goes away.
    goto(&mut osd, BLUETOOTH);
    for _ in 0..3 {
        press(&mut osd, OsdKey::Down);
    }
    assert_eq!(ring(&osd), "paired:/a");
    let host = osd.host_mut();
    host.bt_paired.remove(0);
    host.bt_gen += 1;
    tick(&mut osd);
    assert_eq!(paired.row_count(), 1);
    assert_eq!(
        paired.row_data(0).map(|r| r.id.to_string()),
        Some("/b".into())
    );
    assert_eq!(ring(&osd), "");
    tick(&mut osd);
    assert!(!osd.st.ring_lost);
}

#[test]
fn the_device_screen_follows_its_device() {
    let mut host = TestHost::new();
    host.bt_paired = vec![device("/a", "Keyboard")];
    let mut osd = osd(host);
    goto(&mut osd, BLUETOOTH);
    assert!(osd.host().has(&Call::BtScreenVisible(true)));
    osd.ui.global::<Bridge<'_>>().invoke_bt_open("/a".into());
    goto(&mut osd, BT_DEVICE);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_bt_current().name.as_str(),
        "Keyboard"
    );
    osd.ui
        .global::<Bridge<'_>>()
        .invoke_bt_connect("/a".into(), true);
    tick(&mut osd);
    assert!(osd.host().has(&Call::BtConnect("/a".into(), true)));
    // Forget is asked first, Cancel keeps it.
    osd.ui.global::<Bridge<'_>>().invoke_bt_forget("/a".into());
    tick(&mut osd);
    assert!(!osd.host().has(&Call::BtForget("/a".into())));
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_prompt_title().as_str(),
        "Forget Keyboard?"
    );
    osd.ui.global::<Bridge<'_>>().invoke_prompt_cancel();
    tick(&mut osd);
    assert!(!osd.host().has(&Call::BtForget("/a".into())));
    osd.ui.global::<Bridge<'_>>().invoke_bt_forget("/a".into());
    tick(&mut osd);
    osd.ui.global::<Bridge<'_>>().invoke_prompt_accept();
    tick(&mut osd);
    assert!(osd.host().has(&Call::BtForget("/a".into())));
    assert_eq!(screen(&osd), BLUETOOTH);
    osd.ui.global::<Bridge<'_>>().invoke_bt_scan(true);
    tick(&mut osd);
    assert!(osd.host().has(&Call::BtScan(true)));
    osd.hidden();
    assert!(osd.host().has(&Call::BtScreenVisible(false)));
    goto(&mut osd, 3);
    assert_eq!(osd.host().count(&Call::BtScreenVisible(false)), 2);
}

#[test]
fn hidden_drops_the_queued_keys() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    osd.key(OsdKey::Home, None, 1);
    osd.hidden();
    tick(&mut osd);
    assert_eq!(screen(&osd), SETTINGS);
}

// ── devices ──────────────────────────────────────────────────────────────

fn phone(id: &str, name: &str, detail: &str, active: bool) -> KnownDevice {
    KnownDevice {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        active,
        nearby: detail.starts_with("Nearby"),
    }
}

/// Three phones, in the host's order: the connected one, one nearby, one
/// away -- the last never said its name.
fn with_phones() -> TestHost {
    let mut host = TestHost::new();
    host.devices = vec![
        phone("a", "Alex\u{2019}s iPhone", "Connected - CarPlay", true),
        phone("b", "Pixel", "Nearby - Android Auto", false),
        phone("c", "", "Not here - CarPlay", false),
    ];
    host
}

fn device_names(osd: &Osd<TestHost>) -> Vec<String> {
    let rows = &osd.st.devices;
    (0..rows.row_count())
        .filter_map(|i| rows.row_data(i))
        .map(|r| r.name.to_string())
        .collect()
}

fn device_pick(osd: &Osd<TestHost>) -> String {
    osd.ui.global::<Bridge<'_>>().get_device_pick().to_string()
}

#[test]
fn the_devices_screen_lists_the_phones_in_the_hosts_order_and_a_knob_reaches_each() {
    let mut osd = osd(with_phones());
    assert_eq!(device_names(&osd), ["Alex's iPhone", "Pixel", "Phone"]);
    let rows = osd.st.devices.clone();
    assert_eq!(
        rows.row_data(1).map(|r| r.detail.to_string()),
        Some("Nearby - Android Auto".into())
    );
    assert_eq!(rows.row_data(0).map(|r| r.active), Some(true));
    assert_eq!(rows.row_data(1).map(|r| r.nearby), Some(true));
    assert_eq!(rows.row_data(2).map(|r| r.nearby), Some(false));
    // The tile and the Connection row: how many, and the one in session.
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_phones_summary().as_str(), "3 known");
    assert_eq!(b.get_active_phone().as_str(), "Alex's iPhone");
    // Connection > Phones by the knob: Back, Phones.
    goto(&mut osd, CONNECTION);
    for _ in 0..2 {
        press(&mut osd, OsdKey::Next);
    }
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEVICES);
    // Back on top, then the phones; the ends wrap.
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "device:a");
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "device:b");
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "device:c");
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Prev);
    assert_eq!(ring(&osd), "device:c");
    // A press opens the choice on Connect; a turn walks Forget, Cancel and
    // stops; Back closes it.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd), (6, 0));
    assert_eq!(device_pick(&osd), "c");
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(pick(&osd), (6, 2));
    press(&mut osd, OsdKey::Back);
    assert_eq!(pick(&osd).0, 0);
    assert_eq!(device_pick(&osd), "");
    assert_eq!(screen(&osd), DEVICES);
    // Open, Connect: the loop is asked to wake the phone.
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::DeviceConnect("c".into())));
    assert_eq!(pick(&osd).0, 0);
    // Cancel asks for nothing.
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(osd.host().count(&Call::DeviceConnect("c".into())), 1);
    assert!(!osd.host().has(&Call::DeviceForget("c".into())));
    // Back from the screen: Settings.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), CONNECTION);
}

#[test]
fn forget_asks_first_and_the_connected_phone_offers_stop() {
    let mut osd = osd(with_phones());
    goto(&mut osd, DEVICES);
    press(&mut osd, OsdKey::Down);
    press(&mut osd, OsdKey::Down);
    assert_eq!(ring(&osd), "device:a");
    // The connected phone's row: Stop, Forget, Cancel -- opening on Cancel,
    // and a turn past the end stays there.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd), (6, 2));
    press(&mut osd, OsdKey::Right);
    assert_eq!(pick(&osd), (6, 2));
    press(&mut osd, OsdKey::Left);
    press(&mut osd, OsdKey::Left);
    assert_eq!(pick(&osd), (6, 0));
    // Stop: at once, no question (nothing is lost; Connect brings it back).
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::DeviceStop("a".into())));
    assert!(!osd.host().has(&Call::DeviceConnect("a".into())));
    assert_eq!(pick(&osd).0, 0);
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Left);
    assert_eq!(pick(&osd), (6, 1));
    press(&mut osd, OsdKey::Ok); // Forget: asked first
    assert_eq!(pick(&osd).0, 0);
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_prompt_title().as_str(),
        "Forget Alex's iPhone?"
    );
    assert_eq!(
        osd.ui
            .global::<Bridge<'_>>()
            .get_prompt_accept_label()
            .as_str(),
        "Forget"
    );
    // As for Power: the ring starts on Cancel, and Forget is red.
    assert_eq!(prompt_focus(&osd), 1);
    assert!(osd.ui.global::<Bridge<'_>>().get_prompt_danger());
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 0);
    assert!(!osd.host().has(&Call::DeviceForget("a".into())));
    assert_eq!(device_names(&osd).len(), 3);
    // The dialog closed: the screen is made again, the ring back on the
    // phone's row.
    assert_eq!(ring(&osd), "device:a");
    // Asked again and answered: the phone goes.
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Left);
    assert_eq!(pick(&osd), (6, 1));
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Right); // from Cancel to Forget
    assert_eq!(prompt_focus(&osd), 0);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::DeviceForget("a".into())));
    assert_eq!(prompt_kind(&osd), 0);
    assert_eq!(device_names(&osd), ["Pixel", "Phone"]);
    // Its row is gone: the ring goes to the first stop.
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Down);
    assert_eq!(ring(&osd), "device:b");
}

#[test]
fn a_phone_is_picked_by_touch_too() {
    let mut osd = osd(with_phones());
    goto(&mut osd, CONNECTION);
    goto(&mut osd, DEVICES);
    // The bar, then the phones from y 64, 144 and 224; the options of a
    // choosing row end 12 px before its right edge: 120 px each, 8 px
    // apart.
    let tap = |osd: &mut Osd<TestHost>, x: i32, y: i32| {
        osd.pointer(x, y, true);
        osd.pointer(x, y, false);
        tick(osd);
    };
    tap(&mut osd, 300, 180); // Pixel
    assert_eq!(pick(&osd), (6, 0));
    assert_eq!(device_pick(&osd), "b");
    assert_eq!(ring(&osd), ""); // touch never shows a ring
    tap(&mut osd, 720, 180); // Cancel
    assert_eq!(pick(&osd).0, 0);
    assert!(
        !osd.host()
            .calls
            .iter()
            .any(|c| matches!(c, Call::DeviceConnect(_) | Call::DeviceForget(_)))
    );
    tap(&mut osd, 300, 180);
    tap(&mut osd, 464, 180); // Connect
    assert!(osd.host().has(&Call::DeviceConnect("b".into())));
    assert_eq!(pick(&osd).0, 0);
    tap(&mut osd, 300, 180);
    tap(&mut osd, 592, 180); // Forget: asked
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_prompt_title().as_str(),
        "Forget Pixel?"
    );
    osd.ui.global::<Bridge<'_>>().invoke_prompt_accept();
    tick(&mut osd);
    assert!(osd.host().has(&Call::DeviceForget("b".into())));
    assert_eq!(device_names(&osd), ["Alex's iPhone", "Phone"]);
    // The connected phone's row: Stop, Forget, Cancel.
    tap(&mut osd, 300, 100);
    assert_eq!(pick(&osd), (6, 2));
    tap(&mut osd, 592, 100); // Forget, in the middle
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_prompt_title().as_str(),
        "Forget Alex's iPhone?"
    );
    osd.ui.global::<Bridge<'_>>().invoke_prompt_cancel();
    tick(&mut osd);
    assert!(!osd.host().has(&Call::DeviceForget("a".into())));
    // Back, the bar's key.
    tap(&mut osd, 32, 28);
    assert_eq!(screen(&osd), CONNECTION);
}

#[test]
fn an_empty_registry_shows_only_back() {
    let mut osd = osd(TestHost::new());
    assert_eq!(
        osd.ui.global::<Bridge<'_>>().get_phones_summary().as_str(),
        "None yet"
    );
    // Opened from Home (its Phones tile), Back goes Home.
    goto(&mut osd, DEVICES);
    assert_eq!(osd.st.devices.row_count(), 0);
    // The ring has nowhere to go but Back (the "No phones yet" line is no
    // row), and Enter leaves.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), HOME);
    // A phone arriving is listed where the host has it.
    let host = osd.host_mut();
    host.devices
        .push(phone("z", "Zo\u{EB} \u{1F4F1}", "Nearby - CarPlay", false));
    host.devices_gen += 1;
    tick(&mut osd);
    assert_eq!(device_names(&osd), ["Zoe"]);
}

#[test]
fn device_rows_follow_the_hosts_order_in_place_and_a_change_ends_the_choice() {
    let mut osd = osd(with_phones());
    let rows = osd.st.devices.clone();
    goto(&mut osd, DEVICES);
    // An unchanged generation costs no sync; a changed row is updated in
    // place, in the same model.
    let host = osd.host_mut();
    host.devices[1].detail = "Not here - Android Auto".into();
    tick(&mut osd);
    assert_eq!(
        rows.row_data(1).map(|r| r.detail.to_string()),
        Some("Nearby - Android Auto".into())
    );
    osd.host_mut().devices_gen += 1;
    tick(&mut osd);
    assert_eq!(
        rows.row_data(1).map(|r| r.detail.to_string()),
        Some("Not here - Android Auto".into())
    );
    assert!(Rc::ptr_eq(&rows, &osd.st.devices));
    // The ring on the last phone, its choice open: the phone connects and
    // goes to the top -- the choice ends, the ring is put back on Back.
    for _ in 0..4 {
        press(&mut osd, OsdKey::Down);
    }
    assert_eq!(ring(&osd), "device:c");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd), (6, 0));
    let host = osd.host_mut();
    let mut c = host.devices.remove(2);
    c.active = true;
    c.detail = "Connected - CarPlay".into();
    host.devices[0].active = false;
    host.devices[0].detail = "Nearby - CarPlay".into();
    host.devices.insert(0, c);
    host.devices_gen += 1;
    tick(&mut osd);
    assert_eq!(device_names(&osd), ["Phone", "Alex's iPhone", "Pixel"]);
    assert_eq!(rows.row_data(0).map(|r| r.active), Some(true));
    assert_eq!(pick(&osd).0, 0);
    assert_eq!(device_pick(&osd), "");
    assert_eq!(ring(&osd), "");
    tick(&mut osd);
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Down);
    assert_eq!(ring(&osd), "device:c");
    // Left alone, a choice ends on its own; off its screen too.
    press(&mut osd, OsdKey::Ok);
    advance(&mut osd, PICK_MS);
    tick(&mut osd);
    assert_eq!(pick(&osd).0, 0);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 6);
    press(&mut osd, OsdKey::Home);
    assert_eq!(screen(&osd), HOME);
    assert_eq!(pick(&osd).0, 0);
}

// ── now playing and the navigation card ──────────────────────────────────

fn playing(osd: &mut Osd<TestHost>) {
    let now = osd.st.now();
    let host = osd.host_mut();
    host.media = crate::host::Media {
        available: true,
        title: "A Very Long Song Title That Goes On \u{2013} And On".into(),
        artist: "Zo\u{eb} Artist".into(),
        album: "The Album".into(),
        duration_ms: 220_000,
        position_ms: 134_400,
        position_at: now,
        playing: true,
    };
    host.media_gen += 1;
    tick(osd);
}

fn media_text(osd: &Osd<TestHost>) -> (String, String, String, String) {
    let b = osd.ui.global::<Bridge<'_>>();
    (
        b.get_media_title().to_string(),
        b.get_media_artist().to_string(),
        b.get_media_album().to_string(),
        format!("{} / {}", b.get_media_elapsed(), b.get_media_total()),
    )
}

/// The progress bar, in thousandths; -1 none.
fn progress(osd: &Osd<TestHost>) -> i32 {
    (osd.ui.global::<Bridge<'_>>().get_media_progress() * 1000.0).round() as i32
}

#[test]
fn the_home_tile_opens_the_media_page_and_the_knob_reaches_its_keys() {
    let mut osd = osd(TestHost::new());
    assert!(!osd.ui.global::<Bridge<'_>>().get_media_available());
    playing(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_media_available());
    // The tile's bar: 134 s of 220, on Home in steps of five seconds.
    assert_eq!(progress(&osd), 590);
    // The knob: Connect, then Now playing; its press opens the page.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "media");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), MEDIA);
    assert_eq!(
        media_text(&osd),
        (
            "A Very Long Song Title That Goes On - And On".into(),
            "Zoe Artist".into(),
            "The Album".into(),
            "2:14 / 3:40".into()
        )
    );
    assert_eq!(progress(&osd), 609);
    // Back has the ring; then Previous, Play/Pause, Next.
    assert_eq!(ring(&osd), "back");
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    use crate::host::MediaKey;
    let keys: Vec<_> = osd
        .host()
        .calls
        .iter()
        .filter_map(|c| match c {
            Call::MediaKey(k) => Some(*k),
            _ => None,
        })
        .collect();
    assert_eq!(
        keys,
        [MediaKey::Previous, MediaKey::PlayPause, MediaKey::Next]
    );
    // Back from the page is Home, the ring on its tile.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), HOME);
    assert_eq!(ring(&osd), "media");
}

#[test]
fn the_media_page_by_touch_and_its_running_position() {
    let mut osd = osd(TestHost::new());
    playing(&mut osd);
    // The Now playing tile: top right, beside Connect.
    osd.pointer(600, 160, true);
    osd.pointer(600, 160, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), MEDIA);
    assert_eq!(media_text(&osd).3, "2:14 / 3:40");
    // The line moves on once a second, and the loop is told when.
    let due = osd.next_due().expect("a second to come");
    assert!(due.as_millis() <= 600, "{due:?}");
    advance(&mut osd, 700);
    tick(&mut osd);
    assert_eq!(media_text(&osd).3, "2:15 / 3:40");
    tick(&mut osd);
    advance(&mut osd, 500);
    let mut sink = Sink::default();
    assert!(!osd.tick(false, &mut sink), "the same second draws nothing");
    // The three keys share the rest of the page under the text.
    for (x, key) in [
        (136, crate::host::MediaKey::Previous),
        (400, crate::host::MediaKey::PlayPause),
        (664, crate::host::MediaKey::Next),
    ] {
        osd.pointer(x, 350, true);
        osd.pointer(x, 350, false);
        tick(&mut osd);
        assert_eq!(osd.host().calls.last(), Some(&Call::MediaKey(key)));
    }
    // Paused: Play is offered and the position stands.
    let host = osd.host_mut();
    host.media.playing = false;
    host.media_gen += 1;
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_media_playing());
    advance(&mut osd, 10_000);
    tick(&mut osd);
    assert_eq!(media_text(&osd).3, "2:14 / 3:40");
    assert_eq!(osd.next_due(), None);
    // The session went: the page stays, saying so; the row on Home goes.
    let host = osd.host_mut();
    host.media = crate::host::Media::default();
    host.media_gen += 1;
    tick(&mut osd);
    assert_eq!(
        media_text(&osd),
        (String::new(), String::new(), String::new(), " / ".into())
    );
    assert_eq!(progress(&osd), -1000);
    assert!(!osd.ui.global::<Bridge<'_>>().get_media_available());
}

#[test]
fn the_album_art_is_taken_once_and_shown_beside_the_words() {
    use crate::host::Art;
    let mut osd = osd(TestHost::new());
    playing(&mut osd);
    goto(&mut osd, MEDIA);
    assert!(!osd.ui.global::<Bridge<'_>>().get_media_art_shown());
    let rgb: Vec<u8> = (0..160 * 120 * 3).map(|i| (i % 251) as u8).collect();
    osd.host_mut().art = Some(Art::from_rgb(160, 120, &rgb));
    tick(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(b.get_media_art_shown());
    let size = b.get_media_art().size();
    assert_eq!((size.width, size.height), (160, 120));
    assert!(osd.host().art.is_none(), "taken, not asked again");
    // The position line moves on; the art stays as it was set.
    advance(&mut osd, 1000);
    tick(&mut osd);
    assert_eq!(media_text(&osd).3, "2:15 / 3:40");
    assert!(osd.ui.global::<Bridge<'_>>().get_media_art_shown());
    // No art: the words take the width again.
    osd.host_mut().art = Some(Art::default());
    tick(&mut osd);
    let b = osd.ui.global::<Bridge<'_>>();
    assert!(!b.get_media_art_shown());
    let size = b.get_media_art().size();
    assert_eq!((size.width, size.height), (0, 0));
    // Pixels that do not fill the size are no art.
    assert!(Art::from_rgb(2, 2, &[0; 3]).is_none());
    assert!(Art::from_rgb(0, 0, &[]).is_none());
    assert_eq!(Art::from_rgb(1, 1, &[1, 2, 3]).size(), (1, 1));
}

#[test]
fn the_now_playing_tile_going_puts_the_ring_back() {
    let mut osd = osd(TestHost::new());
    playing(&mut osd);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "media");
    let host = osd.host_mut();
    host.media.available = false;
    host.media_gen += 1;
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(ring(&osd), "connect");
    press(&mut osd, OsdKey::Ok); // Connect a phone: the Phones screen
    assert_eq!(screen(&osd), DEVICES);
}

#[test]
fn positions_read_as_a_player_shows_them() {
    let mut m = crate::host::Media::default();
    assert_eq!(media::clock_text(59), "0:59");
    assert_eq!(media::clock_text(3725), "1:02:05");
    assert_eq!(media::clock_text(3600), "1:00:00");
    m.available = true;
    m.playing = true;
    m.position_ms = 1000;
    m.position_at = 100;
    m.duration_ms = 1500;
    assert_eq!(media::position(&m, 300), 1200);
    assert_eq!(media::position(&m, 9000), 1500);
}

fn guiding(osd: &mut Osd<TestHost>) {
    let host = osd.host_mut();
    host.nav = crate::host::NavCard {
        active: true,
        arrow: crate::host::NavArrow::Left,
        maneuver: "Turn left".into(),
        distance: "350 m".into(),
        road: "Stra\u{df}e".into(),
        eta: "14:32".into(),
        eta_note: "arrival".into(),
        then: crate::host::NavArrow::None,
    };
    host.nav_gen += 1;
}

fn card(osd: &Osd<TestHost>) -> bool {
    osd.ui.global::<Bridge<'_>>().get_nav_card()
}

#[test]
fn the_card_shows_for_thirty_seconds_after_each_update() {
    let mut osd = osd(TestHost::new());
    assert!(!card(&osd));
    guiding(&mut osd);
    let mut sink = Sink::default();
    assert!(osd.tick(false, &mut sink));
    assert!(card(&osd));
    assert_eq!(sink.0, [(0, H)], "the screens move down under it");
    let b = osd.ui.global::<Bridge<'_>>();
    assert_eq!(b.get_nav_maneuver().as_str(), "Turn left");
    assert_eq!(b.get_nav_distance().as_str(), "350 m");
    assert_eq!(b.get_nav_road().as_str(), "Strasse");
    assert_eq!(b.get_nav_eta().as_str(), "14:32");
    assert_eq!(b.get_nav_eta_note().as_str(), "arrival");
    assert_eq!(b.get_nav_arrow(), 3);
    // On the screens it is part of them, no window.
    assert_eq!(osd.over_video(), None);
    // (The clock under the skew runs on too: a margin of 100 ms.)
    advance(&mut osd, NAV_CARD_MS - 100);
    tick(&mut osd);
    assert!(card(&osd));
    let due = osd.next_due().expect("the card's end");
    assert!(due.as_millis() <= 100, "{due:?}");
    advance(&mut osd, 100);
    tick(&mut osd);
    assert!(!card(&osd));
    assert_eq!(osd.next_due(), None);
    // Each update keeps it up for another thirty seconds.
    guiding(&mut osd);
    tick(&mut osd);
    advance(&mut osd, NAV_CARD_MS / 2);
    osd.host_mut().nav_gen += 1;
    tick(&mut osd);
    advance(&mut osd, NAV_CARD_MS - 100);
    tick(&mut osd);
    assert!(card(&osd));
    // Guidance stopping hides it at once.
    osd.host_mut().nav.active = false;
    osd.host_mut().nav_gen += 1;
    tick(&mut osd);
    assert!(!card(&osd));
}

#[test]
fn the_card_never_covers_the_phone_and_is_the_window_over_the_camera() {
    let mut osd = osd(with_camera());
    guiding(&mut osd);
    tick(&mut osd);
    assert!(card(&osd));
    // The phone's video in front: only a window shows, never the card.
    osd.hidden();
    osd.tick(true, &mut Sink::default());
    assert!(!card(&osd));
    assert_eq!(osd.over_video(), None);
    osd.invalidate();
    tick(&mut osd);
    assert!(card(&osd));
    // A dialog takes the whole screen.
    bt_question(&mut osd);
    assert!(!card(&osd));
    osd.host_mut().bt_prompt = Prompt::default();
    osd.host_mut().bt_gen += 1;
    tick(&mut osd);
    assert!(card(&osd));

    // The camera view: the column first, then the card as the window.
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    let over = |osd: &mut Osd<TestHost>| osd.tick(true, &mut Sink::default());
    over(&mut osd);
    assert!(!card(&osd));
    assert_eq!(osd.over_video().map(|r| r.x), Some(620));
    advance(&mut osd, CAMERA_PANEL_MS);
    over(&mut osd);
    assert!(card(&osd));
    let band = Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 88,
    };
    assert_eq!(osd.over_video(), Some(band));
    // A volume change takes the window for its moment, then the card is back.
    osd.host_mut().volume_gen += 1;
    over(&mut osd);
    let bar = osd.over_video().expect("the bar");
    assert_eq!((bar.width, bar.height), (180, 48));
    advance(&mut osd, VOLUME_BAR_MS);
    over(&mut osd);
    assert_eq!(osd.over_video(), Some(band));
    // And it goes with the guidance.
    advance(&mut osd, NAV_CARD_MS);
    over(&mut osd);
    assert_eq!(osd.over_video(), None);
}

// ── Settings > Audio ─────────────────────────────────────────────────────

/// A text property of the Bridge, as a String.
macro_rules! prop {
    ($osd:expr, $get:ident) => {
        $osd.ui.global::<Bridge<'_>>().$get().to_string()
    };
}

fn with_outputs() -> TestHost {
    let mut host = TestHost::new();
    host.outputs = vec![
        AudioOutput {
            device: "hw:0,0".into(),
            label: "sun4i-codec".into(),
            active: false,
        },
        AudioOutput {
            device: "hw:CARD=Device,DEV=0".into(),
            label: "USB Audio Device".into(),
            active: false,
        },
    ];
    host
}

#[test]
fn the_audio_row_opens_the_stream_levels_which_turn_live_in_tens() {
    let mut osd = osd(with_outputs());
    goto(&mut osd, SETTINGS);
    // By the knob: Back, Connection, Audio.
    for _ in 0..3 {
        press(&mut osd, OsdKey::Next);
    }
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), AUDIO);
    assert_eq!(prop!(osd, get_music_label), "100%");
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_music_level(), 100);
    // Music: a turn down is 90 %, applied (persisted) at once.
    pick_press(&mut osd, 7);
    assert_eq!(pick(&osd).0, 7);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(
        osd.host().persisted("audio.music-level"),
        Some(&toml::Value::Integer(90))
    );
    assert_eq!(prop!(osd, get_music_label), "90%");
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_music_level(), 90);
    // It stops at the top, and Up is more.
    for _ in 0..3 {
        press(&mut osd, OsdKey::Up);
    }
    assert_eq!(osd.host().settings.audio.music_level, 100);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 0);
    // Calls down to nothing: Off.
    pick_press(&mut osd, 10);
    for _ in 0..12 {
        press(&mut osd, OsdKey::Down);
    }
    assert_eq!(osd.host().settings.audio.call_level, 0);
    assert_eq!(prop!(osd, get_call_label), "Off");
    press(&mut osd, OsdKey::Back);
    assert_eq!(pick(&osd).0, 0);
    // - / + by touch on Navigation.
    pick_press(&mut osd, 8);
    osd.ui.global::<Bridge<'_>>().invoke_pick_step(-1);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_navigation_label), "90%");
    // Off its screen the pick ends.
    goto(&mut osd, SETTINGS);
    assert_eq!(pick(&osd).0, 0);
}

#[test]
fn the_map_region_steps_through_the_regions_and_keeps_one_that_works() {
    use crate::host::{MapRegion, RegionState};
    let region = |dir: &str, name: &str, state| MapRegion {
        dir: dir.into(),
        name: name.into(),
        state,
        current: false,
    };
    let mut host = TestHost::new();
    host.map_regions = vec![
        region("/maps/hungary", "Hungary", RegionState::Ready),
        region("/maps/luxembourg", "Luxembourg", RegionState::Ready),
        region("/maps/austria", "Austria", RegionState::NeedsNewer),
    ];
    host.persist("map.dir", toml::Value::String("/maps/hungary".into()))
        .unwrap();
    host.calls.clear();
    let mut osd = osd(host);
    goto(&mut osd, SETTINGS);
    assert_eq!(prop!(osd, get_region_label), "Hungary");
    goto(&mut osd, MAP_SETTINGS);
    assert_eq!(prop!(osd, get_voice_label), "English");
    assert_eq!(prop!(osd, get_map_hint), "");
    pick_press(&mut osd, 17);
    assert_eq!(pick(&osd), (17, 0));
    assert_eq!(prop!(osd, get_pick_value), "Hungary");
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next); // stops at the end
    assert_eq!(prop!(osd, get_pick_value), "Austria · Needs a newer LEHU");
    // One for a newer LEHU is not taken: the one shown stays.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 0);
    assert!(osd.host().persisted("map.dir").is_none());
    // Another that works is, the map opening on its own start.
    pick_press(&mut osd, 17);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.dir"),
        Some(&toml::Value::String("/maps/luxembourg".into()))
    );
    assert_eq!(
        osd.host().persisted("map.zoom"),
        Some(&toml::Value::Integer(0))
    );
    assert_eq!(prop!(osd, get_region_label), "Luxembourg");
    // A check that found it damaged: said at once, on its row and on
    // Settings.
    osd.host_mut().map_regions[1].state = RegionState::Damaged;
    osd.host_mut().map_regions_gen += 1;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_region_label), "Luxembourg · Damaged");
    // No voice, then no region at all: a hint says what to copy.
    osd.host_mut().map_voice = false;
    goto(&mut osd, SETTINGS);
    goto(&mut osd, MAP_SETTINGS);
    assert_eq!(prop!(osd, get_voice_label), "Not installed");
    assert!(prop!(osd, get_map_hint).contains("voice"));
    osd.host_mut().map_regions.clear();
    goto(&mut osd, SETTINGS);
    assert_eq!(prop!(osd, get_region_label), "None");
    goto(&mut osd, MAP_SETTINGS);
    assert!(prop!(osd, get_map_hint).contains("LEHU-MAPS"));
    pick_press(&mut osd, 17);
    assert_eq!(pick(&osd).0, 0);
}

#[test]
fn the_output_steps_through_the_cards_and_is_taken_with_enter() {
    let mut osd = osd(with_outputs());
    // Listed at the first look, for the Settings row.
    assert_eq!(osd.host().count(&Call::AudioOutputs), 1);
    assert_eq!(prop!(osd, get_output_label), "sun4i-codec");
    goto(&mut osd, AUDIO);
    assert_eq!(osd.host().count(&Call::AudioOutputs), 2);
    pick_press(&mut osd, 11);
    assert_eq!(pick(&osd), (11, 0));
    assert_eq!(prop!(osd, get_pick_value), "sun4i-codec");
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next); // stops at the end
    assert_eq!(pick(&osd), (11, 1));
    assert_eq!(prop!(osd, get_pick_value), "USB Audio Device");
    // Back leaves it as it was.
    press(&mut osd, OsdKey::Back);
    assert!(osd.host().persisted("audio.device").is_none());
    // Enter takes it (the program follows at once), the microphone where
    // it was.
    pick_press(&mut osd, 11);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("audio.device"),
        Some(&toml::Value::String("hw:CARD=Device,DEV=0".into()))
    );
    assert_eq!(
        osd.host().persisted("audio.mic-device"),
        Some(&toml::Value::String("hw:0,0".into()))
    );
    assert_eq!(prop!(osd, get_output_label), "USB Audio Device");
    // Taking the one in use writes nothing.
    let calls = osd.host().calls.len();
    pick_press(&mut osd, 11);
    assert_eq!(pick(&osd), (11, 1));
    press(&mut osd, OsdKey::Ok);
    assert_eq!(osd.host().calls.len(), calls);
    // No cards: nothing to step through.
    osd.host_mut().outputs.clear();
    goto(&mut osd, SETTINGS);
    goto(&mut osd, AUDIO);
    pick_press(&mut osd, 11);
    assert_eq!(pick(&osd).0, 0);
    // The card it names is gone: said so, never the raw PCM name.
    assert_eq!(prop!(osd, get_output_label), "Not found");
}

#[test]
fn the_settings_row_names_the_card_even_before_the_audio_page() {
    let mut host = with_outputs();
    // The setting names the card by number, the list by its id.
    host.outputs[0].device = "hw:CARD=Codec,DEV=0".into();
    let mut screens = osd(host);
    assert_eq!(prop!(screens, get_output_label), "Not found");
    // The program's list matches it by number: Settings looks again.
    screens.host_mut().outputs[0].device = "hw:0,0".into();
    goto(&mut screens, SETTINGS);
    assert_eq!(prop!(screens, get_output_label), "sun4i-codec");
    // No setting at all: the system's default.
    let mut host = with_outputs();
    host.settings.audio.device = String::new();
    host.outputs.clear();
    let fresh = osd(host);
    assert_eq!(prop!(fresh, get_output_label), "Default");
}

// ── the access point ─────────────────────────────────────────────────────

/// The band and width as the options shown taken (-1 none), the channel,
/// the country and the status.
fn ap_labels(osd: &Osd<TestHost>) -> [String; 5] {
    let b = osd.ui.global::<Bridge<'_>>();
    [
        b.get_ap_band_choice().to_string(),
        b.get_ap_width_choice().to_string(),
        prop!(osd, get_ap_channel_label),
        prop!(osd, get_ap_country_label),
        prop!(osd, get_ap_status),
    ]
}

fn radio(band: lehu_wifi::Band, channel: u32, width: u32, country: &str) -> lehu_wifi::Radio {
    lehu_wifi::Radio {
        band,
        channel,
        width,
        country: country.into(),
    }
}

#[test]
fn the_access_point_page_picks_the_radio_and_says_how_it_went() {
    use lehu_wifi::Band;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, 3);
    // By the knob: Back, Access point.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), ACCESS_POINT);
    assert_eq!(ap_labels(&osd), ["0", "0", "6", "Not set", ""]);
    assert!(!osd.ui.global::<Bridge<'_>>().get_ap_five());
    // 5 GHz without a country: said, nothing written.
    pick_press(&mut osd, 12);
    assert_eq!(pick(&osd), (12, 0));
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(ap_labels(&osd)[4], "5 GHz needs the country");
    assert!(
        !osd.host()
            .calls
            .iter()
            .any(|c| matches!(c, Call::ConfigureRadio(_)))
    );
    // The country, stepped to DE.
    pick_press(&mut osd, 15);
    assert_eq!(prop!(osd, get_pick_value), "AT");
    for _ in 0..10 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(prop!(osd, get_pick_value), "DE");
    press(&mut osd, OsdKey::Ok);
    // "Restarting..." is drawn first; the write is the next tick's.
    assert_eq!(ap_labels(&osd)[4], "Restarting...");
    assert!(
        !osd.host()
            .calls
            .iter()
            .any(|c| matches!(c, Call::ConfigureRadio(_)))
    );
    tick(&mut osd);
    assert!(
        osd.host()
            .has(&Call::ConfigureRadio(radio(Band::G2, 6, 20, "DE")))
    );
    assert_eq!(ap_labels(&osd), ["0", "0", "6", "DE", "Restarted"]);
    // Now 5 GHz: the channel moves to 36 with it.
    pick_press(&mut osd, 12);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert!(
        osd.host()
            .has(&Call::ConfigureRadio(radio(Band::G5, 36, 20, "DE")))
    );
    assert!(osd.ui.global::<Bridge<'_>>().get_ap_five());
    // 80 MHz by a tap on its option.
    pick_press(&mut osd, 13);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(2);
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(ap_labels(&osd)[1], "2");
    // Only the channels allowed: DE has 36 to 48.
    pick_press(&mut osd, 14);
    assert_eq!(prop!(osd, get_pick_value), "36");
    for _ in 0..9 {
        press(&mut osd, OsdKey::Up);
    }
    assert_eq!(prop!(osd, get_pick_value), "48");
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(osd.host().ap, Some(radio(Band::G5, 48, 80, "DE")));
    assert_eq!(ap_labels(&osd)[2], "48");
    // Not allowed to write: said, the page as it was.
    osd.host_mut().ap_denied = true;
    pick_press(&mut osd, 14);
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(ap_labels(&osd)[4], "Not allowed to change it");
    assert_eq!(ap_labels(&osd)[2], "48");
    // The name too, from the editor over the page.
    edit(&mut osd, 0);
    typed(&mut osd, '2');
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(osd.st.editing, -1);
    assert!(osd.host().has(&Call::ConfigureAccessPoint(
        "LEHU2".into(),
        "lehu1234".into()
    )));
    assert_eq!(ap_labels(&osd)[4], "Not allowed to change it");
    // Saved but not restarted.
    let host = osd.host_mut();
    host.ap_denied = false;
    host.ap_applied = lehu_wifi::Applied::AtBoot;
    pick_press(&mut osd, 14);
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(ap_labels(&osd)[4], "Saved, applies at the next boot");
    // Left and opened again: the status goes.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), 3);
    goto(&mut osd, ACCESS_POINT);
    assert_eq!(ap_labels(&osd)[4], "");
}

#[test]
fn an_access_point_without_its_config_says_so_and_picks_nothing() {
    let mut host = TestHost::new();
    host.ap = None;
    let mut osd = osd(host);
    goto(&mut osd, ACCESS_POINT);
    assert_eq!(
        ap_labels(&osd),
        ["-1", "-1", "", "", "No access point config"]
    );
    for row in 12..=15 {
        pick_press(&mut osd, row);
        assert_eq!(pick(&osd).0, 0);
    }
}

// ── the link speed page ──────────────────────────────────────────────────

fn link_labels(osd: &Osd<TestHost>) -> [String; 6] {
    [
        prop!(osd, get_link_radio),
        prop!(osd, get_link_phone),
        prop!(osd, get_link_signal),
        prop!(osd, get_link_rate),
        prop!(osd, get_link_receiving),
        prop!(osd, get_link_sending),
    ]
}

#[test]
fn the_link_page_samples_once_a_second_only_while_up() {
    let mut host = TestHost::new();
    host.link = lehu_wifi::Link {
        up: true,
        channel: Some(lehu_wifi::Channel {
            mhz: 5180,
            width_mhz: 80,
        }),
        station: Some(lehu_wifi::Station {
            signal_dbm: -58,
            tx_kbps: 433_300,
            rx_kbps: 390_000,
            ..Default::default()
        }),
        stations: 1,
        tx_bytes: 1000,
        rx_bytes: 1000,
    };
    let mut osd = osd(host);
    goto(&mut osd, 3);
    // By the knob: Back, Access point, Link speed.
    for _ in 0..3 {
        press(&mut osd, OsdKey::Next);
    }
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), LINK);
    assert_eq!(osd.host().count(&Call::Link), 1);
    assert_eq!(
        link_labels(&osd),
        [
            "5 GHz, channel 36, 80 MHz",
            "Connected, no session",
            "-58 dBm, good",
            "390 Mbit/s",
            "Measuring...",
            "Measuring...",
        ]
    );
    // Not before the second is up; the loop is told when.
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::Link), 1);
    assert!(osd.next_due().is_some_and(|d| d.as_millis() <= 1000));
    advance(&mut osd, 1000);
    let host = osd.host_mut();
    host.link.tx_bytes += 1_000_000;
    host.link.rx_bytes += 50_000;
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::Link), 2);
    // 8 Mbit over the second, give or take the clock's own steps.
    let [.., receiving, sending] = link_labels(&osd);
    let to: f32 = sending.strip_suffix(" Mbit/s").unwrap().parse().unwrap();
    assert!((7.5..=8.0).contains(&to), "{sending}");
    assert!(
        receiving == "0.4 Mbit/s" || receiving == "0.3 Mbit/s",
        "{receiving}"
    );
    // A wireless session names its phone.
    let host = osd.host_mut();
    host.link_wifi = true;
    host.status = "CarPlay: Alex's iPhone".into();
    advance(&mut osd, 1000);
    tick(&mut osd);
    assert_eq!(link_labels(&osd)[1], "CarPlay: Alex's iPhone");
    // A driver that reports no station (this board's): no signal, no
    // speed, and those lines go; the phone gone, the AP down.
    let host = osd.host_mut();
    host.link_wifi = false;
    host.link.station = None;
    host.link.up = false;
    advance(&mut osd, 1000);
    tick(&mut osd);
    assert_eq!(link_labels(&osd)[..4], ["Not running", "None", "", ""]);
    // Off the page: no more samples, no more wake-ups for it.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), 3);
    advance(&mut osd, 5000);
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::Link), 4);
    assert!(osd.next_due().is_none());
}

// ── the redesign's behaviours ────────────────────────────────────────────

#[test]
fn back_puts_the_ring_on_the_row_that_opened_the_page() {
    let mut host = TestHost::new();
    host.bt_paired = vec![device("/k", "Remote")];
    let mut osd = osd(host);
    // Home: Connect, Phones, Map, Settings -- Settings opens.
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "settings");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), SETTINGS);
    // A page opened forward starts on its back key.
    assert_eq!(ring(&osd), "back");
    // Settings: Back, Connection.
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "connection");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), CONNECTION);
    // Connection: Back, Phones, Wireless.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "wireless");
    press(&mut osd, OsdKey::Ok);
    // Wireless: Back, Access point, Link speed, Bluetooth name, Bluetooth.
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "bluetooth");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), BLUETOOTH);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "paired:/k");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), BT_DEVICE);
    // Back, step by step: each page with the ring where it was left.
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (BLUETOOTH, "paired:/k".into()));
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (WIRELESS, "bluetooth".into()));
    // The bar's back key does the same.
    osd.ui.global::<Bridge<'_>>().invoke_back();
    tick(&mut osd);
    assert_eq!((screen(&osd), ring(&osd)), (CONNECTION, "wireless".into()));
    // Home from deep down: the tile that opened Settings.
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Home);
    assert_eq!((screen(&osd), ring(&osd)), (HOME, "settings".into()));
    // A row that is gone: the first stop instead.
    goto(&mut osd, WIRELESS);
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "bluetooth");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), BLUETOOTH);
    osd.host_mut().bt_available = false;
    osd.host_mut().bt_gen += 1;
    tick(&mut osd);
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (WIRELESS, "back".into()));
    // Touch never shows a ring: nothing is put back for it.
    advance(&mut osd, KEY_RECENT_MS);
    goto(&mut osd, 3);
    osd.ui.global::<Bridge<'_>>().invoke_back();
    tick(&mut osd);
    assert_eq!((screen(&osd), ring(&osd)), (CONNECTION, "".into()));
}

#[test]
fn a_dialog_closing_puts_the_ring_back_on_its_row() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    // Back, Update, Info, Mouse, Power.
    for _ in 0..5 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "power");
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Left); // Power off
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 2);
    press(&mut osd, OsdKey::Ok); // Cancel, ringed from the start
    assert_eq!(prompt_kind(&osd), 0);
    assert_eq!(ring(&osd), "power");
}

#[test]
fn a_level_turned_fast_moves_further_a_detent() {
    let mut osd = osd(with_outputs());
    goto(&mut osd, AUDIO);
    pick_press(&mut osd, 4);
    let volume = |osd: &Osd<TestHost>| osd.host().volume_level;
    assert_eq!(volume(&osd), 60);
    // Slow detents: one step (5 %) each.
    press(&mut osd, OsdKey::Next);
    advance(&mut osd, FAST_DETENT_MS);
    press(&mut osd, OsdKey::Next);
    assert_eq!(volume(&osd), 70);
    // Fast: 20 % a detent -- four of the volume's 5 % steps.
    advance(&mut osd, FAST_DETENT_MS - 40);
    press(&mut osd, OsdKey::Prev); // a new direction is never fast
    assert_eq!(volume(&osd), 65);
    advance(&mut osd, 40);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(volume(&osd), 45);
    advance(&mut osd, 40);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(volume(&osd), 25);
    // Arrows always step once, however fast.
    press(&mut osd, OsdKey::Down);
    press(&mut osd, OsdKey::Down);
    assert_eq!(volume(&osd), 15);
    press(&mut osd, OsdKey::Ok);
    // A stream's level: two of its 10 % steps.
    goto(&mut osd, AUDIO);
    pick_press(&mut osd, 7);
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(osd.host().settings.audio.music_level, 70);
    press(&mut osd, OsdKey::Ok);
    // The buffer and the lists stay one step a detent.
    pick_press(&mut osd, 5);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(osd.host().settings.audio.buffer_ms, 600);
    press(&mut osd, OsdKey::Ok);
    pick_press(&mut osd, 11);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(pick(&osd), (11, 1));
}

#[test]
fn night_picks_the_night_palette_and_auto_follows_the_sun() {
    let mut osd = osd(TestHost::new());
    let night = |osd: &Osd<TestHost>| {
        let b = osd.ui.global::<Bridge<'_>>();
        (b.get_night(), b.get_night_choice())
    };
    // Auto by default: day while the sun is up, night once it is down.
    assert_eq!(night(&osd), (false, 2));
    osd.host_mut().sun_down = true;
    tick(&mut osd);
    assert_eq!(night(&osd), (true, 2));
    osd.host_mut().sun_down = false;
    tick(&mut osd);
    assert_eq!(night(&osd), (false, 2));
    goto(&mut osd, SETTINGS);
    // A tap on Night: taken at once.
    osd.ui.global::<Bridge<'_>>().invoke_pick_press(2);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(1);
    tick(&mut osd);
    assert_eq!(night(&osd), (true, 1));
    assert!(osd.host().has(&Call::NightModeChanged));
    // The whole screen repaints in the other palette.
    let mut sink = Sink::default();
    osd.ui.global::<Bridge<'_>>().invoke_pick_press(2);
    osd.ui.global::<Bridge<'_>>().invoke_pick_option(0);
    assert!(osd.tick(false, &mut sink));
    assert_eq!(night(&osd), (false, 0));
    assert_eq!(sink.0, [(0, H)]);
}

#[test]
fn the_home_tiles_follow_the_session_and_what_plays() {
    let mut osd = osd(TestHost::new());
    // The knob's round of the tiles, from the first one.
    let stops = |osd: &mut Osd<TestHost>| -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..8 {
            press(osd, OsdKey::Next);
            let at = ring(osd);
            if seen.contains(&at) {
                break;
            }
            seen.push(at);
        }
        let first = seen
            .iter()
            .position(|s| s == "resume" || s == "connect")
            .unwrap_or(0);
        seen.rotate_left(first);
        seen
    };
    // No phone: Connect (wide), Phones, Map, Settings.
    assert_eq!(stops(&mut osd), ["connect", "phones", "map", "settings"]);
    // A display that cannot show the map does not offer it.
    osd.host_mut().map_offered = false;
    tick(&mut osd);
    assert_eq!(stops(&mut osd), ["connect", "phones", "settings"]);
    osd.host_mut().map_offered = true;
    tick(&mut osd);
    assert_eq!(
        prop!(osd, get_bt_name),
        "LEHU",
        "the Connect tile names the Bluetooth name"
    );
    // What plays sits beside it.
    playing(&mut osd);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(
        stops(&mut osd),
        ["connect", "media", "phones", "map", "settings"]
    );
    // A session waiting: its tile in Connect's place, the Resume action.
    let host = osd.host_mut();
    host.status = "Android Auto: Pixel 8".into();
    host.backgrounded = true;
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(home_words(&osd).0, "Android Auto");
    assert_eq!(home_words(&osd).1, "Pixel 8");
    assert_eq!(
        stops(&mut osd),
        ["resume", "media", "phones", "map", "settings"]
    );
    advance(&mut osd, KEY_RECENT_MS);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "resume");
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::RequestResume));
    // Nothing plays: the phone's tile alone on its row.
    let host = osd.host_mut();
    host.media.available = false;
    host.media_gen += 1;
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(stops(&mut osd), ["resume", "phones", "map", "settings"]);
    // The Phones tile opens the phones; Back goes Home again.
    advance(&mut osd, KEY_RECENT_MS);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEVICES);
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (HOME, "phones".into()));
}

#[test]
fn the_clock_is_written_only_when_its_minute_changes() {
    let mut host = TestHost::new();
    host.local_time = Some((14 * 60 + 32) * 60_000 + 50_000); // 14:32:50
    let mut osd = osd(host);
    assert_eq!(prop!(osd, get_clock), "14:32");
    // The loop is woken for the next minute, ten seconds on.
    let due = osd.next_due().expect("the next minute");
    assert!((9_000..=10_000).contains(&due.as_millis()), "{due:?}");
    // Within the minute nothing is looked at or drawn.
    advance(&mut osd, 5_000);
    osd.host_mut().local_time = Some((14 * 60 + 32) * 60_000 + 55_000);
    let mut sink = Sink::default();
    assert!(!osd.tick(false, &mut sink));
    assert!(sink.0.is_empty());
    // The minute turns: written, and only the bar's band is drawn.
    advance(&mut osd, 5_000);
    osd.host_mut().local_time = Some((14 * 60 + 33) * 60_000);
    assert!(osd.tick(false, &mut sink));
    assert_eq!(prop!(osd, get_clock), "14:33");
    assert!(
        sink.0.iter().all(|&(y0, y1)| y1 <= 56 && y0 < y1),
        "{:?}",
        sink.0
    );
    // A clock that is not set shows nothing and wakes nobody.
    osd.host_mut().local_time = None;
    advance(&mut osd, 60_000);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_clock), "");
    assert_eq!(osd.next_due(), None);
    // Early morning, as two digits.
    osd.host_mut().local_time = Some((7 * 60 + 5) * 60_000);
    advance(&mut osd, 10_000);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_clock), "07:05");
}

// ── Settings > Update ────────────────────────────────────────────────────

/// A property as it is (`prop!` gives text).
macro_rules! val {
    ($osd:expr, $get:ident) => {
        $osd.ui.global::<Bridge<'_>>().$get()
    };
}

fn set_update(osd: &mut Osd<TestHost>, f: impl FnOnce(&mut crate::host::Update)) {
    let host = osd.host_mut();
    f(&mut host.update);
    host.update_gen += 1;
    tick(osd);
}

fn qr_side(image: slint::Image) -> u32 {
    image.size().width
}

#[test]
fn the_update_row_shows_the_version_or_says_it_cannot() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    assert!(val!(osd, get_update_shown));
    assert_eq!(prop!(osd, get_update_label), "22.0.1-1");
    set_update(&mut osd, |u| u.stage = UpdateStage::Ready);
    assert_eq!(prop!(osd, get_update_label), "Update ready");
    // Another system: the row is there and says so.
    set_update(&mut osd, |u| u.available = false);
    assert_eq!(prop!(osd, get_update_label), "Not available on this system");
    assert!(!val!(osd, get_update_available));
    // No update server: no row.
    set_update(&mut osd, |u| u.shown = false);
    assert!(!val!(osd, get_update_shown));
}

#[test]
fn get_from_phone_serves_the_page_and_shows_its_codes() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    goto(&mut osd, UPDATE);
    assert!(osd.host().has(&Call::UpdateScreens(true)));
    assert!(!osd.host().has(&Call::UpdateServe));
    goto(&mut osd, UPDATE_PHONE);
    assert_eq!(osd.host().count(&Call::UpdateServe), 1);
    // Not served yet: no codes.
    assert_eq!(qr_side(val!(osd, get_update_qr_join)), 0);
    set_update(&mut osd, |u| {
        u.serving = true;
        u.ssid = "LEHU".into();
        u.passphrase = "lehu1234".into();
        u.url = "http://192.168.9.1:8080/".into();
    });
    let side = qr_side(val!(osd, get_update_qr_join));
    assert!((150..=update::QR_MAX).contains(&side), "{side}");
    assert!(qr_side(val!(osd, get_update_qr_page)) > 0);
    assert_eq!(prop!(osd, get_update_url), "http://192.168.9.1:8080/");
    // The transfer, as it arrives.
    set_update(&mut osd, |u| {
        u.stage = UpdateStage::Receiving;
        u.received = 12 << 20;
        u.size = 37 << 20;
    });
    assert_eq!(prop!(osd, get_update_transfer), "12 MB of 37 MB");
    assert!((val!(osd, get_update_progress) - 12.0 / 37.0).abs() < 1e-3);
    // Back: the codes go, the page is told.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), UPDATE);
    assert_eq!(qr_side(val!(osd, get_update_qr_join)), 0);
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), SYSTEM);
    assert!(osd.host().has(&Call::UpdateScreens(false)));
}

#[test]
fn a_checked_update_installs_after_asking() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    goto(&mut osd, UPDATE);
    goto(&mut osd, UPDATE_PHONE);
    set_update(&mut osd, |u| {
        u.stage = UpdateStage::Ready;
        u.new_version = "22.0.1-2".into();
        u.size_kb = 40;
        u.restart = true;
    });
    // Checked while the phone's view shows: on to Install.
    assert_eq!(screen(&osd), UPDATE);
    assert_eq!(prop!(osd, get_update_size), "40 KB");
    assert_eq!(val!(osd, get_update_stage), 3);
    // Back, Get from phone, Install.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "install");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(prop!(osd, get_prompt_title), "Install the update?");
    assert!(prop!(osd, get_prompt_hint).contains("4 minutes"));
    // Asked on Cancel: one press does nothing.
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Ok);
    assert!(!osd.host().has(&Call::UpdateInstall));
    assert_eq!(prompt_kind(&osd), 0);
    // Again, and the accept.
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Left);
    assert_eq!(prompt_focus(&osd), 1);
    press(&mut osd, OsdKey::Right);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::UpdateInstall));
    // Installing: the progress, the rows gone.
    set_update(&mut osd, |u| {
        u.stage = UpdateStage::Installing;
        u.percent = 40;
        u.message = "Receiving the update: 11 of 27 parts".into();
    });
    assert_eq!(val!(osd, get_update_stage), 5);
    assert!((val!(osd, get_update_progress) - 0.4).abs() < 1e-6);
    assert_eq!(prop!(osd, get_update_label), "Installing");
}

#[test]
fn on_the_knob_a_checked_update_lands_on_install() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    goto(&mut osd, UPDATE);
    goto(&mut osd, UPDATE_PHONE);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "back");
    set_update(&mut osd, |u| u.stage = UpdateStage::Ready);
    assert_eq!(screen(&osd), UPDATE);
    assert_eq!(ring(&osd), "install");
    // Installing: the row goes, the ring back on the first stop.
    set_update(&mut osd, |u| u.stage = UpdateStage::Installing);
    tick(&mut osd);
    assert_ne!(ring(&osd), "install");
}

#[test]
fn an_install_keeps_its_progress_on_the_screen() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    goto(&mut osd, UPDATE);
    for stage in [UpdateStage::Installing, UpdateStage::Restarting] {
        set_update(&mut osd, |u| u.stage = stage);
        assert_eq!(screen(&osd), UPDATE);
        // Back, Home, a screen opened: all end up here again.
        press(&mut osd, OsdKey::Back);
        tick(&mut osd);
        assert_eq!(screen(&osd), UPDATE, "{stage:?}");
        goto(&mut osd, HOME);
        tick(&mut osd);
        assert_eq!(screen(&osd), UPDATE, "{stage:?}");
    }
    // From elsewhere too (an install that started while it was shown).
    set_update(&mut osd, |u| u.stage = UpdateStage::Failed);
    goto(&mut osd, SETTINGS);
    assert_eq!(screen(&osd), SETTINGS, "it failed: free again");
    set_update(&mut osd, |u| u.stage = UpdateStage::Installing);
    assert_eq!(screen(&osd), UPDATE);
}

#[test]
fn cancel_update_asks_first_and_only_when_it_is_safe() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    goto(&mut osd, UPDATE);
    let b = |osd: &Osd<TestHost>| osd.ui.global::<Bridge<'_>>().get_update_can_cancel();
    assert!(!b(&osd));
    // Nothing to cancel: nothing asked.
    osd.ui.global::<Bridge<'_>>().invoke_update_cancel();
    tick(&mut osd);
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_prompt_kind(), 0);
    set_update(&mut osd, |u| {
        u.stage = UpdateStage::Ready;
        u.can_cancel = true;
    });
    assert!(b(&osd));
    osd.ui.global::<Bridge<'_>>().invoke_update_cancel();
    tick(&mut osd);
    assert_eq!(prop!(osd, get_prompt_title), "Cancel the update?");
    assert!(!osd.host().has(&Call::UpdateCancel));
    osd.ui.global::<Bridge<'_>>().invoke_prompt_cancel();
    tick(&mut osd);
    assert!(!osd.host().has(&Call::UpdateCancel), "kept");
    osd.ui.global::<Bridge<'_>>().invoke_update_cancel();
    tick(&mut osd);
    osd.ui.global::<Bridge<'_>>().invoke_prompt_accept();
    tick(&mut osd);
    assert!(osd.host().has(&Call::UpdateCancel));
}

#[test]
fn power_is_locked_while_an_update_installs() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SYSTEM);
    for stage in [UpdateStage::Installing, UpdateStage::Restarting] {
        set_update(&mut osd, |u| u.stage = stage);
        pick_press(&mut osd, 3);
        tick(&mut osd);
        assert_eq!(osd.ui.global::<Bridge<'_>>().get_pick(), 0, "{stage:?}");
    }
    // It did not go through: Power is back.
    set_update(&mut osd, |u| u.stage = UpdateStage::Failed);
    goto(&mut osd, SYSTEM);
    pick_press(&mut osd, 3);
    tick(&mut osd);
    assert_eq!(osd.ui.global::<Bridge<'_>>().get_pick(), 3);
}

#[test]
fn the_card_gives_the_qr_codes_the_screen() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    goto(&mut osd, UPDATE);
    guiding(&mut osd);
    tick(&mut osd);
    assert!(card(&osd));
    goto(&mut osd, UPDATE_PHONE);
    tick(&mut osd);
    assert!(!card(&osd));
    goto(&mut osd, UPDATE);
    tick(&mut osd);
    assert!(card(&osd));
}

#[test]
fn the_menu_is_connection_audio_video_map_system() {
    use crate::host::UpdateStage;
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    // Audio and Video follow each other.
    let mut stops = Vec::new();
    for _ in 0..6 {
        press(&mut osd, OsdKey::Next);
        stops.push(ring(&osd));
    }
    assert_eq!(
        stops,
        ["back", "connection", "audio", "video", "map", "system"]
    );
    for (screen_at, parent) in [
        (CONNECTION, SETTINGS),
        (MAP_SETTINGS, SETTINGS),
        (WIRELESS, CONNECTION),
        (SYSTEM, SETTINGS),
        (UPDATE, SYSTEM),
        (INFO, SYSTEM),
    ] {
        goto(&mut osd, screen_at);
        press(&mut osd, OsdKey::Back);
        assert_eq!(screen(&osd), parent, "from {screen_at}");
    }
    // Volume, Night and Power take their keys on their new pages.
    for (at, row) in [(AUDIO, 4), (VIDEO, 2), (SYSTEM, 3)] {
        goto(&mut osd, at);
        pick_press(&mut osd, row);
        tick(&mut osd);
        assert_eq!(pick(&osd).0, row, "on {at}");
        press(&mut osd, OsdKey::Back);
        goto(&mut osd, SETTINGS);
    }
    // The System row speaks up only when an update is going on.
    assert_eq!(prop!(osd, get_update_attention), "");
    set_update(&mut osd, |u| {
        u.available = true;
        u.stage = UpdateStage::Ready;
    });
    assert_eq!(prop!(osd, get_update_attention), "Update ready");
}

#[test]
fn info_says_what_the_system_is_and_does() {
    let mut host = TestHost::new();
    host.load = lehu_core::sysinfo::Load {
        mem_total_kb: 54 * 1024,
        mem_available_kb: 31 * 1024,
        own_rss_kb: 10 * 1024,
        cpu_total: 1000,
        cpu_idle: 800,
        own_ticks: 10,
    };
    let mut osd = osd(host);
    goto(&mut osd, SYSTEM);
    goto(&mut osd, INFO);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_info_kernel), "6.18.42");
    assert_eq!(prop!(osd, get_info_lehu), "0.1.0");
    assert_eq!(prop!(osd, get_info_os_label), "LEHU OS");
    assert_eq!(prop!(osd, get_info_memory), "23 of 54 MB, LEHU 10 MB");
    assert_eq!(prop!(osd, get_info_cpu), "Measuring...");
    assert_eq!(prop!(osd, get_info_link), "No phone");
    // Another image names itself.
    osd.host_mut().update.version.clear();
    advance(&mut osd, 1000);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_info_os_label), "System");
    assert_eq!(prop!(osd, get_info_os), "Buildroot 2026.02");
    // A second on: the CPU's share, and a cable's video.
    {
        let h = osd.host_mut();
        h.load.cpu_total = 1100;
        h.load.cpu_idle = 860;
        h.load.own_ticks = 13;
        h.link_usb = true;
    }
    advance(&mut osd, 1000);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_info_cpu), "40%, LEHU 3%");
    assert_eq!(prop!(osd, get_info_link), "Cable, 0.0 Mbit/s video");
    osd.host_mut().video = 625_000;
    advance(&mut osd, 1000);
    tick(&mut osd);
    // (The clock under the skew runs on too: the rate is near, not exact.)
    let rate = prop!(osd, get_info_link);
    assert!(
        rate.ends_with(" Mbit/s video") && rate.starts_with("Cable, "),
        "{rate}"
    );
    assert!(
        rate.starts_with("Cable, 4") || rate.starts_with("Cable, 5"),
        "{rate}"
    );
    // Over Wi-Fi, the interface both ways.
    {
        let h = osd.host_mut();
        h.link_usb = false;
        h.link_wifi = true;
        h.link.rx_bytes = 400_000;
        h.link.tx_bytes = 50_000;
    }
    advance(&mut osd, 1000);
    tick(&mut osd);
    let rate = prop!(osd, get_info_link);
    assert!(
        rate.starts_with("Wi-Fi, 3") && rate.contains(" Mbit/s in, 0.") && rate.ends_with(" out"),
        "{rate}"
    );
    // Off the page nothing is read, nor woken for.
    goto(&mut osd, SYSTEM);
    let reads = osd.host().count(&Call::Link);
    advance(&mut osd, 5000);
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::Link), reads);
    assert_eq!(osd.st.info_due(), None);
}

#[test]
fn the_last_update_is_said_once() {
    use crate::host::UpdateOutcome;
    let mut host = TestHost::new();
    host.update.outcome = UpdateOutcome::Updated("22.0.1-2".into());
    let mut osd = osd(host);
    assert_eq!(prompt_kind(&osd), 3);
    assert_eq!(prop!(osd, get_prompt_title), "Updated");
    assert!(prop!(osd, get_prompt_hint).contains("22.0.1-2"));
    // Behind the phone's video it waits.
    osd.hidden();
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 3);
    // Enter closes a notice at once.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prompt_kind(&osd), 0);
    assert_eq!(osd.host().count(&Call::UpdateOutcomeSeen), 1);
    tick(&mut osd);
    assert_eq!(prompt_kind(&osd), 0);

    // Interrupted: its accept opens the Update page.
    let mut host = TestHost::new();
    host.update.outcome = UpdateOutcome::Interrupted;
    let mut osd = super::tests::osd(host);
    assert_eq!(prompt_kind(&osd), 2);
    assert_eq!(prop!(osd, get_prompt_accept_label), "Update");
    osd.ui.global::<Bridge<'_>>().invoke_prompt_accept();
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(screen(&osd), UPDATE);
    assert!(osd.host().has(&Call::UpdateOutcomeSeen));
}

// ── the map ──────────────────────────────────────────────────────────────

#[test]
fn the_map_runs_while_its_screen_is_up_and_moves_with_the_finger() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP);
    assert!(osd.host().has(&Call::SetMapRunning(true)));
    assert_eq!(prop!(osd, get_map_label), "Test  -  zoom 12");
    // Only the bar shows over the map.
    let bar = osd.over_video().expect("the bar's window");
    assert_eq!((bar.x, bar.y, bar.width, bar.height), (0, 416, 800, 64));
    // A drag: the map follows the finger, the view goes the other way, by
    // what the finger moved since the last report.
    osd.pointer(400, 200, true);
    tick(&mut osd);
    osd.pointer(430, 190, true);
    tick(&mut osd);
    osd.pointer(450, 190, true);
    tick(&mut osd);
    osd.pointer(450, 190, false);
    tick(&mut osd);
    let pans: Vec<_> = osd
        .host()
        .calls
        .iter()
        .filter(|c| matches!(c, Call::MapPan(..)))
        .cloned()
        .collect();
    assert_eq!(pans, [Call::MapPan(-30, 10), Call::MapPan(-20, 0)]);
    // The arrows move it a quarter of the panel; the knob zooms.
    press(&mut osd, OsdKey::Right);
    assert!(osd.host().has(&Call::MapPan(200, 0)));
    press(&mut osd, OsdKey::Up);
    assert!(osd.host().has(&Call::MapPan(0, -120)));
    press(&mut osd, OsdKey::Next);
    assert!(osd.host().has(&Call::MapZoom(1)));
    press(&mut osd, OsdKey::Prev);
    assert!(osd.host().has(&Call::MapZoom(-1)));
    // Moved off where we are: the bar's Me key, which centres on it.
    assert!(!br(&osd).get_map_away());
    osd.host_mut().map_away = true;
    tick(&mut osd);
    assert!(br(&osd).get_map_away());
    osd.ui.global::<Bridge<'_>>().invoke_map_locate();
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapLocate));
    // Left is a direction here, not Back.
    press(&mut osd, OsdKey::Left);
    assert_eq!(screen(&osd), MAP);
    // Back: home, and the map stops.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), HOME);
    assert!(osd.host().has(&Call::SetMapRunning(false)));
}

#[test]
fn guiding_the_map_bar_shows_the_next_turn_and_grows() {
    use crate::host::{NavArrow, NavCard};
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP);
    osd.host_mut().map_guide = Some(NavCard {
        active: true,
        arrow: NavArrow::Left,
        maneuver: "Turn left".into(),
        distance: "350 m".into(),
        road: "Boulevard Royal".into(),
        eta: "4 min".into(),
        eta_note: "3.6 km".into(),
        then: NavArrow::None,
    });
    tick(&mut osd);
    let bridge = osd.ui.global::<Bridge<'_>>();
    assert!(bridge.get_map_guiding());
    assert_eq!(bridge.get_map_arrow(), NavArrow::Left.id());
    assert_eq!(prop!(osd, get_map_distance), "350 m");
    assert_eq!(prop!(osd, get_map_road), "Boulevard Royal");
    assert_eq!(prop!(osd, get_map_eta_note), "3.6 km");
    // One window over the map still: the taller bar.
    let bar = osd.over_video().expect("the bar's window");
    assert_eq!((bar.x, bar.y, bar.width, bar.height), (0, 340, 800, 140));
    // Guidance over: the bar as it was.
    osd.host_mut().map_guide = None;
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_map_guiding());
    let bar = osd.over_video().expect("the bar's window");
    assert_eq!((bar.y, bar.height), (416, 64));
}

// ── Map > Go to ──────────────────────────────────────────────────────────

fn dest(name: &str, detail: &str) -> crate::host::Destination {
    crate::host::Destination {
        name: name.into(),
        detail: detail.into(),
        place: false,
    }
}

/// A map with names to search: Gare, two streets and Kirchberg.
fn with_names() -> TestHost {
    let mut host = TestHost::new();
    host.map_can_search = true;
    host.map_names = vec![
        dest("Gare", "Luxembourg, 1.2 km"),
        dest("Avenue de la Gare", "Luxembourg, 900 m"),
        dest("Rue de la Gare", "Ettelbruck, 25 km"),
        dest("Kirchberg", "Luxembourg, 3.1 km"),
    ];
    host
}

fn br(osd: &Osd<TestHost>) -> Bridge<'_> {
    osd.ui.global::<Bridge<'_>>()
}

fn dest_rows(osd: &Osd<TestHost>, top: bool) -> Vec<String> {
    let b = br(osd);
    let model = if top {
        b.get_dest_top()
    } else {
        b.get_dest_rows()
    };
    model.iter().map(|r| r.name.to_string()).collect()
}

#[test]
fn go_to_lights_only_the_letters_that_still_find_something() {
    let mut host = with_names();
    // Only g and k lead anywhere.
    host.map_letters = Some(1 << (b'g' - b'a') | 1 << (b'k' - b'a'));
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(2);
    tick(&mut osd);
    assert!(br(&osd).get_dest_typing());
    let off = |row: slint::ModelRc<bool>| -> String {
        row.iter().map(|f| if f { '.' } else { '#' }).collect()
    };
    assert_eq!(off(br(&osd).get_dest_off1()), "..........");
    assert_eq!(off(br(&osd).get_dest_off2()), "....#..#.");
    assert_eq!(off(br(&osd).get_dest_off3()), ".......");
    // A faint letter is not typed, tapped or on a keyboard, in either case.
    br(&osd).invoke_osk_key("x".into());
    tick(&mut osd);
    typed(&mut osd, 'Q');
    assert_eq!(prop!(osd, get_dest_query), "");
    assert!(
        !osd.host()
            .calls
            .iter()
            .any(|c| matches!(c, Call::MapSearch(q) if !q.is_empty()))
    );
    // The knob's ring passes over them: g, then k.
    let osk = |osd: &Osd<TestHost>| {
        let k = osd.ui.global::<crate::Osk<'_>>();
        (k.get_row(), k.get_col())
    };
    press(&mut osd, OsdKey::Next);
    assert_eq!(osk(&osd), (2, 4));
    press(&mut osd, OsdKey::Next);
    assert_eq!(osk(&osd), (2, 7));
    press(&mut osd, OsdKey::Prev);
    assert_eq!(osk(&osd), (2, 4));
    // A lit one is, and the next search says anew what is lit.
    osd.host_mut().map_letters = None;
    br(&osd).invoke_osk_key("G".into());
    tick(&mut osd);
    assert_eq!(prop!(osd, get_dest_query), "G");
    assert_eq!(off(br(&osd).get_dest_off2()), "#########");
    // Digits and symbols are never faint.
    osd.host_mut().map_letters = Some(0);
    br(&osd).invoke_osk_key("a".into());
    tick(&mut osd);
    br(&osd).invoke_osk_key("5".into());
    tick(&mut osd);
    assert_eq!(prop!(osd, get_dest_query), "Ga5");
}

#[test]
fn go_to_types_a_destination_and_drives_there() {
    use crate::host::RouteStage;
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    assert!(br(&osd).get_map_can_search());
    assert!(!br(&osd).get_map_on_route());
    // The menu's Go to: nothing recent, so the keyboard, and a hint.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(2);
    tick(&mut osd);
    assert_eq!(screen(&osd), DEST);
    assert!(osd.host().has(&Call::SetMapRunning(false)));
    assert!(br(&osd).get_dest_typing());
    assert_eq!(prop!(osd, get_dest_caption), "Type a street or a place");
    assert_eq!(prop!(osd, get_dest_note), "Go to");
    // Each key searches; the best two over the keyboard, all in the list.
    for c in "gar".chars() {
        br(&osd).invoke_osk_key(c.to_string().into());
        tick(&mut osd);
    }
    assert!(osd.host().has(&Call::MapSearch("gar".into())));
    assert_eq!(prop!(osd, get_dest_query), "gar");
    assert_eq!(dest_rows(&osd, true), ["Gare", "Avenue de la Gare"]);
    assert_eq!(dest_rows(&osd, false).len(), 3);
    // A leading or a double space is not typed; Del takes the last letter.
    br(&osd).invoke_osk_key(" ".into());
    br(&osd).invoke_osk_key(" ".into());
    tick(&mut osd);
    assert_eq!(prop!(osd, get_dest_query), "gar ");
    br(&osd).invoke_osk_backspace();
    tick(&mut osd);
    assert_eq!(prop!(osd, get_dest_query), "gar");
    // Typed on a keyboard, and nothing found.
    typed(&mut osd, 'x');
    assert_eq!(prop!(osd, get_dest_caption), "No match");
    assert!(dest_rows(&osd, true).is_empty());
    press(&mut osd, OsdKey::Erase);
    assert_eq!(dest_rows(&osd, true).len(), 2);
    // OK shows the list; a tap on a row asks for the route.
    br(&osd).invoke_osk_ok();
    tick(&mut osd);
    assert!(!osd.ui.global::<Bridge<'_>>().get_dest_typing());
    osd.host_mut().map_stages = [RouteStage::Finding, RouteStage::Found].into();
    osd.ui.global::<Bridge<'_>>().invoke_dest_pick(1);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapGo(1)));
    assert!(osd.ui.global::<Bridge<'_>>().get_dest_busy());
    assert_eq!(prop!(osd, get_dest_note), "Finding the route");
    // Ticked again soon, to see it come.
    assert!(osd.next_due().is_some_and(|d| d.as_millis() <= 50));
    // Taps wait meanwhile.
    osd.ui.global::<Bridge<'_>>().invoke_dest_pick(0);
    tick(&mut osd);
    assert!(!osd.host().has(&Call::MapGo(0)));
    // Found: back on the map, which drives it; its bar has Stop.
    osd.host_mut().map_on_route = true;
    tick(&mut osd);
    assert_eq!(screen(&osd), MAP);
    assert!(
        osd.host()
            .calls
            .iter()
            .rev()
            .find(|c| matches!(c, Call::SetMapRunning(_)))
            == Some(&Call::SetMapRunning(true))
    );
    assert!(br(&osd).get_map_on_route());
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(1);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapEndRoute));
    assert!(!osd.ui.global::<Bridge<'_>>().get_map_on_route());
}

#[test]
fn go_to_opens_on_the_recent_destinations_and_says_why_there_is_no_route() {
    use crate::host::RouteStage;
    let mut host = with_names();
    host.map_recent = vec![dest("Kirchberg", "Luxembourg, 3.1 km")];
    host.map_route_note = "No route there".into();
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    goto(&mut osd, DEST);
    assert!(!br(&osd).get_dest_typing());
    assert_eq!(prop!(osd, get_dest_caption), "Recent");
    assert_eq!(dest_rows(&osd, false), ["Kirchberg"]);
    // None found: the screen stays and says why.
    osd.host_mut().map_stages = [RouteStage::Failed].into();
    osd.ui.global::<Bridge<'_>>().invoke_dest_pick(0);
    tick(&mut osd);
    tick(&mut osd);
    assert_eq!(screen(&osd), DEST);
    assert!(osd.ui.global::<Bridge<'_>>().get_dest_error());
    assert_eq!(prop!(osd, get_dest_note), "No route there");
    // A letter typed on the list goes to the keyboard with it.
    typed(&mut osd, 'k');
    assert!(br(&osd).get_dest_typing());
    assert_eq!(prop!(osd, get_dest_query), "k");
    assert!(!br(&osd).get_dest_error());
    // Cancel, and Back from the list: the map.
    br(&osd).invoke_osk_cancel();
    tick(&mut osd);
    assert_eq!(screen(&osd), MAP);
    goto(&mut osd, DEST);
    // Opened afresh: nothing typed, the recent ones again.
    assert_eq!(prop!(osd, get_dest_query), "");
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), MAP);
}

#[test]
fn go_to_types_with_a_remote_and_picks_with_the_knob() {
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    goto(&mut osd, DEST);
    // The arrows ring the keyboard's keys, as in the editor: the first
    // shows the ring on q; Enter types it.
    press(&mut osd, OsdKey::Down);
    assert_eq!(osk_pos(&osd), (1, 0));
    // Down to the a, s, d row; right to... k: row 2, col 7.
    press(&mut osd, OsdKey::Down);
    for _ in 0..7 {
        press(&mut osd, OsdKey::Right);
    }
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prop!(osd, get_dest_query), "k");
    assert_eq!(dest_rows(&osd, true), ["Kirchberg"]);
    // Enter with no ring: the list, the ring on its first stop.
    typed(&mut osd, 'i');
    press(&mut osd, OsdKey::Ok);
    assert!(!osd.ui.global::<Bridge<'_>>().get_dest_typing());
    // The knob walks Back, the search row, then the destinations.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "dest-0");
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapGo(0)));
}

#[test]
fn go_to_lists_the_nearest_fuel_parking_or_charging() {
    use crate::host::Nearby;
    let mut host = with_names();
    host.map_nearby = vec![
        (Nearby::Fuel, dest("Aral Bertrange", "Aral · 1.2 km")),
        (Nearby::Fuel, dest("Shell Strassen", "Shell · 2.4 km")),
        (
            Nearby::Charging,
            dest("Chargy Gare", "4 points, 22 kW · 900 m"),
        ),
    ];
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    goto(&mut osd, DEST);
    // Nothing recent, but places to find: the list, with the kinds there
    // are.
    assert!(!br(&osd).get_dest_typing());
    assert!(br(&osd).get_dest_can_fuel());
    assert!(!br(&osd).get_dest_can_parking());
    assert!(br(&osd).get_dest_can_charging());
    assert_eq!(br(&osd).get_dest_near(), 0);
    // The knob walks them in the list's order, between the search row and
    // the destinations.
    let mut stops = Vec::new();
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
        stops.push(ring(&osd));
    }
    assert_eq!(stops, ["back", "dest-type", "near-1", "near-3"]);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(ring(&osd), "near-1");
    // A click lists the nearest fuel, nearest first; the ring stays.
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapNearest(Nearby::Fuel, 8)));
    assert_eq!(br(&osd).get_dest_near(), 1);
    assert_eq!(dest_rows(&osd, false), ["Aral Bertrange", "Shell Strassen"]);
    assert_eq!(prop!(osd, get_dest_caption), "nearest first");
    assert_eq!(ring(&osd), "near-1");
    // Back: the recent ones again (none), still on Go to; Back again
    // leaves.
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), DEST);
    assert_eq!(br(&osd).get_dest_near(), 0);
    assert!(dest_rows(&osd, false).is_empty());
    assert_eq!(prop!(osd, get_dest_caption), "Type a street or a place");
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), MAP);
    // By touch: a tap on Charging lists them, a tap on one drives there.
    goto(&mut osd, DEST);
    br(&osd).invoke_dest_nearby(3);
    tick(&mut osd);
    assert_eq!(dest_rows(&osd, false), ["Chargy Gare"]);
    br(&osd).invoke_dest_pick(0);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapGo(0)));
}

#[test]
fn choosing_home_offers_no_nearest_places() {
    use crate::host::Nearby;
    let mut host = with_names();
    host.map_nearby = vec![(Nearby::Parking, dest("Knuedler", "400 spaces · 350 m"))];
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(3);
    tick(&mut osd);
    assert!(br(&osd).get_dest_choosing());
    assert!(br(&osd).get_dest_typing(), "nothing to choose from: typing");
}

// ── the route shown whole ────────────────────────────────────────────────

fn kirchberg() -> crate::host::RoutePreview {
    crate::host::RoutePreview {
        name: "Kirchberg".into(),
        distance: "4.1 km".into(),
        time: "9 min".into(),
        eta: "14:41".into(),
    }
}

/// Go to, a destination picked with the knob, its route found and shown
/// whole.
fn previewing() -> Osd<TestHost> {
    use crate::host::RouteStage;
    let mut host = with_names();
    host.map_recent = vec![dest("Kirchberg", "Luxembourg, 3.1 km")];
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEST);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "dest-0");
    osd.host_mut().map_stages = [RouteStage::Finding, RouteStage::Preview].into();
    osd.host_mut().map_preview = Some(kirchberg());
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapGo(0)));
    tick(&mut osd);
    osd
}

#[test]
fn a_route_found_is_shown_whole_then_starts_by_itself() {
    let mut osd = previewing();
    // Back on the map, the bar saying where to, how far, how long, when;
    // Start and Cancel in its keys' place, the ring on Start.
    assert_eq!(screen(&osd), MAP);
    assert!(br(&osd).get_map_preview());
    assert_eq!(prop!(osd, get_map_preview_name), "Kirchberg");
    assert_eq!(
        prop!(osd, get_map_preview_line),
        "4.1 km · 9 min · arrival 14:41"
    );
    assert_eq!(br(&osd).get_map_preview_ring(), 1);
    assert_eq!(br(&osd).get_map_preview_secs(), 8);
    assert_eq!(window(&osd), (0, 396, 800, 84));
    // It counts down, and the screens tick for each second.
    advance(&mut osd, 2500);
    tick(&mut osd);
    assert_eq!(br(&osd).get_map_preview_secs(), 6);
    assert!(osd.next_due().is_some_and(|d| d.as_millis() <= 500));
    // Left alone, it starts by itself.
    advance(&mut osd, 5501);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapPreviewStart));
    assert!(!br(&osd).get_map_preview());
    assert!(br(&osd).get_map_on_route());
    assert_eq!(window(&osd), (0, 416, 800, 64));
    // The knob zooms again.
    press(&mut osd, OsdKey::Next);
    assert!(osd.host().has(&Call::MapZoom(1)));
}

#[test]
fn the_knob_starts_or_cancels_the_route_shown_whole() {
    // A click starts it.
    let mut osd = previewing();
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapPreviewStart));
    assert!(!br(&osd).get_map_preview());
    assert!(
        !br(&osd).get_map_menu_open(),
        "the click did not open the menu"
    );
    // A turn moves the ring to Cancel, and waits again; a click cancels.
    let mut osd = previewing();
    advance(&mut osd, 5000);
    press(&mut osd, OsdKey::Next);
    assert_eq!(br(&osd).get_map_preview_ring(), 2);
    assert_eq!(br(&osd).get_map_preview_secs(), 8);
    assert!(!osd.host().has(&Call::MapZoom(1)), "turns do not zoom");
    press(&mut osd, OsdKey::Prev);
    assert_eq!(br(&osd).get_map_preview_ring(), 1);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapPreviewCancel));
    assert!(!osd.host().has(&Call::MapPreviewStart));
    assert_eq!(screen(&osd), MAP);
    assert!(!br(&osd).get_map_on_route());
    // Back cancels; the map stays.
    let mut osd = previewing();
    press(&mut osd, OsdKey::Back);
    assert!(osd.host().has(&Call::MapPreviewCancel));
    assert_eq!(screen(&osd), MAP);
    advance(&mut osd, 9000);
    tick(&mut osd);
    assert!(!osd.host().has(&Call::MapPreviewStart), "not after it");
}

#[test]
fn the_route_shown_whole_by_touch() {
    use crate::host::RouteStage;
    let mut host = with_names();
    host.map_recent = vec![dest("Kirchberg", "Luxembourg, 3.1 km")];
    host.map_stages = [RouteStage::Preview].into();
    host.map_preview = Some(crate::host::RoutePreview {
        eta: String::new(),
        ..kirchberg()
    });
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    goto(&mut osd, DEST);
    br(&osd).invoke_dest_pick(0);
    tick(&mut osd);
    tick(&mut osd);
    // No ring for a finger; with the clock not set, no arrival.
    assert!(br(&osd).get_map_preview());
    assert_eq!(br(&osd).get_map_preview_ring(), 0);
    assert_eq!(prop!(osd, get_map_preview_line), "4.1 km · 9 min");
    // A drag looks round it, and the start waits.
    advance(&mut osd, 6000);
    osd.pointer(400, 200, true);
    tick(&mut osd);
    osd.pointer(300, 200, true);
    tick(&mut osd);
    osd.pointer(300, 200, false);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapPan(100, 0)));
    advance(&mut osd, 3000);
    tick(&mut osd);
    assert!(br(&osd).get_map_preview());
    // A tap on Start (where the - + and menu keys are).
    osd.pointer(600, 450, true);
    tick(&mut osd);
    osd.pointer(600, 450, false);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapPreviewStart));
    assert!(!br(&osd).get_map_preview());
}

#[test]
fn leaving_the_map_starts_the_route_shown_whole() {
    let mut osd = previewing();
    goto(&mut osd, HOME);
    assert!(osd.host().has(&Call::MapPreviewStart));
    assert!(!br(&osd).get_map_preview());
}

#[test]
fn home_from_the_menu_is_driven_at_once() {
    use crate::host::RouteStage;
    let mut host = with_names();
    host.settings.map.home = Some(lehu_core::settings::MapPlace {
        name: "Gare".into(),
        town: "Luxembourg".into(),
        at: "49.6, 6.13".into(),
    });
    host.map_stages = [RouteStage::Found].into();
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(3);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapGoPlace("Gare".into())));
    assert!(!br(&osd).get_map_preview());
}

// ── the map's menu, Home and Work ────────────────────────────────────────

fn window(osd: &Osd<TestHost>) -> (u32, u32, u32, u32) {
    let r = osd.over_video().expect("a window over the map");
    (r.x, r.y, r.width, r.height)
}

#[test]
fn the_knob_opens_the_map_menu_walks_it_and_backs_out() {
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    assert_eq!(window(&osd), (0, 416, 800, 64));
    // The click opens the menu, the ring on its first row; the window is
    // the menu's column, the bar's keys at its foot.
    press(&mut osd, OsdKey::Ok);
    assert!(br(&osd).get_map_menu_open());
    assert!(
        !osd.host().has(&Call::MapZoom(1)),
        "the click no longer zooms"
    );
    assert_eq!(ring(&osd), "menu-goto");
    assert_eq!(window(&osd), (502, 0, 298, 480));
    // Turns move the ring, round at the ends as any list.
    let mut seen = Vec::new();
    for _ in 0..5 {
        press(&mut osd, OsdKey::Next);
        seen.push(ring(&osd));
    }
    assert_eq!(
        seen,
        [
            "menu-home",
            "menu-work",
            "menu-route",
            "menu-voice",
            "menu-goto"
        ]
    );
    assert!(!osd.host().has(&Call::MapZoom(1)), "turns do not zoom");
    press(&mut osd, OsdKey::Prev);
    assert_eq!(ring(&osd), "menu-voice");
    // Voice: chosen, it turns off and the menu stays.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.voice"),
        Some(&toml::Value::Boolean(false))
    );
    assert!(br(&osd).get_map_menu_open());
    assert!(!br(&osd).get_map_voice());
    // Back closes the menu, a second Back leaves the map.
    press(&mut osd, OsdKey::Back);
    assert!(!br(&osd).get_map_menu_open());
    assert_eq!(screen(&osd), MAP);
    assert_eq!(window(&osd), (0, 416, 800, 64));
    press(&mut osd, OsdKey::Next);
    assert!(osd.host().has(&Call::MapZoom(1)), "closed: the knob zooms");
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), HOME);
}

#[test]
fn the_map_menu_closes_when_left_alone() {
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    press(&mut osd, OsdKey::Ok);
    advance(&mut osd, 6000);
    press(&mut osd, OsdKey::Next);
    advance(&mut osd, 6000);
    tick(&mut osd);
    assert!(br(&osd).get_map_menu_open(), "used meanwhile");
    assert!(osd.next_due().is_some_and(|d| d.as_millis() <= 2000));
    advance(&mut osd, 2001);
    tick(&mut osd);
    assert!(!br(&osd).get_map_menu_open());
    assert_eq!(screen(&osd), MAP);
}

#[test]
fn the_bar_says_while_the_route_is_found_anew_by_itself() {
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    osd.host_mut().map_on_route = true;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "");
    // Off the route: said until the new one is there.
    osd.host_mut().map_rerouting = true;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "Finding the route");
    advance(&mut osd, 10_000);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "Finding the route");
    osd.host_mut().map_rerouting = false;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "");
}

#[test]
fn the_map_menu_by_touch() {
    let mut osd = osd(with_names());
    goto(&mut osd, MAP);
    // The menu key opens it, no ring for a finger; again closes it.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    assert!(br(&osd).get_map_menu_open());
    assert_eq!(ring(&osd), "");
    br(&osd).invoke_map_menu(false);
    tick(&mut osd);
    assert!(!br(&osd).get_map_menu_open());
    // A tap on the map beside it closes it, and moves nothing.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    osd.pointer(200, 200, true);
    tick(&mut osd);
    osd.pointer(200, 200, false);
    tick(&mut osd);
    assert!(!br(&osd).get_map_menu_open());
    assert!(
        !osd.host()
            .calls
            .iter()
            .any(|c| matches!(c, Call::MapPan(..)))
    );
    // The bar's Back key, as the knob's Back: Route's choices, then the
    // menu, then the map.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(6);
    tick(&mut osd);
    assert_eq!(br(&osd).get_map_menu_page(), 1);
    br(&osd).invoke_back();
    tick(&mut osd);
    assert_eq!(br(&osd).get_map_menu_page(), 0);
    assert!(br(&osd).get_map_menu_open());
    br(&osd).invoke_back();
    tick(&mut osd);
    assert!(!br(&osd).get_map_menu_open());
    assert_eq!(screen(&osd), MAP);
    br(&osd).invoke_back();
    tick(&mut osd);
    assert_ne!(screen(&osd), MAP);
    goto(&mut osd, MAP);
    // A tap on its first row chooses it: Go to.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    osd.pointer(650, 36, true);
    tick(&mut osd);
    osd.pointer(650, 36, false);
    tick(&mut osd);
    assert_eq!(screen(&osd), DEST);
    assert!(!br(&osd).get_map_menu_open());
    // A click of the knob on a menu opened by touch shows the ring first.
    goto(&mut osd, MAP);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-goto");
    assert_eq!(screen(&osd), MAP);
}

#[test]
fn the_menu_has_my_position_and_stop_while_they_apply() {
    let mut osd = osd(with_names());
    osd.host_mut().map_away = true;
    osd.host_mut().map_on_route = true;
    goto(&mut osd, MAP);
    assert!(br(&osd).get_map_away(), "the bar's Me key");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-me");
    // Stop route last, away from My position.
    press(&mut osd, OsdKey::Prev);
    assert_eq!(ring(&osd), "menu-stop");
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapEndRoute));
    assert!(!br(&osd).get_map_menu_open());
    // My position centres the map; back on it, the Me key goes.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-me");
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapLocate));
    osd.host_mut().map_away = false;
    tick(&mut osd);
    assert!(!br(&osd).get_map_away());
}

#[test]
fn home_is_chosen_once_then_one_choice_away_and_changed_from_go_to() {
    use crate::host::RouteStage;
    let mut host = with_names();
    host.map_recent = vec![dest("Kirchberg", "Luxembourg, 3.1 km")];
    let mut osd = osd(host);
    goto(&mut osd, MAP);
    // Not set: the row says so, and opens Go to to choose it.
    press(&mut osd, OsdKey::Ok);
    assert!(!br(&osd).get_map_home_set());
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "menu-home");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEST);
    assert_eq!(prop!(osd, get_dest_title), "Set Home");
    assert!(br(&osd).get_dest_choosing());
    // A pick keeps it, no route; the map's bar says so a moment.
    br(&osd).invoke_dest_pick(0);
    tick(&mut osd);
    assert_eq!(screen(&osd), MAP);
    assert!(!osd.host().calls.iter().any(|c| matches!(c, Call::MapGo(_))));
    let home = osd.host().settings.map.home.clone().expect("Home kept");
    assert_eq!(
        (home.name.as_str(), home.town.as_str()),
        ("Kirchberg", "Luxembourg")
    );
    assert_eq!(prop!(osd, get_map_flash), "Home set: Kirchberg");
    advance(&mut osd, 4001);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "");
    // Set: where it is, and one choice drives there.
    press(&mut osd, OsdKey::Ok);
    assert!(br(&osd).get_map_home_set());
    assert_eq!(prop!(osd, get_map_home), "Kirchberg, 2.4 km");
    press(&mut osd, OsdKey::Next);
    osd.host_mut().map_stages = [RouteStage::Finding, RouteStage::Found].into();
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().has(&Call::MapGoPlace("Kirchberg".into())));
    assert!(!br(&osd).get_map_menu_open());
    assert_eq!(prop!(osd, get_map_flash), "Finding the route to Home");
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "", "the guidance says the rest");
    // None found: the bar says why.
    osd.host_mut().map_route_note = "No road near the destination".into();
    osd.host_mut().map_stages = [RouteStage::Failed].into();
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "No road near the destination");
    // Changed from Go to: its row under the recent ones, by the knob.
    advance(&mut osd, 5000);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-goto");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), DEST);
    assert_eq!(prop!(osd, get_dest_title), "Go to");
    let mut stops = Vec::new();
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
        stops.push(ring(&osd));
    }
    assert_eq!(stops, ["dest-type", "dest-0", "dest-home", "back"]);
    press(&mut osd, OsdKey::Prev);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(prop!(osd, get_dest_title), "Set Home");
    assert!(
        !br(&osd).get_dest_typing(),
        "the recent ones to choose from"
    );
    typed(&mut osd, 'g');
    br(&osd).invoke_osk_key("a".into());
    tick(&mut osd);
    br(&osd).invoke_dest_pick(0);
    tick(&mut osd);
    assert_eq!(
        osd.host()
            .settings
            .map
            .home
            .as_ref()
            .map(|p| p.name.as_str()),
        Some("Gare")
    );
    assert_eq!(screen(&osd), MAP);
    // Work set too: both Change rows; leaving Go to ends choosing.
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(4);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_dest_title), "Set Work");
    press(&mut osd, OsdKey::Back);
    assert_eq!(screen(&osd), MAP);
    assert!(osd.host().settings.map.work.is_none());
}

#[test]
fn route_chooses_fastest_or_shortest_and_motorways_and_finds_ours_anew() {
    use crate::host::RouteStage;
    let mut osd = osd(with_names());
    osd.host_mut().map_on_route = true;
    goto(&mut osd, MAP);
    assert_eq!(prop!(osd, get_map_route), "Fastest");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-goto");
    for _ in 0..3 {
        press(&mut osd, OsdKey::Next);
    }
    assert_eq!(ring(&osd), "menu-route");
    // Route: its choices in the column's place, the ring on the first.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(br(&osd).get_map_menu_page(), 1);
    assert_eq!(ring(&osd), "route-fastest");
    assert_eq!(window(&osd), (502, 0, 298, 480));
    assert!(!br(&osd).get_map_shortest());
    // Turned round its rows.
    let mut stops = Vec::new();
    for _ in 0..4 {
        press(&mut osd, OsdKey::Next);
        stops.push(ring(&osd));
    }
    assert_eq!(
        stops,
        [
            "route-shortest",
            "route-motorways",
            "route-cameras",
            "route-fastest"
        ]
    );
    // Shortest, then motorways avoided: kept, said, the menu stays.
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.route-by"),
        Some(&toml::Value::String("shortest".into()))
    );
    assert!(br(&osd).get_map_shortest());
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().settings.map.avoid_motorways);
    assert!(br(&osd).get_map_no_motorways());
    assert_eq!(prop!(osd, get_map_route), "Shortest, no motorways");
    assert!(br(&osd).get_map_menu_open());
    assert!(!osd.host().has(&Call::MapReroute), "not while choosing");
    // Back: the menu's rows, the ring on Route, and our route found anew.
    osd.host_mut().map_stages = [RouteStage::Finding, RouteStage::Found].into();
    press(&mut osd, OsdKey::Back);
    assert_eq!(br(&osd).get_map_menu_page(), 0);
    assert_eq!(ring(&osd), "menu-route");
    assert_eq!(osd.host().count(&Call::MapReroute), 1);
    assert_eq!(prop!(osd, get_map_flash), "Finding the route");
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_flash), "");
    press(&mut osd, OsdKey::Back);
    assert!(!br(&osd).get_map_menu_open());
    // By touch: opened and left unchanged, nothing is found anew; changed,
    // the menu key closing it finds it anew.
    advance(&mut osd, KEY_RECENT_MS + 1);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(6);
    tick(&mut osd);
    assert_eq!(ring(&osd), "", "no ring for a finger");
    br(&osd).invoke_map_menu(false);
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::MapReroute), 1);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    assert_eq!(br(&osd).get_map_menu_page(), 0, "opens on its rows");
    br(&osd).invoke_map_menu_pick(6);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(7);
    tick(&mut osd);
    assert!(!br(&osd).get_map_shortest());
    osd.host_mut().map_stages = [RouteStage::Found].into();
    br(&osd).invoke_map_menu(false);
    tick(&mut osd);
    assert_eq!(osd.host().count(&Call::MapReroute), 2);
    // No route of ours: the options are only kept.
    osd.host_mut().map_on_route = false;
    tick(&mut osd);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(6);
    tick(&mut osd);
    br(&osd).invoke_map_menu_pick(9);
    tick(&mut osd);
    advance(&mut osd, 8001);
    tick(&mut osd);
    assert!(!br(&osd).get_map_menu_open(), "closed when left alone");
    assert_eq!(osd.host().count(&Call::MapReroute), 2);
    assert!(!osd.host().settings.map.avoid_motorways);
}

#[test]
fn speed_cameras_are_switched_in_route_and_shown_ahead_on_the_bar() {
    use crate::host::NavArrow;
    let mut osd = osd(with_names());
    osd.host_mut().map_guide = Some(our_card(NavArrow::Right, NavArrow::None));
    osd.host_mut().map_camera = Some(337);
    goto(&mut osd, MAP);
    // Off by default: no sign, the arrival in its line.
    assert_eq!(prop!(osd, get_map_camera), "");
    // Route, then its last row.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(ring(&osd), "menu-goto");
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    press(&mut osd, OsdKey::Next);
    assert_eq!(ring(&osd), "menu-route");
    press(&mut osd, OsdKey::Ok);
    press(&mut osd, OsdKey::Prev);
    assert_eq!(ring(&osd), "route-cameras");
    assert!(!br(&osd).get_map_cameras());
    press(&mut osd, OsdKey::Ok);
    assert_eq!(
        osd.host().persisted("map.speed-cameras"),
        Some(&toml::Value::Boolean(true))
    );
    assert!(br(&osd).get_map_cameras());
    assert!(br(&osd).get_map_menu_open(), "the menu stays");
    // On: the next camera on the bar, to 50 m.
    assert_eq!(prop!(osd, get_map_camera), "350 m");
    osd.host_mut().map_camera = Some(120);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_camera), "100 m");
    // Further than 500 m, or passed: none.
    osd.host_mut().map_camera = Some(700);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_camera), "");
    osd.host_mut().map_camera = None;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_camera), "");
    // Not guiding: the camera on the road ahead, the same way.
    osd.host_mut().map_camera = Some(200);
    osd.host_mut().map_guide = None;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_camera), "200 m");
    // Switched off: none.
    osd.host_mut().settings.map.speed_cameras = false;
    tick(&mut osd);
    assert_eq!(prop!(osd, get_map_camera), "");
}

#[test]
fn seven_menu_rows_fit_above_the_keys() {
    let mut osd = osd(with_names());
    osd.host_mut().map_on_route = true;
    osd.host_mut().map_away = true;
    osd.host_mut().map_guide = Some(our_card(
        crate::host::NavArrow::Right,
        crate::host::NavArrow::None,
    ));
    goto(&mut osd, MAP);
    br(&osd).invoke_map_menu(true);
    tick(&mut osd);
    let menu = osd.ui.global::<MapMenu<'_>>();
    let bar = osd.ui.global::<MapBar<'_>>();
    assert_eq!(menu.get_rows(), 7);
    let rows = 7.0 * menu.get_row_h() + 6.0 * menu.get_spacing() + 2.0 * bar.get_pad();
    // Down to the keys: the menu's column hides the turn's row under it.
    assert!(
        rows <= bar.get_keys_y(),
        "{rows} over the keys at {}",
        bar.get_keys_y()
    );
    assert!(menu.get_row_h() >= 50.0, "still a finger's height");
    // Fewer: as tall as they were.
    osd.host_mut().map_away = false;
    tick(&mut osd);
    assert_eq!(osd.ui.global::<MapMenu<'_>>().get_row_h(), 60.0);
}

#[test]
fn the_muted_key_turns_the_voice_on_again() {
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP);
    assert!(br(&osd).get_map_voice());
    osd.host_mut()
        .persist("map.voice", toml::Value::Boolean(false))
        .unwrap();
    tick(&mut osd);
    assert!(!br(&osd).get_map_voice(), "the bar's muted key");
    br(&osd).invoke_map_voice_on();
    tick(&mut osd);
    assert!(osd.host().settings.map.voice);
    assert!(br(&osd).get_map_voice());
}

fn our_card(arrow: crate::host::NavArrow, then: crate::host::NavArrow) -> crate::host::NavCard {
    crate::host::NavCard {
        active: true,
        arrow,
        maneuver: "Turn right".into(),
        distance: "200 m".into(),
        road: "Avenue John F. Kennedy".into(),
        eta: "14:40".into(),
        eta_note: "8 min, 5.2 km".into(),
        then,
    }
}

#[test]
fn a_turn_close_behind_shows_as_then_on_the_bar_and_the_card() {
    use crate::host::NavArrow;
    let mut osd = osd(TestHost::new());
    osd.host_mut().map_guide = Some(our_card(NavArrow::Right, NavArrow::Left));
    goto(&mut osd, MAP);
    assert_eq!(br(&osd).get_map_then(), NavArrow::Left.id());
    goto(&mut osd, HOME);
    assert_eq!(br(&osd).get_nav_then(), NavArrow::Left.id());
    osd.host_mut().map_guide = Some(our_card(NavArrow::Right, NavArrow::None));
    tick(&mut osd);
    assert_eq!(br(&osd).get_nav_then(), 0);
}

#[test]
fn the_arrival_shows_in_the_bar() {
    use crate::host::{NavArrow, NavCard};
    let mut osd = osd(TestHost::new());
    goto(&mut osd, MAP);
    osd.host_mut().map_guide = Some(NavCard {
        active: true,
        arrow: NavArrow::Arrive,
        distance: "Arrived".into(),
        maneuver: "Rue de la Gare".into(),
        road: "Luxembourg".into(),
        ..NavCard::default()
    });
    tick(&mut osd);
    assert!(br(&osd).get_map_guiding());
    assert_eq!(br(&osd).get_map_arrow(), NavArrow::Arrive.id());
    assert_eq!(prop!(osd, get_map_distance), "Arrived");
    assert_eq!(prop!(osd, get_map_maneuver), "Rue de la Gare");
    // Over: the plain bar.
    osd.host_mut().map_guide = None;
    tick(&mut osd);
    assert!(!br(&osd).get_map_guiding());
}

#[test]
fn our_next_turn_is_the_card_on_the_other_screens_unless_the_phone_guides() {
    use crate::host::NavArrow;
    let mut osd = osd(TestHost::new());
    osd.host_mut().map_guide = Some(our_card(NavArrow::Right, NavArrow::None));
    goto(&mut osd, MAP);
    assert!(!br(&osd).get_nav_card(), "the map's bar says it there");
    goto(&mut osd, HOME);
    assert!(br(&osd).get_nav_card());
    assert_eq!(prop!(osd, get_nav_road), "Avenue John F. Kennedy");
    // Kept current, and for as long as the map guides, not a while.
    advance(&mut osd, 60_000);
    osd.host_mut().map_guide.as_mut().unwrap().distance = "100 m".into();
    tick(&mut osd);
    assert!(br(&osd).get_nav_card());
    assert_eq!(prop!(osd, get_nav_distance), "100 m");
    // The phone guiding wins.
    guiding(&mut osd);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_nav_maneuver), "Turn left");
    assert_eq!(prop!(osd, get_nav_distance), "350 m");
    // Its card gone a while later: ours again.
    advance(&mut osd, NAV_CARD_MS + 1);
    tick(&mut osd);
    assert_eq!(prop!(osd, get_nav_distance), "100 m");
    // Guidance over: no card.
    osd.host_mut().map_guide = None;
    tick(&mut osd);
    assert!(!br(&osd).get_nav_card());
}

#[test]
fn the_map_voice_steps_through_the_voices_on_the_card() {
    use crate::host::MapVoice;
    let voice = |dir: &str, name: &str| MapVoice {
        dir: dir.into(),
        name: name.into(),
        current: false,
    };
    let mut host = TestHost::new();
    host.map_voices = vec![
        voice("/maps/voice/hu_HU-anna-medium", "Anna, Hungarian"),
        voice("/maps/voice/en_GB-cori-high", "Cori, British English"),
        voice("/maps/voice/de_DE-thorsten-high", "Thorsten, German"),
    ];
    host.persist(
        "map.voice-dir",
        toml::Value::String("/maps/voice/en_GB-cori-high".into()),
    )
    .unwrap();
    host.calls.clear();
    let mut osd = osd(host);
    goto(&mut osd, MAP_SETTINGS);
    assert_eq!(prop!(osd, get_voice_label), "Cori, British English");
    // Started on the voice spoken with; stepped through the others.
    pick_press(&mut osd, 18);
    assert_eq!(pick(&osd), (18, 1));
    assert_eq!(prop!(osd, get_pick_value), "Cori, British English");
    press(&mut osd, OsdKey::Prev);
    assert_eq!(prop!(osd, get_pick_value), "Anna, Hungarian");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 0);
    assert_eq!(
        osd.host().persisted("map.voice-dir"),
        Some(&toml::Value::String("/maps/voice/hu_HU-anna-medium".into()))
    );
    assert_eq!(prop!(osd, get_voice_label), "Anna, Hungarian");
    // Enter on the one spoken with changes nothing.
    pick_press(&mut osd, 18);
    assert_eq!(pick(&osd), (18, 0));
    osd.host_mut().calls.clear();
    press(&mut osd, OsdKey::Ok);
    assert!(osd.host().calls.is_empty(), "{:?}", osd.host().calls);
    // No voice on the card: nothing to step through.
    osd.host_mut().map_voice = false;
    goto(&mut osd, SETTINGS);
    goto(&mut osd, MAP_SETTINGS);
    assert_eq!(prop!(osd, get_voice_label), "Not installed");
    pick_press(&mut osd, 18);
    assert_eq!(pick(&osd).0, 0);
}

// ── a wide panel ─────────────────────────────────────────────────────────

/// The screens on a 1600 x 600 panel.
fn wide_osd(host: TestHost) -> Osd<TestHost> {
    WIDTH.set(1600);
    let mut osd = Osd::new(host, 1600, 600, Rotate::None).expect("the screens start");
    tick(&mut osd);
    osd
}

/// The ring's stops, the knob turned once round: from the back key, or
/// Home's first tile, where the round has one.
fn round(osd: &mut Osd<TestHost>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..16 {
        press(osd, OsdKey::Next);
        let at = ring(osd);
        if seen.contains(&at) {
            break;
        }
        seen.push(at);
    }
    let first = seen
        .iter()
        .position(|s| s == "back" || s == "resume" || s == "connect")
        .unwrap_or(0);
    seen.rotate_left(first);
    seen
}

/// The knob turned until the ring is on `row`.
fn turn_to(osd: &mut Osd<TestHost>, row: &str) {
    for _ in 0..16 {
        if ring(osd) == row {
            return;
        }
        press(osd, OsdKey::Next);
    }
    panic!("no {row} for the ring, which is on {}", ring(osd));
}

#[test]
fn the_screens_are_drawn_as_large_as_the_panel_fits() {
    use lehu_core::settings::UiSize;
    for (w, h, scale) in [
        (800, 480, 1.0),
        (1024, 600, 1.25),
        (1024, 768, 1.25),
        (1280, 720, 1.5),
        (1366, 768, 1.5),
        (1600, 600, 1.0),
        (1920, 720, 1.25),
        (480, 272, 1.0),
    ] {
        assert_eq!(crate::scale(w, h, UiSize::Auto), scale, "{w}x{h}");
    }
    // A size chosen: smaller as asked, never larger than fits.
    assert_eq!(crate::scale(1280, 720, UiSize::Normal), 1.0);
    assert_eq!(crate::scale(1280, 720, UiSize::Large), 1.25);
    assert_eq!(crate::scale(1024, 600, UiSize::Larger), 1.25);
    assert_eq!(crate::scale(800, 480, UiSize::Larger), 1.0);
    // 1920 x 720 at 1.25 is a wide panel's screens, 1536 x 576.
    assert!(crate::wide(1920, 720, 1.25));
    assert_eq!(crate::map_area(1920, 720, 1.25), (1370, 720));
    assert_eq!(crate::art_size(1280, 720, 1.5), 240);
}

#[test]
fn a_panel_is_wide_from_twelve_by_five_and_six_hundred_tall() {
    for (w, h, wide) in [
        (800, 480, false),
        (720, 480, false),
        (1280, 720, false),
        (1920, 1080, false),
        // Wide enough, but not the height the side panel's rows need.
        (1280, 480, false),
        (1439, 600, false),
        (1440, 600, true),
        (1600, 600, true),
        (1920, 720, true),
    ] {
        assert_eq!(crate::wide(w, h, 1.0), wide, "{w}x{h}");
    }
    assert_eq!(crate::map_area(800, 480, 1.0), (800, 480));
    assert_eq!(crate::map_area(1600, 600, 1.0), (1160, 600));
    assert_eq!(crate::art_size(800, 480, 1.0), crate::ART_SIZE);
    assert_eq!(crate::art_size(1600, 600, 1.0), crate::ART_SIZE_WIDE);
    // A panel that is not wide has the screens as they always were.
    let osd = osd(TestHost::new());
    assert!(!osd.ui.global::<Screen<'_>>().get_wide());
    let mut osd = wide_osd(TestHost::new());
    assert!(osd.ui.global::<Screen<'_>>().get_wide());
    // The whole frame is the panel's.
    let mut sink = Sink::default();
    osd.invalidate();
    assert!(osd.tick(false, &mut sink));
    assert_eq!(sink.0, [(0, 600)]);
}

#[test]
fn the_wide_home_walks_its_tiles_as_they_are_read() {
    let mut osd = wide_osd(TestHost::new());
    // No phone: Connect at the left, Map large beside it, Phones over
    // Settings at the right.
    assert_eq!(round(&mut osd), ["connect", "map", "phones", "settings"]);
    osd.host_mut().map_offered = false;
    tick(&mut osd);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(round(&mut osd), ["connect", "phones", "settings"]);
    osd.host_mut().map_offered = true;
    // A session, and something playing: the phone, what plays across the
    // top, then Map, Phones and Settings under it.
    {
        let host = osd.host_mut();
        host.status = "CarPlay: Alex's iPhone".into();
        host.backgrounded = true;
    }
    playing(&mut osd);
    goto(&mut osd, SETTINGS);
    goto(&mut osd, HOME);
    assert_eq!(
        round(&mut osd),
        ["resume", "media", "map", "phones", "settings"]
    );
    // The tiles open what they did: what plays, with the position on the
    // tile already.
    assert_ne!(prop!(osd, get_media_elapsed), "");
    turn_to(&mut osd, "media");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), MEDIA);
    assert_eq!(round(&mut osd), ["back", "prev", "play", "next"]);
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (HOME, "media".into()));
}

#[test]
fn wide_settings_lists_its_sections_beside_the_one_shown() {
    let mut osd = wide_osd(with_outputs());
    goto(&mut osd, SETTINGS);
    // The list is Settings' own screen: the ring walks the sections.
    assert_eq!(
        round(&mut osd),
        ["back", "connection", "audio", "video", "map", "system"]
    );
    turn_to(&mut osd, "audio");
    press(&mut osd, OsdKey::Ok);
    assert_eq!((screen(&osd), ring(&osd)), (AUDIO, "back".into()));
    // Beside a section the list is for touch: the ring walks the
    // section's rows only, two by two as they are read.
    assert_eq!(
        round(&mut osd),
        [
            "back",
            "volume",
            "music",
            "navigation",
            "alerts",
            "calls",
            "buffer",
            "output"
        ]
    );
    // A row is picked as on any panel.
    turn_to(&mut osd, "volume");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 4);
    press(&mut osd, OsdKey::Ok);
    assert_eq!(pick(&osd).0, 0);
    // Back: the list, the ring on the section left.
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (SETTINGS, "audio".into()));
    // A tap on another section beside the one shown goes straight to it,
    // and Back then finds the ring on that one.
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), AUDIO);
    goto(&mut osd, VIDEO);
    assert_eq!(
        round(&mut osd),
        ["back", "night", "ui-size", "fps", "resolution", "dpi"]
    );
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (SETTINGS, "video".into()));
    // From one section to another, the knob starts on the back key and
    // reaches the rows in turn.
    goto(&mut osd, AUDIO);
    goto(&mut osd, SYSTEM);
    assert_eq!(ring(&osd), "back");
    let stops = round(&mut osd);
    assert_eq!(stops.first().map(String::as_str), Some("back"));
    assert!(stops.iter().any(|s| s == "power"), "{stops:?}");
    turn_to(&mut osd, "power");
    press(&mut osd, OsdKey::Ok);
    assert_eq!((screen(&osd), pick(&osd).0), (SYSTEM, 3));
    press(&mut osd, OsdKey::Back);
    // The pages under a section are whole pages, and go back to it.
    goto(&mut osd, CONNECTION);
    assert_eq!(round(&mut osd), ["back", "phones", "wireless"]);
    turn_to(&mut osd, "wireless");
    press(&mut osd, OsdKey::Ok);
    assert_eq!(screen(&osd), WIRELESS);
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (CONNECTION, "wireless".into()));
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (SETTINGS, "connection".into()));
}

#[test]
fn on_a_narrow_panel_a_section_left_for_another_keeps_the_row_that_opened_it() {
    // Only a wide panel has the list to tap beside a section.
    let mut osd = osd(TestHost::new());
    goto(&mut osd, SETTINGS);
    turn_to(&mut osd, "audio");
    press(&mut osd, OsdKey::Ok);
    goto(&mut osd, VIDEO);
    press(&mut osd, OsdKey::Back);
    assert_eq!((screen(&osd), ring(&osd)), (SETTINGS, "audio".into()));
}

#[test]
fn the_wide_map_has_its_bar_as_the_side_panel() {
    let mut osd = wide_osd(with_names());
    goto(&mut osd, MAP);
    // The window over the map: the side panel, where the map's part of
    // the panel ends.
    let side = (1160, 0, 440, 600);
    assert_eq!(window(&osd), side);
    assert_eq!(crate::map_area(1600, 600, 1.0).0, side.0);
    assert_eq!(crate::SIDE_PANEL, side.2);
    // Guiding, it is as it was: the turn has its room already.
    osd.host_mut().map_on_route = true;
    osd.host_mut().map_away = true;
    osd.host_mut().map_guide = Some(our_card(
        crate::host::NavArrow::Right,
        crate::host::NavArrow::Left,
    ));
    tick(&mut osd);
    assert!(br(&osd).get_map_guiding());
    assert_eq!(window(&osd), side);
    // The menu opens in it, its seven rows over the keys.
    press(&mut osd, OsdKey::Ok);
    assert!(br(&osd).get_map_menu_open());
    assert_eq!(window(&osd), side);
    let menu = osd.ui.global::<MapMenu<'_>>();
    let bar = osd.ui.global::<MapBar<'_>>();
    assert_eq!(menu.get_rows(), 7);
    assert!(menu.get_row_h() >= 50.0, "a finger's height");
    let rows = 7.0 * menu.get_row_h() + 6.0 * menu.get_spacing() + 2.0 * bar.get_pad();
    assert!(rows <= bar.get_keys_y(), "{rows} over the keys");
    assert_eq!(
        round(&mut osd),
        [
            "menu-goto",
            "menu-home",
            "menu-work",
            "menu-route",
            "menu-voice",
            "menu-stop",
            "menu-me"
        ]
    );
    press(&mut osd, OsdKey::Back);
    assert!(!br(&osd).get_map_menu_open());
    // The volume bar shows inside the panel: the window stays, and the
    // map beside it is never left without its side.
    osd.host_mut().volume_gen += 1;
    assert_eq!(window(&osd), side);
    osd.tick(true, &mut Sink::default());
    assert!(br(&osd).get_volume_bar());
    let bar = osd.ui.global::<VolumeBar<'_>>();
    assert!(bar.get_x() >= 1160.0 && bar.get_x() + bar.get_width() <= 1600.0);
    assert!(bar.get_y() + bar.get_height() <= 600.0);
    assert_eq!(window(&osd), side);
}

#[test]
fn the_wide_card_is_a_side_panel_and_the_band_over_the_camera() {
    let mut osd = wide_osd(with_camera());
    guiding(&mut osd);
    tick(&mut osd);
    assert!(card(&osd));
    // On the screens: the side panel, full height.
    let card_box = |osd: &Osd<TestHost>| {
        let b = osd.ui.global::<NavCardBox<'_>>();
        (b.get_x(), b.get_y(), b.get_width(), b.get_height())
    };
    assert_eq!(card_box(&osd), (1160.0, 0.0, 440.0, 600.0));
    // Over the camera's picture: the band, as on any panel, after the
    // column.
    goto(&mut osd, VIDEO);
    goto(&mut osd, CAMERA);
    let over = |osd: &mut Osd<TestHost>| osd.tick(true, &mut Sink::default());
    over(&mut osd);
    assert_eq!(osd.over_video().map(|r| r.x), Some(1600 - 180));
    advance(&mut osd, CAMERA_PANEL_MS);
    over(&mut osd);
    assert!(card(&osd));
    assert_eq!(
        osd.over_video(),
        Some(Rect {
            x: 0,
            y: 0,
            width: 1600,
            height: 88
        })
    );
    // The volume bar: over the middle of the pages' bar, where only words
    // are under it; left of the card while that has the side.
    let mut osd = wide_osd(TestHost::new());
    osd.host_mut().volume_gen += 1;
    let bar = Rect {
        x: 560,
        y: 0,
        width: 480,
        height: 64,
    };
    assert_eq!(osd.over_video(), Some(bar));
    guiding(&mut osd);
    tick(&mut osd);
    assert!(card(&osd));
    assert_eq!(osd.over_video(), Some(Rect { x: 340, ..bar }));
}

#[test]
fn wide_go_to_types_beside_what_it_finds() {
    use crate::host::RouteStage;
    let mut osd = wide_osd(with_names());
    goto(&mut osd, MAP);
    goto(&mut osd, DEST);
    // Nothing recent: the keyboard, which is the remote's as on any
    // panel -- the arrows move its ring, never a row's.
    assert!(br(&osd).get_dest_typing());
    press(&mut osd, OsdKey::Right);
    assert_eq!(osk_pos(&osd), (1, 0));
    assert_eq!(ring(&osd), "");
    for c in "gar".chars() {
        typed(&mut osd, c);
    }
    assert_eq!(prop!(osd, get_dest_query), "gar");
    // Every match is listed beside the keyboard, a tap away: the third
    // too, which a narrow panel shows only in the list.
    assert_eq!(dest_rows(&osd, false).len(), 3);
    osd.host_mut().map_stages = [RouteStage::Finding, RouteStage::Found].into();
    br(&osd).invoke_dest_pick(2);
    tick(&mut osd);
    assert!(osd.host().has(&Call::MapGo(2)));
}
