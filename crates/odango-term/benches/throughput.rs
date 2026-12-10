//! Headless parser + grid throughput.
//!
//! `cargo bench -p odango-term --features vte-reference`
//! Prints one JSON object per line: {"corpus", "parser", "simd", "mb_per_s"}.
//! Use `ODANGO_SIMD=scalar|portable|sse2|avx2` to force a SIMD level.

use std::hint::black_box;
use std::time::Instant;

use odango_term::Term;

const COLS: usize = 200;
const ROWS: usize = 50;
const TARGET_BYTES: usize = 64 << 20;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn corpus(name: &str) -> Vec<u8> {
    let mut rng = Rng(0x0dda_0000_0000_0001);
    let mut out = Vec::with_capacity(8 << 20);
    while out.len() < 8 << 20 {
        match name {
            // Plain ASCII lines (logs, source code).
            "ascii" => {
                let len = 20 + rng.next() % 100;
                out.extend((0..len).map(|_| {
                    b"abcdefghijklmnopqrstuvwxyz ABCDEF0123456789{}();=_-."
                        [(rng.next() % 52) as usize]
                }));
                out.extend_from_slice(b"\r\n");
            }
            // Colored output (ls --color, compilers, git diff).
            "colors" => {
                for _ in 0..8 {
                    let c = 31 + rng.next() % 7;
                    out.extend_from_slice(
                        format!("\x1b[1;{c}mword{}\x1b[0m ", rng.next() % 1000).as_bytes(),
                    );
                }
                out.extend_from_slice(b"\x1b[38;2;120;200;80mtruecolor\x1b[0m\r\n");
            }
            // Japanese text mixed with ASCII.
            "unicode" => {
                for _ in 0..6 {
                    out.extend_from_slice("日本語のテキスト ascii mixed 🍡 ".as_bytes());
                }
                out.extend_from_slice(b"\r\n");
            }
            // Full-screen TUI redraw: cursor moves + short writes.
            "tui" => {
                let y = 1 + rng.next() % ROWS as u64;
                let x = 1 + rng.next() % 150;
                out.extend_from_slice(
                    format!(
                        "\x1b[{y};{x}H\x1b[48;5;{}m status {} \x1b[0m",
                        rng.next() % 256,
                        rng.next()
                    )
                    .as_bytes(),
                );
            }
            _ => unreachable!(),
        }
    }
    out
}

fn measure(mut run: impl FnMut()) -> f64 {
    // Best of 5 runs.
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        run();
        best = best.min(t.elapsed().as_secs_f64());
    }
    best
}

fn main() {
    let simd = odango_simd::kernels().level.name();
    let only = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
    for name in ["ascii", "colors", "unicode", "tui"] {
        let data = corpus(name);
        let reps = TARGET_BYTES.div_ceil(data.len());
        let total = (data.len() * reps) as f64 / 1e6;

        if only.as_deref().is_none_or(|o| o == "odango") {
            let secs = measure(|| {
                let mut t = Term::new(COLS, ROWS);
                for _ in 0..reps {
                    // Feed in PTY-sized chunks like the real I/O thread.
                    for chunk in data.chunks(64 << 10) {
                        t.advance(black_box(chunk));
                    }
                }
                black_box(&t);
            });
            println!(
                r#"{{"corpus":"{name}","parser":"odango","simd":"{simd}","mb_per_s":{:.0}}}"#,
                total / secs
            );
        }
        if only.as_deref().is_none_or(|o| o == "vte") {
            let secs = measure(|| {
                let mut t = Term::new(COLS, ROWS);
                let mut p = vte::Parser::new();
                for _ in 0..reps {
                    for chunk in data.chunks(64 << 10) {
                        t.advance_with_vte(&mut p, black_box(chunk));
                    }
                }
                black_box(&t);
            });
            println!(
                r#"{{"corpus":"{name}","parser":"vte","simd":"-","mb_per_s":{:.0}}}"#,
                total / secs
            );
        }
    }
}
