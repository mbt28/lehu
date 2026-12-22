// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! What a picture of the map costs on the machine this runs on, made
//! upright and made turned for a panel on its side, with no display:
//! the canvases and frames are drawn into ordinary memory by the code
//! LEHU draws them with.
//!
//!     mapbench REGION_DIR [--size WxH] [--frames N] [--zoom Z]
//!              [--at "LAT, LON"] [--track DRIVE.gpx] [--turn 0,90,270]
//!              [--software] [--small-memory]
//!
//! `REGION_DIR` is a region or a tile set (the folder with `map.toml`).
//! `--size` is the part of the panel the map has, as the user sees it
//! (1160x600: beside the side panel of a 1600 x 600 one). `--track` draws
//! a drive's line as the route and puts the pictures along it. The tiles
//! decode on the video engine when the kernel has its JPEG decoder,
//! unless `--software`. `--small-memory` has the map as a head unit short
//! of memory has it (`map.small-memory`): the canvas or the frame held, not
//! both, and as many tiles kept as the picture made wants.
//!
//! For each turn it says, in milliseconds a picture: a north-up canvas
//! composed (what a pan costs each time the window leaves the canvas
//! shown; moving the window on a canvas costs nothing here), and a
//! heading-up frame with north, north-east and east up (each frame of a
//! drive, where the marker has no plane of its own). The tiles are decoded
//! before the pictures are timed; what decoding them took is said apart,
//! and so is a tile that had to be decoded again while they were timed,
//! not being kept. With `--track`, then the drive as it is shown: a
//! heading-up frame every 400 ms of it along its own way, each tile
//! decoded when it comes. At the end the most tiles kept, and the most
//! memory the program had (VmHWM), to hold `--small-memory` against.

use std::path::Path;
use std::time::{Duration, Instant};

use lehu_core::rotate::Rotate;
use lehu_map::offscreen::{Cost, Offscreen, Scene};
use lehu_map::{Marker, Track, View};

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).map(String::as_str)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let fail = |e: String| -> ! {
        eprintln!("{e}");
        std::process::exit(1)
    };
    if args.is_empty() || args[0].starts_with('-') {
        fail(
            "usage: mapbench REGION_DIR [--size WxH] [--frames N] [--zoom Z] [--at \"LAT, LON\"] [--track DRIVE.gpx] [--turn 0,90,270] [--software] [--small-memory]"
                .into(),
        );
    }
    let dir = Path::new(&args[0]);
    let size = arg(&args, "--size").map_or((1160, 600), |s| {
        let parsed = s
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        parsed.unwrap_or_else(|| fail(format!("--size {s}: WxH")))
    });
    let frames: u32 = arg(&args, "--frames")
        .and_then(|n| n.parse().ok())
        .unwrap_or(30)
        .max(1);
    let turns: Vec<Rotate> = arg(&args, "--turn")
        .unwrap_or("0,90")
        .split(',')
        .map(|t| {
            t.trim()
                .parse::<u32>()
                .ok()
                .and_then(|d| Rotate::try_from(d).ok())
                .unwrap_or_else(|| fail(format!("--turn {t}: 0, 90 or 270")))
        })
        .collect();
    let engine = !args.iter().any(|a| a == "--software");
    let small = args.iter().any(|a| a == "--small-memory");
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
    // Where the pictures are: along the drive, else about one point.
    let centre = match arg(&args, "--at") {
        Some(at) => lehu_map::parse_position(at)
            .ok()
            .flatten()
            .unwrap_or_else(|| fail(format!("--at {at}: \"LAT, LON\""))),
        None => set.center,
    };
    let place = |i: u32| -> ((i64, i64), usize) {
        match &track {
            Some(t) => {
                let f = t.at(t.duration() / 4 + u64::from(i) * 400);
                ((f.x, f.y), f.step)
            }
            // A few pixels on each time, as a drive moves.
            None => {
                let step = i64::from(i) * (3 << (22 - zoom.min(22)));
                ((centre.0 + step, centre.1 + step / 2), 0)
            }
        }
    };
    println!(
        "{}: zoom {zoom}, the map {}x{}, {frames} pictures each{}",
        set.name,
        size.0,
        size.1,
        if line.is_some() { ", with a route" } else { "" }
    );
    drop(set);
    for turn in turns {
        let mut map = Offscreen::open(dir, size, turn, engine).unwrap_or_else(|e| fail(e));
        map.set_small_memory(small);
        let (north, up) = map.tile_limits();
        let tile_bytes = map.tile_bytes();
        let mib = |tiles: usize| (tiles * tile_bytes) as f64 / (1024.0 * 1024.0);
        println!(
            "turn {:>3}: {}up to {north} tiles kept north up ({:.1} MiB), {up} heading up ({:.1} MiB)",
            turn.degrees(),
            if small { "small memory, " } else { "" },
            mib(north),
            mib(up)
        );
        let scene = |i: u32| {
            let (at, step) = place(i);
            Scene {
                marker: Some(Marker::Arrow(at.0, at.1, (700, -700))),
                route: line.as_deref(),
                progress: line.is_some().then_some((step, at)),
                cameras: None,
            }
        };
        let view = |i: u32| {
            let (at, _) = place(i);
            View {
                zoom,
                x: at.0,
                y: at.1,
            }
        };
        // Every picture once untimed: its tiles decoded, its names laid
        // out, and for the ways up that want them, its tiles swapped.
        let ways: [(&str, (i32, i32)); 3] = [
            ("north up", (0, -1024)),
            ("north-east up", (724, -724)),
            ("east up", (1024, 0)),
        ];
        let started = Instant::now();
        for i in 0..frames {
            map.north(&view(i), &scene(i));
            for (_, h) in ways {
                map.up(&view(i), h, &scene(i));
            }
        }
        let (decoded, software) = map.decoded();
        println!(
            "turn {:>3}: {decoded} tiles decoded ({}), names {}; the first pass {:.0} ms",
            turn.degrees(),
            match (&map.engine, software) {
                (Some(dev), 0) => format!("on the video engine, {dev}"),
                (Some(dev), n) => format!("{n} in software, the rest on {dev}"),
                (None, _) => "in software".into(),
            },
            if map.has_names() {
                "drawn"
            } else {
                "in the tiles"
            },
            ms(started.elapsed())
        );
        let say = |what: &str, n: u32, sum: Cost, most: Duration, swapped: u32, again: u32| {
            let n = f64::from(n);
            println!(
                "turn {:>3}: {what:<24} {:6.2} ms ({:.2} tiles, {:.2} picture, {:.2} drawing over), {:.2} at most{}{}",
                turn.degrees(),
                ms(sum.whole()) / n,
                ms(sum.tiles) / n,
                ms(sum.picture) / n,
                ms(sum.drawing) / n,
                ms(most),
                if swapped > 0 {
                    format!("; {swapped} from swapped tiles")
                } else {
                    String::new()
                },
                if again > 0 {
                    format!("; {again} tiles decoded")
                } else {
                    String::new()
                }
            );
        };
        let add = |sum: &mut Cost, most: &mut Duration, swapped: &mut u32, c: Cost| {
            sum.tiles += c.tiles;
            sum.picture += c.picture;
            sum.drawing += c.drawing;
            *most = (*most).max(c.whole());
            *swapped += u32::from(c.swapped);
        };
        let (mut sum, mut most, mut swapped) = (Cost::default(), Duration::ZERO, 0);
        let before = map.decoded().0;
        for i in 0..frames {
            let c = map.north(&view(i), &scene(i)).cost;
            add(&mut sum, &mut most, &mut swapped, c);
        }
        let again = map.decoded().0 - before;
        say("north-up canvas", frames, sum, most, swapped, again);
        for (name, h) in ways {
            let (mut sum, mut most, mut swapped) = (Cost::default(), Duration::ZERO, 0);
            let before = map.decoded().0;
            for i in 0..frames {
                let c = map.up(&view(i), h, &scene(i)).cost;
                add(&mut sum, &mut most, &mut swapped, c);
            }
            let again = map.decoded().0 - before;
            say(
                &format!("heading up, {name}"),
                frames,
                sum,
                most,
                swapped,
                again,
            );
        }
        // The drive as it is shown: from its start, a frame every 400 ms
        // along its own way, the tiles decoded as they come.
        if let Some(t) = &track {
            let n = u32::try_from(t.duration() / 400).unwrap_or(u32::MAX).max(1);
            let (mut sum, mut most, mut swapped) = (Cost::default(), Duration::ZERO, 0);
            let (before, swaps) = (map.decoded().0, map.swapped().0);
            for i in 0..n {
                let f = t.at(u64::from(i) * 400);
                let view = View {
                    zoom,
                    x: f.x,
                    y: f.y,
                };
                let scene = Scene {
                    marker: Some(Marker::Arrow(f.x, f.y, f.heading)),
                    route: line.as_deref(),
                    progress: Some((f.step, (f.x, f.y))),
                    cameras: None,
                };
                let c = map.up(&view, f.heading, &scene).cost;
                add(&mut sum, &mut most, &mut swapped, c);
            }
            let again = map.decoded().0 - before;
            say(
                &format!("the drive, {n} frames"),
                n,
                sum,
                most,
                swapped,
                again,
            );
            println!(
                "turn {:>3}: the drive swapped {} tiles",
                turn.degrees(),
                map.swapped().0 - swaps
            );
        }
        let (decoded, _) = map.decoded();
        println!(
            "turn {:>3}: {decoded} tiles decoded in all; at most {} kept at once ({:.1} MiB)",
            turn.degrees(),
            map.most_tiles(),
            mib(map.most_tiles())
        );
    }
    // The most memory the program had at once, as the kernel counted it.
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok());
    match peak {
        Some(kb) => println!(
            "peak memory (VmHWM): {:.1} MiB{}",
            kb / 1024.0,
            if small { ", small memory" } else { "" }
        ),
        None => println!("peak memory: /proc/self/status does not say"),
    }
}
