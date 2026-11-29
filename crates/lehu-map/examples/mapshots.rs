// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! Shots of the map made with no display, as LEHU writes them out with
//! `LEHU_SHOT_DIR` on a board, for scripts/map-shot.py to compose: the
//! same views on a panel the right way up and on one mounted on its side,
//! to hold one against the other.
//!
//!     mapshots REGION_DIR OUT_DIR [--panel WxH] [--area WxH] [--zoom Z]
//!              [--at "LAT, LON"] [--track DRIVE.gpx] [--turn 0,90,270]
//!
//! `--panel` is the screens' size as the user sees them (1600x600),
//! `--area` the part of them the map has (1160x600). In `OUT_DIR` a
//! folder a view and turn, `<view>-<turn>`, each with `shot.txt` and
//! `shot-canvas.bin`: north up, heading up along a route with the marker
//! (`--track` gives the route and the place), and the same at night.
//! Then, for each: `scripts/map-shot.py OUT_DIR/<view>-<turn> <view>.png`.

use std::path::Path;

use lehu_core::rotate::Rotate;
use lehu_drm::CanvasFormat;
use lehu_map::offscreen::{Offscreen, Picture, Scene};
use lehu_map::{Marker, Track, View};

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).map(String::as_str)
}

fn size(args: &[String], name: &str, or: (u32, u32)) -> (u32, u32) {
    arg(args, name)
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or(or)
}

/// A picture as the display writes a shot: the text and the canvas.
fn write(
    dir: &Path,
    screens: (u32, u32),
    area: (u32, u32),
    p: &Picture<'_>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let (x, y, w, h) = p.window_in_buffer();
    let head = lehu_drm::shot_head(
        p.turn.size(screens.0, screens.1),
        p.turn,
        area,
        (p.buffer, p.pitch as u32, p.chroma),
        (CanvasFormat::Nv12, false),
        [x << 16, y << 16, w << 16, h << 16],
    );
    std::fs::write(dir.join("shot-canvas.bin"), p.pixels)?;
    std::fs::write(dir.join("shot.txt"), head)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let fail = |e: String| -> ! {
        eprintln!("{e}");
        std::process::exit(1)
    };
    if args.len() < 2 || args[0].starts_with('-') || args[1].starts_with('-') {
        fail(
            "usage: mapshots REGION_DIR OUT_DIR [--panel WxH] [--area WxH] [--zoom Z] [--at \"LAT, LON\"] [--track DRIVE.gpx] [--turn 0,90,270]"
                .into(),
        );
    }
    let (dir, out) = (Path::new(&args[0]), Path::new(&args[1]));
    let screens = size(&args, "--panel", (1600, 600));
    let area = size(&args, "--area", (1160, 600));
    let turns: Vec<Rotate> = arg(&args, "--turn")
        .unwrap_or("0,90,270")
        .split(',')
        .map(|t| {
            t.trim()
                .parse::<u32>()
                .ok()
                .and_then(|d| Rotate::try_from(d).ok())
                .unwrap_or_else(|| fail(format!("--turn {t}: 0, 90 or 270")))
        })
        .collect();
    let set = lehu_map::TileSet::open(dir).unwrap_or_else(|e| fail(e));
    let zoom = arg(&args, "--zoom")
        .and_then(|z| z.parse().ok())
        .unwrap_or(16)
        .clamp(set.min_zoom, set.top_zoom());
    let track = arg(&args, "--track").map(|p| {
        let text = std::fs::read_to_string(p).unwrap_or_else(|e| fail(format!("{p}: {e}")));
        Track::parse_gpx(&text).unwrap_or_else(|e| fail(e))
    });
    let line = track.as_ref().map(Track::line);
    // Where we are: a third of the way along the drive, else the place
    // asked for or the set's middle, heading north-east.
    let (at, way, step) = match &track {
        Some(t) => {
            let f = t.at(t.duration() / 3);
            ((f.x, f.y), f.heading, f.step)
        }
        None => {
            let at = match arg(&args, "--at") {
                Some(at) => lehu_map::parse_position(at)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| fail(format!("--at {at}: \"LAT, LON\""))),
                None => set.center,
            };
            (at, (700, -700), 0)
        }
    };
    drop(set);
    let view = View {
        zoom,
        x: at.0,
        y: at.1,
    };
    let dot = Scene {
        marker: Some(Marker::Dot(at.0, at.1)),
        ..Scene::default()
    };
    let guiding = Scene {
        marker: Some(Marker::Arrow(at.0, at.1, way)),
        route: line.as_deref(),
        progress: line.is_some().then_some((step, at)),
        cameras: None,
    };
    for turn in turns {
        let mut map = Offscreen::open(dir, area, turn, false).unwrap_or_else(|e| fail(e));
        let d = turn.degrees();
        let shot = |name: &str, p: &Picture<'_>| {
            let to = out.join(format!("{name}-{d}"));
            write(&to, screens, area, p).unwrap_or_else(|e| fail(format!("{}: {e}", to.display())));
            println!("{}", to.display());
        };
        shot("north", &map.north(&view, &dot));
        shot("north-route", &map.north(&view, &guiding));
        shot("guiding", &map.up(&view, way, &guiding));
        map.set_night(true);
        shot("north-night", &map.north(&view, &dot));
        shot("guiding-night", &map.up(&view, way, &guiding));
    }
}
