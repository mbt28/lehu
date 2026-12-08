// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The decode thread: access units off the queue, pictures onto the plane.
//!
//! One decoder per session, built when the phone's video starts and stopped
//! when it ends or the camera needs the memory: its cedrus pool (about 19 of
//! the 24 MB of CMA) exists only while it runs. `stop` joins the thread,
//! which releases every held picture, closes the decoder and drops the
//! display's cached framebuffers, in that order, so the pool goes back to
//! CMA whole; the next `start` allocates it fresh. Nothing here flushes the
//! codec (see the crate's documentation for why that cannot work).

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lehu_core::clock;
use lehu_core::queue::Queue;
use lehu_core::rotate::Rotate;

use crate::turn::Turner;
use lehu_drm::{Crop, Display, Frame};

use crate::annexb;
use crate::ffi::{Raw, Slots};
use crate::present::{Counts, Presenter};
use crate::probe::Codec;
use crate::resync::{End, Gate, Resync};
use crate::stats::Reporter;
use crate::unit::{AccessUnit, PADDING};

/// Refusals in a row before the decoder gives up: about a second of frames,
/// long enough to ride out a corrupt packet or a start before the first
/// keyframe, short enough to catch a stream the hardware cannot handle (the
/// kernel accepts the format and still has no block for the profile).
const MAX_CONSECUTIVE_FAILURES: u32 = 30;
/// Picture-less units (parameter sets) held for the next picture; a stream
/// that never sends one cannot grow it past this.
const MAX_PREFIX_BYTES: usize = 64 * 1024;
/// What a unit keeps resident while it waits to be reused: an ordinary
/// frame's worth; the rest of a keyframe's pages go back.
const KEEP_RESIDENT: usize = 64 * 1024;
/// With nothing pending the thread sleeps on the queue this long at a time,
/// so a stop is noticed even if the close were missed.
const IDLE_WAIT: Duration = Duration::from_secs(1);
/// With a picture pending the thread wakes this often to offer it again,
/// a safety net under the main loop's `on_flip`: a flip event the loop was
/// late to drain must not leave the last frame of a burst stuck.
const PENDING_WAIT: Duration = Duration::from_millis(50);
/// How long, and how often, a picture's decoding waits for the screen
/// (`wait_for_the_screen`): a frame at 50 Hz and a bit.
const SCREEN_WAIT: Duration = Duration::from_millis(3);
const SCREEN_WAIT_MAX: Duration = Duration::from_millis(24);
/// How many decodes back the quickest is looked for.
const RECENT: usize = 4;
/// A session's first pictures, waited for in full: a second of them.
const START_PICTURES: u32 = 30;
/// Behind, a picture's decoding and its wait for the screen together get
/// this long: the 30 pictures a second the streams send. A picture that
/// decodes in a third of it is still waited for in full, so a burst
/// does not grow its pool.
const DRAIN_BUDGET: Duration = Duration::from_millis(33);

#[derive(Debug)]
pub enum Error {
    /// The board has no hardware decoder for the codec.
    NoHardware(Codec),
    /// ffmpeg could not open the decoder; the text is its message.
    Open(Codec, String),
    Spawn(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoHardware(c) => write!(f, "no hardware decoder for {c}"),
            Error::Open(c, why) => write!(f, "cannot open the {c} decoder: {why}"),
            Error::Spawn(e) => write!(f, "cannot start the decode thread: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A request for a keyframe, answered by the protocol (CarPlay's
/// forceKeyFrame). Called on the decode thread; it must only queue a
/// command.
pub type KeyframeRequest = Box<dyn Fn() + Send + Sync>;

/// How the decoder is set up.
#[derive(Default)]
pub struct Options {
    /// `AV_CODEC_FLAG_LOW_DELAY` (`decode.low-delay`).
    pub low_delay: bool,
    /// `AV_CODEC_FLAG2_FAST` (`decode.fast`).
    pub fast: bool,
    /// How to ask the phone for a keyframe. With it, a dropped frame holds
    /// the picture until a keyframe or 300 ms; without it the decoder
    /// decodes through the gap (Android Auto restarts its stream instead).
    pub keyframe: Option<KeyframeRequest>,
    /// Where consumed units go back to, cleared, for the protocol to fill
    /// again; without it they are freed. Full: the unit is freed.
    pub recycle: Option<Arc<Queue<AccessUnit>>>,
    /// The shown pictures kept from the decoder, 2 or 3
    /// (`decode.held-pictures`).
    pub held: usize,
    /// Show only this part of each picture (Android Auto's content area
    /// on a panel of another shape); None: all of it.
    pub content: Option<Content>,
    /// `SCHED_FIFO` at this priority for the decode thread and the thread
    /// that turns its pictures, when the kernel allows it; None: normal.
    /// On one core a large picture otherwise waits several times for the
    /// program's other threads and takes 30 ms and more.
    pub priority: Option<i32>,
}

/// A part of the pictures of a stream, as the phone sends them (upright).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Content {
    /// The pictures' size: one of another size is shown whole.
    pub picture: (u32, u32),
    /// The part to show, within `picture`.
    pub rect: Crop,
}

impl Content {
    /// The part's place in a decoded frame's buffer. The decoder hands the
    /// picture upright, or, for screens turned on the panel, turned with
    /// them (`rotate`, as cedrus turns it): then the frame's visible part
    /// is the picture's size with its sides swapped, and the part lies
    /// turned inside it. A frame that is neither is left as it is.
    pub fn crop(&self, frame: &Frame, rotate: Rotate) -> Crop {
        let v = frame.visible();
        let (w, h) = self.picture;
        let r = self.rect;
        if r.x.saturating_add(r.width) > w || r.y.saturating_add(r.height) > h {
            return v;
        }
        let (x, y, width, height) = if (v.width, v.height) == (w, h) {
            (r.x, r.y, r.width, r.height)
        } else if (v.width, v.height) == (h, w) {
            match rotate {
                // A quarter clockwise: the picture's top is the right edge.
                Rotate::Right => (h - (r.y + r.height), r.x, r.height, r.width),
                // A quarter the other way: its top is the left edge.
                Rotate::Left => (r.y, w - (r.x + r.width), r.height, r.width),
                Rotate::None => return v,
            }
        } else {
            return v;
        };
        Crop {
            x: v.x + x,
            y: v.y + y,
            width,
            height,
        }
    }
}

/// Counts since `start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub input: u32,
    pub decoded: u32,
    pub shown: u32,
    pub superseded: u32,
    /// Units the input queue dropped while this decoder ran.
    pub dropped: u32,
}

struct Shared {
    display: Arc<Display>,
    input: Arc<Queue<AccessUnit>>,
    presenter: Mutex<Presenter>,
    counts: Counts,
    active: AtomicBool,
    failed: AtomicBool,
    input_count: AtomicU32,
    /// Bytes of the units taken, wrapping: the video's bitrate.
    input_bytes: AtomicU32,
    decoded: AtomicU32,
    dropped: AtomicU32,
}

impl Shared {
    fn presenter(&self) -> MutexGuard<'_, Presenter> {
        self.presenter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running decoder. Drop or `stop` it to end the session's video.
pub struct Decoder {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Decoder {
    /// Open the hardware decoder for `codec` and start the thread that feeds
    /// it from `input` and shows its pictures on `display`. Fails when there
    /// is no hardware for the codec or ffmpeg cannot open it; nothing is
    /// left behind then.
    pub fn start(
        codec: Codec,
        display: Arc<Display>,
        input: Arc<Queue<AccessUnit>>,
        options: Options,
    ) -> Result<Decoder, Error> {
        if !crate::probe::hw_available(codec) {
            return Err(Error::NoHardware(codec));
        }
        // A panel on its side, with a rotation unit beside the decoder:
        // the decoder is asked for its pictures as the stream has them,
        // and the unit turns them. That needs the flip's own word (one
        // held picture), as the turned pictures are two.
        let turner = if options.held == 1 {
            Turner::open(display.rotation(), options.content.map(|c| c.picture))
        } else {
            None
        };
        let raw = Raw::open(
            codec.is_hevc(),
            options.low_delay,
            options.fast,
            turner.is_some(),
        )
        .map_err(|why| Error::Open(codec, why))?;
        log::info!(
            "video: {} on v4l2-request ready{}",
            raw.name(),
            if options.keyframe.is_some() {
                ", keyframes on request"
            } else {
                ""
            }
        );
        input.reopen();
        let shared = Arc::new(Shared {
            display,
            input,
            presenter: Mutex::new(Presenter::holding(options.held)),
            counts: Counts::default(),
            active: AtomicBool::new(true),
            failed: AtomicBool::new(false),
            input_count: AtomicU32::new(0),
            input_bytes: AtomicU32::new(0),
            decoded: AtomicU32::new(0),
            dropped: AtomicU32::new(0),
        });
        // Holding one shown picture, the decode thread has to know the
        // moment a flip is done without the main loop's help.
        if options.held == 1 {
            shared.display.want_flip_fences();
        }
        let worker = Worker {
            shared: Arc::clone(&shared),
            raw,
            turner,
            turning: None,
            turn_decided: false,
            hevc: codec.is_hevc(),
            keyframe: options.keyframe,
            recycle: options.recycle,
            content: options.content,
            priority: options.priority,
            // Counted from here, so frames dropped before the first pop
            // (the queue fills while the decoder opens) also resync.
            seen_drops: shared.input.drops(),
            prefix: Vec::with_capacity(MAX_PREFIX_BYTES + PADDING),
            resync: Resync::default(),
            reporter: Reporter::new(clock::now_ms()),
            shown_at_line: 0,
            superseded_at_line: 0,
            failures: 0,
            refs_said: false,
            wait_for_screen: options.held == 1,
            decodes: VecDeque::with_capacity(RECENT),
            pictures: 0,
            held_most: 0,
        };
        let thread = std::thread::Builder::new()
            .name("video-decode".into())
            .spawn(move || worker.run())
            .map_err(|e| {
                // The worker (and its decoder) died with the closure.
                shared.display.flush_video();
                Error::Spawn(e)
            })?;
        Ok(Decoder {
            shared,
            thread: Some(thread),
        })
    }

    /// Stop the thread and give the pool back to CMA. Returns once the
    /// thread has joined: the display's cache is flushed by then.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// A flip completed (the main loop drained `Display::handle_events`):
    /// the moment to offer a pending picture again. Cheap when nothing is
    /// pending.
    pub fn on_flip(&self) {
        let mut p = self.shared.presenter();
        // Under the presenter's lock no picture is being shown: if every
        // flip is done, the last one shown is the one on the panel.
        if crate::present::Screen::settled(&*self.shared.display) {
            p.flipped(None);
        }
        if p.has_pending() {
            p.retry(&*self.shared.display, None, &self.shared.counts);
        }
    }

    /// Whether a picture waits for the plane.
    pub fn has_pending(&self) -> bool {
        self.shared.presenter().has_pending()
    }

    /// The decoder gave up: it refused a run of packets. Nothing will show
    /// until it is stopped and started again (with another codec, say).
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Relaxed)
    }

    /// The thread is still consuming the queue. False once it gave up
    /// (`failed`) or found the queue closed by someone else; `stop` is still
    /// what returns the pool.
    pub fn running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn stats(&self) -> Stats {
        let s = &self.shared;
        Stats {
            input: s.input_count.load(Ordering::Relaxed),
            decoded: s.decoded.load(Ordering::Relaxed),
            shown: s.counts.shown.load(Ordering::Relaxed),
            superseded: s.counts.superseded.load(Ordering::Relaxed),
            dropped: s.dropped.load(Ordering::Relaxed),
        }
    }

    /// Bytes of video taken so far, wrapping.
    pub fn input_bytes(&self) -> u32 {
        self.shared.input_bytes.load(Ordering::Relaxed)
    }

    fn shutdown(&mut self) {
        self.shared.active.store(false, Ordering::Release);
        // Wakes the thread out of its wait; pushes still land meanwhile.
        self.shared.input.close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The decode thread's own state.
struct Worker {
    shared: Arc<Shared>,
    raw: Raw,
    /// The rotation unit, until the first picture says who turns.
    turner: Option<Turner>,
    /// The thread that turns the pictures and shows them, once the first
    /// picture came unturned.
    turning: Option<Turning>,
    /// The first picture has said whether the decoder turned it itself.
    turn_decided: bool,
    hevc: bool,
    keyframe: Option<KeyframeRequest>,
    recycle: Option<Arc<Queue<AccessUnit>>>,
    priority: Option<i32>,
    content: Option<Content>,
    seen_drops: u32,
    /// Parameter sets waiting to go in front of the next picture, then that
    /// picture behind them: one access unit, as the stream would carry it.
    prefix: Vec<u8>,
    resync: Resync,
    reporter: Reporter,
    /// The shared counters as of the last stats line: the window shows the
    /// difference, since the presenter counts on another thread.
    shown_at_line: u32,
    superseded_at_line: u32,
    failures: u32,
    /// The stream's reference count has been logged.
    refs_said: bool,
    /// Holding one shown picture: decoding waits for the screen's flips.
    wait_for_screen: bool,
    /// How long the last few pictures took to decode.
    decodes: VecDeque<Duration>,
    /// Access units decoded this session.
    pictures: u32,
    /// The most pictures held when a decode started.
    held_most: usize,
}

impl Worker {
    fn active(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }

    fn run(mut self) {
        if let Some(priority) = self.priority {
            let param = libc::sched_param {
                sched_priority: priority,
            };
            // SAFETY: plain call on this thread's own handle; a refusal (no
            // RLIMIT_RTPRIO) leaves it as it was.
            let err = unsafe {
                libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param)
            };
            if err == 0 {
                log::debug!("video: decode thread SCHED_FIFO {priority}");
            } else {
                log::info!("video: no realtime priority for the decode thread (rtprio limit)");
            }
        }
        self.run_loop();
        // Teardown, in this order: the held pictures first, so the context
        // can free its pool; then the display's framebuffers, whose GEM
        // handles would otherwise keep the freed pool's memory pinned (a
        // CMA leak per rebuild, and this board's CMA fits one pool).
        // The turning thread gives its own back as it ends.
        let turner = match self.turning.take() {
            Some(turning) => {
                let turner = turning.stop();
                self.raw.release(TURNING_SLOT);
                turner
            }
            None => self.turner.take(),
        };
        {
            let mut p = self.shared.presenter();
            p.release_all(&mut self.raw);
        }
        let Worker { shared, raw, .. } = self;
        raw.close();
        shared.display.flush_video();
        // After the display let go of them: the turned pictures' memory.
        drop(turner);
        // Nothing consumes the queue any more: the protocol must not wait on it.
        shared.input.close();
        let stats = Stats {
            input: shared.input_count.load(Ordering::Relaxed),
            decoded: shared.decoded.load(Ordering::Relaxed),
            shown: shared.counts.shown.load(Ordering::Relaxed),
            superseded: shared.counts.superseded.load(Ordering::Relaxed),
            dropped: shared.dropped.load(Ordering::Relaxed),
        };
        log::info!(
            "video: decoder stopped after {} in, {} decoded, {} shown",
            stats.input,
            stats.decoded,
            stats.shown
        );
    }

    fn run_loop(&mut self) {
        loop {
            // With a turning thread the screen is that thread's.
            let pending = self.turning.is_none() && self.shared.presenter().has_pending();
            let wait = if pending { PENDING_WAIT } else { IDLE_WAIT };
            let unit = self.shared.input.pop_wait(wait);
            if !self.active() {
                if let Some(u) = unit {
                    self.recycle(u);
                }
                return;
            }
            // Closed by someone else (the session ended under us): nothing
            // more will come, and waiting on a closed queue would spin.
            if unit.is_none() && self.shared.input.is_closed() {
                log::info!("video: the input queue was closed; stopping the decoder");
                return;
            }
            if self.turning.is_none() {
                let mut p = self.shared.presenter();
                if pending {
                    p.retry(
                        &*self.shared.display,
                        Some(&mut self.raw),
                        &self.shared.counts,
                    );
                }
                // Slots a main-thread retry freed go back now.
                p.settle(&mut self.raw);
            }
            let shown = self.shared.counts.shown.load(Ordering::Relaxed);
            let superseded = self.shared.counts.superseded.load(Ordering::Relaxed);
            self.reporter.window.shown = shown.wrapping_sub(self.shown_at_line);
            self.reporter.window.superseded = superseded.wrapping_sub(self.superseded_at_line);
            if let Some(line) = self.reporter.tick(clock::now_ms()) {
                self.shown_at_line = shown;
                self.superseded_at_line = superseded;
                log::info!("{line}");
            }
            let Some(unit) = unit else { continue };
            // The one just taken counts towards the depth seen.
            let depth = self.shared.input.len().saturating_add(1);
            self.reporter.window.depth_max = self.reporter.window.depth_max.max(depth as u32);
            self.reporter.window.depth_sum += depth as u32;
            self.reporter.window.input += 1;
            self.shared.input_count.fetch_add(1, Ordering::Relaxed);
            self.shared
                .input_bytes
                .fetch_add(unit.len() as u32, Ordering::Relaxed);
            let gave_up = !self.handle(unit);
            if gave_up {
                self.shared.failed.store(true, Ordering::Relaxed);
                return;
            }
        }
    }

    /// One unit. False when the decoder gave up.
    fn handle(&mut self, mut unit: AccessUnit) -> bool {
        let now = clock::now_ms();
        let drops = self.shared.input.drops();
        if drops != self.seen_drops {
            let n = drops.wrapping_sub(self.seen_drops);
            self.seen_drops = drops;
            self.reporter.window.dropped += n;
            self.shared.dropped.fetch_add(n, Ordering::Relaxed);
            if let Some(ask) = &self.keyframe {
                let was = self.resync.active();
                if self.resync.on_drop(now) {
                    ask();
                }
                if !was {
                    log::warn!(
                        "video: fell behind ({n} dropped); holding the picture until a keyframe"
                    );
                }
            }
        }
        if self.resync.active() {
            let mut kinds = annexb::kinds(unit.data(), self.hevc);
            kinds.keyframe |= unit.keyframe;
            kinds.params |= unit.config;
            let (gate, end) = self.resync.gate(now, kinds);
            match end {
                Some(End::Keyframe { waited_ms }) => {
                    log::info!("video: resynced at a keyframe after {waited_ms} ms");
                }
                Some(End::Timeout { waited_ms }) => {
                    log::warn!(
                        "video: no keyframe within {waited_ms} ms; decoding through the gap"
                    );
                }
                None => {}
            }
            if gate == Gate::Skip {
                self.recycle(unit);
                return true;
            }
        }

        // Parameter sets alone hold no picture, which the parser and the
        // decoder both reject ("missing picture in access unit"): kept and
        // fed in front of the next picture.
        if !annexb::has_picture(unit.data(), self.hevc) {
            if self.prefix.len() + unit.len() <= MAX_PREFIX_BYTES {
                self.prefix.extend_from_slice(unit.data());
            }
            self.recycle(unit);
            return true;
        }

        let waiting = Instant::now();
        self.wait_for_the_screen();
        // The most held when a decode starts, each time it grows: what
        // the pool's size comes from.
        let (held, pending, leaving) = self.shared.presenter().holding_now();
        if held > self.held_most {
            self.held_most = held;
            log::info!(
                "video: a picture is decoded with {held} held (waiting for the plane: {pending}, for its flip: {leaving}; {} queued, waited {} ms)",
                self.shared.input.len(),
                waiting.elapsed().as_millis()
            );
        }
        let ok = if self.prefix.is_empty() {
            let data = unit.padded();
            self.decode(data)
        } else {
            // Grows only for a picture larger than the room reserved, once.
            self.prefix.extend_from_slice(unit.data());
            let len = self.prefix.len();
            self.prefix.resize(len + PADDING, 0);
            let prefix = std::mem::take(&mut self.prefix);
            let ok = self.decode(&prefix[..len]);
            self.prefix = prefix;
            self.prefix.clear();
            ok
        };
        self.recycle(unit);
        ok
    }

    /// Before a picture is decoded, holding one shown picture: while the
    /// flip of the last one shown is not done, or a picture waits for the
    /// plane, the next takes a buffer the pool may not have yet, and a
    /// pool never gives one back before the session ends. That flip is at
    /// most a frame away, and it is waited for.
    ///
    /// A picture waiting for the plane waits for the flip of the one
    /// shown before it, which was asked for before this picture was
    /// decoded: little is left of that frame, and it is always waited
    /// out. That alone keeps the pool at the references and two, without
    /// a word from the display: the plane taking the picture says the
    /// flip is done.
    ///
    /// The flip of the last picture shown started after its decode, so
    /// waiting it out makes a picture cost its decode and up to a frame.
    /// With no picture waiting to be decoded that is time to spare, and
    /// the pool stays at the references and one. With pictures waiting,
    /// only what a decode leaves of `DRAIN_BUDGET` is spent on it,
    /// so a decoder that is behind still catches up (a large picture
    /// takes most of a frame to decode: waiting out the flip after each
    /// would leave it behind for good).
    fn wait_for_the_screen(&mut self) {
        // Turned by the rotation unit, a picture's decoding takes nothing
        // from the screen: the wait is the turning thread's.
        if !self.wait_for_screen || self.turning.is_some() {
            return;
        }
        let mut limit = self.screen_limit();
        let started = Instant::now();
        loop {
            if !make_room(&self.shared, &mut self.raw) {
                return;
            }
            if self.shared.presenter().has_pending() {
                limit = SCREEN_WAIT_MAX;
            }
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(SCREEN_WAIT.min(left));
        }
    }

    /// How long the screen is waited for now.
    fn screen_limit(&self) -> Duration {
        let behind = !self.shared.input.is_empty();
        // What a decode takes: the quickest of the last few, so that one
        // slow picture does not read as a stream too large to wait for.
        // A session's first pictures are waited for in full: they come in
        // a burst and decode slowly while the session starts, and that
        // burst is where a pool grows.
        let quickest = self.decodes.iter().copied().min();
        match quickest {
            Some(d) if behind && self.pictures >= START_PICTURES => {
                DRAIN_BUDGET.saturating_sub(d).min(SCREEN_WAIT_MAX)
            }
            _ => SCREEN_WAIT_MAX,
        }
    }

    /// Feed one padded access unit. False when the decoder gave up.
    fn decode(&mut self, data: &[u8]) -> bool {
        let shared = Arc::clone(&self.shared);
        let started = Instant::now();
        let before = Usage::now();
        let mut slow = None;
        let mut window = self.reporter.window;
        let content = self.content;
        let limit = self.screen_limit();
        let turner = &mut self.turner;
        let turning = &mut self.turning;
        let turn_decided = &mut self.turn_decided;
        let mut took = None;
        let mut on_picture = |frame: &Frame, slots: &mut dyn Slots| {
            let decoded_in = started.elapsed();
            took = Some(decoded_in);
            if decoded_in >= SLOW_DECODE {
                slow = Some(Usage::now());
            }
            let us = u32::try_from(decoded_in.as_micros()).unwrap_or(u32::MAX);
            window.decoded(us);
            shared.decoded.fetch_add(1, Ordering::Relaxed);
            let mut frame = *frame;
            if !std::mem::replace(turn_decided, true)
                && let Some(t) = turner.take()
            {
                // A decoder that was not told, or does not listen, turns
                // its pictures itself: they come taller than wide.
                let v = frame.visible();
                let unturned = match &content {
                    Some(c) => (v.width, v.height) == c.picture,
                    None => v.width >= v.height,
                };
                if unturned {
                    match Turning::start(Arc::clone(&shared), t, content) {
                        Ok(t) => *turning = Some(t),
                        Err(e) => log::error!("video: no thread to turn the pictures: {e}"),
                    }
                } else {
                    log::info!("video: the decoder turns its pictures itself");
                }
            }
            let Some(t) = turning.as_mut() else {
                if let Some(c) = &content {
                    frame.crop = c.crop(&frame, shared.display.rotation());
                }
                shared
                    .presenter()
                    .present(frame, &*shared.display, slots, &shared.counts);
                return;
            };
            // The picture before this one is turned by now, all but
            // always: its turn began a decode ago. This one is kept as
            // the decoder has it while the unit reads it, and the
            // decoder goes on to the next meanwhile.
            if let Some((waited, turned)) = t.collect() {
                window.turned(waited, turned);
            }
            slots.hold(TURNING_SLOT);
            t.turn(frame, limit);
        };
        let result = self.raw.push(data, &mut on_picture);
        if let (Some(after), Some(took)) = (slow, took) {
            let key = data
                .windows(5)
                .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5);
            log::info!(
                "[Cedrus] slow decode {} ms: this thread ran {:.1} ms, all of LEHU's {:.1} ms, \
                 gave the CPU up {} times, lost it {} times; {} bytes{}",
                took.as_millis(),
                (after.thread - before.thread) as f64 / 1e6,
                (after.process - before.process) as f64 / 1e6,
                after.voluntary - before.voluntary,
                after.involuntary - before.involuntary,
                data.len(),
                if key { ", key picture" } else { "" }
            );
        }
        self.pictures = self.pictures.saturating_add(1);
        if self.decodes.len() == RECENT {
            self.decodes.pop_front();
        }
        self.decodes
            .push_back(took.unwrap_or_else(|| started.elapsed()));
        self.reporter.window = window;
        match result {
            Ok(n) => {
                if n > 0 && !std::mem::replace(&mut self.refs_said, true) {
                    // What the decoder's pool has to hold besides the
                    // pictures on their way to the screen.
                    log::info!(
                        "video: the stream keeps {} reference pictures",
                        self.raw.refs()
                    );
                }
                self.failures = 0;
                true
            }
            Err(code) => {
                self.failures += 1;
                // A run of refusals is a stream without a keyframe (the
                // phone carried its encoder on from an earlier session):
                // ask for one, and again while the run lasts.
                if let Some(ask) = &self.keyframe
                    && (self.failures == 3 || self.failures.is_multiple_of(10))
                {
                    ask();
                }
                if self.failures == 1 || self.failures.is_multiple_of(10) {
                    log::warn!(
                        "video: the decoder refused {} units in a row ({})",
                        self.failures,
                        Raw::error_text(code)
                    );
                }
                if self.failures >= MAX_CONSECUTIVE_FAILURES {
                    log::error!(
                        "video: {} consecutive decode failures; giving up on this decoder",
                        self.failures
                    );
                    return false;
                }
                true
            }
        }
    }

    fn recycle(&self, mut unit: AccessUnit) {
        if let Some(q) = &self.recycle {
            unit.clear();
            // A unit waiting to be reused keeps the pages of an ordinary
            // frame, not those of the biggest keyframe it carried.
            unit.release_pages(KEEP_RESIDENT);
            q.push_discard(unit);
        }
    }
}

/// The decoder's slot that keeps the picture the unit is turning.
const TURNING_SLOT: usize = 0;
/// How long a picture's turn is waited for at the next picture: longer
/// than the turning thread waits for the screen and the unit together.
const COLLECT_WAIT: Duration = Duration::from_millis(300);

/// The thread that turns the decoder's pictures and shows them, one at a
/// time, while the decoder decodes the next: the rotation unit and the
/// decoder are two machines. The turned pictures and the presenter's
/// slots, which name them, are this thread's alone.
struct Turning {
    jobs: mpsc::Sender<(Frame, Duration)>,
    /// A picture's turn is over: what it waited for the screen and what
    /// the turn took, in microseconds, when it was turned.
    done: mpsc::Receiver<Option<(u32, u32)>>,
    thread: JoinHandle<Turner>,
    /// A picture is with the thread.
    out: bool,
}

impl Turning {
    fn start(shared: Arc<Shared>, turner: Turner, content: Option<Content>) -> io::Result<Turning> {
        let (jobs, jobs_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("video-turn".into())
            .spawn(move || turn_pictures(&shared, turner, content, &jobs_rx, &done_tx))?;
        Ok(Turning {
            jobs,
            done,
            thread,
            out: false,
        })
    }

    /// Hand a picture over. It must stay as it is until `collect`.
    fn turn(&mut self, frame: Frame, limit: Duration) {
        self.out = self.jobs.send((frame, limit)).is_ok();
    }

    /// Wait out the turn of the picture handed over, if one is out.
    fn collect(&mut self) -> Option<(u32, u32)> {
        if !std::mem::replace(&mut self.out, false) {
            return None;
        }
        self.done.recv_timeout(COLLECT_WAIT).ok().flatten()
    }

    /// End the thread: it gives the presenter's pictures back and hands
    /// the unit over, to be closed after the display's framebuffers.
    fn stop(self) -> Option<Turner> {
        drop(self.jobs);
        self.thread.join().ok()
    }
}

fn turn_pictures(
    shared: &Shared,
    mut turner: Turner,
    content: Option<Content>,
    jobs: &mpsc::Receiver<(Frame, Duration)>,
    done: &mpsc::Sender<Option<(u32, u32)>>,
) -> Turner {
    let mut failed = false;
    loop {
        let owes = shared.presenter().owes_a_flip();
        let wait = if owes { PENDING_WAIT } else { IDLE_WAIT };
        match jobs.recv_timeout(wait) {
            Ok((frame, limit)) => {
                let times = turn_one(shared, &mut turner, content.as_ref(), frame, limit);
                if let Err(e) = &times
                    && !std::mem::replace(&mut failed, true)
                {
                    log::warn!("video: a picture could not be turned: {e}");
                }
                let _ = done.send(times.ok().flatten());
            }
            // Nothing to turn: what the screen is done with comes back.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                make_room(shared, &mut turner);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    shared.presenter().release_all(&mut turner);
    turner
}

/// Turn one picture and show it. Ok(None) when the screen had no turned
/// picture free for it in time: it is not shown, which costs the decoder
/// nothing, its own copy being the reference.
fn turn_one(
    shared: &Shared,
    t: &mut Turner,
    content: Option<&Content>,
    frame: Frame,
    limit: Duration,
) -> io::Result<Option<(u32, u32)>> {
    // A turned picture is free once the flip away from it is done: at
    // most a frame, waited for as far as the stream leaves time.
    let waiting = Instant::now();
    loop {
        make_room(shared, &mut *t);
        if t.ready() {
            break;
        }
        let left = limit.saturating_sub(waiting.elapsed());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(SCREEN_WAIT.min(left));
    }
    let mut p = shared.presenter();
    if !t.ready() {
        // One waiting for the plane is older than this one.
        p.drop_pending(&mut *t, &shared.counts);
    }
    if !t.ready() {
        shared.counts.superseded.fetch_add(1, Ordering::Relaxed);
        return Ok(None);
    }
    let waited = waiting.elapsed();
    let turning = Instant::now();
    let mut turned = t.turn(&frame)?;
    let took = turning.elapsed();
    if let Some(c) = content {
        turned.crop = c.crop(&turned, shared.display.rotation());
    }
    p.present(turned, &*shared.display, &mut *t, &shared.counts);
    let us = |d: Duration| u32::try_from(d.as_micros()).unwrap_or(u32::MAX);
    Ok(Some((us(waited), us(took))))
}

/// Take what the screen is done with: the picture a finished flip
/// replaced, and the plane for a picture that waits for it. False when
/// the screen owes nothing more.
fn make_room(shared: &Shared, slots: &mut dyn Slots) -> bool {
    let mut p = shared.presenter();
    if crate::present::Screen::settled(&*shared.display) {
        p.flipped(Some(&mut *slots));
    }
    if p.has_pending() {
        p.retry(&*shared.display, Some(&mut *slots), &shared.counts);
    }
    p.settle(slots);
    p.owes_a_flip()
}

/// The decoder's slots outside a picture callback: only releases make
/// sense.
impl Slots for Raw {
    fn hold(&mut self, _slot: usize) {}
    fn release(&mut self, slot: usize) {
        Raw::release(self, slot);
    }
}

/// A decode this long is said in the log with where its time went.
const SLOW_DECODE: Duration = Duration::from_millis(25);

/// What the calling thread and the process have used so far.
#[derive(Clone, Copy)]
struct Usage {
    /// CPU time of this thread, ns.
    thread: u64,
    /// CPU time of the whole process, ns.
    process: u64,
    voluntary: i64,
    involuntary: i64,
}

impl Usage {
    fn now() -> Self {
        let clock = |id| {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: a plain clock read into a local.
            unsafe { libc::clock_gettime(id, &mut ts) };
            ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
        };
        // SAFETY: getrusage fills the zeroed struct it is given.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: as above; RUSAGE_THREAD is this thread's own.
        unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut ru) };
        Usage {
            thread: clock(libc::CLOCK_THREAD_CPUTIME_ID),
            process: clock(libc::CLOCK_PROCESS_CPUTIME_ID),
            voluntary: ru.ru_nvcsw as i64,
            involuntary: ru.ru_nivcsw as i64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, crop: Crop) -> Frame {
        Frame {
            fourcc: 0,
            width,
            height,
            planes: [lehu_drm::Plane::default(); lehu_drm::MAX_PLANES],
            plane_count: 1,
            modifier: 0,
            crop,
        }
    }

    #[test]
    fn the_content_area_is_found_in_an_upright_and_a_turned_picture() {
        let rect = |x, y, width, height| Crop {
            x,
            y,
            width,
            height,
        };
        // 1080p, its middle 720 rows: 1920x720 from row 180.
        let wide = Content {
            picture: (1920, 1080),
            rect: rect(0, 180, 1920, 720),
        };
        let upright = frame(1920, 1080, Crop::default());
        for rotate in [Rotate::None, Rotate::Right, Rotate::Left] {
            assert_eq!(wide.crop(&upright, rotate), rect(0, 180, 1920, 720));
        }
        // Turned by the decoder: a 1088x1920 buffer, the eight coded rows
        // on its left, the picture's top on the right.
        let turned = frame(1088, 1920, rect(8, 0, 1080, 1920));
        assert_eq!(wide.crop(&turned, Rotate::Right), rect(188, 0, 720, 1920));
        // A part off the centre says which way it is turned.
        let part = Content {
            picture: (1920, 1080),
            rect: rect(100, 180, 1700, 600),
        };
        assert_eq!(part.crop(&turned, Rotate::Right), rect(308, 100, 600, 1700));
        assert_eq!(part.crop(&turned, Rotate::Left), rect(188, 120, 600, 1700));
        // 720p and 480p turned, no padding.
        let c = Content {
            picture: (1280, 720),
            rect: rect(0, 120, 1280, 480),
        };
        assert_eq!(
            c.crop(&frame(720, 1280, rect(0, 0, 720, 1280)), Rotate::Right),
            rect(120, 0, 480, 1280)
        );
        // Sides swapped with screens that are not turned, a picture of
        // another size, a part beyond the picture: shown whole.
        assert_eq!(wide.crop(&turned, Rotate::None), turned.visible());
        let other = frame(1280, 720, Crop::default());
        assert_eq!(wide.crop(&other, Rotate::Right), other.visible());
        let beyond = Content {
            picture: (1920, 1080),
            rect: rect(0, 500, 1920, 720),
        };
        assert_eq!(beyond.crop(&upright, Rotate::None), upright.visible());
    }

    #[test]
    fn errors_say_what_happened() {
        assert_eq!(
            Error::NoHardware(Codec::Hevc).to_string(),
            "no hardware decoder for hevc"
        );
        assert!(
            Error::Open(Codec::H264, "x".into())
                .to_string()
                .contains("h264")
        );
    }

    #[test]
    fn a_decoder_is_sent_between_threads() {
        fn sendable<T: Send>() {}
        sendable::<Decoder>();
    }

    #[test]
    fn options_default_to_no_callbacks() {
        let o = Options::default();
        assert!(o.keyframe.is_none() && o.recycle.is_none());
        assert!(!o.low_delay && !o.fast);
    }
}
