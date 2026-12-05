// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The kernel's crypto, as a program reaches it: AF_ALG sockets, and which
//! of its AES drivers belong to an engine of the SoC rather than to the
//! CPU.
//!
//! Nothing of a session goes through here. [`probe`] says at start what the
//! kernel has, for the log, and [`Alg`] is what the benchmark measures
//! (`lehu/examples/hwbench.rs`): a cipher behind a socket costs two system
//! calls and two copies a record, whoever computes it, so an engine has to
//! be measured on the board before any traffic is given to it. The engines
//! of these SoCs carry AES in ECB and CBC and the hashes; none carries GCM
//! or ChaCha20, the two a phone's stream is in.

use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// What the kernel offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// An AF_ALG socket opens (CONFIG_CRYPTO_USER_API).
    pub af_alg: bool,
    /// `cbc(aes)` binds (CONFIG_CRYPTO_USER_API_SKCIPHER).
    pub cbc: bool,
    /// `gcm(aes)` binds (CONFIG_CRYPTO_USER_API_AEAD).
    pub gcm: bool,
    /// The drivers of `/proc/crypto` that carry AES and are not software:
    /// "cbc-aes-sun8i-ce" and the like.
    pub engines: Vec<String>,
}

/// Asked once at start.
pub fn probe() -> Report {
    let engines = std::fs::read_to_string("/proc/crypto")
        .map(|text| engines_in(&text))
        .unwrap_or_default();
    Report {
        af_alg: socket().is_ok(),
        cbc: bound("skcipher", "cbc(aes)").is_ok(),
        gcm: bound("aead", "gcm(aes)").is_ok(),
        engines,
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let yn = |b: bool| if b { "yes" } else { "no" };
        if self.af_alg {
            write!(
                f,
                "AF_ALG opens (cbc(aes) {}, gcm(aes) {})",
                yn(self.cbc),
                yn(self.gcm)
            )?;
        } else {
            f.write_str("no AF_ALG")?;
        }
        if self.engines.is_empty() {
            f.write_str("; no engine carries AES, software drivers only")?;
        } else {
            write!(f, "; an engine carries AES: {}", self.engines.join(", "))?;
        }
        f.write_str("; not used, sessions stay on the library's ciphers")
    }
}

/// The AES drivers of a `/proc/crypto` text that are not the kernel's own
/// software: the generic and library ones, the templates built over other
/// drivers ("cbc(aes-generic)"), and those written for a CPU's instructions
/// ("gcm-aes-ce", "ctr-aes-neonbs", "aes-aesni"). What is left is an
/// engine's ("ecb-aes-sun8i-ce", "cbc-aes-sun4i-ss").
pub fn engines_in(proc_crypto: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for block in proc_crypto.split("\n\n") {
        let field = |key: &str| {
            block.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                (k.trim() == key).then(|| v.trim())
            })
        };
        let (Some(name), Some(driver)) = (field("name"), field("driver")) else {
            continue;
        };
        if name.contains("aes") && !software(driver) && !found.iter().any(|d| d == driver) {
            found.push(driver.to_string());
        }
    }
    found
}

fn software(driver: &str) -> bool {
    const ENDS: [&str; 12] = [
        "-generic",
        "-lib",
        "aes-ce",
        "sha256-ce",
        "-neon",
        "-neonbs",
        "-arm",
        "-arm64",
        "-asm",
        "-aesni",
        "-fixed-time",
        "-scalar",
    ];
    const HOLDS: [&str; 6] = ["avx", "sse", "vaes", "riscv64", "zvk", "ppc"];
    driver.contains('(')
        || driver.starts_with("__")
        || ENDS.iter().any(|e| driver.ends_with(e))
        || HOLDS.iter().any(|h| driver.contains(h))
}

fn socket() -> io::Result<OwnedFd> {
    // SAFETY: a plain socket call; the descriptor is owned from here.
    let fd = unsafe { libc::socket(libc::AF_ALG, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh descriptor nothing else holds.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// An AF_ALG socket bound to an algorithm: "skcipher" and "cbc(aes)".
fn bound(kind: &str, name: &str) -> io::Result<OwnedFd> {
    let fd = socket()?;
    // SAFETY: all zeroes is a valid sockaddr_alg.
    let mut addr: libc::sockaddr_alg = unsafe { std::mem::zeroed() };
    addr.salg_family = libc::AF_ALG as libc::sa_family_t;
    if kind.len() >= addr.salg_type.len() || name.len() >= addr.salg_name.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    addr.salg_type[..kind.len()].copy_from_slice(kind.as_bytes());
    addr.salg_name[..name.len()].copy_from_slice(name.as_bytes());
    // SAFETY: addr is a whole sockaddr_alg of the length given.
    let r = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const addr).cast(),
            size_of::<libc::sockaddr_alg>() as libc::socklen_t,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// The longest IV taken (AES's block).
const IV_MAX: usize = 16;

/// A keyed cipher of the kernel behind its socket, for the benchmark.
pub struct Alg {
    /// Kept open: the operation socket lives off it.
    _algorithm: OwnedFd,
    op: OwnedFd,
    aead: bool,
}

impl Alg {
    /// `kind` "skcipher" or "aead"; an AEAD's tag is 16 bytes.
    pub fn open(kind: &str, name: &str, key: &[u8]) -> io::Result<Self> {
        let algorithm = bound(kind, name)?;
        let aead = kind == "aead";
        let check = |r: libc::c_int| {
            if r < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        };
        // SAFETY: key is readable for its length.
        check(unsafe {
            libc::setsockopt(
                algorithm.as_raw_fd(),
                libc::SOL_ALG,
                libc::ALG_SET_KEY,
                key.as_ptr().cast(),
                key.len() as libc::socklen_t,
            )
        })?;
        if aead {
            // SAFETY: the tag length travels as the option's length.
            check(unsafe {
                libc::setsockopt(
                    algorithm.as_raw_fd(),
                    libc::SOL_ALG,
                    libc::ALG_SET_AEAD_AUTHSIZE,
                    std::ptr::null(),
                    16,
                )
            })?;
        }
        // SAFETY: accept on a bound AF_ALG socket takes no address.
        let op = unsafe {
            libc::accept4(
                algorithm.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        check(op)?;
        Ok(Self {
            _algorithm: algorithm,
            // SAFETY: op is a fresh descriptor nothing else holds.
            op: unsafe { OwnedFd::from_raw_fd(op) },
            aead,
        })
    }

    /// Encrypt `input` into `out`: one `sendmsg` and one `read`, as a
    /// record would cost. For an AEAD the first `aad` bytes of `input`
    /// are only authenticated and `out` takes them, the ciphertext and
    /// the 16-byte tag; for a block mode `input` is whole blocks. Bytes
    /// written.
    pub fn encrypt(
        &self,
        iv: &[u8],
        aad: usize,
        input: &[u8],
        out: &mut [u8],
    ) -> io::Result<usize> {
        if iv.len() > IV_MAX || aad > input.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let u32_space = unsafe { libc::CMSG_SPACE(4) } as usize;
        let iv_len = 4 + iv.len();
        let iv_space = unsafe { libc::CMSG_SPACE(iv_len as u32) } as usize;
        // Three headers at most; u64 for the alignment a header needs.
        let mut control = [0u64; 16];
        let control_len = u32_space + iv_space + if self.aead { u32_space } else { 0 };
        assert!(control_len <= size_of_val(&control));
        let mut iov = libc::iovec {
            iov_base: input.as_ptr().cast_mut().cast(),
            iov_len: input.len(),
        };
        // SAFETY: all zeroes is a valid msghdr.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control_len as _;
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        // SAFETY: the control buffer is zeroed, aligned and long enough
        // for the headers counted above; each header's data is written
        // within the space CMSG_SPACE gave it.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&raw const msg);
            (*c).cmsg_level = libc::SOL_ALG;
            (*c).cmsg_type = libc::ALG_SET_OP;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            libc::CMSG_DATA(c)
                .cast::<u32>()
                .write_unaligned(libc::ALG_OP_ENCRYPT as u32);
            c = libc::CMSG_NXTHDR(&raw const msg, c);
            (*c).cmsg_level = libc::SOL_ALG;
            (*c).cmsg_type = libc::ALG_SET_IV;
            (*c).cmsg_len = libc::CMSG_LEN(iv_len as u32) as _;
            let data = libc::CMSG_DATA(c);
            data.cast::<u32>().write_unaligned(iv.len() as u32);
            std::ptr::copy_nonoverlapping(iv.as_ptr(), data.add(4), iv.len());
            if self.aead {
                c = libc::CMSG_NXTHDR(&raw const msg, c);
                (*c).cmsg_level = libc::SOL_ALG;
                (*c).cmsg_type = libc::ALG_SET_AEAD_ASSOCLEN;
                (*c).cmsg_len = libc::CMSG_LEN(4) as _;
                libc::CMSG_DATA(c).cast::<u32>().write_unaligned(aad as u32);
            }
        }
        // SAFETY: msg points at the live control buffer and iovec.
        let sent = unsafe { libc::sendmsg(self.op.as_raw_fd(), &raw const msg, 0) };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        if sent as usize != input.len() {
            return Err(io::Error::other("AF_ALG took a part of the record"));
        }
        let want = input.len() + if self.aead { 16 } else { 0 };
        if out.len() < want {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: out is writable for `want` bytes.
        let got = unsafe { libc::read(self.op.as_raw_fd(), out.as_mut_ptr().cast(), want) };
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(got as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the F133-B's kernel lists it today: software only.
    const SOFTWARE: &str = "\
name         : ccm(aes)
driver       : ccm_base(ctr(aes-generic),cbcmac(aes-generic))
module       : kernel
priority     : 100
type         : aead
async        : no

name         : aes
driver       : aes-generic
module       : kernel
priority     : 100
type         : cipher

name         : aes
driver       : aes-lib
module       : kernel
type         : cipher

name         : sha256
driver       : sha256-lib
module       : kernel
type         : shash
";

    /// With the D1's crypto engine driver (sun8i-ce) loaded, and an
    /// AArch64 CPU's own drivers, which are not an engine.
    const ENGINE: &str = "\
name         : cbc(aes)
driver       : cbc-aes-sun8i-ce
module       : kernel
priority     : 400
type         : skcipher
async        : yes

name         : ecb(aes)
driver       : ecb-aes-sun8i-ce
module       : kernel
priority     : 400
type         : skcipher
async        : yes

name         : cbc(aes)
driver       : cbc-aes-sun8i-ce
module       : kernel
type         : skcipher

name         : sha256
driver       : sha256-sun8i-ce
module       : kernel
type         : ahash

name         : gcm(aes)
driver       : gcm-aes-ce
module       : aes_ce_blk
type         : aead

name         : ctr(aes)
driver       : ctr-aes-neonbs
type         : skcipher

name         : __cbc(aes)
driver       : __cbc-aes-thing
type         : skcipher

name         : aes
driver       : aes-arm64
type         : cipher
";

    #[test]
    fn only_an_engines_aes_drivers_are_named() {
        assert!(engines_in(SOFTWARE).is_empty());
        assert_eq!(
            engines_in(&format!("{SOFTWARE}\n{ENGINE}")),
            ["cbc-aes-sun8i-ce", "ecb-aes-sun8i-ce"]
        );
        assert!(engines_in("").is_empty());
        assert!(engines_in("name : aes\n\ndriver : x\n").is_empty());
    }

    #[test]
    fn the_report_says_what_was_found_and_that_it_is_not_used() {
        let none = Report::default().to_string();
        assert!(
            none.starts_with("no AF_ALG; no engine carries AES"),
            "{none}"
        );
        assert!(none.ends_with("not used, sessions stay on the library's ciphers"));
        let some = Report {
            af_alg: true,
            cbc: true,
            gcm: false,
            engines: engines_in(ENGINE),
        }
        .to_string();
        assert!(
            some.starts_with("AF_ALG opens (cbc(aes) yes, gcm(aes) no); an engine carries AES: cbc-aes-sun8i-ce, ecb-aes-sun8i-ce;"),
            "{some}"
        );
    }

    /// Where the kernel has AF_ALG and CBC, the socket's AES is AES
    /// (NIST SP 800-38A, F.2.1).
    #[test]
    fn a_kernel_cipher_encrypts_when_there_is_one() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let Ok(alg) = Alg::open("skcipher", "cbc(aes)", &key) else {
            eprintln!("no AF_ALG cbc(aes) on this host: skipped");
            assert!(!probe().cbc);
            return;
        };
        assert!(probe().af_alg && probe().cbc);
        let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
        let plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let mut out = [0u8; 16];
        assert_eq!(alg.encrypt(&iv, 0, &plain, &mut out).unwrap(), 16);
        assert_eq!(
            out,
            [
                0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
                0x19, 0x7d
            ]
        );
        assert!(alg.encrypt(&[0; 17], 0, &plain, &mut out).is_err());
        if let Ok(gcm) = Alg::open("aead", "gcm(aes)", &key) {
            let mut sealed = [0u8; 13 + 32 + 16];
            let n = gcm
                .encrypt(&iv[..12], 13, &[7u8; 13 + 32], &mut sealed)
                .unwrap();
            assert_eq!(n, sealed.len());
            assert_eq!(sealed[..13], [7u8; 13]);
            assert_ne!(sealed[13..45], [7u8; 32]);
        }
    }
}
