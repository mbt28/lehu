# Architecture

LEHU is one process, built as a single `lehu` binary from a Cargo
workspace. It is designed for the Allwinner F1C200s: one ARM926EJ-S core
at 408 MHz, 64 MB of RAM, no FPU, no GPU, an H.264 decoder (cedrus) and a
display engine with hardware scaling. Whatever runs there runs on larger
boards too.

## Principles

- **Threads and `poll`, no async runtime.** A main loop owns the display,
  the screens and the session state; protocol, audio, decoder, camera and
  Bluetooth threads hand it fixed-size events through bounded queues.
- **No allocation on hot paths.** Buffers are reused, queues are bounded
  with a stated drop policy, and the audio path is fixed point (Q15).
- **Wire data is checked before it is indexed.** Every parser rejects a
  length before it uses it; no `unwrap` on a protocol path. The
  `lehu-fuzz` crate runs fuzz targets over every parser in plain
  `cargo test`.
- **Features at run time, not compile time.** One binary per
  architecture; `lehu_core::cpu` reads the CPU's capabilities once and
  faster paths are chosen from them (below). The decoders the system has
  are probed at start (`lehu --decoders`), and the phones are offered
  only what decodes in hardware.
- **Unprivileged.** LEHU runs as its own user. What the image must grant
  is listed in [image-requirements.md](image-requirements.md).
- **Settings in three layers.** Compiled-in defaults, the image's
  `/etc/lehu/lehu.toml`, and the user's file, written atomically a moment
  after the last change. Every setting applies as it is changed.

## Crates

| Crate | What it holds |
|---|---|
| `lehu` | the program: the main loop, the session driver, the host of the screens |
| `lehu-core` | CPU features, clocks, bounded queues, logging, settings, the device registry |
| `lehu-session` | what every phone protocol shows the loop: phases, events, commands, sinks |
| `lehu-cp` | CarPlay: usbmux, lockdown, iAP2, MFi, pairing, RTSP/AV, the wireless bootstrap |
| `lehu-aa` | Android Auto: AOAP, framing and TLS, protobuf, the channels, the wireless handoff |
| `lehu-video` | hardware decoding through ffmpeg's v4l2-request, the frame presenter |
| `lehu-audio` | the fixed-point mixer on ALSA, Opus and AAC, the volume, the microphone |
| `lehu-drm` | DRM/KMS planes, dma-buf import, the overlay window |
| `lehu-input` | evdev: the touchscreen and Bluetooth keyboards, routed to the screens or the phone |
| `lehu-usb` | USB hotplug from the kernel's uevent socket, the bus scan, the port reset |
| `lehu-bt` | BlueZ over libdbus: the pairing agent, HID devices, RFCOMM profiles; or, for a Bluetooth chip with its own stack, the btlink daemon's sockets |
| `lehu-wifi` | the access point's configuration, read from hostapd and rewritten |
| `lehu-camera` | the V4L2 reversing camera on the video plane, its inputs and picture levels |
| `lehu-image` | JPEG and PNG decoding for album art |
| `lehu-map` | the offline map: tiles from the SD card, composed on the video plane |
| `lehu-update` | System updates (LEHU OS, Buildroot): the page the phone carries them to, the installer's commands |
| `lehu-ui` | the Slint screens and their controller |
| `lehu-fuzz` | fuzz targets for the parsers, run on the host |

## C libraries and pure Rust

| Through C (on the image already) | Pure Rust |
|---|---|
| ffmpeg: hardware decode via v4l2-request, AAC (fixed point or float) | DRM and V4L2 ioctls |
| libopus (fixed point or float, as the image built it) | USB (`nusb`, usbfs) |
| ALSA | CarPlay crypto (ChaCha20-Poly1305, X25519, Ed25519, SRP, HKDF) |
| OpenSSL, for TLS and CarPlay Ultra's P-256 and AES | plist, protobuf, TOML, the Slint UI |
| libdbus, loaded at run time, for BlueZ | JPEG and PNG |

## The float unit and hardware crypto

`main` reads what the CPU has (`Features`), chooses once which path each
subsystem takes (`lehu_core::cpu::Paths`) and hands that down; the log's
first lines say what was chosen and why, and so does `lehu --cpu`. The
faster path is the default wherever the CPU has what it needs. The plain
paths are always in the binary: they are what a CPU without them runs,
and two cargo features make a build take them whatever the CPU says,
`no-fpu` and `no-hw-crypto` (`cargo build -p lehu --features no-fpu`).
A soft-float build (ARMv5, as for the F1C200s) keeps the fixed-point
decoders on a CPU with a float unit too: the image's libraries are of the
same ABI, and their float code is software.

| | With | Without, or built without |
|---|---|---|
| a float unit | AAC by ffmpeg's float decoder (`aac`) | AAC by its fixed-point decoder (`aac_fixed`) |
| AES and carry-less multiply instructions | Android Auto is offered AES-GCM first, ChaCha20 after it | see the next row |
| else a crypto engine's `cbc(aes)` behind the kernel's sockets | Android Auto is offered the AES-CBC suites first, their AES by the engine, ChaCha20 after them | Android Auto is offered ChaCha20-Poly1305 alone |

- The mixer, the resampler, the volume and the microphone are integers
  on every board: they cost a few per cent of the smallest core, and one
  path for all is one path to test. Opus is fixed point or float as the
  image built libopus; LEHU says which at start, and warns of a float
  one on a CPU without a float unit.
- Android Auto's cipher is the phone's pick of what is offered, so
  `android-auto.cipher` ("auto", "chacha20", "aes", "engine") decides
  only the offer. OpenSSL finds the CPU's instructions by itself.
- CarPlay's streams are ChaCha20-Poly1305 by its protocol: no AES
  hardware of any kind can carry them.
- A crypto engine of the SoC (the kernel's `sun8i-ce` and the like,
  reached through AF_ALG sockets) carries AES in ECB and CBC, not the
  GCM or ChaCha20 a phone's stream is in by choice. What it can carry
  of a TLS session is the AES of the CBC suites
  (`ECDHE-RSA-AES128-SHA` and its kin), so those are what is offered
  first where one is found: `lehu_core::kcrypto` binds `cbc(aes)` and
  reads from `/proc/crypto` which driver answers, and only a driver
  that is not the kernel's software counts. An asynchronous driver is
  passed over there, as the kernel passes it over for a socket: that is
  every engine's driver on the boards tried, so in practice the path is
  taken nowhere today and ChaCha20 is what such a board offers. OpenSSL's own `afalg`
  engine then does the carrying (`lehu_aa::afalg`): it is made the
  process's default for AES-CBC, checked against a known answer, and
  left alone if it does not load, in which case the offer is ChaCha20
  as before and the log says why. ChaCha20 stays in the offer, so a
  phone that takes no CBC suite is served in the same handshake; "aa:
  tls up" says which suite it took and whether the kernel carries it.
- What this path costs is not the AES alone. A record is four system
  calls through the engine (`sendmsg`, `io_submit`, a `read` of an
  eventfd, `io_getevents`) and a copy each way, whatever its size up to
  TLS's 16 KB (AF_ALG takes 64 KB a request); and the suites' MAC,
  HMAC-SHA1 or HMAC-SHA256, is computed in software over every byte,
  where ChaCha20-Poly1305 is cipher and MAC in one pass. Whether a
  board gains is for `hwbench` to say on that board; `cipher =
  "chacha20"` in its `lehu.toml` is the way back.

The `hwbench` example of the `lehu` package measures all of it on the
board it runs on: each TLS cipher through OpenSSL, the CBC suites again
with their AES by the kernel, CarPlay's cipher, the kernel's AES through
AF_ALG by itself, and both AAC decoders
(`cargo build --release -p lehu --example hwbench`, then
`hwbench [--aac FILE.aac]`).

## Sessions

The main loop owns every session, device and the screen's "front";
nothing is shared behind a mutex. Protocol threads parse and decrypt in
place and push events into one bounded ring, which the loop polls along
with the DRM fd, evdev, a timerfd and the screens' wake fd.

A session moves through Spawned, Identified, Ready, Live, Backgrounded,
Closing and Closed; a phone's sleep and wake re-enter Ready without ending
it. Every link listens at once: wired and wireless CarPlay and Android
Auto. A phone on the cable always comes first, a wireless session never
takes over from a cable, and the known-device list keeps each phone with
the identities its links gave it. The decoder is built once, for the
active session; the camera parks it.

## Video

At start, LEHU probes the system's V4L2 memory-to-memory decoders and what
ffmpeg can drive through v4l2-request. CarPlay is asked for HEVC only
where it decodes in hardware, H.264 otherwise; Android Auto is offered one
configuration per decodable codec, at a resolution the decoder takes.
`display.codec` can force one. The decoder hands out dma-bufs, which the
display scans out on the primary plane with no copy; the display engine
scales them to the panel.

Android Auto's pictures come in three sizes near 16:9;
`android-auto.resolution` names one, or 0 (as shipped) takes the smallest
whose shown part covers the panel; neither goes above
`android-auto.max-resolution`, which an image sets for a board whose
video memory cannot carry the larger sizes. The phone is sent margins: it
draws into the middle of the picture and only that part goes on the
plane. A size that covers the panel both ways gets what it has over the
panel, so the phone draws the panel's own pixels and nothing is scaled
(1600x600 of 1080p on a 1600x600 panel). A smaller one, on a panel whose
shape is more than a tenth off the picture's, gets the panel's shape
(1280x480 of 720p, 800x300 of 480p on that panel) and is scaled up; other
panels get the whole picture stretched. Touches are sent in that part's
own pixels, and the touchscreen is announced that size.

The density sent with it, `android-auto.dpi`, decides how large the phone
draws: 0 (as shipped, Auto in Settings > Video) is the shown part's pixels
over the panel's physical size along the diagonal, so buttons and text
keep their designed size at any resolution. The size is what the display
reports, or `display.width-mm` and `height-mm` where the image names it;
with neither, 120 is sent, as it always was.

## Screens

The screens are [Slint](https://slint.dev), rendered in software into an
RGB565 overlay plane above the video. Only the rectangles that changed
are written, so an unchanged screen costs nothing. While the phone or the
camera is in front, the overlay shows only the window it needs (the volume
bar, the navigation card, the camera's settings column), as an opaque
rectangle: RGB565 has no alpha.

A panel mounted on its side, on a display that cannot turn the picture,
is set in the image with `display.rotate` (90 or 270). The screens are
then laid out for the panel as the user sees it (1600 × 600 on a
600 × 1600 mode) and drawn turned straight into the plane's buffer, in the
one pass and with no second buffer; the overlay's windows and the touch
are turned the same way at the display and at the touch reader, so
everything in between works in the screens' own frame. The map does the
same on the video plane: its canvases are the panel's way round, and it
draws itself turned into them (docs/map.md). The mouse pointer's picture
is drawn turned and its place found on the panel.

The glyphs are rendered at build time in four sizes of Open Sans, so the
board needs no fonts; text from outside (phone and device names) is reduced
to the embedded characters. Lists are updated in place by id, never
rebuilt, so the knob's focus survives a change. How the screens work for
the user is in the [user guide](user-guide.md).
