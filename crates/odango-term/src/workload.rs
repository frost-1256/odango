//! A representative, deterministic load for profile-guided builds
//! (`odango --pgo-workload`, used by `nix build .#pgo`).
//!
//! It runs without a window, so it covers the parser, grid and text search:
//! the paths where most CPU time goes when a program floods the terminal.

use crate::Term;
use std::hint::black_box;
use std::time::{Duration, Instant};

const COLS: usize = 160;
const ROWS: usize = 48;
/// Bytes per corpus.
const SIZE: usize = 4 << 20;

/// xorshift64: deterministic and dependency-free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const KINDS: &[&str] = &["ascii", "colors", "unicode", "tui", "shell"];

fn corpus(kind: &str, rng: &mut Rng) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIZE + 4096);
    while out.len() < SIZE {
        match kind {
            // Logs and source code.
            "ascii" => {
                const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz ABCDEF0123456789{}();=_-.\t/";
                let len = 10 + rng.below(140);
                out.extend((0..len).map(|_| CHARS[rng.below(CHARS.len() as u64) as usize]));
                out.extend_from_slice(b"\r\n");
            }
            // Compiler output, ls --color, git diff, 256 and true color.
            "colors" => {
                for _ in 0..6 {
                    let c = 30 + rng.below(8);
                    let s = format!("\x1b[1;{c}mword{}\x1b[0m ", rng.below(1000));
                    out.extend_from_slice(s.as_bytes());
                }
                let s = format!(
                    "\x1b[38;5;{}m256\x1b[38;2;{};{};80mtrue\x1b[4:3m\x1b[58;5;1mcurly\x1b[0m\r\n",
                    rng.below(256),
                    rng.below(256),
                    rng.below(256)
                );
                out.extend_from_slice(s.as_bytes());
            }
            // Japanese, emoji, combining marks, ZWJ sequences, flags.
            "unicode" => {
                for _ in 0..4 {
                    out.extend_from_slice("日本語のテキスト ascii mixed 🍡 ".as_bytes());
                }
                out.extend_from_slice("e\u{301} 👩\u{200D}💻 🇯🇵 ❤\u{FE0F}\r\n".as_bytes());
            }
            // Full-screen redraws: cursor moves, scroll regions, erases.
            "tui" => {
                let y = 1 + rng.below(ROWS as u64);
                let x = 1 + rng.below(COLS as u64 - 20);
                let s = format!(
                    "\x1b[{y};{x}H\x1b[48;5;{}m status {} \x1b[0m\x1b[K",
                    rng.below(256),
                    rng.next() % 100_000
                );
                out.extend_from_slice(s.as_bytes());
                if rng.below(64) == 0 {
                    out.extend_from_slice(b"\x1b[2;40r\x1b[40;1H\n\n\x1b[r\x1b[2J\x1b[H");
                }
            }
            // A shell session: prompts (OSC 133), links (OSC 8), titles.
            "shell" => {
                let s = format!(
                    "\x1b]133;A\x07$ ls\r\n\x1b]133;C\x07\x1b]8;;https://example.com/{n}\x1b\\link{n}\x1b]8;;\x1b\\ /home/user/src/file{n}.rs\r\n\x1b]133;D;{}\x07\x1b]0;title {n}\x07",
                    rng.below(3),
                    n = rng.below(1000),
                );
                out.extend_from_slice(s.as_bytes());
            }
            _ => unreachable!("unknown corpus {kind}"),
        }
    }
    out
}

/// Feed every corpus through a terminal, in the chunk sizes a PTY read gives,
/// then resize (reflow) and search the scrollback. Prints the time per corpus
/// (generating the input is not counted), so it doubles as a benchmark.
pub fn run() {
    let mut rng = Rng(0x0dda_0000_0000_0001);
    let re = regex::Regex::new(r"(?i)file\d+\.rs|status 9\d+").expect("valid regex");
    let corpora: Vec<(&str, Vec<u8>)> = KINDS.iter().map(|k| (*k, corpus(k, &mut rng))).collect();
    let mut total = Duration::ZERO;
    for (kind, data) in &corpora {
        let started = Instant::now();
        let mut term = Term::new(COLS, ROWS);
        term.set_scrollback_limit(10_000);
        for chunk in data.chunks(64 << 10) {
            term.advance(chunk);
            black_box(term.take_responses());
        }
        black_box(term.take_finished_commands());
        black_box(term.take_title());
        term.resize(COLS - 37, ROWS + 3);
        term.resize(COLS, ROWS);
        black_box(term.search(&re));
        let first = term.first_line();
        black_box(term.urls_in(first..first + 500));
        black_box(&term);
        let elapsed = started.elapsed();
        total += elapsed;
        eprintln!("{kind:>8}: {:6.1} ms", elapsed.as_secs_f64() * 1e3);
    }
    eprintln!("{:>8}: {:6.1} ms", "total", total.as_secs_f64() * 1e3);
}
