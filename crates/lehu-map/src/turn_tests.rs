// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The map on a panel mounted on its side: every picture made turned in
//! its buffer, turned back, against the same picture made upright.
//!
//! What must be the same to the last byte, and is asserted so: the tiles
//! (composed north up and turned heading up, at any angle, from the tiles
//! as kept or swapped, enlarged or missing), the names, the speed
//! cameras' signs, the dot and the arrow. They are made of the same
//! samples, taken at the same points, and only written to another place.
//!
//! What is not, and is held to a bound instead: the route line. It is
//! filled a row of the buffer at a time, each row's span worked out from
//! the line's edges in fixed point (`nv12::thick`); in a buffer that lies
//! turned the rows run the other way across the line, so the same edge is
//! rounded onto a row there and onto a column here. The line is the same
//! but for pixels on its very outlines (of its dark edge, and of the fill
//! drawn over that): a pixel that differs has another of the line's
//! colours, or the map, among the eight around it.

use std::path::{Path, PathBuf};

use lehu_core::rotate::Rotate;

use crate::hw::{self, Layout as Engine};
use crate::nv12;
use crate::offscreen::{Offscreen, Picture, Scene};
use crate::tests::{ENGINE_ROWS, META, engine_tile, in_rows, in_tiles, temp};
use crate::tiles::Tiles;
use crate::tileset::TileSet;
use crate::view::{Layout, View, WORLD_Z};
use crate::viewer::Marker;

const TURNS: [Rotate; 2] = [Rotate::Right, Rotate::Left];

/// A number from a few, well mixed: the tiles' noise.
fn mix(a: u64, b: u64, c: u64) -> u64 {
    let mut v = a
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(b)
        .wrapping_mul(0xbf58_476d_1ce4_e5b9)
        .wrapping_add(c);
    v ^= v >> 31;
    v = v.wrapping_mul(0x94d0_49bb_1331_11eb);
    v ^ (v >> 29)
}

/// A tile no two pixels of which need be alike, and no two tiles: a
/// picture that is the same turned any way, or with any two tiles
/// changed, would hide a mistake.
fn noise_png(path: &Path, key: (u8, i64, i64)) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 256, 256);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().unwrap();
    let seed = mix(u64::from(key.0), key.1 as u64, key.2 as u64);
    let data: Vec<u8> = (0..256u64 * 256)
        .flat_map(|i| {
            let v = mix(seed, i, 7);
            [v as u8, (v >> 8) as u8, (v >> 16) as u8]
        })
        .collect();
    w.write_image_data(&data).unwrap();
}

/// The tile the test views are about, at `ZOOM`.
pub(crate) const ZOOM: u8 = 14;
const TX: i64 = 3051;
const TY: i64 = 4577;

/// A world point from pixels of `ZOOM`, counted from the test tile's
/// top left.
pub(crate) fn world(x: i64, y: i64) -> (i64, i64) {
    let s = WORLD_Z - ZOOM;
    ((TX * 256 + x) << s, (TY * 256 + y) << s)
}

/// A tile set of noise around the test tile, eight tiles each way, with
/// names as data: streets along several ways and places. One tile is
/// missing and has its parent (it is made by enlarging that), one is
/// missing with no parent (land).
pub(crate) fn noise_set(name: &str) -> PathBuf {
    let dir = temp(name);
    std::fs::write(dir.join("map.toml"), META).unwrap();
    for y in TY - 4..TY + 4 {
        for x in TX - 4..TX + 4 {
            if (x, y) == (TX + 1, TY) || (x, y) == (TX - 1, TY + 1) {
                continue;
            }
            noise_png(&dir.join(format!("{ZOOM}/{x}/{y}.png")), (ZOOM, x, y));
        }
    }
    let (px, py) = ((TX + 1) >> 1, TY >> 1);
    noise_png(
        &dir.join(format!("{}/{px}/{py}.png", ZOOM - 1)),
        (ZOOM - 1, px, py),
    );
    // The names: a block is eight tiles a side.
    let mut blocks = std::collections::BTreeMap::<(i64, i64), String>::new();
    let mut label = |kind: &str, x: i64, y: i64, angle: i32, size: u8, text: &str| {
        let (ax, ay) = (TX * 256 + x, TY * 256 + y);
        *blocks.entry((ax >> 11, ay >> 11)).or_default() +=
            &format!("{kind}\t{ax}\t{ay}\t{angle}\t{size}\t{text}\n");
    };
    label("s", 120, 90, 0, 16, "Avenue de la Liberté");
    label("s", 40, 160, 37, 14, "Rue de Strasbourg");
    label("s", 230, 40, 90, 14, "Rue du Fort Wedell");
    label("s", -60, 60, -62, 13, "Rue Joseph Junck");
    label("s", 300, 200, 153, 13, "Avenue de la Gare");
    label("p", 150, 150, 0, 22, "Luxembourg");
    label("p", -90, 210, 0, 15, "Gare");
    label("p", 340, -40, 0, 15, "Kirchberg");
    for ((bx, by), text) in blocks {
        let dir = dir.join(format!("labels/{ZOOM}/{bx}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{by}.txt")), text).unwrap();
    }
    dir
}

/// The panel the pictures are for: small, so the tests are quick, and
/// no multiple of a tile.
pub(crate) const PANEL: (u32, u32) = (360, 200);

fn offscreen(dir: &Path, turn: Rotate) -> Offscreen {
    let o = Offscreen::new(TileSet::open(dir).unwrap(), None, PANEL, turn, false);
    assert!(o.has_names());
    o
}

/// A route across the test tile and its neighbours: along a row, down a
/// column, aslant both ways and round a bend.
pub(crate) fn route() -> Vec<(i64, i64)> {
    let mut points = vec![
        world(-300, 40),
        world(-80, 40),
        world(-80, 170),
        world(60, 230),
        world(150, 140),
    ];
    // A bend of short steps, as roads have them.
    for i in 0..=12 {
        let a = f64::from(i) * 0.2;
        points.push(world(
            200 + (60.0 * a.sin()) as i64,
            80 + (60.0 * a.cos()) as i64,
        ));
    }
    points.extend([world(330, -70), world(520, -250)]);
    points
}

fn cameras() -> Vec<(i64, i64)> {
    let mut c = vec![
        world(30, 60),
        world(170, 20),
        world(-40, 150),
        world(260, 180),
    ];
    c.sort_unstable();
    c
}

fn heading(degrees: f64) -> (i32, i32) {
    let r = degrees.to_radians();
    ((r.sin() * 1024.0) as i32, (-r.cos() * 1024.0) as i32)
}

/// The luma's and the chroma's bytes of an NV12 picture `w` wide that
/// differ between `a` and `b`: their places (x, y), the chroma's in pairs.
type Places = Vec<(usize, usize)>;

fn differing(a: &[u8], b: &[u8], w: usize) -> (Places, Places) {
    assert_eq!(a.len(), b.len());
    let h = a.len() * 2 / 3 / w;
    let mut luma = Vec::new();
    let mut pairs = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if a[y * w + x] != b[y * w + x] {
                luma.push((x, y));
            }
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let at = w * h + y * w + 2 * x;
            if a[at..at + 2] != b[at..at + 2] {
                pairs.push((x, y));
            }
        }
    }
    (luma, pairs)
}

/// The whole of each picture and its window, turned back.
fn both(p: &Picture<'_>) -> (Vec<u8>, Vec<u8>, usize, usize) {
    (
        p.whole(),
        p.upright(),
        (p.size.0 & !1) as usize,
        (p.window.2 & !1) as usize,
    )
}

/// `got` (made turned, turned back) against `want` (made upright), where
/// only the route line may differ. `line` is where the line is: the
/// tiles with the route alone over them, and the tiles alone (`line_of`).
/// Every place that differs is on an
/// outline of the line, of its dark edge or of the fill drawn over it
/// (among it and the eight around it there are two of the line's colours,
/// or one and the map), and they are few. How many differed.
fn only_the_outline(want: &[u8], got: &[u8], line: (&[u8], &[u8]), w: usize, what: &str) -> usize {
    let h = want.len() * 2 / 3 / w;
    let (luma, pairs) = differing(want, got, w);
    // What the line is at each place, by what it changed: 0 the map,
    // else its colour there.
    let (with, bare) = line;
    let (on_luma, on_pairs) = differing(with, bare, w);
    let mut line = vec![0u16; w * h];
    for &(x, y) in &on_luma {
        line[y * w + x] = 1 + u16::from(with[y * w + x]);
    }
    let mut line_pairs = vec![0u16; (w / 2) * (h / 2)];
    for &(x, y) in &on_pairs {
        line_pairs[y * (w / 2) + x] = 1 + u16::from(with[w * h + y * w + 2 * x]);
    }
    // Past the picture's edge is not the line: a line that runs along
    // the edge has its outline there.
    let outline = |mask: &[u16], mw: usize, mh: usize, (x, y): (usize, usize)| {
        let here = mask[y * mw + x];
        let at_edge = x == 0 || y == 0 || x == mw - 1 || y == mh - 1;
        (at_edge && here != 0)
            || (y.saturating_sub(1)..=(y + 1).min(mh - 1))
                .flat_map(|ny| (x.saturating_sub(1)..=(x + 1).min(mw - 1)).map(move |nx| (nx, ny)))
                .any(|(nx, ny)| mask[ny * mw + nx] != here)
    };
    for &p in &luma {
        assert!(
            outline(&line, w, h, p),
            "{what}: luma at {p:?} differs away from the route's outlines"
        );
    }
    for &p in &pairs {
        assert!(
            outline(&line_pairs, w / 2, h / 2, p),
            "{what}: colour at {p:?} differs away from the route's outlines"
        );
    }
    // Few of them: a line is thirteen pixels across with four outlines
    // (two of its edge, two of its fill), on each of which a pixel could
    // differ, and far fewer do.
    assert!(
        luma.len() * 12 <= on_luma.len().max(1) && pairs.len() * 6 <= on_pairs.len().max(1),
        "{what}: {} of the line's {} pixels and {} of its {} pairs differ",
        luma.len(),
        on_luma.len(),
        pairs.len(),
        on_pairs.len()
    );
    luma.len() + pairs.len()
}

/// The whole picture `make` draws with `scene`'s route alone over the
/// tiles, and the tiles alone: where the route's line is, with nothing
/// drawn over it (a name, a sign or the marker would hide a part of it).
fn line_of(
    o: &mut Offscreen,
    scene: &Scene<'_>,
    make: impl Fn(&mut Offscreen, &Scene<'_>) -> Vec<u8>,
) -> (Vec<u8>, Vec<u8>) {
    o.set_names(false);
    let route = Scene {
        route: scene.route,
        progress: scene.progress,
        ..Scene::default()
    };
    let line = (make(o, &route), make(o, &Scene::default()));
    o.set_names(true);
    line
}

#[test]
fn a_turned_tile_has_each_sample_where_the_turn_puts_it() {
    let mut tile = vec![0u8; 256 * 256 * 3 / 2];
    for (i, b) in tile.iter_mut().enumerate() {
        *b = mix(3, i as u64, 1) as u8;
    }
    for turn in TURNS {
        let mut out = vec![0u8; tile.len()];
        nv12::turn_tile(&tile, &mut out, turn);
        for y in 0..256i64 {
            for x in 0..256i64 {
                let (bx, by) = turn.pixel((x, y), 256, 256);
                assert_eq!(
                    out[(by * 256 + bx) as usize],
                    tile[(y * 256 + x) as usize],
                    "{turn:?} luma {x},{y}"
                );
            }
        }
        // A pair is for two by two pixels and turns as one.
        for y in 0..128i64 {
            for x in 0..128i64 {
                let (bx, by) = turn.pixel((x, y), 128, 128);
                let (from, to) = (
                    65536 + (y * 256 + 2 * x) as usize,
                    65536 + (by * 256 + 2 * bx) as usize,
                );
                assert_eq!(
                    out[to..to + 2],
                    tile[from..from + 2],
                    "{turn:?} pair {x},{y}"
                );
            }
        }
        // Turned back the other way it is the tile again.
        let mut back = vec![0u8; tile.len()];
        nv12::turn_tile(&out, &mut back, turn.back());
        assert!(back == tile, "{turn:?} and back");
    }
    // Not turned: a copy.
    let mut out = vec![0u8; tile.len()];
    nv12::turn_tile(&tile, &mut out, Rotate::None);
    assert!(out == tile);
}

#[test]
fn an_enlarged_quarter_of_a_turned_tile_is_that_quarter_enlarged_and_turned() {
    let mut tile = vec![0u8; 256 * 256 * 3 / 2];
    for (i, b) in tile.iter_mut().enumerate() {
        *b = mix(5, i as u64, 2) as u8;
    }
    for turn in TURNS {
        let mut kept = vec![0u8; tile.len()];
        nv12::turn_tile(&tile, &mut kept, turn);
        for q in [(0i64, 0i64), (1, 0), (0, 1), (1, 1)] {
            let mut large = vec![0u8; tile.len()];
            nv12::enlarge_quarter(&tile, 256, (q.0 as usize, q.1 as usize), &mut large);
            let mut want = vec![0u8; tile.len()];
            nv12::turn_tile(&large, &mut want, turn);
            // As the tiles do it: the quarter where the turn puts it.
            let t = turn.pixel(q, 2, 2);
            let mut got = vec![0u8; tile.len()];
            nv12::enlarge_quarter(&kept, 256, (t.0 as usize, t.1 as usize), &mut got);
            assert!(got == want, "{turn:?} quarter {q:?}");
        }
    }
}

#[test]
fn north_up_the_turned_canvas_is_the_upright_one_turned() {
    let dir = noise_set("turn-north");
    let (route, cameras) = (route(), cameras());
    let mut up = offscreen(&dir, Rotate::None);
    let mut differed = 0;
    for turn in TURNS {
        let mut turned = offscreen(&dir, turn);
        // The view at the tile's middle, and off it by odd pixels (the
        // window at an odd place) and far enough for another canvas.
        for (i, (dx, dy)) in [(128, 128), (131, 77), (-190, 301), (385, -90)]
            .into_iter()
            .enumerate()
        {
            let at = world(dx, dy);
            let view = View {
                zoom: ZOOM,
                x: at.0,
                y: at.1,
            };
            let marker = if i % 2 == 0 {
                Marker::Arrow(at.0, at.1, heading(33.0 + 70.0 * i as f64))
            } else {
                Marker::Dot(at.0, at.1)
            };
            // Everything but the route: the same to the last byte, the
            // whole canvas and the window on it.
            let bare = Scene {
                marker: Some(marker),
                cameras: Some(&cameras),
                ..Scene::default()
            };
            let want = both(&up.north(&view, &bare));
            let p = turned.north(&view, &bare);
            assert_eq!(p.buffer, turn.size(p.size.0, p.size.1));
            assert_eq!(p.window, up.north(&view, &bare).window);
            let got = both(&p);
            assert!(got.0 == want.0, "{turn:?} view {i}: the canvas");
            assert!(got.1 == want.1, "{turn:?} view {i}: the window");
            // With the route, grey behind us and blue ahead: the same but
            // on the line's outline.
            let scene = Scene {
                route: Some(&route),
                progress: Some((5, world(150, 140))),
                ..bare
            };
            let want_route = both(&up.north(&view, &scene));
            let got_route = both(&turned.north(&view, &scene));
            assert_ne!(want_route.0, want.0, "the route is on the canvas");
            let line = line_of(&mut up, &scene, |o, s| o.north(&view, s).whole());
            differed += only_the_outline(
                &want_route.0,
                &got_route.0,
                (&line.0, &line.1),
                want.2,
                &format!("{turn:?} view {i}"),
            );
        }
    }
    println!("north up: {differed} bytes differ on the route's outline");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn heading_up_the_turned_frame_is_the_upright_one_turned() {
    let dir = noise_set("turn-up");
    let (route, cameras) = (route(), cameras());
    let mut up = offscreen(&dir, Rotate::None);
    let at = world(131, 77);
    let view = View {
        zoom: ZOOM,
        x: at.0,
        y: at.1,
    };
    let mut differed = 0;
    let mut swapped = [0, 0];
    for turn in TURNS {
        let mut turned = offscreen(&dir, turn);
        // Every way up: along the tiles' rows and down them (from the
        // tiles as kept and from the swapped ones), and between.
        for degrees in [
            0.0, 17.0, 45.0, 63.5, 90.0, 133.0, 180.0, 225.0, 270.0, 301.5, 359.0,
        ] {
            let h = heading(degrees);
            let bare = Scene {
                marker: Some(Marker::Arrow(at.0, at.1, heading(degrees + 20.0))),
                cameras: Some(&cameras),
                ..Scene::default()
            };
            let u = up.up(&view, h, &bare);
            let (window, was_swapped) = (u.window, u.cost.swapped);
            let want = both(&u);
            let p = turned.up(&view, h, &bare);
            assert_eq!(p.window, window);
            swapped[0] += usize::from(was_swapped);
            swapped[1] += usize::from(p.cost.swapped);
            let got = both(&p);
            assert!(got.0 == want.0, "{turn:?} at {degrees} degrees: the frame");
            assert!(got.1 == want.1, "{turn:?} at {degrees} degrees: the window");
            // The dot for the arrow.
            let dot = Scene {
                marker: Some(Marker::Dot(at.0, at.1)),
                ..bare
            };
            assert!(
                turned.up(&view, h, &dot).whole() == up.up(&view, h, &dot).whole(),
                "{turn:?} at {degrees} degrees: the dot"
            );
            // The colour a sample for four by four pixels.
            assert!(
                turned.up_coarse(&view, h, &bare).whole() == up.up_coarse(&view, h, &bare).whole(),
                "{turn:?} at {degrees} degrees: coarse colour"
            );
            let scene = Scene {
                route: Some(&route),
                progress: Some((5, world(150, 140))),
                ..bare
            };
            let want_route = both(&up.up(&view, h, &scene));
            let got_route = both(&turned.up(&view, h, &scene));
            assert_ne!(want_route.0, want.0, "the route is on the frame");
            let line = line_of(&mut up, &scene, |o, s| o.up(&view, h, s).whole());
            differed += only_the_outline(
                &want_route.0,
                &got_route.0,
                (&line.0, &line.1),
                want.2,
                &format!("{turn:?} at {degrees} degrees"),
            );
        }
    }
    // On its side to the user is along the kept tiles' rows on a turned
    // panel, and the other way round: both use the swapped tiles, at
    // other angles.
    assert!(swapped[0] > 0 && swapped[1] > 0, "{swapped:?}");
    println!("heading up: {differed} bytes differ on the route's outline");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_reduced_frame_on_a_part_of_its_canvas_is_turned_the_same() {
    // While steering the viewer turns a frame at half the resolution on
    // the top left part of its canvas, from a row down and with columns
    // left out at each side, and has the display scale that part up. The
    // part is not at the buffer's top left on a turned panel.
    let dir = noise_set("turn-part");
    let whole = (424u32, 360u32);
    let at = world(90, 140);
    let view = View {
        zoom: ZOOM,
        x: at.0,
        y: at.1,
    };
    let frame = |turn: Rotate, part: (u32, u32), top: u32, sides: u32, degrees: f64| {
        let mut tiles = Tiles::new(TileSet::open(&dir).unwrap(), None, None);
        tiles.set_turn(turn);
        let mut names = crate::labels::Names::open(&dir).unwrap();
        let (bw, bh) = turn.size(whole.0, whole.1);
        let pitch = bw as usize;
        let chroma = pitch * bh as usize;
        let mut pixels = vec![77u8; chroma + chroma / 2];
        let h = crate::viewer::unit_up(heading(degrees));
        let mut cost = crate::viewer::UpCost::default();
        crate::viewer::render_up(
            &mut tiles,
            Some(&mut names),
            &mut nv12::Surface {
                pixels: &mut pixels,
                pitch,
                chroma,
                size: part,
                turn,
                whole,
            },
            &view,
            h,
            Some(Marker::Arrow(at.0, at.1, heading(degrees - 40.0))),
            None,
            Some(&cameras()),
            None,
            (i64::from(part.0) / 2, i64::from(part.1) * 2 / 3),
            top,
            sides,
            2,
            nv12::Colour::Whole,
            &mut cost,
        );
        Picture {
            pixels: &pixels,
            pitch,
            chroma,
            buffer: (bw, bh),
            turn,
            size: whole,
            window: (0, 0, part.0, part.1),
            cost: crate::offscreen::Cost::default(),
        }
        .whole()
    };
    for (part, top, sides) in [
        ((212, 180), 0, 0),
        ((212, 180), 38, 28),
        ((106, 90), 10, 6),
        ((424, 360), 144, 0),
    ] {
        for degrees in [0.0, 29.0, 90.0, 200.0] {
            let want = frame(Rotate::None, part, top, sides, degrees);
            // Something was drawn, and not all of the canvas.
            assert!(want.iter().any(|&b| b != 77));
            for turn in TURNS {
                let got = frame(turn, part, top, sides, degrees);
                assert!(
                    got == want,
                    "{turn:?} part {part:?} from row {top}, {sides} off each side, {degrees} degrees"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn north_up_to_the_user_a_turned_frame_runs_along_the_kept_tiles_rows() {
    let dir = noise_set("turn-rows");
    let at = world(100, 100);
    let view = View {
        zoom: ZOOM,
        x: at.0,
        y: at.1,
    };
    for turn in TURNS {
        let mut turned = offscreen(&dir, turn);
        // North and south up: the tiles as kept, no swapped ones made.
        for degrees in [0.0, 180.0, 12.0, 352.0] {
            let p = turned.up(&view, heading(degrees), &Scene::default());
            assert!(!p.cost.swapped, "{turn:?} at {degrees}");
        }
        // East and west up: from the swapped tiles, as an upright panel
        // has it then.
        for degrees in [90.0, 270.0, 80.0] {
            let p = turned.up(&view, heading(degrees), &Scene::default());
            assert!(p.cost.swapped, "{turn:?} at {degrees}");
        }
    }
    let mut up = offscreen(&dir, Rotate::None);
    assert!(!up.up(&view, heading(0.0), &Scene::default()).cost.swapped);
    assert!(up.up(&view, heading(90.0), &Scene::default()).cost.swapped);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_markers_patch_on_a_turned_canvas_comes_back_as_the_map_under_it() {
    let dir = noise_set("turn-patch");
    for turn in TURNS {
        let mut tiles = Tiles::new(TileSet::open(&dir).unwrap(), None, None);
        tiles.set_turn(turn);
        let layout = Layout {
            zoom: ZOOM,
            tx: TX - 1,
            ty: TY - 1,
            cols: 3,
            rows: 2,
        };
        let size = (768u32, 512u32);
        let (bw, bh) = turn.size(size.0, size.1);
        // A pitch wider than the rows, as a display's can be.
        let pitch = bw as usize + 32;
        let chroma = pitch * bh as usize;
        let mut clean = vec![0u8; chroma + pitch * bh as usize / 2];
        tiles.compose(&layout, &mut clean, pitch, chroma);
        // Across tile edges, at odd places, and half off the canvas.
        for (at, way) in [
            ((511, 255), (700, -700)),
            ((257, 301), (0, 1024)),
            ((3, 509), (-1024, 0)),
            ((766, 2), (300, 900)),
        ] {
            let mut canvas = clean.clone();
            nv12::marker_on(
                &mut nv12::Surface {
                    pixels: &mut canvas,
                    pitch,
                    chroma,
                    size,
                    turn,
                    whole: size,
                },
                at,
                Some(way),
            );
            assert!(canvas != clean, "{turn:?} at {at:?}: no marker");
            let r = nv12::MARKER_REACH;
            tiles.compose_rect(
                &layout,
                &mut canvas,
                pitch,
                chroma,
                (at.0 - r, at.1 - r, at.0 + r, at.1 + r),
            );
            assert!(
                canvas == clean,
                "{turn:?} at {at:?}: the patch left a trace"
            );
        }
        // The padding past the rows is never written.
        assert_eq!(clean[bw as usize], 0);
        assert_eq!(clean[chroma + bw as usize], 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_engines_picture_comes_out_turned_from_either_layout() {
    let tile = engine_tile();
    let tiled = in_tiles(&tile);
    let mut scratch = Vec::new();
    let mut made = |src: &[u8], layout: Engine, full: bool, turn: Rotate| {
        let mut out = vec![0u8; tile.len()];
        hw::to_tile(src, layout, 256, full, turn, &mut scratch, &mut out);
        out
    };
    let st12 = Engine::Tiled { luma: 65536 };
    for (pitch, chroma) in ENGINE_ROWS {
        let src = in_rows(&tile, pitch, chroma);
        let linear = Engine::Linear { pitch, chroma };
        // Turned for a panel on its side: the tile as it comes out not
        // turned, turned; in either range and from either layout, read
        // where it lies (rows as long as the tile's) or gathered first.
        for turn in TURNS {
            for full in [true, false] {
                let upright = made(&src, linear, full, Rotate::None);
                let mut want = vec![0u8; tile.len()];
                nv12::turn_tile(&upright, &mut want, turn);
                assert!(
                    made(&src, linear, full, turn) == want,
                    "{pitch} {turn:?} {full}"
                );
                assert!(
                    made(&tiled, st12, full, turn) == want,
                    "tiled {turn:?} {full}"
                );
            }
        }
    }
}

/// The same on a real region, at the panel's own size:
/// `LEHU_MAP_DIR=<region> cargo test -p lehu-map turned_region -- --ignored --nocapture`,
/// with `LEHU_TRACK=<drive.gpx>` for a route along a drive.
#[test]
#[ignore]
fn turned_region() {
    let dir = PathBuf::from(std::env::var("LEHU_MAP_DIR").unwrap());
    let set = TileSet::open(&dir).unwrap();
    let panel = (1160, 600);
    let track = std::env::var("LEHU_TRACK")
        .ok()
        .map(|p| crate::Track::parse_gpx(&std::fs::read_to_string(p).unwrap()).unwrap());
    let line = track.as_ref().map(crate::Track::line);
    let places: Vec<(i64, i64, (i32, i32), usize)> = match &track {
        Some(t) => (1..6)
            .map(|i| {
                let f = t.at(t.duration() * i / 6);
                (f.x, f.y, f.heading, f.step)
            })
            .collect(),
        None => vec![(set.center.0, set.center.1, (700, -700), 0)],
    };
    let mut up = Offscreen::new(
        TileSet::open(&dir).unwrap(),
        None,
        panel,
        Rotate::None,
        false,
    );
    let (mut pictures, mut differed) = (0, 0);
    for turn in TURNS {
        let mut turned = Offscreen::new(TileSet::open(&dir).unwrap(), None, panel, turn, false);
        for night in [false, true] {
            up.set_night(night);
            turned.set_night(night);
            for zoom in [set.max_zoom.min(16), set.max_zoom.min(14), set.top_zoom()] {
                for &(x, y, way, step) in &places {
                    let view = View { zoom, x, y };
                    let bare = Scene {
                        marker: Some(Marker::Arrow(x, y, way)),
                        ..Scene::default()
                    };
                    let scene = Scene {
                        route: line.as_deref(),
                        progress: line.is_some().then_some((step, (x, y))),
                        ..bare
                    };
                    let what = format!("{turn:?} zoom {zoom} night {night} at {x},{y}");
                    let want = both(&up.north(&view, &bare));
                    let got = both(&turned.north(&view, &bare));
                    assert!(got.0 == want.0, "{what}: north up");
                    let want_route = both(&up.north(&view, &scene));
                    let got_route = both(&turned.north(&view, &scene));
                    let line = line_of(&mut up, &scene, |o, s| o.north(&view, s).whole());
                    differed += only_the_outline(
                        &want_route.0,
                        &got_route.0,
                        (&line.0, &line.1),
                        want.2,
                        &what,
                    );
                    for h in [way, (0, -1), (1, 0), (-3, 2)] {
                        let want = both(&up.up(&view, h, &bare));
                        let got = both(&turned.up(&view, h, &bare));
                        assert!(got.0 == want.0, "{what}: {h:?} up");
                        let want_route = both(&up.up(&view, h, &scene));
                        let got_route = both(&turned.up(&view, h, &scene));
                        let line = line_of(&mut up, &scene, |o, s| o.up(&view, h, s).whole());
                        differed += only_the_outline(
                            &want_route.0,
                            &got_route.0,
                            (&line.0, &line.1),
                            want.2,
                            &what,
                        );
                        pictures += 2;
                    }
                    pictures += 2;
                }
            }
        }
    }
    println!(
        "{pictures} pictures each way, the same without the route; with it {differed} bytes differ, all on its outline"
    );
}
