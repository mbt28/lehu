# Board image requirements

What a Linux image needs to run LEHU. The Buildroot, Yocto and Debian
packaging in [packaging/](../packaging) sets all of this up.

## Kernel

- DRM/KMS with an overlay plane, and a V4L2 stateless (request API) video
  decoder such as cedrus, with enough CMA for one decoding session
  (24 MiB at 800 × 480). Android Auto's picture is 800 × 480,
  1280 × 720 or 1920 × 1080, by default the smallest that covers the
  panel, and each size needs more of that memory than the one before;
  doubly so where the decoder turns the picture for a panel on its side.
  A board whose CMA cannot carry the larger sizes says so with
  `max-resolution = 1` or `2` under `[android-auto]` in
  `/etc/lehu/lehu.toml`: nothing above it is used or offered on the
  screens.
- USB host with `cdc_ncm` and `ipheth` (wired CarPlay's network link),
  IPv6, and the Android accessory mode from user space (usbfs).
- `i2c-dev` for the MFi coprocessor; `evdev` and `uhid` for touch and
  Bluetooth input; Bluetooth with RFCOMM.
- On the F1C200s: boot with `musb_hdrc.use_dma=0`. The USB controller's
  DMA loses bulk transfers and is slower than its PIO mode.
- `CONFIG_EXFAT_FS`, for the map partition (below).

## Display

- A panel mounted on its side (600 × 1600 used as 1600 × 600) whose
  display cannot turn the picture: set `rotate = 90` or `rotate = 270`
  under `[display]` in `/etc/lehu/lehu.toml`. With the screens W × H
  (1600 × 600), their pixel (X, Y) is drawn at (H − 1 − Y, X) of the
  panel's buffer for 90, and at (Y, W − 1 − X) for 270, the opposite
  turn. LEHU then draws its screens turned. A touchscreen whose
  ranges are those of the panel (taller than wide here, or square) is
  turned with them, by the same rule backwards; one that reports as the
  screens lie (0..1599 by 0..599) is taken as it comes. `touch.swap-xy`
  and `touch.invert-*` apply first, for anything else. The phone's picture is asked for at the turned size and shown on
  the video plane as it comes: turning that plane is the system's part.
  Where the SoC has a rotation unit (the `sun8i-rotate` V4L2 device) and
  `decode.held-pictures = 1`, LEHU asks the decoder for its pictures
  unturned (ffmpeg's v4l2-request device option `rotate = 0`) and turns
  each with the unit: the decoder then keeps only the stream's references
  and one, and the screen two turned pictures. An ffmpeg without the
  option, or a decoder that turns anyway, is used as before.
  The map is drawn turned as the screens are, on the video plane, which
  must take an NV12 buffer of the panel's own way round (600 wide for a
  600 × 1600 mode) and, on a wide panel, show it on a part of the panel
  only (600 × 1160 at the top left for `rotate = 90`, the map's part
  beside the side panel). The map's marker and the mouse pointer are
  drawn turned for a sprite or cursor plane where there is one; without,
  the marker is drawn into the map and there is no mouse pointer. The
  cursor plane must blend by alpha and show together with the video
  plane; one that cannot, marked by the driver with a `TRANSPARENT_RGB`
  property (the F133's, on the video plane's own layer), is not used.
  Instead of a cursor plane the driver may pair an overlay plane with
  the screens' plane (an immutable `PAIRED_PLANE` property holding that
  plane's id; ARGB8888, blended over the video, never overlapping the
  screens' window): the pointer goes on it beside the screens' window,
  cropped at the window's edge, and the screens draw it over
  themselves. A
  plane for the screens that takes only YUV is not turned.
- The panel's physical size, which the phones' densities go by: the
  display should report it (`width-mm` and `height-mm` on the panel's
  device-tree node, or the panel driver's mode). Where it reports none,
  set `width-mm` and `height-mm` under `[display]` in
  `/etc/lehu/lehu.toml`, as the user sees the panel (181 and 68 for a
  panel of 68 × 181 mm used on its side). With neither, Android Auto is
  sent 120 dpi and CarPlay a size made up from the pixels. The log's
  "android auto: density" line says what was used.

## Libraries and services

| Needed | For |
|---|---|
| ffmpeg 6.1 or 8.x with the v4l2-request patches | video decoding, AAC |
| libopus, ALSA, OpenSSL | audio, Android Auto's TLS |
| libdbus, BlueZ with the `input` and `hog` plugins | Bluetooth (loaded at run time; without it, Bluetooth is off) |
| or the btlink daemon | Bluetooth on a chip with its own stack (see [below](#bluetooth-through-btlink)) |
| an HFP audio gateway (e.g. bluez-alsa) | wireless Android Auto: phones require a hands-free profile |
| hostapd, a DHCP server on its interface | wireless phones |

No fonts or fontconfig are needed: the UI's glyphs are built into the
binary.

### The float unit and hardware crypto

LEHU takes the faster paths where the CPU has them and says which in the
first lines of its log (`lehu --cpu` prints the same). Part of it is the
image's to build:

- **libopus**: fixed point (`--enable-fixed-point`) for a CPU without a
  float unit, the float build for one with. LEHU cannot choose between
  them at run time; it reads the library's version string ("-fixed") and
  warns of a float build on a CPU without a float unit.
- **ffmpeg**: both AAC decoders, `aac_fixed` and `aac`
  (`--enable-decoder=aac,aac_fixed` where the decoders are listed one by
  one). LEHU takes `aac` on a CPU with a float unit and `aac_fixed` on
  one without, and the other where the library has only one; a float
  decoder on a CPU without a float unit is slow (it took 61 % of the
  F1C200s's core) and is warned of.
- **OpenSSL** with its assembly (not `no-asm`): it carries ChaCha20 and
  AES-GCM by the CPU's instructions where there are any, found by itself.
- **The SoC's crypto engine** (optional; T113, D1s), for Android Auto's
  TLS. Measured on a D1s with kernel 6.18 (December 2026), it is not
  worth building in: the kernel gives a program's socket synchronous
  drivers only, so `cbc(aes)` there is the kernel's software whatever
  `/proc/crypto` lists, and LEHU stays on ChaCha20. With a kernel
  changed to hand the engine out, a 1400-byte record still cost about
  200 µs before its first byte (6 MB/s, against ChaCha20-Poly1305's
  12 MB/s for the whole record). What the path needs, for a kernel and
  an engine where it does pay; without all of it LEHU offers ChaCha20
  as before and says in its log which part was missing:
  - the kernel's driver for the engine, `CONFIG_CRYPTO_DEV_SUN8I_CE` for
    the D1's, with its device tree node enabled, so that `/proc/crypto`
    lists `cbc-aes-sun8i-ce` with a higher priority than the software
    `cbc(aes)` and as a synchronous driver (`async : no`), or the socket
    is not given it;
  - the sockets a program reaches it through,
    `CONFIG_CRYPTO_USER_API_SKCIPHER` (`_AEAD` and `_HASH` are not used),
    and `CONFIG_AIO`, which OpenSSL's engine reads the result with;
  - OpenSSL built with engines and with its afalg engine, installed as
    `/usr/lib/engines-3/afalg.so`. Buildroot's `libopenssl` builds
    neither as it comes: it needs `BR2_PACKAGE_LIBOPENSSL_ENGINES=y`
    (without it OpenSSL is configured `no-engine`), the dynamic engine
    left on, and the word `no-afalgeng` taken out of its configure line
    in `package/libopenssl/libopenssl.mk`, which has no option for it.
    Debian and Raspberry Pi OS ship the engine in `libssl3`.

  To check on a board: `lehu --cpu` names the driver ("kernel crypto:
  ... cbc(aes) is cbc-aes-sun8i-ce, an engine's") and the path taken;
  LEHU's log then says "android auto: offering AES-CBC by the kernel
  first" or why not, and with a phone "aa: tls up (ECDHE-RSA-AES128-SHA,
  its AES by the kernel's cbc-aes-sun8i-ce)" or the suite the phone took
  instead. The `hwbench` example measures the engine's suites beside
  ChaCha20 through the same calls; where ChaCha20 is the faster of the
  two, set `cipher = "chacha20"` under `[android-auto]`.

A build with the cargo features `no-fpu` or `no-hw-crypto`
(`cargo build --release -p lehu --features no-fpu,no-hw-crypto`) takes the
fixed-point decoder and ChaCha20 whatever the CPU and the kernel have.

## User and permissions

LEHU runs as an unprivileged user: `lehu` on the Buildroot and Yocto
images, the console's login user in the group `lehu` on Raspberry Pi OS.
The user is in the groups `video`, `input`, `audio`, `i2c`, `plugdev` and `netdev`.

- `/dev/dri/card0`, `/dev/video*`, `/dev/input/event*`, `/dev/snd/*` and
  the MFi coprocessor's `/dev/i2c-N` readable and writable by those groups.
- A udev rule giving phones' USB devices to `plugdev`, and making their
  `bConfigurationValue` group-writable (Apple vendor `05ac`; Android
  phones before and after the accessory switch, `18d1:2d00/2d01`). See
  [99-lehu.rules](../packaging/common/99-lehu.rules).
- A D-Bus policy allowing the user to call `org.bluez` and to receive its
  calls (the pairing agent and the RFCOMM profiles). See
  [lehu-dbus.conf](../packaging/common/lehu-dbus.conf).
- Real-time priority: `RLIMIT_RTPRIO` of at least 50 (for example
  `ulimit -r 50` before switching to the user, or `LimitRTPRIO=50` in a
  systemd unit). Without it LEHU runs, but its audio and USB threads may be
  starved under load.
- Root actions run through `sudo -n`: reboot, power off, setting the clock
  from the phone, and restarting the access point. See
  [lehu-sudoers](../packaging/buildroot/package/lehu/files/lehu-sudoers).
- hostapd's configuration readable by the user's group (it holds the
  passphrase, so mode 0640), and writable if the access point is to be
  changed from the screens. LEHU writes a file `<name>.tmp` beside it and
  renames it over the old one, so its directory must be writable by the
  group too (for example `/etc/hostapd/`, `root:lehu`, mode 0770); the new
  file belongs to the user, mode 0600.

## Files

| Path | Use |
|---|---|
| `/etc/lehu/lehu.toml` | the image's default settings (optional) |
| `/var/lib/lehu/` | settings, known phones, pairings, the last update shown (or `~/.lehu` for a user without access to it) |
| `/run/lehu/status.json` | the session's state, for other services to read |
| `/var/cache/lehu-update/` | an update received from the phone |
| `/maps/` | the map partition: regions, voice sets (below) |
| `/usr/share/zoneinfo/` | time zones: at least `Europe/Budapest` |

## Map data

The map's data lives on a partition of its own, written on a PC
(Windows, macOS or Linux), so it is **exFAT**. What goes on it, and how a
region is built and copied, is in [map.md](map.md#data-on-the-card).

- **Partition:** the SD card's 7th, `LEHU-MAPS`, exFAT (MBR type `0x07`),
  filling the card's space after the system's. On the F1C200s's MBR card
  it is a logical partition inside the extended p4. An image file can't
  hold a partition that fills a card of unknown size, so the first boot
  makes it: Buildroot's `S02maps` grows p4, adds p7 (4 MiB-aligned) with
  `parted` and formats it with `mkfs.exfat`. A card already in use is not
  repartitioned.
- **Mount:** at `/maps`, always read only:
  `LABEL=LEHU-MAPS /maps exfat ro,noatime,nofail,uid=1000,gid=1000,fmask=0133,dmask=0022 0 0`
  with LEHU's user and group pinned to 1000 (`f1c` on the development
  board, `lehu` on LEHU OS). Numbers, not names: BusyBox `mount` passes
  the options to the kernel unchanged, and exFAT takes only numbers. exFAT has no owners and no journal: the mount
  gives the files to LEHU's user, and being read only is what keeps it
  whole through a power cut. LEHU never writes it: the partition is
  written only on a PC, the card in its reader. `nofail`: the system starts without it, and
  LEHU then falls back to `/var/lib/lehu/maps` and
  `/var/lib/lehu/voice/en`.
- **Tools:** `exfatprogs` (`fsck.exfat`, `mkfs.exfat`) in the image.
- **Nothing in the image:** no regions and no voice set. The user puts
  them on the partition from a PC (the PC tool `tools/lehu-maps`, or the
  scripts by hand). OSTree system updates and LEHU's own updates
  (`lehu-update`) never carry map data, and LEHU downloads none.

## Time

- `tzdata` with at least `Europe/Budapest` (and the zones of the regions
  offered), so arrival times and the clock show local time.

## Updates

Settings › System › Update needs LEHU OS's installer, which LEHU OS and
the f1c200s Buildroot image carry; without
`/usr/sbin/lehu-os-update` the row says the update is not available.

- `/usr/sbin/lehu-os-update` with `check`, `apply` and `status`, printing
  `name=value` lines (exit 1 with `message=` last), and
  `/run/lehu-os-update/progress` readable by LEHU's user while `apply`
  runs.
- A sudo rule for `check` and `apply` (`status` runs as LEHU's user):
  `lehu ALL=(root) NOPASSWD: /usr/sbin/lehu-os-update check *, /usr/sbin/lehu-os-update apply *, /usr/sbin/lehu-os-update status`.
- `/var/cache/lehu-update`, `1770` owned by root and LEHU's group, on persistent storage with
  room for an update (tens of MB) and its unpacked copy: LEHU receives the
  update there, never in RAM.
- The access point (above) with an IPv4 address: the page is served on it,
  TCP `update.port` (8080) from the phones on it.
- A way to tell that an apply LEHU did not start is still running: under
  systemd, `systemctl is-active lehu-os-update`; without systemd, `apply`
  holds an exclusive `flock` on `/run/lehu-os-update/lock`, which LEHU's
  user can open to read.

## Starting

LEHU needs no arguments. It starts as its user, with the real-time limit
raised, and stops on SIGTERM (it says goodbye to the phone and saves its
state within a few seconds). Any of these starts it:
- an init script, such as
  [S99lehu](../packaging/buildroot/package/lehu/files/S99lehu), which also
  starts it again when it dies (five deaths within a minute end that);
- a systemd unit, such as [lehu.service](../packaging/common/lehu.service);
- the login shell of a user logged in automatically on the console, such
  as `exec lehu` in `~/.profile` (the Raspberry Pi package's way; see
  [its README](../packaging/debian/README.md#starting-at-login)).

## Wireless phones

- The access point interface needs an IPv4 address with a DHCP server,
  and its IPv6 link-local address.
- Reachable on it: UDP 5353 (mDNS), TCP 7000 (CarPlay) and TCP 5277
  (Android Auto).
- Some phones accept wireless Android Auto only on 5 GHz; 5 GHz channels
  need the kernel's regulatory database and a country code.
- `dtim_period=1` in hostapd's configuration keeps Android Auto smooth for
  phones in Wi-Fi power save.
- No other Bluetooth agent may be the default agent.
- The access point's name, passphrase and channel are hostapd's: LEHU
  reads them from the file at every start and its settings follow the
  file. It writes the file, and runs `[wifi] ap-restart-command`, only
  when they are changed on the screens. Lines it does not know stay as
  they are. With `[wifi] country = "LU"` (any two-letter code) every file
  it writes carries `country_code=LU` and `ieee80211d=1`; with it empty a
  `country_code` in the file is left alone.

## Bluetooth through btlink

For a head unit whose Bluetooth chip runs its own stack (no HCI, no
BlueZ), `[bluetooth] backend = "btlink"` makes LEHU speak to a system
daemon, btlink, instead of BlueZ. Wireless phones only: no keyboards or
remotes, and pairing is the chip's business. libdbus and BlueZ are not
needed then.

The image provides the daemon and its sockets in `[bluetooth] btlink-dir`
(`/run/btlink` by default), stream sockets the user can connect to
(`root:lehu`, mode 0660):

| Socket | Carries |
|---|---|
| `ctl.sock` | lines of text ending in a newline, both ways |
| `aa.sock` | the bytes of the phone's Android Auto wireless RFCOMM channel (`4de17a00-52cb-11e6-bdf4-0800200c9a66`) |
| `iap2.sock` | the bytes of the phone's iAP2 RFCOMM channel (`00000000-deca-fade-deca-deafdecacaff`) |

On `ctl.sock` the daemon first says where it stands, then what happens:

| Line | Meaning |
|---|---|
| `local <address> <name>` | the chip's own address and name |
| `connected <address> <name>` | a phone is connected |
| `disconnected [<address>]` | it left |
| `link aa up <address>`, `link iap2 up <address>` | that channel is open: its socket can be connected |
| `link aa down [<address>]`, `link iap2 down [<address>]` | it closed |
| `paired <address> <name>`, `at <text>` | logged only |

LEHU sends `name <text>` (when the chip's name is not `[bluetooth] name`),
`disconnect`, `forget <address>` and `connect <address>`; each is answered
by `ok` or `err <reason>`, and `err unsupported` is taken as an answer
like any other. Lines it does not know are ignored on both sides.

LEHU connects `aa.sock` or `iap2.sock` once for every `link ... up`, and
once more when its session starts over while the link stays up, after
closing the old connection; the daemon keeps what the phone sent meanwhile, refuses the connection while the link is down, and closes
it when the link goes. Without the daemon Bluetooth shows as off and
`ctl.sock` is tried every 3 seconds.
