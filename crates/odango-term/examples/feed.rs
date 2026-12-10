use odango_term::Term;

const COLS: usize = 200;
const ROWS: usize = 50;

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
fn main() {
    let name = std::env::args().nth(1).unwrap();
    let data = corpus(&name);
    if std::env::var_os("GEN_ONLY").is_some() {
        std::hint::black_box(&data);
        return;
    }
    let mut t = Term::new(COLS, ROWS);
    t.advance(&data);
    std::hint::black_box(&t);
}
