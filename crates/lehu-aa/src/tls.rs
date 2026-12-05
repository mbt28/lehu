// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! The TLS 1.2 client the GAL session runs inside its frames.
//!
//! Nothing here touches a socket: the records travel as the payload of
//! encrypted frames, so OpenSSL is driven over an in-memory stream the way
//! the C++ drove it over memory BIOs. Ciphertext from the phone is fed in,
//! the ciphertext OpenSSL produces is taken out, and the plaintext is read
//! straight into the caller's reassembly buffer. The phone does not verify
//! our certificate against a public CA and we do not verify its.
//!
//! The cipher is the costly part on a CPU without AES instructions:
//! FastCarPlay measured AES-128-GCM at 39 % of the F1C200s's core against
//! 10 % for ChaCha20-Poly1305, which libssl carries ARMv4 assembly for.
//! With the instructions it is the other way round, AES-GCM the cheaper
//! one. The phone prefers AES-GCM by server preference and takes ChaCha20
//! only when we offer nothing else, hence [`Suites`]: ChaCha20 alone where
//! the CPU has no AES and carry-less multiply, AES-GCM first where it has
//! (`android-auto.cipher` says otherwise). libssl finds the instructions
//! by itself; all that is chosen here is what the phone may pick from.
//!
//! A CPU without the instructions may still sit beside a crypto engine of
//! its SoC that the kernel drives. Such engines carry AES in CBC, not GCM,
//! so there the AES-CBC suites are offered first with their AES sent to the
//! kernel (`afalg`), and ChaCha20 after them: a phone that takes none of
//! them is served as before, in the same handshake.

use std::io::{self, Read, Write};

use openssl::pkey::PKey;
use openssl::ssl::{ErrorCode, Ssl, SslContext, SslMethod, SslStream, SslVerifyMode, SslVersion};
use openssl::x509::X509;

use lehu_core::cpu::Paths;
use lehu_core::settings::Cipher;

use crate::cert;

/// The largest TLS record's plaintext: how much one `ssl_read` can yield.
const RECORD: usize = 16 * 1024;

/// The cipher list that leaves the phone only ChaCha20-Poly1305.
pub const CHACHA20_ONLY: &str = "ECDHE-RSA-CHACHA20-POLY1305";

/// AES-GCM first, ChaCha20 after it, then the rest of libssl's own list
/// (the same suites as its default, in this order), so that no phone the
/// default list served is turned away.
pub const AES_FIRST: &str = "ECDHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-AES256-GCM-SHA384:\
ECDHE-RSA-CHACHA20-POLY1305:ALL:!COMPLEMENTOFDEFAULT:!eNULL";

/// The suites whose cipher is AES in CBC, which is what a crypto engine
/// behind the kernel's sockets carries; their MAC is HMAC in software, so
/// those with SHA-1, the cheaper one, come first.
pub const ENGINE_ONLY: &str = "ECDHE-RSA-AES128-SHA:ECDHE-RSA-AES256-SHA:\
ECDHE-RSA-AES128-SHA256:ECDHE-RSA-AES256-SHA384";

/// Those, then ChaCha20-Poly1305 and nothing else: a phone that takes no
/// CBC suite ends on the cipher it was offered alone before.
pub const ENGINE_FIRST: &str = "ECDHE-RSA-AES128-SHA:ECDHE-RSA-AES256-SHA:\
ECDHE-RSA-AES128-SHA256:ECDHE-RSA-AES256-SHA384:ECDHE-RSA-CHACHA20-POLY1305";

/// What the phone is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suites {
    /// ChaCha20-Poly1305 alone: the software cipher.
    Chacha20,
    /// AES-GCM first: the one the CPU's instructions carry.
    AesFirst,
    /// The AES-CBC suites first, their AES by the kernel, then ChaCha20.
    EngineFirst,
    /// The AES-CBC suites alone: only to find out, with a phone at hand,
    /// whether it takes one of them at all (the `aa` example).
    EngineOnly,
}

impl Suites {
    /// By the setting, and for `auto` by what the hardware carries: the
    /// CPU's instructions first, then an engine behind the kernel, then
    /// neither (`lehu_core::cpu::Paths`). An engine's suites still have
    /// to be made ready ([`Suites::ready`]).
    pub fn choose(setting: Cipher, paths: Paths) -> Self {
        match setting {
            Cipher::Chacha20 => Suites::Chacha20,
            Cipher::Aes => Suites::AesFirst,
            Cipher::Engine => Suites::EngineFirst,
            Cipher::Auto if paths.aes => Suites::AesFirst,
            Cipher::Auto if paths.engine => Suites::EngineFirst,
            Cipher::Auto => Suites::Chacha20,
        }
    }

    /// Whether these suites count on the kernel for their AES.
    pub fn engine(self) -> bool {
        matches!(self, Suites::EngineFirst | Suites::EngineOnly)
    }

    /// The suites to offer in fact: an engine's need OpenSSL's afalg
    /// engine enabled, and where that fails it is ChaCha20 alone, with
    /// the reason to log.
    pub fn ready(self) -> (Self, Option<String>) {
        self.ready_with(|| crate::afalg::enable().map(|_| ()).map_err(String::from))
    }

    /// The same with the enabling given, for the tests.
    pub fn ready_with(self, enable: impl FnOnce() -> Result<(), String>) -> (Self, Option<String>) {
        if !self.engine() {
            return (self, None);
        }
        match enable() {
            Ok(()) => (self, None),
            Err(why) => (Suites::Chacha20, Some(why)),
        }
    }

    pub fn list(self) -> &'static str {
        match self {
            Suites::Chacha20 => CHACHA20_ONLY,
            Suites::AesFirst => AES_FIRST,
            Suites::EngineFirst => ENGINE_FIRST,
            Suites::EngineOnly => ENGINE_ONLY,
        }
    }

    /// For the log.
    pub fn words(self) -> &'static str {
        match self {
            Suites::Chacha20 => "ChaCha20-Poly1305 alone",
            Suites::AesFirst => "AES-GCM first, then ChaCha20-Poly1305",
            Suites::EngineFirst => "AES-CBC by the kernel first, then ChaCha20-Poly1305",
            Suites::EngineOnly => "AES-CBC by the kernel alone",
        }
    }
}

/// Ciphertext both ways, in memory. OpenSSL reads the phone's bytes from
/// `incoming` and writes its own into `outgoing`; a read with nothing
/// pending says "would block", which OpenSSL reports as `WANT_READ`.
#[derive(Default)]
pub struct MemStream {
    incoming: Vec<u8>,
    pos: usize,
    outgoing: Vec<u8>,
}

impl MemStream {
    fn feed(&mut self, bytes: &[u8]) {
        if self.pos == self.incoming.len() {
            self.incoming.clear();
            self.pos = 0;
        }
        self.incoming.extend_from_slice(bytes);
    }

    fn drain_into(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.outgoing);
        self.outgoing.clear();
    }
}

impl Read for MemStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pending = &self.incoming[self.pos..];
        if pending.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = pending.len().min(buf.len());
        buf[..n].copy_from_slice(&pending[..n]);
        self.pos += n;
        Ok(n)
    }
}

impl Write for MemStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.outgoing.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<openssl::error::ErrorStack> for Error {
    fn from(e: openssl::error::ErrorStack) -> Self {
        Error(e.to_string())
    }
}

impl From<openssl::ssl::Error> for Error {
    fn from(e: openssl::ssl::Error) -> Self {
        Error(e.to_string())
    }
}

pub struct Tls {
    stream: SslStream<MemStream>,
    done: bool,
}

/// A TLS 1.2 client context carrying the head unit certificate.
pub fn client_context(suites: Suites) -> Result<SslContext, Error> {
    let mut b = SslContext::builder(SslMethod::tls_client())?;
    b.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    b.set_max_proto_version(Some(SslVersion::TLS1_2))?;
    b.set_verify(SslVerifyMode::NONE);
    b.set_cipher_list(suites.list())?;
    let cert = X509::from_pem(cert::HU_CERT_PEM.as_bytes())?;
    let key = PKey::private_key_from_pem(cert::HU_KEY_PEM.as_bytes())?;
    b.set_certificate(&cert)?;
    b.set_private_key(&key)?;
    Ok(b.build())
}

impl Tls {
    pub fn new(suites: Suites) -> Result<Self, Error> {
        let ctx = client_context(suites)?;
        Self::from_ssl(Ssl::new(&ctx)?)
    }

    /// A session over any configured `Ssl`, for the test server as well.
    pub fn from_ssl(ssl: Ssl) -> Result<Self, Error> {
        Ok(Self {
            stream: SslStream::new(ssl, MemStream::default())?,
            done: false,
        })
    }

    pub fn ready(&self) -> bool {
        self.done
    }

    /// One handshake step as the client: feed the phone's record (empty
    /// for the first step), append our records to `out`. True once the
    /// handshake is complete.
    pub fn handshake(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<bool, Error> {
        self.step(input, out, true)
    }

    /// The same as the server (tests).
    pub fn accept_step(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<bool, Error> {
        self.step(input, out, false)
    }

    fn step(&mut self, input: &[u8], out: &mut Vec<u8>, client: bool) -> Result<bool, Error> {
        if self.done {
            return Ok(true);
        }
        self.stream.get_mut().feed(input);
        let r = if client {
            self.stream.connect()
        } else {
            self.stream.accept()
        };
        match r {
            Ok(()) => self.done = true,
            Err(e) if e.code() == ErrorCode::WANT_READ || e.code() == ErrorCode::WANT_WRITE => {}
            Err(e) => return Err(Error(format!("handshake: {e}"))),
        }
        self.stream.get_mut().drain_into(out);
        Ok(self.done)
    }

    /// Ciphertext in, plaintext appended to `out`, which grows by the
    /// record size at most once per record and keeps its capacity.
    ///
    /// libssl writes into the vector's spare room, which is not filled
    /// first: zeroing a record's worth before every read, twice a call,
    /// cost more than the cipher did on a small record (the size-tuned
    /// build fills byte by byte).
    pub fn decrypt(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.stream.get_mut().feed(input);
        loop {
            let start = out.len();
            out.reserve(RECORD);
            let room = &mut out.spare_capacity_mut()[..RECORD];
            match self.stream.ssl_read_uninit(room) {
                Ok(0) => return Err(Error("the phone closed the TLS session".into())),
                // SAFETY: libssl wrote n bytes, n <= RECORD, at `start`,
                // within the capacity reserved above.
                Ok(n) => unsafe { out.set_len(start + n.min(RECORD)) },
                Err(e) if e.code() == ErrorCode::WANT_READ => return Ok(()),
                Err(e) => return Err(Error(format!("decrypt: {e}"))),
            }
        }
    }

    /// Plaintext in, ciphertext appended to `out`.
    pub fn encrypt(&mut self, plain: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        let mut done = 0;
        while done < plain.len() {
            let n = self
                .stream
                .ssl_write(&plain[done..])
                .map_err(|e| Error(format!("encrypt: {e}")))?;
            if n == 0 {
                return Err(Error("encrypt: nothing written".into()));
            }
            done += n;
        }
        self.stream.get_mut().drain_into(out);
        Ok(())
    }

    /// The kernel driver that computes the negotiated cipher's AES, when
    /// the kernel does: a CBC suite, with OpenSSL's afalg engine enabled.
    pub fn kernel_driver(&self) -> Option<&'static str> {
        crate::afalg::driver().filter(|_| crate::afalg::carries(self.cipher_name()))
    }

    /// The negotiated cipher and who carries it, for the log.
    pub fn cipher_words(&self) -> String {
        let name = self.cipher_name();
        match self.kernel_driver() {
            Some(driver) => format!("{name}, its AES by the kernel's {driver}"),
            None => name.to_string(),
        }
    }

    /// The negotiated cipher, for the log.
    pub fn cipher_name(&self) -> &'static str {
        self.stream
            .ssl()
            .current_cipher()
            .map(|c| c.name())
            .unwrap_or("none")
    }
}

/// The phone's end for the tests and the benchmark: a server with the same
/// certificate, so the two can shake hands in process. It takes the first
/// of the client's suites it has, where a phone takes its own favourite.
pub fn test_phone(cipher: Option<&str>) -> Tls {
    test_phone_with(cipher, false)
}

/// The same; `own_order` has it take the first of its own list that the
/// client has, as a phone does.
pub fn test_phone_with(cipher: Option<&str>, own_order: bool) -> Tls {
    let mut b = SslContext::builder(SslMethod::tls_server()).unwrap();
    if own_order {
        b.set_options(openssl::ssl::SslOptions::CIPHER_SERVER_PREFERENCE);
    }
    b.set_min_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    b.set_max_proto_version(Some(SslVersion::TLS1_2)).unwrap();
    if let Some(c) = cipher {
        b.set_cipher_list(c).unwrap();
    }
    let cert = X509::from_pem(cert::HU_CERT_PEM.as_bytes()).unwrap();
    let key = PKey::private_key_from_pem(cert::HU_KEY_PEM.as_bytes()).unwrap();
    b.set_certificate(&cert).unwrap();
    b.set_private_key(&key).unwrap();
    let ctx = b.build();
    Tls::from_ssl(Ssl::new(&ctx).unwrap()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(cipher: Option<&str>) -> Tls {
        test_phone(cipher)
    }

    /// A phone that takes the first of its own list the client has, as
    /// phones are said to.
    fn phone_preferring(ciphers: &str) -> Tls {
        test_phone_with(Some(ciphers), true)
    }

    /// Drive both ends to completion; how many records went each way.
    pub(crate) fn shake(client: &mut Tls, server: &mut Tls) -> usize {
        let mut to_server = Vec::new();
        let mut to_client = Vec::new();
        let mut rounds = 0;
        assert!(!client.handshake(&[], &mut to_server).unwrap());
        while !(client.ready() && server.ready()) {
            rounds += 1;
            assert!(rounds < 10, "the handshake does not converge");
            to_client.clear();
            server.accept_step(&to_server, &mut to_client).unwrap();
            to_server.clear();
            client.handshake(&to_client, &mut to_server).unwrap();
        }
        rounds
    }

    #[test]
    fn the_handshake_completes_in_memory_and_records_cross() {
        let mut client = Tls::new(Suites::AesFirst).unwrap();
        let mut server = phone(None);
        shake(&mut client, &mut server);
        assert!(client.ready());
        let mut cipher = Vec::new();
        client.encrypt(b"hello phone", &mut cipher).unwrap();
        assert!(cipher.len() > 11);
        let mut plain = vec![0xaa; 3];
        server.decrypt(&cipher, &mut plain).unwrap();
        assert_eq!(&plain[3..], b"hello phone");
        cipher.clear();
        server.encrypt(&[7u8; 40_000], &mut cipher).unwrap();
        let mut got = Vec::new();
        // The ciphertext arrives in frame-sized pieces, records spanning
        // them.
        for piece in cipher.chunks(0x4000) {
            client.decrypt(piece, &mut got).unwrap();
        }
        assert_eq!(got.len(), 40_000);
        assert!(got.iter().all(|&b| b == 7));
        assert_eq!(got.capacity() % RECORD, 0, "grown by whole records");
    }

    #[test]
    fn forcing_chacha20_leaves_the_phone_no_other_choice() {
        let mut client = Tls::new(Suites::Chacha20).unwrap();
        // A server that prefers AES-GCM still ends up on ChaCha20.
        let mut server = phone(Some(
            "ECDHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-CHACHA20-POLY1305",
        ));
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-CHACHA20-POLY1305");
        let mut aes_only = phone(Some("ECDHE-RSA-AES128-GCM-SHA256"));
        let mut client = Tls::new(Suites::Chacha20).unwrap();
        let mut hello = Vec::new();
        client.handshake(&[], &mut hello).unwrap();
        let mut reply = Vec::new();
        assert!(aes_only.accept_step(&hello, &mut reply).is_err());
    }

    fn paths(aes: bool, engine: bool) -> Paths {
        Paths {
            aes,
            engine,
            ..Paths::PLAIN
        }
    }

    #[test]
    fn the_suites_follow_the_setting_and_the_hardware() {
        // auto: by the hardware. The F1C200s has neither AES instructions
        // nor an engine and stays on ChaCha20; so do the T113 and the D1s
        // while their kernel has no driver for the engine.
        assert_eq!(
            Suites::choose(Cipher::Auto, paths(false, false)),
            Suites::Chacha20
        );
        // With the driver: the engine's suites first.
        assert_eq!(
            Suites::choose(Cipher::Auto, paths(false, true)),
            Suites::EngineFirst
        );
        // The CPU's instructions come before an engine.
        assert_eq!(
            Suites::choose(Cipher::Auto, paths(true, false)),
            Suites::AesFirst
        );
        assert_eq!(
            Suites::choose(Cipher::Auto, paths(true, true)),
            Suites::AesFirst
        );
        // Said outright: whatever the hardware has.
        for (aes, engine) in [(false, false), (false, true), (true, false), (true, true)] {
            let p = paths(aes, engine);
            assert_eq!(Suites::choose(Cipher::Chacha20, p), Suites::Chacha20);
            assert_eq!(Suites::choose(Cipher::Aes, p), Suites::AesFirst);
            assert_eq!(Suites::choose(Cipher::Engine, p), Suites::EngineFirst);
        }
        // The plain paths and the settings as shipped: ChaCha20 alone.
        let s = lehu_core::settings::Settings::default();
        assert_eq!(
            Suites::choose(s.android_auto.cipher(), Paths::PLAIN),
            Suites::Chacha20
        );
        // A no-hw-crypto build finds an engine and does not take it.
        let build = lehu_core::cpu::Build {
            hw_crypto: false,
            ..lehu_core::cpu::Build::this()
        };
        let found = Paths::choose(lehu_core::cpu::Features::default(), build, true);
        assert_eq!(Suites::choose(Cipher::Auto, found), Suites::Chacha20);
    }

    #[test]
    fn an_engine_that_does_not_load_leaves_chacha20_and_says_why() {
        let fails = || Err("no afalg.so".to_string());
        assert_eq!(
            Suites::EngineFirst.ready_with(fails),
            (Suites::Chacha20, Some("no afalg.so".to_string()))
        );
        assert_eq!(
            Suites::EngineOnly.ready_with(fails),
            (Suites::Chacha20, Some("no afalg.so".to_string()))
        );
        assert_eq!(
            Suites::EngineFirst.ready_with(|| Ok(())),
            (Suites::EngineFirst, None)
        );
        // The others ask for nothing.
        let never = || -> Result<(), String> { panic!("not asked") };
        assert_eq!(Suites::Chacha20.ready_with(never), (Suites::Chacha20, None));
        assert_eq!(Suites::AesFirst.ready_with(never), (Suites::AesFirst, None));
        // The offer of a ready engine ends on ChaCha20 and holds nothing
        // but its own suites before it.
        let list: Vec<&str> = ENGINE_FIRST.split(':').collect();
        assert_eq!(list.last(), Some(&CHACHA20_ONLY));
        assert!(
            list[..list.len() - 1]
                .iter()
                .all(|s| crate::afalg::carries(s))
        );
        assert_eq!(list[..list.len() - 1].join(":"), ENGINE_ONLY);
    }

    /// The engine path against the test phone: the handshake ends on a
    /// CBC suite, the kernel computes its AES, and records of both sizes
    /// cross both ways. The phone's end is libssl in this process, so its
    /// AES is the kernel's too; that the kernel's AES is AES is checked
    /// against another program in `afalg`'s tests.
    #[test]
    fn the_engine_path_shakes_hands_and_carries_records_both_ways() {
        let (suites, why) = Suites::EngineFirst.ready();
        if let Some(why) = why {
            eprintln!("no afalg engine on this host ({why}): skipped");
            assert_eq!(suites, Suites::Chacha20);
            return;
        }
        for (phone_has, taken) in [
            (None, "ECDHE-RSA-AES128-SHA"),
            (Some("ECDHE-RSA-AES256-SHA"), "ECDHE-RSA-AES256-SHA"),
            (Some("ECDHE-RSA-AES128-SHA256"), "ECDHE-RSA-AES128-SHA256"),
            (Some("ECDHE-RSA-AES256-SHA384"), "ECDHE-RSA-AES256-SHA384"),
        ] {
            let mut client = Tls::new(suites).unwrap();
            let mut server = phone(phone_has);
            shake(&mut client, &mut server);
            assert_eq!(client.cipher_name(), taken);
            assert!(client.kernel_driver().is_some());
            assert!(client.cipher_words().contains("its AES by the kernel's"));
            for size in [1usize, 15, 16, 1400, 16384, 40_000] {
                let sent: Vec<u8> = (0..size).map(|i| (i * 31 + size) as u8).collect();
                let mut cipher = Vec::new();
                client.encrypt(&sent, &mut cipher).unwrap();
                assert!(cipher.len() > size);
                let mut got = Vec::new();
                server.decrypt(&cipher, &mut got).unwrap();
                assert_eq!(got, sent, "{taken}, {size} bytes to the phone");
                cipher.clear();
                server.encrypt(&sent, &mut cipher).unwrap();
                got.clear();
                // In frame-sized pieces, records spanning them.
                for piece in cipher.chunks(0x4000) {
                    client.decrypt(piece, &mut got).unwrap();
                }
                assert_eq!(got, sent, "{taken}, {size} bytes from the phone");
            }
            // A record that was tampered with is refused, not read.
            let mut cipher = Vec::new();
            server.encrypt(&[9u8; 64], &mut cipher).unwrap();
            let last = cipher.len() - 1;
            cipher[last] ^= 1;
            let mut got = Vec::new();
            assert!(client.decrypt(&cipher, &mut got).is_err());
            assert!(got.is_empty());
        }
    }

    /// A phone with none of the engine's suites is served on ChaCha20 by
    /// the same offer, in the same handshake, and the kernel has no part.
    #[test]
    fn a_phone_without_the_engines_suites_ends_on_chacha20() {
        let (suites, _) = Suites::EngineFirst.ready();
        if suites != Suites::EngineFirst {
            eprintln!("no afalg engine on this host: the offer alone is tried");
        }
        // The offer is one list whether or not the engine loaded.
        let mut client =
            Tls::from_ssl(Ssl::new(&client_context(Suites::EngineFirst).unwrap()).unwrap())
                .unwrap();
        let mut server = phone(Some(
            "ECDHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-CHACHA20-POLY1305",
        ));
        let rounds = shake(&mut client, &mut server);
        assert!(rounds <= 3, "one handshake, not a second attempt");
        assert_eq!(client.cipher_name(), "ECDHE-RSA-CHACHA20-POLY1305");
        assert_eq!(client.kernel_driver(), None);
        assert_eq!(client.cipher_words(), "ECDHE-RSA-CHACHA20-POLY1305");
        let mut cipher = Vec::new();
        client.encrypt(&[3u8; 1400], &mut cipher).unwrap();
        let mut got = Vec::new();
        server.decrypt(&cipher, &mut got).unwrap();
        assert_eq!(got, [3u8; 1400]);
        // A phone that prefers its own order and has both takes its own
        // first: here ChaCha20, though CBC was offered before it.
        let mut client = Tls::new(Suites::EngineFirst).unwrap();
        let mut server = phone_preferring("ECDHE-RSA-CHACHA20-POLY1305:ECDHE-RSA-AES128-SHA");
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-CHACHA20-POLY1305");
        // The CBC suites alone leave such a phone no ChaCha20,
        let mut client = Tls::new(Suites::EngineOnly).unwrap();
        let mut server = phone_preferring("ECDHE-RSA-CHACHA20-POLY1305:ECDHE-RSA-AES128-SHA");
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-AES128-SHA");
        // and one without any of them no session.
        let mut client = Tls::new(Suites::EngineOnly).unwrap();
        let mut none = phone(Some(CHACHA20_ONLY));
        let mut hello = Vec::new();
        client.handshake(&[], &mut hello).unwrap();
        let mut reply = Vec::new();
        assert!(none.accept_step(&hello, &mut reply).is_err());
    }

    #[test]
    fn aes_first_offers_aes_gcm_before_chacha20_and_still_chacha20() {
        // The test phone takes the client's first: AES-128-GCM.
        let mut client = Tls::new(Suites::AesFirst).unwrap();
        let mut server = phone(None);
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-AES128-GCM-SHA256");
        // A phone with ChaCha20 alone is still served,
        let mut client = Tls::new(Suites::AesFirst).unwrap();
        let mut server = phone(Some(CHACHA20_ONLY));
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-CHACHA20-POLY1305");
        // and so is one with a suite of libssl's list that is neither.
        let mut client = Tls::new(Suites::AesFirst).unwrap();
        let mut server = phone(Some("ECDHE-RSA-AES256-SHA384"));
        shake(&mut client, &mut server);
        assert_eq!(client.cipher_name(), "ECDHE-RSA-AES256-SHA384");
        let mut cipher = Vec::new();
        client.encrypt(&[5u8; 1400], &mut cipher).unwrap();
        let mut plain = Vec::new();
        server.decrypt(&cipher, &mut plain).unwrap();
        assert_eq!(plain, [5u8; 1400]);
    }

    #[test]
    fn garbage_is_rejected_not_read() {
        let mut client = Tls::new(Suites::AesFirst).unwrap();
        let mut server = phone(None);
        shake(&mut client, &mut server);
        let mut out = Vec::new();
        assert!(
            client
                .decrypt(&[0x17, 0x03, 0x03, 0x00, 0x05, 1, 2, 3, 4, 5], &mut out)
                .is_err()
        );
        assert!(out.is_empty());
        assert_eq!(Tls::new(Suites::AesFirst).unwrap().cipher_name(), "none");
    }
}
