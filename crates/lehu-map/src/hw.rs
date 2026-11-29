// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The video engine's JPEG decoder (csrc/jpeg.c), when the kernel has one:
//! a tile in about a millisecond, against a quarter of a second in
//! software on this CPU.
//!
//! The engine writes NV12, in 32 x 32 tiles on the F1C200s and in plain
//! rows on the F133, whichever its driver has. Where the kernel gives the
//! picture's buffer as cached memory (asked for a picture in rows) it is
//! read where it lies; else the memory is uncached, and the picture is
//! copied out whole first (one burst copy). It is then untiled, or taken row by row, into a linear
//! NV12 tile, its full-range JPEG levels mapped to the limited range the
//! display's colour conversion expects unless the display takes them as
//! they are; and turned, for a panel on its side, on the way.

use std::ffi::{CStr, c_char, c_int};
use std::io;
use std::ptr::NonNull;

use lehu_core::rotate::Rotate;

use crate::nv12::{self, FULL_TO_LIMITED_C, FULL_TO_LIMITED_Y};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn lehu_jpeg_open(
        width: u32,
        height: u32,
        max_input: u32,
        path: *mut c_char,
        path_len: usize,
        err: *mut c_int,
    ) -> *mut Raw;
    fn lehu_jpeg_close(j: *mut Raw);
    fn lehu_jpeg_luma_size(j: *const Raw) -> u32;
    fn lehu_jpeg_layout(j: *const Raw, linear: *mut c_int, pitch: *mut u32, cached: *mut c_int);
    fn lehu_jpeg_decode(
        j: *mut Raw,
        data: *const u8,
        len: usize,
        out: *mut *const u8,
        out_len: *mut usize,
    ) -> c_int;
}

/// Why a tile did not come out of the engine.
#[derive(Debug)]
pub enum HwError {
    /// The engine would not take this file (not baseline 4:2:0): decode
    /// it in software.
    Refused,
    Io(io::Error),
}

/// How the engine lays a picture out in its buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 32 x 32 tiles (ST12): the luma's, `luma` bytes, then the chroma's.
    Tiled { luma: usize },
    /// Plain rows `pitch` bytes apart, the chroma's from byte `chroma`.
    Linear { pitch: usize, chroma: usize },
}

/// A session with the engine for square tiles of one size.
pub struct HwJpeg {
    raw: NonNull<Raw>,
    side: usize,
    layout: Layout,
    /// The picture's bytes in the engine's buffer.
    picture: usize,
    /// The engine's buffer is cached memory, read where it lies.
    cached: bool,
    /// The picture, copied out of an uncached buffer; and a tile to untile
    /// into, or to gather rows in, before it is turned.
    staging: Vec<u8>,
    scratch: Vec<u8>,
    /// The levels left as the engine made them (full range: the display
    /// is told so), not mapped to the limited range while untiling.
    full_range: bool,
    /// The tiles come out turned (`nv12::turn_tile`).
    turn: Rotate,
}

// SAFETY: the session is a descriptor and two mappings, used by one owner
// at a time (`&mut self`); nothing in it is tied to the opening thread.
unsafe impl Send for HwJpeg {}

impl HwJpeg {
    /// The first device that decodes JPEG, set up for `side` x `side`
    /// tiles of up to `max_input` bytes, with its path. `NotFound` when the
    /// kernel has none.
    pub fn open(side: u32, max_input: u32) -> io::Result<(Self, String)> {
        // The chroma, half as tall, in whole 32-row blocks too.
        if side == 0 || !side.is_multiple_of(64) {
            return Err(io::Error::other("tiles must be a multiple of 64 pixels"));
        }
        let mut path = [0 as c_char; 64];
        let mut err: c_int = 0;
        // SAFETY: `path` and `err` outlive the call, which writes at most
        // `path.len()` bytes into `path`, NUL-terminated.
        let raw = unsafe {
            lehu_jpeg_open(
                side,
                side,
                max_input,
                path.as_mut_ptr(),
                path.len(),
                &mut err,
            )
        };
        let Some(raw) = NonNull::new(raw) else {
            return Err(if err == -libc::ENODEV {
                io::Error::from(io::ErrorKind::NotFound)
            } else {
                io::Error::from_raw_os_error(-err)
            });
        };
        // SAFETY: NUL-terminated by the shim (an empty string at worst).
        let path = unsafe { CStr::from_ptr(path.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: a session just opened.
        let luma = unsafe { lehu_jpeg_luma_size(raw.as_ptr()) } as usize;
        let (mut linear, mut pitch, mut cached) = (0 as c_int, 0u32, 0 as c_int);
        // SAFETY: the same session; the three outlive the call.
        unsafe { lehu_jpeg_layout(raw.as_ptr(), &mut linear, &mut pitch, &mut cached) };
        let side = side as usize;
        let pitch = pitch as usize;
        let layout = if linear != 0 {
            Layout::Linear {
                pitch,
                chroma: luma,
            }
        } else {
            Layout::Tiled { luma }
        };
        let fits = match layout {
            Layout::Tiled { luma } => luma == side * side,
            Layout::Linear { pitch, chroma } => pitch >= side && chroma >= pitch * side,
        };
        if !fits {
            // SAFETY: opened above, closed once.
            unsafe { lehu_jpeg_close(raw.as_ptr()) };
            return Err(io::Error::other("unexpected picture layout"));
        }
        let picture = match layout {
            Layout::Tiled { luma } => luma + luma / 2,
            Layout::Linear { pitch, chroma } => chroma + pitch * (side / 2),
        };
        let cached = cached != 0;
        let hw = Self {
            raw,
            side,
            layout,
            picture,
            cached,
            staging: if cached { Vec::new() } else { vec![0; picture] },
            scratch: Vec::new(),
            full_range: false,
            turn: Rotate::None,
        };
        log::info!("map: the video engine's pictures are {}", hw.pictures());
        Ok((hw, path))
    }

    /// How the engine's pictures come, in words: their layout, and
    /// whether their memory is read where it lies.
    pub fn pictures(&self) -> String {
        format!(
            "{}, in {} memory",
            match self.layout {
                Layout::Tiled { .. } => "in 32 x 32 tiles".to_string(),
                Layout::Linear { pitch, .. } => format!("in rows of {pitch} bytes"),
            },
            if self.cached {
                "cached"
            } else {
                "uncached (copied out first)"
            }
        )
    }

    /// The tiles come out turned, as a panel on its side scans them.
    pub fn set_turn(&mut self, turn: Rotate) {
        self.turn = turn;
    }

    /// Leave the tiles full range (the display converts them so), or map
    /// them to the limited range while untiling (the default).
    pub fn set_full_range(&mut self, full: bool) {
        self.full_range = full;
    }

    /// Decode `data` into `dst`: a linear NV12 tile, limited range (or
    /// full, as `set_full_range` said), `side * side * 3 / 2` bytes,
    /// turned as `set_turn` said.
    pub fn decode(&mut self, data: &[u8], dst: &mut [u8]) -> Result<(), HwError> {
        let mut out: *const u8 = std::ptr::null();
        let mut out_len = 0usize;
        // SAFETY: the session is ours (`&mut self`); `data` is read for the
        // call only; `out` and `out_len` outlive it.
        let r = unsafe {
            lehu_jpeg_decode(
                self.raw.as_ptr(),
                data.as_ptr(),
                data.len(),
                &mut out,
                &mut out_len,
            )
        };
        if r == -libc::EBADMSG {
            return Err(HwError::Refused);
        }
        if r < 0 {
            return Err(HwError::Io(io::Error::from_raw_os_error(-r)));
        }
        if out.is_null() || out_len < self.picture {
            return Err(HwError::Io(io::Error::other("short picture")));
        }
        // SAFETY: the shim's capture mapping, `out_len` bytes, not touched
        // by the engine until the next decode, which needs `&mut self`.
        let picture = unsafe { std::slice::from_raw_parts(out, self.picture) };
        let picture = if self.cached {
            picture
        } else {
            // One copy out of the uncached buffer, in bursts; every read
            // after it is from cached memory.
            self.staging.copy_from_slice(picture);
            &self.staging
        };
        if dst.len() < self.side * self.side * 3 / 2 {
            return Err(HwError::Io(io::Error::other("short tile")));
        }
        to_tile(
            picture,
            self.layout,
            self.side,
            self.full_range,
            self.turn,
            &mut self.scratch,
            dst,
        );
        Ok(())
    }
}

impl Drop for HwJpeg {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once, here.
        unsafe { lehu_jpeg_close(self.raw.as_ptr()) };
    }
}

/// The engine's picture `src`, laid out as `layout`, of `side` x `side`
/// pixels, as a linear NV12 tile in `dst`: its levels as they are
/// (`full_range`) or mapped to the limited range, and turned by `turn`.
/// `scratch` is a tile's worth of memory kept between calls.
///
/// Not turned, the picture is untiled, or its rows copied, straight into
/// `dst`, the levels mapped on the way: one pass. Turned, a picture in
/// rows as long as the tile's is turned from where it lies, one pass too;
/// one in tiles or in longer rows goes through `scratch` first.
pub fn to_tile(
    src: &[u8],
    layout: Layout,
    side: usize,
    full_range: bool,
    turn: Rotate,
    scratch: &mut Vec<u8>,
    dst: &mut [u8],
) {
    let bytes = side * side * 3 / 2;
    let (y_map, c_map) = if full_range {
        (&IDENTITY, &IDENTITY)
    } else {
        (&FULL_TO_LIMITED_Y, &FULL_TO_LIMITED_C)
    };
    let plain = |src: &[u8], dst: &mut [u8]| match layout {
        Layout::Tiled { luma } => untile_with(src, side, luma, dst, y_map, c_map),
        Layout::Linear { pitch, chroma } => {
            let maps = (!full_range).then_some((y_map, c_map));
            rows(src, pitch, chroma, side, dst, maps);
        }
    };
    if !turn.turned() {
        plain(src, dst);
        return;
    }
    // Turning is written for the map's tiles, 256 a side.
    let as_tile = matches!(layout, Layout::Linear { pitch, chroma } if pitch == side && chroma == side * side);
    if as_tile && side == 256 {
        nv12::turn_tile(&src[..bytes], dst, turn);
        if !full_range {
            let (y, c) = dst.split_at_mut(side * side);
            y.iter_mut().for_each(|v| *v = y_map[usize::from(*v)]);
            c[..side * side / 2]
                .iter_mut()
                .for_each(|v| *v = c_map[usize::from(*v)]);
        }
        return;
    }
    scratch.resize(bytes, 0);
    plain(src, scratch);
    if side == 256 {
        nv12::turn_tile(scratch, dst, turn);
    } else {
        // No tile of the map's: left as it lies.
        dst[..bytes].copy_from_slice(scratch);
    }
}

/// NV12 in plain rows `pitch` bytes apart, its chroma from byte `chroma`,
/// of a `side` x `side` picture, as a tile: the rows one after the other,
/// each level through `maps` (luma, chroma) when there are any.
fn rows(
    src: &[u8],
    pitch: usize,
    chroma: usize,
    side: usize,
    dst: &mut [u8],
    maps: Option<(&[u8; 256], &[u8; 256])>,
) {
    let (dst_y, dst_c) = dst.split_at_mut(side * side);
    let planes = [
        (&src[..chroma], dst_y, side, maps.map(|m| m.0)),
        (&src[chroma..], dst_c, side / 2, maps.map(|m| m.1)),
    ];
    for (from, to, count, map) in planes {
        for (y, line) in to.chunks_exact_mut(side).take(count).enumerate() {
            let row = &from[y * pitch..y * pitch + side];
            match map {
                None => line.copy_from_slice(row),
                Some(map) => {
                    for (o, &v) in line.iter_mut().zip(row) {
                        *o = map[usize::from(v)];
                    }
                }
            }
        }
    }
}

/// ST12 (NV12 in 32 x 32 tiles, the tiles row by row) of a `side` x
/// `side` picture whose luma is `luma` bytes, to linear NV12, limited
/// range.
#[cfg(test)]
pub fn untile(src: &[u8], side: usize, luma: usize, dst: &mut [u8]) {
    untile_with(src, side, luma, dst, &FULL_TO_LIMITED_Y, &FULL_TO_LIMITED_C);
}

/// Each level as it is.
const IDENTITY: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as u8;
        i += 1;
    }
    t
};

/// `untile`, the luma and chroma levels mapped through `y_map` and
/// `c_map`.
fn untile_with(
    src: &[u8],
    side: usize,
    luma: usize,
    dst: &mut [u8],
    y_map: &[u8; 256],
    c_map: &[u8; 256],
) {
    let (dst_y, dst_c) = dst.split_at_mut(side * side);
    plane(&src[..luma], side, side, dst_y, y_map);
    plane(&src[luma..], side, side / 2, dst_c, c_map);
}

/// One plane of `width` bytes x `rows`, its tiles 32 bytes x 32 rows.
fn plane(src: &[u8], width: usize, rows: usize, dst: &mut [u8], map: &[u8; 256]) {
    let across = width / 32;
    for y in 0..rows {
        let (ty, ry) = (y / 32, y % 32);
        let line = &mut dst[y * width..(y + 1) * width];
        for (tx, out) in line.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            let at = (ty * across + tx) * 1024 + ry * 32;
            for (o, &v) in out.iter_mut().zip(&src[at..at + 32]) {
                *o = map[usize::from(v)];
            }
        }
    }
}
