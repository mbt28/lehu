// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! Every screen drawn into a PPM file, to look at rather than to assert:
//! `LEHU_SHOTS=<dir> cargo test -p lehu-ui shots -- --ignored`, for an
//! 800 x 480 panel, or the one `LEHU_SHOTS_SIZE` names (`1600x600`).

use super::*;
use crate::host::{
    AudioOutput, BtDevice, KnownDevice, Media, NavArrow, NavCard, Prompt, PromptKind,
};
use crate::keys::OsdKey;
use crate::test_host::TestHost;

/// The panel the shots are of, pixels.
fn size() -> (u32, u32) {
    std::env::var("LEHU_SHOTS_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((800, 480))
}

/// The factor the screens are drawn at on that panel, as Auto picks.
fn scale() -> f32 {
    crate::scale(size().0, size().1, lehu_core::settings::UiSize::Auto)
}

struct Frame {
    pixels: Vec<u16>,
    width: u32,
}

impl Surface for Frame {
    fn write_rect(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[Rgb565Pixel],
        stride: usize,
    ) {
        assert_eq!(stride, self.width as usize);
        for row in 0..height as usize {
            let to = (y as usize + row) * stride + x as usize;
            let from = &pixels[row * stride..row * stride + width as usize];
            for (d, p) in self.pixels[to..to + width as usize].iter_mut().zip(from) {
                *d = p.0;
            }
        }
    }
}

struct Shot {
    osd: Osd<TestHost>,
    frame: Frame,
    dir: std::path::PathBuf,
}

impl Shot {
    fn new(host: TestHost) -> Self {
        let (w, h) = size();
        let mut s = Self {
            osd: Osd::new(host, w, h, Rotate::None).unwrap(),
            frame: Frame {
                pixels: vec![0; (w * h) as usize],
                width: w,
            },
            dir: std::env::var("LEHU_SHOTS").unwrap().into(),
        };
        s.tick();
        s
    }
    fn tick(&mut self) {
        for _ in 0..3 {
            self.osd.tick(false, &mut self.frame);
        }
    }
    fn bridge(&self) -> Bridge<'_> {
        self.osd.ui.global::<Bridge<'_>>()
    }
    fn goto(&mut self, screen: i32) {
        self.bridge().set_screen(screen);
        self.tick();
    }
    fn key(&mut self, k: OsdKey) {
        self.osd.key(k, None, 1);
        self.tick();
    }
    fn keys(&mut self, k: OsdKey, n: usize) {
        for _ in 0..n {
            self.key(k);
        }
    }
    /// As after a touch: no ring left from earlier keys on the next switch.
    fn forget_keys(&mut self) {
        self.osd.st.skew += KEY_RECENT_MS + 1;
        self.tick();
    }
    fn save(&mut self, name: &str) {
        self.tick();
        let (w, h) = size();
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        for &p in &self.frame.pixels {
            let r = ((p >> 11) & 0x1f) as u8;
            let g = ((p >> 5) & 0x3f) as u8;
            let b = (p & 0x1f) as u8;
            out.extend([r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]);
        }
        std::fs::write(self.dir.join(format!("{name}.ppm")), out).unwrap();
    }
}

/// No phone, the clock at 14:32.
fn base_host() -> TestHost {
    let mut h = TestHost::new();
    h.local_time = Some((14 * 60 + 32) * 60_000);
    h
}

/// A CarPlay session waiting behind the screens, music playing, three
/// phones known, two remotes paired, a camera and two outputs.
fn phone_host() -> TestHost {
    let mut h = base_host();
    h.status = "CarPlay: Alex's iPhone".into();
    h.link_wifi = true;
    h.backgrounded = true;
    h.media = Media {
        available: true,
        title: "Night Drive".into(),
        artist: "The Long Roads".into(),
        album: "Open Roads".into(),
        duration_ms: 354_000,
        position_ms: 134_000,
        position_at: lehu_core::clock::now_ms(),
        playing: true,
    };
    h.media_gen += 1;
    // The art at the size the program decodes it to for this panel.
    let side = crate::art_size(size().0, size().1, scale());
    let mut rgb = Vec::new();
    for y in 0..side {
        for x in 0..side {
            rgb.extend([(x * 255 / side) as u8, 60, (y * 255 / side) as u8]);
        }
    }
    h.art = Some(crate::host::Art::from_rgb(side, side, &rgb));
    let phone = |id: &str, name: &str, detail: &str, active, nearby| KnownDevice {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        active,
        nearby,
    };
    h.devices = vec![
        phone("a", "Alex's iPhone", "Connected - CarPlay", true, false),
        phone("b", "Pixel 8", "Nearby - Android Auto", false, true),
        phone("c", "Work iPhone", "Not here - CarPlay", false, false),
    ];
    h.devices_gen += 1;
    let bt = |id: &str, name: &str, detail: &str, connected| BtDevice {
        id: id.into(),
        name: name.into(),
        detail: detail.into(),
        connected,
    };
    h.bt_paired = vec![
        bt("k", "Rotary remote", "Connected", true),
        bt("j", "Keyboard", "Paired", false),
    ];
    h.bt_found = vec![bt("f", "Media remote", "Remote control", false)];
    h.bt_summary = "2 paired".into();
    h.bt_gen += 1;
    h.camera_present = true;
    h.settings.camera.key = 67;
    h.outputs = vec![
        AudioOutput {
            device: "hw:0,0".into(),
            label: "Built-in speaker".into(),
            active: true,
        },
        AudioOutput {
            device: "hw:CARD=Device,DEV=0".into(),
            label: "USB Audio Device".into(),
            active: false,
        },
    ];
    h.link = lehu_wifi::Link {
        up: true,
        channel: Some(lehu_wifi::Channel {
            mhz: 5180,
            width_mhz: 80,
        }),
        station: None,
        stations: 0,
        tx_bytes: 0,
        rx_bytes: 0,
    };
    h
}

fn night_host() -> TestHost {
    let mut h = phone_host();
    h.settings.display.night_mode = lehu_core::settings::NightMode::Night;
    h
}

fn guide(h: &mut TestHost, arrow: NavArrow, maneuver: &str) {
    h.nav = NavCard {
        active: true,
        arrow,
        maneuver: maneuver.into(),
        distance: "350 m".into(),
        road: "Hauptstrasse".into(),
        eta: "14:52".into(),
        eta_note: "arrival".into(),
        then: NavArrow::None,
    };
    h.nav_gen += 1;
}

#[test]
#[ignore]
fn shots() {
    // ── home ──
    let mut s = Shot::new(base_host());
    s.save("01-home-idle");
    s.key(OsdKey::Next);
    s.save("02-home-idle-ring");

    let mut s = Shot::new(phone_host());
    s.save("03-home-session");
    s.keys(OsdKey::Next, 4);
    s.save("04-home-ring");
    s.osd.host_mut().media.available = false;
    s.osd.host_mut().media_gen += 1;
    s.forget_keys();
    s.goto(SETTINGS);
    s.goto(HOME);
    s.save("05-home-session-nothing-playing");

    let mut s = Shot::new(phone_host());
    guide(s.osd.host_mut(), NavArrow::Left, "Turn left");
    s.tick();
    s.save("06-home-nav");

    // ── settings ──
    let mut s = Shot::new(phone_host());
    s.goto(SETTINGS);
    s.save("07-settings");
    s.goto(CONNECTION);
    s.save("64-connection");
    s.goto(SYSTEM);
    s.save("65-system");
    // Back, Night: the knob starts choosing and turns.
    s.goto(VIDEO);
    s.keys(OsdKey::Next, 2);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Prev);
    s.save("08-video-night-choosing");
    s.key(OsdKey::Back);
    s.goto(AUDIO);
    s.keys(OsdKey::Next, 1);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Next);
    s.save("09-audio-volume-changing");
    s.key(OsdKey::Ok);
    s.goto(SYSTEM);
    s.keys(OsdKey::Next, 3);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Left);
    s.osd.st.skew += VOLUME_BAR_MS;
    s.save("10-system-power-choosing");
    s.key(OsdKey::Back);
    s.forget_keys();

    // ── info ──
    let mut h = phone_host();
    h.link_usb = true;
    h.load = lehu_core::sysinfo::Load {
        mem_total_kb: 54 * 1024,
        mem_available_kb: 31 * 1024,
        own_rss_kb: 10 * 1024,
        cpu_total: 1000,
        cpu_idle: 800,
        own_ticks: 10,
    };
    let mut s = Shot::new(h);
    s.goto(SYSTEM);
    s.goto(INFO);
    s.tick();
    {
        let h = s.osd.host_mut();
        h.load.cpu_total = 1100;
        h.load.cpu_idle = 860;
        h.load.own_ticks = 13;
        h.video = 625_000;
    }
    s.osd.st.skew += 1000;
    s.tick();
    s.save("66-info");

    // ── the pages under Settings ──
    let mut s = Shot::new(phone_host());
    s.goto(SETTINGS);
    s.goto(AUDIO);
    s.save("12-audio");
    // Back, the volume, the four levels, the buffer, Output.
    s.keys(OsdKey::Next, 8);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Next);
    s.save("13-audio-output-choosing");
    s.goto(VIDEO);
    s.save("14-video");
    s.goto(WIRELESS);
    s.save("15-wireless");
    s.goto(ACCESS_POINT);
    s.save("16-access-point");
    s.goto(LINK);
    s.save("17-link-speed");
    s.goto(BLUETOOTH);
    s.save("18-bluetooth");
    s.bridge().invoke_bt_open("k".into());
    s.goto(BT_DEVICE);
    s.save("19-bluetooth-device");

    let mut s = Shot::new(phone_host());
    s.goto(SETTINGS);
    s.goto(DEVICES);
    s.save("20-phones");
    s.keys(OsdKey::Next, 3);
    s.key(OsdKey::Ok);
    s.save("21-phones-choosing");
    s.key(OsdKey::Right);
    s.key(OsdKey::Ok);
    s.save("22-dialog-forget");

    // ── update ──
    use crate::host::{UpdateOutcome, UpdateStage};
    let mut s = Shot::new(phone_host());
    s.goto(SYSTEM);
    s.keys(OsdKey::Next, 1);
    s.save("50-system-update-row");
    s.forget_keys();
    s.goto(UPDATE);
    s.save("51-update");
    s.goto(UPDATE_PHONE);
    let serve = |u: &mut crate::host::Update| {
        u.serving = true;
        u.ssid = "LEHU".into();
        u.passphrase = "lehu1234".into();
        u.url = "http://192.168.9.1:8080/".into();
    };
    serve(&mut s.osd.host_mut().update);
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("52-update-phone");
    {
        let u = &mut s.osd.host_mut().update;
        u.stage = UpdateStage::Receiving;
        u.received = 12 << 20;
        u.size = 37 << 20;
        u.can_cancel = true;
    }
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("53-update-phone-receiving");
    {
        let u = &mut s.osd.host_mut().update;
        u.stage = UpdateStage::Ready;
        u.new_version = "22.0.1-20261108095815".into();
        u.notes = "Faster start, a fix for wireless Android Auto".into();
        u.size_kb = 37 * 1024;
        u.restart = true;
    }
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("54-update-ready");
    s.bridge().invoke_update_cancel();
    s.tick();
    s.save("63-update-cancel-dialog");
    s.bridge().invoke_prompt_cancel();
    s.tick();
    s.bridge().invoke_update_install();
    s.tick();
    s.save("55-update-install-dialog");
    s.bridge().invoke_prompt_accept();
    {
        let u = &mut s.osd.host_mut().update;
        u.stage = UpdateStage::Installing;
        u.can_cancel = false;
        u.restart = false;
        u.percent = 40;
        u.message = "Receiving the update: 11 of 27 parts".into();
    }
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("56-update-installing");
    {
        let u = &mut s.osd.host_mut().update;
        u.stage = UpdateStage::Failed;
        u.message = "The update is not signed with LEHU OS's key".into();
    }
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("57-update-failed");
    let mut h = phone_host();
    h.update.available = false;
    let mut s = Shot::new(h);
    s.goto(SYSTEM);
    s.keys(OsdKey::Next, 1);
    s.save("58-system-update-not-available");
    let mut h = base_host();
    h.update.outcome = UpdateOutcome::Updated("22.0.1-20261108095815".into());
    let mut s = Shot::new(h);
    s.save("59-update-outcome");
    let mut h = night_host();
    h.update.outcome = UpdateOutcome::Interrupted;
    let mut s = Shot::new(h);
    s.save("60-update-interrupted-night");
    s.bridge().invoke_prompt_cancel();
    s.goto(SETTINGS);
    s.goto(UPDATE);
    s.goto(UPDATE_PHONE);
    serve(&mut s.osd.host_mut().update);
    s.osd.host_mut().update_gen += 1;
    s.tick();
    s.save("61-update-phone-night");

    // ── now playing ──
    let mut s = Shot::new(phone_host());
    s.goto(MEDIA);
    s.keys(OsdKey::Next, 2);
    s.save("23-media");
    let mut s = Shot::new(phone_host());
    guide(s.osd.host_mut(), NavArrow::Roundabout, "Roundabout, exit 2");
    s.goto(MEDIA);
    s.save("24-media-nav");

    // ── the editor, the dialogs, the volume bar ──
    let mut s = Shot::new(phone_host());
    s.goto(WIRELESS);
    s.bridge().invoke_edit_field(2);
    s.tick();
    s.save("25-editor");

    let mut s = Shot::new(phone_host());
    s.osd.host_mut().bt_prompt = Prompt {
        kind: PromptKind::Code,
        title: "Pair Rotary remote".into(),
        code: "482 913".into(),
        hint: "Type this code on the keyboard, then press Enter.".into(),
        accept: String::new(),
    };
    s.osd.host_mut().bt_gen += 1;
    s.tick();
    s.save("26-dialog-code");
    s.osd.host_mut().bt_prompt = Prompt {
        kind: PromptKind::Question,
        title: "Pair Keyboard?".into(),
        code: String::new(),
        hint: "Confirm that the keyboard shows 482913.".into(),
        accept: "Pair".into(),
    };
    s.osd.host_mut().bt_gen += 1;
    s.tick();
    s.save("27-dialog-question");

    let mut s = Shot::new(phone_host());
    s.goto(SETTINGS);
    s.osd.host_mut().volume_gen += 1;
    s.tick();
    s.save("28-volume-bar");

    // ── night ──
    let mut s = Shot::new(night_host());
    s.save("29-home-night");
    s.goto(VIDEO);
    s.keys(OsdKey::Next, 2);
    s.save("30-video-night");
    let mut s = Shot::new(night_host());
    guide(s.osd.host_mut(), NavArrow::SlightRight, "Bear right");
    s.goto(MEDIA);
    s.save("31-media-nav-night");
    s.goto(SETTINGS);
    s.goto(DEVICES);
    s.keys(OsdKey::Next, 3);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Right);
    s.key(OsdKey::Ok);
    s.save("32-dialog-forget-night");

    // ── every turn arrow ──
    for (i, (arrow, words)) in [
        (NavArrow::Straight, "Straight on"),
        (NavArrow::SlightLeft, "Bear left"),
        (NavArrow::SharpLeft, "Sharp left"),
        (NavArrow::Right, "Turn right"),
        (NavArrow::SharpRight, "Sharp right"),
        (NavArrow::UTurn, "U-turn"),
        (NavArrow::Arrive, "Arrive"),
        (NavArrow::None, "Ferry"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut s = Shot::new(base_host());
        guide(s.osd.host_mut(), arrow, words);
        s.goto(SETTINGS);
        s.save(&format!("40-nav-arrow-{i}"));
    }

    // ── the map's bar: plain, and guiding (the map itself is on the video
    // plane, so black here) ──
    let mut s = Shot::new(base_host());
    s.goto(MAP);
    s.save("70-map-bar");
    let mut s = Shot::new(base_host());
    s.osd.host_mut().map_guide = Some(NavCard {
        active: true,
        arrow: NavArrow::Left,
        maneuver: "Turn left".into(),
        distance: "350 m".into(),
        road: "Avenue de la Porte-Neuve".into(),
        eta: "14:32".into(),
        eta_note: "4 min, 3.6 km".into(),
        then: NavArrow::None,
    });
    s.osd.host_mut().map_speed = Some((47, Some(50)));
    s.goto(MAP);
    s.save("71-map-guiding");
    s.osd.host_mut().map_speed = Some((58, Some(50)));
    s.goto(MAP);
    s.save("72-map-over-the-limit");

    // ── Map > Go to: the bar's keys, then the destination screen ──
    let names = |host: &mut TestHost| {
        let d = |name: &str, detail: &str, place: bool| crate::host::Destination {
            name: name.into(),
            detail: detail.into(),
            place,
        };
        host.map_can_search = true;
        host.map_names = vec![
            d("Kirchberg", "Luxembourg, 3.1 km", true),
            d("Rue de Kirchberg", "Luxembourg, 3.4 km", false),
            d("Kirchbierg", "Mamer, 9.8 km", false),
            d("Avenue John F. Kennedy", "Luxembourg, 3.6 km", false),
        ];
        host.map_recent = vec![
            d("Boulevard Robert Schuman", "Luxembourg, 2.2 km", false),
            d("Gare", "Luxembourg, 1.2 km", true),
        ];
    };
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.goto(MAP);
    s.save("73-map-bar-go-to");
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.osd.host_mut().map_on_route = true;
    s.osd.host_mut().map_guide = Some(NavCard {
        active: true,
        arrow: NavArrow::Right,
        maneuver: "Turn right".into(),
        distance: "1.2 km".into(),
        road: "Avenue John F. Kennedy".into(),
        eta: "14:32".into(),
        eta_note: "6 min, 4.1 km".into(),
        then: NavArrow::None,
    });
    s.osd.host_mut().map_speed = Some((47, Some(50)));
    s.goto(MAP);
    s.save("74-map-guiding-stop");
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.goto(MAP);
    s.goto(DEST);
    s.save("75-go-to-recent");
    s.bridge().invoke_dest_type();
    s.tick();
    s.save("76-go-to-typing");
    // After "kirch" only b leads anywhere (Kirchberg, Kirchbierg): the
    // other letters faint.
    for c in "kirch".chars() {
        if c == 'h' {
            s.osd.host_mut().map_letters = Some(1 << (b'b' - b'a'));
        }
        s.bridge().invoke_osk_key(c.to_string().into());
        s.tick();
    }
    s.save("77-go-to-typed");
    s.bridge().invoke_osk_ok();
    s.tick();
    s.save("78-go-to-list");
    s.bridge().invoke_dest_pick(0);
    s.tick();
    s.save("79-go-to-finding");
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.osd.host_mut().map_recent.clear();
    s.osd.host_mut().map_route_note = "No road near the destination".into();
    s.osd.host_mut().map_stages = [crate::host::RouteStage::Failed].into();
    s.goto(MAP);
    s.goto(DEST);
    s.bridge().invoke_osk_key("k".into());
    s.tick();
    s.bridge().invoke_dest_pick(0);
    s.tick();
    s.tick();
    s.save("80-go-to-no-route");

    // ── the map's fixed keys, its menu, Home and Work ──
    let card = |arrow, then, maneuver: &str, distance: &str, road: &str| NavCard {
        active: true,
        arrow,
        maneuver: maneuver.into(),
        distance: distance.into(),
        road: road.into(),
        eta: "14:41".into(),
        eta_note: "9 min, 4.1 km".into(),
        then,
    };
    let routed = |h: &mut TestHost| {
        names(h);
        h.map_on_route = true;
        h.map_guide = Some(card(
            NavArrow::Right,
            NavArrow::None,
            "Turn right",
            "1.2 km",
            "Avenue John F. Kennedy",
        ));
        h.map_speed = Some((47, Some(50)));
    };
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.goto(MAP);
    s.save("81-map-bar");
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().map_guide = Some(card(
        NavArrow::SlightLeft,
        NavArrow::None,
        "Bear left",
        "350 m",
        "Boulevard Grande-Duchesse Charlotte",
    ));
    s.goto(MAP);
    s.save("82-map-guiding-long-road");
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.osd.host_mut().settings.map.home = Some(lehu_core::settings::MapPlace {
        name: "Rue de la Gare".into(),
        town: "Luxembourg".into(),
        at: "49.6, 6.13".into(),
    });
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Next);
    s.save("83-map-menu");
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().map_away = true;
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.save("84-map-menu-routed");
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.goto(MAP);
    s.bridge().invoke_map_menu(true);
    s.tick();
    s.bridge().invoke_map_menu_pick(3);
    s.tick();
    s.save("85-go-to-set-home");
    s.bridge().invoke_dest_pick(1);
    s.tick();
    s.save("86-map-home-set");
    s.bridge().invoke_map_menu(true);
    s.tick();
    s.bridge().invoke_map_menu_pick(4);
    s.tick();
    s.bridge().invoke_dest_pick(0);
    s.tick();
    s.bridge().invoke_map_menu(true);
    s.tick();
    s.bridge().invoke_map_menu_pick(2);
    s.tick();
    s.save("87-go-to-change-home");
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().map_guide = Some(card(
        NavArrow::Right,
        NavArrow::Left,
        "Turn right",
        "200 m",
        "Rue Goethe",
    ));
    s.goto(MAP);
    s.save("88-map-then");
    s.osd.host_mut().settings.map.voice = false;
    s.osd.host_mut().map_away = true;
    s.tick();
    s.save("89-map-muted-away");
    let mut s = Shot::new(base_host());
    s.osd.host_mut().map_guide = Some(NavCard {
        active: true,
        arrow: NavArrow::Arrive,
        distance: "Arrived".into(),
        maneuver: "Avenue John F. Kennedy".into(),
        road: "Luxembourg".into(),
        ..NavCard::default()
    });
    s.goto(MAP);
    s.save("90-map-arrived");
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().map_guide = Some(card(
        NavArrow::Right,
        NavArrow::Left,
        "Turn right",
        "200 m",
        "Rue Goethe",
    ));
    s.save("91-home-our-card");
    let mut s = Shot::new(night_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().settings.map.home = Some(lehu_core::settings::MapPlace {
        name: "Rue de la Gare".into(),
        town: "Luxembourg".into(),
        at: "49.6, 6.13".into(),
    });
    s.goto(MAP);
    s.save("92-map-guiding-night");
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 2);
    s.save("93-map-menu-night");

    // ── Go to: the nearest fuel, parking and charging ──
    let nearby = |h: &mut TestHost| {
        use crate::host::Nearby;
        let d = |name: &str, detail: &str| crate::host::Destination {
            name: name.into(),
            detail: detail.into(),
            place: false,
        };
        names(h);
        h.map_nearby = vec![
            (Nearby::Fuel, d("Aral Bertrange", "Aral · 1.2 km")),
            (Nearby::Fuel, d("Shell Strassen", "Shell · 2.4 km")),
            (
                Nearby::Fuel,
                d("Station Total Helfent", "TotalEnergies · 3.0 km"),
            ),
            (Nearby::Fuel, d("Q8 Route d'Arlon", "Q8 · 3.8 km")),
            (Nearby::Fuel, d("Esso Mamer", "Esso · 6.1 km")),
            (
                Nearby::Parking,
                d("Parking Knuedler", "Underground, 400 spaces · 350 m"),
            ),
            (
                Nearby::Charging,
                d("Chargy Gare", "4 points, 22 kW · 900 m"),
            ),
            (Nearby::Charging, d("Charging station", "2 points · 1.4 km")),
        ];
    };
    let mut s = Shot::new(base_host());
    nearby(s.osd.host_mut());
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 2);
    s.save("94-go-to-nearby");
    s.key(OsdKey::Ok);
    s.save("95-go-to-nearest-fuel");
    let mut s = Shot::new(night_host());
    nearby(s.osd.host_mut());
    s.goto(MAP);
    s.goto(DEST);
    s.bridge().invoke_dest_nearby(3);
    s.tick();
    s.save("96-go-to-nearest-charging-night");

    // ── the map's menu: Route's choices ──
    let mut s = Shot::new(base_host());
    names(s.osd.host_mut());
    s.osd
        .host_mut()
        .persist("map.avoid-motorways", toml::Value::Boolean(true))
        .unwrap();
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 3);
    s.save("97-map-menu-route");
    s.key(OsdKey::Ok);
    s.key(OsdKey::Next);
    s.key(OsdKey::Ok);
    s.save("98-map-route-choices");
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd.host_mut().map_away = true;
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 5);
    s.save("99-map-menu-seven-rows");

    // ── speed cameras ──
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.osd
        .host_mut()
        .persist("map.speed-cameras", toml::Value::Boolean(true))
        .unwrap();
    s.osd.host_mut().map_camera = Some(340);
    s.osd.host_mut().map_away = true;
    s.goto(MAP);
    s.save("100-map-guiding-camera");
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 5);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Prev);
    s.save("101-map-route-cameras");

    // ── the route shown whole ──
    let preview = |h: &mut TestHost| {
        names(h);
        h.map_stages = [crate::host::RouteStage::Preview].into();
        h.map_preview = Some(crate::host::RoutePreview {
            name: "Boulevard Grande-Duchesse Charlotte".into(),
            distance: "12 km".into(),
            time: "1 h 05 min".into(),
            eta: "15:37".into(),
        });
    };
    let mut s = Shot::new(base_host());
    preview(s.osd.host_mut());
    s.goto(MAP);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Ok);
    s.keys(OsdKey::Next, 2);
    s.key(OsdKey::Ok);
    s.save("102-map-preview");
    s.key(OsdKey::Next);
    s.save("103-map-preview-cancel");
    let mut s = Shot::new(night_host());
    preview(s.osd.host_mut());
    s.osd.host_mut().map_preview.as_mut().unwrap().name = "Kirchberg".into();
    s.goto(MAP);
    s.goto(DEST);
    s.bridge().invoke_dest_pick(0);
    s.tick();
    s.osd.st.skew += 3000;
    s.tick();
    s.save("104-map-preview-night-touch");

    // ── Settings > Map: the regions on the card ──
    let regions = |h: &mut TestHost| {
        let region = |dir: &str, name: &str, state| crate::host::MapRegion {
            dir: dir.into(),
            name: name.into(),
            state,
            current: false,
        };
        h.map_regions = vec![
            region("/maps/hungary", "Hungary", crate::host::RegionState::Ready),
            region(
                "/maps/luxembourg",
                "Luxembourg",
                crate::host::RegionState::Ready,
            ),
            region(
                "/maps/austria",
                "Austria",
                crate::host::RegionState::NeedsNewer,
            ),
            region(
                "/maps/slovakia",
                "Slovakia",
                crate::host::RegionState::Damaged,
            ),
        ];
        h.settings.map.dir = "/maps/hungary".into();
    };
    let mut s = Shot::new(phone_host());
    regions(s.osd.host_mut());
    s.goto(SETTINGS);
    s.save("105-settings-map-row");
    s.goto(MAP_SETTINGS);
    s.save("106-map-settings");
    // The knob: Region, Enter, a turn on to Luxembourg, then to a region
    // that cannot be taken.
    s.keys(OsdKey::Next, 2);
    s.key(OsdKey::Ok);
    s.key(OsdKey::Next);
    s.save("107-map-region-choosing");
    s.keys(OsdKey::Next, 2);
    s.save("108-map-region-damaged");
    s.key(OsdKey::Ok);
    s.save("109-map-region-kept");
    let mut s = Shot::new(night_host());
    regions(s.osd.host_mut());
    s.osd.host_mut().map_voice = false;
    s.goto(MAP_SETTINGS);
    s.save("110-map-settings-no-voice-night");
    let mut s = Shot::new(base_host());
    s.goto(MAP_SETTINGS);
    s.save("111-map-settings-no-region");
    let mut s = Shot::new(base_host());
    s.osd.host_mut().map_note = "Map needs a newer LEHU".into();
    s.goto(MAP);
    s.save("112-map-needs-newer");
    s.osd.host_mut().map_note = "Map damaged: copy Hungary again".into();
    s.tick();
    s.save("113-map-damaged");

    // ── the volume bar over the map's bar and over the pages; the
    // keyboard beside the navigation card ──
    let mut s = Shot::new(base_host());
    routed(s.osd.host_mut());
    s.goto(MAP);
    s.osd.host_mut().volume_gen += 1;
    s.tick();
    s.save("114-map-volume-bar");
    let mut s = Shot::new(phone_host());
    guide(s.osd.host_mut(), NavArrow::Left, "Turn left");
    s.goto(VIDEO);
    s.osd.host_mut().volume_gen += 1;
    s.tick();
    s.save("115-video-nav-volume-bar");
    let mut s = Shot::new(phone_host());
    names(s.osd.host_mut());
    guide(s.osd.host_mut(), NavArrow::Left, "Turn left");
    s.goto(MAP);
    s.goto(DEST);
    s.bridge().invoke_dest_type();
    s.tick();
    for c in "kirch".chars() {
        s.bridge().invoke_osk_key(c.to_string().into());
        s.tick();
    }
    s.save("116-go-to-typed-nav");
}
