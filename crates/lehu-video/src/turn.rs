// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! A decoded picture turned a quarter by the SoC's rotation unit (the
//! `sun8i-rotate` V4L2 mem2mem device), for a panel on its side.
//!
//! A decoder that turns its own pictures keeps each of them twice: the
//! turned one for the screen and an unturned one to predict from, and the
//! turned one lives as long as the stream refers to the other. Here the
//! decoder's pictures stay as the stream has them, the references and
//! nothing else, and the screen's are these: two buffers, the one on the
//! panel and the one that replaces it.
//!
//! The decoder's dma-buf goes in as it is (no copy), the turned buffers
//! are the device's own, exported once as dma-bufs for the display.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use lehu_core::rotate::Rotate;
use lehu_drm::{Crop, Frame, MAX_PLANES, Plane};

use crate::ffi::{SLOTS, Slots};

/// The driver's name in `VIDIOC_QUERYCAP`. The node's number is not fixed.
const DRIVER: &[u8] = b"sun8i-rotate";
/// The turned pictures kept: the one on the panel and the next.
pub const TURNED: usize = 2;
/// The decoder's pictures the unit knows at a time: each keeps its place
/// in the unit's queue, so its buffer is mapped for the unit once and
/// not at every turn (a mapping walks the whole picture's cache lines).
/// More than a stream's references and one; a ninth takes the
/// place of the one longest unused.
const SOURCES: u32 = 8;
/// A turn takes 2 to 4 ms; one that takes this long has failed.
const TURN_WAIT: Duration = Duration::from_millis(100);
/// How long after a failed set-up the next is tried.
const RETRY: Duration = Duration::from_secs(2);

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24
}
const NV12: u32 = fourcc(b'N', b'V', b'1', b'2');

// The asm-generic ioctl encoding, the numbers built from the structs'
// sizes (see probe.rs).
const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    (dir << 30 | (size as u32) << 16 | (b'V' as u32) << 8 | nr) as libc::c_ulong
}
const W: u32 = 1;
const R: u32 = 2;
const VIDIOC_QUERYCAP: libc::c_ulong = ioc(R, 0, size_of::<Capability>());
const VIDIOC_S_FMT: libc::c_ulong = ioc(R | W, 5, size_of::<Format>());
const VIDIOC_REQBUFS: libc::c_ulong = ioc(R | W, 8, size_of::<RequestBuffers>());
const VIDIOC_QBUF: libc::c_ulong = ioc(R | W, 15, size_of::<Buffer>());
const VIDIOC_EXPBUF: libc::c_ulong = ioc(R | W, 16, size_of::<ExportBuffer>());
const VIDIOC_DQBUF: libc::c_ulong = ioc(R | W, 17, size_of::<Buffer>());
const VIDIOC_STREAMON: libc::c_ulong = ioc(W, 18, size_of::<libc::c_int>());
const VIDIOC_STREAMOFF: libc::c_ulong = ioc(W, 19, size_of::<libc::c_int>());
const VIDIOC_S_CTRL: libc::c_ulong = ioc(R | W, 28, size_of::<Control>());

const CAPTURE: u32 = 1;
const OUTPUT: u32 = 2;
const MEMORY_MMAP: u32 = 1;
const MEMORY_DMABUF: u32 = 4;
const FIELD_NONE: u32 = 1;
const CID_ROTATE: u32 = 0x0098_0900 + 34;

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// `v4l2_pix_format`, the single-planar member of `v4l2_format`'s union.
#[repr(C)]
#[derive(Clone, Copy)]
struct Pix {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

/// `v4l2_format`: the union is 200 bytes and pointer-aligned.
#[repr(C)]
struct Format {
    kind: u32,
    fmt: FormatUnion,
}

#[repr(C)]
union FormatUnion {
    pix: Pix,
    raw: [usize; 200 / size_of::<usize>()],
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
struct Timecode {
    kind: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

/// `v4l2_buffer`. `m` is the union of an offset, a pointer and a dma-buf
/// fd: pointer-sized, the fd in its first four bytes on these little-endian
/// machines.
#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: Timecode,
    sequence: u32,
    memory: u32,
    m: usize,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
struct ExportBuffer {
    kind: u32,
    index: u32,
    plane: u32,
    flags: u32,
    fd: i32,
    reserved: [u32; 11],
}

#[repr(C)]
struct Control {
    id: u32,
    value: i32,
}

fn ioctl<T>(fd: &impl AsRawFd, request: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `arg` is the struct `request` was sized from, ours for
        // the length of the call.
        let r = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, std::ptr::from_mut(arg)) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn zeroed<T>() -> T {
    // SAFETY: only used for the plain-data ioctl structs above, for which
    // all zero is a valid value.
    unsafe { std::mem::zeroed() }
}

/// The rotation unit's node, when the kernel has one.
fn find() -> Option<File> {
    (0..16).find_map(|n| {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(format!("/dev/video{n}"))
            .ok()?;
        let mut cap: Capability = zeroed();
        ioctl(&file, VIDIOC_QUERYCAP, &mut cap).ok()?;
        let name = cap.driver.split(|&b| b == 0).next().unwrap_or(&[]);
        (name == DRIVER).then_some(file)
    })
}

/// What the unit is set up for: the decoder's layout in, the turned out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Layout {
    width: u32,
    /// The coded height: the rows down to the chroma plane.
    rows: u32,
    pitch: u32,
}

/// Where a visible part of a `rows`-high picture lies once the picture is
/// turned: a quarter clockwise its top is the right edge, the other way
/// the left.
fn turned_crop(v: Crop, width: u32, rows: u32, rotate: Rotate) -> Crop {
    match rotate {
        Rotate::Right => Crop {
            x: rows.saturating_sub(v.y + v.height),
            y: v.x,
            width: v.height,
            height: v.width,
        },
        Rotate::Left => Crop {
            x: v.y,
            y: width.saturating_sub(v.x + v.width),
            width: v.height,
            height: v.width,
        },
        Rotate::None => v,
    }
}

pub struct Turner {
    file: File,
    rotate: Rotate,
    layout: Option<Layout>,
    /// The turned buffers as dma-bufs, and the shape they share.
    turned: Vec<OwnedFd>,
    out: Pix,
    /// Which turned buffer a presenter's slot holds.
    slots: [Option<usize>; SLOTS],
    /// The buffer of the picture in hand, until a slot holds it.
    current: Option<usize>,
    /// The decoder's dma-bufs by their place in the unit's queue, and the
    /// place the next unknown one takes.
    sources: Vec<i32>,
    next_source: usize,
    /// When a set-up failed: it is not tried again at once.
    failed_at: Option<Instant>,
}

impl Turner {
    /// The rotation unit, for a panel turned `rotate`. None where there is
    /// no unit or nothing to turn.
    ///
    /// `picture` is the stream's size where it is known ahead: the turned
    /// pictures are then made here, before the decoder takes its own
    /// memory, since a session that is under way may have none left that
    /// is in one piece.
    pub fn open(rotate: Rotate, picture: Option<(u32, u32)>) -> Option<Self> {
        if rotate == Rotate::None {
            return None;
        }
        let mut turner = Turner {
            file: find()?,
            rotate,
            layout: None,
            turned: Vec::new(),
            out: zeroed(),
            slots: [None; SLOTS],
            current: None,
            sources: Vec::new(),
            next_source: 0,
            failed_at: None,
        };
        if let Some((width, height)) = picture {
            // The decoder's layout for a size: whole macroblocks, the
            // rows packed at the width.
            let layout = Layout {
                width,
                rows: height.next_multiple_of(16),
                pitch: width.next_multiple_of(16),
            };
            if let Err(e) = turner.setup(layout) {
                log::warn!("video: no turned pictures for {width}x{height} yet: {e}");
            }
        }
        Some(turner)
    }

    fn in_use(&self, buffer: usize) -> bool {
        self.current == Some(buffer) || self.slots.contains(&Some(buffer))
    }

    fn free_buffer(&self) -> Option<usize> {
        (0..self.turned.len()).find(|&b| !self.in_use(b))
    }

    /// Whether a picture can be turned now: a buffer is free, or none is
    /// made yet.
    pub fn ready(&self) -> bool {
        self.layout.is_none() || self.free_buffer().is_some()
    }

    /// The pictures a slot holds are no longer the screen's (the display's
    /// framebuffers are flushed): forget them all.
    pub fn forget(&mut self) {
        self.slots = [None; SLOTS];
        self.current = None;
    }

    fn stream(&self, on: bool) {
        for kind in [OUTPUT, CAPTURE] {
            let mut kind = kind as libc::c_int;
            let request = if on {
                VIDIOC_STREAMON
            } else {
                VIDIOC_STREAMOFF
            };
            if let Err(e) = ioctl(&self.file, request, &mut kind) {
                log::debug!("video: the rotation unit's stream {on}: {e}");
            }
        }
    }

    fn request(&self, kind: u32, memory: u32, count: u32) -> io::Result<u32> {
        let mut req: RequestBuffers = zeroed();
        req.count = count;
        req.kind = kind;
        req.memory = memory;
        ioctl(&self.file, VIDIOC_REQBUFS, &mut req)?;
        Ok(req.count)
    }

    fn teardown(&mut self) {
        if self.layout.take().is_none() {
            return;
        }
        self.stream(false);
        self.turned.clear();
        self.sources.clear();
        self.next_source = 0;
        let _ = self.request(OUTPUT, MEMORY_DMABUF, 0);
        let _ = self.request(CAPTURE, MEMORY_MMAP, 0);
        self.forget();
    }

    /// Set the unit up for pictures of this layout.
    fn setup(&mut self, layout: Layout) -> io::Result<()> {
        self.teardown();
        let mut f: Format = zeroed();
        f.kind = OUTPUT;
        f.fmt.pix = Pix {
            width: layout.width,
            height: layout.rows,
            pixelformat: NV12,
            field: FIELD_NONE,
            bytesperline: layout.pitch,
            ..zeroed()
        };
        ioctl(&self.file, VIDIOC_S_FMT, &mut f)?;
        // SAFETY: the single-planar member is the one this device fills.
        let got = unsafe { f.fmt.pix };
        if (got.width, got.height, got.pixelformat, got.bytesperline)
            != (layout.width, layout.rows, NV12, layout.pitch)
        {
            return Err(io::Error::other(format!(
                "the rotation unit takes {}x{} pitch {}, not the decoder's {}x{} pitch {}",
                got.width, got.height, got.bytesperline, layout.width, layout.rows, layout.pitch
            )));
        }
        let mut c = Control {
            id: CID_ROTATE,
            value: match self.rotate {
                Rotate::Left => 270,
                _ => 90,
            },
        };
        ioctl(&self.file, VIDIOC_S_CTRL, &mut c)?;
        let mut f: Format = zeroed();
        f.kind = CAPTURE;
        f.fmt.pix = Pix {
            width: layout.rows,
            height: layout.width,
            pixelformat: NV12,
            field: FIELD_NONE,
            ..zeroed()
        };
        ioctl(&self.file, VIDIOC_S_FMT, &mut f)?;
        // SAFETY: as above.
        let out = unsafe { f.fmt.pix };
        if (out.width, out.height, out.pixelformat) != (layout.rows, layout.width, NV12)
            || out.bytesperline < out.width
        {
            return Err(io::Error::other(format!(
                "the rotation unit gives {}x{} pitch {}, not {}x{}",
                out.width, out.height, out.bytesperline, layout.rows, layout.width
            )));
        }
        let places = self.request(OUTPUT, MEMORY_DMABUF, SOURCES)?;
        if places == 0 {
            return Err(io::Error::other("the rotation unit takes no picture"));
        }
        self.sources = vec![-1; places as usize];
        self.next_source = 0;
        let made = self.request(CAPTURE, MEMORY_MMAP, TURNED as u32)?;
        // Marked set up from here, so a failure below frees the buffers.
        self.layout = Some(layout);
        if (made as usize) < TURNED {
            self.teardown();
            return Err(io::Error::other("no memory for the turned pictures"));
        }
        for index in 0..TURNED as u32 {
            let mut e: ExportBuffer = zeroed();
            e.kind = CAPTURE;
            e.index = index;
            e.flags = (libc::O_CLOEXEC | libc::O_RDWR) as u32;
            if let Err(err) = ioctl(&self.file, VIDIOC_EXPBUF, &mut e) {
                self.teardown();
                return Err(err);
            }
            // SAFETY: the kernel just made this fd for us.
            self.turned.push(unsafe { OwnedFd::from_raw_fd(e.fd) });
        }
        self.out = out;
        self.stream(true);
        log::info!(
            "video: pictures are turned by the rotation unit, {}x{} to {}x{}, {} kept",
            layout.width,
            layout.rows,
            out.width,
            out.height,
            TURNED
        );
        Ok(())
    }

    /// The place of a decoder's dma-buf in the unit's queue: its own from
    /// the last time, or the next in turn.
    fn place_of(&mut self, fd: i32) -> usize {
        if let Some(place) = self.sources.iter().position(|&s| s == fd) {
            return place;
        }
        let place = self.next_source % self.sources.len().max(1);
        self.next_source = place + 1;
        if let Some(s) = self.sources.get_mut(place) {
            *s = fd;
        }
        place
    }

    fn queue(&self, kind: u32, memory: u32, index: u32, fd: i32, used: u32) -> io::Result<()> {
        let mut b: Buffer = zeroed();
        b.index = index;
        b.kind = kind;
        b.memory = memory;
        b.field = FIELD_NONE;
        b.bytesused = used;
        if memory == MEMORY_DMABUF {
            b.m = fd as u32 as usize;
        }
        ioctl(&self.file, VIDIOC_QBUF, &mut b)
    }

    fn dequeue(&self, kind: u32, memory: u32) -> io::Result<()> {
        let mut b: Buffer = zeroed();
        b.kind = kind;
        b.memory = memory;
        ioctl(&self.file, VIDIOC_DQBUF, &mut b)
    }

    /// Turn a decoder's picture. The picture given back is one of the
    /// turned buffers, the caller's until a slot holds it or the next turn.
    /// Call only when `ready`.
    pub fn turn(&mut self, frame: &Frame) -> io::Result<Frame> {
        let planes = frame.planes();
        let (luma, chroma) = match planes {
            [l, c] if frame.fourcc == NV12 && frame.modifier == 0 && l.fd == c.fd => (*l, *c),
            _ => return Err(io::Error::other("not a linear NV12 picture in one buffer")),
        };
        if luma.pitch == 0 || luma.offset != 0 || chroma.pitch != luma.pitch {
            return Err(io::Error::other(
                "a picture layout the rotation unit cannot take",
            ));
        }
        let layout = Layout {
            width: frame.width,
            rows: chroma.offset / luma.pitch,
            pitch: luma.pitch,
        };
        if self.layout != Some(layout) {
            if self.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
                return Err(io::Error::other("the rotation unit is not set up"));
            }
            if let Err(e) = self.setup(layout) {
                self.failed_at = Some(Instant::now());
                return Err(e);
            }
            self.failed_at = None;
        }
        self.current = None;
        let buffer = self
            .free_buffer()
            .ok_or_else(|| io::Error::other("no turned picture is free"))?;
        let used = layout.pitch * layout.rows * 3 / 2;
        self.queue(CAPTURE, MEMORY_MMAP, buffer as u32, -1, 0)?;
        let place = self.place_of(luma.fd);
        self.queue(OUTPUT, MEMORY_DMABUF, place as u32, luma.fd, used)?;
        let mut poll = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd of ours.
        let ready = unsafe { libc::poll(&raw mut poll, 1, TURN_WAIT.as_millis() as libc::c_int) };
        if ready <= 0 || poll.revents & libc::POLLERR != 0 {
            // Both queues are emptied by the next setup.
            self.layout = Some(Layout { width: 0, ..layout });
            return Err(io::Error::other("the rotation unit did not finish"));
        }
        self.dequeue(OUTPUT, MEMORY_DMABUF)?;
        self.dequeue(CAPTURE, MEMORY_MMAP)?;
        self.current = Some(buffer);

        let out = self.out;
        let fd = self.turned[buffer].as_raw_fd();
        let mut planes = [Plane::default(); MAX_PLANES];
        planes[0] = Plane {
            fd,
            pitch: out.bytesperline,
            offset: 0,
        };
        planes[1] = Plane {
            fd,
            pitch: out.bytesperline,
            offset: out.bytesperline * out.height,
        };
        Ok(Frame {
            fourcc: NV12,
            width: out.width,
            height: out.height,
            planes,
            plane_count: 2,
            modifier: 0,
            crop: turned_crop(frame.visible(), layout.width, layout.rows, self.rotate),
        })
    }
}

impl Slots for Turner {
    fn hold(&mut self, slot: usize) {
        if let Some(s) = self.slots.get_mut(slot) {
            *s = self.current.take();
        }
    }

    fn release(&mut self, slot: usize) {
        if let Some(s) = self.slots.get_mut(slot) {
            *s = None;
        }
    }
}

impl Drop for Turner {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernels() {
        // From <linux/videodev2.h> on a 64-bit machine.
        if size_of::<usize>() == 8 {
            assert_eq!(size_of::<Format>(), 208);
            assert_eq!(size_of::<Buffer>(), 88);
            assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
            assert_eq!(VIDIOC_REQBUFS, 0xc014_5608);
            assert_eq!(VIDIOC_QBUF, 0xc058_560f);
            assert_eq!(VIDIOC_EXPBUF, 0xc040_5610);
            assert_eq!(VIDIOC_DQBUF, 0xc058_5611);
            assert_eq!(VIDIOC_STREAMON, 0x4004_5612);
            assert_eq!(VIDIOC_STREAMOFF, 0x4004_5613);
            assert_eq!(VIDIOC_S_CTRL, 0xc008_561c);
        }
        assert_eq!(CID_ROTATE, 0x0098_0922);
    }

    #[test]
    fn a_turned_pictures_padding_lies_beside_it() {
        // 1600x600 in 608 coded rows.
        let v = Crop {
            x: 0,
            y: 0,
            width: 1600,
            height: 600,
        };
        // Clockwise the padding under the picture ends up on its left.
        assert_eq!(
            turned_crop(v, 1600, 608, Rotate::Right),
            Crop {
                x: 8,
                y: 0,
                width: 600,
                height: 1600
            }
        );
        assert_eq!(
            turned_crop(v, 1600, 608, Rotate::Left),
            Crop {
                x: 0,
                y: 0,
                width: 600,
                height: 1600
            }
        );
    }

    #[test]
    fn a_decoders_picture_keeps_its_place_in_the_queue() {
        let Some(file) = File::open("/dev/null").ok() else {
            return;
        };
        let mut t = Turner {
            file,
            rotate: Rotate::Right,
            layout: None,
            turned: Vec::new(),
            out: zeroed(),
            slots: [None; SLOTS],
            current: None,
            sources: vec![-1; 3],
            next_source: 0,
            failed_at: None,
        };
        assert_eq!([t.place_of(40), t.place_of(41), t.place_of(40)], [0, 1, 0]);
        assert_eq!([t.place_of(42), t.place_of(43), t.place_of(41)], [2, 0, 1]);
        // 40 lost its place to 43.
        assert_eq!(t.place_of(40), 1);
    }

    #[test]
    fn a_slot_holds_the_picture_in_hand_and_frees_it() {
        let Some(file) = File::open("/dev/null").ok() else {
            return;
        };
        let mut t = Turner {
            file,
            rotate: Rotate::Right,
            layout: None,
            turned: Vec::new(),
            out: zeroed(),
            slots: [None; SLOTS],
            current: Some(1),
            sources: Vec::new(),
            next_source: 0,
            failed_at: None,
        };
        assert!(t.in_use(1));
        t.hold(0);
        assert_eq!((t.slots[0], t.current), (Some(1), None));
        assert!(t.in_use(1));
        t.release(0);
        assert!(!t.in_use(1));
    }
}
