// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The map on the video plane, from a thread of its own.
//!
//! The loop hands over the view it wants; the thread shows the newest one
//! and skips those it fell behind on. A view whose window still lies on
//! a canvas (the one shown, or one shown before) costs one commit;
//! otherwise a canvas is composed around it and flipped to. There are
//! three, and the one written is never the one on scanout, nor the one the
//! sun4i CRTC may still be reading after an early flip event.

use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// The route to draw: world pixels at `WORLD_Z`.
pub type Route = Arc<[(i64, i64)]>;

/// The route as drawn: simplified to the pixel of a zoom, with each
/// point kept known by its index in the whole route, so that the drive's
/// step (an index into the whole) splits the drawn line in its place.
#[derive(Clone, Copy)]
pub(crate) struct DrawnRoute<'a> {
    points: &'a [(i64, i64)],
    kept: &'a [usize],
}

impl DrawnRoute<'_> {
    /// `step` of the whole route as an index into the points drawn: the
    /// first kept point not behind it.
    pub(crate) fn step(&self, step: usize) -> usize {
        self.kept.partition_point(|&i| i < step)
    }

    /// The points drawn and, for each, its index in the whole route.
    pub(crate) fn of<'a>(points: &'a [(i64, i64)], kept: &'a [usize]) -> DrawnRoute<'a> {
        DrawnRoute { points, kept }
    }

    #[cfg(test)]
    pub(crate) fn for_test<'a>(points: &'a [(i64, i64)], kept: &'a [usize]) -> DrawnRoute<'a> {
        DrawnRoute { points, kept }
    }
}
/// The speed cameras to draw: world pixels at `WORLD_Z`, in the order of
/// their x.
pub type CameraMarks = Arc<[(i64, i64)]>;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lehu_core::rotate::Rotate;
use lehu_drm::{Canvas, Display, Show};

use crate::drive::{Camera, Drive, Hold, NEAR_TURN_M, SpeedZoom, Steer};
use crate::hw::HwJpeg;
use crate::labels::Names;
use crate::nv12::{self, Surface};
use crate::sprite::{MarkerPlane, Sprites};
use crate::tiles::{Limits, SMALL_AHEAD, Tiles};
use crate::tileset::TileSet;
use crate::track::ground_px;
use crate::view::{Layout, TILE, View, WORLD_Z};

const CANVASES: usize = 3;

/// The speed cameras are drawn from this zoom in: further out they would
/// crowd a city.
pub const CAMERA_ZOOM: u8 = 13;

/// The largest tile file the video engine is handed (its input buffer);
/// a larger one decodes in software. Tiles are 5 to 30 KB.
const HW_INPUT: u32 = 256 * 1024;

/// A flip is still pending: look again this much later.
const BUSY_WAIT: Duration = Duration::from_millis(4);

/// How the map is made while it turns (`map.turning`): a turned frame
/// takes the CPU a refresh and more, so the frames of a bend come as fast
/// as they are made, and can be made rougher to come faster. Once the
/// turning stops, a whole frame takes their place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Turning {
    /// Whole frames, at the pace the CPU turns them.
    #[default]
    Sharp,
    /// The brightness whole, the colour a sample for four by four pixels:
    /// a fifth quicker.
    SoftColour,
    /// Half the resolution (a quarter in a corner), scaled up by the
    /// display, without the names: four times as quick, and it shows.
    Half,
}

/// Where we are, as the map shows it: world pixels at `WORLD_Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// A position that does not move: a dot.
    Dot(i64, i64),
    /// On the move: an arrow along the heading (x right, y down).
    Arrow(i64, i64, (i32, i32)),
}

/// How far along the route the drive is: the track point it heads for,
/// and where it is. The route behind it is drawn grey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    step: usize,
    at: (i64, i64),
}

impl Progress {
    pub(crate) fn new(step: usize, at: (i64, i64)) -> Self {
        Self { step, at }
    }
}

struct Inner {
    want: View,
    /// A drive the map moves along by itself, and the zoom it follows it
    /// at; None: it does not follow, the view is the loop's.
    drive: Option<Drive>,
    follow: Option<u8>,
    progress: Option<Progress>,
    /// The night tiles.
    night: bool,
    /// Where the marker goes: its own plane, or the cursor at a size.
    marker_plane: MarkerPlane,
    /// How the frames of a turn are made.
    turning_mode: Turning,
    /// Where we are.
    position: Option<Marker>,
    /// The route, drawn under the marker.
    route: Option<Route>,
    /// The speed cameras, drawn over the names.
    cameras: Option<CameraMarks>,
    /// Heading-up: the way that is up on the panel (x right, y down),
    /// the view's point at the anchor; None for north-up.
    heading: Option<(i32, i32)>,
    /// The way up when a frame turned now will be shown, while the map
    /// turns by itself: the frame is drawn for it.
    heading_soon: Option<(i32, i32)>,
    /// How fast the way up is turning, degrees a second: turning, frames
    /// are made at half resolution, as many as can be.
    turning: f64,
    /// What a frame takes from being asked for to being on the panel,
    /// milliseconds, as measured lately: the way up is predicted that far.
    turn_ms: u64,
    /// When the next refresh is, as the drive thread last worked it out:
    /// a frame done before it is shown at it, so the one shown is not
    /// moved on meanwhile (that flip would hold the new one up).
    next_refresh: Option<Instant>,
    /// Following: 0, the map moves with the arrow; else held still until
    /// the arrow is this many pixels from its place (`Hold`).
    lead: u32,
    stop: bool,
    /// A picture is on the plane.
    shown: bool,
    /// The spin test ended a pass: the frames' cost so far is said under
    /// this name, and counted anew.
    lap: Option<String>,
}

struct Shared {
    inner: Mutex<Inner>,
    /// The map thread's, and the drive thread's.
    wake: Condvar,
    drive_wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The map shown on the video plane while it lives.
pub struct Viewer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Vec<Canvas>>>,
    driver: Option<JoinHandle<()>>,
    display: Arc<Display>,
}

impl Viewer {
    /// The canvases are made here, so a lack of video memory is said at
    /// once, and the video engine's JPEG decoder opened when there is one.
    /// The phone decoder's frames are held off the plane until `stop`.
    /// `night`: the night tiles, shown while `set_night` says so.
    /// `marker_plane`: where the marker goes, until `set_marker_plane`.
    /// `small_memory`: the north-up canvases or the heading-up frames are
    /// held, not both, and fewer tiles kept (`map.small-memory`).
    pub fn start(
        display: Arc<Display>,
        set: TileSet,
        night: Option<TileSet>,
        view: View,
        marker_plane: MarkerPlane,
        small_memory: bool,
    ) -> Result<Self, String> {
        // The panel, or the part of a wide one the map has beside the
        // screens' side panel: everything here is worked out for that.
        let panel = display.canvas_area();
        // Enough whole tiles that the panel fits at any offset, and a tile
        // to spare each way: 1280 x 768 for 800 x 480.
        let cols = panel.0.div_ceil(TILE as u32) + 1;
        let rows = panel.1.div_ceil(TILE as u32) + 1;
        let (w, h) = (cols * TILE as u32, rows * TILE as u32);
        let mut canvases = Vec::with_capacity(CANVASES);
        for _ in 0..CANVASES {
            match display.canvas(w, h, true) {
                Ok(c) => canvases.push(c),
                Err(e) => {
                    for c in canvases {
                        display.free_canvas(c);
                    }
                    return Err(format!("No video memory for the map: {e}"));
                }
            }
        }
        let hw = if set.is_jpeg() {
            match HwJpeg::open(TILE as u32, HW_INPUT) {
                Ok((hw, path)) => {
                    log::info!("map: tiles decode on the video engine ({path})");
                    Some(hw)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    log::info!("map: no hardware JPEG decoder; tiles decode in software");
                    None
                }
                Err(e) => {
                    log::warn!(
                        "map: the hardware JPEG decoder would not start ({e}); tiles decode in software"
                    );
                    None
                }
            }
        } else {
            None
        };
        log::info!(
            "map: {} zoom {}-{}, NV12 canvases {w}x{h}",
            set.name,
            set.min_zoom,
            set.max_zoom,
        );
        // Names as data, drawn here; else they are in the tiles.
        let names = Names::open(set.dir());
        if names.is_some() {
            log::info!("map: the names are drawn over the tiles");
        }
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                want: view,
                drive: None,
                follow: None,
                progress: None,
                night: false,
                marker_plane,
                turning_mode: Turning::Sharp,
                position: None,
                route: None,
                cameras: None,
                heading: None,
                heading_soon: None,
                turning: 0.0,
                turn_ms: SOON_MS,
                next_refresh: None,
                lead: 0,
                stop: false,
                shown: false,
                lap: None,
            }),
            wake: Condvar::new(),
            drive_wake: Condvar::new(),
        });
        // Heading-up frames: the panel and some road ahead and to the
        // sides, which the window moves over until the map turns again.
        // Without the memory for them the map stays north up. Where
        // memory is short they are made when the map is first turned,
        // and the canvases let go for them.
        let up_size = (panel.0 + 2 * UP_SIDE, panel.1 + UP_ROOM);
        let mut ups = Vec::with_capacity(CANVASES);
        for _ in 0..if small_memory { 0 } else { CANVASES } {
            match display.canvas(up_size.0, up_size.1, true) {
                Ok(c) => ups.push(c),
                Err(e) => {
                    log::warn!("map: no video memory to turn the map ({e}); north up only");
                    for c in ups.drain(..) {
                        display.free_canvas(c);
                    }
                    break;
                }
            }
        }
        // The marker on a plane of its own, when there is one: the map
        // then moves under it without a redraw.
        let sprites = Sprites::new(&display, marker_plane);
        if let Some(s) = &sprites {
            log::info!("map: the marker is on {}", s.plane());
        }
        display.hold_video(true);
        let thread = {
            let shared = Arc::clone(&shared);
            let display = Arc::clone(&display);
            // The tiles as the engine decodes them, full range, when the
            // plane can be told so: no mapping while untiling. The test
            // picture, when asked for (`LEHU_RANGE_TEST`: full, limited,
            // or scale, which holds the map at twice its size).
            let test = std::env::var("LEHU_RANGE_TEST").unwrap_or_default();
            // LEHU_FULL_RANGE=0 keeps the mapping and tells the plane
            // limited, as before, should the plane's conversion look wrong.
            let allowed = std::env::var("LEHU_FULL_RANGE")
                .ok()
                .is_none_or(|v| v != "0");
            let full = match test.as_str() {
                "full" => true,
                "limited" => false,
                _ => allowed && display.has_color_range(),
            };
            if full && !display.has_color_range() {
                log::warn!(
                    "map: the plane has no COLOR_RANGE; the full-range test picture will look wrong"
                );
            }
            display.set_canvas_full_range(full);
            if full {
                log::info!("map: the tiles stay full range; the plane converts them");
            }
            let mut hw = hw;
            if let Some(h) = hw.as_mut() {
                h.set_full_range(full);
            }
            let mut tiles = Tiles::new(set, night, hw);
            // A panel on its side: the tiles kept turned, as the canvases
            // lie in their buffers.
            tiles.set_turn(display.rotation());
            let memory = Memory {
                small: small_memory,
                north: (w, h),
                up: up_size,
            };
            if small_memory {
                tiles.set_limits(memory.limits(Set::North));
                memory.say(Set::North);
            } else {
                memory.say_both(!ups.is_empty());
            }
            match test.as_str() {
                "full" => tiles.set_test_tile(Some(true)),
                "limited" => tiles.set_test_tile(Some(false)),
                _ => {}
            }
            let frames = Frames {
                canvases,
                ups,
                sprites,
                marker_plane,
                memory,
            };
            thread::Builder::new()
                .name("map".into())
                .spawn(move || run(&shared, &display, tiles, names, frames, panel, (cols, rows)))
                .map_err(|e| format!("map thread: {e}"))?
        };
        let driver = {
            let shared = Arc::clone(&shared);
            let display = Arc::clone(&display);
            thread::Builder::new()
                .name("map-drive".into())
                .spawn(move || drive(&shared, &display))
                .map_err(|e| format!("map drive thread: {e}"))?
        };
        Ok(Self {
            shared,
            thread: Some(thread),
            driver: Some(driver),
            display,
        })
    }

    /// Show `view` next; a view not yet shown is replaced.
    pub fn set_view(&self, view: View) {
        let mut inner = self.shared.lock();
        if inner.want != view {
            inner.want = view;
            self.shared.wake.notify_one();
        }
    }

    /// The view, where we are and the way up, all at once: one frame for
    /// the three, where setting them one by one could wake the thread for
    /// each.
    pub fn set(&self, view: View, position: Option<Marker>, heading: Option<(i32, i32)>) {
        let mut inner = self.shared.lock();
        if (inner.want, inner.position, inner.heading) != (view, position, heading) {
            (inner.want, inner.position, inner.heading) = (view, position, heading);
            self.shared.wake.notify_one();
        }
    }

    /// Turn the map so that `heading` points up, the view's point low on
    /// the panel (more ahead than behind); None: north up, the view's point
    /// in the middle.
    pub fn set_heading(&self, heading: Option<(i32, i32)>) {
        let mut inner = self.shared.lock();
        if inner.heading != heading {
            inner.heading = heading;
            self.shared.wake.notify_one();
        }
    }

    /// Draw this route (or none) under the marker.
    /// Following a drive: 0, the map moves with the arrow; else it holds
    /// still while the arrow moves this many pixels, then glides after it.
    pub fn set_pointer_lead(&self, lead: u32) {
        let mut inner = self.shared.lock();
        if inner.lead != lead {
            inner.lead = lead;
            self.shared.drive_wake.notify_one();
        }
    }

    /// The speed cameras to draw (from [`CAMERA_ZOOM`] in), or none.
    pub fn set_cameras(&self, cameras: Option<CameraMarks>) {
        let mut inner = self.shared.lock();
        let same = match (&inner.cameras, &cameras) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            inner.cameras = cameras;
            self.shared.wake.notify_one();
        }
    }

    pub fn set_route(&self, route: Option<Route>) {
        let mut inner = self.shared.lock();
        let same = match (&inner.route, &route) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            inner.route = route;
            self.shared.wake.notify_one();
        }
    }

    /// Show where we are, or nothing.
    pub fn set_position(&self, position: Option<Marker>) {
        let mut inner = self.shared.lock();
        if inner.position != position {
            inner.position = position;
            self.shared.wake.notify_one();
        }
    }

    /// Move along `drive` by itself, or stop doing so: the marker, and the
    /// view too while it follows.
    pub fn set_drive(&self, drive: Option<Drive>) {
        let mut inner = self.shared.lock();
        if drive.is_none() {
            inner.progress = None;
        }
        inner.drive = drive;
        self.shared.drive_wake.notify_one();
        self.shared.wake.notify_one();
    }

    /// Follow the drive at `zoom` (a level closer near a turn), heading
    /// up; None: stay where `set_view` puts it, north up.
    pub fn follow(&self, zoom: Option<u8>) {
        let mut inner = self.shared.lock();
        inner.follow = zoom;
        if zoom.is_none() {
            inner.heading = None;
        }
        self.shared.wake.notify_one();
    }

    /// The view shown, or about to be: while it follows a drive, the
    /// drive's.
    pub fn view(&self) -> View {
        self.shared.lock().want
    }

    /// The night tiles, or the day's.
    pub fn set_night(&self, night: bool) {
        let mut inner = self.shared.lock();
        if inner.night != night {
            inner.night = night;
            self.shared.wake.notify_one();
        }
    }

    /// Where the marker goes: its own plane, or the cursor at a size. A
    /// change takes the marker off its plane and makes it anew.
    pub fn set_marker_plane(&self, plane: MarkerPlane) {
        let mut inner = self.shared.lock();
        if inner.marker_plane != plane {
            inner.marker_plane = plane;
            self.shared.wake.notify_one();
        }
    }

    /// How the frames of a turn are made, from the next one on.
    pub fn set_turning(&self, mode: Turning) {
        self.shared.lock().turning_mode = mode;
    }

    /// The first picture is on the plane.
    pub fn picture_ready(&self) -> bool {
        self.shared.lock().shown
    }

    /// End the thread and free the canvases. The screens should cover the
    /// panel first: the plane then loses its picture.
    pub fn stop(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        {
            let mut inner = self.shared.lock();
            inner.stop = true;
            self.shared.wake.notify_one();
            self.shared.drive_wake.notify_one();
        }
        if let Some(t) = self.driver.take()
            && t.join().is_err()
        {
            log::error!("map: the drive thread panicked");
        }
        if let Some(t) = self.thread.take() {
            let joined = t.join();
            // The thread commits no more: the marker off its plane before
            // its canvas goes.
            self.display.hide_sprite();
            match joined {
                Ok(canvases) => {
                    for c in canvases {
                        self.display.free_canvas(c);
                    }
                }
                Err(_) => log::error!("map: the thread panicked"),
            }
            self.display.hold_video(false);
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.finish();
    }
}

/// What a canvas holds: its tiles, the marker drawn on them, and where
/// the route's grey part ends.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Held {
    layout: Layout,
    marker: Option<Marker>,
    progress: Option<Progress>,
}

/// The route's grey part may end this many pixels behind the marker (the
/// arrow covers it) before the picture is drawn anew.
const ROUTE_LAG: i64 = 32;

/// A picture's grey part, drawn to `drawn`, still meets the marker at
/// `now`: within `ROUTE_LAG` pixels at `zoom`. Always, without a route.
fn fresh(drawn: Option<Progress>, now: Option<Progress>, route: bool, zoom: u8) -> bool {
    fresh_within(drawn, now, route, zoom, ROUTE_LAG)
}

/// While a frame is drawn anew, the one shown may lag this many pixels:
/// a little of the route behind the arrow still blue, for a moment.
const ROUTE_LAG_LOOSE: i64 = 4 * ROUTE_LAG;

/// As `fresh`, within `lag` pixels.
fn fresh_within(
    drawn: Option<Progress>,
    now: Option<Progress>,
    route: bool,
    zoom: u8,
    lag: i64,
) -> bool {
    if !route {
        return true;
    }
    match (drawn, now) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let s = WORLD_Z - zoom.min(WORLD_Z);
            ((a.at.0 - b.at.0).abs() >> s) + ((a.at.1 - b.at.1).abs() >> s) <= lag
        }
        _ => false,
    }
}

/// The drive thread: while there is a drive, every second refresh of the
/// panel, where it is now, as the marker, the route's progress, and the
/// view and the way up while it follows; the map thread then shows that
/// before the next refresh, so the map moves in even steps. Above the map
/// thread's drawing (a little real-time priority, when it may have it), so
/// a turn being drawn does not make it late.
fn drive(shared: &Shared, display: &Display) {
    let param = libc::sched_param { sched_priority: 2 };
    // SAFETY: plain call on this thread's own handle; a refusal (no
    // RLIMIT_RTPRIO) leaves it as it was.
    unsafe {
        libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param);
    }
    let mut steer = Steer::default();
    let mut camera = Camera::default();
    let mut speed_zoom = SpeedZoom::default();
    let mut hold = Hold::default();
    // When the last picture worked out was to be shown.
    let mut last: Option<Instant> = None;
    let mut next: Option<u32> = None;
    // The last refresh seen (its number, its time), and the time between
    // two: a picture is worked out for the refresh it will be shown at.
    let mut seen: Option<(u32, Duration)> = None;
    let mut period = Duration::from_micros(16_667);
    // Refreshes to the next look: one while the map moves (as fast as the
    // panel shows), a few while it stands still.
    let mut every = 1;
    // LEHU_MAP_SPIN: without a drive, the map turns by itself.
    let mut spin = Spin::from_env();
    loop {
        let drive = {
            let mut inner = shared.lock();
            loop {
                if inner.stop {
                    return;
                }
                if let Some(d) = &inner.drive {
                    break Some(d.clone());
                }
                if spin.is_some() {
                    break None;
                }
                (last, next, seen) = (None, None, None);
                speed_zoom = SpeedZoom::default();
                hold = Hold::default();
                camera = Camera::default();
                inner = shared
                    .drive_wake
                    .wait(inner)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        // When the picture worked out now will be on the panel: the next
        // refresh, by the refreshes' own times, so that each moves the map
        // the same way however late this thread woke.
        let now = match display.wait_vblank_time(next) {
            Ok((n, at)) => {
                next = Some(n.wrapping_add(every));
                if let Some((pn, pat)) = seen
                    && n.wrapping_sub(pn) > 0
                    && n.wrapping_sub(pn) < 8
                    && at > pat
                {
                    let p = (at - pat) / n.wrapping_sub(pn);
                    // A panel between 30 and 120 Hz.
                    if (Duration::from_millis(8)..Duration::from_millis(34)).contains(&p) {
                        period = p;
                    }
                }
                seen = Some((n, at));
                let woke = Instant::now();
                let mono = monotonic();
                let ahead = (at + period).checked_sub(mono).unwrap_or_default();
                if n % 3600 == 0 {
                    log::debug!(
                        "map: refresh {n} stamped {} ms before now, period {} ms, next in {} ms",
                        mono.saturating_sub(at).as_millis(),
                        period.as_micros() as f64 / 1000.0,
                        ahead.as_millis()
                    );
                }
                woke + ahead
            }
            Err(_) => {
                // No refresh count: a sixtieth of a second, roughly.
                thread::sleep(Duration::from_millis(16 * u64::from(every)));
                next = None;
                Instant::now()
            }
        };
        let Some(drive) = drive else {
            // The spin test: the way up alone, the view where it is.
            every = 1;
            if let Some(s) = spin.as_mut() {
                let mut inner = shared.lock();
                let by = inner.turn_ms.clamp(16, 200) + period.as_millis() as u64;
                let (up, soon, dps, lap) = s.step(now, Duration::from_millis(by));
                inner.turning = dps;
                inner.next_refresh = Some(now);
                inner.heading_soon = Some(soon);
                if lap.is_some() {
                    inner.lap = lap;
                }
                if inner.heading != Some(up) || inner.lap.is_some() {
                    inner.heading = Some(up);
                    shared.wake.notify_one();
                }
            }
            continue;
        };
        let ms = now.saturating_duration_since(drive.start).as_millis() as u64;
        let fix = drive.track.at(ms);
        let since = last.map_or(0, |l| now.saturating_duration_since(l).as_millis() as u64);
        last = Some(now);
        // The arrow: the drive's own way, lightly smoothed.
        let heading = steer.step(fix.heading, since);
        // The map: the drive's position and way, smoothed (`Camera`).
        let (view_at, view_up) = camera.step((fix.x, fix.y), fix.heading, since);
        let marker = Some(Marker::Arrow(fix.x, fix.y, heading.unwrap_or(fix.heading)));
        let progress = Some(Progress {
            step: fix.step,
            at: (fix.x, fix.y),
        });
        let near = drive
            .track
            .ahead(ms)
            .is_some_and(|a| a.metres < NEAR_TURN_M);
        let mut inner = shared.lock();
        // Where the way up will be once a frame asked for now is shown:
        // what a frame has been taking, and the refresh it waits for.
        let soon = {
            let mut ahead = camera;
            let by = inner.turn_ms.clamp(16, 200) + period.as_millis() as u64;
            ahead.step((fix.x, fix.y), fix.heading, by).1
        };
        inner.turning = camera.turn_dps();
        inner.next_refresh = Some(now);
        // Following, as it is now: the loop may just have stopped it.
        let (want, up, up_soon) = match inner.follow {
            Some(base) => {
                // The zoom chosen, a level closer in town and further out
                // fast; near a turn a level closer than chosen, as town is
                // already (so the zoom stays through a town's turns).
                let top = drive.top_zoom.max(base);
                let by_speed = base
                    .saturating_add_signed(speed_zoom.step(fix.kmh, ms))
                    .clamp(1, top);
                let zoom = if near {
                    by_speed.max(base.saturating_add(1)).min(top)
                } else {
                    by_speed
                };
                let mut v = View {
                    zoom,
                    x: view_at.0,
                    y: view_at.1,
                };
                v.clamp(&drive.bounds);
                // Held still while the arrow moves on it, when asked.
                let lead = inner.lead;
                let (v, up) = hold.step(v, view_up, lead, ms);
                (v, up, if lead > 0 { up } else { soon })
            }
            None => (inner.want, None, None),
        };
        inner.heading_soon = up_soon;
        if (inner.want, inner.position, inner.heading, inner.progress)
            != (want, marker, up, progress)
        {
            (inner.want, inner.position, inner.heading, inner.progress) =
                (want, marker, up, progress);
            shared.wake.notify_one();
            every = 1;
        } else {
            every = STILL_EVERY;
        }
    }
}

/// The spin test (`LEHU_MAP_SPIN`, degrees a second, several with commas
/// between): with no drive, the map turns about the view's point by
/// itself, a whole turn clockwise on the panel and a whole turn back at
/// each rate, over and over, and the frames' cost is said after each
/// turn. To measure the turning with nothing else moving.
struct Spin {
    rates: Vec<f64>,
    /// The pass under way: its number (two a rate) and when it began.
    pass: usize,
    began: Option<Instant>,
}

impl Spin {
    fn from_env() -> Option<Self> {
        let v = std::env::var("LEHU_MAP_SPIN").ok()?;
        let rates: Vec<f64> = v
            .split(',')
            .filter_map(|r| r.trim().parse().ok())
            .filter(|r: &f64| (0.5..=360.0).contains(r))
            .collect();
        if rates.is_empty() {
            log::warn!("map: LEHU_MAP_SPIN={v}: no rate between 0.5 and 360 degrees a second");
            return None;
        }
        log::info!("map: spin test at {rates:?} degrees a second, while there is no drive");
        Some(Self {
            rates,
            pass: 0,
            began: None,
        })
    }

    /// The pass's rate, and its sense: the map clockwise on the panel
    /// (the way up turning left) on the even passes.
    fn rate(&self) -> (f64, bool) {
        (
            self.rates[(self.pass / 2) % self.rates.len()],
            self.pass.is_multiple_of(2),
        )
    }

    /// The way up at `t` seconds into a pass: from north round and back.
    fn up(&self, t: f64) -> (i32, i32) {
        let (rate, clockwise) = self.rate();
        let turned = (rate * t).min(360.0);
        // Clockwise on the panel: the way up goes left, from 360 down.
        let bearing = if clockwise { 360.0 - turned } else { turned };
        let r = bearing.to_radians();
        ((r.sin() * 65536.0) as i32, (-r.cos() * 65536.0) as i32)
    }

    /// At `now`: the way up, the way up `ahead` later, how fast it turns
    /// (degrees a second, signed), and the name of a pass just ended.
    fn step(
        &mut self,
        now: Instant,
        ahead: Duration,
    ) -> ((i32, i32), (i32, i32), f64, Option<String>) {
        let began = *self.began.get_or_insert(now);
        let mut t = now.saturating_duration_since(began).as_secs_f64();
        let (rate, clockwise) = self.rate();
        let mut lap = None;
        if t * rate >= 360.0 {
            lap = Some(format!(
                "spin {} at {rate} deg/s",
                if clockwise {
                    "clockwise"
                } else {
                    "counter-clockwise"
                }
            ));
            self.pass += 1;
            self.began = Some(now);
            t = 0.0;
        }
        let (rate, clockwise) = self.rate();
        let dps = if clockwise { -rate } else { rate };
        (self.up(t), self.up(t + ahead.as_secs_f64()), dps, lap)
    }
}

/// The monotonic clock, as the kernel stamps refreshes with it.
fn monotonic() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime fills the timespec it is given.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    Duration::new(
        u64::try_from(t.tv_sec).unwrap_or(0),
        u32::try_from(t.tv_nsec).unwrap_or(0),
    )
}

/// The thread's pictures: the north-up canvases, the heading-up frames,
/// and the marker's sprites, on the plane asked for.
struct Frames {
    canvases: Vec<Canvas>,
    ups: Vec<Canvas>,
    sprites: Option<Sprites>,
    marker_plane: MarkerPlane,
    memory: Memory,
}

/// Which of the map's pictures: the north-up canvases, or the heading-up
/// frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Set {
    North,
    Up,
}

/// What the map's pictures and tiles take: the sizes of a canvas and of a
/// heading-up frame, and whether memory is short (`map.small-memory`), so
/// that only one of the two sets is held and the tiles kept are what its
/// pictures want.
#[derive(Clone, Copy)]
struct Memory {
    small: bool,
    north: (u32, u32),
    up: (u32, u32),
}

impl Memory {
    fn size(&self, set: Set) -> (u32, u32) {
        match set {
            Set::North => self.north,
            Set::Up => self.up,
        }
    }

    /// The tiles kept while `set` is shown, where memory is short.
    fn limits(&self, set: Set) -> Limits {
        match set {
            Set::North => {
                Limits::small_north(self.north.0 / TILE as u32, self.north.1 / TILE as u32)
            }
            Set::Up => Limits::small_up(self.up),
        }
    }

    /// The bytes of a set's pictures, NV12.
    fn pictures(&self, set: Set) -> usize {
        let (w, h) = self.size(set);
        CANVASES * (w as usize * h as usize * 3 / 2)
    }

    /// Where memory is short: what the map may take as it is shown now.
    fn say(&self, set: Set) {
        let (w, h) = self.size(set);
        let limits = self.limits(set);
        log::info!(
            "map: small memory, {}: {CANVASES} {} {w}x{h}, {:.1} MiB of video memory; up to {} tiles kept{}, {:.1} MiB, more only while one frame wants more",
            match set {
                Set::North => "north up",
                Set::Up => "heading up",
            },
            match set {
                Set::North => "canvases",
                Set::Up => "frames",
            },
            mb(self.pictures(set)),
            limits.buffers(),
            match set {
                Set::North => "",
                Set::Up => ", the swapped ones among them",
            },
            mb(limits.bytes()),
        );
    }

    /// Where there is room: what the map may take, all the time.
    fn say_both(&self, ups: bool) {
        let limits = Limits::ROOMY;
        let pictures = self.pictures(Set::North) + if ups { self.pictures(Set::Up) } else { 0 };
        log::info!(
            "map: {CANVASES} canvases {}x{}{}, {:.1} MiB of video memory; up to {} tiles kept ({} decoded, {} swapped, {} spare), {:.1} MiB",
            self.north.0,
            self.north.1,
            if ups {
                format!(
                    " and {CANVASES} heading-up frames {}x{}",
                    self.up.0, self.up.1
                )
            } else {
                String::new()
            },
            mb(pictures),
            limits.buffers(),
            limits.cached,
            limits.swapped,
            limits.spare,
            mb(limits.bytes()),
        );
    }
}

/// Bytes in MiB.
fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// What to do about the two sets of pictures where only one is held at a
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetStep {
    /// Nothing.
    Stay,
    /// Make this set: it is asked for and not there.
    Make(Set),
    /// Let this set go: the other is held and has replaced it on the
    /// panel.
    Free(Set),
}

/// Where only one set of pictures is held at a time: what to do, and the
/// set to draw now. `asked`: the set the map is to be shown from. `north`,
/// `up`: the set is held. `on_panel`: the set of the picture on the panel.
/// `may_make`: a set may be made now (none is waiting to be freed, and
/// the last one refused was a while ago).
///
/// The set asked for is made while the other is still whole, and the
/// other let go only once a picture of the new one has replaced its own
/// on the panel: the old picture stays up meanwhile. A set that cannot
/// be made leaves the map as it is, drawn from the set there is: north
/// up when the frames cannot be had, and from the frames, with north up,
/// when the canvases cannot be had back.
pub(crate) fn set_step(
    asked: Set,
    north: bool,
    up: bool,
    on_panel: Option<Set>,
    may_make: bool,
) -> (SetStep, Set) {
    let other = match asked {
        Set::North => Set::Up,
        Set::Up => Set::North,
    };
    let held = |set| match set {
        Set::North => north,
        Set::Up => up,
    };
    if !held(asked) {
        let step = if may_make {
            SetStep::Make(asked)
        } else {
            SetStep::Stay
        };
        (step, other)
    } else if held(other) && on_panel != Some(other) {
        (SetStep::Free(other), asked)
    } else {
        (SetStep::Stay, asked)
    }
}

/// A set let go is freed this long after the other's picture replaced
/// it: the panel has shown several refreshes of the new one by then, and
/// a display that says a flip is done a refresh early is reading the old
/// no more.
const SET_FREE_AFTER: Duration = Duration::from_millis(100);

/// A set that could not be made is tried again this much later.
const SET_RETRY: Duration = Duration::from_secs(5);

/// The way up of a heading-up frame that shows the map north up.
const NORTH: (i32, i32) = (0, -65536);

/// Where only one set of pictures is held at a time: how the change
/// from one to the other stands.
struct OneSet {
    /// The way up asked for, as last seen.
    asked: Option<(i32, i32)>,
    /// A set let go, and when it is freed.
    leaving: Vec<Canvas>,
    free_at: Instant,
    /// A set could not be made: not tried again before this.
    retry_at: Option<Instant>,
}

impl OneSet {
    fn asked(&self) -> Set {
        if self.asked.is_some() {
            Set::Up
        } else {
            Set::North
        }
    }

    /// A set may be made at `now`.
    fn may_make(&self, now: Instant) -> bool {
        self.leaving.is_empty() && self.retry_at.is_none_or(|t| t <= now)
    }

    /// There is something to do at `now`: a set to free, to make or to
    /// let go.
    fn due(&self, north: bool, up: bool, on_panel: Option<Set>, now: Instant) -> bool {
        (!self.leaving.is_empty() && self.free_at <= now)
            || set_step(self.asked(), north, up, on_panel, self.may_make(now)).0 != SetStep::Stay
    }

    /// When to look again though nothing wakes the thread: a set is to
    /// be freed, or one tried again.
    fn wake_at(&self, now: Instant) -> Option<Instant> {
        let free = (!self.leaving.is_empty()).then_some(self.free_at);
        free.into_iter()
            .chain(self.retry_at)
            .filter(|t| *t > now)
            .min()
    }
}

/// A set of pictures of `size`, or the reason there is none: all of
/// them, or none.
fn canvas_set(display: &Display, size: (u32, u32)) -> Result<Vec<Canvas>, lehu_drm::Error> {
    let mut set = Vec::with_capacity(CANVASES);
    for _ in 0..CANVASES {
        match display.canvas(size.0, size.1, true) {
            Ok(c) => set.push(c),
            Err(e) => {
                for c in set {
                    display.free_canvas(c);
                }
                return Err(e);
            }
        }
    }
    Ok(set)
}

fn run(
    shared: &Shared,
    display: &Display,
    mut tiles: Tiles,
    mut names: Option<Names>,
    frames: Frames,
    panel: (u32, u32),
    (cols, rows): (u32, u32),
) -> Vec<Canvas> {
    let Frames {
        mut canvases,
        mut ups,
        mut sprites,
        mut marker_plane,
        memory,
    } = frames;
    // Where memory is short: one set of pictures at a time, and the set
    // of the picture on the panel.
    let mut one_set = memory.small.then(|| OneSet {
        asked: None,
        leaving: Vec::new(),
        free_at: Instant::now(),
        retry_at: None,
    });
    let mut on_panel: Option<Set> = None;
    // The marker's plane changed: made anew before the next picture.
    let mut new_plane = false;
    let mut turn_mode;
    // The heading-up frames shown last, as `recent` is for the canvases,
    // and what each holds; when the map last turned; and what it costs,
    // said every so often.
    let mut recent_up: [Option<usize>; 2] = [None, None];
    let mut up_held: Vec<Option<UpHeld>> = vec![None; ups.len()];
    // When each frame was turned, by a count: only the newest is shown, so
    // a turn never steps back to an older frame's way up.
    let mut up_seq: Vec<u64> = vec![0; ups.len()];
    let mut turns_drawn: u64 = 0;
    let mut last_turn: Option<Instant> = None;
    let mut up_stats = UpStats::new();
    up_stats.laps = std::env::var_os("LEHU_MAP_SPIN").is_some();
    // A sprite canvas the driver would not show, kept to be freed.
    let mut retired: Vec<Canvas> = Vec::new();
    let mut heading: Option<(i32, i32)> = None;
    // The way up asked for, as last seen (where both sets are held).
    let mut asked: Option<(i32, i32)> = None;
    let mut heading_soon: Option<(i32, i32)>;
    let mut turning: f64;
    // What a frame takes, asked for to shown, smoothed; and the last
    // picture shown, for the trace.
    let mut turn_ms = SOON_MS;
    // What the drawing alone takes, by resolution (whole, half, quarter),
    // smoothed: drawn within a refresh, the frame shown is not moved on
    // meanwhile, so the new one is not held up by that flip.
    let mut render_ms = [60u64, 20, 10];
    let mut last_shown_at: Option<Instant> = None;
    let trace = std::env::var_os("LEHU_MAP_TRACE").is_some();
    // A change of zoom shown as a frame scaled smoothly, while it lasts.
    let mut zoom_anim: Option<ZoomAnim> = None;
    // What each canvas holds, and the last two shown, newest first: those
    // are never written (the one on scanout, and the one the sun4i CRTC
    // may still be reading after an early flip event).
    let mut held: Vec<Option<Held>> = vec![None; canvases.len()];
    let mut recent: [Option<usize>; 2] = [None, None];
    let mut shown: Option<View> = None;
    // Where the view was going, and the canvas to have ready for where it
    // leaves the one shown.
    let mut heading_of_view = (0i64, 0i64);
    let mut ahead: Option<Layout> = None;
    // Where we are, as the canvases should show it, the route, how far
    // along it, and day or night.
    let mut position: Option<Marker> = None;
    let mut route: Option<Route> = None;
    // The route simplified to the pixel of a zoom, once that zoom is
    // wanted: what is drawn, and the index in the route of each point kept.
    let mut route_simple: Option<(u8, Route, Vec<usize>)> = None;
    let mut cameras: Option<CameraMarks> = None;
    let mut progress: Option<Progress> = None;
    let mut night = false;
    // The tiles the drive will want next, decoded one at a time while
    // nothing is to be shown.
    let mut prefetch = Prefetch::default();
    if memory.small {
        prefetch.most = SMALL_AHEAD;
    }
    loop {
        let want = {
            let mut inner = shared.lock();
            loop {
                let new_route = match (&inner.route, &route) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                };
                if new_route {
                    // Every canvas has the old one: all composed afresh.
                    route = inner.route.clone();
                    route_simple = None;
                    held.fill(None);
                    ahead = None;
                    shown = None;
                }
                let new_cameras = match (&inner.cameras, &cameras) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                };
                if new_cameras {
                    // Every picture has the old ones (or none).
                    cameras = inner.cameras.clone();
                    held.fill(None);
                    up_held.fill(None);
                    ahead = None;
                    shown = None;
                }
                heading_soon = inner.heading_soon;
                turning = inner.turning;
                turn_mode = inner.turning_mode;
                if let Some(name) = inner.lap.take() {
                    up_stats.report(&name);
                }
                if let Some(one) = one_set.as_mut() {
                    // The set to show it from is seen to below.
                    if inner.heading != one.asked {
                        one.asked = inner.heading;
                        shown = None;
                    }
                } else if inner.heading != asked {
                    // Against what was asked, not what is drawn: without
                    // the frames the two differ for good, and the loop
                    // would never sleep.
                    asked = inner.heading;
                    heading = asked.filter(|_| !ups.is_empty());
                    shown = None;
                }
                if inner.marker_plane != marker_plane {
                    marker_plane = inner.marker_plane;
                    new_plane = true;
                    shown = None;
                }
                if inner.night != night {
                    night = inner.night;
                    // The one-colour cursor is drawn anew in the night's
                    // colour.
                    if let Some(s) = sprites.as_mut() {
                        s.set_night(night);
                    }
                    shown = None;
                    if tiles.set_night(night) {
                        // Every picture has the other tiles.
                        held.fill(None);
                        up_held.fill(None);
                        ahead = None;
                        shown = None;
                    }
                }
                if inner.progress != progress {
                    progress = inner.progress;
                    shown = None;
                }
                if inner.position != position {
                    // The marker moved: shown again, on a canvas brought up
                    // to date.
                    position = inner.position;
                    shown = None;
                }
                let now = Instant::now();
                if inner.stop
                    || shown != Some(inner.want)
                    || ahead.is_some()
                    || zoom_anim.is_some()
                    || prefetch.pending()
                    || one_set.as_ref().is_some_and(|o| {
                        o.due(!canvases.is_empty(), !ups.is_empty(), on_panel, now)
                    })
                {
                    break;
                }
                inner = match one_set.as_ref().and_then(|o| o.wake_at(now)) {
                    Some(at) => {
                        shared
                            .wake
                            .wait_timeout(inner, at.saturating_duration_since(now))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                    None => shared
                        .wake
                        .wait(inner)
                        .unwrap_or_else(PoisonError::into_inner),
                };
            }
            if inner.stop {
                break;
            }
            (shown != Some(inner.want) || zoom_anim.is_some()).then_some(inner.want)
        };
        // Where memory is short: the set the map is shown from made when
        // it is not there, the other let go once it is off the panel and
        // freed a moment later.
        if let Some(one) = one_set.as_mut() {
            let now = Instant::now();
            if !one.leaving.is_empty() && one.free_at <= now {
                for c in one.leaving.drain(..) {
                    display.free_canvas(c);
                }
            }
            let (step, mut drawn) = set_step(
                one.asked(),
                !canvases.is_empty(),
                !ups.is_empty(),
                on_panel,
                one.may_make(now),
            );
            match step {
                // Shown from the set asked for: nothing left to try again.
                SetStep::Stay if drawn == one.asked() => one.retry_at = None,
                SetStep::Stay => {}
                SetStep::Make(set) => match canvas_set(display, memory.size(set)) {
                    Ok(new) => {
                        match set {
                            Set::North => {
                                held = vec![None; new.len()];
                                recent = [None, None];
                                canvases = new;
                            }
                            Set::Up => {
                                up_held = vec![None; new.len()];
                                up_seq = vec![0; new.len()];
                                recent_up = [None, None];
                                ups = new;
                            }
                        }
                        one.retry_at = None;
                        tiles.set_limits(memory.limits(set));
                        memory.say(set);
                        drawn = set;
                    }
                    Err(e) => {
                        // Said once, not at each try.
                        if one.retry_at.is_none() {
                            match set {
                                Set::Up => log::warn!(
                                    "map: no video memory to turn the map ({e}); north up meanwhile"
                                ),
                                Set::North => log::warn!(
                                    "map: no video memory for the north-up canvases ({e}); north up on the heading-up frames meanwhile"
                                ),
                            }
                        }
                        one.retry_at = Some(now + SET_RETRY);
                    }
                },
                SetStep::Free(set) => {
                    match set {
                        Set::North => {
                            one.leaving.append(&mut canvases);
                            held.clear();
                            recent = [None, None];
                            ahead = None;
                        }
                        Set::Up => {
                            one.leaving.append(&mut ups);
                            up_held.clear();
                            up_seq.clear();
                            recent_up = [None, None];
                            zoom_anim = None;
                        }
                    }
                    one.free_at = now + SET_FREE_AFTER;
                }
            }
            let up = match drawn {
                Set::Up => Some(one.asked.unwrap_or(NORTH)),
                Set::North => None,
            };
            if up != heading {
                heading = up;
                shown = None;
                if want.is_none() {
                    continue;
                }
            }
        }
        // Another plane for the marker: the old one taken down and freed
        // (the cursor would keep showing the old picture otherwise), the new
        // one made; the pictures composed afresh, with the marker in them
        // or without.
        if new_plane {
            new_plane = false;
            if let Some(old) = sprites.take() {
                display.hide_sprite();
                for c in old.into_canvases() {
                    display.free_canvas(c);
                }
            }
            sprites = Sprites::new(display, marker_plane);
            match &mut sprites {
                Some(s) => {
                    s.set_night(night);
                    log::info!("map: the marker is on {}", s.plane());
                }
                None => log::info!("map: the marker is drawn into the map"),
            }
            held.fill(None);
            up_held.fill(None);
            ahead = None;
        }
        // The marker's plane can be refused at its first commit: from
        // then on the marker is drawn into the pictures.
        if sprites.as_ref().is_some_and(|s| !s.usable(display)) {
            retired.extend(sprites.take().into_iter().flat_map(Sprites::into_canvases));
            held.fill(None);
            up_held.fill(None);
            shown = None;
            continue;
        }
        // The marker as the pictures hold it: none while it has a plane.
        let baked = if sprites.is_some() { None } else { position };
        // The route as drawn at the zoom wanted: simplified once for it.
        if let Some(r) = &route {
            let zoom = want.map_or_else(|| shown.map_or(0, |s| s.zoom), |w| w.zoom);
            if zoom > 0 && route_simple.as_ref().is_none_or(|(z, ..)| *z != zoom) {
                let tol = 1i64 << (WORLD_Z - zoom.min(WORLD_Z));
                let kept = nv12::simplified_kept(r, tol);
                let pts: Route = kept.iter().map(|&i| r[i]).collect();
                log::debug!(
                    "map: the route at zoom {zoom}: {} of {} points drawn",
                    pts.len(),
                    r.len()
                );
                route_simple = Some((zoom, pts, kept));
            }
        }
        let drawn_route: Option<DrawnRoute<'_>> = route_simple
            .as_ref()
            .map(|(_, p, kept)| DrawnRoute { points: p, kept });
        let Some(mut want) = want else {
            // Nothing new to show: a step towards the canvas ahead.
            if let Some(layout) = ahead
                && !tiles.prepare(&layout)
            {
                // Every tile kept: the canvas composed from them.
                ahead = None;
                let started = Instant::now();
                if let Some(i) = compose_free(
                    &mut tiles,
                    names.as_mut(),
                    &mut canvases,
                    &mut held,
                    &recent,
                    &layout,
                    baked,
                    drawn_route,
                    cameras.as_deref(),
                    progress,
                ) {
                    log::debug!(
                        "map: zoom {} at {},{} ready ahead in {} ms (canvas {i})",
                        layout.zoom,
                        layout.tx,
                        layout.ty,
                        started.elapsed().as_millis()
                    );
                }
            } else if ahead.is_none()
                && let Some(key) = prefetch.next(&tiles)
            {
                // Nothing to show and nothing to ready: a tile the drive
                // will want, from the cache's point of view the same as
                // one a frame asked for.
                let started = Instant::now();
                let decoded = tiles.prefetch(key);
                // Swapped too, while the frames are turned from swapped
                // tiles.
                let swapped = tiles.swap_ahead(key);
                if (decoded || swapped) && trace {
                    log::info!(
                        "map: tile {}/{}/{} decoded ahead in {} ms",
                        key.0,
                        key.1,
                        key.2,
                        started.elapsed().as_millis()
                    );
                }
            } else if ahead.is_none()
                && let Some((zoom, area)) = prefetch.names_todo()
            {
                // Then the names along the way: their blocks read and a
                // few pictures laid out at a time.
                let started = Instant::now();
                let did = names.as_mut().is_some_and(|n| n.prepare(zoom, area, 4));
                if did {
                    if trace {
                        log::info!(
                            "map: names made ready ahead in {} ms",
                            started.elapsed().as_millis()
                        );
                    }
                } else {
                    prefetch.names_done();
                }
            }
            continue;
        };
        // Where the drive is going, for the tiles to decode ahead.
        prefetch.plan(
            &want,
            drawn_route,
            progress,
            position,
            drive_top_zoom(shared),
        );
        if let Some(up) = heading {
            ahead = None;
            let h = unit_up(up);
            let size = (ups[0].width(), ups[0].height());
            // A change of zoom being shown: the frame scaled on, while it
            // lasts and serves the zoom wanted.
            if let Some(a) = zoom_anim {
                let now = Instant::now();
                let ok = want.zoom == a.zoom
                    && sprites.is_some()
                    && up_held[a.frame].is_some_and(|u| {
                        fresh_within(
                            u.progress,
                            progress,
                            route.is_some(),
                            u.zoom,
                            ROUTE_LAG_LOOSE,
                        )
                    });
                match a.scale(now) {
                    Some(sc) if ok => {
                        let u = up_held[a.frame].expect("checked");
                        let at = View {
                            zoom: u.zoom,
                            ..want
                        };
                        if let Some(src) = place_up(&u, &at, h, size, panel, UP_LOOSE) {
                            up_stats.frame();
                            if show_up_src(
                                display,
                                &mut sprites,
                                &ups[a.frame],
                                &u,
                                scaled_src(src, sc, panel),
                                panel,
                                position,
                                true,
                            ) {
                                up_stats.shown();
                                recent_up = [Some(a.frame), recent_up[0].filter(|&r| r != a.frame)];
                                on_panel = Some(Set::Up);
                                shared.lock().shown = true;
                            }
                            shown = Some(want);
                            continue;
                        }
                        zoom_anim = None;
                    }
                    _ => zoom_anim = None,
                }
            }
            // A frame turned near enough this way that holds the window,
            // the one shown first: moving along is a commit, no drawing.
            // Without the sprite the marker is in the frame: each is new.
            // A half frame only while steering: then a whole one.
            // Steering: the way up is turning. Frames are then made at
            // half resolution, quick, and shown scaled; once it settles a
            // whole one takes their place.
            let steering = turning.abs() >= STEER_DPS;
            // The newest frame turned: the only one shown. Two frames
            // turned a little apart, shown by turns, would swing the map
            // to and fro.
            let newest = (0..ups.len())
                .filter(|&i| up_held[i].is_some())
                .max_by_key(|&i| up_seq[i]);
            let placed = if sprites.is_some() {
                newest.and_then(|i| {
                    let u = up_held[i]?;
                    ((u.div == 1 && !u.rough) || steering).then_some(())?;
                    fresh(u.progress, progress, route.is_some(), u.zoom).then_some(())?;
                    place_up(&u, &want, h, size, panel, UP_TOLERANCE).map(|src| (i, src))
                })
            } else {
                None
            };
            let mut just_drawn: Option<(Instant, u32, u32)> = None;
            let (i, src) = match placed {
                Some(p) => p,
                None => {
                    // Drawn into a frame neither on the panel lately nor
                    // the newest (shown meanwhile).
                    let free = (0..ups.len())
                        .find(|i| !recent_up.contains(&Some(*i)) && Some(*i) != newest)
                        .or_else(|| {
                            (0..ups.len()).find(|i| recent_up[0] != Some(*i) && Some(*i) != newest)
                        });
                    let Some(i) = free else {
                        break;
                    };
                    let started = Instant::now();
                    let mut cost = UpCost::default();
                    let (mut render_done_ms, mut joined_ms) = (0u32, 0u32);
                    // The frame shown, moved along meanwhile: with the
                    // marker on its sprite, the pictures need not change.
                    let meanwhile = newest
                        .filter(|_| sprites.is_some())
                        .and_then(|j| up_held[j].map(|u| (j, u)));
                    // Steering, at the zoom shown: turned at half the
                    // resolution, four times as quick, scaled up; in a
                    // corner a quarter, so that a frame fits a refresh. A
                    // whole frame once the steering stops.
                    let corner = turning.abs() >= CORNER_DPS;
                    let div = if turn_mode != Turning::Half
                        || !steering
                        || !meanwhile.is_some_and(|(_, u)| u.for_zoom() == want.zoom)
                    {
                        1
                    } else if turning.abs() >= QUARTER_DPS && want.zoom >= 3 {
                        4
                    } else if want.zoom >= 2 {
                        2
                    } else {
                        1
                    };
                    let (frame_size, frame_panel) = (shrunk(size, div), shrunk(panel, div));
                    // The window low in the frame, the road ahead above.
                    // Turning, the next turn is soon: the panel and a
                    // little more. Else all the room ahead; without the
                    // sprite, the panel alone.
                    let d = div;
                    let window = (UP_SIDE / d, frame_size.1 - frame_panel.1 - UP_BACK / d);
                    let top = if sprites.is_none() {
                        window.1
                    } else if last_turn.is_some_and(|t| t.elapsed() < UP_TURNING) {
                        (window.1 - UP_TURN_ROOM / d) & !1
                    } else {
                        0
                    };
                    let job = UpJob {
                        view: View {
                            zoom: want.zoom - div.trailing_zeros() as u8,
                            ..want
                        },
                        // Drawn for the way up when it will be shown.
                        h: heading_soon.map_or(h, unit_up),
                        marker: baked,
                        progress,
                        anchor: anchor_on(frame_panel, window),
                        top,
                        // Steering: the window and a little each side.
                        sides: if steering {
                            (UP_SIDE / d).saturating_sub(4)
                        } else {
                            0
                        },
                        // Steering, when asked: the colour coarse.
                        colour: if steering && turn_mode == Turning::SoftColour {
                            nv12::Colour::Coarse
                        } else {
                            nv12::Colour::Whole
                        },
                    };
                    let reduce = turn_mode == Turning::Half;
                    // Closer: the frame shown is enlarged towards the new
                    // zoom while the new frame is drawn.
                    if let Some((j, u)) = meanwhile
                        && u.div == 1
                        && want.zoom == u.zoom + 1
                    {
                        zoom_anim = Some(ZoomAnim {
                            frame: j,
                            zoom: want.zoom,
                            s0: 1.0,
                            s1: 2.0,
                            start: Instant::now(),
                        });
                    }
                    let drawn = match meanwhile {
                        Some((j, u)) => {
                            let (to, on) = pair_mut(&mut ups, i, j);
                            // Spawning the thread and joining it are not
                            // in the render's time.
                            let expect_done = started
                                + Duration::from_millis(
                                    render_ms[div.trailing_zeros() as usize] + 2,
                                );
                            let mut moving = Moving {
                                shared,
                                display,
                                sprites: &mut sprites,
                                canvas: on,
                                held: u,
                                route: route.is_some(),
                                size,
                                panel,
                                last: Some(want),
                                any: false,
                                zoom: zoom_anim.filter(|a| a.frame == j),
                                expect_done,
                            };
                            let done_at = std::sync::atomic::AtomicU32::new(0);
                            let done_at = &done_at;
                            thread::scope(|scope| {
                                // A reduced frame without the names: they
                                // would be scaled up with it; nor in a
                                // corner, where a frame is wanted quickly.
                                let names = names.as_mut().filter(|_| div == 1 && !corner);
                                let tiles = &mut tiles;
                                let (route, cameras) = (drawn_route, cameras.as_deref());
                                let cost = &mut cost;
                                let turner = thread::Builder::new()
                                    .name("map-turn".into())
                                    .spawn_scoped(scope, move || {
                                        // Below the frames shown.
                                        // SAFETY: nice() changes only this
                                        // thread's priority on Linux.
                                        unsafe { libc::nice(5) };
                                        let mut out = surface(to);
                                        out.size = frame_size;
                                        let mut held = render_up(
                                            tiles,
                                            names,
                                            &mut out,
                                            &job.view,
                                            job.h,
                                            job.marker,
                                            route,
                                            cameras,
                                            job.progress,
                                            job.anchor,
                                            job.top,
                                            job.sides,
                                            i64::from(div),
                                            job.colour,
                                            cost,
                                        );
                                        held.div = div;
                                        done_at.store(
                                            (started.elapsed().as_millis() as u32).max(1),
                                            std::sync::atomic::Ordering::Release,
                                        );
                                        shared.wake.notify_one();
                                        // The next resolution down's tiles
                                        // made ready meanwhile, for a bend
                                        // (whole: the half's) or a corner
                                        // (half: the quarter's) to come.
                                        if reduce && div <= 2 && job.view.zoom >= 2 {
                                            let q = View {
                                                zoom: job.view.zoom - 1,
                                                ..job.view
                                            };
                                            let layout = Layout::around(&q, panel, cols, rows);
                                            for _ in 0..4 {
                                                if !tiles.prepare(&layout) {
                                                    break;
                                                }
                                            }
                                        }
                                        held
                                    });
                                match turner {
                                    Ok(t) => {
                                        // Done is the flag, set before the
                                        // wake: the thread's own end comes a
                                        // moment later, and a wake seen
                                        // before it would wait a refresh.
                                        while done_at.load(std::sync::atomic::Ordering::Relaxed)
                                            == 0
                                            && !t.is_finished()
                                        {
                                            if moving.step(&mut up_stats) {
                                                recent_up =
                                                    [Some(j), recent_up[0].filter(|&r| r != j)];
                                                on_panel = Some(Set::Up);
                                            }
                                        }
                                        if !moving.any {
                                            up_stats.blind += 1;
                                            if u.zoom != want.zoom && u.div == 1 {
                                                up_stats.blind_zoom += 1;
                                            }
                                        }
                                        let r = t.join().ok();
                                        render_done_ms =
                                            done_at.load(std::sync::atomic::Ordering::Relaxed);
                                        joined_ms = started.elapsed().as_millis() as u32;
                                        r
                                    }
                                    Err(e) => {
                                        log::warn!("map: no thread to turn the map on: {e}");
                                        None
                                    }
                                }
                            })
                        }
                        None => Some({
                            up_stats.blind += 1;
                            render_up(
                                &mut tiles,
                                names.as_mut(),
                                &mut surface(&mut ups[i]),
                                &job.view,
                                job.h,
                                job.marker,
                                drawn_route,
                                cameras.as_deref(),
                                job.progress,
                                job.anchor,
                                job.top,
                                job.sides,
                                1,
                                nv12::Colour::Whole,
                                &mut cost,
                            )
                        }),
                    };
                    let Some(drawn) = drawn else {
                        break;
                    };
                    let r = &mut render_ms[drawn.div.trailing_zeros() as usize];
                    *r = (*r * 3 + (cost.tiles + cost.rotate + cost.draw).as_millis() as u64) / 4;
                    up_held[i] = Some(drawn);
                    turns_drawn += 1;
                    up_seq[i] = turns_drawn;
                    last_turn = Some(Instant::now());
                    up_stats.turned(started.elapsed(), cost);
                    if drawn.div > 1 {
                        up_stats.halves += 1;
                    }
                    if drawn.rough {
                        up_stats.roughs += 1;
                    }
                    // Further out: the new frame shown at the old scale,
                    // shrinking to its own.
                    if drawn.div == 1
                        && meanwhile.is_some_and(|(_, u)| u.div == 1 && drawn.zoom + 1 == u.zoom)
                    {
                        zoom_anim = Some(ZoomAnim {
                            frame: i,
                            zoom: drawn.zoom,
                            s0: 2.0,
                            s1: 1.0,
                            start: Instant::now(),
                        });
                        shown = None;
                        continue;
                    }
                    // Shown at once where the view is now, unless it went
                    // on further than the frame reaches: then the loop
                    // again, with what is wanted now. With the marker
                    // drawn in, the frame has no road ahead of its window
                    // and each is new anyway: it is shown as it was drawn
                    // then, the marker in its place on it, or a drive that
                    // moves a pixel while a frame is turned would have
                    // every frame thrown away and none shown.
                    let now = {
                        let inner = shared.lock();
                        (inner.want, inner.heading, inner.position, inner.progress)
                    };
                    let h_now = now.1.map_or(h, unit_up);
                    let was = (job.view, job.h);
                    let baked = sprites.is_none();
                    match place_drawn(&drawn, (now.0, h_now), was, baked, size, panel) {
                        Some((true, src)) => {
                            want = now.0;
                            position = now.2;
                            progress = now.3;
                            just_drawn = Some((started, render_done_ms, joined_ms));
                            (i, src)
                        }
                        Some((false, src)) => {
                            just_drawn = Some((started, render_done_ms, joined_ms));
                            (i, src)
                        }
                        None => {
                            shown = None;
                            continue;
                        }
                    }
                }
            };
            up_stats.frame();
            let held_i = up_held[i];
            if let Some(u) = held_i
                && show_up_src(
                    display,
                    &mut sprites,
                    &ups[i],
                    &u,
                    src,
                    panel,
                    position,
                    true,
                )
            {
                up_stats.shown();
                recent_up = [Some(i), recent_up[0].filter(|&r| r != i)];
                on_panel = Some(Set::Up);
                let shown_at = Instant::now();
                let mut inner = shared.lock();
                inner.shown = true;
                if let Some((started, render_done_ms, joined_ms)) = just_drawn {
                    // Asked for to on the panel, smoothed over a few.
                    let cycle = shown_at.duration_since(started).as_millis() as u64;
                    turn_ms = (turn_ms * 3 + cycle) / 4;
                    inner.turn_ms = turn_ms;
                    if trace {
                        let h_now = inner.heading.map_or(h, unit_up);
                        let off = degrees_between(u.h, h_now);
                        let gap =
                            last_shown_at.map_or(0, |t| shown_at.duration_since(t).as_millis());
                        log::info!(
                            "map: turn {} in {cycle} ms (drawn by {render_done_ms}, joined by {joined_ms}), {off:+.1} deg ahead of the way up, turning {turning:.0} deg/s, {gap} ms after the last picture",
                            match u.div {
                                1 => "whole",
                                2 => "half",
                                _ => "quarter",
                            }
                        );
                    }
                }
                drop(inner);
                last_shown_at = Some(shown_at);
            }
            shown = Some(want);
            continue;
        }
        if let Some(last) = shown {
            heading_of_view = if last.zoom == want.zoom {
                let s = WORLD_Z - want.zoom.min(WORLD_Z);
                ((want.x >> s) - (last.x >> s), (want.y >> s) - (last.y >> s))
            } else {
                (0, 0)
            };
        }
        let free = (0..canvases.len()).find(|i| !recent.contains(&Some(*i)));
        // A canvas that already holds the window and the marker, the one
        // shown first: scrolling back over an edge flips back, with no copy.
        let placed = recent
            .iter()
            .flatten()
            .copied()
            .chain(0..canvases.len())
            .find_map(|i| {
                let h = held[i]?;
                (h.marker == baked).then_some(())?;
                fresh(h.progress, progress, route.is_some(), h.layout.zoom).then_some(())?;
                h.layout.window(&want, panel).map(|w| (i, w))
            })
            // Else the free canvas, if it holds the window: only the
            // marker brought up to date, a patch where it was and is.
            .or_else(|| {
                let i = free?;
                let h = held[i]?;
                let w = h.layout.window(&want, panel)?;
                let canvas = &mut canvases[i];
                let (pitch, chroma) = (canvas.pitch(), canvas.chroma_offset());
                if let Some(old) = h.marker {
                    // To even pixels, as the tiles are put back.
                    let rect = marker_rect(&h.layout, old);
                    let rect = (
                        rect.0 & !1,
                        rect.1 & !1,
                        (rect.2 + 1) & !1,
                        (rect.3 + 1) & !1,
                    );
                    tiles.compose_rect(&h.layout, canvas.pixels(), pitch, chroma, rect);
                    if let Some(line) = drawn_route {
                        draw_route(&mut surface(canvas), &h.layout, rect, line, progress);
                    }
                    if let Some(n) = names.as_mut() {
                        draw_names(n, &mut surface(canvas), &h.layout, rect, tiles.night());
                    }
                    if let Some(c) = cameras.as_deref() {
                        draw_cameras(&mut surface(canvas), &h.layout, rect, c);
                    }
                }
                draw_marker(&mut surface(canvas), &h.layout, baked);
                held[i] = Some(Held {
                    layout: h.layout,
                    marker: baked,
                    progress,
                });
                Some((i, w))
            });
        let (index, (x, y)) = match placed {
            Some(p) => p,
            None => {
                let layout = Layout::around(&want, panel, cols, rows);
                let started = Instant::now();
                let (decoded, software, enlarged) = (tiles.decoded, tiles.software, tiles.enlarged);
                let Some(index) = compose_free(
                    &mut tiles,
                    names.as_mut(),
                    &mut canvases,
                    &mut held,
                    &recent,
                    &layout,
                    baked,
                    drawn_route,
                    cameras.as_deref(),
                    progress,
                ) else {
                    log::error!("map: no canvas free to compose into");
                    break;
                };
                log::debug!(
                    "map: zoom {} at {},{} composed in {} ms, {} decoded, {} in software, {} enlarged",
                    layout.zoom,
                    layout.tx,
                    layout.ty,
                    started.elapsed().as_millis(),
                    tiles.decoded - decoded,
                    tiles.software - software,
                    tiles.enlarged - enlarged
                );
                match layout.window(&want, panel) {
                    Some(w) => (index, w),
                    None => {
                        // Cannot be: the layout is made around the view.
                        log::error!("map: the view is off its own canvas");
                        shown = Some(want);
                        continue;
                    }
                }
            }
        };
        // The marker on its plane over the window.
        let sprite = match (&mut sprites, position, held[index]) {
            (Some(sp), Some(m), Some(h)) => {
                let (at, heading) = parts(m);
                let c = h.layout.pixel(at);
                Some(sp.at(display, heading, (c.0 - i64::from(x), c.1 - i64::from(y))))
            }
            _ => None,
        };
        let scale_hold = std::env::var("LEHU_RANGE_TEST").is_ok_and(|v| v == "scale");
        let shown_now = if scale_hold {
            // The filter test: the middle of the window at twice its size.
            let src = [
                (x + panel.0 / 4) << 16,
                (y + panel.1 / 4) << 16,
                (panel.0 / 2) << 16,
                (panel.1 / 2) << 16,
            ];
            display.show_canvas_scaled(&canvases[index], src, sprite)
        } else {
            display.show_canvas_with(&canvases[index], x, y, sprite)
        };
        match shown_now {
            Show::Shown => {
                shown = Some(want);
                if recent[0] != Some(index) {
                    recent = [Some(index), recent[0]];
                }
                on_panel = Some(Set::North);
                shared.lock().shown = true;
                // Ready the canvas the view is heading for, unless one
                // already holds it.
                ahead = held[index]
                    .and_then(|h| h.layout.ahead(&want, heading_of_view, panel))
                    .filter(|next| !held.iter().flatten().any(|h| h.layout == *next));
            }
            Show::Busy => thread::sleep(BUSY_WAIT),
            Show::Failed => {
                // Said once by the display; not retried until the view moves.
                shown = Some(want);
            }
        }
    }
    canvases.extend(ups);
    canvases.extend(retired);
    canvases.extend(one_set.into_iter().flat_map(|o| o.leaving));
    canvases.extend(sprites.into_iter().flat_map(Sprites::into_canvases));
    canvases
}

/// A heading-up frame to turn: the view, the way up, the marker drawn in
/// (none with the sprite), how far along the route, where the view's
/// point goes and the first row drawn.
#[derive(Clone, Copy)]
struct UpJob {
    view: View,
    h: (i64, i64),
    marker: Option<Marker>,
    progress: Option<Progress>,
    anchor: (i64, i64),
    top: u32,
    sides: u32,
    colour: nv12::Colour,
}

/// Two canvases of `all`, the first to draw on and the second to show.
fn pair_mut(all: &mut [Canvas], draw: usize, show: usize) -> (&mut Canvas, &Canvas) {
    assert_ne!(draw, show, "a canvas drawn on is not shown");
    if draw < show {
        let (a, b) = all.split_at_mut(show);
        (&mut a[draw], &b[0])
    } else {
        let (a, b) = all.split_at_mut(draw);
        (&mut b[0], &a[show])
    }
}

/// The frame shown, moved along while another is turned: each view the
/// drive wants shown on it while it holds the window and is turned
/// within `UP_LOOSE` of the way up.
struct Moving<'a> {
    shared: &'a Shared,
    display: &'a Display,
    sprites: &'a mut Option<Sprites>,
    canvas: &'a Canvas,
    held: UpHeld,
    route: bool,
    size: (u32, u32),
    panel: (u32, u32),
    last: Option<View>,
    /// Something was shown on it.
    any: bool,
    /// Its change of zoom, when it is being enlarged towards a closer one.
    zoom: Option<ZoomAnim>,
    /// When the new frame is expected done: not moved on for a refresh
    /// it will make.
    expect_done: Instant,
}

impl Moving<'_> {
    /// Waits for the next view (or the turn's end, or a while), and shows
    /// it when this frame can. True when a picture was shown.
    fn step(&mut self, stats: &mut UpStats) -> bool {
        let (want, heading, position, progress, next_refresh) = {
            let inner = self.shared.lock();
            let (inner, _) = self
                .shared
                .wake
                .wait_timeout(inner, Duration::from_millis(40))
                .unwrap_or_else(PoisonError::into_inner);
            if inner.stop {
                return false;
            }
            (
                inner.want,
                inner.heading,
                inner.position,
                inner.progress,
                inner.next_refresh,
            )
        };
        // The new frame will be done (and committed) before the next
        // refresh: left to it, so that this flip does not hold it up a
        // refresh. The estimate errs on the late side: a refresh with
        // nothing shown is seen more than a step a refresh later.
        if next_refresh.is_some_and(|r| self.expect_done + COMMIT_MS <= r) {
            return false;
        }
        let scaling = self.zoom.filter(|a| want.zoom == a.zoom);
        if self.last == Some(want) && scaling.is_none() {
            return false;
        }
        let Some(h) = heading.map(unit_up) else {
            return false;
        };
        let u = self.held;
        if !fresh_within(u.progress, progress, self.route, u.zoom, ROUTE_LAG_LOOSE) {
            return false;
        }
        // A reduced frame serves the zoom past its own. A whole one at
        // another zoom: enlarged towards a closer one, else (further out,
        // a level) as it is until the new frame shrinks in.
        let (at, scale) = if u.div > 1 {
            (want, 1.0)
        } else {
            let scale = match scaling {
                Some(a) => a.scale(Instant::now()).unwrap_or(a.s1),
                None if want.zoom + 1 == u.zoom || want.zoom == u.zoom => 1.0,
                None => return false,
            };
            (
                View {
                    zoom: u.zoom,
                    ..want
                },
                scale,
            )
        };
        let Some(src) = place_up(&u, &at, h, self.size, self.panel, UP_LOOSE) else {
            return false;
        };
        stats.frame();
        // A flip still pending: not waited for, so that a frame turned
        // meanwhile is seen at once; the next refresh wakes this again.
        if show_up_src(
            self.display,
            self.sprites,
            self.canvas,
            &u,
            scaled_src(src, scale, self.panel),
            self.panel,
            position,
            false,
        ) {
            stats.shown();
            self.last = Some(want);
            self.any = true;
            self.shared.lock().shown = true;
            return true;
        }
        false
    }
}

/// A change of zoom shown as a frame scaled smoothly: the frame, the zoom
/// it stands in for, its scale at the start and at the end (the panel's
/// pixels to one of the frame's), and when it started.
#[derive(Clone, Copy, Debug)]
struct ZoomAnim {
    frame: usize,
    zoom: u8,
    s0: f32,
    s1: f32,
    start: Instant,
}

/// The way up turning this fast, degrees a second, is steering: frames
/// are turned at half the resolution (quick) until it settles; this
/// fast, a corner, at a quarter.
const STEER_DPS: f64 = 2.0;
const QUARTER_DPS: f64 = 40.0;
/// Turning this fast is a corner: frames are drawn without the names,
/// which take a quarter of a frame's time, so that they come quicker.
const CORNER_DPS: f64 = 20.0;
/// What committing a picture takes, with some to spare for a frame
/// slower than estimated.
const COMMIT_MS: Duration = Duration::from_millis(3);
/// How long a change of zoom is shown taking.
const ZOOM_MS: f32 = 250.0;

impl ZoomAnim {
    /// The scale at `now`, eased in and out and even in its ratio; None
    /// once it is over.
    fn scale(&self, now: Instant) -> Option<f32> {
        let t = now.saturating_duration_since(self.start).as_secs_f32() * 1000.0 / ZOOM_MS;
        if t >= 1.0 {
            return None;
        }
        let e = t * t * (3.0 - 2.0 * t);
        Some(self.s0 * (self.s1 / self.s0).powf(e))
    }
}

/// The signed angle from `b` to `a`, degrees (both ways about 65536 long).
fn degrees_between(a: (i64, i64), b: (i64, i64)) -> f64 {
    let cross = (b.0 * a.1 - b.1 * a.0) as f64;
    let dot = (a.0 * b.0 + a.1 * b.1) as f64;
    cross.atan2(dot).to_degrees()
}

/// A frame or panel size divided by `div`, kept even.
fn shrunk((w, h): (u32, u32), div: u32) -> (u32, u32) {
    ((w / div) & !1, (h / div) & !1)
}

/// Where `view`, `h` up, lies on frame `u` (of `size`): the part of it the
/// panel shows (x, y, width, height, the frame's pixels). A window the
/// panel's size; on a half frame (a zoom further out, for the zoom past
/// it) one half the size, shown scaled twice.
fn place_up(
    u: &UpHeld,
    view: &View,
    h: (i64, i64),
    size: (u32, u32),
    panel: (u32, u32),
    tolerance: i64,
) -> Option<[f32; 4]> {
    let (at, size, panel) = if u.div > 1 {
        if u.for_zoom() != view.zoom {
            return None;
        }
        (
            View {
                zoom: u.zoom,
                ..*view
            },
            shrunk(size, u.div),
            shrunk(panel, u.div),
        )
    } else {
        (*view, size, panel)
    };
    let (x, y) = u.window_within(&at, h, size, panel, tolerance)?;
    Some([x as f32, y as f32, panel.0 as f32, panel.1 as f32])
}

/// Where a frame just turned is shown, and whether that is for the view
/// as it is `now` (the view and its way up): for that when the frame
/// holds it; else, with the marker drawn into the frame (`baked`), for
/// the view it `was` drawn for, which it always holds. None: not shown,
/// another is turned (with the marker on its plane the frame shown before
/// was moved along meanwhile, and this one would step back).
fn place_drawn(
    drawn: &UpHeld,
    now: (View, (i64, i64)),
    was: (View, (i64, i64)),
    baked: bool,
    size: (u32, u32),
    panel: (u32, u32),
) -> Option<(bool, [f32; 4])> {
    if let Some(src) = place_up(drawn, &now.0, now.1, size, panel, UP_LOOSE) {
        return Some((true, src));
    }
    if !baked {
        return None;
    }
    place_up(drawn, &was.0, was.1, size, panel, UP_LOOSE).map(|src| (false, src))
}

/// The part `src` scaled by `scale` about the view's point on the panel (2:
/// twice the size); 1 as it is.
fn scaled_src(src: [f32; 4], scale: f32, panel: (u32, u32)) -> [f32; 4] {
    if (scale - 1.0).abs() < 1e-3 {
        return src;
    }
    let a = panel_anchor(panel);
    // The view's point in the part's own pixels.
    let (ax, ay) = (
        a.0 as f32 * src[2] / panel.0 as f32,
        a.1 as f32 * src[3] / panel.1 as f32,
    );
    [
        src[0] + ax * (1.0 - 1.0 / scale),
        src[1] + ay * (1.0 - 1.0 / scale),
        src[2] / scale,
        src[3] / scale,
    ]
}

/// Show the part `src` of the heading-up frame `canvas` (holding `u`) on
/// the whole panel, scaled when it is not the panel's size, the marker on
/// its sprite; a pending flip tried again a moment later. True when shown.
#[allow(clippy::too_many_arguments)]
fn show_up_src(
    display: &Display,
    sprites: &mut Option<Sprites>,
    canvas: &Canvas,
    u: &UpHeld,
    src: [f32; 4],
    panel: (u32, u32),
    position: Option<Marker>,
    patient: bool,
) -> bool {
    let [sx, sy, sw, sh] = src;
    if sx < 0.0
        || sy < 0.0
        || sw <= 0.0
        || sx + sw > canvas.width() as f32
        || sy + sh > canvas.height() as f32
    {
        return false;
    }
    let k = panel.0 as f32 / sw;
    let fixed = |v: f32| (v * 65536.0).round() as u32;
    let sprite = match (sprites.as_mut(), position) {
        (Some(sp), Some(m)) => {
            let (at, heading) = parts(m);
            let c = u.sixteenth(at);
            let on_panel = (
                ((c.0 as f32 / 16.0 - sx) * k).round() as i64,
                ((c.1 as f32 / 16.0 - sy) * k).round() as i64,
            );
            Some(sp.at(display, heading.map(|m| u.turn(m)), on_panel))
        }
        _ => None,
    };
    let src = [fixed(sx), fixed(sy), fixed(sw), fixed(sh)];
    let mut tries = 0;
    loop {
        match display.show_canvas_scaled(canvas, src, sprite) {
            Show::Shown => return true,
            Show::Busy if patient && tries < 50 => {
                tries += 1;
                thread::sleep(BUSY_WAIT);
            }
            Show::Busy | Show::Failed => return false,
        }
    }
}

/// The top zoom the drive may follow at, as the loop set it.
fn drive_top_zoom(shared: &Shared) -> u8 {
    shared.lock().drive.as_ref().map_or(WORLD_Z, |d| d.top_zoom)
}

/// How far ahead along the route tiles are decoded, metres, at the zoom
/// shown; and at the zoom a level closer, which a turn switches to.
const PREFETCH_M: f64 = 1500.0;
const PREFETCH_NEAR_M: f64 = 500.0;
/// Without a route, how far along the heading.
const PREFETCH_FREE_M: f64 = 800.0;
/// Tiles decoded ahead at most for one plan: a cache's quarter.
const PREFETCH_MAX: usize = 32;

/// The tiles a drive will want next: planned from the route ahead (or the
/// heading, without one) when the drive moves on to another tile or
/// another zoom, and decoded one at a time while the map has nothing to
/// show, nearest first.
struct Prefetch {
    keys: Vec<(u8, i64, i64)>,
    /// What the keys were planned for: the zoom and the drive's tile.
    planned: Option<(u8, i64, i64)>,
    /// The names of this zoom and area (world pixels) to make ready once
    /// the tiles are, until none is left to do.
    names: Option<(u8, (i64, i64, i64, i64))>,
    /// Tiles decoded for one plan at most, and how many it may still
    /// have: all it has (`PREFETCH_MAX`), fewer where memory is short.
    most: usize,
    left: usize,
}

impl Default for Prefetch {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            planned: None,
            names: None,
            most: PREFETCH_MAX,
            left: PREFETCH_MAX,
        }
    }
}

impl Prefetch {
    fn pending(&self) -> bool {
        !self.keys.is_empty() || self.names.is_some()
    }

    /// The names still to make ready, after the tiles.
    fn names_todo(&self) -> Option<(u8, (i64, i64, i64, i64))> {
        self.keys.is_empty().then_some(self.names).flatten()
    }

    fn names_done(&mut self) {
        self.names = None;
    }

    /// The next tile not kept, when there is one.
    fn next(&mut self, tiles: &Tiles) -> Option<(u8, i64, i64)> {
        if self.left == 0 {
            self.keys.clear();
        }
        while let Some(k) = self.keys.first().copied() {
            self.keys.remove(0);
            if !tiles.kept(k) {
                self.left -= 1;
                return Some(k);
            }
        }
        None
    }

    /// Plan afresh when the drive is on another tile of `view`'s zoom, or
    /// the zoom changed; else nothing.
    fn plan(
        &mut self,
        view: &View,
        route: Option<DrawnRoute<'_>>,
        progress: Option<Progress>,
        position: Option<Marker>,
        top_zoom: u8,
    ) {
        let Some(at) = progress.map(|p| p.at).or_else(|| {
            position.map(|m| match m {
                Marker::Dot(x, y) | Marker::Arrow(x, y, _) => (x, y),
            })
        }) else {
            return;
        };
        let here = tile_of(view.zoom, at);
        let key = (view.zoom, here.0, here.1);
        if self.planned == Some(key) {
            return;
        }
        self.planned = Some(key);
        // The path ahead: the route from where the drive is, else a line
        // along the heading.
        let path: Vec<(i64, i64)> = match (route, progress) {
            (Some(r), Some(p)) if r.step(p.step) < r.points.len() => std::iter::once(at)
                .chain(r.points[r.step(p.step)..].iter().copied())
                .collect(),
            _ => match position {
                Some(Marker::Arrow(x, y, h)) if h != (0, 0) => {
                    // 100 m steps, in world pixels at this height.
                    let m_px = crate::track::metres_per_px(y);
                    let step = 100.0 / m_px;
                    let len = f64::from(h.0).hypot(f64::from(h.1)).max(1.0);
                    (0..=(PREFETCH_FREE_M / 100.0) as i64)
                        .map(|i| {
                            (
                                x + (f64::from(h.0) / len * step * i as f64) as i64,
                                y + (f64::from(h.1) / len * step * i as f64) as i64,
                            )
                        })
                        .collect()
                }
                _ => vec![at],
            },
        };
        self.keys = plan_tiles(&path, view.zoom, top_zoom);
        self.left = self.most;
        // The names along the same stretch, at the zoom shown.
        let (mut metres, mut l, mut t, mut r, mut b) = (0.0, at.0, at.1, at.0, at.1);
        for (i, &p) in path.iter().enumerate() {
            if i > 0 {
                metres += ground_px(path[i - 1], p);
            }
            if metres > PREFETCH_M {
                break;
            }
            (l, t, r, b) = (l.min(p.0), t.min(p.1), r.max(p.0), b.max(p.1));
        }
        // A panel's reach around the stretch.
        let reach = 512i64 << (WORLD_Z - view.zoom.min(WORLD_Z));
        self.names = Some((view.zoom, (l - reach, t - reach, r + reach, b + reach)));
    }
}

/// The tile of zoom `z` that world point `p` lies in.
fn tile_of(z: u8, p: (i64, i64)) -> (i64, i64) {
    let s = WORLD_Z - z.min(WORLD_Z);
    ((p.0 >> s) / TILE, (p.1 >> s) / TILE)
}

/// The tiles along `path` (world points, the first where the drive is):
/// at `zoom` for `PREFETCH_M`, and a level closer (up to `top_zoom`) for
/// `PREFETCH_NEAR_M`, each point's tile and the eight around it (a
/// panel's width), nearest first, at most `PREFETCH_MAX`.
fn plan_tiles(path: &[(i64, i64)], zoom: u8, top_zoom: u8) -> Vec<(u8, i64, i64)> {
    let mut out: Vec<(u8, i64, i64)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut metres = 0.0;
    let closer = (zoom + 1).min(top_zoom);
    for (i, &p) in path.iter().enumerate() {
        if i > 0 {
            metres += ground_px(path[i - 1], p);
        }
        if metres > PREFETCH_M {
            break;
        }
        let mut zooms = vec![zoom];
        if closer > zoom && metres <= PREFETCH_NEAR_M {
            zooms.push(closer);
        }
        for z in zooms {
            let (tx, ty) = tile_of(z, p);
            for (dx, dy) in [
                (0, 0),
                (1, 0),
                (-1, 0),
                (0, 1),
                (0, -1),
                (1, 1),
                (-1, 1),
                (1, -1),
                (-1, -1),
            ] {
                let k = (z, tx + dx, ty + dy);
                if seen.insert(k) {
                    out.push(k);
                    if out.len() >= PREFETCH_MAX {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// A marker's point, and its heading if it has one.
fn parts(marker: Marker) -> ((i64, i64), Option<(i64, i64)>) {
    match marker {
        Marker::Dot(x, y) => ((x, y), None),
        Marker::Arrow(x, y, h) => ((x, y), Some((i64::from(h.0), i64::from(h.1)))),
    }
}

/// The heading-up frames' cost: frames shown, those turned anew and the
/// time that took, said every `UP_STATS_EVERY`.
struct UpStats {
    frames: u32,
    turned: u32,
    took: Duration,
    most: Duration,
    /// Of the turns: the tiles found (decoded when not kept), turned, and
    /// the route, names and signs drawn over them.
    cost: UpCost,
    /// Between two pictures shown: the longest, and how many were longer
    /// than `LATE_MS` (a picture missed).
    gap_most: Duration,
    late: u32,
    /// Turns with nothing shown meanwhile, and of those, at another zoom.
    blind: u32,
    blind_zoom: u32,
    /// Turned at half the resolution, and with coarse colour.
    halves: u32,
    roughs: u32,
    /// Said a pass of the spin test at a time, not every so often.
    laps: bool,
    last_shown: Option<Instant>,
    since: Instant,
}

/// What a turned frame cost, by part.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct UpCost {
    pub tiles: Duration,
    pub rotate: Duration,
    pub draw: Duration,
    /// Turned from swapped tiles (0 or 1), and tiles swapped for it.
    pub swapped: u32,
    pub swaps: u32,
}

impl UpStats {
    fn new() -> Self {
        Self {
            frames: 0,
            turned: 0,
            took: Duration::ZERO,
            most: Duration::ZERO,
            cost: UpCost::default(),
            gap_most: Duration::ZERO,
            late: 0,
            blind: 0,
            blind_zoom: 0,
            halves: 0,
            roughs: 0,
            laps: false,
            last_shown: None,
            since: Instant::now(),
        }
    }

    fn turned(&mut self, took: Duration, cost: UpCost) {
        self.turned += 1;
        self.took += took;
        self.most = self.most.max(took);
        self.cost.tiles += cost.tiles;
        self.cost.rotate += cost.rotate;
        self.cost.draw += cost.draw;
        self.cost.swapped += cost.swapped;
        self.cost.swaps += cost.swaps;
    }

    /// A picture reached the panel.
    fn shown(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_shown {
            let gap = now - last;
            self.gap_most = self.gap_most.max(gap);
            if gap > Duration::from_millis(LATE_MS) {
                self.late += 1;
            }
        }
        self.last_shown = Some(now);
    }

    fn frame(&mut self) {
        self.frames += 1;
        // The spin test says its own, a pass at a time.
        if !self.laps && self.since.elapsed() >= UP_STATS_EVERY {
            self.report("heading up");
        }
    }

    /// Say what the frames cost since the last time, under `what`, and
    /// count anew. The parts in tenths of a millisecond.
    fn report(&mut self, what: &str) {
        let each = |d: Duration| d.as_micros() as f64 / 1000.0 / f64::from(self.turned.max(1));
        log::info!(
            "map: {what}: {} frames in {:.1} s, {} turned ({} at reduced resolution, {} with coarse colour, {} from swapped tiles, {} tiles swapped), {:.1} ms each ({:.1} tiles, {:.1} turning, {:.1} drawing over), {} ms at most; {} gaps over {LATE_MS} ms, {} ms the longest; {} turned with nothing shown meanwhile, {} of them for another zoom",
            self.frames,
            self.since.elapsed().as_secs_f64(),
            self.turned,
            self.halves,
            self.roughs,
            self.cost.swapped,
            self.cost.swaps,
            each(self.took),
            each(self.cost.tiles),
            each(self.cost.rotate),
            each(self.cost.draw),
            self.most.as_millis(),
            self.late,
            self.gap_most.as_millis(),
            self.blind,
            self.blind_zoom
        );
        let (last, laps) = (self.last_shown, self.laps);
        *self = Self::new();
        (self.last_shown, self.laps) = (last, laps);
    }
}

/// The marker on a canvas: the dot, or the arrow along its heading.
fn draw_marker(out: &mut Surface<'_>, layout: &Layout, marker: Option<Marker>) {
    match marker {
        Some(Marker::Dot(x, y)) => nv12::marker_on(out, layout.pixel((x, y)), None),
        Some(Marker::Arrow(x, y, heading)) => {
            nv12::marker_on(out, layout.pixel((x, y)), Some(heading));
        }
        None => {}
    }
}

/// Two pictures further apart than this, a refresh and a half at 60 Hz,
/// missed one.
const LATE_MS: u64 = 25;
/// How often the cost of the heading-up frames is logged.
const UP_STATS_EVERY: Duration = Duration::from_secs(30);

/// Where the view's point sits on the panel heading up, in percent: the
/// middle across, low down, for more road ahead than behind.
const UP_ANCHOR: (u32, u32) = (50, 69);

/// A heading-up frame is the panel and more: `UP_SIDE` pixels each side,
/// `UP_ROOM` rows more of which `UP_BACK` are behind the window as drawn,
/// the rest the road ahead it moves into before the map is turned anew.
const UP_SIDE: u32 = 32;
const UP_ROOM: u32 = 160;
const UP_BACK: u32 = 16;
/// While it turns (the last turn this recent), only `UP_TURN_ROOM` rows
/// ahead of the window are drawn: the next turn is soon.
const UP_TURNING: Duration = Duration::from_secs(1);
const UP_TURN_ROOM: u32 = 32;
/// How far the way up may be from a frame's before it is turned anew:
/// the sine of 0.8 degrees, times 2^32 (two 65536-long ways crossed).
const UP_TOLERANCE: i64 = 60_000_000;
/// While a frame is turned anew, the one shown may be this far from the
/// way up and is moved along still: the sine of 8 degrees, times 2^32.
const UP_LOOSE: i64 = 597_000_000;
/// Standing still, the drive is looked at every this many refreshes: a
/// start is seen within a fifteenth of a second at 60 Hz.
const STILL_EVERY: u32 = 4;
/// A frame is turned for the way up this many milliseconds on: what
/// turning one takes on the board, and the refresh it waits for.
const SOON_MS: u64 = 60;

/// A heading-up frame for a panel with the marker drawn in (no plane
/// for it), as the viewer turns it, for the pictures made without a
/// display (`crate::offscreen`).
pub(crate) struct UpFrame {
    /// The frame's size.
    pub size: (u32, u32),
    /// Where the panel's window sits on it as drawn.
    pub window: (u32, u32),
    /// The anchor: where the view's point goes.
    pub anchor: (i64, i64),
    /// The first row drawn.
    pub top: u32,
}

impl UpFrame {
    pub(crate) fn of(panel: (u32, u32)) -> Self {
        let size = (panel.0 + 2 * UP_SIDE, panel.1 + UP_ROOM);
        let window = (UP_SIDE, size.1 - panel.1 - UP_BACK);
        Self {
            size,
            window,
            anchor: anchor_on(panel, window),
            top: window.1,
        }
    }
}

/// The anchor on a frame whose window is at `window`.
fn anchor_on(panel: (u32, u32), window: (u32, u32)) -> (i64, i64) {
    let a = panel_anchor(panel);
    (a.0 + i64::from(window.0), a.1 + i64::from(window.1))
}

fn panel_anchor(panel: (u32, u32)) -> (i64, i64) {
    (
        i64::from(panel.0 * UP_ANCHOR.0 / 100),
        i64::from(panel.1 * UP_ANCHOR.1 / 100),
    )
}

/// The way up, 65536 long.
pub(crate) fn unit_up(up: (i32, i32)) -> (i64, i64) {
    let len = f64::from(up.0).hypot(f64::from(up.1)).max(1.0);
    (
        (f64::from(up.0) / len * 65536.0) as i64,
        (f64::from(up.1) / len * 65536.0) as i64,
    )
}

/// A world coordinate (pixels at `WORLD_Z`) in 1/65536 pixels of `zoom`.
fn fine(zoom: u8, v: i64) -> i64 {
    let s = i32::from(WORLD_Z - zoom.min(WORLD_Z)) - 16;
    if s >= 0 { v >> s } else { v << -s }
}

/// What a heading-up frame holds: the map at `zoom` turned so that `h`
/// (65536 long) is up, the point `p` (1/65536 pixels) at `anchor` (its
/// pixels), drawn from row `top` down.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UpHeld {
    zoom: u8,
    p: (i64, i64),
    h: (i64, i64),
    anchor: (i64, i64),
    top: u32,
    progress: Option<Progress>,
    /// Turned at a fraction of the resolution (1 whole, 2 half, 4 a
    /// quarter): one or two zooms further out, for the zoom past them,
    /// shown scaled up by the display (while steering, as it is quick).
    div: u32,
    /// Its colour is coarse (`Turning::SoftColour`): shown while steering
    /// only, as a reduced frame is.
    rough: bool,
}

impl UpHeld {
    /// The zoom this frame stands in for on the panel.
    fn for_zoom(&self) -> u8 {
        self.zoom + self.div.trailing_zeros() as u8
    }
}

impl UpHeld {
    /// One pixel of the frame right, and down, on the map (1/65536 px).
    fn across(&self) -> (i64, i64) {
        (-self.h.1, self.h.0)
    }

    fn down(&self) -> (i64, i64) {
        (-self.h.0, -self.h.1)
    }

    /// A world point on the frame, in 1/16 pixels: from the anchor by its
    /// distance along each way. In i64: 2^16 by 2^16 a pixel, and a route
    /// would have to run a million pixels away to overflow.
    fn sixteenth(&self, (x, y): (i64, i64)) -> (i64, i64) {
        let (dx, dy) = (fine(self.zoom, x) - self.p.0, fine(self.zoom, y) - self.p.1);
        let (a, d) = (self.across(), self.down());
        (
            self.anchor.0 * 16 + ((dx * a.0 + dy * a.1) >> 28),
            self.anchor.1 * 16 + ((dx * d.0 + dy * d.1) >> 28),
        )
    }

    /// A heading on the map (x right, y down) as it lies on the frame.
    fn turn(&self, (mx, my): (i64, i64)) -> (i64, i64) {
        let (a, d) = (self.across(), self.down());
        ((mx * a.0 + my * a.1) >> 16, (mx * d.0 + my * d.1) >> 16)
    }

    /// Where the panel's window for `view`, `h` up, sits on this frame
    /// (`size`): when the frame is turned near enough that way and the
    /// window lies inside what it has drawn.
    pub(crate) fn window(
        &self,
        view: &View,
        h: (i64, i64),
        size: (u32, u32),
        panel: (u32, u32),
    ) -> Option<(u32, u32)> {
        self.window_within(view, h, size, panel, UP_TOLERANCE)
    }

    /// How far its way up is from `h`: the sine of the angle, times 2^32;
    /// None when it is a right angle or more.
    fn off(&self, h: (i64, i64)) -> Option<i64> {
        let cross = self.h.0 * h.1 - self.h.1 * h.0;
        let dot = self.h.0 * h.0 + self.h.1 * h.1;
        (dot > 0).then_some(cross.abs())
    }

    /// As `window`, for a frame turned up to `tolerance` from `h`.
    fn window_within(
        &self,
        view: &View,
        h: (i64, i64),
        size: (u32, u32),
        panel: (u32, u32),
        tolerance: i64,
    ) -> Option<(u32, u32)> {
        if view.zoom != self.zoom || self.off(h).is_none_or(|o| o > tolerance) {
            return None;
        }
        let c = self.sixteenth((view.x, view.y));
        let a = panel_anchor(panel);
        let x = ((c.0 + 8) >> 4) - a.0;
        let y = ((c.1 + 8) >> 4) - a.1;
        let fits = x >= 0
            && y >= i64::from(self.top)
            && x + i64::from(panel.0) <= i64::from(size.0)
            && y + i64::from(panel.1) <= i64::from(size.1);
        fits.then_some((x as u32, y as u32))
    }
}

/// A canvas to draw on: turned in its buffer where the display's
/// screens are.
fn surface(c: &mut Canvas) -> Surface<'_> {
    let (pitch, chroma, size) = (c.pitch(), c.chroma_offset(), (c.width(), c.height()));
    let turn = c.rotation();
    Surface {
        pixels: c.pixels(),
        pitch,
        chroma,
        size,
        turn,
        whole: size,
    }
}

/// A heading-up frame of `view` on `out`, rows `top` (made even) down:
/// the tiles turned so that `h` points up, the view's point at `anchor`;
/// then the route, the names over it, and the marker (if it is to be
/// drawn in), turned the same way. What the frame then holds.
///
/// All of it as the user sees the frame. Where it lies turned in its
/// buffer (`Surface::turn`, a panel on its side) the buffer's rows are
/// made as they lie, in the one pass: a pixel right in the buffer is a
/// pixel up or down to the user, so the step along a buffer row is the
/// frame's step down or up, and the tiles are sampled along that; the
/// same samples as the upright frame's, each where the turn puts it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_up(
    tiles: &mut Tiles,
    names: Option<&mut Names>,
    out: &mut Surface<'_>,
    view: &View,
    h: (i64, i64),
    marker: Option<Marker>,
    route: Option<DrawnRoute<'_>>,
    cameras: Option<&[(i64, i64)]>,
    progress: Option<Progress>,
    anchor: (i64, i64),
    top: u32,
    sides: u32,
    shrink: i64,
    colour: nv12::Colour,
    cost: &mut UpCost,
) -> UpHeld {
    let size = out.size;
    let (pitch, chroma) = (out.pitch, out.chroma);
    let top = top & !1;
    let held = UpHeld {
        zoom: view.zoom,
        p: (fine(view.zoom, view.x), fine(view.zoom, view.y)),
        h,
        anchor,
        top,
        progress,
        div: 1,
        rough: colour == nv12::Colour::Coarse,
    };
    let (p, across, down) = (held.p, held.across(), held.down());
    // The drawn part's corners on the map, for the tiles under them.
    let corner = |u: i64, v: i64| {
        (
            p.0 + (u - anchor.0) * across.0 + (v - anchor.1) * down.0,
            p.1 + (u - anchor.0) * across.1 + (v - anchor.1) * down.1,
        )
    };
    // `sides` columns at each side are left as they are (even, for the
    // chroma): while steering, the window alone, for a quicker frame.
    let sides = (sides & !1).min(size.0 / 4);
    let (l, r) = (i64::from(sides), i64::from(size.0 - sides));
    let (ht, t) = (i64::from(size.1), i64::from(top));
    let corners = [corner(l, t), corner(r, t), corner(l, ht), corner(r, ht)];
    let tile = TILE << 16;
    let xs = corners.iter().map(|c| c.0);
    let ys = corners.iter().map(|c| c.1);
    let tx0 = xs.clone().min().unwrap_or(0).div_euclid(tile);
    let tx1 = xs.max().unwrap_or(0).div_euclid(tile);
    let ty0 = ys.clone().min().unwrap_or(0).div_euclid(tile);
    let ty1 = ys.max().unwrap_or(0).div_euclid(tile);
    let (cols, rows) = ((tx1 - tx0 + 1) as usize, (ty1 - ty0 + 1) as usize);
    {
        // The part drawn as it lies in the buffer, the anchor's pixel
        // there, and the map's steps along the buffer's rows and down
        // them: the frame's own, or turned with it.
        let (bl, bt, br, bb) = out.edges((l, t, r, ht));
        let b_anchor = out.pixel(anchor);
        let (b_across, b_down) = match out.turn {
            Rotate::None => (across, down),
            Rotate::Right => ((-down.0, -down.1), across),
            Rotate::Left => (down, (-across.0, -across.1)),
        };
        let clock = Instant::now();
        let swaps = tiles.swaps;
        let grid = tiles.grid_for(view.zoom, (tx0, ty0), cols, rows, b_across);
        cost.swapped = u32::from(grid.swapped);
        cost.tiles = clock.elapsed();
        let clock = Instant::now();
        let origin = (p.0 - tx0 * tile, p.1 - ty0 * tile);
        // From the part's first row: its luma, and its chroma's place
        // from there.
        let skip = bt as usize * pitch + bl as usize;
        nv12::rotate_with(
            &grid,
            &mut out.pixels[skip..],
            pitch,
            chroma - (bt as usize / 2) * pitch,
            ((br - bl) as u32, (bb - bt) as u32),
            origin,
            (b_anchor.0 - bl, b_anchor.1 - bt),
            b_across,
            b_down,
            colour,
            out.turn,
        );
        cost.rotate = clock.elapsed();
        cost.swaps = tiles.swaps - swaps;
    }
    let drawing = Instant::now();
    if let Some(line) = route {
        let points: Vec<(i64, i64)> = line.points.iter().map(|&q| held.sixteenth(q)).collect();
        let split = progress.map(|q| (line.step(q.step), held.sixteenth(q.at)));
        draw_split(out, (l, t, r, ht), &points, split, shrink);
    }
    // The part drawn, on the map, in world pixels.
    let area = {
        let s = i32::from(WORLD_Z - view.zoom.min(WORLD_Z)) - 16;
        let world = |v: i64| if s >= 0 { v << s } else { v >> -s };
        let xs = corners.iter().map(|c| c.0);
        let ys = corners.iter().map(|c| c.1);
        (
            world(xs.clone().min().unwrap_or(0)),
            world(ys.clone().min().unwrap_or(0)),
            world(xs.max().unwrap_or(0)),
            world(ys.max().unwrap_or(0)),
        )
    };
    if let Some(n) = names {
        n.draw(
            out,
            (l, t, r, ht),
            view.zoom,
            area,
            tiles.night(),
            |q| held.sixteenth(q),
            |m| held.turn(m),
        );
    }
    if let Some(c) = cameras {
        signs(out, (l, t, r, ht), view.zoom, area, c, |q| {
            held.sixteenth(q)
        });
    }
    match marker {
        Some(Marker::Dot(x, y)) => {
            let at = held.sixteenth((x, y));
            nv12::marker_on(out, (at.0 >> 4, at.1 >> 4), None);
        }
        Some(Marker::Arrow(x, y, m)) => {
            let at = held.sixteenth((x, y));
            let turned = held.turn((i64::from(m.0), i64::from(m.1)));
            nv12::marker_on(
                out,
                (at.0 >> 4, at.1 >> 4),
                Some((turned.0 as i32, turned.1 as i32)),
            );
        }
        None => {}
    }
    cost.draw = drawing.elapsed();
    held
}

/// The route on a canvas, only inside `clip` (its pixels), grey up to
/// `progress`.
fn draw_route(
    out: &mut Surface<'_>,
    layout: &Layout,
    clip: (i64, i64, i64, i64),
    line: DrawnRoute<'_>,
    progress: Option<Progress>,
) {
    let points: Vec<(i64, i64)> = line.points.iter().map(|&p| layout.sixteenth(p)).collect();
    let split = progress.map(|p| (line.step(p.step), layout.sixteenth(p.at)));
    draw_split(out, clip, &points, split, 1);
}

/// The route's points (1/16 px of the picture), grey behind the split:
/// the points before `step`, then `at`. Only inside `clip`. The line is
/// drawn where it lies in the buffer, along the buffer's rows: its
/// points and the clip put there first.
fn draw_split(
    out: &mut Surface<'_>,
    clip: (i64, i64, i64, i64),
    points: &[(i64, i64)],
    split: Option<(usize, (i64, i64))>,
    shrink: i64,
) {
    let (size, clip) = (out.bounds(), out.edges(clip));
    let turned: Vec<(i64, i64)>;
    let points = if out.turn.turned() {
        turned = points.iter().map(|&p| out.point(p)).collect();
        &turned[..]
    } else {
        points
    };
    let split = split.map(|(step, at)| (step, out.point(at)));
    let (dst, pitch, chroma) = (&mut *out.pixels, out.pitch, out.chroma);
    match split {
        Some((step, at)) if 0 < step && step < points.len() => {
            let mut behind = points[..step].to_vec();
            behind.push(at);
            let mut ahead = vec![at];
            ahead.extend_from_slice(&points[step..]);
            nv12::route_behind_by(dst, pitch, chroma, size, clip, &behind, shrink);
            nv12::route_by(dst, pitch, chroma, size, clip, &ahead, shrink);
        }
        _ => nv12::route_by(dst, pitch, chroma, size, clip, points, shrink),
    }
}

/// The names on a north-up canvas of `layout`, only inside `clip` (its
/// pixels), along the ways they have on the map.
pub(crate) fn draw_names(
    names: &mut Names,
    out: &mut Surface<'_>,
    layout: &Layout,
    clip: (i64, i64, i64, i64),
    night: bool,
) {
    let s = WORLD_Z - layout.zoom.min(WORLD_Z);
    let world = |px: i64, tile: i64| (px + tile * TILE) << s;
    let area = (
        world(clip.0, layout.tx),
        world(clip.1, layout.ty),
        world(clip.2, layout.tx),
        world(clip.3, layout.ty),
    );
    names.draw(
        out,
        clip,
        layout.zoom,
        area,
        night,
        |p| layout.sixteenth(p),
        |m| m,
    );
}

/// The speed cameras on a north-up canvas of `layout`, only inside `clip`
/// (its pixels).
fn draw_cameras(
    out: &mut Surface<'_>,
    layout: &Layout,
    clip: (i64, i64, i64, i64),
    cameras: &[(i64, i64)],
) {
    let s = WORLD_Z - layout.zoom.min(WORLD_Z);
    let world = |px: i64, tile: i64| (px + tile * TILE) << s;
    let area = (
        world(clip.0, layout.tx),
        world(clip.1, layout.ty),
        world(clip.2, layout.tx),
        world(clip.3, layout.ty),
    );
    signs(out, clip, layout.zoom, area, cameras, |p| {
        layout.sixteenth(p)
    });
}

/// The speed cameras within `area` (world pixels, widened by a sign's
/// reach) as signs, each where `place` puts it (1/16 px), inside `clip`;
/// none further out than [`CAMERA_ZOOM`].
fn signs(
    out: &mut Surface<'_>,
    clip: (i64, i64, i64, i64),
    zoom: u8,
    area: (i64, i64, i64, i64),
    cameras: &[(i64, i64)],
    place: impl Fn((i64, i64)) -> (i64, i64),
) {
    if zoom < CAMERA_ZOOM {
        return;
    }
    let reach = nv12::SIGN_REACH << (WORLD_Z - zoom.min(WORLD_Z));
    let (x0, y0, x1, y1) = (
        area.0 - reach,
        area.1 - reach,
        area.2 + reach,
        area.3 + reach,
    );
    let first = cameras.partition_point(|c| c.0 < x0);
    for &c in cameras[first..].iter().take_while(|c| c.0 <= x1) {
        if c.1 < y0 || c.1 > y1 {
            continue;
        }
        let at = place(c);
        let (bounds, edges) = (out.bounds(), out.edges(clip));
        let at = out.pixel((at.0 >> 4, at.1 >> 4));
        nv12::camera_sign(
            out.pixels, out.pitch, out.chroma, bounds, edges, at, out.turn,
        );
    }
}

/// The part of a canvas a marker covers, in its pixels: left, top, right,
/// bottom.
fn marker_rect(layout: &Layout, marker: Marker) -> (i64, i64, i64, i64) {
    let (Marker::Dot(x, y) | Marker::Arrow(x, y, _)) = marker;
    let (cx, cy) = layout.pixel((x, y));
    let r = nv12::MARKER_REACH;
    (cx - r, cy - r, cx + r, cy + r)
}

/// Compose `layout` into a canvas that is neither on scanout nor just
/// replaced, with the route, the names and the marker at `position`, and
/// say which; None when there is none such.
#[allow(clippy::too_many_arguments)]
fn compose_free(
    tiles: &mut Tiles,
    names: Option<&mut Names>,
    canvases: &mut [Canvas],
    held: &mut [Option<Held>],
    recent: &[Option<usize>; 2],
    layout: &Layout,
    position: Option<Marker>,
    route: Option<DrawnRoute<'_>>,
    cameras: Option<&[(i64, i64)]>,
    progress: Option<Progress>,
) -> Option<usize> {
    let index = (0..canvases.len()).find(|i| !recent.contains(&Some(*i)))?;
    held[index] = None;
    let out = &mut surface(&mut canvases[index]);
    render_north(
        tiles, names, out, layout, position, route, cameras, progress,
    );
    held[index] = Some(Held {
        layout: *layout,
        marker: position,
        progress,
    });
    Some(index)
}

/// A north-up canvas of `layout` on `out`, which is its size: the tiles,
/// then the route, the names, the speed cameras and the marker over them.
/// Where the canvas lies turned in its buffer (a panel on its side) each
/// is put where it lies there: the tiles are kept turned, so a tile's row
/// is still a copy. What the tiles alone took.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_north(
    tiles: &mut Tiles,
    names: Option<&mut Names>,
    out: &mut Surface<'_>,
    layout: &Layout,
    position: Option<Marker>,
    route: Option<DrawnRoute<'_>>,
    cameras: Option<&[(i64, i64)]>,
    progress: Option<Progress>,
) -> Duration {
    let size = out.size;
    let whole = (0, 0, i64::from(size.0), i64::from(size.1));
    let started = Instant::now();
    tiles.compose(layout, out.pixels, out.pitch, out.chroma);
    let composed = started.elapsed();
    if let Some(line) = route {
        draw_route(out, layout, whole, line, progress);
    }
    if let Some(n) = names {
        draw_names(n, out, layout, whole, tiles.night());
    }
    if let Some(c) = cameras {
        draw_cameras(out, layout, whole, c);
    }
    draw_marker(out, layout, position);
    composed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spin_test_turns_the_map_round_and_back() {
        let mut spin = Spin {
            rates: vec![90.0, 45.0],
            pass: 0,
            began: None,
        };
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // North up at first; clockwise on the panel is the way up going
        // left: a quarter turn on, west is up.
        let (up, soon, dps, lap) = spin.step(at(0), Duration::from_millis(1000));
        assert_eq!((up, lap), ((0, -65536), None));
        assert!(soon.0 < -65000 && soon.1.abs() < 100, "{soon:?}");
        assert_eq!(dps, -90.0);
        // The whole turn done: the pass is named, and it turns back.
        let (up, _, dps, lap) = spin.step(at(4000), Duration::ZERO);
        assert_eq!(lap.as_deref(), Some("spin clockwise at 90 deg/s"));
        assert_eq!((up, dps), ((0, -65536), 90.0));
        let (up, ..) = spin.step(at(5000), Duration::ZERO);
        assert!(up.0 > 65000 && up.1.abs() < 100, "east up: {up:?}");
        // Then the next rate, clockwise again.
        let (_, _, dps, lap) = spin.step(at(8000), Duration::ZERO);
        assert_eq!(lap.as_deref(), Some("spin counter-clockwise at 90 deg/s"));
        assert_eq!(dps, -45.0);
    }

    #[test]
    fn one_set_at_a_time_is_made_before_the_other_is_let_go() {
        use Set::{North, Up};
        use SetStep::{Free, Make, Stay};
        // As asked, the other not held: nothing to do.
        assert_eq!(
            set_step(North, true, false, Some(North), true),
            (Stay, North)
        );
        assert_eq!(set_step(Up, false, true, Some(Up), true), (Stay, Up));
        // Heading up asked for: the frames made while the canvases are
        // whole, the canvas shown left on the panel until a frame has
        // replaced it, and only then let go.
        assert_eq!(
            set_step(Up, true, false, Some(North), true),
            (Make(Up), North)
        );
        assert_eq!(set_step(Up, true, true, Some(North), true), (Stay, Up));
        assert_eq!(set_step(Up, true, true, Some(Up), true), (Free(North), Up));
        // And back.
        assert_eq!(
            set_step(North, false, true, Some(Up), true),
            (Make(North), Up)
        );
        assert_eq!(set_step(North, true, true, Some(Up), true), (Stay, North));
        assert_eq!(
            set_step(North, true, true, Some(North), true),
            (Free(Up), North)
        );
        // No set may be made now (one refused of late, or one not freed
        // yet): the map stays on the set there is.
        assert_eq!(set_step(Up, true, false, Some(North), false), (Stay, North));
        assert_eq!(set_step(North, false, true, Some(Up), false), (Stay, Up));
        // North up asked for again before a frame was shown: the frames,
        // never on the panel, go.
        assert_eq!(
            set_step(North, true, true, Some(North), true),
            (Free(Up), North)
        );
        // Nothing on the panel yet: the set not asked for goes at once.
        assert_eq!(set_step(Up, true, true, None, true), (Free(North), Up));
    }

    /// The viewer's sets as `set_step` moves them, without a display:
    /// what is held, what is on the panel and what was let go.
    struct Sets {
        north: bool,
        up: bool,
        on_panel: Option<Set>,
        /// Making a set is refused.
        refuse: bool,
        made: u32,
    }

    impl Sets {
        /// One pass of the viewer's loop with `asked`: the step taken,
        /// then a picture of the set drawn shown. The set drawn.
        fn pass(&mut self, asked: Set) -> Set {
            let (step, mut drawn) = set_step(asked, self.north, self.up, self.on_panel, true);
            match step {
                SetStep::Stay => {}
                SetStep::Make(set) => {
                    if !self.refuse {
                        match set {
                            Set::North => self.north = true,
                            Set::Up => self.up = true,
                        }
                        self.made += 1;
                        drawn = set;
                    }
                }
                SetStep::Free(set) => {
                    assert_ne!(self.on_panel, Some(set), "the set on the panel is let go");
                    match set {
                        Set::North => self.north = false,
                        Set::Up => self.up = false,
                    }
                }
            }
            let held = match drawn {
                Set::North => self.north,
                Set::Up => self.up,
            };
            assert!(held, "drawn from a set that is not held");
            self.on_panel = Some(drawn);
            drawn
        }
    }

    #[test]
    fn the_sets_change_over_a_drive_and_stay_when_one_is_refused() {
        use Set::{North, Up};
        let mut s = Sets {
            north: true,
            up: false,
            on_panel: None,
            refuse: false,
            made: 0,
        };
        assert_eq!(s.pass(North), North);
        // A drive starts: the first pass makes the frames and shows one,
        // the second lets the canvases go.
        assert_eq!(s.pass(Up), Up);
        assert!(s.north && s.up, "both held until a frame is shown");
        assert_eq!(s.pass(Up), Up);
        assert!(!s.north && s.up);
        for _ in 0..10 {
            assert_eq!(s.pass(Up), Up);
        }
        assert_eq!(s.made, 1, "made once for the drive");
        // The user pans: north up again, the frames go a pass later.
        assert_eq!(s.pass(North), North);
        assert!(s.north && s.up);
        assert_eq!(s.pass(North), North);
        assert!(s.north && !s.up);
        // No memory for the frames: north up, whatever is asked.
        s.refuse = true;
        for _ in 0..5 {
            assert_eq!(s.pass(Up), North);
            assert!(s.north && !s.up);
        }
        // Then there is.
        s.refuse = false;
        assert_eq!(s.pass(Up), Up);
        assert_eq!(s.pass(Up), Up);
        assert!(!s.north && s.up);
        // No memory to have the canvases back: the frames keep showing.
        s.refuse = true;
        for _ in 0..5 {
            assert_eq!(s.pass(North), Up);
            assert!(!s.north && s.up);
        }
        s.refuse = false;
        assert_eq!(s.pass(North), North);
        assert_eq!(s.pass(North), North);
        assert!(s.north && !s.up);
        // To and fro at every pass: never without a set, never the one
        // on the panel let go (`pass` asserts both).
        for i in 0..40 {
            s.refuse = i % 7 == 3;
            s.pass(if i % 3 == 0 { Up } else { North });
            assert!(s.north || s.up);
        }
    }

    #[test]
    fn a_set_let_go_is_freed_later_and_one_refused_tried_again() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut one = OneSet {
            asked: None,
            leaving: Vec::new(),
            free_at: t0,
            retry_at: None,
        };
        // North up on the canvases: nothing to do, nothing to wake for.
        assert!(!one.due(true, false, Some(Set::North), at(0)));
        assert_eq!(one.wake_at(at(0)), None);
        // Heading up asked for: the frames are to be made.
        one.asked = Some((1, 0));
        assert!(one.due(true, false, Some(Set::North), at(0)));
        // Refused: not due again until it may be tried, and woken then.
        one.retry_at = Some(at(0) + SET_RETRY);
        assert!(!one.due(true, false, Some(Set::North), at(100)));
        assert_eq!(one.wake_at(at(100)), Some(at(0) + SET_RETRY));
        assert!(one.due(true, false, Some(Set::North), at(0) + SET_RETRY));
        assert_eq!(one.wake_at(at(0) + SET_RETRY), None);
        // Made, a frame not yet shown: the canvases stay; shown, they go.
        one.retry_at = None;
        assert!(!one.due(true, true, Some(Set::North), at(200)));
        assert!(one.due(true, true, Some(Set::Up), at(200)));
    }

    #[test]
    fn fewer_tiles_are_decoded_ahead_where_memory_is_short() {
        let dir = crate::tests::temp("ahead-small");
        std::fs::write(dir.join("map.toml"), crate::tests::META).unwrap();
        let tiles = Tiles::new(TileSet::open(&dir).unwrap(), None, None);
        let view = |x: i64| View {
            zoom: 16,
            x,
            y: 300_000_000,
        };
        let east = |x: i64| Some(Marker::Arrow(x, 300_000_000, (1024, 0)));
        let taken = |p: &mut Prefetch| std::iter::from_fn(|| p.next(&tiles)).count();
        // As ever: every tile planned.
        let mut all = Prefetch::default();
        all.plan(&view(200_000_000), None, None, east(200_000_000), 18);
        let planned = all.keys.len();
        assert!(planned > 2 * SMALL_AHEAD, "{planned} planned");
        assert_eq!(taken(&mut all), planned);
        // Short of memory: the nearest few of them, for each plan.
        let mut few = Prefetch {
            most: SMALL_AHEAD,
            ..Prefetch::default()
        };
        few.plan(&view(200_000_000), None, None, east(200_000_000), 18);
        let first: Vec<_> = few.keys[..SMALL_AHEAD].to_vec();
        let mut got = Vec::new();
        while let Some(k) = few.next(&tiles) {
            got.push(k);
        }
        assert_eq!(got, first);
        assert!(few.keys.is_empty());
        few.plan(&view(201_000_000), None, None, east(201_000_000), 18);
        assert_eq!(taken(&mut few), SMALL_AHEAD);
    }

    const PANEL: (u32, u32) = (800, 480);
    const SIZE: (u32, u32) = (PANEL.0 + 2 * UP_SIDE, PANEL.1 + UP_ROOM);
    const WINDOW: (u32, u32) = (UP_SIDE, SIZE.1 - PANEL.1 - UP_BACK);

    fn frame(view: &View, h: (i64, i64), top: u32) -> UpHeld {
        UpHeld {
            zoom: view.zoom,
            p: (fine(view.zoom, view.x), fine(view.zoom, view.y)),
            h,
            anchor: anchor_on(PANEL, WINDOW),
            top,
            progress: None,
            div: 1,
            rough: false,
        }
    }

    /// A drive straight on at `kmh`, the marker drawn into the frames (no
    /// plane for it), on the 1160 x 600 the map has of a 1600 x 600 panel:
    /// each frame turned for the view at its start and shown `ms` later,
    /// when the view has moved on. How many of `frames` are shown;
    /// `as_drawn` false: as it was before, only those that hold the view
    /// as it is by then.
    fn shown_on_a_drive(zoom: u8, kmh: f64, ms: f64, frames: u32, as_drawn: bool) -> u32 {
        let panel = (1160, 600);
        let frame = UpFrame::of(panel);
        // Northwards in Luxembourg: up the frame.
        let h = unit_up((0, -1));
        let start = crate::view::world_from_degrees(49.6116, 6.13).unwrap();
        let px = kmh / 3.6 * ms / 1000.0 / crate::track::metres_per_px(start.1);
        let at = |n: u32| View {
            zoom,
            x: start.0,
            y: start.1 - (f64::from(n) * px) as i64,
        };
        (0..frames)
            .filter(|&n| {
                let was = at(n);
                let drawn = UpHeld {
                    zoom,
                    p: (fine(zoom, was.x), fine(zoom, was.y)),
                    h,
                    anchor: frame.anchor,
                    top: frame.top,
                    progress: None,
                    div: 1,
                    rough: false,
                };
                let now = (at(n + 1), h);
                place_drawn(&drawn, now, (was, h), as_drawn, frame.size, panel).is_some()
            })
            .count() as u32
    }

    #[test]
    fn a_frame_with_the_marker_drawn_in_is_shown_though_the_drive_moved_on() {
        // What went wrong on a unit without a plane for the marker: the
        // frame has no road ahead of its window, so once the drive moved
        // a pixel of the zoom while a frame was turned (27 ms there; at
        // 50 km/h a quarter of a pixel at zoom 16, one at zoom 18) the
        // frame no longer held the view, was thrown away and the next
        // turned, for as long as the drive kept its speed.
        let panel = (1160, 600);
        let frame = UpFrame::of(panel);
        let h = unit_up((0, -1));
        let view = View {
            zoom: 18,
            x: 140_000_000 << 2,
            y: 90_000_000 << 2,
        };
        let drawn = UpHeld {
            zoom: 18,
            p: (fine(18, view.x), fine(18, view.y)),
            h,
            anchor: frame.anchor,
            top: frame.top,
            progress: None,
            div: 1,
            rough: false,
        };
        let s = WORLD_Z - 18;
        let on = View {
            y: view.y - (1 << s),
            ..view
        };
        assert_eq!(place_up(&drawn, &on, h, frame.size, panel, UP_LOOSE), None);
        // With the marker on its plane that stays so: another is turned.
        assert_eq!(
            place_drawn(&drawn, (on, h), (view, h), false, frame.size, panel),
            None
        );
        // Drawn in: shown as it was drawn, the window where it was.
        let (now, src) = place_drawn(&drawn, (on, h), (view, h), true, frame.size, panel).unwrap();
        assert!(!now);
        assert_eq!(
            src,
            [
                frame.window.0 as f32,
                frame.window.1 as f32,
                panel.0 as f32,
                panel.1 as f32
            ]
        );
        // A view it still holds (not moved, or moved back a little) is
        // shown as it is now.
        let back = View {
            y: view.y + (3 << s),
            ..view
        };
        let (now, _) = place_drawn(&drawn, (back, h), (view, h), true, frame.size, panel).unwrap();
        assert!(now);
        // Along a drive every frame is shown, at the set's last zoom and
        // one and two past it, slow and fast.
        for zoom in [16, 17, 18] {
            for kmh in [0.0, 5.0, 50.0, 130.0] {
                assert_eq!(
                    shown_on_a_drive(zoom, kmh, 27.0, 400, true),
                    400,
                    "zoom {zoom} at {kmh} km/h"
                );
            }
        }
        // As it was: most frames shown at zoom 16, next to none at 18.
        let before = |zoom| shown_on_a_drive(zoom, 50.0, 27.0, 400, false);
        assert!(before(16) > 200, "{} at zoom 16", before(16));
        assert!(before(18) < 40, "{} at zoom 18", before(18));
    }

    /// `view` moved `dx`, `dy` pixels of its zoom.
    fn moved(view: &View, dx: i64, dy: i64) -> View {
        let s = WORLD_Z - view.zoom;
        View {
            zoom: view.zoom,
            x: view.x + (dx << s),
            y: view.y + (dy << s),
        }
    }

    fn turned(degrees: f64) -> (i64, i64) {
        let r = degrees.to_radians();
        ((r.sin() * 65536.0) as i64, (-r.cos() * 65536.0) as i64)
    }

    /// Luxembourg City.
    const AT: View = View {
        zoom: 17,
        x: 555_154_349,
        y: 365_948_927,
    };

    #[test]
    fn a_frame_shows_its_own_view_where_it_was_drawn() {
        let f = frame(&AT, turned(0.0), 0);
        assert_eq!(f.window(&AT, turned(0.0), SIZE, PANEL), Some(WINDOW));
        let c = f.sixteenth((AT.x, AT.y));
        assert_eq!((c.0 >> 4, c.1 >> 4), anchor_on(PANEL, WINDOW));
    }

    #[test]
    fn driving_on_moves_the_window_up_the_frame_until_it_runs_out() {
        // Heading east, east is up the frame.
        let east = turned(90.0);
        let f = frame(&AT, east, 0);
        let on = moved(&AT, 50, 0);
        assert_eq!(
            f.window(&on, east, SIZE, PANEL),
            Some((WINDOW.0, WINDOW.1 - 50))
        );
        // A pixel to the side moves it across by one.
        let aside = moved(&AT, 50, 1);
        assert_eq!(
            f.window(&aside, east, SIZE, PANEL),
            Some((WINDOW.0 + 1, WINDOW.1 - 50))
        );
        // Past the room ahead: a new frame.
        let far = moved(&AT, i64::from(WINDOW.1) + 2, 0);
        assert_eq!(f.window(&far, east, SIZE, PANEL), None);
        // Nor above the rows drawn.
        let partly = frame(&AT, east, WINDOW.1 - UP_TURN_ROOM);
        let past = moved(&AT, i64::from(UP_TURN_ROOM) + 2, 0);
        assert_eq!(partly.window(&past, east, SIZE, PANEL), None);
    }

    #[test]
    fn turned_further_than_the_tolerance_is_a_new_frame() {
        let f = frame(&AT, turned(30.0), 0);
        assert!(f.window(&AT, turned(30.5), SIZE, PANEL).is_some());
        assert!(f.window(&AT, turned(29.5), SIZE, PANEL).is_some());
        assert_eq!(f.window(&AT, turned(31.0), SIZE, PANEL), None);
        assert_eq!(f.window(&AT, turned(210.0), SIZE, PANEL), None);
        // Another zoom never shows on it.
        let out = View { zoom: 16, ..AT };
        assert_eq!(f.window(&out, turned(30.0), SIZE, PANEL), None);
    }

    #[test]
    fn a_half_frame_serves_the_zoom_past_its_own_at_half_the_size() {
        let (hs, hp) = (shrunk(SIZE, 2), shrunk(PANEL, 2));
        let window = (UP_SIDE / 2, hs.1 - hp.1 - UP_BACK / 2);
        let out = View { zoom: 16, ..AT };
        let f = UpHeld {
            div: 2,
            anchor: anchor_on(hp, window),
            ..frame(&out, turned(0.0), 0)
        };
        // For zoom 17 (the view's), half the panel at the window.
        let src = place_up(&f, &AT, turned(0.0), SIZE, PANEL, UP_TOLERANCE).unwrap();
        assert_eq!(
            src,
            [window.0 as f32, window.1 as f32, hp.0 as f32, hp.1 as f32]
        );
        // Not for its own zoom, nor two past it.
        assert!(place_up(&f, &out, turned(0.0), SIZE, PANEL, UP_TOLERANCE).is_none());
        let far = View { zoom: 18, ..AT };
        assert!(place_up(&f, &far, turned(0.0), SIZE, PANEL, UP_TOLERANCE).is_none());
        // A whole frame: the panel's size.
        let whole = frame(&AT, turned(0.0), 0);
        let src = place_up(&whole, &AT, turned(0.0), SIZE, PANEL, UP_TOLERANCE).unwrap();
        assert_eq!(src[2..], [800.0, 480.0]);
    }

    #[test]
    fn scaling_keeps_the_view_s_point_where_it_is_on_the_panel() {
        let a = panel_anchor(PANEL);
        let src = [10.0, 20.0, 800.0, 480.0];
        let twice = scaled_src(src, 2.0, PANEL);
        assert_eq!(twice[2..], [400.0, 240.0]);
        // The point under the anchor is the same frame pixel before and
        // after: the source's left edge plus the anchor's share of it.
        let under = |s: [f32; 4]| {
            (
                s[0] + a.0 as f32 * s[2] / 800.0,
                s[1] + a.1 as f32 * s[3] / 480.0,
            )
        };
        assert_eq!(under(src), under(twice));
        assert_eq!(scaled_src(src, 1.0, PANEL), src);
    }

    #[test]
    fn tiles_are_planned_along_the_route_nearest_first() {
        // East along a row of zoom-16 tiles (3,906 px at zoom 22 each
        // tile at that zoom... a tile of zoom 16 is 64 x 256 world px).
        let tile = TILE << (WORLD_Z - 16);
        let y = AT.y;
        let x0 = AT.x - AT.x % tile;
        let m_px = crate::track::metres_per_px(y);
        // Points every 50 m for 3 km.
        let path: Vec<(i64, i64)> = (0..60)
            .map(|i| (x0 + (50.0 * i as f64 / m_px) as i64, y))
            .collect();
        let keys = plan_tiles(&path, 16, 18);
        assert!(!keys.is_empty() && keys.len() <= PREFETCH_MAX);
        // The drive's own tile first, at the zoom shown.
        assert_eq!(keys[0], (16, x0 / tile, y / tile));
        // The zoom a level closer is planned near, not far.
        let far_closer = keys
            .iter()
            .any(|k| k.0 == 17 && k.1 > (x0 + (600.0 / m_px) as i64) / (tile / 2));
        assert!(!far_closer, "{keys:?}");
        assert!(keys.iter().any(|k| k.0 == 17));
        // Nothing beyond 1.5 km at the zoom shown.
        let reach = (x0 + (1500.0 / m_px) as i64) / tile + 1;
        assert!(keys.iter().all(|k| k.0 != 16 || k.1 <= reach), "{keys:?}");
        // No duplicates.
        let mut sorted = keys.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), keys.len());
    }

    #[test]
    fn a_heading_turns_with_the_frame() {
        let f = frame(&AT, turned(90.0), 0);
        // East is up; south is right.
        assert_eq!(f.turn((65536, 0)), (0, -65536));
        assert_eq!(f.turn((0, 65536)), (65536, 0));
    }
}
