//! `odango attach NAME`: a session in the terminal you are in.
//!
//! Shows the active pane of the session's active tab, with a status line at
//! the bottom. Keys go to the pane as the outer terminal sends them; the
//! outer terminal is switched into the modes the pane asked for (cursor
//! keys, mouse, bracketed paste, …) so they arrive encoded the right way.
//! `Ctrl+\` starts a command: `d` detach, `c` new tab, `n` / `p` next /
//! previous tab, `o` next pane, `x` close the pane, `\` a literal `Ctrl+\`.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use odango_mux::layout::{self, Tab};
use odango_mux::proto::ClientKind;
use odango_mux::session;
use odango_mux::{Mux, MuxEvent, PaneId, PaneSize};
use odango_term::{Cell, Color, CursorShape, Flags, Modes, MouseEncoding, MouseMode, Term};
use rustix::termios::{self, OptionalActions, Termios};

const PREFIX: u8 = 0x1c; // Ctrl+\

enum Ev {
    Mux(MuxEvent),
    Input(Vec<u8>),
    InputClosed,
}

/// Puts the terminal back however `run` ends.
struct RawMode {
    saved: Termios,
}

impl RawMode {
    fn enter() -> std::io::Result<Self> {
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

fn term_size() -> (u16, u16) {
    match termios::tcgetwinsize(std::io::stdout().as_fd()) {
        Ok(ws) if ws.ws_col > 0 && ws.ws_row > 1 => (ws.ws_col, ws.ws_row),
        _ => (80, 24),
    }
}

/// The pane area: everything but the status line.
fn pane_size((cols, rows): (u16, u16)) -> PaneSize {
    PaneSize {
        cols,
        rows: rows.saturating_sub(1).max(1),
        cell_width: 0,
        cell_height: 0,
    }
}

struct Client {
    name: String,
    mux: Mux,
    tabs: Vec<Tab>,
    active_tab: usize,
    size: (u16, u16),
    /// What the outer terminal shows, row by row (escape sequences
    /// included), to send only rows that changed.
    shown: Vec<String>,
    modes: Option<Modes>,
    title: String,
    prefix: bool,
}

/// How `run` ended.
enum End {
    Detached,
    Exited,
    Disconnected,
}

pub fn run(name: &str) -> Result<(), Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    session::ensure_server(name, &exe)?;
    let (tx, rx) = mpsc::channel();
    let mux_tx = tx.clone();
    let attached = session::connect(name, ClientKind::Tui, move |ev| {
        let _ = mux_tx.send(Ev::Mux(ev));
    })?;
    let size = term_size();
    let mut client = Client {
        name: name.to_owned(),
        mux: attached.mux,
        tabs: Vec::new(),
        active_tab: 0,
        size,
        shown: Vec::new(),
        modes: None,
        title: String::new(),
        prefix: false,
    };
    client.take_layout(&attached.layout, true);
    if client.tabs.is_empty() {
        let pane = client.mux.spawn_pane(None, pane_size(size), None)?;
        client.tabs.push(Tab::new(1, pane));
    }
    // (Only sent if it differs from the server's: new or adopted panes.)
    client.send_layout();

    let raw = RawMode::enter()?;
    std::thread::Builder::new()
        .name("odango-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(Ev::InputClosed);
                        return;
                    }
                    Ok(n) => {
                        if tx.send(Ev::Input(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
        })?;

    client.fit();
    client.draw();
    let end = loop {
        let ev = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => ev,
            Err(RecvTimeoutError::Timeout) => {
                // No SIGWINCH handler: a size check every 100 ms costs
                // nothing and is soon enough.
                let size = term_size();
                if size != client.size {
                    client.size = size;
                    client.shown.clear();
                    client.fit();
                    client.draw();
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break End::Disconnected,
        };
        let mut redraw = false;
        let mut handle = |ev: Ev, client: &mut Client| -> Option<End> {
            match ev {
                // (Other panes' wakeups re-arm when they are drawn.)
                Ev::Mux(MuxEvent::Wakeup(id)) => redraw |= Some(id) == client.active(),
                Ev::Mux(MuxEvent::PanesChanged) => client.mux.sync(),
                Ev::Mux(MuxEvent::Layout(l)) => {
                    client.mux.layout_received(l.clone());
                    client.take_layout(&l, false);
                    redraw = true;
                }
                Ev::Mux(MuxEvent::Exited(id)) => {
                    client.mux.remove_pane(id);
                    client.remove(id);
                    if client.tabs.is_empty() {
                        return Some(End::Exited);
                    }
                    client.fit();
                    redraw = true;
                }
                Ev::Mux(MuxEvent::Disconnected) => return Some(End::Disconnected),
                Ev::Input(bytes) => {
                    if client.input(&bytes) {
                        return Some(End::Detached);
                    }
                    redraw = true;
                }
                Ev::InputClosed => return Some(End::Detached),
            }
            None
        };
        if let Some(end) = handle(ev, &mut client) {
            break end;
        }
        // Take everything already queued before drawing once.
        let mut end = None;
        while let Ok(ev) = rx.try_recv() {
            if let Some(e) = handle(ev, &mut client) {
                end = Some(e);
                break;
            }
        }
        if let Some(end) = end {
            break end;
        }
        if redraw {
            client.draw();
        }
    };
    drop(raw);
    match end {
        End::Detached => println!("[detached from session {name}]"),
        End::Exited => println!("[session {name} ended]"),
        End::Disconnected => println!("[lost the connection to session {name}]"),
    }
    Ok(())
}

impl Client {
    fn active(&self) -> Option<PaneId> {
        self.tabs.get(self.active_tab).map(Tab::active)
    }

    fn take_layout(&mut self, bytes: &[u8], adopt: bool) {
        self.mux.sync();
        let (tabs, active) = session::tabs_for(&self.mux, bytes, adopt);
        if !tabs.is_empty() {
            self.tabs = tabs;
            self.active_tab = active;
        }
    }

    fn send_layout(&mut self) {
        self.mux
            .set_layout(layout::encode(&self.tabs, self.active_tab));
    }

    fn remove(&mut self, pane: PaneId) {
        if let Some(i) = self.tabs.iter().position(|t| t.contains(pane))
            && self.tabs[i].remove(pane)
        {
            self.tabs.remove(i);
            if self.active_tab > i || self.active_tab >= self.tabs.len() {
                self.active_tab = self.active_tab.saturating_sub(1);
            }
        }
    }

    /// Size the shown pane to the terminal.
    fn fit(&mut self) {
        if let Some(p) = self.active().and_then(|id| self.mux.pane(id)) {
            p.resize(pane_size(self.size));
        }
    }

    /// Returns true to detach.
    fn input(&mut self, bytes: &[u8]) -> bool {
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            if self.prefix {
                self.prefix = false;
                start = i + 1;
                match bytes[i] {
                    b'd' => return true,
                    b'\\' | PREFIX => self.write(&[PREFIX]),
                    b'c' => self.new_tab(),
                    b'n' => self.switch_tab(1),
                    b'p' => self.switch_tab(self.tabs.len().saturating_sub(1)),
                    b'o' => self.next_pane(),
                    b'x' => {
                        if let Some(id) = self.active() {
                            self.mux.remove_pane(id);
                            self.remove(id);
                            self.send_layout();
                            self.fit();
                            if self.tabs.is_empty() {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
            } else if bytes[i] == PREFIX {
                self.write(&bytes[start..i]);
                self.prefix = true;
            }
            i += 1;
        }
        if !self.prefix && start < bytes.len() {
            self.write(&bytes[start..]);
        }
        false
    }

    /// Typing here makes the pane this terminal's size again (the client in
    /// use decides; see `fit`).
    fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(p) = self.active().and_then(|id| self.mux.pane(id)) {
            p.resize(pane_size(self.size));
            p.write(bytes);
        }
    }

    fn new_tab(&mut self) {
        let cwd = self.active().and_then(|id| self.mux.pane(id)?.cwd());
        if let Ok(pane) = self
            .mux
            .spawn_pane(None, pane_size(self.size), cwd.as_deref())
        {
            let id = self.tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1;
            self.tabs.push(Tab::new(id, pane));
            self.active_tab = self.tabs.len() - 1;
            self.send_layout();
        }
    }

    fn switch_tab(&mut self, by: usize) {
        if !self.tabs.is_empty() {
            self.active_tab = (self.active_tab + by) % self.tabs.len();
            self.send_layout();
            self.fit();
        }
    }

    fn next_pane(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let panes = tab.panes();
        if let Some(i) = panes.iter().position(|p| *p == tab.active()) {
            tab.set_active(panes[(i + 1) % panes.len()]);
            self.send_layout();
            self.fit();
        }
    }

    fn draw(&mut self) {
        let (cols, rows) = (self.size.0 as usize, self.size.1 as usize);
        let Some(id) = self.active() else { return };
        let Some(pane) = self.mux.pane(id) else {
            return;
        };
        let mut out = String::with_capacity(4096);
        out.push_str("\x1b[?2026h\x1b[?25l");
        let mut term = pane.lock_term();
        let modes = term.modes();
        set_modes(&mut self.modes, &mut out, modes);
        let title = term.title().unwrap_or("").to_owned();
        if title != self.title {
            let _ = write!(out, "\x1b]2;{}\x07", title.replace(['\x07', '\x1b'], ""));
            self.title = title;
        }
        self.shown.resize(rows, String::new());
        for (y, shown) in self.shown[..rows - 1].iter_mut().enumerate() {
            let line = if y < term.rows() {
                render_row(&term, y, cols)
            } else {
                "\x1b[0m\x1b[K".to_owned()
            };
            if *shown != line {
                let _ = write!(out, "\x1b[{};1H{line}", y + 1);
                *shown = line;
            }
        }
        let status = self.status_line(&term, cols);
        if self.shown[rows - 1] != status {
            let _ = write!(out, "\x1b[{rows};1H{status}");
            self.shown[rows - 1] = status;
        }
        let cursor = term.cursor();
        let (cx, cy) = (cursor.x.min(cols - 1), cursor.y);
        let visible = modes.cursor_visible && term.display_offset() == 0 && cy < rows - 1;
        let _ = write!(out, "\x1b[0m\x1b[{};{}H", cy + 1, cx + 1);
        if visible {
            out.push_str("\x1b[?25h");
        }
        if term.take_bell() {
            out.push('\x07');
        }
        drop(term);
        out.push_str("\x1b[?2026l");
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.flush();
    }
}

/// Switch the outer terminal into the pane's input modes.
fn set_modes(shown: &mut Option<Modes>, out: &mut String, m: Modes) {
    {
        let old = shown.replace(m);
        let flag = |out: &mut String, code: u16, on: bool, was: Option<bool>| {
            if was != Some(on) {
                let _ = write!(out, "\x1b[?{code}{}", if on { 'h' } else { 'l' });
            }
        };
        flag(out, 1, m.app_cursor, old.map(|o| o.app_cursor));
        flag(out, 2004, m.bracketed_paste, old.map(|o| o.bracketed_paste));
        flag(out, 1004, m.focus_events, old.map(|o| o.focus_events));
        if old.map(|o| o.app_keypad) != Some(m.app_keypad) {
            out.push_str(if m.app_keypad { "\x1b=" } else { "\x1b>" });
        }
        if old.map(|o| (o.mouse, o.mouse_encoding)) != Some((m.mouse, m.mouse_encoding)) {
            out.push_str(
                "\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l",
            );
            let mode = match m.mouse {
                MouseMode::Off => None,
                MouseMode::X10 => Some(9),
                MouseMode::Click => Some(1000),
                MouseMode::Drag => Some(1002),
                MouseMode::Motion => Some(1003),
            };
            if let Some(mode) = mode {
                let _ = write!(out, "\x1b[?{mode}h");
                match m.mouse_encoding {
                    MouseEncoding::X10 => {}
                    MouseEncoding::Utf8 => out.push_str("\x1b[?1005h"),
                    MouseEncoding::Sgr => out.push_str("\x1b[?1006h"),
                    MouseEncoding::Urxvt => out.push_str("\x1b[?1015h"),
                }
            }
        }
        if old.map(|o| (o.cursor_shape, o.cursor_blink)) != Some((m.cursor_shape, m.cursor_blink)) {
            let n = match m.cursor_shape {
                CursorShape::Block => 1,
                CursorShape::Underline => 3,
                CursorShape::Bar => 5,
            } + u8::from(!m.cursor_blink);
            let _ = write!(out, "\x1b[{n} q");
        }
    }
}

impl Client {
    fn status_line(&self, term: &Term, cols: usize) -> String {
        let mut text = format!(" 🍡 {} ", self.name);
        for (i, tab) in self.tabs.iter().enumerate() {
            let name = self
                .mux
                .pane(tab.active())
                .and_then(|p| {
                    if i == self.active_tab {
                        term.title().map(str::to_owned)
                    } else {
                        p.lock_term().title().map(str::to_owned)
                    }
                })
                .unwrap_or_else(|| "shell".into());
            let name: String = name.chars().take(20).collect();
            if i == self.active_tab {
                let _ = write!(text, "\x1b[1m[{}:{name}]\x1b[22m ", i + 1);
            } else {
                let _ = write!(text, " {}:{name}  ", i + 1);
            }
        }
        let n = self
            .tabs
            .get(self.active_tab)
            .map_or(0, |t| t.panes().len());
        if n > 1 {
            let _ = write!(text, "(pane {} of {n}) ", self.pane_index() + 1);
        }
        if self.prefix {
            text.push_str("  d:detach c:new n/p:tab o:pane x:close");
        }
        // Clip to the width, counting printable characters only.
        let mut shown = String::new();
        let mut width = 0;
        let mut in_escape = false;
        for ch in text.chars() {
            if ch == '\x1b' {
                in_escape = true;
            }
            if in_escape {
                shown.push(ch);
                in_escape = !ch.is_ascii_alphabetic();
                continue;
            }
            let w = if ch == '🍡' { 2 } else { 1 };
            if width + w > cols {
                break;
            }
            width += w;
            shown.push(ch);
        }
        format!("\x1b[0;7m{shown}{}\x1b[0m", " ".repeat(cols - width))
    }

    fn pane_index(&self) -> usize {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return 0;
        };
        tab.panes()
            .iter()
            .position(|p| *p == tab.active())
            .unwrap_or(0)
    }
}

/// One row as text with SGR sequences, padded or cut to `cols`.
fn render_row(term: &Term, y: usize, cols: usize) -> String {
    let row = term.visible_row(y);
    let mut out = String::from("\x1b[0m");
    let mut pen: Option<(Color, Color, Flags, u16)> = None;
    let mut x = 0;
    for cell in &row.cells {
        if x >= cols {
            break;
        }
        if cell.flags.contains(Flags::WIDE_SPACER) {
            continue;
        }
        let wide = cell.flags.contains(Flags::WIDE);
        if wide && x + 2 > cols {
            break;
        }
        let key = (
            cell.fg,
            cell.bg,
            cell.flags.intersection(Flags::STYLE_MASK),
            cell.ul,
        );
        if pen != Some(key) {
            sgr(&mut out, term, cell);
            pen = Some(key);
        }
        match term.cluster(cell) {
            Some(s) => out.push_str(s),
            None if cell.ch == '\0' => out.push(' '),
            None if cell.ch.is_control() => out.push(' '),
            None => out.push(cell.ch),
        }
        x += if wide { 2 } else { 1 };
    }
    if x < cols {
        out.push_str("\x1b[0m\x1b[K");
    }
    out
}

fn sgr(out: &mut String, term: &Term, cell: &Cell) {
    out.push_str("\x1b[0");
    let f = cell.flags;
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::BLINK, "5"),
        (Flags::REVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKE, "9"),
    ] {
        if f.contains(flag) {
            out.push(';');
            out.push_str(code);
        }
    }
    let ul = f.underline_style() as u8;
    if ul == 1 {
        out.push_str(";4");
    } else if ul > 1 {
        let _ = write!(out, ";4:{ul}");
    }
    color(out, cell.fg, 30, 90, 38);
    color(out, cell.bg, 40, 100, 48);
    if let Some(c) = term.underline_color(cell) {
        color(out, c, 0, 0, 58);
    }
    out.push('m');
}

fn color(out: &mut String, c: Color, base: u8, bright: u8, ext: u8) {
    match c {
        Color::Default => {}
        Color::Indexed(i) if i < 8 && base > 0 => {
            let _ = write!(out, ";{}", base + i);
        }
        Color::Indexed(i) if i < 16 && base > 0 => {
            let _ = write!(out, ";{}", bright + i - 8);
        }
        Color::Indexed(i) => {
            let _ = write!(out, ";{ext};5;{i}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";{ext};2;{r};{g};{b}");
        }
    }
}
