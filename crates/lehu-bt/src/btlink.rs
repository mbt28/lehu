// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The manager's thread on a head unit whose Bluetooth chip has its own
//! stack: the system's btlink daemon talks to the chip and gives us three
//! Unix stream sockets in one directory.
//!
//! - `ctl.sock`: lines of text. On connect the daemon replays where it
//!   stands (`local <mac> <name>`, `connected <addr> <name>`, `link aa up
//!   <addr>`), then says what happens (`connected`, `disconnected`, `link
//!   aa|iap2 up|down`, `paired`, `at`). We send `name <text>`,
//!   `disconnect`, `forget <addr>` and `connect <addr>`, each answered by
//!   `ok` or `err <reason>`.
//! - `aa.sock`, `iap2.sock`: the bytes of the phone's Android Auto and
//!   iAP2 RFCOMM channels, both ways; refused while the link is down, the
//!   end of the stream when it goes.
//!
//! The chip pairs phones by itself and knows no input devices: nothing is
//! searched for, listed or asked here. A registered profile whose UUID is
//! one of the two gets a connection to its socket when the link comes up,
//! one a link-up; the protocols above read it as the RFCOMM socket BlueZ
//! would have handed them.
//!
//! The thread sleeps in poll() on the commands' wake and the control
//! socket. Without the daemon Bluetooth shows as off and its socket is
//! tried again every few seconds.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use lehu_core::clock;
use lehu_core::queue::Queue;

use crate::device::Address;
use crate::manager::{BtEvent, Command, Commands, Published, Snapshot};
use crate::rfcomm::{RfcommConnection, RfcommProfile};

/// The services btlink carries, as the protocols register them.
const UUID_ANDROID_AUTO: &str = "4de17a00-52cb-11e6-bdf4-0800200c9a66";
const UUID_IAP2: &str = "00000000-deca-fade-deca-deafdecacaff";

const CTL_SOCKET: &str = "ctl.sock";
/// How often the control socket is tried while the daemon is not there.
const RETRY_MS: u64 = if cfg!(test) { 100 } else { 3000 };
/// A line of the control socket is a word or two, an address and a name;
/// a longer one is dropped whole.
const MAX_LINE: usize = 512;
/// Commands written and not yet taken by the daemon: a handful of short
/// lines at most, unless it stopped reading.
const MAX_UNSENT: usize = 2048;
/// Reads of the control socket a turn, so a daemon that talks without end
/// cannot keep the commands waiting.
const READS_A_TURN: usize = 16;
const STATUS_MS: u64 = 5000;

/// A command the daemon has yet to answer, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Name,
    Disconnect,
    Forget,
    Connect,
}

impl Sent {
    fn word(self) -> &'static str {
        match self {
            Sent::Name => "name",
            Sent::Disconnect => "disconnect",
            Sent::Forget => "forget",
            Sent::Connect => "connect",
        }
    }
}

/// One of the phone's channels the daemon carries.
struct Link {
    /// Its word on the control socket: `link <word> up`.
    word: &'static str,
    socket: &'static str,
    uuid: &'static str,
    /// The phone it is open to; `None` while it is down.
    up: Option<Address>,
    /// The profile that got this link-up's connection. Whether that
    /// connection is still open is not known here: it is the consumer's
    /// descriptor. It is taken as gone when the profile is unregistered.
    handed: Option<u32>,
}

struct Profile {
    id: u32,
    profile: RfcommProfile,
    accepted: Arc<Queue<RfcommConnection>>,
}

pub(crate) struct Btlink {
    name: String,
    dir: PathBuf,
    commands: Arc<Commands>,
    published: Arc<Published>,
    sink: Box<dyn FnMut(BtEvent) + Send>,
    last: Snapshot,

    ctl: Option<OwnedFd>,
    retry_at: u64,
    wait_logged: bool,
    /// The line being read, and whether it grew too long and is skipped
    /// to its end.
    line: Vec<u8>,
    overlong: bool,
    /// Commands not yet written, and the ones not yet answered.
    unsent: Vec<u8>,
    pending: VecDeque<Sent>,

    /// The chip's name as the daemon said it, or as we last set it.
    local_name: Option<String>,
    phone: Option<(Address, String)>,
    links: [Link; 2],
    profiles: Vec<Profile>,
    /// The header's note with its expiry.
    status: Option<(String, u64)>,

    // Said once each.
    unknown_logged: bool,
    overlong_logged: bool,
    unsupported_logged: Vec<Sent>,
    no_socket_logged: Vec<String>,
}

/// A connected, non-blocking stream socket to `path`. Never waits: a
/// daemon that stopped accepting is an error, not a stuck thread.
fn connect(path: &Path) -> io::Result<OwnedFd> {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: all zeros is a valid sockaddr_un.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the socket's path is too long",
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (d, s) in addr.sun_path.iter_mut().zip(bytes) {
        *d = *s as libc::c_char;
    }
    // SAFETY: plain syscall; the result is checked.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor we own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a live sockaddr_un of the size given.
    let r = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const addr).cast(),
            size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// The first word of `s` and what follows it.
fn word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.split_once(' ') {
        Some((w, rest)) => (w, rest.trim()),
        None => (s, ""),
    }
}

impl Btlink {
    pub(crate) fn new(
        name: String,
        dir: PathBuf,
        commands: Arc<Commands>,
        published: Arc<Published>,
        sink: Box<dyn FnMut(BtEvent) + Send>,
    ) -> Self {
        let mut s = Self {
            name,
            dir,
            commands,
            published,
            sink,
            last: Snapshot::default(),
            ctl: None,
            retry_at: 0,
            wait_logged: false,
            line: Vec::with_capacity(MAX_LINE),
            overlong: false,
            unsent: Vec::new(),
            pending: VecDeque::new(),
            local_name: None,
            phone: None,
            links: [
                Link {
                    word: "aa",
                    socket: "aa.sock",
                    uuid: UUID_ANDROID_AUTO,
                    up: None,
                    handed: None,
                },
                Link {
                    word: "iap2",
                    socket: "iap2.sock",
                    uuid: UUID_IAP2,
                    up: None,
                    handed: None,
                },
            ],
            profiles: Vec::new(),
            status: None,
            unknown_logged: false,
            overlong_logged: false,
            unsupported_logged: Vec::new(),
            no_socket_logged: Vec::new(),
        };
        s.last = s.snapshot();
        s
    }

    fn running(&self) -> bool {
        self.commands.running.load(Ordering::Acquire)
    }

    // ── the control socket coming and going ───────────────────────────────

    fn connect_ctl(&mut self) {
        let path = self.dir.join(CTL_SOCKET);
        match connect(&path) {
            Ok(fd) => {
                log::info!("bt: btlink is there ({})", path.display());
                self.ctl = Some(fd);
                self.wait_logged = false;
            }
            Err(e) => {
                if !self.wait_logged {
                    log::info!(
                        "bt: no btlink at {} ({e}); trying every {} s",
                        path.display(),
                        RETRY_MS / 1000
                    );
                }
                self.wait_logged = true;
                self.retry_at = clock::now_ms() + RETRY_MS;
            }
        }
    }

    /// The daemon went, or the socket broke: Bluetooth is off until it is
    /// back, and a phone that was connected is reported gone, since
    /// nothing will say so later.
    fn drop_ctl(&mut self, why: &str) {
        if self.ctl.take().is_none() {
            return;
        }
        log::warn!("bt: btlink went away ({why}); trying every few seconds");
        // The complaint is made; the retries are quiet.
        self.wait_logged = true;
        self.retry_at = clock::now_ms() + RETRY_MS;
        self.line.clear();
        self.overlong = false;
        self.unsent.clear();
        self.pending.clear();
        self.local_name = None;
        *self
            .published
            .adapter
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.phone_left();
    }

    fn read_ctl(&mut self) {
        let mut buf = [0u8; 1024];
        for _ in 0..READS_A_TURN {
            let Some(fd) = self.ctl.as_ref().map(AsRawFd::as_raw_fd) else {
                return;
            };
            // SAFETY: reading into a live buffer from our descriptor.
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n > 0 {
                self.feed(&buf[..n as usize]);
                continue;
            }
            if n == 0 {
                self.drop_ctl("it closed the control socket");
                return;
            }
            let e = io::Error::last_os_error();
            match e.kind() {
                io::ErrorKind::WouldBlock => return,
                io::ErrorKind::Interrupted => {}
                _ => {
                    self.drop_ctl(&e.to_string());
                    return;
                }
            }
        }
    }

    /// Bytes of the control socket: whole lines are taken, the rest waits
    /// for its end.
    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                if self.overlong {
                    self.overlong = false;
                } else {
                    let line = std::mem::take(&mut self.line);
                    self.on_line(String::from_utf8_lossy(&line).trim());
                    self.line = line;
                }
                self.line.clear();
            } else if self.overlong {
                // Skipped to the end of its line.
            } else if self.line.len() >= MAX_LINE {
                self.overlong = true;
                self.line.clear();
                if !self.overlong_logged {
                    log::debug!("bt: btlink: a line over {MAX_LINE} bytes, dropped");
                }
                self.overlong_logged = true;
            } else {
                self.line.push(b);
            }
        }
    }

    /// Queue a command line; it is written when the socket takes it.
    fn send(&mut self, what: Sent, line: &str) {
        if self.ctl.is_none() {
            return;
        }
        if self.unsent.len() + line.len() + 1 > MAX_UNSENT {
            log::warn!(
                "bt: btlink does not take commands; `{}` dropped",
                what.word()
            );
            return;
        }
        self.unsent.extend_from_slice(line.as_bytes());
        self.unsent.push(b'\n');
        self.pending.push_back(what);
    }

    fn flush(&mut self) {
        while !self.unsent.is_empty() {
            let Some(fd) = self.ctl.as_ref().map(AsRawFd::as_raw_fd) else {
                return;
            };
            // SAFETY: sending from a live buffer; MSG_NOSIGNAL so a daemon
            // that just went does not raise SIGPIPE.
            let n = unsafe {
                libc::send(
                    fd,
                    self.unsent.as_ptr().cast(),
                    self.unsent.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n >= 0 {
                self.unsent.drain(..n as usize);
                continue;
            }
            let e = io::Error::last_os_error();
            match e.kind() {
                // poll() says when there is room again.
                io::ErrorKind::WouldBlock => return,
                io::ErrorKind::Interrupted => {}
                _ => {
                    self.drop_ctl(&e.to_string());
                    return;
                }
            }
        }
    }

    // ── what the daemon says ──────────────────────────────────────────────

    fn on_line(&mut self, line: &str) {
        let (first, rest) = word(line);
        match first {
            "" => {}
            "local" => {
                let (addr, name) = word(rest);
                let Some(addr) = Address::parse(addr) else {
                    return self.unknown(line);
                };
                log::info!("bt: the chip is {addr}, called '{name}'");
                *self
                    .published
                    .adapter
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(addr);
                self.local_name = Some(name.to_string());
                self.sync_name();
            }
            "connected" => {
                let (addr, name) = word(rest);
                match Address::parse(addr) {
                    Some(addr) => self.phone_came(addr, name),
                    None => self.unknown(line),
                }
            }
            "disconnected" => {
                // With or without the address; another phone's is not ours.
                let named = Address::parse(word(rest).0);
                match (&self.phone, named) {
                    (Some((ours, _)), Some(theirs)) if *ours != theirs => {
                        log::debug!("bt: btlink: {theirs} left, which was not connected");
                    }
                    _ => self.phone_left(),
                }
            }
            "link" => {
                let mut words = rest.split_whitespace();
                let (kind, state, addr) = (words.next(), words.next(), words.next());
                let i = self.links.iter().position(|l| Some(l.word) == kind);
                match (i, state) {
                    (Some(i), Some("up")) => {
                        let peer = addr
                            .and_then(Address::parse)
                            .or(self.phone.as_ref().map(|(a, _)| *a))
                            .unwrap_or_default();
                        self.link_up(i, peer);
                    }
                    (Some(i), Some("down")) => self.link_down(i),
                    _ => self.unknown(line),
                }
            }
            "paired" => log::info!("bt: the chip paired {rest}"),
            "at" => log::debug!("bt: btlink: at {rest}"),
            "ok" => self.on_answer(None),
            "err" => self.on_answer(Some(rest)),
            _ => self.unknown(line),
        }
    }

    fn unknown(&mut self, line: &str) {
        if !self.unknown_logged {
            log::debug!("bt: btlink: a line not understood, ignored: {line:?}");
        }
        self.unknown_logged = true;
    }

    fn on_answer(&mut self, err: Option<&str>) {
        let Some(what) = self.pending.pop_front() else {
            log::debug!("bt: btlink: an answer to nothing asked");
            return;
        };
        match err {
            None => log::debug!("bt: btlink: {} done", what.word()),
            // What the chip cannot do yet is no fault: said once.
            Some("unsupported") if matches!(what, Sent::Forget | Sent::Connect) => {
                if !self.unsupported_logged.contains(&what) {
                    log::info!(
                        "bt: btlink cannot `{}` yet; it is the chip's own business",
                        what.word()
                    );
                    self.unsupported_logged.push(what);
                }
            }
            Some(why) => log::warn!("bt: btlink: {} failed: {why}", what.word()),
        }
    }

    fn phone_came(&mut self, addr: Address, name: &str) {
        match &mut self.phone {
            // The replay after a reconnect, or the name arriving late.
            Some((a, n)) if *a == addr => {
                n.clear();
                n.push_str(name);
                return;
            }
            // Another phone with no word of the first one leaving.
            Some(_) => self.phone_left(),
            None => {}
        }
        log::info!("bt: phone {addr} ('{name}') connected");
        self.phone = Some((addr, name.to_string()));
        (self.sink)(BtEvent::PhoneConnected(addr));
    }

    /// The phone left, and its links with it.
    fn phone_left(&mut self) {
        for i in 0..self.links.len() {
            self.link_down(i);
        }
        if let Some((addr, name)) = self.phone.take() {
            log::info!("bt: phone {addr} ('{name}') left");
            (self.sink)(BtEvent::PhoneDisconnected(addr));
        }
    }

    fn link_up(&mut self, i: usize, peer: Address) {
        if self.links[i].up == Some(peer) {
            // Said twice (the replay): the connection of this link-up is
            // out already, or goes out with the profile.
            return;
        }
        log::info!("bt: the {} link to {peer} is up", self.links[i].word);
        self.links[i].up = Some(peer);
        self.links[i].handed = None;
        self.hand(i);
    }

    fn link_down(&mut self, i: usize) {
        if let Some(peer) = self.links[i].up.take() {
            log::info!("bt: the {} link to {peer} is down", self.links[i].word);
        }
        self.links[i].handed = None;
    }

    /// Give link `i`'s connection to the profile registered for it, when
    /// the link is up, a profile is there and this link-up's connection
    /// has not gone out yet. One try: a socket the daemon refuses is not
    /// tried again until the link comes up again, the profile is
    /// registered again or the phone is asked for.
    fn hand(&mut self, i: usize) {
        let link = &self.links[i];
        let Some(peer) = link.up else { return };
        if link.handed.is_some() {
            return;
        }
        // The newest registration: an older one of the same service is a
        // session on its way out.
        let Some(p) = self
            .profiles
            .iter()
            .rev()
            .find(|p| p.profile.uuid.eq_ignore_ascii_case(link.uuid))
        else {
            return;
        };
        let path = self.dir.join(link.socket);
        let fd = match connect(&path) {
            Ok(fd) => fd,
            Err(e) => {
                log::warn!("bt: cannot open {} ({e})", path.display());
                return;
            }
        };
        log::info!("bt: {} connection from {peer}", p.profile.name);
        // Non-blocking, as bluetoothd hands its sockets over. A full queue
        // closes the newcomer: the protocol has two unread already.
        if !p.accepted.push_discard(RfcommConnection { fd, peer }) {
            log::warn!(
                "bt: a third unread connection on {}, closed",
                p.profile.name
            );
        }
        let id = p.id;
        self.links[i].handed = Some(id);
    }

    // ── what the program asks ─────────────────────────────────────────────

    /// The chip's name follows ours, as the adapter's alias does on BlueZ.
    fn sync_name(&mut self) {
        // A line of its own: nothing that would end it or start another.
        let name: String = self.name.chars().filter(|c| !c.is_control()).collect();
        let name = name.trim();
        if self.ctl.is_none() || name.is_empty() || self.local_name.as_deref() == Some(name) {
            return;
        }
        log::info!("bt: the chip is called {name} from now on");
        let line = format!("name {name}");
        self.local_name = Some(name.to_string());
        self.send(Sent::Name, &line);
    }

    fn set_status(&mut self, text: &str) {
        self.status = Some((text.to_string(), clock::now_ms() + STATUS_MS));
    }

    fn on_command(&mut self, cmd: Command) {
        match cmd {
            // The chip has no input devices: nothing to search for, pair,
            // connect or ask about. Said when the search is asked for.
            Command::Scan(true) => {
                let text = if self.ctl.is_some() {
                    "No Bluetooth devices here, phones only"
                } else {
                    "Bluetooth is off"
                };
                self.set_status(text);
            }
            Command::Scan(false)
            | Command::Pair(_)
            | Command::Connect(_, _)
            | Command::PromptAccept
            | Command::PromptCancel
            | Command::ScreenVisible(_)
            | Command::SessionActive(_) => {}
            Command::Forget(id) => {
                if let Some(address) = Address::parse(&id) {
                    self.send(Sent::Forget, &format!("forget {address}"));
                }
            }
            Command::RemovePhone(address) => {
                self.send(Sent::Forget, &format!("forget {address}"));
            }
            Command::ConnectPhone(address) => {
                // A link that is up gets its connection if none went out
                // for this link-up and this registration. Whether one
                // that went out is still open is not known here, so no
                // second one is made beside it.
                let mut open = false;
                for i in 0..self.links.len() {
                    if self.links[i].up == Some(address) {
                        open = true;
                        self.hand(i);
                    }
                }
                if !open {
                    self.send(Sent::Connect, &format!("connect {address}"));
                }
            }
            // The chip cannot refuse a phone, only drop it: holding one
            // off is the disconnect, letting it back is nothing.
            Command::BlockPhone(address, true) => {
                if self.phone.as_ref().is_some_and(|(a, _)| *a == address) {
                    self.send(Sent::Disconnect, "disconnect");
                }
            }
            Command::BlockPhone(_, false) => {}
            Command::SetName(name) => {
                if name != self.name {
                    self.name = name;
                    self.sync_name();
                }
            }
            Command::Register(id, profile, accepted) => {
                let known = self
                    .links
                    .iter()
                    .any(|l| l.uuid.eq_ignore_ascii_case(&profile.uuid));
                let uuid = profile.uuid.to_ascii_lowercase();
                if !known && !self.no_socket_logged.contains(&uuid) {
                    log::info!(
                        "bt: btlink carries no {} ({uuid}); it gets no connections",
                        profile.name
                    );
                    self.no_socket_logged.push(uuid);
                }
                self.profiles.push(Profile {
                    id,
                    profile,
                    accepted,
                });
                // A link that came up before its profile.
                for i in 0..self.links.len() {
                    self.hand(i);
                }
            }
            Command::Unregister(id) => {
                let Some(at) = self.profiles.iter().position(|p| p.id == id) else {
                    return;
                };
                self.profiles.remove(at).accepted.close();
                // Its connection went with it: the next registration of
                // the service, or one still here, gets a new one.
                for i in 0..self.links.len() {
                    if self.links[i].handed == Some(id) {
                        self.links[i].handed = None;
                        self.hand(i);
                    }
                }
            }
        }
    }

    // ── the loop ──────────────────────────────────────────────────────────

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            summary: if self.ctl.is_none() {
                "Off"
            } else if self.phone.is_some() {
                "1 connected"
            } else {
                "None"
            }
            .to_string(),
            status: self
                .status
                .as_ref()
                .map_or_else(String::new, |(text, _)| text.clone()),
            phone_connected: self.phone.is_some(),
            // No input devices: nothing listed, searched for or asked.
            ..Snapshot::default()
        }
    }

    fn publish(&mut self) {
        let s = self.snapshot();
        if s == self.last {
            return;
        }
        self.last = s.clone();
        *self
            .published
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = s;
        self.published.generation.fetch_add(1, Ordering::AcqRel);
        (self.sink)(BtEvent::Changed);
    }

    pub(crate) fn run(mut self) {
        log::info!("bt: Bluetooth through btlink in {}", self.dir.display());
        while self.running() {
            let now = clock::now_ms();
            if self.ctl.is_none() && now >= self.retry_at {
                self.connect_ctl();
            }
            while let Some(cmd) = self.commands.queue.pop() {
                self.on_command(cmd);
            }
            self.flush();
            if self.status.as_ref().is_some_and(|(_, until)| now >= *until) {
                self.status = None;
            }
            self.publish();
            if !self.running() {
                break;
            }

            let mut fds = [
                libc::pollfd {
                    fd: self.commands.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: -1,
                    events: 0,
                    revents: 0,
                },
            ];
            if let Some(ctl) = &self.ctl {
                fds[1].fd = ctl.as_raw_fd();
                fds[1].events = libc::POLLIN;
                if !self.unsent.is_empty() {
                    fds[1].events |= libc::POLLOUT;
                }
            }
            // Nothing due: asleep until a command or the daemon.
            let mut due: Option<u64> = None;
            if self.ctl.is_none() {
                due = Some(self.retry_at);
            }
            if let Some((_, until)) = &self.status {
                due = Some(due.map_or(*until, |d| d.min(*until)));
            }
            let timeout = due.map_or(-1, |at| {
                at.saturating_sub(clock::now_ms()).min(i32::MAX as u64) as libc::c_int
            });
            // SAFETY: the pointer and length describe the live array.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                log::error!("bt: poll failed ({e})");
                break;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                self.commands.wake.drain();
            }
            if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                // What it said before it went is read first; the end of
                // the stream then says it went.
                self.read_ctl();
            }
        }
        for p in &self.profiles {
            p.accepted.close();
        }
        log::info!("bt: stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, Instant};

    use lehu_core::settings::{Bluetooth, BluetoothBackend};

    use crate::manager::Manager;

    const PHONE: &str = "11:22:33:44:55:66";
    const WAIT: Duration = Duration::from_secs(5);

    /// A btlink daemon in a directory of its own: the three sockets, and
    /// the manager started on them.
    struct Fake {
        dir: PathBuf,
        ctl: Option<UnixListener>,
        aa: UnixListener,
        iap2: UnixListener,
    }

    impl Fake {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("lehu-btlink-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let listen = |file: &str| {
                let l = UnixListener::bind(dir.join(file)).unwrap();
                l.set_nonblocking(true).unwrap();
                l
            };
            Self {
                ctl: Some(listen(CTL_SOCKET)),
                aa: listen("aa.sock"),
                iap2: listen("iap2.sock"),
                dir,
            }
        }

        fn manager(&self) -> (Manager, Receiver<BtEvent>) {
            let (tx, rx) = mpsc::channel();
            let settings = Bluetooth {
                backend: BluetoothBackend::Btlink,
                btlink_dir: self.dir.to_string_lossy().into_owned(),
                ..Bluetooth::default()
            };
            let m = Manager::start(&settings, move |e| {
                let _ = tx.send(e);
            })
            .expect("a thread");
            (m, rx)
        }

        /// The manager's connection to the control socket, with `replay`
        /// written to it.
        fn ctl(&self, replay: &str) -> UnixStream {
            let mut s = accept(self.ctl.as_ref().unwrap()).expect("the manager connects");
            s.write_all(replay.as_bytes()).unwrap();
            s
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A connection to `l` within the wait, blocking with a read timeout.
    fn accept(l: &UnixListener) -> Option<UnixStream> {
        let until = Instant::now() + WAIT;
        loop {
            match l.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(WAIT)).unwrap();
                    return Some(s);
                }
                Err(_) if Instant::now() < until => thread::sleep(Duration::from_millis(5)),
                Err(_) => return None,
            }
        }
    }

    /// No connection comes to `l` for a while.
    fn none_comes(l: &UnixListener) -> bool {
        thread::sleep(Duration::from_millis(250));
        l.accept().is_err()
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + WAIT;
        while !done() {
            assert!(Instant::now() < end, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The next line the manager wrote to the control socket.
    fn line(s: &mut UnixStream) -> String {
        let mut out = Vec::new();
        let mut b = [0u8; 1];
        loop {
            assert_eq!(s.read(&mut b).expect("a line in time"), 1, "closed");
            if b[0] == b'\n' {
                return String::from_utf8(out).unwrap();
            }
            out.push(b[0]);
        }
    }

    fn phone() -> Address {
        Address::parse(PHONE).unwrap()
    }

    fn aa_profile() -> RfcommProfile {
        RfcommProfile::server(UUID_ANDROID_AUTO, "Android Auto Wireless", 8)
    }

    #[test]
    fn the_replay_is_taken_and_a_phone_comes_and_goes() {
        let fake = Fake::new("replay");
        let (m, events) = fake.manager();
        let before = m.snapshot();
        assert_eq!(before.summary, "Off");
        assert!(!before.scan_allowed, "nothing to search for, ever");
        let mut ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 Head Unit 7\nconnected {PHONE} Pixel 8 Pro\n"
        ));
        until("the phone shows", || m.snapshot().phone_connected);
        let snap = m.snapshot();
        assert_eq!(snap.summary, "1 connected");
        assert!(!snap.scan_allowed && !snap.scanning);
        assert!(snap.paired.is_empty() && snap.found.is_empty());
        assert_eq!(snap.prompt, crate::Prompt::none());
        assert_eq!(
            m.adapter_address(),
            Address::parse("aa:bb:cc:dd:ee:01"),
            "the chip's own address"
        );
        assert_eq!(
            m.adapter().get(),
            m.adapter_address(),
            "the handle the protocols keep"
        );
        // The chip's name was not ours: it is told ours.
        assert_eq!(line(&mut ctl), "name LEHU");
        ctl.write_all(b"ok\n").unwrap();
        let generation = m.generation();
        // The same phone said again changes nothing.
        ctl.write_all(format!("connected {PHONE} Pixel 8 Pro\n").as_bytes())
            .unwrap();
        // Without the address, and in lower case with it.
        ctl.write_all(b"disconnected\n").unwrap();
        until("the phone is gone", || !m.snapshot().phone_connected);
        assert_eq!(m.snapshot().summary, "None");
        until("one change, not two", || {
            m.generation() == generation.wrapping_add(1)
        });
        ctl.write_all(format!("connected {PHONE}\n").as_bytes())
            .unwrap();
        until("the phone is back", || m.snapshot().phone_connected);
        ctl.write_all(b"disconnected 99:99:99:99:99:99\n").unwrap();
        ctl.write_all(format!("disconnected {}\n", PHONE.to_lowercase()).as_bytes())
            .unwrap();
        until("the phone is gone again", || !m.snapshot().phone_connected);
        m.stop();
        let seen: Vec<BtEvent> = events.try_iter().collect();
        let phones: Vec<&BtEvent> = seen.iter().filter(|e| **e != BtEvent::Changed).collect();
        assert_eq!(
            phones,
            [
                &BtEvent::PhoneConnected(phone()),
                &BtEvent::PhoneDisconnected(phone()),
                &BtEvent::PhoneConnected(phone()),
                &BtEvent::PhoneDisconnected(phone()),
            ]
        );
        // Off -> None or 1 connected -> None -> 1 connected -> None.
        let changes = seen.iter().filter(|e| **e == BtEvent::Changed).count();
        assert!((4..=5).contains(&changes), "{seen:?}");
    }

    #[test]
    fn a_link_up_reaches_the_profile_with_its_bytes_both_ways() {
        let fake = Fake::new("link");
        let (m, _events) = fake.manager();
        let handle = m.register_rfcomm(aa_profile()).unwrap();
        // The CarPlay services btlink has no socket for register all the
        // same and stay quiet.
        let other = m
            .register_rfcomm(RfcommProfile::server(
                "ec884348-cd41-40a2-9727-575d50bf1fd3",
                "CarPlay",
                4,
            ))
            .unwrap();
        let mut ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 LEHU\nconnected {PHONE} Pixel\n"
        ));
        assert!(handle.try_accept().is_none(), "no link yet");
        ctl.write_all(format!("link aa up {}\n", PHONE.to_lowercase()).as_bytes())
            .unwrap();
        let mut theirs = accept(&fake.aa).expect("aa.sock is connected");
        // What the phone sent before we came is there when we read.
        theirs.write_all(b"from the phone").unwrap();
        let conn = handle.accept(WAIT).expect("a connection");
        assert_eq!(conn.peer, phone());
        let mut ours = conn.into_stream(Some(Duration::from_secs(2)));
        let mut buf = [0u8; 32];
        let n = ours.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"from the phone");
        ours.write_all(b"to the phone").unwrap();
        let n = theirs.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"to the phone");
        // Said again, or asked for, while it is out: no second one.
        ctl.write_all(format!("link aa up {PHONE}\n").as_bytes())
            .unwrap();
        m.connect_phone(phone());
        assert!(none_comes(&fake.aa));
        assert!(handle.try_accept().is_none());
        // We close ours: the daemon sees the end, and nothing reconnects.
        drop(ours);
        assert_eq!(theirs.read(&mut buf).unwrap(), 0);
        assert!(none_comes(&fake.aa));
        // The link goes: the daemon closes its end. Up again: a new one.
        ctl.write_all(b"link aa down\n").unwrap();
        ctl.write_all(format!("link aa up {PHONE}\n").as_bytes())
            .unwrap();
        let theirs = accept(&fake.aa).expect("a connection for the new link-up");
        let mut ours = handle
            .accept(WAIT)
            .expect("the second")
            .into_stream(Some(Duration::from_secs(2)));
        drop(theirs);
        assert_eq!(
            ours.read(&mut buf).unwrap(),
            0,
            "the link gone reads as the end"
        );
        // The iAP2 link has no profile here: its socket is left alone.
        ctl.write_all(format!("link iap2 up {PHONE}\n").as_bytes())
            .unwrap();
        assert!(none_comes(&fake.iap2));
        assert!(other.try_accept().is_none());
        assert_eq!(handle.refused(), 0);
        drop(handle);
        drop(other);
        m.stop();
    }

    #[test]
    fn a_profile_registered_after_the_link_gets_its_connection() {
        let fake = Fake::new("late");
        let (m, _events) = fake.manager();
        let _ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 LEHU\nconnected {PHONE} iPhone\nlink iap2 up {PHONE}\nlink aa up\n"
        ));
        until("the replay is read", || m.snapshot().phone_connected);
        assert!(none_comes(&fake.aa), "nobody to give it to yet");
        // The UUID in capitals is the same service.
        let iap = m
            .register_rfcomm(RfcommProfile::server(
                &UUID_IAP2.to_ascii_uppercase(),
                "Wireless iAP",
                3,
            ))
            .unwrap();
        let mut theirs = accept(&fake.iap2).expect("iap2.sock is connected");
        let conn = iap.accept(WAIT).expect("a connection");
        assert_eq!(conn.peer, phone());
        let mut ours = conn.into_stream(Some(Duration::from_secs(2)));
        ours.write_all(&[0xff, 0x55, 0x02, 0x00, 0xee, 0x10])
            .unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(theirs.read(&mut buf).unwrap(), 6);
        assert_eq!(buf[..6], [0xff, 0x55, 0x02, 0x00, 0xee, 0x10]);
        // A link said up without an address is the connected phone's.
        let aa = m.register_rfcomm(aa_profile()).unwrap();
        let _theirs_aa = accept(&fake.aa).expect("aa.sock is connected");
        assert_eq!(aa.accept(WAIT).expect("a connection").peer, phone());
        // The session starts over (its profile dropped and registered
        // again) while the link stays up: a new connection, once.
        drop(ours);
        drop(iap);
        let iap = m
            .register_rfcomm(RfcommProfile::server(UUID_IAP2, "Wireless iAP", 3))
            .unwrap();
        let _theirs = accept(&fake.iap2).expect("a connection for the new registration");
        assert!(iap.accept(WAIT).is_some());
        assert!(none_comes(&fake.iap2));
        m.stop();
        // The manager gone closes the queues: the accept returns at once.
        let began = Instant::now();
        assert!(iap.accept(WAIT).is_none());
        assert!(began.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn the_daemon_going_is_the_phone_leaving_and_it_is_found_again() {
        let mut fake = Fake::new("drop");
        let (m, events) = fake.manager();
        let handle = m.register_rfcomm(aa_profile()).unwrap();
        let ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 LEHU\nconnected {PHONE} Pixel\nlink aa up {PHONE}\n"
        ));
        let first = accept(&fake.aa).expect("aa.sock is connected");
        assert!(handle.accept(WAIT).is_some());
        // The daemon dies: its sockets close and its files go.
        drop(ctl);
        drop(first);
        fake.ctl = None;
        std::fs::remove_file(fake.dir.join(CTL_SOCKET)).unwrap();
        until("Bluetooth is off", || m.snapshot().summary == "Off");
        assert!(!m.snapshot().phone_connected);
        assert_eq!(m.adapter_address(), None);
        let seen: Vec<BtEvent> = events.try_iter().collect();
        assert!(seen.contains(&BtEvent::PhoneConnected(phone())), "{seen:?}");
        assert_eq!(
            seen.iter()
                .filter(|e| **e == BtEvent::PhoneDisconnected(phone()))
                .count(),
            1,
            "{seen:?}"
        );
        // Commands meanwhile go nowhere and break nothing.
        m.set_name("Later");
        m.connect_phone(phone());
        m.block_phone(phone(), true);
        m.scan(true);
        until("the search is answered", || {
            m.snapshot().status == "Bluetooth is off"
        });
        // It comes back a few retries later, the phone still connected.
        thread::sleep(Duration::from_millis(3 * RETRY_MS));
        let l = UnixListener::bind(fake.dir.join(CTL_SOCKET)).unwrap();
        l.set_nonblocking(true).unwrap();
        fake.ctl = Some(l);
        let mut ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 LEHU\nconnected {PHONE} Pixel\nlink aa up {PHONE}\n"
        ));
        until("the phone shows again", || m.snapshot().phone_connected);
        assert_eq!(m.snapshot().summary, "1 connected");
        assert!(m.adapter_address().is_some());
        // The name set while it was away is sent now; the link of the
        // replay is a link-up like any other.
        assert_eq!(line(&mut ctl), "name Later");
        let _again = accept(&fake.aa).expect("aa.sock is connected again");
        assert!(handle.accept(WAIT).is_some());
        assert!(
            events
                .try_iter()
                .any(|e| e == BtEvent::PhoneConnected(phone()))
        );
        m.stop();
    }

    #[test]
    fn commands_become_lines_and_their_answers_are_taken() {
        let fake = Fake::new("commands");
        let (m, events) = fake.manager();
        let mut ctl = fake.ctl(&format!(
            "local AA:BB:CC:DD:EE:01 LEHU\nconnected {PHONE} Pixel\n"
        ));
        until("the phone shows", || m.snapshot().phone_connected);
        // The chip has our name already: nothing is sent until it changes.
        m.set_name("LEHU");
        m.set_name("My Car\n");
        assert_eq!(line(&mut ctl), "name My Car");
        ctl.write_all(b"ok\n").unwrap();
        // Holding a phone off is all the chip can do: drop it. Another
        // phone's hold, and letting one back, are nothing.
        m.block_phone(Address::parse("99:99:99:99:99:99").unwrap(), true);
        m.block_phone(phone(), false);
        m.block_phone(phone(), true);
        assert_eq!(line(&mut ctl), "disconnect");
        ctl.write_all(b"ok\ndisconnected\n").unwrap();
        until("the phone is gone", || !m.snapshot().phone_connected);
        m.remove_phone(phone());
        assert_eq!(line(&mut ctl), format!("forget {PHONE}"));
        ctl.write_all(b"err unsupported\n").unwrap();
        // No link to hand over: the chip is asked for the phone.
        m.connect_phone(phone());
        assert_eq!(line(&mut ctl), format!("connect {PHONE}"));
        ctl.write_all(b"err unsupported\nerr busy\nok\n").unwrap();
        // What has no meaning here is taken and dropped; a search says so
        // for a moment and never starts.
        m.pair("/org/bluez/hci0/dev_00_11_22_33_44_55");
        m.connect("/org/bluez/hci0/dev_00_11_22_33_44_55", true);
        m.prompt_accept();
        m.prompt_cancel();
        m.screen_visible(true);
        m.session_active(true);
        m.scan(true);
        until("the search is answered", || !m.snapshot().status.is_empty());
        let snap = m.snapshot();
        assert_eq!(snap.status, "No Bluetooth devices here, phones only");
        assert!(!snap.scanning && !snap.scan_allowed);
        assert_eq!(snap.summary, "None");
        // Still listening.
        ctl.write_all(format!("connected {PHONE} Pixel\n").as_bytes())
            .unwrap();
        until("the phone is back", || m.snapshot().phone_connected);
        m.stop();
        assert!(events.try_iter().any(|e| e == BtEvent::Changed));
    }

    #[test]
    fn lines_torn_unknown_or_too_long_are_survived() {
        let fake = Fake::new("garbage");
        let (m, _events) = fake.manager();
        let mut ctl = fake.ctl("local AA:BB:CC:DD:EE:01 LEHU\n");
        until("the chip is known", || m.adapter_address().is_some());
        let mut junk: Vec<u8> = Vec::new();
        junk.extend_from_slice(b"\n\r\n   \nhello there\nlink\nlink aa\nlink aa sideways x\n");
        junk.extend_from_slice(
            b"link hfp up 11:22:33:44:55:66\nconnected\nconnected nobody Pixel\n",
        );
        junk.extend_from_slice(b"local zz LEHU\nok\nerr\nerr what\nat +CIEV: 1,1\npaired\n");
        junk.extend_from_slice(b"paired 11:22:33:44:55:66 Pixel\ndisconnected\nlink aa down\n");
        junk.extend_from_slice(&[0xff, 0xfe, 0x00, b' ', 0x80, b'\n']);
        // Far over the longest line, in one piece and without an end yet;
        // a `connected` inside it is not a line of its own.
        junk.extend_from_slice(&vec![b'x'; 5000]);
        junk.extend_from_slice(format!(" connected {PHONE} Hidden").as_bytes());
        ctl.write_all(&junk).unwrap();
        thread::sleep(Duration::from_millis(100));
        ctl.write_all(&vec![b'y'; 3000]).unwrap();
        ctl.write_all(b"\n").unwrap();
        thread::sleep(Duration::from_millis(100));
        let snap = m.snapshot();
        assert_eq!(snap.summary, "None", "{snap:?}");
        assert!(!snap.phone_connected);
        // A line in three pieces, CR LF at its end.
        for piece in ["conn", "ected 11:22:33:", "44:55:66 Pixel 9\r\nlink aa "] {
            ctl.write_all(piece.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(30));
        }
        until("the phone shows", || m.snapshot().phone_connected);
        let handle = m.register_rfcomm(aa_profile()).unwrap();
        assert!(none_comes(&fake.aa), "half a line is no link");
        ctl.write_all(b"up\n").unwrap();
        let _theirs = accept(&fake.aa).expect("aa.sock is connected");
        assert_eq!(handle.accept(WAIT).expect("a connection").peer, phone());
        m.stop();
    }

    #[test]
    fn without_the_daemon_bluetooth_is_off_and_a_refused_socket_is_not_retried() {
        let dir = std::env::temp_dir().join(format!("lehu-btlink-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let settings = Bluetooth {
            backend: BluetoothBackend::Btlink,
            btlink_dir: dir.to_string_lossy().into_owned(),
            ..Bluetooth::default()
        };
        let m = Manager::start(&settings, |_| {}).unwrap();
        let handle = m.register_rfcomm(aa_profile()).unwrap();
        thread::sleep(Duration::from_millis(3 * RETRY_MS));
        assert_eq!(m.snapshot().summary, "Off");
        assert_eq!(m.adapter_address(), None);
        // The daemon starts late, and says a link is up that it refuses
        // (it went down again meanwhile): one try, then quiet.
        std::fs::create_dir_all(&dir).unwrap();
        let l = UnixListener::bind(dir.join(CTL_SOCKET)).unwrap();
        l.set_nonblocking(true).unwrap();
        let mut ctl = accept(&l).expect("the manager finds it");
        ctl.write_all(format!("connected {PHONE} Pixel\nlink aa up {PHONE}\n").as_bytes())
            .unwrap();
        until("the phone shows", || m.snapshot().phone_connected);
        assert_eq!(m.snapshot().summary, "1 connected");
        assert!(handle.accept(Duration::from_millis(200)).is_none());
        // Asked for the phone, the socket there by now: handed over.
        let aa = UnixListener::bind(dir.join("aa.sock")).unwrap();
        aa.set_nonblocking(true).unwrap();
        m.connect_phone(phone());
        let _theirs = accept(&aa).expect("aa.sock is connected");
        assert!(handle.accept(WAIT).is_some());
        m.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
