// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The screens on a panel mounted on its side: 1600 x 600 drawn turned
//! into a 600 x 1600 frame. What reaches the plane is the renderer's frame
//! pixel for pixel, after a whole draw and after every small one; turned
//! back it is the picture of screens that are not turned, but for the
//! shade of smoothed edges; and a small change is a small copy.

use super::*;
use crate::keys::OsdKey;
use crate::test_host::TestHost;

const W: u32 = 1600;
const H: u32 = 600;
/// What the plane holds before anything is written: no colour of the
/// screens.
const UNWRITTEN: u16 = 0xf81f;

/// The plane's buffer, as the panel scans it.
struct Panel {
    pixels: Vec<u16>,
    width: u32,
    height: u32,
    /// Pixels written and rectangles given since last asked.
    written: usize,
    rects: usize,
}

impl Panel {
    fn new(rotate: Rotate) -> Self {
        let (width, height) = rotate.size(W, H);
        Self {
            pixels: vec![UNWRITTEN; (width * height) as usize],
            width,
            height,
            written: 0,
            rects: 0,
        }
    }

    /// The picture as the user sees it: the frame turned back.
    fn upright(&self, rotate: Rotate) -> Vec<u16> {
        let mut out = Vec::with_capacity((W * H) as usize);
        for y in 0..H {
            for x in 0..W {
                let (px, py, _, _) = rotate.to_panel((x, y, 1, 1), W, H);
                out.push(self.pixels[(py * self.width + px) as usize]);
            }
        }
        out
    }
}

impl Surface for Panel {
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
        assert!(width > 0 && height > 0);
        assert!(x + width <= self.width && y + height <= self.height);
        let (w, h) = (width as usize, height as usize);
        assert_eq!(pixels.len(), (h - 1) * stride + w);
        for row in 0..h {
            let to = (y as usize + row) * stride + x as usize;
            let from = &pixels[row * stride..row * stride + w];
            for (d, p) in self.pixels[to..to + w].iter_mut().zip(from) {
                *d = p.0;
            }
        }
        self.written += w * h;
        self.rects += 1;
    }
}

/// One moment of the drive: the picture upright, and what it cost.
struct Step {
    name: &'static str,
    picture: Vec<u16>,
    written: usize,
}

struct Drive {
    osd: Osd<TestHost>,
    panel: Panel,
    rotate: Rotate,
    steps: Vec<Step>,
}

impl Drive {
    fn new(rotate: Rotate) -> Self {
        let mut host = TestHost::new();
        host.local_time = Some((14 * 60 + 32) * 60_000);
        host.camera_present = true;
        host.camera_inputs = 2;
        Self {
            osd: Osd::new(host, W, H, rotate).expect("the screens start"),
            panel: Panel::new(rotate),
            rotate,
            steps: Vec::new(),
        }
    }

    fn tick(&mut self) {
        for _ in 0..3 {
            self.osd.tick(false, &mut self.panel);
        }
    }

    /// The screens settle; the plane then holds the renderer's frame, all
    /// of it: nothing that was drawn was left out of a push.
    fn step(&mut self, name: &'static str) {
        self.tick();
        assert!(
            self.panel
                .pixels
                .iter()
                .zip(&self.osd.buffer)
                .all(|(p, b)| *p == b.0),
            "{:?} {name}: the plane is not the frame",
            self.rotate
        );
        self.steps.push(Step {
            name,
            picture: self.panel.upright(self.rotate),
            written: std::mem::take(&mut self.panel.written),
        });
        self.panel.rects = 0;
    }

    fn goto(&mut self, screen: i32) {
        self.osd.ui.global::<Bridge<'_>>().set_screen(screen);
    }

    /// The minute turns: the top bar's clock.
    fn minute(&mut self, minute: u64) {
        self.osd.st.skew += 60_000;
        self.osd.host_mut().local_time = Some(minute * 60_000);
    }
}

/// Screens and changes of every size, the same for every rotation.
fn drive(rotate: Rotate) -> Vec<Step> {
    let mut d = Drive::new(rotate);
    d.step("home");
    d.minute(14 * 60 + 33);
    d.step("clock");
    d.osd.host_mut().status = "Alex\u{2019}s iPhone plugged in".into();
    d.step("status");
    d.osd.host_mut().volume_step(1);
    d.step("volume");
    d.osd.key(OsdKey::Next, None, 1);
    d.step("ring");
    d.goto(SETTINGS);
    d.step("settings");
    d.osd.key(OsdKey::Down, None, 1);
    d.step("row");
    d.goto(AUDIO);
    d.step("audio");
    d.goto(MEDIA);
    d.step("media");
    d.goto(DEVICES);
    d.step("phones");
    d.goto(INFO);
    d.step("info");
    // The camera view: drawn while the plane is held, pushed when the
    // picture is up.
    d.goto(VIDEO);
    d.step("video");
    d.goto(CAMERA);
    d.tick();
    assert!(d.osd.st.held);
    assert_eq!(d.panel.written, 0, "held: nothing reaches the plane");
    d.osd.host_mut().volume_step(1);
    d.tick();
    assert!(d.osd.st.held);
    assert_eq!(d.panel.written, 0);
    d.osd.release_held();
    d.step("camera");
    d.goto(HOME);
    d.step("home again");
    // A whole push: one rectangle, the frame.
    d.osd.invalidate();
    d.tick();
    assert_eq!(d.panel.rects, 1);
    d.step("whole");
    d.steps
}

/// A pixel's red, green and blue, each of 255.
fn shades(p: u16) -> [u16; 3] {
    let (r, g, b) = (p >> 11, (p >> 5) & 0x3f, p & 0x1f);
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

fn written(steps: &[Step], name: &str) -> usize {
    steps
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.written)
        .expect("a step of that name")
}

#[test]
fn turned_screens_are_the_same_picture_whole_and_in_part() {
    let frame = (W * H) as usize;
    let upright = drive(Rotate::None);
    // The drive draws: whole frames, different screens, small parts.
    assert_eq!(written(&upright, "home"), frame);
    assert_eq!(written(&upright, "whole"), frame);
    assert!(upright.iter().all(|s| !s.picture.contains(&UNWRITTEN)));
    for pair in upright.windows(2) {
        if pair[1].name != "whole" {
            assert!(
                pair[0].picture != pair[1].picture,
                "{} changed nothing",
                pair[1].name
            );
            assert!(pair[1].written > 0);
        }
    }
    for rotate in [Rotate::Right, Rotate::Left] {
        let turned = drive(rotate);
        assert_eq!(turned.len(), upright.len());
        for (t, u) in turned.iter().zip(&upright) {
            assert_eq!(t.name, u.name);
            // The renderer smooths an edge along the frame's rows, which
            // are the screens' columns when turned: the curve of a rounded
            // corner and the edge of an icon come out a shade apart, and
            // nothing else differs -- no text, no flat colour, no place.
            let mut differ = 0;
            for (a, b) in t.picture.iter().zip(&u.picture) {
                if a != b {
                    differ += 1;
                    let far = shades(*a)
                        .into_iter()
                        .zip(shades(*b))
                        .map(|(x, y)| x.abs_diff(y))
                        .max()
                        .unwrap_or(0);
                    assert!(far <= 64, "{rotate:?} {}: {a:04x} for {b:04x}", t.name);
                }
            }
            assert!(
                differ <= frame / 500,
                "{rotate:?} {}: {differ} pixels differ",
                t.name
            );
        }
        // A small change is a small copy, turned or not: the clock's
        // minute, the ring moving a row on, the note in the top bar.
        for steps in [&upright, &turned] {
            for name in ["clock", "row", "status"] {
                let n = written(steps, name);
                assert!(n > 0 && n < frame / 20, "{rotate:?} {name}: {n} pixels");
            }
            assert_eq!(written(steps, "whole"), frame);
        }
        // And no larger turned than not.
        for name in ["clock", "ring", "row", "status", "volume"] {
            assert_eq!(written(&turned, name), written(&upright, name), "{name}");
        }
    }
}

#[test]
fn where_a_pixel_of_the_screens_lands_in_the_panels_frame() {
    // display.rotate by its definition, written out: pixel (X, Y) of the
    // W x H screens is at (H - 1 - Y, X) of the H x W frame for 90, at
    // (Y, W - 1 - X) for 270.
    let frame = |rotate: Rotate| {
        let mut d = Drive::new(rotate);
        d.tick();
        d.panel.pixels
    };
    let upright = frame(Rotate::None);
    let right = frame(Rotate::Right);
    let left = frame(Rotate::Left);
    assert_eq!(right.len(), upright.len());
    let at = |x: u32, y: u32| upright[(y * W + x) as usize];
    // The screens' top left corner: the frame's top right for 90, its
    // bottom left for 270.
    assert_eq!(right[599], at(0, 0));
    assert_eq!(left[(1599 * H) as usize], at(0, 0));
    // A marker: the first pixel from the top left, inside something flat
    // (no smoothed edge), whose colour the pixel opposite it through the
    // middle of the screens does not have -- where the other turn would
    // put it; and with it every flat pixel of the screens.
    let flat = |x: u32, y: u32| {
        (x > 0 && y > 0 && x < W - 1 && y < H - 1)
            && (y - 1..=y + 1).all(|v| (x - 1..=x + 1).all(|u| at(u, v) == at(x, y)))
    };
    let mut marker = None;
    let mut pinned = 0;
    for y in 0..H {
        for x in 0..W {
            if !flat(x, y) {
                continue;
            }
            let (r, l) = (
                right[(x * H + (H - 1 - y)) as usize],
                left[((W - 1 - x) * H + y) as usize],
            );
            assert_eq!((r, l), (at(x, y), at(x, y)), "pixel {x},{y}");
            pinned += 1;
            if marker.is_none() && at(x, y) != at(W - 1 - x, H - 1 - y) {
                marker = Some((x, y));
            }
        }
    }
    let (mx, my) = marker.expect("something drawn");
    assert_eq!(right[(mx * H + (599 - my)) as usize], at(mx, my));
    assert_eq!(left[((1599 - mx) * H + my) as usize], at(mx, my));
    // The opposite turn puts something else there.
    assert_ne!(left[(mx * H + (599 - my)) as usize], at(mx, my));
    assert_ne!(right[((1599 - mx) * H + my) as usize], at(mx, my));
    assert!(pinned > (W * H / 2) as usize && pinned < (W * H) as usize);
    // The shared arithmetic says the same.
    assert_eq!(
        Rotate::Right.to_panel((mx, my, 1, 1), W, H),
        (599 - my, mx, 1, 1)
    );
    assert_eq!(
        Rotate::Left.to_panel((mx, my, 1, 1), W, H),
        (my, 1599 - mx, 1, 1)
    );
}

#[test]
fn the_overlay_windows_and_touches_stay_the_screens_own() {
    // What the screens ask of the plane over a picture, and where a touch
    // lands, do not know of the turn: the display and the touch reader do.
    let mut seen = Vec::new();
    for rotate in [Rotate::None, Rotate::Right, Rotate::Left] {
        let mut d = Drive::new(rotate);
        d.tick();
        // Taps all over Home: each opens what is drawn under it.
        let mut opened = Vec::new();
        for y in (50..H as i32).step_by(100) {
            for x in (50..W as i32).step_by(100) {
                d.osd.pointer(x, y, true);
                d.tick();
                d.osd.pointer(x, y, false);
                d.tick();
                opened.push(d.osd.ui.global::<Bridge<'_>>().get_screen());
                d.goto(HOME);
                d.tick();
            }
        }
        d.osd.host_mut().volume_step(1);
        d.tick();
        seen.push((opened, d.osd.over_video(), d.osd.st.wide));
    }
    let (opened, bar, wide) = &seen[0];
    assert!(opened.contains(&SETTINGS) && opened.contains(&DEVICES));
    assert!(bar.is_some() && *wide);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0], seen[2]);
}

/// `cargo test --release -p lehu-ui timing -- --ignored --nocapture`: what
/// a whole redraw and a small one cost, turned and not.
#[test]
#[ignore = "prints timings"]
fn timing_of_turned_screens() {
    use std::time::Instant;
    for rotate in [Rotate::None, Rotate::Right, Rotate::Left] {
        let mut d = Drive::new(rotate);
        d.tick();
        let time = |d: &mut Drive, rounds: u32, change: &mut dyn FnMut(&mut Drive, u32)| {
            let mut best = f64::MAX;
            let mut sum = 0.0;
            let mut pixels = 0;
            for i in 0..rounds {
                change(d, i);
                d.panel.written = 0;
                let t = Instant::now();
                d.tick();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                best = best.min(ms);
                sum += ms;
                pixels = d.panel.written;
            }
            (sum / f64::from(rounds), best, pixels)
        };
        let screen = time(&mut d, 20, &mut |d, i| {
            d.goto(if i % 2 == 0 { SETTINGS } else { HOME });
        });
        d.goto(HOME);
        d.tick();
        let clock = time(&mut d, 50, &mut |d, i| d.minute(15 * 60 + u64::from(i)));
        let ring = time(&mut d, 50, &mut |d, _| d.osd.key(OsdKey::Next, None, 1));
        let whole = time(&mut d, 20, &mut |d, _| d.osd.invalidate());
        for (name, (mean, best, pixels)) in [
            ("screen switch", screen),
            ("clock minute", clock),
            ("ring step", ring),
            ("whole push only", whole),
        ] {
            println!(
                "rotate {:>3}: {name:<16} mean {mean:7.3} ms, best {best:7.3} ms, {pixels} pixels pushed",
                rotate.degrees()
            );
        }
    }
}
