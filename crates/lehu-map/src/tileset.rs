// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! A directory of tiles and its `map.toml`: the tiles packed in one file
//! (`tiles.pmtiles`, crate::pmtiles) when the directory has it, else a
//! file a tile, `<z>/<x>/<y>.jpg`.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::pmtiles::{self, Pack};
use crate::region::DATA_VERSION;
use crate::view::WORLD_Z;

/// A tile file larger than this is not a tile (the decoder's own bound).
const MAX_TILE_BYTES: u64 = lehu_image::MAX_INPUT as u64;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Meta {
    name: String,
    format: String,
    tile_size: u32,
    min_zoom: u8,
    max_zoom: u8,
    bounds: [i64; 4],
    center: [i64; 2],
    start_zoom: Option<u8>,
    attribution: String,
    land: Option<[u8; 3]>,
    /// The region folder's layout (crate::region); absent before there
    /// was one.
    data_version: Option<u32>,
}

/// The packed tiles, shared by the set's copies; equal when it is the
/// same file.
#[derive(Clone, Debug)]
struct Packed(Arc<Pack>);

impl PartialEq for Packed {
    fn eq(&self, other: &Self) -> bool {
        self.0.path() == other.0.path()
    }
}

impl Eq for Packed {}

/// The tiles under one directory, as its `map.toml` describes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileSet {
    dir: PathBuf,
    ext: &'static str,
    /// The tiles in one file, when the directory has it.
    pack: Option<Packed>,
    pub name: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// The area, world pixels at `WORLD_Z`: left, top, right, bottom.
    pub bounds: [i64; 4],
    /// Where to open, world pixels at `WORLD_Z`.
    pub center: (i64, i64),
    pub start_zoom: u8,
    pub attribution: String,
    /// The colour where there is no tile (R, G, B).
    pub land: [u8; 3],
}

/// Zooms the map goes past the set's last, its tiles enlarged: softer,
/// and the names on them larger.
pub const OVERZOOM: u8 = 2;

impl TileSet {
    /// The deepest zoom the map shows: the set's last and `OVERZOOM` more.
    pub fn top_zoom(&self) -> u8 {
        self.max_zoom.saturating_add(OVERZOOM).min(WORLD_Z)
    }

    /// The set's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The tiles are JPEG files (else PNG).
    pub fn is_jpeg(&self) -> bool {
        self.ext == "jpg"
    }

    /// The tiles are packed in one file (else a file a tile).
    pub fn is_packed(&self) -> bool {
        self.pack.is_some()
    }

    /// The night tiles, when there are: the set's own night pack
    /// (`tiles-night.pmtiles`, the same tiles in the night's colours), or
    /// a set of its own in `night/` under this set's directory; the error
    /// when they are there but will not open.
    pub fn night(&self) -> Option<Result<Self, String>> {
        let packed = self.dir.join(pmtiles::NIGHT_FILE);
        if self.pack.is_some() && packed.exists() {
            return Some(Pack::open(&packed).map(|pack| Self {
                pack: Some(Packed(Arc::new(pack))),
                land: crate::nv12::NIGHT_LAND,
                ..self.clone()
            }));
        }
        let dir = self.dir.join("night");
        dir.join("map.toml").exists().then(|| Self::open(&dir))
    }

    /// Read `<dir>/map.toml`, and open `<dir>/tiles.pmtiles` when it is
    /// there. The error says what is wrong, for the screen.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join("map.toml");
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(format!("No map in {}", dir.display()));
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let mut set = Self::parse(dir, &text).map_err(|e| format!("{}: {e}", path.display()))?;
        let packed = dir.join(pmtiles::FILE);
        if packed.exists() {
            if set.ext != "jpg" {
                return Err(format!("{}: packed tiles are JPEG", path.display()));
            }
            set.pack = Some(Packed(Arc::new(Pack::open(&packed)?)));
        }
        Ok(set)
    }

    pub(crate) fn parse(dir: &Path, text: &str) -> Result<Self, String> {
        let meta: Meta = toml::from_str(text).map_err(|e| e.message().to_string())?;
        if let Some(v) = meta.data_version.filter(|&v| v > DATA_VERSION) {
            return Err(format!(
                "data version {v}: Map needs a newer LEHU (this one reads {DATA_VERSION})"
            ));
        }
        let ext = match meta.format.as_str() {
            "jpg" | "jpeg" => "jpg",
            "png" => "png",
            other => return Err(format!("format {other:?}: jpg or png")),
        };
        if meta.tile_size != 256 {
            return Err(format!("tile-size {}: only 256", meta.tile_size));
        }
        if meta.min_zoom > meta.max_zoom || meta.max_zoom > WORLD_Z {
            return Err(format!(
                "zoom {}-{}: 0-{WORLD_Z}, first to last",
                meta.min_zoom, meta.max_zoom
            ));
        }
        let world = 256i64 << WORLD_Z;
        let [l, t, r, b] = meta.bounds;
        if !(0 <= l && l < r && r <= world && 0 <= t && t < b && b <= world) {
            return Err("bounds: left < right, top < bottom, inside the world".into());
        }
        let start = meta
            .start_zoom
            .unwrap_or(meta.min_zoom)
            .clamp(meta.min_zoom, meta.max_zoom);
        Ok(Self {
            dir: dir.to_path_buf(),
            ext,
            pack: None,
            name: meta.name,
            min_zoom: meta.min_zoom,
            max_zoom: meta.max_zoom,
            bounds: meta.bounds,
            center: (meta.center[0].clamp(l, r), meta.center[1].clamp(t, b)),
            start_zoom: start,
            attribution: meta.attribution,
            land: meta.land.unwrap_or(crate::tiles::LAND),
        })
    }

    /// Tile (`x`, `y`) of zoom `z` into `buf`; false when the set has none
    /// there. `path` is scratch, reused.
    pub(crate) fn read(
        &self,
        z: u8,
        x: i64,
        y: i64,
        path: &mut PathBuf,
        buf: &mut Vec<u8>,
    ) -> io::Result<bool> {
        if let Some(Packed(pack)) = &self.pack {
            let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
                return Ok(false);
            };
            return pack.read(z, x, y, buf, MAX_TILE_BYTES);
        }
        path.clear();
        path.push(&self.dir);
        path.push(z.to_string());
        path.push(x.to_string());
        path.push(format!("{y}.{}", self.ext));
        let file = match fs::File::open(&*path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        buf.clear();
        let read = file.take(MAX_TILE_BYTES + 1).read_to_end(buf)?;
        if read as u64 > MAX_TILE_BYTES {
            return Err(io::Error::other("tile too large"));
        }
        Ok(true)
    }
}
