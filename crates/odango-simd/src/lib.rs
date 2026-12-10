//! CPU feature detection and runtime-dispatched SIMD kernels.
//!
//! The best implementation is chosen once (on first use) and stored as plain
//! function pointers. `ODANGO_SIMD=scalar|portable|sse2|avx2` forces a lower
//! level for testing and benchmarking (see `docs/DESIGN.md` §4.6).

#![feature(portable_simd)]

use std::sync::OnceLock;

mod portable;
mod scalar;
#[cfg(target_arch = "x86_64")]
mod x86;

/// SIMD implementation level, from slowest to fastest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Scalar,
    /// `std::simd`; compiled for the baseline target (NEON on aarch64, SSE2 on x86-64).
    Portable,
    Sse2,
    Avx2,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Scalar => "scalar",
            Level::Portable => "portable",
            Level::Sse2 => "sse2",
            Level::Avx2 => "avx2",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "scalar" => Level::Scalar,
            "portable" => Level::Portable,
            "sse2" => Level::Sse2,
            "avx2" => Level::Avx2,
            _ => return None,
        })
    }

    /// Whether this CPU can run the level.
    pub fn is_supported(self) -> bool {
        match self {
            Level::Scalar | Level::Portable => true,
            #[cfg(target_arch = "x86_64")]
            Level::Sse2 => true,
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => std::arch::is_x86_feature_detected!("avx2"),
            #[cfg(not(target_arch = "x86_64"))]
            _ => false,
        }
    }

    /// All levels this CPU supports.
    pub fn supported() -> impl Iterator<Item = Level> {
        [Level::Scalar, Level::Portable, Level::Sse2, Level::Avx2]
            .into_iter()
            .filter(|l| l.is_supported())
    }
}

/// A set of kernels for one level.
#[derive(Clone, Copy)]
pub struct Kernels {
    pub level: Level,
    /// Length of the leading run of printable ASCII (`0x20..=0x7e`).
    pub printable_ascii_run: fn(&[u8]) -> usize,
    /// Length of the leading run of non-control bytes (not `0x00..=0x1f`, not `0x7f`).
    /// Bytes `>= 0x80` (UTF-8) are included.
    pub text_run: fn(&[u8]) -> usize,
}

impl Kernels {
    pub fn for_level(level: Level) -> Option<Self> {
        if !level.is_supported() {
            return None;
        }
        Some(match level {
            Level::Scalar => Kernels {
                level,
                printable_ascii_run: scalar::printable_ascii_run,
                text_run: scalar::text_run,
            },
            Level::Portable => Kernels {
                level,
                printable_ascii_run: portable::printable_ascii_run,
                text_run: portable::text_run,
            },
            #[cfg(target_arch = "x86_64")]
            Level::Sse2 => Kernels {
                level,
                printable_ascii_run: x86::sse2_printable_ascii_run,
                text_run: x86::sse2_text_run,
            },
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => Kernels {
                level,
                printable_ascii_run: x86::avx2_printable_ascii_run,
                text_run: x86::avx2_text_run,
            },
            #[cfg(not(target_arch = "x86_64"))]
            _ => return None,
        })
    }

    fn detect() -> Self {
        let best = Level::supported().max().unwrap_or(Level::Scalar);
        let wanted = std::env::var("ODANGO_SIMD")
            .ok()
            .and_then(|s| Level::parse(&s));
        let level = match wanted {
            // Never go above what the CPU supports.
            Some(w) => Level::supported()
                .filter(|&l| l <= w)
                .max()
                .unwrap_or(Level::Scalar),
            None => best,
        };
        Self::for_level(level).expect("supported level")
    }
}

static KERNELS: OnceLock<Kernels> = OnceLock::new();

/// The kernels selected for this process.
#[inline]
pub fn kernels() -> &'static Kernels {
    KERNELS.get_or_init(Kernels::detect)
}

#[inline]
pub fn printable_ascii_run(bytes: &[u8]) -> usize {
    (kernels().printable_ascii_run)(bytes)
}

#[inline]
pub fn text_run(bytes: &[u8]) -> usize {
    (kernels().text_run)(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small deterministic PRNG (no dependencies).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn check_all(input: &[u8]) {
        let want_a = scalar::printable_ascii_run(input);
        let want_t = scalar::text_run(input);
        for level in Level::supported() {
            let k = Kernels::for_level(level).unwrap();
            assert_eq!(
                (k.printable_ascii_run)(input),
                want_a,
                "{level:?} printable {input:?}"
            );
            assert_eq!((k.text_run)(input), want_t, "{level:?} text {input:?}");
        }
    }

    #[test]
    fn stop_byte_at_every_position() {
        for len in 0..200 {
            for stop in [0x00u8, 0x1b, 0x1f, 0x7f, 0x80, 0xe3, 0xff] {
                for pos in 0..=len {
                    let mut v = vec![b'a'; len];
                    if pos < len {
                        v[pos] = stop;
                    }
                    check_all(&v);
                }
            }
        }
    }

    #[test]
    fn random_inputs() {
        let mut rng = Rng(0x0dda_9000_1234_5678);
        for _ in 0..20_000 {
            let len = (rng.next() % 300) as usize;
            // Mostly printable with occasional other bytes, like real terminal output.
            let v: Vec<u8> = (0..len)
                .map(|_| {
                    let r = rng.next();
                    if r % 50 == 0 {
                        (r >> 8) as u8
                    } else {
                        0x20 + ((r >> 16) % 0x5f) as u8
                    }
                })
                .collect();
            check_all(&v);
        }
    }

    #[test]
    fn env_level_names_round_trip() {
        for l in [Level::Scalar, Level::Portable, Level::Sse2, Level::Avx2] {
            assert_eq!(Level::parse(l.name()), Some(l));
        }
    }
}
