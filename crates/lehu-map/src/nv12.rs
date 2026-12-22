// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The map's pixels: NV12, limited range, BT.601, which the display's
//! colour conversion turns back into RGB. A tile is its luma rows, then
//! its chroma rows (Cb, Cr pairs, half as many).
//!
//! On a panel mounted on its side (`display.rotate`) the pictures lie
//! turned in their buffers, as the panel scans them, and are drawn so:
//! the tiles are kept turned (`turn_tile`), a frame's rows are the
//! buffer's (`rotate_with`), and what is drawn over them is drawn where
//! and which way round it lies there (`Surface`). Nothing is drawn
//! upright first and turned after.

use lehu_core::rotate::Rotate;

/// JPEG's full-range luma (0..255) to the limited range (16..235).
pub const FULL_TO_LIMITED_Y: [u8; 256] = range(219, 16);

/// JPEG's full-range chroma (0..255 about 128) to 16..240.
pub const FULL_TO_LIMITED_C: [u8; 256] = range(224, 16);

const fn range(span: u32, low: u32) -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut v = 0;
    while v < 256 {
        t[v] = ((v as u32 * span + low * 255 + 127) / 255) as u8;
        v += 1;
    }
    t
}

/// An RGB colour's limited-range luma and chroma.
pub fn ycc([r, g, b]: [u8; 3]) -> (u8, u8, u8) {
    let (r, g, b) = (i32::from(r), i32::from(g), i32::from(b));
    let y = 16 + ((66 * r + 129 * g + 25 * b + 128) >> 8);
    let cb = 128 + ((-38 * r - 74 * g + 112 * b + 128) >> 8);
    let cr = 128 + ((112 * r - 94 * g - 18 * b + 128) >> 8);
    (
        y.clamp(16, 235) as u8,
        cb.clamp(16, 240) as u8,
        cr.clamp(16, 240) as u8,
    )
}

/// A test picture in an NV12 tile `side` a side: a grey ramp of 16 steps
/// across the top half (black to white) and the eight colour bars at 100 %
/// across the bottom, at full range (`full`: 0..255, as a JPEG) or the
/// limited range the display expects by default (16..235). Shown on a
/// plane told the same range, the ramp's ends are pure black and white
/// and the bars their colours; told the other, black and white are grey
/// (limited on a full-range plane) or the steps crush (full on limited).
pub fn test_picture(tile: &mut [u8], side: usize, full: bool) {
    let (luma, chroma) = tile.split_at_mut(side * side);
    let to_ycc = |[r, g, b]: [u8; 3]| -> (u8, u8, u8) {
        let (r, g, b) = (f64::from(r), f64::from(g), f64::from(b));
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        let cb = 128.0 + (b - y) * 0.564;
        let cr = 128.0 + (r - y) * 0.713;
        let (y, cb, cr) = (y.round() as u8, cb.round() as u8, cr.round() as u8);
        if full {
            (y, cb, cr)
        } else {
            (
                FULL_TO_LIMITED_Y[usize::from(y)],
                FULL_TO_LIMITED_C[usize::from(cb)],
                FULL_TO_LIMITED_C[usize::from(cr)],
            )
        }
    };
    const BARS: [[u8; 3]; 8] = [
        [255, 255, 255],
        [255, 255, 0],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [0, 0, 255],
        [0, 0, 0],
    ];
    let colour_at = |x: usize, y: usize| -> (u8, u8, u8) {
        if y < side / 2 {
            let step = (x * 16 / side) as u8;
            let v = step * 17;
            to_ycc([v, v, v])
        } else {
            to_ycc(BARS[(x * 8 / side).min(7)])
        }
    };
    for y in 0..side {
        for x in 0..side {
            luma[y * side + x] = colour_at(x, y).0;
        }
    }
    for by in 0..side / 2 {
        for bx in 0..side / 2 {
            let (_, cb, cr) = colour_at(2 * bx, 2 * by);
            chroma[by * side + 2 * bx] = cb;
            chroma[by * side + 2 * bx + 1] = cr;
        }
    }
}

/// A `side` x `side` RGB picture (three bytes a pixel) as an NV12 tile;
/// each chroma sample from the mean of its two by two pixels.
pub fn from_rgb(rgb: &[u8], side: usize, dst: &mut [u8]) {
    let (dst_y, dst_c) = dst.split_at_mut(side * side);
    let (px, _) = rgb.as_chunks::<3>();
    for (o, &p) in dst_y.iter_mut().zip(px) {
        *o = ycc(p).0;
    }
    for cy in 0..side / 2 {
        for cx in 0..side / 2 {
            let mut sum = [0u32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = px[(2 * cy + dy) * side + 2 * cx + dx];
                for k in 0..3 {
                    sum[k] += u32::from(p[k]);
                }
            }
            let mean = sum.map(|s| ((s + 2) / 4) as u8);
            let (_, cb, cr) = ycc(mean);
            let at = cy * side + 2 * cx;
            dst_c[at] = cb;
            dst_c[at + 1] = cr;
        }
    }
}

/// Night made from day tiles, for a region without night tiles of its own:
/// each tile once, as it is decoded, through a few tables.
///
/// The land turns the night land's dark blue-grey. What is lighter than the
/// land by day (white roads) is lighter than it at night, steeply, so the
/// roads stand out; what is darker (woods, water, buildings, names drawn
/// into older tiles) a little lighter than the night land, less and less
/// so the darker it was. That much is a table on the luma alone. But the
/// major roads are coloured, and by day no lighter than the land; so a two
/// by two block whose chroma is warmer than the land's (red more than blue,
/// as the roads' orange, yellow and pink are, and no area's colour is) has
/// its luma lifted, up to the roads' brightness at night, and keeps its
/// colour; any other keeps only some of its colour's distance from the
/// land's, about the night land's tint, so woods and water stay dim.
/// Integers and tables only: a lookup a byte, a few a block.
#[derive(Clone)]
pub struct Night {
    y: [u8; 256],
    /// The chroma of a warm block, and of another.
    warm_cb: [u8; 256],
    warm_cr: [u8; 256],
    cool_cb: [u8; 256],
    cool_cr: [u8; 256],
    /// The luma lift of a block by its warmth: Cr - Cb + 256.
    lift: [u8; 512],
}

/// The night land (as `scripts/map-tiles.py --night` draws it).
pub const NIGHT_LAND: [u8; 3] = [30, 34, 40];

/// Luma steps at night for one by day, sixteenths: above the land's,
/// below it near the land's, and below it further off (past
/// `NIGHT_NEAR`).
const NIGHT_UP: i32 = 52;
const NIGHT_DOWN: i32 = 8;
const NIGHT_FAR: i32 = 2;
const NIGHT_NEAR: i32 = 30;
/// A block is warm past this much more Cr - Cb than the land's; its luma
/// is lifted by `NIGHT_LIFT` sixteenths a step past it, up to
/// `NIGHT_ROAD` (the roads at night).
const NIGHT_WARM: i32 = 12;
const NIGHT_LIFT: i32 = 64;
const NIGHT_ROAD: i32 = 128;
/// Warmer than this (past the land's), a block is lifted less and less.
const NIGHT_RED: i32 = 56;
/// Of the chroma's distance from the land's, kept: sixteenths, warm and
/// not.
const NIGHT_WARM_KEEP: i32 = 16;
const NIGHT_COOL_KEEP: i32 = 7;

impl Night {
    /// The tables for a set whose land is `land` (RGB) by day.
    pub fn new(land: [u8; 3]) -> Self {
        let (ly, lcb, lcr) = ycc(land);
        let (ny, ncb, ncr) = ycc(NIGHT_LAND);
        let (ly, ny) = (i32::from(ly), i32::from(ny));
        let mut night = Self {
            y: [0; 256],
            warm_cb: [0; 256],
            warm_cr: [0; 256],
            cool_cb: [0; 256],
            cool_cr: [0; 256],
            lift: [0; 512],
        };
        let pull = |v: i32, land: u8, night: u8, keep: i32| {
            let c = i32::from(night) + ((v - i32::from(land)) * keep) / 16;
            c.clamp(16, 240) as u8
        };
        for v in 0..256i32 {
            let d = v - ly;
            let n = if d >= 0 {
                ny + (d * NIGHT_UP + 8) / 16
            } else {
                let near = (-d).min(NIGHT_NEAR);
                let far = (-d - NIGHT_NEAR).max(0);
                ny + (near * NIGHT_DOWN + far * NIGHT_FAR + 8) / 16
            };
            let i = v as usize;
            night.y[i] = n.clamp(16, 235) as u8;
            night.warm_cb[i] = pull(v, lcb, ncb, NIGHT_WARM_KEEP);
            night.warm_cr[i] = pull(v, lcr, ncr, NIGHT_WARM_KEEP);
            night.cool_cb[i] = pull(v, lcb, ncb, NIGHT_COOL_KEEP);
            night.cool_cr[i] = pull(v, lcr, ncr, NIGHT_COOL_KEEP);
        }
        let land_warmth = i32::from(lcr) - i32::from(lcb);
        for (i, l) in night.lift.iter_mut().enumerate() {
            let warmth = i as i32 - 256 - land_warmth;
            let mut lift = ((warmth - NIGHT_WARM).max(0) * NIGHT_LIFT / 16).min(255);
            // Redder than any road: the footpaths' thin red lines, kept
            // dim as the night tiles have them.
            if warmth > NIGHT_RED {
                lift = lift.min((NIGHT_ROAD - (warmth - NIGHT_RED) * 6).max(0));
            }
            *l = lift as u8;
        }
        night
    }

    /// A limited-range luma and chroma pair at night, as `apply` makes
    /// a block of it.
    pub fn ycc(&self, (y, cb, cr): (u8, u8, u8)) -> (u8, u8, u8) {
        let lift = self.lift[usize::from(cr) + 256 - usize::from(cb)];
        let n = self.y[usize::from(y)];
        let n = n.max(n.saturating_add(lift).min(NIGHT_ROAD as u8));
        if lift > 0 {
            (
                n,
                self.warm_cb[usize::from(cb)],
                self.warm_cr[usize::from(cr)],
            )
        } else {
            (
                n,
                self.cool_cb[usize::from(cb)],
                self.cool_cr[usize::from(cr)],
            )
        }
    }

    /// An NV12 tile `side` pixels a side (its luma, then its Cb, Cr
    /// pairs) made night, in place.
    pub fn apply(&self, tile: &mut [u8], side: usize) {
        if tile.len() < side * side * 3 / 2 {
            return;
        }
        let (luma, chroma) = tile.split_at_mut(side * side);
        let road = NIGHT_ROAD as u8;
        // Two rows of luma and their row of chroma pairs at a time, a two
        // by two block at a time: no index to check in the loop.
        let rows = luma
            .chunks_exact_mut(2 * side)
            .map(|r| r.split_at_mut(side));
        for (pairs, (top, bottom)) in chroma.chunks_exact_mut(side).zip(rows) {
            let blocks = pairs
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(top.as_chunks_mut::<2>().0)
                .zip(bottom.as_chunks_mut::<2>().0);
            for ((pair, t), b) in blocks {
                let [cb, cr] = *pair;
                let lift = self.lift[usize::from(cr) + 256 - usize::from(cb)];
                let night = |v: u8| {
                    let n = self.y[usize::from(v)];
                    n.max(n.saturating_add(lift).min(road))
                };
                *t = [night(t[0]), night(t[1])];
                *b = [night(b[0]), night(b[1])];
                *pair = if lift > 0 {
                    [self.warm_cb[usize::from(cb)], self.warm_cr[usize::from(cr)]]
                } else {
                    [self.cool_cb[usize::from(cb)], self.cool_cr[usize::from(cr)]]
                };
            }
        }
    }
}

/// The position dot: its fill and ring, and their radii in pixels.
const DOT: [u8; 3] = [26, 115, 232];
const RING: [u8; 3] = [255, 255, 255];
const DOT_R: i64 = 9;
const RING_R: i64 = 13;

/// Draw the position dot centred at (`cx`, `cy`) on an NV12 canvas of
/// `width` x `height` whose rows are `pitch` bytes apart and whose chroma
/// begins at `chroma`; the parts off the canvas are left out. Written, not
/// read: the canvas may be write-combined memory.
pub fn dot(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    (width, height): (u32, u32),
    (cx, cy): (i64, i64),
) {
    let (w, h) = (i64::from(width), i64::from(height));
    if cx + RING_R < 0 || cy + RING_R < 0 || cx - RING_R >= w || cy - RING_R >= h {
        return;
    }
    let (dot_y, dot_cb, dot_cr) = ycc(DOT);
    let (ring_y, ring_cb, ring_cr) = ycc(RING);
    let inside = |dx: i64, dy: i64, r: i64| dx * dx + dy * dy <= r * r;
    for y in (cy - RING_R).max(0)..(cy + RING_R + 1).min(h) {
        for x in (cx - RING_R).max(0)..(cx + RING_R + 1).min(w) {
            let (dx, dy) = (x - cx, y - cy);
            let v = if inside(dx, dy, DOT_R) {
                dot_y
            } else if inside(dx, dy, RING_R) {
                ring_y
            } else {
                continue;
            };
            if let Some(p) = dst.get_mut(y as usize * pitch + x as usize) {
                *p = v;
            }
        }
    }
    // The chroma: one pair a two by two block, by the block's middle.
    for by in ((cy - RING_R).max(0) / 2)..((cy + RING_R + 2).min(h) / 2) {
        for bx in ((cx - RING_R).max(0) / 2)..((cx + RING_R + 2).min(w) / 2) {
            // The block's middle, in half pixels against the centre's.
            let (dx2, dy2) = (4 * bx + 1 - 2 * cx, 4 * by + 1 - 2 * cy);
            let (cb, cr) = if inside(dx2, dy2, 2 * DOT_R) {
                (dot_cb, dot_cr)
            } else if inside(dx2, dy2, 2 * RING_R) {
                (ring_cb, ring_cr)
            } else {
                continue;
            };
            let at = chroma + by as usize * pitch + 2 * bx as usize;
            if let Some(p) = dst.get_mut(at..at + 2) {
                p.copy_from_slice(&[cb, cr]);
            }
        }
    }
}

/// The speed camera sign: a red ring round a white disc with a dark
/// camera in it, its radii in pixels.
const SIGN_RING: [u8; 3] = [220, 38, 38];
const SIGN_FILL: [u8; 3] = [255, 255, 255];
const SIGN_INK: [u8; 3] = [33, 33, 33];
const SIGN_R: i64 = 11;
const SIGN_FILL_R: i64 = 8;
/// How far the sign reaches from its centre, in pixels.
pub const SIGN_REACH: i64 = SIGN_R + 1;

/// Draw the speed camera sign centred at (`cx`, `cy`) on an NV12 canvas,
/// only inside `clip` (left, top, right, bottom, in pixels; a chroma pair
/// only when its whole block is inside). Written, not read. `turn`: how
/// the picture lies in the canvas, the camera in it turned the same way.
pub fn camera_sign(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    (width, height): (u32, u32),
    clip: (i64, i64, i64, i64),
    (cx, cy): (i64, i64),
    turn: Rotate,
) {
    let (cl, ct) = (clip.0.max(0), clip.1.max(0));
    let (cr, cb) = (clip.2.min(i64::from(width)), clip.3.min(i64::from(height)));
    if cx + SIGN_R < cl || cy + SIGN_R < ct || cx - SIGN_R >= cr || cy - SIGN_R >= cb {
        return;
    }
    let ring = ycc(SIGN_RING);
    let (fill_y, ink_y) = (ycc(SIGN_FILL).0, ycc(SIGN_INK).0);
    let inside = |dx: i64, dy: i64, r: i64| dx * dx + dy * dy <= r * r;
    // The camera: a body, the bump on its top, a lens in it; by where
    // the pixel is from the sign's middle as the user sees it.
    let upright = turn.back();
    let ink = |dx: i64, dy: i64| {
        let (dx, dy) = upright.way((dx, dy));
        let body = (-5..=5).contains(&dx) && (-2..=4).contains(&dy);
        let bump = (-2..=1).contains(&dx) && (-4..=-3).contains(&dy);
        let lens = dx * dx + (dy - 1) * (dy - 1) <= 4;
        (body || bump) && !lens
    };
    for y in (cy - SIGN_R).max(ct)..(cy + SIGN_R + 1).min(cb) {
        for x in (cx - SIGN_R).max(cl)..(cx + SIGN_R + 1).min(cr) {
            let (dx, dy) = (x - cx, y - cy);
            let v = if inside(dx, dy, SIGN_FILL_R) {
                if ink(dx, dy) { ink_y } else { fill_y }
            } else if inside(dx, dy, SIGN_R) {
                ring.0
            } else {
                continue;
            };
            if let Some(p) = dst.get_mut(y as usize * pitch + x as usize) {
                *p = v;
            }
        }
    }
    // The chroma by each block's middle: red in the ring, none inside.
    for by in (cy - SIGN_R).max(ct).div_euclid(2)..(cy + SIGN_R + 2).min(cb).div_euclid(2) {
        for bx in (cx - SIGN_R).max(cl).div_euclid(2)..(cx + SIGN_R + 2).min(cr).div_euclid(2) {
            if 2 * bx < cl || 2 * by < ct || 2 * bx + 2 > cr || 2 * by + 2 > cb {
                continue;
            }
            let (dx2, dy2) = (4 * bx + 1 - 2 * cx, 4 * by + 1 - 2 * cy);
            let pair = if inside(dx2, dy2, 2 * SIGN_FILL_R) {
                [128, 128]
            } else if inside(dx2, dy2, 2 * SIGN_R) {
                [ring.1, ring.2]
            } else {
                continue;
            };
            let at = chroma + by as usize * pitch + 2 * bx as usize;
            if let Some(p) = dst.get_mut(at..at + 2) {
                p.copy_from_slice(&pair);
            }
        }
    }
}

/// The quarter (`qx`, `qy`, each 0 or 1) of an NV12 tile `side` pixels a
/// side, at twice the size, as a whole tile: bilinear, from the samples
/// around it in the tile too, so the quarters meet without a seam.
pub fn enlarge_quarter(src: &[u8], side: usize, (qx, qy): (usize, usize), dst: &mut [u8]) {
    let (src_y, src_c) = src.split_at(side * side);
    let (dst_y, dst_c) = dst.split_at_mut(side * side);
    let half = side / 2;
    up2(
        src_y,
        (side, side),
        1,
        (qx * half, qy * half),
        (half, half),
        dst_y,
    );
    // The chroma: half as many pairs each way, each of the pair alone.
    let quarter = side / 4;
    up2(
        src_c,
        (half, half),
        2,
        (qx * quarter, qy * quarter),
        (quarter, quarter),
        dst_c,
    );
}

/// Twice the size, bilinear: the `w` x `h` region at (`ox`, `oy`) of a
/// plane of `sw` x `sh` samples, `n` bytes to a sample (each byte on its
/// own), into `dst`, `2w` x `2h` samples. Each new sample is 3/4 of its
/// nearest and 1/4 of the next each way; at the plane's edge the nearest
/// stands in for the next. Done a row at a time: the two source rows
/// blended once (3:1), then the blend widened (3:1 again).
fn up2(
    src: &[u8],
    (sw, sh): (usize, usize),
    n: usize,
    (ox, oy): (usize, usize),
    (w, h): (usize, usize),
    dst: &mut [u8],
) {
    // The region's columns and one more each side (the plane's edge
    // repeated where there is none).
    let x0 = ox.saturating_sub(1);
    let x1 = (ox + w + 1).min(sw);
    let pad_left = usize::from(ox == 0);
    let mut blend = vec![0u16; (w + 2) * n];
    let row = 2 * w * n;
    for dy in 0..2 * h {
        let sy = oy + dy / 2;
        let ny = if dy % 2 == 0 {
            sy.saturating_sub(1)
        } else {
            (sy + 1).min(sh - 1)
        };
        let a = &src[(sy * sw + x0) * n..(sy * sw + x1) * n];
        let b = &src[(ny * sw + x0) * n..(ny * sw + x1) * n];
        // blend[k] is source column ox - 1 + k, in sixteenths / 4.
        let at = pad_left * n;
        for ((o, &p), &q) in blend[at..].iter_mut().zip(a).zip(b) {
            *o = 3 * u16::from(p) + u16::from(q);
        }
        if pad_left == 1 {
            blend.copy_within(n..2 * n, 0);
        }
        let filled = at + a.len();
        if filled < blend.len() {
            blend.copy_within(filled - n..filled, filled);
        }
        let line = &mut dst[dy * row..(dy + 1) * row];
        for i in 0..w {
            let (l, m, r) = (i * n, (i + 1) * n, (i + 2) * n);
            for c in 0..n {
                let mid = 3 * u32::from(blend[m + c]);
                line[2 * i * n + c] = ((mid + u32::from(blend[l + c]) + 8) / 16) as u8;
                line[(2 * i + 1) * n + c] = ((mid + u32::from(blend[r + c]) + 8) / 16) as u8;
            }
        }
    }
}

/// The heading arrow: half its length, in pixels, and its white edge.
const ARROW_R: f64 = 15.0;
const ARROW_EDGE: f64 = 3.0;

/// How far from its middle the dot or the arrow can reach, in pixels, with
/// a pixel to spare.
pub const MARKER_REACH: i64 = 23;

/// Draw the heading arrow centred at (`cx`, `cy`), pointing along
/// `heading` (any length, x right, y down), on an NV12 canvas as `dot`
/// does: a blue arrowhead with a white edge.
#[cfg(test)]
pub fn arrow(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    at: (i64, i64),
    heading: (i32, i32),
) {
    arrow_with(dst, pitch, chroma, size, at, heading, |p| p, |p| p);
}

/// The dot or the arrow on `out`, at the pixel `at` of the picture as the
/// user sees it and along `heading` there: turned with the picture where
/// it lies turned in its buffer.
pub fn marker_on(out: &mut Surface<'_>, at: (i64, i64), heading: Option<(i32, i32)>) {
    let bounds = out.bounds();
    let (turn, whole) = (out.turn, out.whole);
    let pixel = |p: (i64, i64)| turn.pixel(p, whole.0, whole.1);
    match heading {
        None => dot(out.pixels, out.pitch, out.chroma, bounds, pixel(at)),
        Some(h) => arrow_with(
            out.pixels,
            out.pitch,
            out.chroma,
            bounds,
            at,
            h,
            pixel,
            |p| turn.point(p, 16, whole.0, whole.1),
        ),
    }
}

/// `arrow`, worked out at (`cx`, `cy`) along `heading` and then put where
/// `pixel` has that pixel and `point` its corners (1/16 px) on the canvas:
/// as they are, or turned with a picture that lies turned.
#[allow(clippy::too_many_arguments)]
fn arrow_with(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    (cx, cy): (i64, i64),
    heading: (i32, i32),
    pixel: impl Fn((i64, i64)) -> (i64, i64),
    point: impl Fn((i64, i64)) -> (i64, i64),
) {
    let (hx, hy) = (f64::from(heading.0), f64::from(heading.1));
    let len = hx.hypot(hy);
    if len == 0.0 {
        dot(dst, pitch, chroma, size, pixel((cx, cy)));
        return;
    }
    let (ux, uy) = (hx / len, hy / len);
    // An arrowhead: the tip ahead, two wings behind, a notch between them;
    // as two triangles, tip-wing-notch on each side. Corners in 1/16 px.
    let shape = |r: f64| {
        let at = |along: f64, across: f64| {
            let x = cx as f64 + ux * along - uy * across;
            let y = cy as f64 + uy * along + ux * across;
            point(((x * 16.0) as i64, (y * 16.0) as i64))
        };
        let tip = at(r, 0.0);
        let left = at(-0.8 * r, -0.75 * r);
        let right = at(-0.8 * r, 0.75 * r);
        let notch = at(-0.35 * r, 0.0);
        [[tip, left, notch], [tip, notch, right]]
    };
    fill(
        dst,
        pitch,
        chroma,
        size,
        &shape(ARROW_R + ARROW_EDGE * 1.6),
        RING,
    );
    fill(dst, pitch, chroma, size, &shape(ARROW_R), DOT);
}

/// Fill the triangles (corners in 1/16 px) with `colour`, clipped to the
/// canvas: each pixel by its middle, each chroma pair by its block's.
fn fill(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    (width, height): (u32, u32),
    tris: &[[(i64, i64); 3]],
    colour: [u8; 3],
) {
    let (w, h) = (i64::from(width), i64::from(height));
    let (y_val, cb, cr) = ycc(colour);
    let xs = tris.iter().flatten().map(|p| p.0);
    let ys = tris.iter().flatten().map(|p| p.1);
    let (x0, x1) = (
        xs.clone().min().unwrap_or(0) / 16 - 1,
        xs.max().unwrap_or(0) / 16 + 1,
    );
    let (y0, y1) = (
        ys.clone().min().unwrap_or(0) / 16 - 1,
        ys.max().unwrap_or(0) / 16 + 1,
    );
    if x1 < 0 || y1 < 0 || x0 >= w || y0 >= h {
        return;
    }
    let edge = |a: (i64, i64), b: (i64, i64), p: (i64, i64)| {
        (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
    };
    let inside = |p: (i64, i64)| {
        tris.iter().any(|t| {
            let (e0, e1, e2) = (
                edge(t[0], t[1], p),
                edge(t[1], t[2], p),
                edge(t[2], t[0], p),
            );
            (e0 >= 0 && e1 >= 0 && e2 >= 0) || (e0 <= 0 && e1 <= 0 && e2 <= 0)
        })
    };
    for y in y0.max(0)..=y1.min(h - 1) {
        for x in x0.max(0)..=x1.min(w - 1) {
            if inside((x * 16 + 8, y * 16 + 8))
                && let Some(p) = dst.get_mut(y as usize * pitch + x as usize)
            {
                *p = y_val;
            }
        }
    }
    for by in (y0.max(0) / 2)..=(y1.min(h - 1) / 2) {
        for bx in (x0.max(0) / 2)..=(x1.min(w - 1) / 2) {
            // The block's middle: between its four pixels.
            if inside((bx * 32 + 16, by * 32 + 16)) {
                let at = chroma + by as usize * pitch + 2 * bx as usize;
                if let Some(p) = dst.get_mut(at..at + 2) {
                    p.copy_from_slice(&[cb, cr]);
                }
            }
        }
    }
}

/// The route line: its fill and edge, and their half widths in 1/16 px.
const ROUTE: [u8; 3] = [66, 133, 244];
const ROUTE_EDGE: [u8; 3] = [24, 82, 190];
/// The part driven: grey, its edge darker.
const BEHIND: [u8; 3] = [160, 164, 172];
const BEHIND_EDGE: [u8; 3] = [112, 116, 124];
const ROUTE_R: i64 = 4 * 16;
const ROUTE_EDGE_R: i64 = 6 * 16;

/// Draw the route through `points` (canvas pixels times 16) on an NV12
/// canvas, only inside `clip` (left, top, right, bottom, in pixels): a
/// line with a darker edge, round where it turns; its widths divided by
/// `shrink`, for a picture drawn at a fraction of the panel's resolution
/// and scaled up to it.
#[allow(clippy::too_many_arguments)]
pub fn route_by(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    clip: (i64, i64, i64, i64),
    points: &[(i64, i64)],
    shrink: i64,
) {
    let shrink = shrink.max(1);
    thick(
        dst,
        pitch,
        chroma,
        size,
        clip,
        points,
        ROUTE_EDGE_R / shrink,
        ROUTE_EDGE,
    );
    thick(
        dst,
        pitch,
        chroma,
        size,
        clip,
        points,
        ROUTE_R / shrink,
        ROUTE,
    );
}

/// The route already driven: as `route_by`, in grey.
#[allow(clippy::too_many_arguments)]
pub fn route_behind_by(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    clip: (i64, i64, i64, i64),
    points: &[(i64, i64)],
    shrink: i64,
) {
    let shrink = shrink.max(1);
    thick(
        dst,
        pitch,
        chroma,
        size,
        clip,
        points,
        ROUTE_EDGE_R / shrink,
        BEHIND_EDGE,
    );
    thick(
        dst,
        pitch,
        chroma,
        size,
        clip,
        points,
        ROUTE_R / shrink,
        BEHIND,
    );
}

/// Every pixel (by its middle) and chroma pair (by its block's) within
/// `r` of the line through `points`, inside `clip`, set to `colour`: each
/// segment's capsule filled row by row as the span it covers, worked out
/// from its ends and its band, not tested pixel by pixel over its box.
/// The line is best simplified first (`simplified`): points every few
/// pixels along a straight road are one segment then.
#[allow(clippy::too_many_arguments)]
fn thick(
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    (width, height): (u32, u32),
    clip: (i64, i64, i64, i64),
    points: &[(i64, i64)],
    r: i64,
    colour: [u8; 3],
) {
    let (w, h) = (i64::from(width), i64::from(height));
    let (cl, ct) = (clip.0.max(0), clip.1.max(0));
    let (cr, cb) = (clip.2.min(w), clip.3.min(h));
    if cl >= cr || ct >= cb {
        return;
    }
    let (y_val, cb_val, cr_val) = ycc(colour);
    // The segments, the long ones cut (1/16 px: 256 pixels a piece), so
    // that no square overflows an i64.
    const PIECE: i64 = 256 * 16;
    let mut pieces = Vec::with_capacity(points.len());
    for pair in points.windows(2) {
        let (p, q) = (pair[0], pair[1]);
        // Wholly outside the clip: neither drawn nor cut.
        if ((p.0.max(q.0) + r) >> 4) < cl
            || ((p.0.min(q.0) - r) >> 4) >= cr
            || ((p.1.max(q.1) + r) >> 4) < ct
            || ((p.1.min(q.1) - r) >> 4) >= cb
        {
            continue;
        }
        let n = (q.0 - p.0).abs().max((q.1 - p.1).abs()) / PIECE + 1;
        for k in 0..n {
            let at = |k: i64| (p.0 + (q.0 - p.0) * k / n, p.1 + (q.1 - p.1) * k / n);
            pieces.push((at(k), at(k + 1)));
        }
    }
    let halves = disc_halves(r);
    for (p, q) in pieces {
        let cap = Capsule::new(p, q, r, &halves);
        // The segment's box, widened by r, in pixels, inside the clip.
        let x0 = ((p.0.min(q.0) - r) >> 4).max(cl);
        let x1 = (((p.0.max(q.0) + r) >> 4) + 1).min(cr);
        let y0 = ((p.1.min(q.1) - r) >> 4).max(ct);
        let y1 = (((p.1.max(q.1) + r) >> 4) + 1).min(cb);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        for y in y0..y1 {
            // The pixels whose middles lie in the capsule's span.
            if let Some((l, rt)) = cap.span(y * 16 + 8) {
                let xa = ((l - 8 + 15).div_euclid(16)).max(x0);
                let xb = ((rt - 8).div_euclid(16) + 1).min(x1);
                if xa < xb
                    && let Some(row) = dst.get_mut(y as usize * pitch + xa as usize..)
                {
                    let n = ((xb - xa) as usize).min(row.len());
                    row[..n].fill(y_val);
                }
            }
        }
        for by in (y0 / 2)..((y1 + 1) / 2) {
            if let Some((l, rt)) = cap.span(by * 32 + 16) {
                let ba = ((l - 16 + 31).div_euclid(32)).max(x0 / 2);
                let bb = ((rt - 16).div_euclid(32) + 1).min((x1 + 1) / 2);
                for bx in ba..bb {
                    let at = chroma + by as usize * pitch + 2 * bx as usize;
                    if let Some(v) = dst.get_mut(at..at + 2) {
                        v.copy_from_slice(&[cb_val, cr_val]);
                    }
                }
            }
        }
    }
}

/// `points` with those left out that lie within `tol` of the line between
/// the ones kept.
#[cfg(test)]
pub fn simplified(points: &[(i64, i64)], tol: i64) -> Vec<(i64, i64)> {
    simplified_kept(points, tol)
        .into_iter()
        .map(|i| points[i])
        .collect()
}

/// The indices, in order, of the points that may stay when `points` is
/// simplified: those left out lie within `tol` of the line between the
/// ones kept (Douglas and Peucker's way, without recursion). A route is
/// simplified once a zoom, to the pixel, before it is drawn (the viewer):
/// drawn as it comes, its thousands of points would cost tens of
/// milliseconds a frame. The indices let the drive's step, an index into
/// the whole route, find its place in the line drawn.
pub fn simplified_kept(points: &[(i64, i64)], tol: i64) -> Vec<usize> {
    let n = points.len();
    if n < 3 {
        return (0..n).collect();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (p, q) = (points[a], points[b]);
        let (dx, dy) = (i128::from(q.0 - p.0), i128::from(q.1 - p.1));
        let len2 = dx * dx + dy * dy;
        // The point furthest from the line p-q, by its distance squared
        // times len2 (no division, no float: the CPU has none).
        let mut worst = (0i128, a);
        for (i, &c) in points.iter().enumerate().take(b).skip(a + 1) {
            let (cx, cy) = (i128::from(c.0 - p.0), i128::from(c.1 - p.1));
            let d = if len2 > 0 {
                let cross = cx * dy - cy * dx;
                cross * cross
            } else {
                (cx * cx + cy * cy) * len2.max(1)
            };
            if d > worst.0 {
                worst = (d, i);
            }
        }
        let tol2 = i128::from(tol) * i128::from(tol) * len2.max(1);
        if worst.0 > tol2 {
            keep[worst.1] = true;
            stack.push((a, worst.1));
            stack.push((worst.1, b));
        }
    }
    keep.iter()
        .enumerate()
        .filter_map(|(i, &k)| k.then_some(i))
        .collect()
}

/// A segment p-q widened by r (1/16 px): the discs at its ends and the
/// band between, whose span on a row is worked out, not tested.
struct Capsule<'a> {
    p: (i64, i64),
    q: (i64, i64),
    r: i64,
    /// A disc's half width at each offset from its middle, 0..=r.
    halves: &'a [i64],
    /// The band's edges, from its corners (p and q each moved by the
    /// normal of length r, either way): each from `ya` to `yb` (`ya` <=
    /// `yb`), its x at `ya` and its x a unit of y further, both in
    /// 1/65536 (so a row costs a multiply, not a division, which this CPU
    /// has not); an edge along a row is its two x's with no slope.
    edges: [Edge; 4],
}

#[derive(Clone, Copy)]
struct Edge {
    ya: i64,
    yb: i64,
    x_at_ya: i64,
    slope: i64,
    /// Along a row: from x_at_ya to this.
    x_end: i64,
}

/// A disc of radius `r`'s half width at each offset 0..=r from its
/// middle, worked out once for a line.
fn disc_halves(r: i64) -> Vec<i64> {
    (0..=r).map(|dy| isqrt(r * r - dy * dy)).collect()
}

impl<'a> Capsule<'a> {
    fn new(p: (i64, i64), q: (i64, i64), r: i64, halves: &'a [i64]) -> Self {
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        let len = isqrt(dx * dx + dy * dy).max(1);
        let n = (-dy * r / len, dx * r / len);
        let corners = [
            (p.0 + n.0, p.1 + n.1),
            (q.0 + n.0, q.1 + n.1),
            (q.0 - n.0, q.1 - n.1),
            (p.0 - n.0, p.1 - n.1),
        ];
        let edges = std::array::from_fn(|i| {
            let (a, b) = (corners[i], corners[(i + 1) % 4]);
            let (a, b) = if a.1 <= b.1 { (a, b) } else { (b, a) };
            if a.1 == b.1 {
                Edge {
                    ya: a.1,
                    yb: b.1,
                    x_at_ya: a.0.min(b.0) << 16,
                    slope: 0,
                    x_end: a.0.max(b.0) << 16,
                }
            } else {
                Edge {
                    ya: a.1,
                    yb: b.1,
                    x_at_ya: a.0 << 16,
                    slope: ((b.0 - a.0) << 16) / (b.1 - a.1),
                    x_end: b.0 << 16,
                }
            }
        });
        Self {
            p,
            q,
            r,
            halves,
            edges,
        }
    }

    /// The x-span (1/16 px, both ends in) the capsule covers at `y`
    /// (1/16 px), when any.
    fn span(&self, y: i64) -> Option<(i64, i64)> {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for c in [self.p, self.q] {
            let dy = y - c.1;
            if dy.abs() <= self.r {
                let half = self.halves[dy.unsigned_abs() as usize];
                lo = lo.min(c.0 - half);
                hi = hi.max(c.0 + half);
            }
        }
        // The band: where each of its edges crosses the row.
        for e in &self.edges {
            if y < e.ya || y > e.yb {
                continue;
            }
            if e.ya == e.yb {
                // Along the row: both ends.
                lo = lo.min(e.x_at_ya >> 16);
                hi = hi.max(e.x_end >> 16);
                continue;
            }
            let x = (e.x_at_ya + e.slope * (y - e.ya)) >> 16;
            lo = lo.min(x);
            hi = hi.max(x);
        }
        (lo <= hi).then_some((lo, hi))
    }
}

/// The integer square root (floor), bit by bit: no float, the CPU has
/// none.
fn isqrt(v: i64) -> i64 {
    if v <= 0 {
        return 0;
    }
    let mut x = 0i64;
    let mut bit = 1i64 << ((63 - v.leading_zeros() as i64) & !1);
    let mut rest = v;
    while bit != 0 {
        if rest >= x + bit {
            rest -= x + bit;
            x = (x >> 1) + bit;
        } else {
            x >>= 1;
        }
        bit >>= 2;
    }
    x
}

/// Tiles laid out around a point for a rotated view: `cols` x `rows`
/// tiles (NV12, `side` a side), row by row; None where there is no tile.
pub struct Grid<'a> {
    pub tiles: Vec<Option<&'a [u8]>>,
    pub cols: usize,
    pub rows: usize,
    pub side: usize,
    /// The land colour, for outside the tiles: luma, Cb, Cr.
    pub land: (u8, u8, u8),
    /// The grid is laid out with its rows and columns swapped, and so is
    /// each tile (`swap_tile`): the tile of column c and row r is at row
    /// c and column r, `cols` and `rows` counted that way. The same
    /// picture, for a frame whose rows run down the tiles (`rotate`).
    pub swapped: bool,
    /// The grid and each of its tiles lie turned (`turn_tile`), as the
    /// tiles are kept for a panel on its side: the pixel (x, y) of the
    /// grid as the map lies is at `turn.pixel((x, y), ..)` of the grid as
    /// laid out, and `swapped` swaps that. `cols` and `rows` are counted
    /// as it is laid out. The same picture again.
    pub turn: Rotate,
}

impl Grid<'_> {
    /// A step on the map as the grid is laid out.
    fn laid(&self, v: (i64, i64)) -> (i64, i64) {
        let v = self.turn.way(v);
        if self.swapped { (v.1, v.0) } else { v }
    }

    /// A point of the map's grid (1/65536 pixels) as the grid is laid
    /// out: the last 65536th of a pixel one way is the first the other.
    fn laid_point(&self, (x, y): (i64, i64)) -> (i64, i64) {
        // The size of the grid as the map lies, in 1/65536 pixels.
        let (cols, rows) = if self.swapped != self.turn.turned() {
            (self.rows, self.cols)
        } else {
            (self.cols, self.rows)
        };
        let (w, h) = ((cols * self.side) as i64, (rows * self.side) as i64);
        let v = match self.turn {
            Rotate::None => (x, y),
            Rotate::Right => ((h << 16) - 1 - y, x),
            Rotate::Left => (y, (w << 16) - 1 - x),
        };
        if self.swapped { (v.1, v.0) } else { v }
    }

    /// The block of columns for a step `across` the picture
    /// (`block_for`).
    fn block(&self, across: (i64, i64)) -> usize {
        block_for(self.laid(across))
    }
}

/// An NV12 tile of 256 pixels a side turned a quarter, as a panel on its
/// side scans it: the sample at (x, y) of `src` at `turn.pixel((x, y),
/// 256, 256)` of `dst`, the luma and the chroma's pairs alike (a pair is
/// for two by two pixels, so it turns as one). The tiles of a turned
/// display are kept so, each turned once when it is decoded: a canvas is
/// then composed from them row by row and a frame turned from them as on
/// any display. Read and written as `swap_tile` does, sixteen of the
/// tile's rows at a time. Not turned at all: a copy.
pub fn turn_tile(src: &[u8], dst: &mut [u8], turn: Rotate) {
    const S: usize = 256;
    const P: usize = S / 2;
    match turn {
        Rotate::None => {
            if let (Some(src), Some(dst)) = (src.get(..S * S * 3 / 2), dst.get_mut(..S * S * 3 / 2))
            {
                dst.copy_from_slice(src);
            }
        }
        // `dst`'s row r and column c is the tile's column r, counted from
        // its bottom row up.
        Rotate::Right => turn_by(
            src,
            dst,
            |r, c| ((S - 1 - c) << 8) | r,
            |r, c| ((P - 1 - c) << 8) | (2 * r),
        ),
        // The tile's row c, counted from its right column back.
        Rotate::Left => turn_by(
            src,
            dst,
            |r, c| (c << 8) | (S - 1 - r),
            |r, c| (c << 8) | (2 * (P - 1 - r)),
        ),
    }
}

/// A tile into `dst`, each luma sample of `dst`'s row `r` and column `c`
/// from byte `luma(r, c)` of `src`'s luma, each pair from the two bytes at
/// `pair(r, c)` of its chroma (rows and columns of pairs).
#[inline(always)]
fn turn_by(
    src: &[u8],
    dst: &mut [u8],
    luma: impl Fn(usize, usize) -> usize,
    pair: impl Fn(usize, usize) -> usize,
) {
    const S: usize = 256;
    let (Some(src), Some(dst)) = (src.get(..S * S * 3 / 2), dst.get_mut(..S * S * 3 / 2)) else {
        return;
    };
    let (sy, sc) = src.split_at(S * S);
    let (dy, dc) = dst.split_at_mut(S * S);
    let sy: &[u8; S * S] = sy.try_into().expect("a tile's luma");
    let sc: &[u8; S * S / 2] = sc.try_into().expect("a tile's chroma");
    for r0 in (0..S).step_by(64) {
        for c0 in (0..S).step_by(16) {
            for r in r0..r0 + 64 {
                let Some(out) = dy.get_mut(r * S + c0..r * S + c0 + 16) else {
                    return;
                };
                for (i, four) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let at = |k: usize| sy[luma(r, c0 + 4 * i + k) & 0xffff];
                    *four = [at(0), at(1), at(2), at(3)];
                }
            }
        }
    }
    for r0 in (0..S / 2).step_by(16) {
        for c0 in (0..S / 2).step_by(16) {
            for r in r0..r0 + 16 {
                let Some(out) = dc.get_mut(r * S + 2 * c0..r * S + 2 * c0 + 32) else {
                    return;
                };
                for (i, four) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let at = |k: usize| pair(r, c0 + 2 * i + k) & 0x7ffe;
                    let (a, b) = (at(0), at(1));
                    *four = [sc[a], sc[a + 1], sc[b], sc[b + 1]];
                }
            }
        }
    }
}

/// An NV12 tile of 256 pixels a side with its rows and columns swapped:
/// the sample at (x, y) of `src` at (y, x) of `dst`, the luma and the
/// chroma's pairs alike (a pair is for two by two pixels, so it swaps as
/// one). For a frame turned onto its side, whose rows would run down the
/// tile's: they run along the swapped tile's, where the next sample is
/// the next byte and not a row of 256 further on (`block_for`).
///
/// Sixteen of the tile's rows at a time, 64 bytes of each: two lines of
/// the cache from each, read once and whole, and no more rows than the
/// cache holds in the sets rows 256 bytes apart share (64 rows at a time
/// take 7 ms, all 256 take 22). Four samples to a word written. On the
/// F1C200s a tile takes 2.7 ms, where copying it takes 1.
pub fn swap_tile(src: &[u8], dst: &mut [u8]) {
    const S: usize = 256;
    let (Some(src), Some(dst)) = (src.get(..S * S * 3 / 2), dst.get_mut(..S * S * 3 / 2)) else {
        return;
    };
    let (sy, sc) = src.split_at(S * S);
    let (dy, dc) = dst.split_at_mut(S * S);
    let sy: &[u8; S * S] = sy.try_into().expect("a tile's luma");
    let sc: &[u8; S * S / 2] = sc.try_into().expect("a tile's chroma");
    // The luma: `dst`'s rows r (the tile's columns), its columns c (the
    // tile's rows).
    for r0 in (0..S).step_by(64) {
        for c0 in (0..S).step_by(16) {
            for r in r0..r0 + 64 {
                let Some(out) = dy.get_mut(r * S + c0..r * S + c0 + 16) else {
                    return;
                };
                for (i, four) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let at = |k: usize| sy[(((c0 + 4 * i + k) << 8) | r) & 0xffff];
                    *four = [at(0), at(1), at(2), at(3)];
                }
            }
        }
    }
    // The chroma: 128 rows of 128 pairs, a word two pairs.
    for r0 in (0..S / 2).step_by(16) {
        for c0 in (0..S / 2).step_by(16) {
            for r in r0..r0 + 16 {
                let Some(out) = dc.get_mut(r * S + 2 * c0..r * S + 2 * c0 + 32) else {
                    return;
                };
                for (i, four) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let at = |k: usize| (((c0 + 2 * i + k) << 8) | (2 * r)) & 0x7ffe;
                    let (a, b) = (at(0), at(1));
                    *four = [sc[a], sc[a + 1], sc[b], sc[b + 1]];
                }
            }
        }
    }
}

/// The widest block of columns turned at once (`block_for`): a narrower
/// picture is turned a whole row at a time.
pub(crate) const BLOCK_MAX: usize = 1024;

/// How many columns to turn at once, for a step `across` the picture: a
/// block's rows are made one under the other, so the tiles' bytes a row
/// reads are still in the cache for the next, and the block is as wide
/// as that allows. Measured on the F1C200s, whose data cache is 16 KB in
/// four ways of 128 lines of 32 bytes, where a line read from memory
/// costs 250 ns, two hundred instructions:
///
/// - Wider is better while it fits: the lines at a block's two edges are
///   read for a part of their bytes and read again for the block beside
///   it, a line in three of a 64 pixel block and one in nine of a 256
///   pixel one.
/// - The steeper the step runs down the tiles, the less fits: a tile's
///   rows are 256 bytes apart, which the cache maps onto 16 of its 128
///   sets, so a row of the picture that crosses many of them wants more
///   lines of those sets than their four ways hold, and they evict each
///   other (on its side, a 256 pixel block takes 133 ms, a 32 pixel one
///   25).
///
/// By the step's slope down the tiles, the widest block that was the
/// quickest (December 2026, a frame of 864 x 528): the whole row up to 6
/// degrees from the tiles' rows, where a row of the picture stays on a
/// few rows of the tiles (16 ms against 17 in blocks of 256), 512 pixels
/// to 11, 256 to 40, 192 to 48, 96 to 55, 64 to 62, then 32. A T-Head
/// C906, with twice the cache, agrees at the angles tried there.
pub(crate) fn block_for(across: (i64, i64)) -> usize {
    let (along, down) = (across.0.abs(), across.1.abs());
    if 10 * down <= along {
        BLOCK_MAX
    } else if 5 * down <= along {
        512
    } else if 6 * down <= 5 * along {
        256
    } else if 9 * down <= 10 * along {
        192
    } else if 7 * down <= 10 * along {
        96
    } else if 10 * down <= 19 * along {
        64
    } else {
        32
    }
}

/// A heading-up frame: each output pixel (u, v) of a `width` x `height`
/// NV12 canvas samples the grid at
///   origin + (u - ax) * across + (v - ay) * down
/// where `origin` is the grid point at the anchor (ax, ay), and `across`
/// and `down` the grid steps of one output pixel right and down; all in
/// 1/65536 grid pixels. Nearest sample. Written a block of columns at a
/// time (`block_for`), so the grid's reads stay in the cache, and a row's
/// words one after the other, so the output (write-combined memory) is
/// written in bursts.
///
/// The loop runs once a pixel, up to thirty frames a second while the map
/// turns, on a CPU without a divide instruction, so it is written for it:
/// 32-bit fixed point (a grid of up to 128 tiles a side fits), the tiles
/// found by shifting, never by dividing; a row begins where the one above
/// did plus `down`, by adding; a run of 32 samples that lies in one tile
/// is looked up by a loop of its own (`luma_run`), unrolled, four samples
/// to a word; a run across a tile's edge a word at a time.
///
/// On the F1C200s a frame of 864 x 528 takes 17 ms with the map upright
/// or upside down, 22 at 45 degrees and 25 to 27 on its side (22, 24 and
/// 31 before the block followed the angle). Some 7 ms of it is memory,
/// which no loop gets under: 21 000 cache lines of tiles read, and the
/// frame's 684 KB written. On its side the map is turned from swapped
/// tiles instead (`Grid::swapped`, `Tiles::grid_for`), which is the
/// upright case again: 45 degrees is then the slowest there is.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn rotate(
    grid: &Grid<'_>,
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    origin: (i64, i64),
    anchor: (i64, i64),
    across: (i64, i64),
    down: (i64, i64),
) {
    rotate_blocks(
        grid,
        dst,
        pitch,
        chroma,
        size,
        origin,
        anchor,
        across,
        down,
        grid.block(across),
        Colour::Whole,
        Rotate::None,
    );
}

/// `rotate` with the colour of `colour`: coarse is a quarter of the
/// colour's samples, for a frame that is on the panel a moment only.
///
/// `lies`: how the frame lies in `dst`, for a panel on its side. `dst`,
/// `size`, `anchor`, `across` and `down` are then the buffer's (a pixel
/// right in the buffer is a pixel up or down to the user), and only the
/// colour needs to know: a pair is sampled at the middle of its block as
/// the user sees it, so that the turned frame is the upright one, turned,
/// to the last sample.
#[allow(clippy::too_many_arguments)]
pub fn rotate_with(
    grid: &Grid<'_>,
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    size: (u32, u32),
    origin: (i64, i64),
    anchor: (i64, i64),
    across: (i64, i64),
    down: (i64, i64),
    colour: Colour,
    lies: Rotate,
) {
    rotate_blocks(
        grid,
        dst,
        pitch,
        chroma,
        size,
        origin,
        anchor,
        across,
        down,
        grid.block(across),
        colour,
        lies,
    );
}

/// How much of a turned frame's colour is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    /// A pair for each two by two pixels: the picture's own.
    Whole,
    /// A pair for each four by four pixels, at their middle, written
    /// four times: a quarter of the samples and half the tiles' rows
    /// read. The brightness is whole either way.
    Coarse,
}

/// `rotate`, `block` columns at a time (a multiple of 4, `BLOCK_MAX` at
/// most).
#[allow(clippy::too_many_arguments)]
pub(crate) fn rotate_blocks(
    grid: &Grid<'_>,
    dst: &mut [u8],
    pitch: usize,
    chroma: usize,
    (width, height): (u32, u32),
    origin: (i64, i64),
    (ax, ay): (i64, i64),
    across: (i64, i64),
    down: (i64, i64),
    block: usize,
    colour: Colour,
    lies: Rotate,
) {
    debug_assert_eq!(grid.side, 256, "the tiles are found by shifting");
    // From a block's first sample (its top left pixel in the buffer) to
    // where its colour is sampled: for two by two pixels their middle, for
    // four by four two pixels right and down of the top left, both as the
    // user sees the block. In a frame that lies turned the buffer's top
    // left pixel is another corner of it: clockwise its bottom left (up is
    // a pixel right in the buffer), the other way its top right.
    let (a, d) = (across, down);
    let half = |p: i64, q: i64| (p + q) / 2;
    let (mid, mid4) = match lies {
        Rotate::None => (
            (half(a.0, d.0), half(a.1, d.1)),
            (2 * (a.0 + d.0), 2 * (a.1 + d.1)),
        ),
        // As the user sees it, right is `d` and down is `-a`.
        Rotate::Right => (
            (half(d.0, -a.0) + a.0, half(d.1, -a.1) + a.1),
            (2 * d.0 + a.0, 2 * d.1 + a.1),
        ),
        // Right is `-d` and down is `a`.
        Rotate::Left => (
            (half(-d.0, a.0) + d.0, half(-d.1, a.1) + d.1),
            (2 * a.0 + d.0, 2 * a.1 + d.1),
        ),
    };
    let (mid, mid4) = (grid.laid(mid), grid.laid(mid4));
    // A grid laid out swapped or turned is sampled at the point laid out
    // the same way: the same sample.
    let (origin, across, down) = (grid.laid_point(origin), grid.laid(across), grid.laid(down));
    let block = (block & !3).clamp(4, BLOCK_MAX);
    let (w, h) = (width as usize, height as usize);
    let rows = Rows {
        tiles: &grid.tiles,
        cols: grid.cols,
        gw: (grid.cols * 256) as u32,
        gh: (grid.rows * 256) as u32,
        land: grid.land,
    };
    // Where (u, v) samples, in 1/65536 grid pixels; u32 from here on
    // (wrapping: a sample off the grid lands far away and reads as land).
    let at = |u: i64, v: i64| {
        (
            (origin.0 + (u - ax) * across.0 + (v - ay) * down.0) as u32,
            (origin.1 + (u - ax) * across.1 + (v - ay) * down.1) as u32,
        )
    };
    let u = (across.0 as u32, across.1 as u32);
    let (vx, vy) = (down.0 as u32, down.1 as u32);
    let luma = Steps::of(u, RUN as u32);
    // The chroma: a pair for each two by two block, two pixels on.
    let pairs = Steps::of((u.0.wrapping_mul(2), u.1.wrapping_mul(2)), RUN as u32 / 2);
    let (vx2, vy2) = (vx.wrapping_mul(2), vy.wrapping_mul(2));
    // Coarse: a pair for each four by four block, four pixels on, a word
    // (the pair twice) a sample.
    let wide = Steps::of((u.0.wrapping_mul(4), u.1.wrapping_mul(4)), RUN_WORDS as u32);
    for c0 in (0..w).step_by(block) {
        let n = block.min(w - c0);
        // The luma: each row from where the one above began.
        if let Some(part) = dst.get_mut(c0..) {
            let from = at(c0 as i64, 0);
            rows.luma_block(part, pitch, h, n, from, (vx, vy), &luma);
        }
        let Some(part) = dst.get_mut(chroma + c0..) else {
            continue;
        };
        let mut from = at(c0 as i64, 0);
        match colour {
            // The chroma, sampled at each two by two block's middle: half
            // a pixel right and down.
            Colour::Whole => {
                from.0 = from.0.wrapping_add(mid.0 as u32);
                from.1 = from.1.wrapping_add(mid.1 as u32);
                rows.chroma_block(part, pitch, h / 2, n & !1, from, (vx2, vy2), &pairs);
            }
            // At each four by four block's middle: two pixels right and
            // down.
            Colour::Coarse => {
                from.0 = from.0.wrapping_add(mid4.0 as u32);
                from.1 = from.1.wrapping_add(mid4.1 as u32);
                let down4 = (vx2.wrapping_mul(2), vy2.wrapping_mul(2));
                rows.coarse_block(part, pitch, h / 2, n & !1, from, down4, &wide);
            }
        }
    }
}

/// Samples looked up together, from one tile when they lie in one: eight
/// words of four. Fixed, so the loop over them is unrolled.
const RUN: usize = 32;
const RUN_WORDS: usize = RUN / 4;

/// A row's step from sample to sample, and what follows from it, worked
/// out once a frame: the step over a run less one (to its last sample),
/// over a whole run, and the step with its pixel in the top byte.
struct Steps {
    one: (u32, u32),
    to_last: (u32, u32),
    run: (u32, u32),
    fine: (u32, u32),
}

impl Steps {
    /// For samples `one` apart, `count` of them a run.
    fn of(one: (u32, u32), count: u32) -> Self {
        Self {
            one,
            to_last: stepped((0, 0), one, count - 1),
            run: stepped((0, 0), one, count),
            fine: (one.0 << 8, one.1 << 8),
        }
    }
}

/// What a row of a turned frame is sampled from: the grid's tiles, and
/// the land's colour where there is none. A block's rows are made by
/// functions of their own (`luma_block`, `chroma_block`), small enough
/// that most of what they work with stays in registers.
struct Rows<'a> {
    tiles: &'a [Option<&'a [u8]>],
    cols: usize,
    /// The grid's size in pixels.
    gw: u32,
    gh: u32,
    land: (u8, u8, u8),
}

/// `p` moved `n` steps of `s`, wrapping.
#[inline(always)]
fn stepped(p: (u32, u32), s: (u32, u32), n: u32) -> (u32, u32) {
    (
        p.0.wrapping_add(s.0.wrapping_mul(n)),
        p.1.wrapping_add(s.1.wrapping_mul(n)),
    )
}

/// `p` moved by `d`, wrapping.
#[inline(always)]
fn moved(p: (u32, u32), d: (u32, u32)) -> (u32, u32) {
    (p.0.wrapping_add(d.0), p.1.wrapping_add(d.1))
}

impl Rows<'_> {
    /// The tile a run of samples lies in, when the whole run does: its
    /// ends in one tile put every sample between them there too (the run
    /// is straight, the tile a rectangle). Some(None) for a missing tile.
    #[inline(always)]
    fn tile_of(&self, (x0, y0): (u32, u32), (x1, y1): (u32, u32)) -> Option<Option<&[u8]>> {
        let (a, b) = ((x0 >> 16, y0 >> 16), (x1 >> 16, y1 >> 16));
        if a.0 >= self.gw || a.1 >= self.gh || a.0 >> 8 != b.0 >> 8 || a.1 >> 8 != b.1 >> 8 {
            return None;
        }
        Some(self.tiles[(a.1 >> 8) as usize * self.cols + (a.0 >> 8) as usize])
    }

    /// The tile at grid pixel (gx, gy): one compare each way sends what
    /// is off the grid (negatives too, wrapped) to none.
    #[inline(always)]
    fn tile_at(&self, gx: u32, gy: u32) -> Option<&[u8]> {
        if gx >= self.gw || gy >= self.gh {
            return None;
        }
        self.tiles[(gy >> 8) as usize * self.cols + (gx >> 8) as usize]
    }

    /// `count` rows of a block of columns, `n` bytes each, into `dst`
    /// (the block's first byte, its rows `pitch` apart): each row by
    /// `line`, from where the one above began plus `down`. Rows that do
    /// not fit in `dst` are left out.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn block(
        &self,
        dst: &mut [u8],
        pitch: usize,
        count: usize,
        n: usize,
        mut from: (u32, u32),
        down: (u32, u32),
        s: &Steps,
        line: impl Fn(&Self, &mut [u32], (u32, u32), &Steps),
    ) {
        // Straight into the picture when its rows' bytes are words there.
        let words =
            dst.as_ptr().addr().is_multiple_of(4) && pitch.is_multiple_of(4) && n.is_multiple_of(4);
        let mut row = [0u32; BLOCK_MAX / 4];
        let mut o = 0;
        for _ in 0..count {
            let p = from;
            from = moved(from, down);
            let Some(out) = dst.get_mut(o..o + n) else {
                break;
            };
            o += pitch;
            if words {
                // SAFETY: `out` begins a multiple of four bytes from an
                // address that is one, and is that long: its bytes are
                // `n / 4` words, and every bit pattern is a value of both.
                let out = unsafe {
                    std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u32>(), n / 4)
                };
                line(self, out, p, s);
            } else {
                line(self, &mut row[..n.div_ceil(4)], p, s);
                out.copy_from_slice(&bytes_of(&row)[..n]);
            }
        }
    }

    /// A block of luma rows (`block` with `luma`), a function of its own.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn luma_block(
        &self,
        dst: &mut [u8],
        pitch: usize,
        count: usize,
        n: usize,
        from: (u32, u32),
        down: (u32, u32),
        s: &Steps,
    ) {
        self.block(dst, pitch, count, n, from, down, s, Self::luma);
    }

    /// A block of chroma rows.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn chroma_block(
        &self,
        dst: &mut [u8],
        pitch: usize,
        count: usize,
        n: usize,
        from: (u32, u32),
        down: (u32, u32),
        s: &Steps,
    ) {
        self.block(dst, pitch, count, n, from, down, s, Self::chroma);
    }

    /// A block of coarse chroma rows: `count` rows of `n` bytes, two and
    /// two alike, each pair of rows one row of samples (`coarse`) written
    /// twice. Through a row of its own: a row read back from the picture
    /// (write-combined memory) would cost more than making it.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn coarse_block(
        &self,
        dst: &mut [u8],
        pitch: usize,
        count: usize,
        n: usize,
        mut from: (u32, u32),
        down: (u32, u32),
        s: &Steps,
    ) {
        let mut row = [0u32; BLOCK_MAX / 4];
        let (mut o, mut left) = (0, count);
        while left > 0 {
            self.coarse(&mut row[..n.div_ceil(4)], from, s);
            from = moved(from, down);
            let bytes = &bytes_of(&row)[..n];
            for _ in 0..left.min(2) {
                let Some(out) = dst.get_mut(o..o + n) else {
                    return;
                };
                out.copy_from_slice(bytes);
                o += pitch;
            }
            left = left.saturating_sub(2);
        }
    }

    /// A row of coarse chroma into `line`, a sample a word (its pair
    /// twice), from `p`: as `chroma`.
    #[inline(always)]
    fn coarse(&self, line: &mut [u32], mut p: (u32, u32), s: &Steps) {
        let twice = |a: [u8; 2]| u32::from_ne_bytes([a[0], a[1], a[0], a[1]]);
        let (runs, rest) = line.as_chunks_mut::<RUN_WORDS>();
        let slowly = |words: &mut [u32], mut p: (u32, u32)| {
            for o in words {
                let (gx, gy) = (p.0 >> 16, p.1 >> 16);
                *o = twice(match self.tile_at(gx, gy) {
                    Some(t) => {
                        let at =
                            65536 + (((gy & 255) >> 1) << 8) as usize + ((gx & 255) & !1) as usize;
                        [t[at], t[at + 1]]
                    }
                    None => [self.land.1, self.land.2],
                });
                p = moved(p, s.one);
            }
        };
        for run in runs {
            let whole = match self.tile_of(p, moved(p, s.to_last)) {
                Some(Some(t)) => match tile_pairs(t) {
                    Some(pairs) => {
                        pair_run_twice(pairs, run, p.0 << 8, p.1 << 8, &s.fine);
                        true
                    }
                    None => false,
                },
                Some(None) => {
                    run.fill(self.land_pairs());
                    true
                }
                None => false,
            };
            if !whole {
                slowly(run, p);
            }
            p = moved(p, s.run);
        }
        slowly(rest, p);
    }

    /// A row's luma into `line`, four samples a word, from `p`: a run at
    /// a time from the tile it lies in.
    #[inline(always)]
    fn luma(&self, line: &mut [u32], mut p: (u32, u32), s: &Steps) {
        let (runs, rest) = line.as_chunks_mut::<RUN_WORDS>();
        for run in runs {
            match self.tile_of(p, moved(p, s.to_last)) {
                Some(Some(t)) => {
                    let t: &[u8; 65536] = t[..65536].try_into().expect("a tile's luma");
                    luma_run(t, run, p.0 << 8, p.1 << 8, &s.fine);
                }
                Some(None) => run.fill(u32::from_ne_bytes([self.land.0; 4])),
                None => self.luma_slowly(run, p, s),
            }
            p = moved(p, s.run);
        }
        if !rest.is_empty() {
            self.luma_slowly(rest, p, s);
        }
    }

    /// Luma across a tile's edge, or less than a run of it: a word at a
    /// time from its tile when it lies in one, else sample by sample.
    #[inline(never)]
    fn luma_slowly(&self, words: &mut [u32], mut p: (u32, u32), s: &Steps) {
        for o in words {
            match self.tile_of(p, stepped(p, s.one, 3)) {
                Some(Some(t)) => {
                    let t: &[u8; 65536] = t[..65536].try_into().expect("a tile's luma");
                    luma_words(t, std::slice::from_mut(o), p.0 << 8, p.1 << 8, &s.fine);
                    p = stepped(p, s.one, 4);
                }
                _ => {
                    let mut four = [0u8; 4];
                    for b in &mut four {
                        let (gx, gy) = (p.0 >> 16, p.1 >> 16);
                        *b = match self.tile_at(gx, gy) {
                            Some(t) => t[(((gy & 255) << 8) | (gx & 255)) as usize],
                            None => self.land.0,
                        };
                        p = moved(p, s.one);
                    }
                    *o = u32::from_ne_bytes(four);
                }
            }
        }
    }

    /// A row's chroma into `line`, two pairs a word, from `p`: as `luma`.
    #[inline(always)]
    fn chroma(&self, line: &mut [u32], mut p: (u32, u32), s: &Steps) {
        let (runs, rest) = line.as_chunks_mut::<RUN_WORDS>();
        for run in runs {
            let whole = match self.tile_of(p, moved(p, s.to_last)) {
                Some(Some(t)) => match tile_pairs(t) {
                    Some(pairs) => {
                        pair_run(pairs, run, p.0 << 8, p.1 << 8, &s.fine);
                        true
                    }
                    None => false,
                },
                Some(None) => {
                    run.fill(self.land_pairs());
                    true
                }
                None => false,
            };
            if !whole {
                self.chroma_slowly(run, p, s);
            }
            p = moved(p, s.run);
        }
        if !rest.is_empty() {
            self.chroma_slowly(rest, p, s);
        }
    }

    fn land_pairs(&self) -> u32 {
        u32::from_ne_bytes([self.land.1, self.land.2, self.land.1, self.land.2])
    }

    /// Chroma across a tile's edge, or less than a run of it: pair by
    /// pair.
    #[inline(never)]
    fn chroma_slowly(&self, words: &mut [u32], mut p: (u32, u32), s: &Steps) {
        for o in words {
            let mut four = [0u8; 4];
            for pair in four.as_chunks_mut::<2>().0 {
                let (gx, gy) = (p.0 >> 16, p.1 >> 16);
                *pair = match self.tile_at(gx, gy) {
                    Some(t) => {
                        let at =
                            65536 + (((gy & 255) >> 1) << 8) as usize + ((gx & 255) & !1) as usize;
                        [t[at], t[at + 1]]
                    }
                    None => [self.land.1, self.land.2],
                };
                p = moved(p, s.one);
            }
            *o = u32::from_ne_bytes(four);
        }
    }
}

/// The words' bytes, as they lie in memory.
fn bytes_of(words: &[u32]) -> &[u8] {
    // SAFETY: a u32's four bytes are four u8s, of any value, at the same
    // address; the slice covers exactly the words' memory.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), size_of_val(words)) }
}

/// A tile's chroma as its 128 rows of 128 pairs, each pair one 16-bit
/// read; None when the tile's bytes do not lie on an even address.
fn tile_pairs(tile: &[u8]) -> Option<&[u16; 16384]> {
    // SAFETY: bytes read as 16-bit words where they are aligned as such;
    // every bit pattern is a value of both.
    let (head, pairs, _) = unsafe { tile.get(65536..98304)?.align_to::<u16>() };
    if head.is_empty() {
        pairs.try_into().ok()
    } else {
        None
    }
}

/// Where the sample at (x, y) is in a tile's luma: coordinates within
/// the tile, 8 bits of pixel above 24 of fraction, so the pixel is the
/// top byte and wraps by itself. Masked to the tile, so there is no
/// bounds check to pay for.
#[inline(always)]
fn luma_at(x: u32, y: u32) -> usize {
    (((y >> 16) & 0xff00) | (x >> 24)) as usize
}

/// A run's luma from one tile `t`, four samples to a word, from (x, y)
/// stepping `s`. A function of its own, not inlined, and of a fixed
/// length: every register is its own and the loop is unrolled.
#[inline(never)]
fn luma_run(t: &[u8; 65536], out: &mut [u32; RUN_WORDS], x: u32, y: u32, s: &(u32, u32)) {
    luma_words(t, out, x, y, s);
}

/// The luma of `out`'s samples from one tile `t`, four to a word.
#[inline(always)]
fn luma_words(t: &[u8; 65536], out: &mut [u32], mut x: u32, mut y: u32, s: &(u32, u32)) {
    let (sx, sy) = *s;
    for o in out {
        let mut four = [0u8; 4];
        for b in &mut four {
            *b = t[luma_at(x, y)];
            x = x.wrapping_add(sx);
            y = y.wrapping_add(sy);
        }
        *o = u32::from_ne_bytes(four);
    }
}

/// A run's chroma pairs from one tile's `pairs`, two to a word, the
/// same way.
#[inline(never)]
fn pair_run(
    pairs: &[u16; 16384],
    out: &mut [u32; RUN_WORDS],
    mut x: u32,
    mut y: u32,
    s: &(u32, u32),
) {
    let (sx, sy) = *s;
    let at = |x: u32, y: u32| (((y >> 18) & 0x3f80) | (x >> 25)) as usize;
    for o in out {
        let a = pairs[at(x, y)].to_ne_bytes();
        x = x.wrapping_add(sx);
        y = y.wrapping_add(sy);
        let b = pairs[at(x, y)].to_ne_bytes();
        x = x.wrapping_add(sx);
        y = y.wrapping_add(sy);
        *o = u32::from_ne_bytes([a[0], a[1], b[0], b[1]]);
    }
}

/// A run's chroma from one tile's `pairs`, each sample's pair twice in
/// a word: the coarse colour's.
#[inline(never)]
fn pair_run_twice(
    pairs: &[u16; 16384],
    out: &mut [u32; RUN_WORDS],
    mut x: u32,
    mut y: u32,
    s: &(u32, u32),
) {
    let (sx, sy) = *s;
    let at = |x: u32, y: u32| (((y >> 18) & 0x3f80) | (x >> 25)) as usize;
    for o in out {
        let a = pairs[at(x, y)].to_ne_bytes();
        x = x.wrapping_add(sx);
        y = y.wrapping_add(sy);
        *o = u32::from_ne_bytes([a[0], a[1], a[0], a[1]]);
    }
}

/// An NV12 picture to draw on: its bytes, its rows `pitch` bytes apart,
/// its chroma from byte `chroma`, `size` pixels.
///
/// For a panel on its side the picture lies turned in the buffer
/// (`turn`): `size` is still what is drawn on as the user sees it, a part
/// from the top left of the `whole` picture, and `pixels`, `pitch` and
/// `chroma` are the buffer's, whose rows are the panel's. What is drawn
/// is given as the user sees it and put where it lies in the buffer
/// (`point`, `pixel`, `edges`, `way`), then drawn there in the buffer's
/// own rows.
pub struct Surface<'a> {
    pub pixels: &'a mut [u8],
    pub pitch: usize,
    pub chroma: usize,
    pub size: (u32, u32),
    /// How the picture lies in the buffer, and the whole picture's size
    /// as the user sees it (the buffer's, swapped where it is turned).
    pub turn: Rotate,
    pub whole: (u32, u32),
}

impl Surface<'_> {
    /// The size nothing is drawn outside of, in the buffer's frame: the
    /// part drawn on, or the whole buffer where the picture lies turned
    /// (the part is then not at the buffer's top left; what keeps to it
    /// is given its edges).
    pub fn bounds(&self) -> (u32, u32) {
        if self.turn.turned() {
            self.turn.size(self.whole.0, self.whole.1)
        } else {
            self.size
        }
    }

    /// A point of the picture (1/16 pixels) in the buffer.
    pub fn point(&self, p: (i64, i64)) -> (i64, i64) {
        self.turn.point(p, 16, self.whole.0, self.whole.1)
    }

    /// A pixel of the picture in the buffer.
    pub fn pixel(&self, p: (i64, i64)) -> (i64, i64) {
        self.turn.pixel(p, self.whole.0, self.whole.1)
    }

    /// A rectangle of the picture (left, top, right, bottom) in the
    /// buffer.
    pub fn edges(&self, r: (i64, i64, i64, i64)) -> (i64, i64, i64, i64) {
        self.turn.edges(r, self.whole.0, self.whole.1)
    }

    /// A way on the picture as it lies in the buffer.
    pub fn way(&self, v: (i64, i64)) -> (i64, i64) {
        self.turn.way(v)
    }
}

/// A label's picture, upright: `w` x `h` bytes, row by row, 0 where it is
/// clear, else an index into the lumas it is stamped with (`label_lumas`);
/// `anchor` is the point stamped at the label's place, in 1/16 pixels.
pub struct Stamp<'a> {
    pub w: usize,
    pub h: usize,
    pub px: &'a [u8],
    pub anchor: (i64, i64),
}

/// The lumas a label is stamped with: index 1 is the halo, 255 the text,
/// those between the text's edge over the halo.
pub fn label_lumas(text: [u8; 3], halo: [u8; 3]) -> [u8; 256] {
    let (t, h) = (i32::from(ycc(text).0), i32::from(ycc(halo).0));
    let mut lut = [0u8; 256];
    for (i, o) in lut.iter_mut().enumerate().skip(1) {
        let cover = (i as i32 - 1) * 255 / 254;
        *o = ((h * (255 - cover) + t * cover + 127) / 255) as u8;
    }
    lut
}

/// Stamp `s` on `out`, only inside `clip` (left, top, right, bottom, in
/// pixels), its anchor at `at` (1/16 pixels), its rows running along `way`
/// (65536 long; x right, y down), all three in the buffer's frame
/// (`Surface::edges`, `point` and `way` where the picture lies turned): its luma through `lumas`, and the
/// chroma pair `pair` for each two by two block whose middle it covers.
/// Nearest sample, in integers: each output pixel samples the stamp at
///   anchor + ((p - at) . way, (p - at) . way turned a quarter clockwise)
/// in 16.16 fixed point, a row's samples one add apart; only the columns
/// of a row that the stamp can cover are visited, found with a reciprocal
/// worked out once (the CPU has no divide). Written, never read.
pub fn stamp(
    out: &mut Surface<'_>,
    clip: (i64, i64, i64, i64),
    s: &Stamp<'_>,
    at: (i64, i64),
    way: (i64, i64),
    lumas: &[u8; 256],
    pair: [u8; 2],
) {
    let bounds = out.bounds();
    let (w, h) = (i64::from(bounds.0), i64::from(bounds.1));
    let (cl, ct) = (clip.0.max(0), clip.1.max(0));
    let (cr, cb) = (clip.2.min(w), clip.3.min(h));
    if cl >= cr || ct >= cb || s.w == 0 || s.h == 0 || s.px.len() < s.w * s.h {
        return;
    }
    let (c, sn) = way;
    if c == 0 && sn == 0 {
        return;
    }
    // The stamp's corners on the picture (1/16 px), for the rows it spans.
    let corner = |u: i64, v: i64| {
        let (u, v) = (u * 16 - s.anchor.0, v * 16 - s.anchor.1);
        (
            at.0 + ((u * c - v * sn) >> 16),
            at.1 + ((u * sn + v * c) >> 16),
        )
    };
    let (sw, sh) = (s.w as i64, s.h as i64);
    let corners = [corner(0, 0), corner(sw, 0), corner(0, sh), corner(sw, sh)];
    let xs = corners.iter().map(|p| p.0);
    let ys = corners.iter().map(|p| p.1);
    let x0 = ((xs.clone().min().unwrap_or(0) >> 4) - 1).max(cl);
    let x1 = ((xs.max().unwrap_or(0) >> 4) + 2).min(cr);
    let y0 = ((ys.clone().min().unwrap_or(0) >> 4) - 1).max(ct);
    let y1 = ((ys.max().unwrap_or(0) >> 4) + 2).min(cb);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (lim_u, lim_v) = (sw << 16, sh << 16);
    let (a0, a1) = (s.anchor.0 << 12, s.anchor.1 << 12);
    let rec = |k: i64| if k == 0 { 0 } else { (1i64 << 32) / k.abs() };
    let (rec_c, rec_s) = (rec(c), rec(sn));
    let (rec_c2, rec_s2) = (rec(2 * c), rec(2 * sn));
    let (ci, si) = (c as i32, sn as i32);
    let (wu, hu) = (lim_u as u32, lim_v as u32);
    let sample = |u: i32, v: i32| -> u8 {
        if (u as u32) < wu && (v as u32) < hu {
            s.px[(v >> 16) as usize * s.w + (u >> 16) as usize]
        } else {
            0
        }
    };
    let (pitch, chroma) = (out.pitch, out.chroma);
    for y in y0..y1 {
        // Where column 0 of this row samples, in 16.16.
        let dy = y * 16 + 8 - at.1;
        let dx = 8 - at.0;
        let ub = ((dx * c + dy * sn) >> 4) + a0;
        let vb = ((dy * c - dx * sn) >> 4) + a1;
        let (a, b) = columns(ub, c, rec_c, lim_u, (x0, x1));
        let (a, b) = columns(vb, -sn, rec_s, lim_v, (a, b));
        if a >= b {
            continue;
        }
        let o = y as usize * pitch;
        let Some(line) = out.pixels.get_mut(o + a as usize..o + b as usize) else {
            continue;
        };
        let mut u = (ub + a * c) as i32;
        let mut v = (vb - a * sn) as i32;
        for p in line {
            let i = sample(u, v);
            if i != 0 {
                *p = lumas[usize::from(i)];
            }
            u = u.wrapping_add(ci);
            v = v.wrapping_sub(si);
        }
    }
    // The chroma: a pair a block, sampled at the block's middle.
    let (bx0, bx1) = (x0 / 2, (x1 + 1) / 2);
    for by in (y0 / 2)..((y1 + 1) / 2) {
        let dy = by * 32 + 16 - at.1;
        let dx = 16 - at.0;
        let ub = ((dx * c + dy * sn) >> 4) + a0;
        let vb = ((dy * c - dx * sn) >> 4) + a1;
        let (a, b) = columns(ub, 2 * c, rec_c2, lim_u, (bx0, bx1));
        let (a, b) = columns(vb, -2 * sn, rec_s2, lim_v, (a, b));
        if a >= b {
            continue;
        }
        let o = chroma + by as usize * pitch;
        let Some(line) = out.pixels.get_mut(o + 2 * a as usize..o + 2 * b as usize) else {
            continue;
        };
        let mut u = (ub + a * 2 * c) as i32;
        let mut v = (vb - a * 2 * sn) as i32;
        for p in line.as_chunks_mut::<2>().0 {
            if sample(u, v) != 0 {
                *p = pair;
            }
            u = u.wrapping_add(2 * ci);
            v = v.wrapping_sub(2 * si);
        }
    }
}

/// The columns `x` of `range` where `0 <= a + x * k < limit` can hold: the
/// exact ones and one more each side, from `rec` (2^32 / |k|), by
/// multiplying. All of `range` when `k` is 0 and `a` is inside, else none.
fn columns(a: i64, k: i64, rec: i64, limit: i64, (x0, x1): (i64, i64)) -> (i64, i64) {
    if k == 0 {
        return if (0..limit).contains(&a) {
            (x0, x1)
        } else {
            (x0, x0)
        };
    }
    let p = (-a * rec) >> 32;
    let q = ((limit - a) * rec) >> 32;
    let (lo, hi) = if k > 0 { (p, q) } else { (-q, -p) };
    ((lo - 1).max(x0), (hi + 2).min(x1))
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn the_block_is_wide_along_the_tiles_rows_and_narrow_down_them() {
        let across = |degrees: f64| {
            let r = degrees.to_radians();
            ((r.cos() * 65536.0) as i64, (r.sin() * 65536.0) as i64)
        };
        // The same whichever way round the map is turned.
        for (degrees, block) in [
            (0.0, BLOCK_MAX),
            (5.0, BLOCK_MAX),
            (7.0, 512),
            (11.0, 512),
            (12.0, 256),
            (39.0, 256),
            (41.0, 192),
            (45.0, 192),
            (47.0, 192),
            (49.0, 96),
            (54.0, 96),
            (58.0, 64),
            (65.0, 32),
            (90.0, 32),
        ] {
            for turn in [degrees, 180.0 - degrees, 180.0 + degrees, 360.0 - degrees] {
                assert_eq!(block_for(across(turn)), block, "at {turn} degrees");
            }
        }
        // A step of any length: half a pixel, two pixels.
        assert_eq!(block_for((32768, 0)), BLOCK_MAX);
        assert_eq!(block_for((0, -131072)), 32);
    }

    #[test]
    fn the_integer_root_is_the_floor() {
        for v in [
            0i64,
            1,
            2,
            3,
            4,
            15,
            16,
            17,
            99,
            100,
            1 << 40,
            (1 << 40) + 1,
        ] {
            let r = isqrt(v);
            assert!(r * r <= v && (r + 1) * (r + 1) > v, "{v}: {r}");
        }
    }

    #[test]
    fn a_line_is_simplified_to_the_pixel_and_no_further() {
        // A straight road, points every 6 px, with one kink.
        let mut pts: Vec<(i64, i64)> = (0..20).map(|i| (i * 96, 0)).collect();
        pts[10].1 = 40; // 2.5 px aside
        let kept = simplified(&pts, 16);
        assert!(kept.contains(&(960, 40)) && kept.len() <= 5, "{kept:?}");
        assert_eq!(kept[0], (0, 0));
        assert_eq!(kept[kept.len() - 1], (19 * 96, 0));
        // Within a pixel: one segment.
        pts[10].1 = 12;
        assert_eq!(simplified(&pts, 16), [(0, 0), (19 * 96, 0)]);
        assert_eq!(simplified(&pts[..2], 16), pts[..2]);
    }

    #[test]
    fn a_capsule_s_span_on_a_row_is_its_ends_and_its_band() {
        let r = 64; // 4 px
        let halves = disc_halves(r);
        // Horizontal from (160, 160) to (800, 160): on its row, end to end
        // with the caps; 3 px above, narrower; 5 px above, nothing.
        let c = Capsule::new((160, 160), (800, 160), r, &halves);
        assert_eq!(c.span(160), Some((96, 864)));
        let (l, rt) = c.span(160 + 48).unwrap();
        assert!(l > 96 && l < 160 && rt > 800 && rt < 864, "{l} {rt}");
        assert_eq!(c.span(160 + 80), None);
        // Vertical: a constant width.
        let c = Capsule::new((400, 0), (400, 1600), r, &halves);
        assert_eq!(c.span(800), Some((336, 464)));
        // Diagonal: the span is wider than 2r by root two, about.
        let c = Capsule::new((0, 0), (1600, 1600), r, &halves);
        let (l, rt) = c.span(800).unwrap();
        assert!((rt - l - 181).abs() <= 4, "{l} {rt}");
    }
}
