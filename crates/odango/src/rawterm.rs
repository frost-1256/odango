//! Raw terminal mode for odango's full-screen terminal UIs (`attach`,
//! `settings`).

use std::io::Write;
use std::os::fd::AsFd;

use rustix::termios::{self, OptionalActions, Termios};

/// Puts the terminal back however `run` ends.
pub struct RawMode {
    saved: Termios,
}

impl RawMode {
    pub fn enter() -> std::io::Result<Self> {
        let stdin = std::io::stdin();
        let saved = termios::tcgetattr(stdin.as_fd())?;
        let mut raw = saved.clone();
        raw.make_raw();
        termios::tcsetattr(stdin.as_fd(), OptionalActions::Flush, &raw)?;
        // Alternate screen, and a clean slate of modes.
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x1b[?1049h\x1b[H\x1b[2J");
        let _ = out.flush();
        Ok(Self { saved })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        // Every mode a pane may have turned on, off again.
        let _ = out.write_all(
            b"\x1b[0m\x1b[?1l\x1b>\x1b[?2004l\x1b[?1004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\
              \x1b[?1006l\x1b[0 q\x1b[?25h\x1b[?1049l",
        );
        let _ = out.flush();
        let _ = termios::tcsetattr(
            std::io::stdin().as_fd(),
            OptionalActions::Flush,
            &self.saved,
        );
    }
}

/// The terminal's size in cells, or a sane guess.
pub fn term_size() -> (u16, u16) {
    match termios::tcgetwinsize(std::io::stdout().as_fd()) {
        Ok(ws) if ws.ws_col > 0 && ws.ws_row > 1 => (ws.ws_col, ws.ws_row),
        _ => (80, 24),
    }
}
