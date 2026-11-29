// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The map where memory is short (`map.small-memory`): how many tiles
//! are kept is worked out from the panel, a frame's own tiles stay while
//! it is made, and every picture is the same, to the last byte, as with
//! room for all of them.

use lehu_core::rotate::Rotate;

use crate::offscreen::{Offscreen, Scene};
use crate::tiles::{CACHED, Limits, SMALL_AHEAD, frame_side};
use crate::tileset::TileSet;
use crate::turn_tests::{PANEL, ZOOM, noise_set, route, world};
use crate::view::View;
use crate::viewer::Marker;

#[test]
fn the_tiles_kept_are_what_a_picture_of_the_panel_wants() {
    // The map's 1160 x 600 of a 1600 x 600 panel: a canvas of six tiles
    // by four, with the twelve and the six they are enlarged from; a
    // frame of 1224 x 760 on seven by seven, with sixteen and nine.
    let north = Limits::small_north(6, 4);
    assert_eq!(north.cached, 24 + 12 + 6 + SMALL_AHEAD);
    assert_eq!(north.buffers(), 52);
    let up = Limits::small_up((1224, 760));
    assert_eq!(frame_side((1224, 760)), 7);
    assert_eq!(up.cached, 49 + 16 + 9 + SMALL_AHEAD);
    assert_eq!(up.buffers(), 84);
    assert_eq!(up.bytes(), 84 * 96 * 1024);
    // With room: 96 and 40 and 8.
    assert_eq!(Limits::ROOMY.buffers(), 144);
    // The F1C200s's 800 x 480: its frame of 864 x 640 on six by six, and
    // what `CACHED` was worked out from: those, the tiles they are
    // enlarged from and 32 ahead.
    assert_eq!(frame_side((864, 640)), 6);
    assert!(Limits::small_up((864, 640)).cached - SMALL_AHEAD + 32 <= CACHED);
}

#[test]
fn a_frame_turned_any_way_lies_on_no_more_tiles_than_counted() {
    for frame in [(1224u32, 760u32), (864, 640), (424, 360), (1984, 880)] {
        let side = frame_side(frame) as i64;
        let mut most = 0;
        for degrees in 0..360 {
            let (sin, cos) = f64::from(degrees).to_radians().sin_cos();
            for (ox, oy) in [(0.0, 0.0), (255.0, 255.0), (128.0, 3.0), (17.0, 200.0)] {
                // The frame's corners on the map, turned about one of
                // them that lies at (ox, oy) of a tile.
                let (w, h) = (f64::from(frame.0), f64::from(frame.1));
                let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)]
                    .map(|(u, v)| (ox + u * cos - v * sin, oy + u * sin + v * cos));
                let span = |get: fn(&(f64, f64)) -> f64| {
                    let low = corners.iter().map(get).fold(f64::MAX, f64::min);
                    let high = corners.iter().map(get).fold(f64::MIN, f64::max);
                    (high / 256.0).floor() as i64 - (low / 256.0).floor() as i64 + 1
                };
                let (cols, rows) = (span(|c| c.0), span(|c| c.1));
                assert!(
                    cols <= side && rows <= side,
                    "{frame:?} at {degrees} degrees lies on {cols} x {rows} tiles, counted {side}"
                );
                most = most.max(cols * rows);
            }
        }
        // And not counted far too many.
        assert!(
            most * 2 > side * side,
            "{frame:?}: {most} at most, counted {}",
            side * side
        );
    }
}

/// The places and ways a drive across the noise set shows the map at:
/// more of them than are kept where memory is short.
fn drive() -> Vec<((i64, i64), (i32, i32))> {
    let ways = [
        (0, -1),
        (1, 0),
        (3, -3),
        (-3, 2),
        (-1, 0),
        (2, 3),
        (1, -4),
        (0, 1),
    ];
    (0..24)
        .map(|i: i64| {
            let at = world(-520 + i * 47, -430 + ((i * 131) % 900));
            (at, ways[i as usize % ways.len()])
        })
        .collect()
}

#[test]
fn the_pictures_are_the_same_with_fewer_tiles_kept() {
    let dir = noise_set("small-memory-same");
    let line = route();
    for turn in [Rotate::None, Rotate::Right, Rotate::Left] {
        let open = || Offscreen::new(TileSet::open(&dir).unwrap(), None, PANEL, turn, false);
        let (mut roomy, mut small) = (open(), open());
        small.set_small_memory(true);
        // At the set's own zoom, and one and two past it, where every
        // tile is enlarged from those further out.
        for zoom in [ZOOM, ZOOM + 1, ZOOM + 2] {
            for (i, &((x, y), way)) in drive().iter().enumerate() {
                let view = View { zoom, x, y };
                let scene = Scene {
                    marker: Some(Marker::Arrow(x, y, way)),
                    route: Some(&line),
                    progress: Some((2, (x, y))),
                    cameras: None,
                };
                let what = format!("{turn:?} zoom {zoom} place {i}");
                // North up now and then, as when the user pans: the
                // tiles kept change with it.
                if i % 5 == 0 {
                    let want = roomy.north(&view, &scene).whole();
                    assert!(small.north(&view, &scene).whole() == want, "{what}: north");
                }
                let want = roomy.up(&view, way, &scene).whole();
                assert!(
                    small.up(&view, way, &scene).whole() == want,
                    "{what}: {way:?} up"
                );
            }
        }
        // And it was with fewer: the limits are less, and were kept to
        // but for the frames that wanted more for themselves.
        assert!(small.most_tiles() < roomy.most_tiles(), "{turn:?}");
    }
}

#[test]
fn the_tiles_kept_stay_within_what_a_picture_wants() {
    let dir = noise_set("small-memory-limit");
    for turn in [Rotate::None, Rotate::Right] {
        let mut small = Offscreen::new(TileSet::open(&dir).unwrap(), None, PANEL, turn, false);
        small.set_small_memory(true);
        let (north, up) = small.tile_limits();
        assert!(north < up && up < Limits::ROOMY.buffers());
        // At the set's own zoom a frame of this panel, on its side too
        // (its tiles kept twice), is within the limit: never over it.
        let mut frames = 0;
        for _ in 0..2 {
            for &((x, y), way) in &drive() {
                let view = View { zoom: ZOOM, x, y };
                small.up(&view, way, &Scene::default());
                frames += 1;
                assert!(
                    small.most_tiles() <= up,
                    "{turn:?}: {} buffers after {frames} frames, {up} the limit",
                    small.most_tiles()
                );
            }
        }
        // The set has more tiles than that, and they were all shown.
        let (decoded, _) = small.decoded();
        assert!(decoded as usize > up, "{decoded} decoded");
        // North up, the fewer a canvas wants: those over it go at once.
        let ((x, y), _) = drive()[3];
        let before = small.most_tiles();
        small.north(&View { zoom: ZOOM, x, y }, &Scene::default());
        assert_eq!(small.most_tiles(), before);
        assert!(
            small.tiles_now() <= north,
            "{} kept north up",
            small.tiles_now()
        );
    }
}
