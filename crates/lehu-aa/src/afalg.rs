// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! AES-CBC by the kernel: OpenSSL's own `afalg` engine, made the default
//! for the AES-CBC ciphers, so that the TLS suites built on them
//! (`tls::ENGINE_FIRST`) have their AES computed behind an AF_ALG socket,
//! by a crypto engine of the SoC where the kernel has its driver.
//!
//! The engine is OpenSSL's, loaded from its engines directory
//! (`engines-3/afalg.so`); nothing of the cipher is written here. Its cost
//! a record is one `sendmsg`, one `io_submit`, one `read` of an eventfd and
//! one `io_getevents`, whatever the record's size up to TLS's 16 KB (the
//! kernel takes 64 KB a request), with one copy in and one out. The MAC of
//! those suites, HMAC-SHA1 or HMAC-SHA256, stays libcrypto's software.
//!
//! Two things about it are process-wide, because OpenSSL's table of default
//! engines is: once enabled, every AES-CBC of the process goes to the
//! kernel (wired CarPlay's lockdown link, should the phone pick a CBC
//! suite there; CarPlay Ultra's AES-CMAC), and it stays enabled. That is
//! why it is enabled only when a session is to offer those suites, and why
//! this module keeps the one piece of state there is. libcrypto's engine
//! functions are looked up when asked for rather than linked, so a
//! libcrypto built without engines is a reason to fall back, not a
//! program that does not start.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

use openssl::symm::{Cipher, Crypter, Mode};

type Engine = *mut c_void;

/// What enabling came to: the kernel driver behind `cbc(aes)`, or why not.
static STATE: OnceLock<Result<String, String>> = OnceLock::new();

/// A function of libcrypto by name, if this libcrypto has it.
fn symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: a lookup among the libraries already loaded; the name is a
    // C string.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

/// Make the kernel's AES-CBC OpenSSL's default, once for the process. The
/// driver the kernel has behind `cbc(aes)` on success; why not otherwise,
/// and then nothing was changed.
pub fn enable() -> Result<&'static str, &'static str> {
    STATE
        .get_or_init(load)
        .as_ref()
        .map(String::as_str)
        .map_err(String::as_str)
}

/// The kernel driver that carries AES-CBC, once [`enable`] has succeeded.
pub fn driver() -> Option<&'static str> {
    STATE.get()?.as_ref().ok().map(String::as_str)
}

/// Whether a negotiated suite's cipher is one the engine carries: AES in
/// CBC, which is every AES suite that is not GCM or CCM.
pub fn carries(suite: &str) -> bool {
    suite.contains("AES") && !suite.contains("GCM") && !suite.contains("CCM")
}

fn load() -> Result<String, String> {
    openssl::init();
    let missing = || "this libcrypto was built without engines".to_string();
    let by_id = symbol(c"ENGINE_by_id").ok_or_else(missing)?;
    let init = symbol(c"ENGINE_init").ok_or_else(missing)?;
    let set_default = symbol(c"ENGINE_set_default_ciphers").ok_or_else(missing)?;
    let unregister = symbol(c"ENGINE_unregister_ciphers").ok_or_else(missing)?;
    // SAFETY: the symbols are libcrypto's functions of these names, whose
    // C signatures (openssl/engine.h) are the ones written here.
    let (by_id, init, set_default, unregister) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_char) -> Engine>(
                by_id,
            ),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Engine) -> c_int>(init),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Engine) -> c_int>(set_default),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Engine)>(unregister),
        )
    };
    let errors = |what: &str| {
        let stack = openssl::error::ErrorStack::get();
        match stack.errors().first() {
            Some(e) => format!("{what} ({})", e.reason().unwrap_or("no reason given")),
            None => what.to_string(),
        }
    };
    // SAFETY: a C string in; a counted reference or null out. The engine
    // is kept for the life of the process: never freed.
    let engine = unsafe { by_id(c"afalg".as_ptr()) };
    if engine.is_null() {
        return Err(errors(
            "OpenSSL's afalg engine does not load: not installed (engines-3/afalg.so), \
             or the kernel has no AF_ALG sockets or no AIO",
        ));
    }
    // SAFETY: a live engine.
    if unsafe { init(engine) } != 1 {
        return Err(errors("OpenSSL's afalg engine does not start"));
    }
    // SAFETY: a live, initialised engine.
    if unsafe { set_default(engine) } != 1 {
        return Err(errors("OpenSSL's afalg engine does not take the ciphers"));
    }
    // What it computes must be AES before a session is given to it.
    if let Err(why) = self_test() {
        // SAFETY: the same engine; its ciphers leave the default table.
        unsafe { unregister(engine) };
        return Err(format!("the kernel's cbc(aes) fails its check: {why}"));
    }
    Ok(lehu_core::kcrypto::probe()
        .cbc_driver
        .unwrap_or_else(|| "cbc(aes)".to_string()))
}

/// AES-128-CBC of two blocks against NIST SP 800-38A, F.2.1, both ways,
/// through the same libcrypto calls a session's records take.
fn self_test() -> Result<(), String> {
    const KEY: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    const PLAIN: [u8; 32] = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a, 0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf,
        0x8e, 0x51,
    ];
    const SEALED: [u8; 32] = [
        0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19,
        0x7d, 0x50, 0x86, 0xcb, 0x9b, 0x50, 0x72, 0x19, 0xee, 0x95, 0xdb, 0x11, 0x3a, 0x91, 0x76,
        0x78, 0xb2,
    ];
    let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
    let run = |mode: Mode, input: &[u8; 32]| -> Result<Vec<u8>, String> {
        let mut c = Crypter::new(Cipher::aes_128_cbc(), mode, &KEY, Some(&iv))
            .map_err(|e| e.to_string())?;
        c.pad(false);
        let mut out = vec![0u8; 48];
        let mut n = c.update(input, &mut out).map_err(|e| e.to_string())?;
        n += c.finalize(&mut out[n..]).map_err(|e| e.to_string())?;
        out.truncate(n);
        Ok(out)
    };
    if run(Mode::Encrypt, &PLAIN)? != SEALED {
        return Err("it encrypts to something else".into());
    }
    if run(Mode::Decrypt, &SEALED)? != PLAIN {
        return Err("it decrypts to something else".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suites_the_engine_carries_are_the_cbc_ones() {
        assert!(carries("ECDHE-RSA-AES128-SHA"));
        assert!(carries("ECDHE-RSA-AES256-SHA384"));
        assert!(!carries("ECDHE-RSA-AES128-GCM-SHA256"));
        assert!(!carries("ECDHE-RSA-CHACHA20-POLY1305"));
        assert!(!carries("AES128-CCM"));
        assert!(!carries("none"));
    }

    /// Enabling is settled once, and says the same every time after.
    #[test]
    fn enabling_is_settled_once() {
        let first = enable();
        assert_eq!(enable(), first);
        match first {
            Ok(name) => {
                assert!(!name.is_empty());
                assert_eq!(driver(), Some(name));
            }
            Err(why) => {
                eprintln!("no afalg engine on this host: {why}");
                assert_eq!(driver(), None);
            }
        }
    }

    /// With the engine the default, AES-CBC of the process is still AES:
    /// a record's worth against the `openssl` program, which runs apart
    /// and computes in software.
    #[test]
    fn the_kernels_cbc_is_the_librarys_cbc() {
        if enable().is_err() {
            eprintln!("no afalg engine on this host: skipped");
            return;
        }
        let key = [0x42u8; 16];
        let iv = [0x24u8; 16];
        let plain: Vec<u8> = (0..16384u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut c = Crypter::new(Cipher::aes_128_cbc(), Mode::Encrypt, &key, Some(&iv)).unwrap();
        c.pad(false);
        let mut ours = vec![0u8; plain.len() + 16];
        let mut n = c.update(&plain, &mut ours).unwrap();
        n += c.finalize(&mut ours[n..]).unwrap();
        ours.truncate(n);
        assert_eq!(ours.len(), plain.len());

        let dir = std::env::temp_dir().join(format!("lehu-afalg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("plain");
        std::fs::write(&input, &plain).unwrap();
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let reference = std::process::Command::new("openssl")
            .args(["enc", "-aes-128-cbc", "-nopad", "-K"])
            .arg(hex(&key))
            .arg("-iv")
            .arg(hex(&iv))
            .arg("-in")
            .arg(&input)
            .output();
        let _ = std::fs::remove_dir_all(&dir);
        match reference {
            Ok(out) if out.status.success() => assert_eq!(ours, out.stdout),
            _ => eprintln!("no openssl program on this host: the reference is skipped"),
        }
    }
}
