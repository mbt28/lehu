// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The map's pictures made in ordinary memory, with no display: the
//! canvases the viewer composes and the frames it turns, by the same
//! code, into buffers of this module's own. For measuring what a picture
//! costs on a board (`examples/mapbench`), for pictures to look at
//! (`examples/mapshots`) and for the tests, which hold a picture made
//! turned for a panel on its side against the same one made upright.
//!
//! Not what LEHU shows the map with: that is [`crate::Viewer`].

use std::path::Path;
use std::time::{Duration, Instant};

use lehu_core::rotate::Rotate;

use crate::hw::HwJpeg;
use crate::labels::Names;
use crate::nv12::{self, Surface};
use crate::tiles::{Limits, TILE_BYTES, Tiles};
use crate::tileset::TileSet;
use crate::view::{Layout, TILE, View, WORLD_Z};
use crate::viewer::{self, DrawnRoute, Marker, Progress, UpCost, UpFrame};

/// What is drawn over the tiles.
#[derive(Clone, Copy, Default)]
pub struct Scene<'a> {
    /// Where we are, drawn into the picture.
    pub marker: Option<Marker>,
    /// The route, world pixels at `WORLD_Z`.
    pub route: Option<&'a [(i64, i64)]>,
    /// How far along it: the point headed for and where we are. The
    /// route behind is grey.
    pub progress: Option<(usize, (i64, i64))>,
    /// The speed cameras, in the order of their x.
    pub cameras: Option<&'a [(i64, i64)]>,
}

/// What a picture took, by part: finding the tiles (decoding those not
/// kept), composing or turning them, and drawing over them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cost {
    pub tiles: Duration,
    pub picture: Duration,
    pub drawing: Duration,
    /// Turned from swapped tiles.
    pub swapped: bool,
}

impl Cost {
    pub fn whole(&self) -> Duration {
        self.tiles + self.picture + self.drawing
    }
}

/// A picture made: its buffer, as a panel turned by `turn` scans it, and
/// the panel's window on it.
pub struct Picture<'a> {
    pub pixels: &'a [u8],
    pub pitch: usize,
    pub chroma: usize,
    /// The buffer's width and height.
    pub buffer: (u32, u32),
    pub turn: Rotate,
    /// The whole picture's size as the user sees it.
    pub size: (u32, u32),
    /// The panel's window on it, as the user sees it: x, y, width, height.
    pub window: (u32, u32, u32, u32),
    pub cost: Cost,
}

impl Picture<'_> {
    /// The window in the buffer: x, y, width, height there.
    pub fn window_in_buffer(&self) -> (u32, u32, u32, u32) {
        self.turn.to_panel(self.window, self.size.0, self.size.1)
    }

    /// The window as the user sees it, turned back out of the buffer: an
    /// NV12 picture of the window's size (made even), its rows one after
    /// the other, the luma and then the chroma. Each luma sample and each
    /// pair is read from where the turn put it; nothing is resampled.
    pub fn upright(&self) -> Vec<u8> {
        self.turned_back(self.window)
    }

    /// The whole picture turned back, as `upright` the window.
    pub fn whole(&self) -> Vec<u8> {
        self.turned_back((0, 0, self.size.0, self.size.1))
    }

    /// The part x, y, width, height of the picture, turned back.
    pub fn turned_back(&self, (wx, wy, w, h): (u32, u32, u32, u32)) -> Vec<u8> {
        let (w, h) = ((w & !1) as usize, (h & !1) as usize);
        let mut out = vec![0u8; w * h * 3 / 2];
        let at = |x: usize, y: usize| {
            let on = (i64::from(wx) + x as i64, i64::from(wy) + y as i64);
            let (bx, by) = self.turn.pixel(on, self.size.0, self.size.1);
            (bx as usize, by as usize)
        };
        for y in 0..h {
            for x in 0..w {
                let (bx, by) = at(x, y);
                out[y * w + x] = self.pixels[by * self.pitch + bx];
            }
        }
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let (bx, by) = at(x, y);
                let from = self.chroma + (by / 2) * self.pitch + (bx & !1);
                let to = w * h + (y / 2) * w + x;
                out[to..to + 2].copy_from_slice(&self.pixels[from..from + 2]);
            }
        }
        out
    }
}

/// An NV12 picture's buffer in ordinary memory.
struct Buffer {
    pixels: Vec<u8>,
    /// As the user sees the picture.
    size: (u32, u32),
    turn: Rotate,
}

impl Buffer {
    fn new(size: (u32, u32), turn: Rotate) -> Self {
        let (w, h) = turn.size(size.0, size.1);
        let mut pixels = vec![16u8; (w * h) as usize];
        pixels.resize((w * h + w * h / 2) as usize, 128);
        Self { pixels, size, turn }
    }

    fn buffer(&self) -> (u32, u32) {
        self.turn.size(self.size.0, self.size.1)
    }

    fn surface(&mut self) -> Surface<'_> {
        let (w, h) = self.buffer();
        Surface {
            pixels: &mut self.pixels,
            pitch: w as usize,
            chroma: (w * h) as usize,
            size: self.size,
            turn: self.turn,
            whole: self.size,
        }
    }

    fn picture(&self, window: (u32, u32, u32, u32), cost: Cost) -> Picture<'_> {
        let (w, h) = self.buffer();
        Picture {
            pixels: &self.pixels,
            pitch: w as usize,
            chroma: (w * h) as usize,
            buffer: (w, h),
            turn: self.turn,
            size: self.size,
            window,
            cost,
        }
    }
}

/// A route simplified to the pixel of `zoom`: the points drawn, and the
/// index of each in the whole route, `len` points long.
struct Simple {
    zoom: u8,
    len: usize,
    points: Vec<(i64, i64)>,
    kept: Vec<usize>,
}

/// The map's pictures for a panel of one size, turned one way.
pub struct Offscreen {
    tiles: Tiles,
    names: Option<Names>,
    /// The names are drawn (when the set has them).
    with_names: bool,
    panel: (u32, u32),
    cols: u32,
    rows: u32,
    turn: Rotate,
    /// The canvas and the frame; where memory is short
    /// (`set_small_memory`) only the one made last, as the viewer holds
    /// only one set of them.
    north: Option<Buffer>,
    up: Option<Buffer>,
    small: bool,
    /// The most buffers of tiles kept after a picture.
    most: usize,
    /// The route as drawn at a zoom: simplified to its pixel once.
    simple: Option<Simple>,
    /// The tiles decode on the video engine: its device, and how its
    /// pictures come.
    pub engine: Option<String>,
}

impl Offscreen {
    /// For the region or tile set in `dir`, on a panel (or the part of
    /// one the map has) of `panel` pixels as the user sees it, whose
    /// pictures lie turned by `turn` in their buffers. `engine`: decode
    /// the tiles on the video engine when there is one.
    pub fn open(dir: &Path, panel: (u32, u32), turn: Rotate, engine: bool) -> Result<Self, String> {
        let set = TileSet::open(dir)?;
        let night = set.night().and_then(Result::ok);
        Ok(Self::new(set, night, panel, turn, engine))
    }

    pub fn new(
        set: TileSet,
        night: Option<TileSet>,
        panel: (u32, u32),
        turn: Rotate,
        engine: bool,
    ) -> Self {
        let panel = (panel.0 & !1, panel.1 & !1);
        // As the viewer has them: the panel at any offset, and a tile to
        // spare each way.
        let cols = panel.0.div_ceil(TILE as u32) + 1;
        let rows = panel.1.div_ceil(TILE as u32) + 1;
        let names = Names::open(set.dir());
        let (hw, device) = if engine && set.is_jpeg() {
            match HwJpeg::open(TILE as u32, 256 * 1024) {
                Ok((hw, path)) => {
                    let how = format!("{path}, its pictures {}", hw.pictures());
                    (Some(hw), Some(how))
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };
        let mut tiles = Tiles::new(set, night, hw);
        tiles.set_turn(turn);
        let up_size = UpFrame::of(panel).size;
        let north_size = (cols * TILE as u32, rows * TILE as u32);
        Self {
            tiles,
            names,
            with_names: true,
            panel,
            cols,
            rows,
            turn,
            north: Some(Buffer::new(north_size, turn)),
            up: Some(Buffer::new(up_size, turn)),
            small: false,
            most: 0,
            simple: None,
            engine: device,
        }
    }

    /// As a head unit short of memory has the map (`map.small-memory`):
    /// the canvas or the frame held, not both, and as many tiles kept as
    /// the picture made wants. The pictures are the same.
    pub fn set_small_memory(&mut self, small: bool) {
        self.small = small;
        if small {
            (self.north, self.up) = (None, None);
        } else {
            self.tiles.set_limits(Limits::ROOMY);
        }
    }

    /// The tiles kept at most for a north-up canvas and for a heading-up
    /// frame, as the memory is: buffers of `tile_bytes` each.
    pub fn tile_limits(&self) -> (usize, usize) {
        if self.small {
            (
                Limits::small_north(self.cols, self.rows).buffers(),
                Limits::small_up(UpFrame::of(self.panel).size).buffers(),
            )
        } else {
            (Limits::ROOMY.buffers(), Limits::ROOMY.buffers())
        }
    }

    /// The bytes of a tile kept.
    pub fn tile_bytes(&self) -> usize {
        TILE_BYTES
    }

    /// The buffers of tiles kept now.
    pub fn tiles_now(&self) -> usize {
        self.tiles.buffers()
    }

    /// The most buffers of tiles kept after any picture so far.
    pub fn most_tiles(&self) -> usize {
        self.most
    }

    /// The buffer of the north-up canvas, there to draw on: where memory
    /// is short the frame's let go first, and the tiles kept those of a
    /// canvas.
    fn hold_north(&mut self) {
        if self.small && self.north.is_none() {
            self.up = None;
            self.tiles
                .set_limits(Limits::small_north(self.cols, self.rows));
        }
        if self.north.is_none() {
            let size = (self.cols * TILE as u32, self.rows * TILE as u32);
            self.north = Some(Buffer::new(size, self.turn));
        }
    }

    /// The buffer of the heading-up frame, as `hold_north` the canvas's.
    fn hold_up(&mut self) {
        let size = UpFrame::of(self.panel).size;
        if self.small && self.up.is_none() {
            self.north = None;
            self.tiles.set_limits(Limits::small_up(size));
        }
        if self.up.is_none() {
            self.up = Some(Buffer::new(size, self.turn));
        }
    }

    /// Every tile the test picture instead of the set's.
    pub fn set_test_tiles(&mut self) {
        self.tiles.set_test_tile(Some(false));
    }

    pub fn set_night(&mut self, night: bool) {
        self.tiles.set_night(night);
    }

    /// The names are drawn over the tiles (the set has them as data).
    pub fn has_names(&self) -> bool {
        self.names.is_some()
    }

    /// Draw the names, or leave them out.
    pub fn set_names(&mut self, names: bool) {
        self.with_names = names;
    }

    /// Tiles decoded so far, and of those in software.
    pub fn decoded(&self) -> (u32, u32) {
        (self.tiles.decoded, self.tiles.software)
    }

    /// Tiles swapped so far, and made by enlarging.
    pub fn swapped(&self) -> (u32, u32) {
        (self.tiles.swaps, self.tiles.enlarged)
    }

    /// The route simplified to the pixel of `zoom`, as the viewer draws it.
    fn simplify(&mut self, route: Option<&[(i64, i64)]>, zoom: u8) {
        let Some(r) = route else {
            self.simple = None;
            return;
        };
        if self
            .simple
            .as_ref()
            .is_some_and(|s| s.zoom == zoom && s.len == r.len())
        {
            return;
        }
        let tol = 1i64 << (WORLD_Z - zoom.min(WORLD_Z));
        let kept = nv12::simplified_kept(r, tol);
        let points = kept.iter().map(|&i| r[i]).collect();
        self.simple = Some(Simple {
            zoom,
            len: r.len(),
            points,
            kept,
        });
    }

    /// The north-up canvas around `view`, with `scene` drawn in, and the
    /// panel's window on it: what the viewer composes when the window
    /// leaves the canvas shown.
    pub fn north(&mut self, view: &View, scene: &Scene<'_>) -> Picture<'_> {
        self.hold_north();
        let layout = Layout::around(view, self.panel, self.cols, self.rows);
        self.simplify(scene.route, view.zoom);
        let route = self
            .simple
            .as_ref()
            .map(|s| DrawnRoute::of(&s.points, &s.kept));
        let progress = scene.progress.map(|(step, at)| Progress::new(step, at));
        let north = self.north.as_mut().expect("held");
        let started = Instant::now();
        let composed = viewer::render_north(
            &mut self.tiles,
            self.names.as_mut().filter(|_| self.with_names),
            &mut north.surface(),
            &layout,
            scene.marker,
            route,
            scene.cameras,
            progress,
        );
        let cost = Cost {
            tiles: Duration::ZERO,
            picture: composed,
            drawing: started.elapsed().saturating_sub(composed),
            swapped: false,
        };
        self.most = self.most.max(self.tiles.buffers());
        let (x, y) = layout.window(view, self.panel).unwrap_or((0, 0));
        north.picture((x, y, self.panel.0, self.panel.1), cost)
    }

    /// The heading-up frame of `view` with `heading` up (x right, y
    /// down, any length), `scene` drawn in, and the panel's window on it:
    /// what the viewer turns for each picture when the marker has no
    /// plane of its own.
    pub fn up(&mut self, view: &View, heading: (i32, i32), scene: &Scene<'_>) -> Picture<'_> {
        self.up_with(view, heading, scene, nv12::Colour::Whole)
    }

    /// `up`, its colour a sample for four by four pixels
    /// (`map.turning = "soft-colour"`).
    pub fn up_coarse(
        &mut self,
        view: &View,
        heading: (i32, i32),
        scene: &Scene<'_>,
    ) -> Picture<'_> {
        self.up_with(view, heading, scene, nv12::Colour::Coarse)
    }

    fn up_with(
        &mut self,
        view: &View,
        heading: (i32, i32),
        scene: &Scene<'_>,
        colour: nv12::Colour,
    ) -> Picture<'_> {
        let UpFrame {
            size,
            window,
            anchor,
            top,
        } = UpFrame::of(self.panel);
        let h = viewer::unit_up(heading);
        self.hold_up();
        self.simplify(scene.route, view.zoom);
        let route = self
            .simple
            .as_ref()
            .map(|s| DrawnRoute::of(&s.points, &s.kept));
        let progress = scene.progress.map(|(step, at)| Progress::new(step, at));
        let mut cost = UpCost::default();
        let up = self.up.as_mut().expect("held");
        let held = viewer::render_up(
            &mut self.tiles,
            self.names.as_mut().filter(|_| self.with_names),
            &mut up.surface(),
            view,
            h,
            scene.marker,
            route,
            scene.cameras,
            progress,
            anchor,
            top,
            0,
            1,
            colour,
            &mut cost,
        );
        let at = held.window(view, h, size, self.panel).unwrap_or(window);
        let cost = Cost {
            tiles: cost.tiles,
            picture: cost.rotate,
            drawing: cost.draw,
            swapped: cost.swapped != 0,
        };
        self.most = self.most.max(self.tiles.buffers());
        up.picture((at.0, at.1, self.panel.0, self.panel.1), cost)
    }
}
