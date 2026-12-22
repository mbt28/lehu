// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Mehmet Tekbas
//! What the CPU can do, read once at start, and the paths taken for it.
//!
//! The fixed-point audio path and the software crypto are always there and are
//! what the F1C200s runs. A build for a target with a float unit, SIMD or the
//! crypto extensions picks faster paths at run time where it finds them, never
//! at compile time alone, so one binary per architecture serves every board of
//! that architecture. Detect once in `main`, choose once ([`Paths::choose`])
//! and pass the result down; there is no global.
//!
//! The faster paths are the default. Two cargo features take them away from
//! a build whatever the CPU says: `no-fpu` (the fixed-point audio decoders
//! always) and `no-hw-crypto` (ChaCha20 always, as on a CPU without AES
//! instructions and a kernel without an AES engine).

use std::fmt;

/// What the build allows, from its cargo features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    /// False in a `no-fpu` build.
    pub fpu: bool,
    /// False in a `no-hw-crypto` build.
    pub hw_crypto: bool,
    /// The target computes floats in software (ARM without the hard-float
    /// ABI). The image's libraries are of the same ABI, so their float
    /// code is software too, whatever unit the CPU turns out to have: an
    /// ARMv5 image on a Cortex-A7 keeps the fixed-point decoders.
    pub soft_float: bool,
}

impl Build {
    /// This build.
    pub const fn this() -> Self {
        Self {
            fpu: cfg!(not(feature = "no-fpu")),
            hw_crypto: cfg!(not(feature = "no-hw-crypto")),
            soft_float: cfg!(all(target_arch = "arm", not(target_abi = "eabihf"))),
        }
    }
}

/// Why a path was taken, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The CPU has what the faster path needs.
    Found,
    /// The CPU does not.
    NotFound,
    /// The build was told to leave the faster path out.
    BuiltWithout,
    /// The CPU has a float unit and the build's ABI does not use it.
    SoftFloat,
}

/// The path each subsystem takes: chosen once at start, passed down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paths {
    /// Audio decoders that compute in floating point (ffmpeg's `aac`)
    /// rather than the fixed-point ones (`aac_fixed`).
    pub float: bool,
    pub float_why: Why,
    /// AES-GCM carried by the CPU's own instructions (AES and carry-less
    /// multiply): worth offering before ChaCha20 where the cipher is
    /// negotiated. Without them ChaCha20 is the cheaper one by far.
    pub aes: bool,
    pub aes_why: Why,
    /// AES-CBC carried by a crypto engine of the SoC, behind the kernel's
    /// AF_ALG sockets (`kcrypto::Report::engine_cbc`): where the CPU has
    /// no AES instructions, the suites it carries are offered before
    /// ChaCha20.
    pub engine: bool,
    pub engine_why: Why,
}

impl Paths {
    /// The plain paths, whatever the CPU: what a board without a float
    /// unit or AES instructions runs.
    pub const PLAIN: Paths = Paths {
        float: false,
        float_why: Why::NotFound,
        aes: false,
        aes_why: Why::NotFound,
        engine: false,
        engine_why: Why::NotFound,
    };

    /// `engine_cbc`: the kernel has an engine's `cbc(aes)` behind a
    /// socket (`kcrypto::Report::engine_cbc`).
    pub fn choose(features: Features, build: Build, engine_cbc: bool) -> Self {
        let pick = |found: bool, allowed: bool| match (found, allowed) {
            (_, false) => (false, Why::BuiltWithout),
            (true, true) => (true, Why::Found),
            (false, true) => (false, Why::NotFound),
        };
        let (float, float_why) = match pick(features.fpu, build.fpu) {
            (true, _) if build.soft_float => (false, Why::SoftFloat),
            picked => picked,
        };
        let (aes, aes_why) = pick(features.aes && features.pmull, build.hw_crypto);
        let (engine, engine_why) = pick(engine_cbc, build.hw_crypto);
        Self {
            float,
            float_why,
            aes,
            aes_why,
            engine,
            engine_why,
        }
    }

    /// What this build takes on this CPU and kernel.
    pub fn detect() -> Self {
        Self::choose(
            Features::detect(),
            Build::this(),
            crate::kcrypto::probe().engine_cbc(),
        )
    }
}

impl fmt::Display for Paths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let float = match (self.float, self.float_why) {
            (true, _) => "float (a float unit found)",
            (false, Why::BuiltWithout) => "fixed point (a no-fpu build)",
            (false, Why::SoftFloat) => {
                "fixed point (a float unit found, but a soft-float build and libraries)"
            }
            (false, _) => "fixed point (no float unit)",
        };
        let aes = match (self.aes, self.aes_why, self.engine) {
            (true, _, _) => "AES-GCM first (AES and carry-less multiply instructions found)",
            (false, Why::BuiltWithout, _) => "ChaCha20 (a no-hw-crypto build)",
            (false, _, true) => {
                "AES-CBC by the kernel's engine first, then ChaCha20 \
                 (no AES instructions, an engine's cbc(aes) found)"
            }
            (false, _, false) => "ChaCha20 (no AES instructions, no AES engine in the kernel)",
        };
        write!(f, "audio decoding {float}; negotiated ciphers {aes}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// A hardware float unit: VFP on ARM, FP on AArch64, F or D on RISC-V,
    /// SSE2 on x86-64.
    pub fpu: bool,
    /// SIMD: NEON on ARM, ASIMD on AArch64, V on RISC-V, AVX2 on x86-64.
    pub simd: bool,
    /// AES instructions.
    pub aes: bool,
    /// SHA-2 instructions.
    pub sha2: bool,
    /// Carry-less multiply (GHASH, CRC).
    pub pmull: bool,
    /// Cores the process may run on.
    pub cores: u32,
}

/// Keys of the ELF auxiliary vector that carry the kernel's capability words.
const AT_HWCAP: usize = 16;
const AT_HWCAP2: usize = 26;

impl Features {
    pub fn detect() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        let (hwcap, hwcap2) = std::fs::read("/proc/self/auxv")
            .map(|bytes| parse_auxv(&bytes))
            .unwrap_or((0, 0));
        Self {
            cores,
            ..from_hwcap(hwcap, hwcap2)
        }
    }
}

/// AT_HWCAP and AT_HWCAP2 out of an auxiliary vector: native-endian pairs of
/// machine words, ended by a zero key. Missing keys read as 0.
pub fn parse_auxv(bytes: &[u8]) -> (usize, usize) {
    const W: usize = size_of::<usize>();
    let mut hwcap = 0;
    let mut hwcap2 = 0;
    for pair in bytes.as_chunks::<{ 2 * W }>().0 {
        let key = usize::from_ne_bytes(pair[..W].try_into().unwrap());
        let value = usize::from_ne_bytes(pair[W..].try_into().unwrap());
        match key {
            0 => break,
            AT_HWCAP => hwcap = value,
            AT_HWCAP2 => hwcap2 = value,
            _ => {}
        }
    }
    (hwcap, hwcap2)
}

#[cfg(target_arch = "arm")]
fn from_hwcap(hwcap: usize, hwcap2: usize) -> Features {
    // arch/arm/include/uapi/asm/hwcap.h
    const VFP: usize = 1 << 6;
    const NEON: usize = 1 << 12;
    const VFPV3: usize = 1 << 13;
    const VFPV4: usize = 1 << 16;
    const AES: usize = 1 << 0;
    const PMULL: usize = 1 << 1;
    const SHA2: usize = 1 << 3;
    Features {
        fpu: hwcap & (VFP | VFPV3 | VFPV4) != 0,
        simd: hwcap & NEON != 0,
        aes: hwcap2 & AES != 0,
        sha2: hwcap2 & SHA2 != 0,
        pmull: hwcap2 & PMULL != 0,
        cores: 0,
    }
}

#[cfg(target_arch = "aarch64")]
fn from_hwcap(hwcap: usize, _hwcap2: usize) -> Features {
    // arch/arm64/include/uapi/asm/hwcap.h
    const FP: usize = 1 << 0;
    const ASIMD: usize = 1 << 1;
    const AES: usize = 1 << 3;
    const PMULL: usize = 1 << 4;
    const SHA2: usize = 1 << 6;
    Features {
        fpu: hwcap & FP != 0,
        simd: hwcap & ASIMD != 0,
        aes: hwcap & AES != 0,
        sha2: hwcap & SHA2 != 0,
        pmull: hwcap & PMULL != 0,
        cores: 0,
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn from_hwcap(_hwcap: usize, _hwcap2: usize) -> Features {
    // The kernel's words say little on x86; cpuid does.
    Features {
        fpu: std::arch::is_x86_feature_detected!("sse2"),
        simd: std::arch::is_x86_feature_detected!("avx2"),
        aes: std::arch::is_x86_feature_detected!("aes"),
        sha2: std::arch::is_x86_feature_detected!("sha"),
        pmull: std::arch::is_x86_feature_detected!("pclmulqdq"),
        cores: 0,
    }
}

#[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
fn from_hwcap(hwcap: usize, _hwcap2: usize) -> Features {
    // One bit per single-letter extension, 'A' at bit 0. The scalar
    // crypto extensions have no letter; the kernel's hwprobe has them.
    let ext = |c: u8| hwcap & (1 << (c - b'A')) != 0;
    Features {
        fpu: ext(b'F') || ext(b'D'),
        simd: ext(b'V'),
        ..Features::default()
    }
}

#[cfg(not(any(
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "riscv32",
    target_arch = "riscv64",
    target_arch = "x86",
    target_arch = "x86_64"
)))]
fn from_hwcap(_hwcap: usize, _hwcap2: usize) -> Features {
    Features::default()
}

impl fmt::Display for Features {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let yn = |b: bool| if b { "yes" } else { "no" };
        write!(
            f,
            "fpu={} simd={} aes={} sha2={} pmull={} cores={}",
            yn(self.fpu),
            yn(self.simd),
            yn(self.aes),
            yn(self.sha2),
            yn(self.pmull),
            self.cores
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auxv(pairs: &[(usize, usize)]) -> Vec<u8> {
        let mut v = Vec::new();
        for &(k, val) in pairs {
            v.extend_from_slice(&k.to_ne_bytes());
            v.extend_from_slice(&val.to_ne_bytes());
        }
        v
    }

    #[test]
    fn reads_both_capability_words() {
        let bytes = auxv(&[
            (33, 7),
            (AT_HWCAP, 0x1234),
            (AT_HWCAP2, 0x9),
            (0, 0),
            (AT_HWCAP, 1),
        ]);
        assert_eq!(parse_auxv(&bytes), (0x1234, 0x9));
    }

    #[test]
    fn missing_words_read_as_zero() {
        assert_eq!(parse_auxv(&auxv(&[(6, 4096), (0, 0)])), (0, 0));
        assert_eq!(parse_auxv(&[1, 2, 3]), (0, 0)); // a torn tail is ignored
    }

    #[test]
    fn detect_counts_a_core() {
        assert!(Features::detect().cores >= 1);
    }

    fn cpu(fpu: bool, aes: bool, pmull: bool) -> Features {
        Features {
            fpu,
            aes,
            pmull,
            cores: 1,
            ..Features::default()
        }
    }

    const ALL: Build = Build {
        fpu: true,
        hw_crypto: true,
        soft_float: false,
    };

    #[test]
    fn the_faster_paths_are_taken_where_the_cpu_has_them() {
        // Raspberry Pi 5: everything.
        let p = Paths::choose(cpu(true, true, true), ALL, false);
        assert_eq!((p.float, p.float_why), (true, Why::Found));
        assert_eq!((p.aes, p.aes_why), (true, Why::Found));
        // T113 and F133-B: a float unit, no AES instructions.
        let p = Paths::choose(cpu(true, false, false), ALL, false);
        assert_eq!((p.float, p.aes), (true, false));
        assert_eq!(p.aes_why, Why::NotFound);
        // F1C200s: neither, and the paths are the plain ones.
        assert_eq!(
            Paths::choose(cpu(false, false, false), ALL, false),
            Paths::PLAIN
        );
        // AES without the multiply GCM needs is not enough, nor the
        // multiply alone.
        assert!(!Paths::choose(cpu(true, true, false), ALL, false).aes);
        assert!(!Paths::choose(cpu(true, false, true), ALL, false).aes);
    }

    #[test]
    fn a_build_without_them_takes_the_plain_paths_whatever_the_cpu() {
        let all = cpu(true, true, true);
        let no_fpu = Build {
            fpu: false,
            hw_crypto: true,
            soft_float: false,
        };
        let p = Paths::choose(all, no_fpu, false);
        assert_eq!((p.float, p.float_why), (false, Why::BuiltWithout));
        assert!(p.aes);
        let no_crypto = Build {
            fpu: true,
            hw_crypto: false,
            soft_float: false,
        };
        let p = Paths::choose(all, no_crypto, false);
        assert!(p.float);
        assert_eq!((p.aes, p.aes_why), (false, Why::BuiltWithout));
        let neither = Build {
            fpu: false,
            hw_crypto: false,
            soft_float: false,
        };
        for cpu in [all, cpu(false, false, false)] {
            let p = Paths::choose(cpu, neither, false);
            assert_eq!((p.float, p.aes), (false, false));
            assert_eq!(p.float_why, Why::BuiltWithout);
            assert_eq!(p.aes_why, Why::BuiltWithout);
        }
    }

    #[test]
    fn a_soft_float_build_keeps_fixed_point_on_a_cpu_with_a_float_unit() {
        let soft = Build {
            soft_float: true,
            ..ALL
        };
        let p = Paths::choose(cpu(true, true, true), soft, false);
        assert_eq!((p.float, p.float_why), (false, Why::SoftFloat));
        assert!(
            p.aes,
            "the instructions are libssl's to find, whatever the ABI"
        );
        assert!(p.to_string().contains("soft-float build"), "{p}");
        // Without a float unit it is the CPU that says no, and a no-fpu
        // build the build.
        let p = Paths::choose(cpu(false, false, false), soft, false);
        assert_eq!(p, Paths::PLAIN);
        let no_fpu = Build { fpu: false, ..soft };
        let p = Paths::choose(cpu(true, false, false), no_fpu, false);
        assert_eq!((p.float, p.float_why), (false, Why::BuiltWithout));
    }

    #[test]
    fn a_kernel_engine_is_taken_where_found_unless_built_without() {
        // T113 and F133-B with the engine's driver: no AES instructions,
        // an engine behind the socket.
        let p = Paths::choose(cpu(true, false, false), ALL, true);
        assert_eq!((p.aes, p.engine, p.engine_why), (false, true, Why::Found));
        assert!(
            p.to_string()
                .contains("AES-CBC by the kernel's engine first"),
            "{p}"
        );
        // Without the driver, as today.
        let p = Paths::choose(cpu(true, false, false), ALL, false);
        assert_eq!((p.engine, p.engine_why), (false, Why::NotFound));
        assert!(p.to_string().contains("no AES engine in the kernel"), "{p}");
        // The F1C200s has neither and stays plain.
        assert_eq!(
            Paths::choose(cpu(false, false, false), ALL, false),
            Paths::PLAIN
        );
        // A CPU with the instructions keeps them first: both are noted.
        let p = Paths::choose(cpu(true, true, true), ALL, true);
        assert!(p.aes && p.engine);
        assert!(p.to_string().contains("AES-GCM first"), "{p}");
        // no-hw-crypto: neither, whatever is found.
        let no_crypto = Build {
            hw_crypto: false,
            ..ALL
        };
        let p = Paths::choose(cpu(true, false, false), no_crypto, true);
        assert_eq!((p.engine, p.engine_why), (false, Why::BuiltWithout));
        assert!(
            p.to_string().contains("ChaCha20 (a no-hw-crypto build)"),
            "{p}"
        );
        // no-fpu says nothing about ciphers.
        let no_fpu = Build { fpu: false, ..ALL };
        assert!(Paths::choose(cpu(true, false, false), no_fpu, true).engine);
    }

    #[test]
    fn this_build_follows_its_cargo_features_and_says_so() {
        let b = Build::this();
        assert_eq!(b.fpu, cfg!(not(feature = "no-fpu")));
        assert_eq!(b.hw_crypto, cfg!(not(feature = "no-hw-crypto")));
        assert_eq!(
            b.soft_float,
            cfg!(target_arch = "arm") && cfg!(not(target_abi = "eabihf"))
        );
        let said = Paths::choose(cpu(true, true, true), b, false).to_string();
        assert_eq!(said.contains("no-fpu"), !b.fpu, "{said}");
        assert_eq!(said.contains("no-hw-crypto"), !b.hw_crypto, "{said}");
        let plain = Paths::PLAIN.to_string();
        assert!(plain.contains("fixed point (no float unit)"), "{plain}");
        assert!(
            plain.contains("ChaCha20 (no AES instructions, no AES engine"),
            "{plain}"
        );
    }
}
