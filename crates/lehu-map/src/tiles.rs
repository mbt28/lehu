// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! Decoded tiles kept in memory, and a canvas composed from them.
//!
//! Tiles are kept and composed as NV12 (crate::nv12), the video plane's
//! own format: what the video engine decodes JPEG into, and a byte and a
//! half a pixel, against two in RGB565. The engine decodes when there is
//! one; a tile it refuses, and every tile without it, decodes in software.
//!
//! For a panel on its side (`Tiles::set_turn`) every tile is kept turned
//! a quarter, as the panel scans it, turned once when it is decoded: a
//! canvas is then composed from the tiles as on any panel, a row a copy,
//! and a frame turned from them at the cost of the same angle there.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lehu_core::rotate::Rotate;

use crate::hw::{HwError, HwJpeg};
use crate::nv12;
use crate::tileset::TileSet;
use crate::view::{Layout, TILE};

const SIDE: usize = TILE as usize;

/// Bytes of an NV12 tile: the luma, then the chroma at half the height.
pub const TILE_BYTES: usize = SIDE * SIDE * 3 / 2;

/// What shows where there is no tile, unless the set says otherwise: the
/// map's land colour.
pub const LAND: [u8; 3] = [242, 239, 233];

/// Tiles kept decoded (96 KiB each, taken as they are needed): a canvas
/// is 15; a turned frame two zooms past the set's last wants up to 36, and
/// the tiles a zoom and two zooms out they are enlarged from, all at once;
/// and those decoded ahead along the route (crate::viewer), up to 32, so
/// that they do not push the frame's own out. Fewer, and they push each
/// other out while one frame is drawn.
pub const CACHED: usize = 96;

/// Buffers of tiles let go kept for the next decoded, at most.
const SPARE: usize = 8;

/// Tiles kept a second time with their rows and columns swapped, at most
/// (`Tiles::grid_for`): a turned frame's own, up to 36, and a few left
/// behind it. More only while one frame wants more.
const SWAPPED: usize = 40;

/// Swapped tiles made for a frame that does not need them yet, at most: a
/// fifth of the frame's own time, until they are all there.
const SWAPPED_AHEAD: usize = 2;

/// The swapped tiles are let go when no frame wanted them for this long.
const SWAPPED_IDLE: Duration = Duration::from_secs(30);

/// Tiles decoded ahead along the route for one plan (crate::viewer) where
/// memory is short: the road's next tiles, where there is room for 32.
pub const SMALL_AHEAD: usize = 8;

/// Buffers of tiles let go kept where memory is short: the one a tile
/// decoded takes as another goes, and one more for a tile kept turned.
const SMALL_SPARE: usize = 2;

/// How many tiles are kept: `ROOMY`, the numbers above, or for a head
/// unit short of memory (`map.small-memory`) what the pictures of its
/// panel want, north up or heading up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Tiles kept decoded.
    pub cached: usize,
    /// Tiles kept a second time, swapped, besides one frame's own.
    pub swapped: usize,
    /// Buffers of tiles let go kept for the next decoded.
    pub spare: usize,
    /// `cached` is of the tiles and the swapped tiles together, and one
    /// frame's own tiles are never among those that make way: the limit
    /// is what a frame wants, where `ROOMY` has room to spare. More are
    /// kept only while one frame wants more.
    pub shared: bool,
}

/// Tiles in a row of the tiles a zoom out that `n` in a row are quarters
/// of, at most.
fn parents(n: usize) -> usize {
    n / 2 + 1
}

/// The tiles `cols` x `rows` of them want kept while they are gathered:
/// themselves and, past the set's last zoom, the tiles a zoom and two
/// zooms out they are enlarged from.
fn with_parents(cols: usize, rows: usize) -> usize {
    let (pc, pr) = (parents(cols), parents(rows));
    cols * rows + pc * pr + parents(pc) * parents(pr)
}

/// Tiles in a row, and in a column, that a heading-up frame of `frame`
/// pixels lies on at most, whichever way it is turned: no side of its
/// box on the map is longer than its diagonal, and a length lies on a
/// tile more than it holds, and on one more when it starts in the middle
/// of one. Six for the F1C200s's 864 x 640 (the 36 above), seven for the
/// 1224 x 760 of a map 1160 x 600.
pub(crate) fn frame_side(frame: (u32, u32)) -> usize {
    let diagonal = (u64::from(frame.0).pow(2) + u64::from(frame.1).pow(2)).isqrt();
    (diagonal / SIDE as u64) as usize + 2
}

impl Limits {
    /// As many as a board with room keeps.
    pub const ROOMY: Self = Self {
        cached: CACHED,
        swapped: SWAPPED,
        spare: SPARE,
        shared: false,
    };

    /// Where memory is short, while the map is north up: what a canvas
    /// of `cols` x `rows` tiles is composed from, and the tiles decoded
    /// ahead. 50 for the 6 x 4 of a map 1160 x 600.
    pub fn small_north(cols: u32, rows: u32) -> Self {
        Self {
            cached: with_parents(cols as usize, rows as usize) + SMALL_AHEAD,
            swapped: 0,
            spare: SMALL_SPARE,
            shared: true,
        }
    }

    /// Where memory is short, while the map is heading up: what a frame
    /// of `frame` pixels is turned from whichever way it lies, and the
    /// tiles decoded ahead; the swapped tiles among them. 82 for the
    /// frame of 1224 x 760 of a map 1160 x 600: seven tiles by seven at
    /// 45 degrees, where upright it lies on six by four.
    pub fn small_up(frame: (u32, u32)) -> Self {
        let side = frame_side(frame);
        Self {
            cached: with_parents(side, side) + SMALL_AHEAD,
            swapped: 0,
            spare: SMALL_SPARE,
            shared: true,
        }
    }

    /// The buffers kept at most: tiles, swapped tiles and spare ones.
    pub fn buffers(&self) -> usize {
        self.cached + self.spare + if self.shared { 0 } else { self.swapped }
    }

    /// And their bytes.
    pub fn bytes(&self) -> usize {
        self.buffers() * TILE_BYTES
    }
}

/// Tiles remembered as missing, besides: a few bytes each, kept apart so
/// that a trip over empty land does not push decoded tiles out.
const MISSING: usize = 256;

/// A missing tile is made from the one a zoom out, enlarged, and that one
/// from the next, up to this many zooms: past that it is too soft to be
/// worth it.
const MAX_ENLARGE: u8 = 4;

type Key = (u8, i64, i64);

struct Entry {
    key: Key,
    used: u64,
    /// The tile, NV12, turned as the panel lies (`Tiles::turn`); None
    /// where the set has none (or it would not decode): not looked for
    /// again.
    pixels: Option<Box<[u8]>>,
    /// How many times enlarged: 0 for a tile of the set.
    soft: u8,
    /// The tile as kept again, its rows and columns swapped
    /// (`nv12::swap_tile`), while turned frames want it.
    swapped: Option<Box<[u8]>>,
}

/// The decoded tiles, least recently used out first.
pub struct Tiles {
    set: TileSet,
    /// The other set, day or night, when there is one: `set_night` swaps.
    other: Option<TileSet>,
    night: bool,
    /// Night made from the day tiles, while it is night and there is no
    /// night set.
    lut: Option<nv12::Night>,
    hw: Option<HwJpeg>,
    /// How the panel's pictures lie in their buffers: every tile is kept
    /// turned so, and a canvas or a frame made of them lies so.
    turn: Rotate,
    /// How many are kept.
    limits: Limits,
    /// A frame's tiles are being gathered (`held`), where the limit is
    /// what a frame wants: those used after this are the frame's own and
    /// do not make way.
    gathering: Option<u64>,
    entries: Vec<Entry>,
    /// The buffers of tiles let go, for the next decoded: a tile's 96 KiB
    /// is above the allocator's mmap threshold, so a fresh one costs a
    /// mapping and its page faults (half a millisecond) each time.
    spare: Vec<Box<[u8]>>,
    clock: u64,
    path: PathBuf,
    file: Vec<u8>,
    /// A tile's row of land: luma, and Cb, Cr pairs.
    land_y: Box<[u8]>,
    land_c: Box<[u8]>,
    /// Decodes since the start: all, in software, and those that failed;
    /// and the missing tiles made by enlarging (for the log).
    pub decoded: u32,
    pub software: u32,
    pub failed: u32,
    pub enlarged: u32,
    /// Tiles swapped since the start, and frames turned from them.
    pub swaps: u32,
    pub swapped_frames: u32,
    /// When a frame last wanted swapped tiles, or nearly did.
    swap_wanted: Option<Instant>,
    /// How many enlargements deep `load` is now.
    depth: u8,
    /// Every tile a test picture instead (`LEHU_RANGE_TEST`): a grey ramp
    /// and colour bars, at full range (true) or limited (false), to check
    /// the display's conversion by eye.
    test_tile: Option<bool>,
}

impl Tiles {
    /// `hw`: the video engine's decoder, for a set of JPEG tiles.
    pub fn new(set: TileSet, night: Option<TileSet>, hw: Option<HwJpeg>) -> Self {
        let (y, cb, cr) = nv12::ycc(set.land);
        let hw = if set.is_jpeg() { hw } else { None };
        Self {
            set,
            other: night,
            night: false,
            lut: None,
            hw,
            turn: Rotate::None,
            limits: Limits::ROOMY,
            gathering: None,
            entries: Vec::with_capacity(CACHED + MISSING),
            spare: Vec::new(),
            clock: 0,
            path: PathBuf::new(),
            file: Vec::new(),
            land_y: vec![y; SIDE].into_boxed_slice(),
            land_c: [cb, cr].repeat(SIDE / 2).into_boxed_slice(),
            decoded: 0,
            software: 0,
            failed: 0,
            enlarged: 0,
            swaps: 0,
            swapped_frames: 0,
            swap_wanted: None,
            depth: 0,
            test_tile: None,
        }
    }

    /// The pictures made from the tiles lie turned by `turn` in their
    /// buffers (a panel on its side): the tiles are kept turned from now
    /// on, those kept already let go.
    pub fn set_turn(&mut self, turn: Rotate) {
        if turn != self.turn {
            self.turn = turn;
            self.entries.clear();
        }
        if let Some(hw) = self.hw.as_mut() {
            hw.set_turn(turn);
        }
    }

    /// Keep as many tiles as `limits` says, from now on: those over it
    /// that no frame used the longest are let go now.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
        if limits.shared {
            self.trim(self.clock);
        }
        self.spare.truncate(limits.spare);
    }

    /// The buffers kept now: tiles, swapped tiles and spare ones.
    pub fn buffers(&self) -> usize {
        let kept: usize = self
            .entries
            .iter()
            .map(|e| usize::from(e.pixels.is_some()) + usize::from(e.swapped.is_some()))
            .sum();
        kept + self.spare.len()
    }

    /// Where the swapped tiles count among the tiles kept
    /// (`Limits::shared`): back within the limit, the swapped tiles no
    /// frame used the longest first, then the tiles; never those used
    /// after `before`, a frame's own. True when a tile went, and the
    /// slots are others.
    fn trim(&mut self, before: u64) -> bool {
        let count = |entries: &[Entry]| {
            (
                entries.iter().filter(|e| e.pixels.is_some()).count(),
                entries.iter().filter(|e| e.swapped.is_some()).count(),
            )
        };
        let (mut tiles, mut swapped) = count(&self.entries);
        let over = tiles + swapped > self.limits.cached;
        while tiles + swapped > self.limits.cached {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.swapped.is_some() && e.used <= before)
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            let Some(i) = oldest else {
                break;
            };
            if let Some(b) = self.entries[i].swapped.take() {
                self.spared(b);
            }
            swapped -= 1;
        }
        let mut gone = false;
        while tiles + swapped > self.limits.cached {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.pixels.is_some() && e.used <= before)
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            let Some(i) = oldest else {
                break;
            };
            let old = self.entries.swap_remove(i);
            for b in [old.pixels, old.swapped].into_iter().flatten() {
                self.spared(b);
            }
            tiles -= 1;
            gone = true;
        }
        if over {
            give_back();
        }
        gone
    }

    /// A tile decoded upright, as it is kept: turned for a panel on its
    /// side, into another buffer.
    fn as_kept(&mut self, upright: Box<[u8]>) -> Box<[u8]> {
        if !self.turn.turned() {
            return upright;
        }
        let mut out = self.buffer();
        nv12::turn_tile(&upright, &mut out, self.turn);
        self.spared(upright);
        out
    }

    /// Every tile the test picture (`LEHU_RANGE_TEST`), full range or
    /// limited.
    pub fn set_test_tile(&mut self, full: Option<bool>) {
        self.test_tile = full;
        self.entries.clear();
    }

    /// The tile's slot in `entries`, decoded now if it is not kept.
    fn slot(&mut self, key: Key) -> usize {
        self.clock += 1;
        let at = match self.entries.iter().position(|e| e.key == key) {
            Some(i) => i,
            None => {
                let (pixels, soft) = match self.load(key) {
                    Some((p, soft)) => (Some(p), soft),
                    None => (None, 0),
                };
                let entry = Entry {
                    key,
                    used: 0,
                    pixels,
                    soft,
                    swapped: None,
                };
                let kept = self.entries.iter().filter(|e| e.pixels.is_some()).count();
                let has = entry.pixels.is_some();
                let full = if !has {
                    self.entries.len() - kept >= MISSING
                } else if self.limits.shared {
                    let swapped = self.entries.iter().filter(|e| e.swapped.is_some()).count();
                    kept + swapped >= self.limits.cached
                } else {
                    kept >= self.limits.cached
                };
                // The least recently used of its own kind makes way;
                // where the limit is what a frame wants, none of the
                // frame being gathered: without one to go, one more is
                // kept.
                let own = self.gathering.filter(|_| has && self.limits.shared);
                let oldest = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.pixels.is_some() == has)
                    .filter(|(_, e)| own.is_none_or(|g| e.used <= g))
                    .min_by_key(|(_, e)| e.used)
                    .map(|(i, _)| i);
                let makes_way = match (full, own) {
                    (false, _) => None,
                    (true, None) => Some(oldest.unwrap_or(0)),
                    (true, Some(_)) => oldest,
                };
                if let Some(i) = makes_way {
                    let old = std::mem::replace(&mut self.entries[i], entry);
                    for b in [old.pixels, old.swapped].into_iter().flatten() {
                        self.spared(b);
                    }
                    i
                } else {
                    self.entries.push(entry);
                    self.entries.len() - 1
                }
            }
        };
        self.entries[at].used = self.clock;
        at
    }

    /// Show the night tiles, or the day's; false when that changes
    /// nothing (already so). Without night tiles, night is made from the
    /// day's ([`nv12::Night`]). Every tile kept is let go.
    pub fn set_night(&mut self, night: bool) -> bool {
        if night == self.night {
            return false;
        }
        if let Some(other) = self.other.take() {
            self.other = Some(std::mem::replace(&mut self.set, other));
        } else {
            self.lut = night.then(|| nv12::Night::new(self.set.land));
        }
        self.night = night;
        self.entries.clear();
        let (y, cb, cr) = self.land();
        self.land_y = vec![y; SIDE].into_boxed_slice();
        self.land_c = [cb, cr].repeat(SIDE / 2).into_boxed_slice();
        true
    }

    /// The colour where there is no tile, as it shows now.
    fn land(&self) -> (u8, u8, u8) {
        let land = nv12::ycc(self.set.land);
        self.lut.as_ref().map_or(land, |l| l.ycc(land))
    }

    /// The night tiles are shown.
    pub fn night(&self) -> bool {
        self.night
    }

    /// The tile, and how many times it was enlarged.
    fn load(&mut self, (z, x, y): Key) -> Option<(Box<[u8]>, u8)> {
        if let Some(full) = self.test_tile {
            let mut out = self.buffer();
            nv12::test_picture(&mut out, SIDE, full);
            return Some((self.as_kept(out), 0));
        }
        match self.set.read(z, x, y, &mut self.path, &mut self.file) {
            Ok(true) => {}
            Ok(false) => return self.enlarge((z, x, y)),
            Err(e) => {
                self.failed += 1;
                log::warn!("map: tile {z}/{x}/{y}: {e}");
                return None;
            }
        }
        let mut out = self.buffer();
        if let Some(hw) = self.hw.as_mut() {
            match hw.decode(&self.file, &mut out) {
                Ok(()) => {
                    self.decoded += 1;
                    if let Some(lut) = &self.lut {
                        lut.apply(&mut out, SIDE);
                    }
                    return Some((out, 0));
                }
                Err(HwError::Refused) => {}
                Err(HwError::Io(e)) => log::warn!("map: tile {z}/{x}/{y} in hardware: {e}"),
            }
        }
        let picture = match lehu_image::decode(&self.file, TILE as u32, self.set.land) {
            Ok(p) if p.width as usize == SIDE && p.height as usize == SIDE => p,
            Ok(p) => {
                self.failed += 1;
                log::warn!("map: tile {z}/{x}/{y} is {}x{}", p.width, p.height);
                return None;
            }
            Err(e) => {
                self.failed += 1;
                log::warn!("map: tile {z}/{x}/{y}: {e}");
                return None;
            }
        };
        self.decoded += 1;
        self.software += 1;
        nv12::from_rgb(&picture.rgb, SIDE, &mut out);
        if let Some(lut) = &self.lut {
            lut.apply(&mut out, SIDE);
        }
        Some((self.as_kept(out), 0))
    }

    /// A tile's buffer: one let go, else a fresh one. Every byte is written
    /// by whoever fills it (the engine's untile, the software decode, the
    /// enlarging), so a used one needs no clearing.
    fn buffer(&mut self) -> Box<[u8]> {
        self.spare
            .pop()
            .unwrap_or_else(|| vec![0u8; TILE_BYTES].into_boxed_slice())
    }

    /// A buffer let go, kept for the next tile if there is room.
    fn spared(&mut self, buffer: Box<[u8]>) {
        if self.spare.len() < self.limits.spare {
            self.spare.push(buffer);
        }
    }

    /// Tile `key` is kept decoded (or known missing).
    pub fn kept(&self, key: (u8, i64, i64)) -> bool {
        self.entries.iter().any(|e| e.key == key)
    }

    /// Tile `key` decoded now if it is not kept, for a frame to come: true
    /// when something was done.
    pub fn prefetch(&mut self, key: (u8, i64, i64)) -> bool {
        if !inside(key.0, key.1, key.2) || self.kept(key) {
            return false;
        }
        self.slot(key);
        true
    }

    /// A tile the set lacks, as its quarter of the tile a zoom out,
    /// enlarged (that one made the same way if it is missing too): softer,
    /// but the map rather than bare land, so a set can stop at a lower
    /// zoom than the map shows.
    fn enlarge(&mut self, (z, x, y): Key) -> Option<(Box<[u8]>, u8)> {
        if z <= self.set.min_zoom || self.depth >= MAX_ENLARGE {
            return None;
        }
        self.depth += 1;
        let i = self.slot((z - 1, x >> 1, y >> 1));
        self.depth -= 1;
        let parent = &self.entries[i];
        // A tile kept from an earlier enlargement counts its own.
        let soft = parent.soft + 1;
        if soft > MAX_ENLARGE || parent.pixels.is_none() {
            return None;
        }
        let mut out = self.buffer();
        let src = self.entries[i].pixels.as_deref()?;
        // The quarter as the tile is kept: turned with it.
        let q = self.turn.pixel((x & 1, y & 1), 2, 2);
        let quarter = (q.0 as usize, q.1 as usize);
        nv12::enlarge_quarter(src, SIDE, quarter, &mut out);
        self.enlarged += 1;
        Some((out, soft))
    }

    /// Decode one tile of `layout` that is not kept yet, for a canvas
    /// composed later; false when there is none left. One at a time, so
    /// the caller can look for something more urgent between them.
    pub fn prepare(&mut self, layout: &Layout) -> bool {
        let z = layout.zoom;
        let next = order(layout).into_iter().find_map(|(c, r)| {
            let (x, y) = (layout.tx + i64::from(c), layout.ty + i64::from(r));
            let kept = self.entries.iter().any(|e| e.key == (z, x, y));
            (inside(z, x, y) && !kept).then_some((z, x, y))
        });
        match next {
            Some(key) => {
                self.slot(key);
                true
            }
            None => false,
        }
    }

    /// Compose `layout` into `dst`, an NV12 canvas whose rows are `pitch`
    /// bytes apart and whose chroma begins at `chroma`: each tile kept or
    /// decoded, land where there is none. Written row by row, never read:
    /// `dst` may be write-combined memory.
    pub fn compose(&mut self, layout: &Layout, dst: &mut [u8], pitch: usize, chroma: usize) {
        // A canvas is north up: no frame is turned now.
        self.drop_swapped();
        let (luma, croma) = dst.split_at_mut(chroma.min(dst.len()));
        let side = SIDE as u32;
        for (c, r) in order(layout) {
            let (x, y) = (layout.tx + i64::from(c), layout.ty + i64::from(r));
            let slot = inside(layout.zoom, x, y).then(|| self.slot((layout.zoom, x, y)));
            let pixels = slot.and_then(|i| self.entries[i].pixels.as_deref());
            // Where the tile lies in the buffer: as on the canvas, or
            // turned with it, the tile kept turned the same way.
            let (x0, y0, _, _) = self.turn.to_panel(
                (c * side, r * side, side, side),
                layout.cols * side,
                layout.rows * side,
            );
            let (x0, y0) = (x0 as usize, y0 as usize);
            let (tile_y, tile_c) = match pixels {
                Some(p) => {
                    let (y, c) = p.split_at(SIDE * SIDE);
                    (Some(y), Some(c))
                }
                None => (None, None),
            };
            if !copy_rows(luma, pitch, x0, y0, SIDE, tile_y, &self.land_y)
                || !copy_rows(croma, pitch, x0, y0 / 2, SIDE / 2, tile_c, &self.land_c)
            {
                return;
            }
        }
    }
}

impl Tiles {
    /// The tiles of `zoom` from (`tx`, `ty`), `cols` x `rows`, decoded
    /// where they are not kept, for a rotated frame: as they are, at
    /// whatever angle (the tests' measure of `grid_for`).
    #[cfg(test)]
    pub fn grid(
        &mut self,
        zoom: u8,
        (tx, ty): (i64, i64),
        cols: usize,
        rows: usize,
    ) -> nv12::Grid<'_> {
        let slots = self.held(zoom, (tx, ty), cols, rows);
        self.laid_out(&slots, cols, rows, false)
    }

    /// `grid` for a frame whose pixels step `across` the tiles: laid out
    /// swapped, of swapped tiles, when the step runs down the tiles' rows
    /// more than along them. The picture is the same either way, the
    /// frame a third quicker turned (`nv12::block_for`).
    ///
    /// The tiles' rows are those of the tiles as they are kept: for a
    /// panel on its side, turned, and `across` (a step of the buffer's
    /// own rows on the map) is measured against them so. North up to the
    /// user, the buffer's rows then run along the kept tiles' rows, as on
    /// a panel the right way up; it is with east or west up that the
    /// swapped tiles are wanted.
    ///
    /// A tile is swapped when a frame first wants it so (2.7 ms on the
    /// F1C200s), and a few ahead of that once the step is past 27 degrees
    /// from the rows, so that a map turning onto its side has them all
    /// when it gets there. Let go when frames have been upright for a
    /// while.
    pub fn grid_for(
        &mut self,
        zoom: u8,
        (tx, ty): (i64, i64),
        cols: usize,
        rows: usize,
        across: (i64, i64),
    ) -> nv12::Grid<'_> {
        let before = self.clock;
        let mut slots = self.held(zoom, (tx, ty), cols, rows);
        let across = self.turn.way(across);
        let (along, down) = (across.0.abs(), across.1.abs());
        let (steep, near) = (down > along, 2 * down > along);
        if !near {
            if self
                .swap_wanted
                .is_some_and(|t| t.elapsed() >= SWAPPED_IDLE)
            {
                self.drop_swapped();
            }
            if self.limits.shared && self.trim(before) {
                slots = self.held(zoom, (tx, ty), cols, rows);
            }
            return self.laid_out(&slots, cols, rows, false);
        }
        self.swap_wanted = Some(Instant::now());
        let mut left = if steep { usize::MAX } else { SWAPPED_AHEAD };
        for &i in slots.iter().flatten() {
            if left == 0 {
                break;
            }
            if self.swap(i) {
                left -= 1;
            }
        }
        // Over the limit: those no frame used the longest go, this
        // frame's own never.
        let mut kept = self.entries.iter().filter(|e| e.swapped.is_some()).count();
        let most = if self.limits.shared {
            // Of the one limit with the tiles.
            let tiles = self.entries.iter().filter(|e| e.pixels.is_some()).count();
            self.limits.cached.saturating_sub(tiles)
        } else {
            self.limits.swapped
        };
        while kept > most {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.swapped.is_some() && e.used <= before)
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            let Some(i) = oldest else {
                break;
            };
            if let Some(b) = self.entries[i].swapped.take() {
                self.spared(b);
            }
            kept -= 1;
        }
        // Still over it: tiles that are not this frame's go too.
        if self.limits.shared && self.trim(before) {
            slots = self.held(zoom, (tx, ty), cols, rows);
        }
        if !steep {
            return self.laid_out(&slots, cols, rows, false);
        }
        self.swapped_frames += 1;
        self.laid_out(&slots, cols, rows, true)
    }

    /// Tile `key` swapped too, if frames wanted swapped tiles of late and
    /// there is room: for a tile decoded ahead (`prefetch`). True when
    /// something was done.
    pub fn swap_ahead(&mut self, key: (u8, i64, i64)) -> bool {
        let swapped = self.entries.iter().filter(|e| e.swapped.is_some()).count();
        let room = if self.limits.shared {
            let tiles = self.entries.iter().filter(|e| e.pixels.is_some()).count();
            tiles + swapped < self.limits.cached
        } else {
            swapped < self.limits.swapped
        };
        if self.swap_wanted.is_none_or(|t| t.elapsed() >= SWAPPED_IDLE) || !room {
            return false;
        }
        match self.entries.iter().position(|e| e.key == key) {
            Some(i) => self.swap(i),
            None => false,
        }
    }

    /// The tile of slot `i` swapped too, if it is not: true when it was
    /// made now.
    fn swap(&mut self, i: usize) -> bool {
        if self.entries[i].swapped.is_some() || self.entries[i].pixels.is_none() {
            return false;
        }
        let mut out = self.buffer();
        if let Some(src) = self.entries[i].pixels.as_deref() {
            nv12::swap_tile(src, &mut out);
        }
        self.entries[i].swapped = Some(out);
        self.swaps += 1;
        true
    }

    /// Every swapped tile let go.
    fn drop_swapped(&mut self) {
        if self.swap_wanted.take().is_none() {
            return;
        }
        for i in 0..self.entries.len() {
            if let Some(b) = self.entries[i].swapped.take() {
                self.spared(b);
            }
        }
    }

    /// The slots of the tiles of `zoom` from (`tx`, `ty`), `cols` x
    /// `rows`, row by row, each decoded if it is not kept; None outside
    /// the world.
    fn held(
        &mut self,
        zoom: u8,
        (tx, ty): (i64, i64),
        cols: usize,
        rows: usize,
    ) -> Vec<Option<usize>> {
        let keys: Vec<Option<Key>> = (0..rows as i64)
            .flat_map(|r| (0..cols as i64).map(move |c| (tx + c, ty + r)))
            .map(|(x, y)| inside(zoom, x, y).then_some((zoom, x, y)))
            .collect();
        // Where the limit is what a frame wants, this frame's own stay.
        self.gathering = self.limits.shared.then_some(self.clock);
        // A tile taken in can push out one taken in before it when a frame
        // wants more than the cache keeps (enlarging takes the tiles a zoom
        // out in too): look again until every one is there.
        let mut slots = vec![None; keys.len()];
        for _ in 0..3 {
            for (slot, key) in slots.iter_mut().zip(&keys) {
                if let Some(k) = key {
                    *slot = Some(self.slot(*k));
                }
            }
            let held = slots.iter().zip(&keys).all(|(s, k)| match (s, k) {
                (Some(i), Some(k)) => self.entries[*i].key == *k,
                _ => true,
            });
            if held {
                break;
            }
        }
        self.gathering = None;
        slots
    }

    /// The grid of the tiles in `slots` (`cols` x `rows` as the map
    /// lies, row by row), laid out as the tiles are kept: turned with
    /// them for a panel on its side, and with its rows and columns
    /// swapped besides, of the swapped tiles, when `swapped`.
    fn laid_out(
        &self,
        slots: &[Option<usize>],
        cols: usize,
        rows: usize,
        swapped: bool,
    ) -> nv12::Grid<'_> {
        let (y, cb, cr) = self.land();
        // The grid as kept: turned, its sides change places.
        let (kc, kr) = if self.turn.turned() {
            (rows, cols)
        } else {
            (cols, rows)
        };
        // The tile at column x and row y of the kept grid, on the map.
        let turn = self.turn;
        let on_map = move |x: usize, y: usize| match turn {
            Rotate::None => (x, y),
            Rotate::Right => (y, rows - 1 - x),
            Rotate::Left => (cols - 1 - y, x),
        };
        let (lc, lr) = if swapped { (kr, kc) } else { (kc, kr) };
        let tiles = (0..lr)
            .flat_map(|y| (0..lc).map(move |x| if swapped { (y, x) } else { (x, y) }))
            .map(|(x, y)| on_map(x, y))
            .map(|(c, r)| {
                let e = &self.entries[slots[r * cols + c]?];
                if swapped {
                    e.swapped.as_deref()
                } else {
                    e.pixels.as_deref()
                }
            })
            .collect();
        nv12::Grid {
            tiles,
            cols: lc,
            rows: lr,
            side: SIDE,
            land: (y, cb, cr),
            swapped,
            turn,
        }
    }

    /// Compose only the part `(left, top, right, bottom)` of `layout`'s
    /// canvas (its pixels as the user sees them; clipped to it, widened
    /// to even), as `compose` does the whole: to take a marker off again.
    pub fn compose_rect(
        &mut self,
        layout: &Layout,
        dst: &mut [u8],
        pitch: usize,
        chroma: usize,
        (left, top, right, bottom): (i64, i64, i64, i64),
    ) {
        let side = SIDE as i64;
        let (w, h) = (i64::from(layout.cols) * side, i64::from(layout.rows) * side);
        let (x0, y0) = (left.max(0) & !1, top.max(0) & !1);
        let (x1, y1) = ((right.min(w) + 1) & !1, (bottom.min(h) + 1) & !1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let (luma, croma) = dst.split_at_mut(chroma.min(dst.len()));
        let tile = SIDE as u32;
        for r in (y0 / side)..=((y1 - 1) / side) {
            for c in (x0 / side)..=((x1 - 1) / side) {
                let (tx, ty) = (layout.tx + c, layout.ty + r);
                let slot = inside(layout.zoom, tx, ty).then(|| self.slot((layout.zoom, tx, ty)));
                let pixels = slot.and_then(|i| self.entries[i].pixels.as_deref());
                // The part of this tile inside the rectangle, in its
                // pixels: as the tile is kept, turned with the canvas.
                let part = (
                    (x0 - c * side).max(0),
                    (y0 - r * side).max(0),
                    (x1 - c * side).min(side),
                    (y1 - r * side).min(side),
                );
                let (ax, ay, bx, by) = self.turn.edges(part, tile, tile);
                let (ax, ay, bx, by) = (ax as usize, ay as usize, bx as usize, by as usize);
                // And where the tile lies in the buffer.
                let (ox, oy, _, _) = self.turn.to_panel(
                    (c as u32 * tile, r as u32 * tile, tile, tile),
                    layout.cols * tile,
                    layout.rows * tile,
                );
                let (ox, oy) = (ox as usize, oy as usize);
                let at = |row: usize| row * pitch + ox + ax;
                for y in ay..by {
                    let o = at(oy + y);
                    let Some(out) = luma.get_mut(o..o + (bx - ax)) else {
                        return;
                    };
                    match pixels {
                        Some(p) => out.copy_from_slice(&p[y * SIDE + ax..y * SIDE + bx]),
                        None => out.copy_from_slice(&self.land_y[ax..bx]),
                    }
                }
                for y in (ay / 2)..(by / 2) {
                    let o = at(oy / 2 + y);
                    let Some(out) = croma.get_mut(o..o + (bx - ax)) else {
                        return;
                    };
                    match pixels {
                        Some(p) => {
                            let p = &p[SIDE * SIDE..];
                            out.copy_from_slice(&p[y * SIDE + ax..y * SIDE + bx]);
                        }
                        None => out.copy_from_slice(&self.land_c[ax..bx]),
                    }
                }
            }
        }
    }
}

/// The memory of buffers let go given back to the system now. glibc
/// keeps a freed tile's pages for the next one (96 KiB is under its mmap
/// threshold), and where memory is short they are wanted elsewhere.
fn give_back() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim gives the allocator's free pages back; nothing
    // in use is touched.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// A layout's tiles, column and row, the middle first: what the panel
/// shows.
fn order(layout: &Layout) -> Vec<(u32, u32)> {
    let mut order: Vec<(u32, u32)> = (0..layout.rows)
        .flat_map(|r| (0..layout.cols).map(move |c| (c, r)))
        .collect();
    let (mc, mr) = (layout.cols as i64 - 1, layout.rows as i64 - 1);
    order.sort_by_key(|&(c, r)| (2 * c as i64 - mc).abs() + (2 * r as i64 - mr).abs());
    order
}

/// Tile (`x`, `y`) is inside the world at zoom `z`.
fn inside(z: u8, x: i64, y: i64) -> bool {
    let span = 1i64 << z;
    (0..span).contains(&x) && (0..span).contains(&y)
}

/// `rows` rows of a tile's plane (`src`, rows `SIDE` bytes; `land`'s one
/// row repeated where there is none) to `dst` at byte `x0` of row `y0`.
/// False when `dst` does not hold them.
fn copy_rows(
    dst: &mut [u8],
    pitch: usize,
    x0: usize,
    y0: usize,
    rows: usize,
    src: Option<&[u8]>,
    land: &[u8],
) -> bool {
    for line in 0..rows {
        let start = (y0 + line) * pitch + x0;
        let Some(out) = dst.get_mut(start..start + SIDE) else {
            return false;
        };
        match src {
            Some(p) => out.copy_from_slice(&p[line * SIDE..(line + 1) * SIDE]),
            None => out.copy_from_slice(land),
        }
    }
    true
}
