use crate::parser::{Handler, Params, Parser};
use unicode_width::UnicodeWidthChar;

use crate::cell::{Cell, Color, Flags};
use crate::grid::{Grid, Row};

const DEFAULT_SCROLLBACK: usize = 10_000;
const TAB_WIDTH: usize = 8;

/// Cursor position and pen (current SGR attributes).
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    pub x: usize,
    pub y: usize,
    pub pen: Cell,
    /// A character was written in the last column; the next print wraps first.
    pub wrap_pending: bool,
}

/// Terminal modes that the frontend needs to know about.
#[derive(Clone, Copy, Debug)]
pub struct Modes {
    pub cursor_visible: bool,
    /// DECCKM: arrow keys send `ESC O x` instead of `ESC [ x`.
    pub app_cursor: bool,
    pub autowrap: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            cursor_visible: true,
            app_cursor: false,
            autowrap: true,
            bracketed_paste: false,
            alt_screen: false,
        }
    }
}

/// The terminal: parser + screen state.
pub struct Term {
    parser: Parser,
    state: State,
}

pub(crate) struct State {
    cols: usize,
    rows: usize,
    grid: Grid,
    /// Primary screen saved while the alternate screen is active.
    saved_primary: Option<(Grid, Cursor)>,
    cursor: Cursor,
    saved_cursor: Option<Cursor>,
    modes: Modes,
    scroll_top: usize,
    scroll_bottom: usize,
    tabs: Vec<bool>,
    title: Option<String>,
    title_changed: bool,
    /// Bytes to send back to the application (DSR / DA replies).
    responses: Vec<u8>,
    display_offset: usize,
    dirty: bool,
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            parser: Parser::new(),
            state: State {
                cols,
                rows,
                grid: Grid::new(cols, rows, DEFAULT_SCROLLBACK),
                saved_primary: None,
                cursor: Cursor::default(),
                saved_cursor: None,
                modes: Modes::default(),
                scroll_top: 0,
                scroll_bottom: rows - 1,
                tabs: default_tabs(cols),
                title: None,
                title_changed: false,
                responses: Vec::new(),
                display_offset: 0,
                dirty: true,
            },
        }
    }

    /// Feed bytes read from the PTY.
    pub fn advance(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
    }

    pub fn cols(&self) -> usize {
        self.state.cols
    }
    pub fn rows(&self) -> usize {
        self.state.rows
    }
    pub fn cursor(&self) -> &Cursor {
        &self.state.cursor
    }
    pub fn modes(&self) -> Modes {
        self.state.modes
    }

    /// Visible row `y` (0 = top of the window), taking the scrollback view into account.
    pub fn visible_row(&self, y: usize) -> &Row {
        let s = &self.state;
        let off = s.display_offset;
        if y < off {
            let sb = &s.grid.scrollback;
            &sb[sb.len() - off + y]
        } else {
            &s.grid.rows[y - off]
        }
    }

    /// Number of lines the view is scrolled back.
    pub fn display_offset(&self) -> usize {
        self.state.display_offset
    }

    /// Scroll the view through the scrollback. Positive = towards older lines.
    pub fn scroll_display(&mut self, delta: isize) {
        let s = &mut self.state;
        let max = s.grid.scrollback.len() as isize;
        let new = (s.display_offset as isize + delta).clamp(0, max) as usize;
        if new != s.display_offset {
            s.display_offset = new;
            s.dirty = true;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.state.display_offset != 0 {
            self.state.display_offset = 0;
            self.state.dirty = true;
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let s = &mut self.state;
        if cols == s.cols && rows == s.rows {
            return;
        }
        let shifted = s.grid.resize(cols, rows, s.cursor.y);
        s.cursor.y = s.cursor.y.saturating_sub(shifted);
        if let Some((grid, cursor)) = &mut s.saved_primary {
            let shifted = grid.resize(cols, rows, cursor.y);
            cursor.y = cursor.y.saturating_sub(shifted);
            cursor.x = cursor.x.min(cols - 1);
            cursor.y = cursor.y.min(rows - 1);
        }
        s.cols = cols;
        s.rows = rows;
        s.cursor.x = s.cursor.x.min(cols - 1);
        s.cursor.y = s.cursor.y.min(rows - 1);
        s.cursor.wrap_pending = false;
        s.scroll_top = 0;
        s.scroll_bottom = rows - 1;
        s.tabs = default_tabs(cols);
        s.display_offset = s.display_offset.min(s.grid.scrollback.len());
        s.dirty = true;
    }

    /// Whether anything changed since the last [`Term::clear_dirty`].
    pub fn is_dirty(&self) -> bool {
        self.state.dirty
    }
    pub fn clear_dirty(&mut self) {
        self.state.dirty = false;
    }

    /// Replies queued for the application (write them to the PTY).
    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.state.responses)
    }

    /// The window title, if it changed since the last call.
    pub fn take_title(&mut self) -> Option<String> {
        if self.state.title_changed {
            self.state.title_changed = false;
            self.state.title.clone()
        } else {
            None
        }
    }
}

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|i| i % TAB_WIDTH == 0).collect()
}

impl State {
    #[inline]
    fn blank(&self) -> Cell {
        Cell::blank(&self.cursor.pen)
    }

    #[inline]
    fn row_mut(&mut self, y: usize) -> &mut Row {
        &mut self.grid.rows[y]
    }

    fn linefeed(&mut self) {
        self.cursor.wrap_pending = false;
        if self.cursor.y == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cursor.y + 1 < self.rows {
            self.cursor.y += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.cursor.wrap_pending = false;
        if self.cursor.y == self.scroll_top {
            self.scroll_down(1);
        } else if self.cursor.y > 0 {
            self.cursor.y -= 1;
        }
    }

    fn scroll_up(&mut self, n: usize) {
        let save = self.scroll_top == 0 && !self.modes.alt_screen;
        let blank = self.blank();
        self.grid
            .scroll_up(self.scroll_top, self.scroll_bottom, n, blank, save);
        if save && self.display_offset > 0 {
            // Keep the scrolled-back view anchored to the same content.
            self.display_offset = (self.display_offset + n).min(self.grid.scrollback.len());
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let blank = self.blank();
        self.grid
            .scroll_down(self.scroll_top, self.scroll_bottom, n, blank);
    }

    fn goto(&mut self, x: usize, y: usize) {
        self.cursor.x = x.min(self.cols - 1);
        self.cursor.y = y.min(self.rows - 1);
        self.cursor.wrap_pending = false;
    }

    fn put_char(&mut self, c: char) {
        let width = c.width().unwrap_or(0);
        if width == 0 {
            // Combining characters are not supported in the prototype.
            return;
        }

        if self.cursor.wrap_pending && self.modes.autowrap {
            self.row_mut(self.cursor.y).wrapped = true;
            self.cursor.x = 0;
            self.linefeed();
        }
        if width == 2 && self.cursor.x + 1 >= self.cols {
            if self.cols < 2 {
                return;
            }
            if self.modes.autowrap {
                let (x, y) = (self.cursor.x, self.cursor.y);
                let blank = self.blank();
                self.row_mut(y).cells[x] = blank;
                self.row_mut(y).touch(x + 1);
                self.row_mut(y).wrapped = true;
                self.cursor.x = 0;
                self.linefeed();
            } else {
                self.cursor.x = self.cols - 2;
            }
        }

        let (x, y) = (self.cursor.x, self.cursor.y);
        let pen = self.cursor.pen;
        let cols = self.cols;
        let row = self.row_mut(y);
        row.touch(x + 2);

        // Overwriting half of a wide character clears the other half.
        if row.cells[x].flags.contains(Flags::WIDE_SPACER) && x > 0 {
            row.cells[x - 1] = Cell::blank(&pen);
        }
        if row.cells[x].flags.contains(Flags::WIDE) && x + 1 < cols {
            row.cells[x + 1] = Cell::blank(&pen);
        }

        let mut flags = pen.flags.intersection(Flags::STYLE_MASK);
        if width == 2 {
            flags.insert(Flags::WIDE);
        }
        row.cells[x] = Cell {
            ch: c,
            fg: pen.fg,
            bg: pen.bg,
            flags,
        };
        if width == 2 {
            let mut spacer_flags = pen.flags.intersection(Flags::STYLE_MASK);
            spacer_flags.insert(Flags::WIDE_SPACER);
            row.cells[x + 1] = Cell {
                ch: ' ',
                fg: pen.fg,
                bg: pen.bg,
                flags: spacer_flags,
            };
        }

        let next = x + width;
        if next >= cols {
            self.cursor.x = cols - 1;
            self.cursor.wrap_pending = true;
        } else {
            self.cursor.x = next;
        }
    }

    /// Bulk write of printable ASCII (the hot path): fills whole row segments at once.
    fn put_ascii(&mut self, mut s: &[u8]) {
        if !self.modes.autowrap {
            for &b in s {
                self.put_char(b as char);
            }
            return;
        }
        let pen = self.cursor.pen;
        let template = Cell {
            ch: ' ',
            fg: pen.fg,
            bg: pen.bg,
            flags: pen.flags.intersection(Flags::STYLE_MASK),
        };
        let cols = self.cols;
        while !s.is_empty() {
            if self.cursor.wrap_pending {
                self.row_mut(self.cursor.y).wrapped = true;
                self.cursor.x = 0;
                self.linefeed();
            }
            let (x, y) = (self.cursor.x, self.cursor.y);
            let n = s.len().min(cols - x);
            let cells = &mut self.grid.rows[y].cells;

            // Don't leave half of a wide character behind at either edge.
            if x > 0 && cells[x].flags.contains(Flags::WIDE_SPACER) {
                cells[x - 1] = Cell::blank(&pen);
            }
            let end = x + n;
            if end < cols && cells[end].flags.contains(Flags::WIDE_SPACER) {
                cells[end] = Cell::blank(&pen);
            }

            for (cell, &b) in cells[x..end].iter_mut().zip(&s[..n]) {
                *cell = Cell {
                    ch: b as char,
                    ..template
                };
            }
            self.grid.rows[y].touch(end + 1);

            if end >= cols {
                self.cursor.x = cols - 1;
                self.cursor.wrap_pending = true;
            } else {
                self.cursor.x = end;
            }
            s = &s[n..];
        }
    }

    fn erase_cells(&mut self, y: usize, from: usize, to: usize) {
        let blank = self.blank();
        let to = to.min(self.cols);
        if from < to {
            let row = self.row_mut(y);
            row.cells[from..to].fill(blank);
            if blank != Cell::default() {
                row.touch(to);
            }
        }
    }

    fn erase_display(&mut self, mode: u16) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let blank = self.blank();
        match mode {
            0 => {
                self.erase_cells(y, x, self.cols);
                for r in y + 1..self.rows {
                    self.row_mut(r).reset(blank);
                }
            }
            1 => {
                for r in 0..y {
                    self.row_mut(r).reset(blank);
                }
                self.erase_cells(y, 0, x + 1);
            }
            2 => {
                for r in 0..self.rows {
                    self.row_mut(r).reset(blank);
                }
            }
            3 => {
                self.grid.scrollback.clear();
                self.display_offset = 0;
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: u16) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        match mode {
            0 => self.erase_cells(y, x, self.cols),
            1 => self.erase_cells(y, 0, x + 1),
            2 => self.erase_cells(y, 0, self.cols),
            _ => {}
        }
    }

    fn insert_blank(&mut self, n: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let blank = self.blank();
        let n = n.min(self.cols - x);
        let cols = self.cols;
        self.row_mut(y).touch(cols);
        let cells = &mut self.row_mut(y).cells;
        cells[x..].rotate_right(n);
        cells[x..x + n].fill(blank);
    }

    fn delete_chars(&mut self, n: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let blank = self.blank();
        let n = n.min(self.cols - x);
        let cols = self.cols;
        self.row_mut(y).touch(cols);
        let cells = &mut self.row_mut(y).cells;
        cells[x..].rotate_left(n);
        let len = cells.len();
        cells[len - n..].fill(blank);
    }

    fn insert_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.scroll_top || y > self.scroll_bottom {
            return;
        }
        let blank = self.blank();
        self.grid.scroll_down(y, self.scroll_bottom, n, blank);
        self.cursor.x = 0;
    }

    fn delete_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.scroll_top || y > self.scroll_bottom {
            return;
        }
        let blank = self.blank();
        self.grid.scroll_up(y, self.scroll_bottom, n, blank, false);
        self.cursor.x = 0;
    }

    fn set_alt_screen(&mut self, on: bool, save_cursor: bool) {
        if on == self.modes.alt_screen {
            return;
        }
        if on {
            let alt = Grid::new(self.cols, self.rows, 0);
            let primary = std::mem::replace(&mut self.grid, alt);
            self.saved_primary = Some((primary, self.cursor));
            if !save_cursor {
                self.saved_primary.as_mut().unwrap().1 = Cursor::default();
            }
            self.display_offset = 0;
        } else if let Some((primary, cursor)) = self.saved_primary.take() {
            self.grid = primary;
            if save_cursor {
                self.cursor = cursor;
            }
        }
        self.modes.alt_screen = on;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.modes.app_cursor = on,
            7 => self.modes.autowrap = on,
            25 => self.modes.cursor_visible = on,
            47 | 1047 => self.set_alt_screen(on, false),
            1048 => {
                if on {
                    self.saved_cursor = Some(self.cursor);
                } else if let Some(c) = self.saved_cursor {
                    self.cursor = c;
                }
            }
            1049 => self.set_alt_screen(on, true),
            2004 => self.modes.bracketed_paste = on,
            _ => {}
        }
    }

    fn sgr(&mut self, params: &Params) {
        let pen = &mut self.cursor.pen;
        if params.is_empty() {
            *pen = Cell::default();
            return;
        }
        let mut iter = params.iter();
        while let Some(param) = iter.next() {
            match param[0] {
                0 => *pen = Cell::default(),
                1 => pen.flags.insert(Flags::BOLD),
                2 => pen.flags.insert(Flags::DIM),
                3 => pen.flags.insert(Flags::ITALIC),
                4 => {
                    if param.get(1) == Some(&0) {
                        pen.flags.remove(Flags::UNDERLINE);
                    } else {
                        pen.flags.insert(Flags::UNDERLINE);
                    }
                }
                5 | 6 => pen.flags.insert(Flags::BLINK),
                7 => pen.flags.insert(Flags::REVERSE),
                8 => pen.flags.insert(Flags::HIDDEN),
                9 => pen.flags.insert(Flags::STRIKE),
                21 => pen.flags.insert(Flags::UNDERLINE),
                22 => {
                    pen.flags.remove(Flags::BOLD);
                    pen.flags.remove(Flags::DIM);
                }
                23 => pen.flags.remove(Flags::ITALIC),
                24 => pen.flags.remove(Flags::UNDERLINE),
                25 => pen.flags.remove(Flags::BLINK),
                27 => pen.flags.remove(Flags::REVERSE),
                28 => pen.flags.remove(Flags::HIDDEN),
                29 => pen.flags.remove(Flags::STRIKE),
                n @ 30..=37 => pen.fg = Color::Indexed((n - 30) as u8),
                38 => {
                    if let Some(c) = extended_color(param, &mut iter) {
                        pen.fg = c;
                    }
                }
                39 => pen.fg = Color::Default,
                n @ 40..=47 => pen.bg = Color::Indexed((n - 40) as u8),
                48 => {
                    if let Some(c) = extended_color(param, &mut iter) {
                        pen.bg = c;
                    }
                }
                49 => pen.bg = Color::Default,
                n @ 90..=97 => pen.fg = Color::Indexed((n - 90 + 8) as u8),
                n @ 100..=107 => pen.bg = Color::Indexed((n - 100 + 8) as u8),
                _ => {}
            }
        }
    }
}

/// Parse `38;5;n` / `38;2;r;g;b` and the colon forms `38:5:n` / `38:2::r:g:b`.
fn extended_color<'a>(param: &[u16], iter: &mut impl Iterator<Item = &'a [u16]>) -> Option<Color> {
    if param.len() > 1 {
        // Colon-separated subparameters.
        return match param[1] {
            5 => param.get(2).map(|&n| Color::Indexed(n as u8)),
            2 => {
                let rgb = if param.len() >= 6 {
                    &param[3..6]
                } else {
                    param.get(2..5)?
                };
                Some(Color::Rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
            }
            _ => None,
        };
    }
    match iter.next()?[0] {
        5 => Some(Color::Indexed(iter.next()?[0] as u8)),
        2 => {
            let r = iter.next()?[0] as u8;
            let g = iter.next()?[0] as u8;
            let b = iter.next()?[0] as u8;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

/// First value of parameter `i`, or `default` when missing or zero.
#[inline]
fn arg(params: &[u16], i: usize, default: u16) -> u16 {
    match params.get(i) {
        Some(&0) | None => default,
        Some(&v) => v,
    }
}

impl Handler for State {
    fn print(&mut self, c: char) {
        self.put_char(c);
        self.dirty = true;
    }

    fn print_ascii(&mut self, s: &[u8]) {
        self.put_ascii(s);
        self.dirty = true;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                // BS
                if self.cursor.x > 0 {
                    self.cursor.x -= 1;
                }
                self.cursor.wrap_pending = false;
            }
            0x09 => {
                // HT
                let mut x = self.cursor.x + 1;
                while x < self.cols && !self.tabs[x] {
                    x += 1;
                }
                self.cursor.x = x.min(self.cols - 1);
                self.cursor.wrap_pending = false;
            }
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.cursor.x = 0;
                self.cursor.wrap_pending = false;
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let private = intermediates.first() == Some(&b'?');
        // First value of each parameter; subparameters are only used by SGR.
        let mut buf = [0u16; 16];
        let mut len = 0;
        for p in params.iter().take(buf.len()) {
            buf[len] = p[0];
            len += 1;
        }
        let args = &buf[..len];
        let n = arg(args, 0, 1) as usize;

        match (action, private) {
            ('@', false) => self.insert_blank(n),
            ('A', false) => {
                let top = if self.cursor.y >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.goto(self.cursor.x, self.cursor.y.saturating_sub(n).max(top));
            }
            ('B' | 'e', false) => {
                let bottom = if self.cursor.y <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows - 1
                };
                self.goto(self.cursor.x, (self.cursor.y + n).min(bottom));
            }
            ('C' | 'a', false) => self.goto(self.cursor.x + n, self.cursor.y),
            ('D', false) => self.goto(self.cursor.x.saturating_sub(n), self.cursor.y),
            ('E', false) => self.goto(0, self.cursor.y + n),
            ('F', false) => self.goto(0, self.cursor.y.saturating_sub(n)),
            ('G' | '`', false) => self.goto(n - 1, self.cursor.y),
            ('H' | 'f', false) => {
                let y = arg(args, 0, 1) as usize - 1;
                let x = arg(args, 1, 1) as usize - 1;
                self.goto(x, y);
            }
            ('I', false) => {
                for _ in 0..n {
                    self.execute(0x09);
                }
            }
            ('J', _) => self.erase_display(args.first().copied().unwrap_or(0)),
            ('K', _) => self.erase_line(args.first().copied().unwrap_or(0)),
            ('L', false) => self.insert_lines(n),
            ('M', false) => self.delete_lines(n),
            ('P', false) => self.delete_chars(n),
            ('S', false) => self.scroll_up(n),
            ('T', false) => self.scroll_down(n),
            ('X', false) => {
                let x = self.cursor.x;
                self.erase_cells(self.cursor.y, x, x + n);
            }
            ('Z', false) => {
                let mut x = self.cursor.x;
                for _ in 0..n {
                    x = x.saturating_sub(1);
                    while x > 0 && !self.tabs[x] {
                        x -= 1;
                    }
                }
                self.goto(x, self.cursor.y);
            }
            ('b', false) => {
                // REP: repeat the previous character (approximation: the cell left of the cursor).
                if self.cursor.x > 0 {
                    let c = self.grid.rows[self.cursor.y].cells[self.cursor.x - 1].ch;
                    for _ in 0..n.min(self.cols * self.rows) {
                        self.put_char(c);
                    }
                }
            }
            ('c', false) if intermediates.is_empty() => {
                // DA1: VT220 with ANSI color.
                self.responses.extend_from_slice(b"\x1b[?62;22c");
            }
            ('d', false) => self.goto(self.cursor.x, n - 1),
            ('g', false) => match args.first().copied().unwrap_or(0) {
                0 => self.tabs[self.cursor.x] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            ('h', true) => args.iter().for_each(|&m| self.set_private_mode(m, true)),
            ('l', true) => args.iter().for_each(|&m| self.set_private_mode(m, false)),
            ('m', false) => self.sgr(params),
            ('n', false) => match args.first() {
                Some(5) => self.responses.extend_from_slice(b"\x1b[0n"),
                Some(6) => {
                    let reply = format!("\x1b[{};{}R", self.cursor.y + 1, self.cursor.x + 1);
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                _ => {}
            },
            ('r', false) => {
                let top = arg(args, 0, 1) as usize - 1;
                let bottom = (arg(args, 1, self.rows as u16) as usize).min(self.rows) - 1;
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.goto(0, 0);
                }
            }
            ('s', false) => self.saved_cursor = Some(self.cursor),
            ('u', false) => {
                if let Some(c) = self.saved_cursor {
                    self.cursor = c;
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore {
            return;
        }
        match (intermediates, byte) {
            ([], b'D') => self.linefeed(),
            ([], b'E') => {
                self.cursor.x = 0;
                self.linefeed();
            }
            ([], b'H') => self.tabs[self.cursor.x] = true,
            ([], b'M') => self.reverse_index(),
            ([], b'7') => self.saved_cursor = Some(self.cursor),
            ([], b'8') => {
                if let Some(c) = self.saved_cursor {
                    self.cursor = c;
                }
            }
            ([], b'c') => {
                // RIS: full reset, keeping size and scrollback.
                let (cols, rows) = (self.cols, self.rows);
                if self.modes.alt_screen {
                    self.set_alt_screen(false, false);
                }
                let blank = Cell::default();
                for r in 0..rows {
                    self.row_mut(r).reset(blank);
                }
                self.cursor = Cursor::default();
                self.saved_cursor = None;
                self.modes = Modes::default();
                self.scroll_top = 0;
                self.scroll_bottom = rows - 1;
                self.tabs = default_tabs(cols);
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let [b"0" | b"2", title @ ..] = params {
            let title = title.join(&b';');
            self.title = Some(String::from_utf8_lossy(&title).into_owned());
            self.title_changed = true;
        }
    }
}

/// `vte`-driven reference path, for differential tests and benchmark comparison.
#[cfg(any(test, feature = "vte-reference"))]
pub(crate) mod vte_ref {
    use super::*;

    pub(crate) struct Adapter<'a>(pub(crate) &'a mut State);

    impl vte::Perform for Adapter<'_> {
        fn print(&mut self, c: char) {
            Handler::print(self.0, c);
        }
        fn execute(&mut self, byte: u8) {
            Handler::execute(self.0, byte);
        }
        fn csi_dispatch(
            &mut self,
            params: &vte::Params,
            intermediates: &[u8],
            ignore: bool,
            action: char,
        ) {
            let mut p = Params::default();
            for group in params.iter() {
                let (last, init) = group.split_last().unwrap();
                for &v in init {
                    p.extend(v);
                }
                p.push(*last);
            }
            Handler::csi_dispatch(self.0, &p, intermediates, ignore, action);
        }
        fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
            Handler::esc_dispatch(self.0, intermediates, ignore, byte);
        }
        fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
            Handler::osc_dispatch(self.0, params, bell_terminated);
        }
    }
}

#[cfg(feature = "vte-reference")]
impl Term {
    /// Parse with the `vte` crate instead of odango's parser (benchmark baseline only).
    #[doc(hidden)]
    pub fn advance_with_vte(&mut self, parser: &mut vte::Parser, bytes: &[u8]) {
        parser.advance(&mut vte_ref::Adapter(&mut self.state), bytes);
    }
}

/// Differential test against the `vte` crate: the same random byte streams must
/// produce identical terminal state through both parsers.
#[cfg(test)]
mod difftest {
    use super::vte_ref::Adapter;
    use super::*;

    fn snapshot(t: &Term) -> String {
        let s = &t.state;
        format!(
            "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{}..{}",
            s.grid.rows,
            s.grid.scrollback,
            s.cursor,
            s.modes,
            s.title,
            s.responses,
            s.scroll_top,
            s.scroll_bottom
        )
    }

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
        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len() as u64) as usize]
        }
    }

    /// Random but realistic terminal output.
    fn generate(rng: &mut Rng) -> Vec<u8> {
        let mut out = Vec::new();
        let tokens = rng.below(60) + 1;
        for _ in 0..tokens {
            match rng.below(14) {
                0..=3 => {
                    let n = rng.below(80);
                    out.extend((0..n).map(|_| 0x20 + rng.below(0x5f) as u8));
                }
                4 => {
                    let words = [
                        "日本語",
                        "テスト",
                        "🍡",
                        "é",
                        "한글",
                        "ｱｲｳ",
                        "→",
                        "─┼─",
                        "👍🏽",
                    ];
                    out.extend_from_slice(rng.pick(&words).as_bytes());
                }
                5 => {
                    out.push(*rng.pick(&[b'\r', b'\n', b'\t', 0x08, 0x07, 0x0b, 0x0c, 0x00, 0x7f]))
                }
                6..=8 => {
                    // CSI with random parameters.
                    out.extend_from_slice(b"\x1b[");
                    if rng.below(8) == 0 {
                        out.push(b'?');
                    }
                    let nparams = rng.below(4);
                    for i in 0..nparams {
                        if i > 0 {
                            out.push(if rng.below(10) == 0 { b':' } else { b';' });
                        }
                        if rng.below(5) != 0 {
                            out.extend_from_slice(rng.below(130).to_string().as_bytes());
                        }
                    }
                    out.push(*rng.pick(b"@ABCDEFGHIJKLMPSTXZbdeghlmnrsuacf`"));
                }
                9 => {
                    let sgr = [
                        "\x1b[0m",
                        "\x1b[1;31m",
                        "\x1b[38;5;200m",
                        "\x1b[48;2;10;20;30m",
                        "\x1b[38:2::1:2:3m",
                        "\x1b[4:0m",
                        "\x1b[7m",
                        "\x1b[2;3;9m",
                        "\x1b[m",
                        "\x1b[97;104m",
                        "\x1b[22;24;27m",
                    ];
                    out.extend_from_slice(rng.pick(&sgr).as_bytes());
                }
                10 => {
                    let modes = [
                        "\x1b[?1049h",
                        "\x1b[?1049l",
                        "\x1b[?25l",
                        "\x1b[?25h",
                        "\x1b[?7l",
                        "\x1b[?7h",
                        "\x1b[?1h",
                        "\x1b[?2004h",
                        "\x1b[?47h",
                        "\x1b[?47l",
                        "\x1b[?1048h",
                        "\x1b[?1048l",
                    ];
                    out.extend_from_slice(rng.pick(&modes).as_bytes());
                }
                11 => {
                    let esc = [
                        "\x1b7", "\x1b8", "\x1bM", "\x1bD", "\x1bE", "\x1bH", "\x1b(B", "\x1b#8",
                        "\x1bc",
                    ];
                    out.extend_from_slice(rng.pick(&esc).as_bytes());
                }
                12 => {
                    let osc = [
                        "\x1b]0;hello\x07",
                        "\x1b]2;タイトル;with;semis\x1b\\",
                        "\x1b]8;;https://example.com\x1b\\",
                        "\x1b]\x07",
                        "\x1b]52;c;aGVsbG8=\x07",
                    ];
                    out.extend_from_slice(rng.pick(&osc).as_bytes());
                }
                _ => {
                    // Truncated / odd sequences.
                    let odd = [
                        "\x1b[",
                        "\x1b[1;2",
                        "\x1b",
                        "\x1b[?",
                        "\x1b[1:",
                        "\x1b]0;x",
                        "\x1bP1$r\x1b\\",
                        "\x1b_apc\x1b\\",
                    ];
                    out.extend_from_slice(rng.pick(&odd).as_bytes());
                }
            }
        }
        out
    }

    #[test]
    fn matches_vte() {
        let mut rng = Rng(0x0dda_6000_dead_beef);
        for case in 0..3000 {
            let cols = rng.below(30) as usize + 1;
            let rows = rng.below(10) as usize + 1;
            let input = generate(&mut rng);

            // odango: fed in random chunks to exercise state carried across reads.
            let mut ours = Term::new(cols, rows);
            let mut rest = &input[..];
            while !rest.is_empty() {
                let n = (rng.below(40) as usize + 1).min(rest.len());
                ours.advance(&rest[..n]);
                rest = &rest[n..];
            }

            // Reference: vte driving the same state handlers.
            let mut reference = Term::new(cols, rows);
            let mut parser = vte::Parser::new();
            parser.advance(&mut Adapter(&mut reference.state), &input);

            // `Row::occ` invariant: nothing written beyond it.
            for row in ours
                .state
                .grid
                .rows
                .iter()
                .chain(&ours.state.grid.scrollback)
            {
                assert!(
                    row.cells[row.occ..].iter().all(|c| *c == Cell::default()),
                    "case {case}: cells beyond occ ({}) are not blank",
                    row.occ
                );
            }

            let (a, b) = (snapshot(&ours), snapshot(&reference));
            if a != b {
                panic!(
                    "case {case} ({cols}x{rows}) differs\ninput: {:?}\nodango:\n{a}\nvte:\n{b}",
                    String::from_utf8_lossy(&input)
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(term: &Term, y: usize) -> String {
        let s: String = term.visible_row(y).cells.iter().map(|c| c.ch).collect();
        s.trim_end().to_string()
    }

    #[test]
    fn prints_and_wraps() {
        let mut t = Term::new(5, 3);
        t.advance(b"hello world");
        assert_eq!(text(&t, 0), "hello");
        assert_eq!(text(&t, 1), " worl");
        assert_eq!(text(&t, 2), "d");
    }

    #[test]
    fn scrolls_into_scrollback() {
        let mut t = Term::new(10, 2);
        t.advance(b"a\r\nb\r\nc");
        assert_eq!(text(&t, 0), "b");
        assert_eq!(text(&t, 1), "c");
        t.scroll_display(1);
        assert_eq!(text(&t, 0), "a");
    }

    #[test]
    fn cursor_movement_and_erase() {
        let mut t = Term::new(10, 3);
        t.advance(b"abcdef\x1b[1;3H\x1b[K");
        assert_eq!(text(&t, 0), "ab");
        t.advance(b"\x1b[2;5HX");
        assert_eq!(text(&t, 1), "    X");
        t.advance(b"\x1b[2J");
        assert_eq!(text(&t, 1), "");
    }

    #[test]
    fn sgr_colors() {
        let mut t = Term::new(10, 1);
        t.advance(b"\x1b[1;31mA\x1b[38;2;1;2;3;48;5;200mB\x1b[0mC");
        let row = t.visible_row(0);
        assert_eq!(row.cells[0].fg, Color::Indexed(1));
        assert!(row.cells[0].flags.contains(Flags::BOLD));
        assert_eq!(row.cells[1].fg, Color::Rgb(1, 2, 3));
        assert_eq!(row.cells[1].bg, Color::Indexed(200));
        assert_eq!(row.cells[2].fg, Color::Default);
    }

    #[test]
    fn wide_chars() {
        let mut t = Term::new(5, 2);
        t.advance("あいう".as_bytes());
        let row = t.visible_row(0);
        assert_eq!(row.cells[0].ch, 'あ');
        assert!(row.cells[1].flags.contains(Flags::WIDE_SPACER));
        assert_eq!(row.cells[2].ch, 'い');
        // 'う' does not fit in the last column and wraps.
        assert_eq!(t.visible_row(1).cells[0].ch, 'う');
    }

    #[test]
    fn alt_screen_restores_primary() {
        let mut t = Term::new(10, 2);
        t.advance(b"main\x1b[?1049h\x1b[2J\x1b[Halt");
        assert_eq!(text(&t, 0), "alt");
        t.advance(b"\x1b[?1049l");
        assert_eq!(text(&t, 0), "main");
        assert_eq!(t.cursor().x, 4);
    }

    #[test]
    fn scroll_region() {
        let mut t = Term::new(5, 4);
        t.advance(b"1\r\n2\r\n3\r\n4\x1b[2;3r\x1b[3;1H\n");
        assert_eq!(text(&t, 0), "1");
        assert_eq!(text(&t, 1), "3");
        assert_eq!(text(&t, 2), "");
        assert_eq!(text(&t, 3), "4");
    }

    #[test]
    fn cursor_position_report() {
        let mut t = Term::new(10, 5);
        t.advance(b"\x1b[3;4H\x1b[6n");
        assert_eq!(t.take_responses(), b"\x1b[3;4R");
    }
}
