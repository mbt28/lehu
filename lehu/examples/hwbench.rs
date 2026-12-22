// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! What the ciphers and the audio decoders cost on the machine this runs
//! on, each by the code a session runs it with: the figures that decide
//! which path a board should take by default.
//!
//!     hwbench [--seconds S] [--aac FILE.aac]
//!
//! - Android Auto's TLS 1.2 records, through libssl as the session drives
//!   it (`lehu_aa::tls`), decrypted and encrypted, for each cipher a phone
//!   may pick: MB/s on one core, for records of 1400 bytes (audio, touch,
//!   a small video frame) and of 16384 (video). The AES-CBC suites are
//!   measured twice: by libcrypto's own AES, then with their AES sent to
//!   the kernel through OpenSSL's afalg engine, as a session has it where
//!   the kernel has a crypto engine's driver; the line names the kernel
//!   driver that answered. That last line against the ChaCha20 one says
//!   whether the engine is worth having on the board.
//! - CarPlay's stream cipher, which the protocol fixes: ChaCha20-Poly1305
//!   as `lehu_cp::crypto` computes it.
//! - The kernel's AES behind AF_ALG by itself, where a socket opens:
//!   `ecb(aes)`, `cbc(aes)` and `gcm(aes)`, one `sendmsg` and one `read` a
//!   record, with the driver behind each. With an engine's driver loaded
//!   this is the engine; without, the kernel's software, and the figure
//!   then shows what the system calls alone cost.
//! - AAC-LC decoding by ffmpeg's fixed-point decoder and by its float one,
//!   where the library has both: how many times faster than the music
//!   plays. `--aac` takes an ADTS file (`ffmpeg -i music.mp3 -c:a aac
//!   -b:a 256k music.aac`); without one, a unit of silence is decoded,
//!   which costs less than music does and says so.
//!
//! `--seconds` is how long each figure is measured (1). Run it on an idle
//! board, as the user LEHU runs as.

use std::time::{Duration, Instant};

use lehu_aa::tls::{Suites, Tls, test_phone};
use lehu_audio::{AacDecoder, Segment};
use lehu_core::cpu::{Build, Features, Paths};
use lehu_core::kcrypto::{self, Alg};

/// The record sizes: a packet's worth, and a whole TLS record.
const SIZES: [usize; 2] = [1400, 16384];

/// The TLS suites a phone may take of those offered, computed by
/// libcrypto.
const SUITES: [&str; 5] = [
    "ECDHE-RSA-CHACHA20-POLY1305",
    "ECDHE-RSA-AES128-GCM-SHA256",
    "ECDHE-RSA-AES256-GCM-SHA384",
    "ECDHE-RSA-AES128-SHA",
    "ECDHE-RSA-AES128-SHA256",
];

/// Those whose AES the kernel can carry.
const ENGINE_SUITES: [&str; 2] = ["ECDHE-RSA-AES128-SHA", "ECDHE-RSA-AES128-SHA256"];

fn arg<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1).map(String::as_str)
}

/// MB/s of `bytes` in `time`.
fn rate(bytes: usize, time: Duration) -> f64 {
    bytes as f64 / 1e6 / time.as_secs_f64().max(1e-9)
}

/// Both ends of a session on `suite`, the handshake done.
fn pair(suite: &str) -> Result<(Tls, Tls), String> {
    let mut client = Tls::new(Suites::AesFirst).map_err(|e| e.to_string())?;
    let mut phone = test_phone(Some(suite));
    let mut to_phone = Vec::new();
    let mut to_client = Vec::new();
    client
        .handshake(&[], &mut to_phone)
        .map_err(|e| e.to_string())?;
    for _ in 0..10 {
        if client.ready() && phone.ready() {
            break;
        }
        to_client.clear();
        phone
            .accept_step(&to_phone, &mut to_client)
            .map_err(|e| e.to_string())?;
        to_phone.clear();
        client
            .handshake(&to_client, &mut to_phone)
            .map_err(|e| e.to_string())?;
    }
    if client.ready() && client.cipher_name() == suite {
        Ok((client, phone))
    } else {
        Err(format!("the handshake ended on {}", client.cipher_name()))
    }
}

/// MB/s the head unit decrypts and encrypts records of `size` at.
fn tls(suite: &str, size: usize, budget: Duration) -> Result<(f64, f64), String> {
    let (mut client, mut phone) = pair(suite)?;
    let plain = vec![0x5a_u8; size];
    // The phone's records are made before the clock runs: about 2 MB a
    // batch, each record decrypted by its own call as a frame's is.
    let batch = (2_000_000 / size).max(1);
    let mut records: Vec<Vec<u8>> = vec![Vec::new(); batch];
    let mut out = Vec::new();
    let (mut bytes, mut time) = (0, Duration::ZERO);
    while time < budget {
        for r in &mut records {
            r.clear();
            phone.encrypt(&plain, r).map_err(|e| e.to_string())?;
        }
        let start = Instant::now();
        for r in &records {
            out.clear();
            client.decrypt(r, &mut out).map_err(|e| e.to_string())?;
        }
        time += start.elapsed();
        if out.len() != size {
            return Err("a record came back short".into());
        }
        bytes += batch * size;
    }
    let decrypt = rate(bytes, time);
    let (mut bytes, start) = (0, Instant::now());
    while start.elapsed() < budget {
        for _ in 0..batch {
            out.clear();
            client
                .encrypt(&plain, &mut out)
                .map_err(|e| e.to_string())?;
        }
        bytes += batch * size;
    }
    Ok((decrypt, rate(bytes, start.elapsed())))
}

/// MB/s CarPlay's stream cipher opens packets of `size` at.
fn carplay(size: usize, budget: Duration) -> f64 {
    let stream = lehu_cp::crypto::ChaChaStream::new(&[7; 32]);
    let nonce = [1u8; 12];
    let aad = [2u8; 8];
    let mut sealed = vec![0x5a_u8; size];
    let tag = stream.seal(&nonce, &aad, &mut sealed).expect("sealed");
    let batch = (2_000_000 / size).max(1);
    let mut body = vec![0u8; size];
    let (mut bytes, mut time) = (0, Duration::ZERO);
    while time < budget {
        let start = Instant::now();
        for _ in 0..batch {
            // Opened in place, so each packet is copied in again; the
            // session's arrives from the socket the same way.
            body.copy_from_slice(&sealed);
            assert!(stream.open_detached(&nonce, &aad, &mut body, &tag));
        }
        time += start.elapsed();
        bytes += batch * size;
    }
    rate(bytes, time)
}

/// MB/s the kernel's cipher encrypts records of `size` at, through its
/// socket.
fn af_alg(
    kind: &str,
    name: &str,
    key: &[u8],
    size: usize,
    budget: Duration,
) -> Result<f64, String> {
    let alg = Alg::open(kind, name, key).map_err(|e| e.to_string())?;
    let aead = kind == "aead";
    // TLS's 13 bytes of header are the AEAD's associated data.
    let aad = if aead { 13 } else { 0 };
    let iv = [3u8; 16];
    // GCM's nonce, CBC's block; ECB has none.
    let iv = match name {
        "ecb(aes)" => &iv[..0],
        _ if aead => &iv[..12],
        _ => &iv[..],
    };
    let input = vec![0x5a_u8; aad + size / 16 * 16];
    let mut out = vec![0u8; input.len() + 16];
    let batch = (2_000_000 / size).max(1);
    let (mut bytes, start) = (0, Instant::now());
    while start.elapsed() < budget {
        for _ in 0..batch {
            alg.encrypt(iv, aad, &input, &mut out)
                .map_err(|e| e.to_string())?;
        }
        bytes += batch * (input.len() - aad);
    }
    Ok(rate(bytes, start.elapsed()))
}

/// An ADTS file's access units, with its rate and channels.
fn adts(bytes: &[u8]) -> Option<(u32, u8, Vec<Vec<u8>>)> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let mut units = Vec::new();
    let mut format = None;
    let mut at = 0;
    while let Some(h) = bytes.get(at..at + 7) {
        if h[0] != 0xff || h[1] & 0xf6 != 0xf0 {
            return None;
        }
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        let len = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        let rate = *RATES.get(usize::from((h[2] >> 2) & 0xf))?;
        let channels = ((h[2] & 1) << 2) | (h[3] >> 6);
        format.get_or_insert((rate, channels));
        let unit = bytes.get(at + header..at + len)?;
        if unit.is_empty() {
            return None;
        }
        units.push(unit.to_vec());
        at += len;
    }
    let (rate, channels) = format?;
    Some((rate, channels, units))
}

/// How many times faster than it plays the decoder decodes the units,
/// with the decoder's name.
fn aac(
    rate: u32,
    channels: u8,
    units: &[Vec<u8>],
    float: bool,
    budget: Duration,
) -> Result<(String, f64), String> {
    let mut d = AacDecoder::with(rate, channels, float).map_err(|e| e.to_string())?;
    let mut seg = Segment::with_capacity(8192);
    let (mut frames, start) = (0usize, Instant::now());
    while start.elapsed() < budget {
        for unit in units {
            seg.clear();
            frames += d.decode(unit, &mut seg).map_err(|e| e.to_string())?;
        }
    }
    let played = frames as f64 / f64::from(rate);
    Ok((d.name(), played / start.elapsed().as_secs_f64()))
}

/// One line of the TLS table.
fn tls_line(suite: &str, budget: Duration) {
    let mut line = format!("  {suite:<30}");
    for size in SIZES {
        match tls(suite, size, budget) {
            Ok((dec, enc)) => line += &format!(" {dec:>10.1} {enc:>10.1}"),
            Err(e) => {
                line += &format!("  {e}");
                break;
            }
        }
    }
    println!("{line}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: f64 = arg(&args, "--seconds")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let budget = Duration::from_secs_f64(seconds.clamp(0.05, 60.0));
    let features = Features::detect();
    let kernel = kcrypto::probe();
    let paths = Paths::choose(features, Build::this(), kernel.engine_cbc());
    println!("cpu ({}): {features}", std::env::consts::ARCH);
    println!("paths this build takes: {paths}");
    println!("kernel crypto: {kernel}");

    println!();
    println!("Android Auto, TLS 1.2 records through libssl (MB/s, one core)");
    println!(
        "  {:<30} {:>10} {:>10} {:>10} {:>10}",
        "", "decrypt", "encrypt", "decrypt", "encrypt"
    );
    println!(
        "  {:<30} {:>10} {:>10} {:>10} {:>10}",
        "cipher", "1400 B", "1400 B", "16384 B", "16384 B"
    );
    for suite in SUITES {
        tls_line(suite, budget);
    }
    // From here on every AES-CBC of the process is the kernel's.
    match lehu_aa::afalg::enable() {
        Ok(driver) => {
            let whose = if kernel.engine_cbc() {
                "an engine's"
            } else {
                "the kernel's software, no engine"
            };
            println!("  with their AES by the kernel's {driver} ({whose}):");
            for suite in ENGINE_SUITES {
                tls_line(suite, budget);
            }
        }
        Err(why) => println!("  the kernel's AES is not measured: {why}"),
    }

    println!();
    println!("CarPlay, ChaCha20-Poly1305 in Rust, the cipher its protocol fixes (MB/s)");
    println!(
        "  {:<30} {:>10.1} {:>21.1}",
        "open in place",
        carplay(SIZES[0], budget),
        carplay(SIZES[1], budget)
    );

    println!();
    println!("Kernel AES through AF_ALG, a sendmsg and a read a record (MB/s, encrypt)");
    if kernel.af_alg {
        if kernel.engines.is_empty() {
            println!("  no engine's driver: this is the kernel's software and the system calls");
        } else {
            println!("  an engine's drivers: {}", kernel.engines.join(", "));
        }
        let text = std::fs::read_to_string("/proc/crypto").unwrap_or_default();
        for (kind, name) in [
            ("skcipher", "ecb(aes)"),
            ("skcipher", "cbc(aes)"),
            ("aead", "gcm(aes)"),
        ] {
            let driver = kcrypto::driver_of(&text, name).unwrap_or_default();
            let mut line = format!("  {:<30}", format!("{name} {driver}"));
            for size in SIZES {
                match af_alg(kind, name, &[9; 16], size, budget) {
                    Ok(r) => line += &format!(" {r:>10.1} {:>10}", ""),
                    Err(e) => {
                        line += &format!("  not there: {e}");
                        break;
                    }
                }
            }
            println!("{}", line.trim_end());
        }
    } else {
        println!("  no AF_ALG socket on this kernel (CONFIG_CRYPTO_USER_API)");
    }

    println!();
    // One raw AAC-LC unit of digital silence, 48 kHz stereo.
    let silence = (48000, 2, vec![vec![0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c]]);
    let (what, (rate, channels, units)) = match arg(&args, "--aac") {
        Some(path) => match std::fs::read(path).ok().and_then(|b| adts(&b)) {
            Some(music) => (path.to_string(), music),
            None => {
                println!("{path}: not an ADTS file");
                ("silence (music costs more)".to_string(), silence)
            }
        },
        None => (
            "silence (music costs more; --aac FILE.aac)".to_string(),
            silence,
        ),
    };
    println!("AAC-LC decoding, {rate} Hz, {channels} channels: {what}");
    println!(
        "  {:<30} {:>10} {:>21}",
        "decoder", "x as it plays", "% of a core, playing"
    );
    let mut names = Vec::new();
    for float in [false, true] {
        match aac(rate, channels, &units, float, budget) {
            Ok((name, _)) if names.contains(&name) => {
                println!("  (this libavcodec has no other decoder than {name})");
            }
            Ok((name, speed)) => {
                println!("  {name:<30} {speed:>10.0} {:>21.2}", 100.0 / speed);
                names.push(name);
            }
            Err(e) => println!("  no decoder: {e}"),
        }
    }
    let opus = lehu_audio::opus_version();
    if !opus.is_empty() {
        let build = if lehu_audio::opus_is_fixed(&opus) {
            "fixed point"
        } else {
            "float"
        };
        println!("Opus: {opus}, a {build} build (the image's choice)");
    }
}
