use std::collections::HashMap;

use crate::parser::{Handler, Params, Parser};
use unicode_width::UnicodeWidthChar;

use crate::cell::{Cell, CellTemplate, Color, Flags, UnderlineStyle};
use crate::deco::{Deco, Decos, Hyperlink};
use crate::grid::{Grid, Row};
use crate::osc;
use crate::selection::Selection;

const DEFAULT_SCROLLBACK: usize = 10_000;
const TAB_WIDTH: usize = 8;
/// Depth limit of the kitty keyboard flag stacks.
const KITTY_STACK_MAX: usize = 16;
/// First code point used for interned grapheme clusters (Supplementary
/// Private Use Area-B). A cell holds one when it has [`Flags::CLUSTER`].
const CLUSTER_BASE: u32 = 0x10_0000;
const CLUSTER_MAX: u32 = 0xfffd;
/// Kitty's Unicode placeholder character (Supplementary Private Use Area-B).
const PLACEHOLDER_CHAR: char = '\u{10EEEE}';

/// Indices into the dynamic color table beyond the 256 palette entries.
pub const COLOR_FG: usize = 256;
pub const COLOR_BG: usize = 257;
pub const COLOR_CURSOR: usize = 258;
pub const COLOR_COUNT: usize = 259;

/// Cursor position and pen (current SGR attributes).
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    pub x: usize,
    pub y: usize,
    pub pen: Cell,
    /// A character was written in the last column; the next print wraps first.
    pub wrap_pending: bool,
    /// G0/G1 designations (true = DEC special graphics) and the active set.
    pub charsets: [bool; 2],
    pub shift_out: bool,
    /// DECOM: cursor addressing relative to the scroll region.
    pub origin: bool,
    /// Active OSC 8 hyperlink (0 = none); also encoded in `pen.ul`.
    pub(crate) link: u32,
}

/// Which mouse events the application wants reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    #[default]
    Off,
    /// 9: presses only.
    X10,
    /// 1000: presses and releases.
    Click,
    /// 1002: plus motion while a button is held.
    Drag,
    /// 1003: plus all motion.
    Motion,
}

/// How mouse reports are encoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseEncoding {
    #[default]
    X10,
    /// 1005
    Utf8,
    /// 1006
    Sgr,
    /// 1015
    Urxvt,
    /// 1016: SGR with pixel coordinates.
    SgrPixels,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    /// The user's choice (DECSCUSR 0, or never set).
    #[default]
    Default,
    Block,
    Underline,
    Bar,
}

/// Terminal modes that the frontend needs to know about.
#[derive(Clone, Copy, Debug)]
pub struct Modes {
    pub cursor_visible: bool,
    /// DECCKM: arrow keys send `ESC O x` instead of `ESC [ x`.
    pub app_cursor: bool,
    /// DECKPAM: the keypad sends application sequences.
    pub app_keypad: bool,
    pub autowrap: bool,
    /// IRM: printing shifts the rest of the line right.
    pub insert: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    /// 1004: send `CSI I` / `CSI O` on focus changes.
    pub focus_events: bool,
    /// 2026: the application is mid-update; hold drawing until it ends.
    pub synchronized: bool,
    pub mouse: MouseMode,
    pub mouse_encoding: MouseEncoding,
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
    /// Kitty keyboard protocol flags in effect (top of the stack).
    pub kitty_keyboard: u8,
    /// 2027: grapheme cluster widths (emoji presentation selectors and flags
    /// take two cells).
    pub grapheme_clusters: bool,
    /// 2031: report light / dark changes (`CSI ? 997 ; 1|2 n`). Not in
    /// snapshots: the reports come from the terminal that runs the program.
    pub color_scheme_updates: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            cursor_visible: true,
            app_cursor: false,
            app_keypad: false,
            autowrap: true,
            insert: false,
            bracketed_paste: false,
            alt_screen: false,
            focus_events: false,
            synchronized: false,
            mouse: MouseMode::Off,
            mouse_encoding: MouseEncoding::X10,
            cursor_shape: CursorShape::Default,
            cursor_blink: false,
            kitty_keyboard: 0,
            grapheme_clusters: false,
            color_scheme_updates: false,
        }
    }
}

/// A desktop notification requested by the application (OSC 9 / 777).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

/// A request from the application to set a clipboard (OSC 52).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardRequest {
    /// The primary selection rather than the clipboard.
    pub primary: bool,
    pub text: String,
}

/// The terminal: parser + screen state.
pub struct Term {
    parser: Parser,
    pub(crate) state: State,
}

pub(crate) struct State {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) grid: Grid,
    /// Primary screen saved while the alternate screen is active.
    saved_primary: Option<(Grid, Cursor)>,
    pub(crate) cursor: Cursor,
    saved_cursor: Option<Cursor>,
    pub(crate) modes: Modes,
    scroll_top: usize,
    scroll_bottom: usize,
    tabs: Vec<bool>,
    title: Option<String>,
    title_changed: bool,
    /// Bytes to send back to the application (DSR / DA replies).
    pub(crate) responses: Vec<u8>,
    pub(crate) display_offset: usize,
    pub(crate) dirty: bool,
    pub(crate) selection: Option<Selection>,
    /// Interned grapheme clusters (base + combining marks).
    clusters: Vec<String>,
    cluster_ids: HashMap<String, u32>,
    /// Kitty keyboard flag stacks for the primary and alternate screens.
    kitty_stacks: [Vec<u8>; 2],
    /// Cell whose grapheme ends in a zero-width joiner, so the next emoji
    /// joins it. Kept here to spare every printed character a cell lookup.
    zwj_at: Option<(usize, usize)>,
    /// Underline colors and hyperlinks referenced by `Cell::ul`.
    pub(crate) decos: Decos,
    /// Desktop notifications requested with OSC 9 / 777.
    notifications: Vec<Notification>,
    /// OSC 22 pointer shapes (CSS cursor names), innermost last; empty =
    /// the terminal's own.
    pointer_shapes: Vec<String>,
    /// When the running command started (OSC 133;C), until its `D`.
    pub(crate) command_started: Option<std::time::Instant>,
    pub(crate) finished: Vec<crate::shell::CommandFinished>,
    /// Lines that moved up out of the screen so far: content line `l` now is
    /// `l + scrolled` in coordinates that don't move (see `Term::history_base`).
    pub(crate) scrolled: u64,
    /// Colors set by the application (OSC 4/10/11/12), by table index.
    color_overrides: Box<[Option<[u8; 3]>; COLOR_COUNT]>,
    /// The frontend's colors, reported for queries that have no override.
    default_colors: Box<[[u8; 3]; COLOR_COUNT]>,
    clipboard: Vec<ClipboardRequest>,
    bell: bool,
    cwd: Option<String>,
    /// Images of the primary and alternate screens (`graphics.rs`).
    pub(crate) graphics: [crate::graphics::Graphics; 2],
    /// A Kitty image arriving in chunks.
    pub(crate) upload: Option<crate::graphics::Upload>,
    /// Size of a cell in pixels (images, size reports).
    pub(crate) cell_px: (u32, u32),
}

fn save_cursor(w: &mut crate::snapshot::W, c: &Cursor) {
    w.usize(c.x);
    w.usize(c.y);
    w.cell(&c.pen);
    w.bool(c.wrap_pending);
    w.bool(c.charsets[0]);
    w.bool(c.charsets[1]);
    w.bool(c.shift_out);
    w.bool(c.origin);
    w.u32(c.link);
}

fn load_cursor(r: &mut crate::snapshot::R) -> Option<Cursor> {
    Some(Cursor {
        x: r.usize()?,
        y: r.usize()?,
        pen: r.cell()?,
        wrap_pending: r.bool()?,
        charsets: [r.bool()?, r.bool()?],
        shift_out: r.bool()?,
        origin: r.bool()?,
        link: r.u32()?,
    })
}

fn save_modes(w: &mut crate::snapshot::W, m: &Modes) {
    for b in [
        m.cursor_visible,
        m.app_cursor,
        m.app_keypad,
        m.autowrap,
        m.insert,
        m.bracketed_paste,
        m.alt_screen,
        m.focus_events,
        m.synchronized,
        m.cursor_blink,
        m.grapheme_clusters,
    ] {
        w.bool(b);
    }
    w.u8(match m.mouse {
        MouseMode::Off => 0,
        MouseMode::X10 => 1,
        MouseMode::Click => 2,
        MouseMode::Drag => 3,
        MouseMode::Motion => 4,
    });
    w.u8(match m.mouse_encoding {
        MouseEncoding::X10 => 0,
        MouseEncoding::Utf8 => 1,
        MouseEncoding::Sgr => 2,
        MouseEncoding::Urxvt => 3,
        MouseEncoding::SgrPixels => 4,
    });
    w.u8(match m.cursor_shape {
        CursorShape::Block => 0,
        CursorShape::Underline => 1,
        CursorShape::Bar => 2,
        CursorShape::Default => 3,
    });
    w.u8(m.kitty_keyboard);
}

fn load_modes(r: &mut crate::snapshot::R) -> Option<Modes> {
    let mut b = [false; 11];
    for v in &mut b {
        *v = r.bool()?;
    }
    Some(Modes {
        cursor_visible: b[0],
        app_cursor: b[1],
        app_keypad: b[2],
        autowrap: b[3],
        insert: b[4],
        bracketed_paste: b[5],
        alt_screen: b[6],
        focus_events: b[7],
        synchronized: b[8],
        cursor_blink: b[9],
        grapheme_clusters: b[10],
        color_scheme_updates: false,
        mouse: match r.u8()? {
            0 => MouseMode::Off,
            1 => MouseMode::X10,
            2 => MouseMode::Click,
            3 => MouseMode::Drag,
            4 => MouseMode::Motion,
            _ => return None,
        },
        mouse_encoding: match r.u8()? {
            0 => MouseEncoding::X10,
            1 => MouseEncoding::Utf8,
            2 => MouseEncoding::Sgr,
            3 => MouseEncoding::Urxvt,
            4 => MouseEncoding::SgrPixels,
            _ => return None,
        },
        cursor_shape: match r.u8()? {
            0 => CursorShape::Block,
            1 => CursorShape::Underline,
            2 => CursorShape::Bar,
            3 => CursorShape::Default,
            _ => return None,
        },
        kitty_keyboard: r.u8()?,
    })
}

impl State {
    pub(crate) fn save(&self, w: &mut crate::snapshot::W) {
        w.usize(self.cols);
        w.usize(self.rows);
        w.grid(&self.grid);
        w.bool(self.saved_primary.is_some());
        if let Some((g, c)) = &self.saved_primary {
            w.grid(g);
            save_cursor(w, c);
        }
        save_cursor(w, &self.cursor);
        w.bool(self.saved_cursor.is_some());
        if let Some(c) = &self.saved_cursor {
            save_cursor(w, c);
        }
        save_modes(w, &self.modes);
        w.usize(self.scroll_top);
        w.usize(self.scroll_bottom);
        w.usize(self.tabs.len());
        for &t in &self.tabs {
            w.bool(t);
        }
        w.opt_str(self.title.as_deref());
        w.usize(self.clusters.len());
        for c in &self.clusters {
            w.str(c);
        }
        for stack in &self.kitty_stacks {
            w.bytes(stack);
        }
        w.bool(self.zwj_at.is_some());
        if let Some((x, y)) = self.zwj_at {
            w.usize(x);
            w.usize(y);
        }
        self.decos.save(w);
        w.u64(self.scrolled);
        for c in self.color_overrides.iter() {
            w.bool(c.is_some());
            if let Some(rgb) = c {
                w.0.extend_from_slice(rgb);
            }
        }
        for rgb in self.default_colors.iter() {
            w.0.extend_from_slice(rgb);
        }
        w.opt_str(self.cwd.as_deref());
        for g in &self.graphics {
            g.save(w);
        }
        w.bool(self.upload.is_some());
        if let Some(u) = &self.upload {
            u.save(w);
        }
        w.u32(self.cell_px.0);
        w.u32(self.cell_px.1);
    }

    pub(crate) fn load(r: &mut crate::snapshot::R) -> Option<Self> {
        let cols = r.usize()?;
        let rows = r.usize()?;
        let grid = r.grid()?;
        let saved_primary = if r.bool()? {
            Some((r.grid()?, load_cursor(r)?))
        } else {
            None
        };
        let cursor = load_cursor(r)?;
        let saved_cursor = if r.bool()? {
            Some(load_cursor(r)?)
        } else {
            None
        };
        let modes = load_modes(r)?;
        let scroll_top = r.usize()?;
        let scroll_bottom = r.usize()?;
        let n = r.len(1)?;
        let mut tabs = Vec::with_capacity(n);
        for _ in 0..n {
            tabs.push(r.bool()?);
        }
        let title = r.opt_string()?;
        let n = r.len(8)?;
        let mut clusters = Vec::with_capacity(n);
        for _ in 0..n {
            clusters.push(r.string()?);
        }
        let cluster_ids = clusters
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), i as u32))
            .collect();
        let kitty_stacks = [r.bytes()?.to_vec(), r.bytes()?.to_vec()];
        let zwj_at = if r.bool()? {
            Some((r.usize()?, r.usize()?))
        } else {
            None
        };
        let decos = Decos::load(r)?;
        let scrolled = r.u64()?;
        let mut color_overrides = Box::new([None; COLOR_COUNT]);
        for c in color_overrides.iter_mut() {
            if r.bool()? {
                *c = Some([r.u8()?, r.u8()?, r.u8()?]);
            }
        }
        let mut default_colors = Box::new([[0u8; 3]; COLOR_COUNT]);
        for c in default_colors.iter_mut() {
            *c = [r.u8()?, r.u8()?, r.u8()?];
        }
        let cwd = r.opt_string()?;
        let graphics = [
            crate::graphics::Graphics::load(r)?,
            crate::graphics::Graphics::load(r)?,
        ];
        let upload = if r.bool()? {
            Some(crate::graphics::Upload::load(r)?)
        } else {
            None
        };
        let cell_px = (r.u32()?, r.u32()?);
        // The rest of the code relies on these shapes.
        let shape_ok = |g: &Grid| g.cols == cols && g.rows.len() == rows;
        let fits = |c: &Cursor| c.x < cols.max(1) && c.y < rows;
        if cols == 0
            || rows == 0
            || !shape_ok(&grid)
            || saved_primary
                .as_ref()
                .is_some_and(|(g, c)| !shape_ok(g) || !fits(c))
            || !fits(&cursor)
            || saved_cursor.as_ref().is_some_and(|c| !fits(c))
            || scroll_top > scroll_bottom
            || scroll_bottom >= rows
            || tabs.len() != cols
            || grid.rows.iter().any(|row| row.cells.len() != cols)
        {
            return None;
        }
        Some(State {
            cols,
            rows,
            grid,
            saved_primary,
            cursor,
            saved_cursor,
            modes,
            scroll_top,
            scroll_bottom,
            tabs,
            title,
            title_changed: false,
            responses: Vec::new(),
            display_offset: 0,
            dirty: true,
            selection: None,
            clusters,
            cluster_ids,
            kitty_stacks,
            zwj_at,
            decos,
            notifications: Vec::new(),
            pointer_shapes: Vec::new(),
            command_started: None,
            finished: Vec::new(),
            scrolled,
            color_overrides,
            default_colors,
            clipboard: Vec::new(),
            bell: false,
            cwd,
            graphics,
            upload,
            cell_px,
        })
    }
}

impl Term {
    pub(crate) fn from_parts(parser: Parser, state: State) -> Self {
        Self { parser, state }
    }

    pub(crate) fn parser_ref(&self) -> &Parser {
        &self.parser
    }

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
                selection: None,
                clusters: Vec::new(),
                cluster_ids: HashMap::new(),
                kitty_stacks: [Vec::new(), Vec::new()],
                zwj_at: None,
                decos: Decos::default(),
                notifications: Vec::new(),
                pointer_shapes: Vec::new(),
                command_started: None,
                finished: Vec::new(),
                scrolled: 0,
                color_overrides: Box::new([None; COLOR_COUNT]),
                default_colors: Box::new(xterm_colors()),
                clipboard: Vec::new(),
                bell: false,
                cwd: None,
                graphics: Default::default(),
                upload: None,
                cell_px: (8, 16),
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

    pub fn set_scrollback_limit(&mut self, limit: usize) {
        let s = &mut self.state;
        s.grid.scrollback_limit = limit;
        let excess = s.grid.scrollback.len().saturating_sub(limit);
        s.grid.scrollback.drain(..excess);
        s.display_offset = s.display_offset.min(s.grid.scrollback.len());
        s.selection = None;
        s.dirty = true;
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
        s.scrolled += shifted as u64;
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
        s.selection = None;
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

    /// Clipboard writes requested by the application (OSC 52) since the last call.
    pub fn take_clipboard_requests(&mut self) -> Vec<ClipboardRequest> {
        std::mem::take(&mut self.state.clipboard)
    }

    /// Whether the bell rang since the last call.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.state.bell)
    }

    /// Working directory reported by the shell (OSC 7, a `file://` URL).
    pub fn cwd(&self) -> Option<&str> {
        self.state.cwd.as_deref()
    }

    /// The window title set by the application (OSC 0 / 2).
    pub fn title(&self) -> Option<&str> {
        self.state.title.as_deref()
    }

    /// The underline color of `cell` (SGR 58); `None` = the text color.
    pub fn underline_color(&self, cell: &Cell) -> Option<Color> {
        match cell.ul {
            0 => None,
            n @ 1..=256 => Some(Color::Indexed((n - 1) as u8)),
            n => match self.state.decos.get(n).ul {
                Color::Default => None,
                c => Some(c),
            },
        }
    }

    /// The hyperlink number of `cell` (0 = none). Cells of one link share it.
    #[inline]
    pub fn link_id(&self, cell: &Cell) -> u32 {
        if cell.ul <= 256 {
            0
        } else {
            self.state.decos.get(cell.ul).link
        }
    }

    /// The hyperlink (OSC 8) of `cell`.
    pub fn hyperlink(&self, cell: &Cell) -> Option<&Hyperlink> {
        self.state.decos.link(self.link_id(cell))
    }

    /// Desktop notifications requested since the last call (OSC 9 / 777).
    /// The pointer shape the program asked for (OSC 22), as a CSS cursor
    /// name; `None` = the terminal's own.
    pub fn pointer_shape(&self) -> Option<&str> {
        self.state.pointer_shapes.last().map(String::as_str)
    }

    pub fn take_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.state.notifications)
    }

    /// The full text of a cell: its grapheme cluster if it has combining
    /// marks, otherwise `None` (use `cell.ch`).
    pub fn cluster(&self, cell: &Cell) -> Option<&str> {
        if !cell.flags.contains(Flags::CLUSTER) {
            return None;
        }
        let id = (cell.ch as u32).checked_sub(CLUSTER_BASE)?;
        self.state.clusters.get(id as usize).map(String::as_str)
    }

    /// A color the application set (OSC 4/10/11/12), by table index:
    /// 0–255 palette, then [`COLOR_FG`], [`COLOR_BG`], [`COLOR_CURSOR`].
    pub fn color_override(&self, index: usize) -> Option<[u8; 3]> {
        self.state.color_overrides.get(index).copied().flatten()
    }

    /// The frontend's colors, reported when the application queries a color
    /// it has not set.
    ///
    /// With mode 2031 on, a switch between light and dark queues a report
    /// (`take_responses`): the caller sends it to the program.
    pub fn set_default_colors(&mut self, colors: [[u8; 3]; COLOR_COUNT]) {
        let dark = self.state.is_dark();
        *self.state.default_colors = colors;
        if self.state.modes.color_scheme_updates && self.state.is_dark() != dark {
            self.state.report_color_scheme();
        }
    }
}

/// The CSS cursor names OSC 22 accepts (kitty's list).
const POINTER_SHAPES: &[&str] = &[
    "alias",
    "cell",
    "copy",
    "crosshair",
    "default",
    "e-resize",
    "ew-resize",
    "grab",
    "grabbing",
    "help",
    "move",
    "n-resize",
    "ne-resize",
    "nesw-resize",
    "no-drop",
    "not-allowed",
    "ns-resize",
    "nw-resize",
    "nwse-resize",
    "pointer",
    "progress",
    "s-resize",
    "se-resize",
    "sw-resize",
    "text",
    "vertical-text",
    "w-resize",
    "wait",
    "zoom-in",
    "zoom-out",
    "col-resize",
    "row-resize",
    "all-scroll",
    "context-menu",
];

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|i| i % TAB_WIDTH == 0).collect()
}

/// xterm's default colors, used until the frontend provides its own.
fn xterm_colors() -> [[u8; 3]; COLOR_COUNT] {
    const ANSI: [[u8; 3]; 16] = [
        [0, 0, 0],
        [205, 0, 0],
        [0, 205, 0],
        [205, 205, 0],
        [0, 0, 238],
        [205, 0, 205],
        [0, 205, 205],
        [229, 229, 229],
        [127, 127, 127],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [92, 92, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];
    let mut c = [[0u8; 3]; COLOR_COUNT];
    c[..16].copy_from_slice(&ANSI);
    for (i, slot) in c.iter_mut().enumerate().take(232).skip(16) {
        let i = i - 16;
        let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
        *slot = [level(i / 36), level((i / 6) % 6), level(i % 6)];
    }
    for (i, slot) in c.iter_mut().enumerate().take(256).skip(232) {
        let v = (8 + (i - 232) * 10) as u8;
        *slot = [v, v, v];
    }
    c[COLOR_FG] = [229, 229, 229];
    c[COLOR_BG] = [0, 0, 0];
    c[COLOR_CURSOR] = [229, 229, 229];
    c
}

/// `c.width()`, with the blocks most text is made of answered without the
/// table lookup: Latin-1 and Latin Extended, CJK punctuation, kana, CJK
/// ideographs and Hangul syllables (`tests::char_width_matches_unicode_width`
/// checks every character).
#[inline(always)]
fn char_width(c: char) -> Option<usize> {
    match c as u32 {
        0x3041..=0x3096 | 0x30a1..=0x30fa | 0x4e00..=0x9fff | 0xac00..=0xd7a3 => Some(2),
        0x3000..=0x3029 | 0x3030..=0x303e => Some(2),
        0xa0..=0xac | 0xae..=0x2ff => Some(1),
        _ => char_width_table(c),
    }
}

#[inline(never)]
fn char_width_table(c: char) -> Option<usize> {
    c.width()
}

/// The width of a character [`State::put_text`] may write straight into the
/// row: one or two cells, and nothing that could join the previous grapheme
/// (combining marks, skin tones, flags) or needs special handling.
#[inline(always)]
fn simple_width(c: char) -> Option<usize> {
    // The common blocks first (as in `char_width`; none of the exceptions
    // below are in them).
    match c as u32 {
        0x3041..=0x3096 | 0x30a1..=0x30fa | 0x4e00..=0x9fff | 0xac00..=0xd7a3 => Some(2),
        _ => simple_width_other(c),
    }
}

#[inline(never)]
fn simple_width_other(c: char) -> Option<usize> {
    if c == PLACEHOLDER_CHAR || is_emoji_modifier(c) || is_regional_indicator(c) {
        return None;
    }
    match char_width(c) {
        Some(w @ 1..=2) => Some(w),
        _ => None,
    }
}

/// DEC special graphics (`ESC ( 0`): line drawing for `_` and `` ` ``..`~`.
fn dec_graphics(c: char) -> char {
    const TABLE: &[char; 32] = &[
        ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻',
        '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    match c {
        '_'..='~' => TABLE[c as usize - '_' as usize],
        _ => c,
    }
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

    /// Top and bottom rows the cursor may address (DECOM).
    fn addressable(&self) -> (usize, usize) {
        if self.cursor.origin {
            (self.scroll_top, self.scroll_bottom)
        } else {
            (0, self.rows - 1)
        }
    }

    pub(crate) fn linefeed(&mut self) {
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
        if save {
            if self.display_offset > 0 {
                // Keep the scrolled-back view anchored to the same content.
                self.display_offset = (self.display_offset + n).min(self.grid.scrollback.len());
            }
            self.selection_scrolled(n);
            self.scrolled += n.min(self.scroll_bottom + 1) as u64;
        } else {
            self.selection = None;
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let blank = self.blank();
        self.grid
            .scroll_down(self.scroll_top, self.scroll_bottom, n, blank);
        self.selection = None;
    }

    fn goto(&mut self, x: usize, y: usize) {
        self.cursor.x = x.min(self.cols - 1);
        self.cursor.y = y.min(self.rows - 1);
        self.cursor.wrap_pending = false;
    }

    /// Absolute positioning (CUP, VPA), relative to the scroll region in origin mode.
    fn goto_origin(&mut self, x: usize, y: usize) {
        let (top, bottom) = self.addressable();
        self.goto(x, (top + y).min(bottom));
    }

    /// Intern `s` as a grapheme cluster; `None` when the table is full.
    fn intern_cluster(&mut self, s: String) -> Option<char> {
        let id = match self.cluster_ids.get(&s) {
            Some(&id) => id,
            None => {
                let id = self.clusters.len() as u32;
                if id > CLUSTER_MAX {
                    return None;
                }
                self.clusters.push(s.clone());
                self.cluster_ids.insert(s, id);
                id
            }
        };
        char::from_u32(CLUSTER_BASE + id)
    }

    /// Append a zero-width character (combining mark, ZWJ, variation selector)
    /// to the character before the cursor.
    /// The cell the last printed character went into (the start of a wide
    /// character), if there is one.
    fn previous_cell(&self) -> Option<(usize, usize)> {
        let (mut x, y) = (self.cursor.x, self.cursor.y);
        if !self.cursor.wrap_pending {
            x = x.checked_sub(1)?;
        }
        if self.grid.rows[y].cells[x]
            .flags
            .contains(Flags::WIDE_SPACER)
            && x > 0
        {
            x -= 1;
        }
        Some((x, y))
    }

    /// Whether `c` continues the grapheme in the previous cell even though it
    /// has a width of its own: emoji skin tones, and anything after a
    /// zero-width joiner (👩‍💻).
    fn joins_previous(&self, c: char) -> bool {
        is_emoji_modifier(c) || self.zwj_at.is_some() && self.zwj_at == self.previous_cell()
    }

    fn cluster_text(&self, cell: Cell) -> Option<&str> {
        let id = (cell.ch as u32).wrapping_sub(CLUSTER_BASE) as usize;
        self.clusters.get(id).map(String::as_str)
    }

    /// Append `c` to the grapheme in the previous cell; false if there is
    /// nothing to attach it to.
    fn combine(&mut self, c: char) -> bool {
        let Some((x, y)) = self.previous_cell() else {
            return false;
        };
        let cell = self.grid.rows[y].cells[x];
        if cell.ch == ' ' && !cell.flags.contains(Flags::CLUSTER) {
            return false;
        }
        let mut text = match cell.flags.contains(Flags::CLUSTER) {
            true => match self.cluster_text(cell) {
                Some(s) => s.to_owned(),
                None => return false,
            },
            false => cell.ch.to_string(),
        };
        text.push(c);
        if let Some(ch) = self.intern_cluster(text) {
            let cell = &mut self.grid.rows[y].cells[x];
            cell.ch = ch;
            cell.flags.insert(Flags::CLUSTER);
            self.zwj_at = (c == '\u{200D}').then_some((x, y));
        }
        true
    }

    /// Make the narrow grapheme before the cursor two cells wide (mode 2027:
    /// `❤️`, flags), when there is room on the line.
    fn widen_previous(&mut self) {
        let Some((x, y)) = self.previous_cell() else {
            return;
        };
        let cols = self.cols;
        if x + 1 >= cols || self.cursor.wrap_pending {
            return;
        }
        let row = &mut self.grid.rows[y];
        let cell = row.cells[x];
        if cell.flags.contains(Flags::WIDE) {
            return;
        }
        row.touch(x + 2);
        row.cells[x].flags.insert(Flags::WIDE);
        if row.cells[x + 1].flags.contains(Flags::WIDE) && x + 2 < cols {
            row.cells[x + 2] = Cell::blank(&cell);
        }
        let mut spacer_flags = cell.flags.intersection(Flags::STYLE_MASK);
        spacer_flags.insert(Flags::WIDE_SPACER);
        row.cells[x + 1] = Cell {
            ch: ' ',
            fg: cell.fg,
            bg: cell.bg,
            flags: spacer_flags,
            ul: cell.ul,
        };
        if x + 2 >= cols {
            self.cursor.x = cols - 1;
            self.cursor.wrap_pending = true;
        } else {
            self.cursor.x = x + 2;
        }
    }

    /// Insert mode: shift the rest of the line right to make room.
    #[cold]
    fn insert_for(&mut self, width: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let blank = self.blank();
        let cols = self.cols;
        let row = self.row_mut(y);
        row.touch(cols);
        row.cells[x..].rotate_right(width);
        crate::grid::fill(&mut row.cells[x..x + width], blank);
        // A wide character pushed half off the edge is cut.
        if row.cells[cols - 1].flags.contains(Flags::WIDE) {
            row.cells[cols - 1] = blank;
        }
    }

    /// A character with a width of its own that may still belong to the
    /// previous grapheme (see [`State::joins_previous`]); `true` if joined.
    #[cold]
    fn join_wide(&mut self, c: char) -> bool {
        if is_regional_indicator(c) {
            // Two regional indicators make one flag (mode 2027).
            let lone_ri = self.modes.grapheme_clusters
                && self.previous_cell().is_some_and(|(x, y)| {
                    let cell = self.grid.rows[y].cells[x];
                    !cell.flags.contains(Flags::CLUSTER) && is_regional_indicator(cell.ch)
                });
            if lone_ri && self.combine(c) {
                self.widen_previous();
                return true;
            }
            if self.zwj_at.is_none() {
                return false;
            }
        }
        if self.joins_previous(c) && self.combine(c) {
            return true;
        }
        self.zwj_at = None;
        false
    }

    fn put_char(&mut self, c: char) {
        // The DEC line drawing set only remaps ASCII.
        let c = if c.is_ascii() && self.cursor.charsets[self.cursor.shift_out as usize] {
            dec_graphics(c)
        } else {
            c
        };
        let width = if c == PLACEHOLDER_CHAR {
            // Kitty placeholders are always one cell, whatever the font/table
            // says about private-use characters.
            1
        } else {
            match char_width(c) {
                // Control characters print nothing.
                None => return,
                Some(0) => {
                    if self.combine(c) && c == '\u{FE0F}' && self.modes.grapheme_clusters {
                        self.widen_previous();
                    }
                    return;
                }
                Some(w) => {
                    if (self.zwj_at.is_some() || is_emoji_modifier(c) || is_regional_indicator(c))
                        && self.join_wide(c)
                    {
                        return;
                    }
                    w
                }
            }
        };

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

        if self.modes.insert {
            self.insert_for(width);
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
            ul: pen.ul,
        };
        if c == PLACEHOLDER_CHAR {
            row.cells[x].flags.insert(Flags::PLACEHOLDER);
        }
        if width == 2 {
            let mut spacer_flags = pen.flags.intersection(Flags::STYLE_MASK);
            spacer_flags.insert(Flags::WIDE_SPACER);
            row.cells[x + 1] = Cell {
                ch: ' ',
                fg: pen.fg,
                bg: pen.bg,
                flags: spacer_flags,
                ul: pen.ul,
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

    /// A run of non-ASCII characters. Plain one- and two-cell characters are
    /// written straight into the row; anything that might join a grapheme,
    /// wrap a wide character or needs a mode goes through [`State::put_char`].
    fn put_text(&mut self, s: &[char]) {
        if !self.modes.autowrap || self.modes.insert {
            for &c in s {
                self.put_char(c);
            }
            return;
        }
        let pen = self.cursor.pen;
        let style = pen.flags.intersection(Flags::STYLE_MASK);
        let template = |flags: Flags| {
            CellTemplate::new(Cell {
                ch: '\0',
                fg: pen.fg,
                bg: pen.bg,
                flags,
                ul: pen.ul,
            })
        };
        let narrow = template(style);
        let mut wide_flags = style;
        wide_flags.insert(Flags::WIDE);
        let wide = template(wide_flags);
        let mut spacer_flags = style;
        spacer_flags.insert(Flags::WIDE_SPACER);
        let spacer = template(spacer_flags);
        let cols = self.cols;
        let mut i = 0;
        while i < s.len() {
            let c = s[i];
            let width = match simple_width(c) {
                Some(w) if self.zwj_at.is_none() => w,
                _ => {
                    self.put_char(c);
                    i += 1;
                    continue;
                }
            };
            if self.cursor.wrap_pending {
                self.row_mut(self.cursor.y).wrapped = true;
                self.cursor.x = 0;
                self.linefeed();
            }
            if width == 2 && self.cursor.x + 1 >= cols {
                self.put_char(c);
                i += 1;
                continue;
            }
            // Fill the rest of this row without leaving it.
            let y = self.cursor.y;
            let row = &mut self.grid.rows[y];
            let cells = &mut row.cells[..cols];
            let mut x = self.cursor.x;
            let mut width = width;
            let mut last;
            loop {
                let c = s[i];
                // Overwriting half of a wide character clears the other half.
                let old = cells[x].flags;
                if old.0 & (Flags::WIDE.0 | Flags::WIDE_SPACER.0) != 0 {
                    if old.contains(Flags::WIDE_SPACER) && x > 0 {
                        cells[x - 1] = Cell::blank(&pen);
                    }
                    if old.contains(Flags::WIDE) && x + 1 < cols {
                        cells[x + 1] = Cell::blank(&pen);
                    }
                }
                if width == 1 {
                    narrow.write(&mut cells[x], c);
                } else {
                    wide.write(&mut cells[x], c);
                    spacer.write(&mut cells[x + 1], ' ');
                }
                last = x;
                x += width;
                i += 1;
                if x >= cols || i == s.len() {
                    break;
                }
                match simple_width(s[i]) {
                    Some(w) if x + w <= cols => width = w,
                    _ => break,
                }
            }
            // As `put_char` would: two past the last character written.
            row.touch(last + 2);
            if x >= cols {
                self.cursor.x = cols - 1;
                self.cursor.wrap_pending = true;
            } else {
                self.cursor.x = x;
            }
        }
    }

    /// Bulk write of printable ASCII (the hot path): fills whole row segments at once.
    fn put_ascii(&mut self, mut s: &[u8]) {
        if !self.modes.autowrap
            || self.modes.insert
            || self.cursor.charsets[self.cursor.shift_out as usize]
        {
            for &b in s {
                self.put_char(b as char);
            }
            return;
        }
        let pen = self.cursor.pen;
        let template = CellTemplate::new(Cell {
            ch: '\0',
            fg: pen.fg,
            bg: pen.bg,
            flags: pen.flags.intersection(Flags::STYLE_MASK),
            ul: pen.ul,
        });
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

            template.write_ascii(&mut cells[x..end], &s[..n]);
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
            crate::grid::fill(&mut row.cells[from..to], blank);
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
                self.clear_images(true, false);
            }
            3 => {
                self.clear_images(false, true);
                self.grid.scrollback.clear();
                self.display_offset = 0;
                self.selection = None;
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
        crate::grid::fill(&mut cells[x..x + n], blank);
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
        crate::grid::fill(&mut cells[len - n..], blank);
    }

    fn insert_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.scroll_top || y > self.scroll_bottom {
            return;
        }
        let blank = self.blank();
        self.grid.scroll_down(y, self.scroll_bottom, n, blank);
        self.cursor.x = 0;
        self.selection = None;
    }

    fn delete_lines(&mut self, n: usize) {
        let y = self.cursor.y;
        if y < self.scroll_top || y > self.scroll_bottom {
            return;
        }
        let blank = self.blank();
        self.grid.scroll_up(y, self.scroll_bottom, n, blank, false);
        self.cursor.x = 0;
        self.selection = None;
    }

    fn set_alt_screen(&mut self, on: bool, save_cursor: bool) {
        if on == self.modes.alt_screen {
            return;
        }
        if on {
            self.graphics[1] = Default::default();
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
        self.selection = None;
        self.sync_kitty_flags();
    }

    fn kitty_stack(&mut self) -> &mut Vec<u8> {
        &mut self.kitty_stacks[self.modes.alt_screen as usize]
    }

    fn sync_kitty_flags(&mut self) {
        self.modes.kitty_keyboard = self.kitty_stack().last().copied().unwrap_or(0);
    }

    fn set_mode(&mut self, mode: u16, on: bool) {
        if mode == 4 {
            self.modes.insert = on;
        }
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        let mouse = |m| if on { m } else { MouseMode::Off };
        let encoding = |e| if on { e } else { MouseEncoding::X10 };
        match mode {
            1 => self.modes.app_cursor = on,
            6 => {
                self.cursor.origin = on;
                self.goto_origin(0, 0);
            }
            7 => self.modes.autowrap = on,
            9 => self.modes.mouse = mouse(MouseMode::X10),
            12 => self.modes.cursor_blink = on,
            25 => self.modes.cursor_visible = on,
            47 | 1047 => self.set_alt_screen(on, false),
            1000 => self.modes.mouse = mouse(MouseMode::Click),
            1002 => self.modes.mouse = mouse(MouseMode::Drag),
            1003 => self.modes.mouse = mouse(MouseMode::Motion),
            1004 => self.modes.focus_events = on,
            1005 => self.modes.mouse_encoding = encoding(MouseEncoding::Utf8),
            1006 => self.modes.mouse_encoding = encoding(MouseEncoding::Sgr),
            1015 => self.modes.mouse_encoding = encoding(MouseEncoding::Urxvt),
            1016 => self.modes.mouse_encoding = encoding(MouseEncoding::SgrPixels),
            1048 => {
                if on {
                    self.saved_cursor = Some(self.cursor);
                } else if let Some(c) = self.saved_cursor {
                    self.cursor = c;
                }
            }
            1049 => self.set_alt_screen(on, true),
            2004 => self.modes.bracketed_paste = on,
            2026 => self.modes.synchronized = on,
            2027 => self.modes.grapheme_clusters = on,
            2031 => self.modes.color_scheme_updates = on,
            _ => {}
        }
    }

    /// DECRQM reply value: 1 set, 2 reset, 0 unknown.
    fn private_mode_state(&self, mode: u16) -> u8 {
        let m = &self.modes;
        let state = match mode {
            1 => m.app_cursor,
            6 => self.cursor.origin,
            7 => m.autowrap,
            9 => m.mouse == MouseMode::X10,
            12 => m.cursor_blink,
            25 => m.cursor_visible,
            47 | 1047 | 1049 => m.alt_screen,
            1000 => m.mouse == MouseMode::Click,
            1002 => m.mouse == MouseMode::Drag,
            1003 => m.mouse == MouseMode::Motion,
            1004 => m.focus_events,
            1005 => m.mouse_encoding == MouseEncoding::Utf8,
            1006 => m.mouse_encoding == MouseEncoding::Sgr,
            1015 => m.mouse_encoding == MouseEncoding::Urxvt,
            1016 => m.mouse_encoding == MouseEncoding::SgrPixels,
            2004 => m.bracketed_paste,
            2026 => m.synchronized,
            2027 => m.grapheme_clusters,
            2031 => m.color_scheme_updates,
            _ => return 0,
        };
        if state { 1 } else { 2 }
    }

    /// DECSTR: soft reset.
    fn soft_reset(&mut self) {
        let keep = (self.modes.alt_screen, self.modes.kitty_keyboard);
        self.modes = Modes {
            alt_screen: keep.0,
            kitty_keyboard: keep.1,
            ..Modes::default()
        };
        self.cursor.pen = Cell::default();
        self.cursor.link = 0;
        self.cursor.charsets = [false; 2];
        self.cursor.shift_out = false;
        self.cursor.origin = false;
        self.cursor.wrap_pending = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.saved_cursor = None;
    }

    fn kitty_keyboard(&mut self, marker: u8, args: &[u16]) {
        match marker {
            b'?' => {
                let reply = format!("\x1b[?{}u", self.modes.kitty_keyboard);
                self.responses.extend_from_slice(reply.as_bytes());
            }
            b'>' => {
                let flags = args.first().copied().unwrap_or(0) as u8 & 0x1f;
                let stack = self.kitty_stack();
                if stack.len() == KITTY_STACK_MAX {
                    stack.remove(0);
                }
                stack.push(flags);
            }
            b'<' => {
                let n = arg(args, 0, 1) as usize;
                let stack = self.kitty_stack();
                let keep = stack.len().saturating_sub(n);
                stack.truncate(keep);
            }
            b'=' => {
                let flags = args.first().copied().unwrap_or(0) as u8 & 0x1f;
                let mode = arg(args, 1, 1);
                let stack = self.kitty_stack();
                if stack.is_empty() {
                    stack.push(0);
                }
                let top = stack.last_mut().unwrap();
                match mode {
                    1 => *top = flags,
                    2 => *top |= flags,
                    3 => *top &= !flags,
                    _ => {}
                }
            }
            _ => return,
        }
        self.sync_kitty_flags();
    }

    fn sgr(&mut self, params: &Params) {
        if params.is_empty() {
            self.cursor.pen = Cell::default();
            if self.cursor.link != 0 {
                self.set_pen_deco(Color::Default);
            }
            return;
        }
        let mut iter = params.iter();
        while let Some(param) = iter.next() {
            let pen = &mut self.cursor.pen;
            match param[0] {
                0 => {
                    *pen = Cell::default();
                    // `pen.ul` is already right unless a link is open.
                    if self.cursor.link != 0 {
                        self.set_pen_deco(Color::Default);
                    }
                }
                1 => pen.flags.insert(Flags::BOLD),
                2 => pen.flags.insert(Flags::DIM),
                3 => pen.flags.insert(Flags::ITALIC),
                4 => pen.flags.set_underline(match param.get(1) {
                    None | Some(1) => UnderlineStyle::Single,
                    Some(0) => UnderlineStyle::None,
                    Some(2) => UnderlineStyle::Double,
                    Some(3) => UnderlineStyle::Curly,
                    Some(4) => UnderlineStyle::Dotted,
                    Some(5) => UnderlineStyle::Dashed,
                    Some(_) => continue,
                }),
                5 | 6 => pen.flags.insert(Flags::BLINK),
                7 => pen.flags.insert(Flags::REVERSE),
                8 => pen.flags.insert(Flags::HIDDEN),
                9 => pen.flags.insert(Flags::STRIKE),
                21 => pen.flags.set_underline(UnderlineStyle::Double),
                22 => {
                    pen.flags.remove(Flags::BOLD);
                    pen.flags.remove(Flags::DIM);
                }
                23 => pen.flags.remove(Flags::ITALIC),
                24 => pen.flags.set_underline(UnderlineStyle::None),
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
                58 => {
                    if let Some(c) = extended_color(param, &mut iter) {
                        self.set_pen_deco(c);
                    }
                }
                59 => self.set_pen_deco(Color::Default),
                n @ 90..=97 => pen.fg = Color::Indexed((n - 90 + 8) as u8),
                n @ 100..=107 => pen.bg = Color::Indexed((n - 100 + 8) as u8),
                _ => {}
            }
        }
    }

    /// Set the pen's underline color (`Default` = text color), keeping its
    /// hyperlink.
    #[cold]
    fn set_pen_deco(&mut self, ul: Color) {
        let deco = Deco {
            ul,
            link: self.cursor.link,
        };
        self.cursor.pen.ul = match self.decos.encode(deco) {
            Some(v) => v,
            None => {
                // Compaction renumbers links, the pen's included.
                self.compact_decos();
                let deco = Deco {
                    ul,
                    link: self.cursor.link,
                };
                self.decos.encode(deco).unwrap_or(0)
            }
        };
    }

    /// Drop decorations no cell or pen refers to any more.
    fn compact_decos(&mut self) {
        let mut decos = std::mem::take(&mut self.decos);
        decos.compact(&mut |ul, link| {
            let grids =
                std::iter::once(&mut self.grid).chain(self.saved_primary.as_mut().map(|(g, _)| g));
            for grid in grids {
                for row in grid.rows.iter_mut().chain(grid.scrollback.iter_mut()) {
                    for cell in &mut row.cells[..row.occ] {
                        ul(&mut cell.ul);
                    }
                }
            }
            let cursors = std::iter::once(&mut self.cursor)
                .chain(self.saved_cursor.as_mut())
                .chain(self.saved_primary.as_mut().map(|(_, c)| c));
            for c in cursors {
                ul(&mut c.pen.ul);
                link(&mut c.link);
            }
        });
        self.decos = decos;
    }

    /// OSC 8: start (or with an empty URI, end) a hyperlink.
    fn osc_hyperlink(&mut self, params: &[u8], uri: &[u8]) {
        self.cursor.link = if uri.is_empty() {
            0
        } else {
            let id = params
                .split(|&b| b == b':')
                .find_map(|kv| kv.strip_prefix(b"id="))
                .filter(|id| !id.is_empty())
                .map(|id| String::from_utf8_lossy(id).into_owned());
            let link = Hyperlink {
                uri: String::from_utf8_lossy(uri).into_owned(),
                id,
            };
            match self.decos.intern_link(link.clone()) {
                Some(n) => n,
                None => {
                    self.compact_decos();
                    self.decos.intern_link(link).unwrap_or(0)
                }
            }
        };
        let ul = self.decos.get(self.cursor.pen.ul).ul;
        self.set_pen_deco(ul);
    }

    /// OSC 4 / 10 / 11 / 12: set colors, or reply to `?` queries.
    fn osc_color(&mut self, index: usize, spec: &[u8], osc_prefix: &str, terminator: &str) {
        if spec == b"?" {
            let rgb = self.color_overrides[index].unwrap_or(self.default_colors[index]);
            let reply = format!("\x1b]{osc_prefix};{}{terminator}", osc::format_color(rgb));
            self.responses.extend_from_slice(reply.as_bytes());
        } else if let Some(rgb) = osc::parse_color(spec) {
            self.color_overrides[index] = Some(rgb);
            self.dirty = true;
        }
    }

    /// OSC 22 (xterm, with kitty's `>` push, `<` pop and `?` query).
    fn osc_pointer(&mut self, arg: &[u8], terminator: &str) {
        let Ok(arg) = std::str::from_utf8(arg) else {
            return;
        };
        if let Some(names) = arg.strip_prefix('?') {
            let answers: Vec<&str> = names
                .split(',')
                .map(|n| match n {
                    "__current__" => self.pointer_shapes.last().map_or("0", String::as_str),
                    "__default__" | "__grabbed__" => "text",
                    n if POINTER_SHAPES.contains(&n) => "1",
                    _ => "0",
                })
                .collect();
            let reply = format!("\x1b]22;{}{terminator}", answers.join(","));
            self.responses.extend_from_slice(reply.as_bytes());
            return;
        }
        let shape = |n: &str| POINTER_SHAPES.contains(&n).then(|| n.to_owned());
        if let Some(names) = arg.strip_prefix('>') {
            for n in names.split(',') {
                if self.pointer_shapes.len() < 16
                    && let Some(s) = shape(n)
                {
                    self.pointer_shapes.push(s);
                }
            }
        } else if arg.starts_with('<') {
            self.pointer_shapes.pop();
        } else {
            // xterm: set (replacing the stack); empty or `default` resets.
            self.pointer_shapes.clear();
            if let Some(s) = shape(arg).filter(|s| s != "default") {
                self.pointer_shapes.push(s);
            }
        }
        self.dirty = true;
    }

    /// Whether the background is dark (the application's OSC 11 color, or
    /// the frontend's).
    fn is_dark(&self) -> bool {
        let [r, g, b] = self.color_overrides[COLOR_BG].unwrap_or(self.default_colors[COLOR_BG]);
        // Rec. 709 luma.
        0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32 <= 127.5
    }

    fn report_color_scheme(&mut self) {
        let reply = if self.is_dark() {
            b"\x1b[?997;1n"
        } else {
            b"\x1b[?997;2n"
        };
        self.responses.extend_from_slice(reply);
    }

    fn notify(&mut self, title: String, body: &[u8]) {
        // Bounded, in case nothing ever takes them.
        if self.notifications.len() < 16 {
            self.notifications.push(Notification {
                title,
                body: String::from_utf8_lossy(body).into_owned(),
            });
        }
    }

    fn osc_clipboard(&mut self, targets: &[u8], data: &[u8]) {
        // Reading the clipboard is not offered: it would let any program
        // that can print to the terminal read the user's clipboard.
        if data == b"?" {
            return;
        }
        let Some(text) = osc::base64_decode(data).and_then(|b| String::from_utf8(b).ok()) else {
            return;
        };
        let primary = !targets.is_empty() && targets.iter().all(|&t| t == b'p' || t == b's');
        self.clipboard.push(ClipboardRequest { primary, text });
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

/// Regional indicator symbols (U+1F1E6..=U+1F1FF), two of which make a flag.
#[inline]
fn is_regional_indicator(c: char) -> bool {
    (c as u32).wrapping_sub(0x1f1e6) < 26
}

/// Emoji skin tone modifiers (U+1F3FB..=U+1F3FF).
#[inline]
fn is_emoji_modifier(c: char) -> bool {
    (c as u32).wrapping_sub(0x1f3fb) < 5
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

    fn print_chars(&mut self, s: &[char]) {
        self.put_text(s);
        self.dirty = true;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => {
                self.bell = true;
                return;
            }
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
            0x0e => self.cursor.shift_out = true,
            0x0f => self.cursor.shift_out = false,
            _ => return,
        }
        self.dirty = true;
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        // SGR is by far the most common sequence and reads its parameters
        // itself (with subparameters): skip the generic preparation.
        if action == 'm' && intermediates.is_empty() {
            self.sgr(params);
            return;
        }
        // A private marker (`?`, `>`, `<`, `=`) comes first; then at most
        // one intermediate byte (` `, `$`, `!`, ...).
        let (marker, inter) = match intermediates {
            [m @ (b'?' | b'>' | b'<' | b'='), rest @ ..] => {
                (*m, rest.first().copied().unwrap_or(0))
            }
            [i, ..] => (0, *i),
            [] => (0, 0),
        };
        // First value of each parameter; subparameters are only used by SGR.
        let mut buf = [0u16; 16];
        let mut len = 0;
        for p in params.iter().take(buf.len()) {
            buf[len] = p[0];
            len += 1;
        }
        let args = &buf[..len];
        let n = arg(args, 0, 1) as usize;

        match (action, marker, inter) {
            ('@', 0, 0) => self.insert_blank(n),
            ('A', 0, 0) => {
                let top = if self.cursor.y >= self.scroll_top {
                    self.scroll_top
                } else {
                    0
                };
                self.goto(self.cursor.x, self.cursor.y.saturating_sub(n).max(top));
            }
            ('B' | 'e', 0, 0) => {
                let bottom = if self.cursor.y <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows - 1
                };
                self.goto(self.cursor.x, (self.cursor.y + n).min(bottom));
            }
            ('C' | 'a', 0, 0) => self.goto(self.cursor.x + n, self.cursor.y),
            ('D', 0, 0) => self.goto(self.cursor.x.saturating_sub(n), self.cursor.y),
            ('E', 0, 0) => self.goto(0, self.cursor.y + n),
            ('F', 0, 0) => self.goto(0, self.cursor.y.saturating_sub(n)),
            ('G' | '`', 0, 0) => self.goto(n - 1, self.cursor.y),
            ('H' | 'f', 0, 0) => {
                let y = arg(args, 0, 1) as usize - 1;
                let x = arg(args, 1, 1) as usize - 1;
                self.goto_origin(x, y);
            }
            ('I', 0, 0) => {
                for _ in 0..n {
                    self.execute(0x09);
                }
            }
            ('J', 0 | b'?', 0) => self.erase_display(args.first().copied().unwrap_or(0)),
            ('K', 0 | b'?', 0) => self.erase_line(args.first().copied().unwrap_or(0)),
            ('L', 0, 0) => self.insert_lines(n),
            ('M', 0, 0) => self.delete_lines(n),
            ('P', 0, 0) => self.delete_chars(n),
            ('S', 0, 0) => self.scroll_up(n),
            ('T', 0, 0) => self.scroll_down(n),
            ('X', 0, 0) => {
                let x = self.cursor.x;
                self.erase_cells(self.cursor.y, x, x + n);
            }
            ('Z', 0, 0) => {
                let mut x = self.cursor.x;
                for _ in 0..n {
                    x = x.saturating_sub(1);
                    while x > 0 && !self.tabs[x] {
                        x -= 1;
                    }
                }
                self.goto(x, self.cursor.y);
            }
            ('b', 0, 0) => {
                // REP: repeat the previous character (approximation: the cell left of the cursor).
                if self.cursor.x > 0 {
                    let c = self.grid.rows[self.cursor.y].cells[self.cursor.x - 1].ch;
                    for _ in 0..n.min(self.cols * self.rows) {
                        self.put_char(c);
                    }
                }
            }
            ('c', 0, 0) => {
                // DA1: VT220 with Sixel graphics and ANSI color.
                self.responses.extend_from_slice(b"\x1b[?62;4;22c");
            }
            ('t', 0, 0) => {
                // Window manipulation: only the size reports.
                let (cw, ch) = self.cell_px;
                let reply = match args.first().copied().unwrap_or(0) {
                    14 => format!(
                        "\x1b[4;{};{}t",
                        self.rows as u32 * ch,
                        self.cols as u32 * cw
                    ),
                    16 => format!("\x1b[6;{ch};{cw}t"),
                    18 => format!("\x1b[8;{};{}t", self.rows, self.cols),
                    _ => return,
                };
                self.responses.extend_from_slice(reply.as_bytes());
                return;
            }
            ('S', b'?', 0) => {
                // XTSMGRAPHICS: Sixel color registers and geometry.
                let (cw, ch) = self.cell_px;
                let reply = match (args.first().copied(), args.get(1).copied()) {
                    (Some(1), Some(1 | 4)) => "\x1b[?1;0;256S".to_owned(),
                    (Some(2), Some(1 | 4)) => format!(
                        "\x1b[?2;0;{};{}S",
                        self.cols as u32 * cw,
                        self.rows as u32 * ch
                    ),
                    (Some(item), _) => format!("\x1b[?{item};1;0S"),
                    _ => return,
                };
                self.responses.extend_from_slice(reply.as_bytes());
                return;
            }
            ('c', b'>', 0) => {
                // DA2: "VT220", firmware version, no ROM cartridge.
                self.responses.extend_from_slice(b"\x1b[>1;10;0c");
            }
            ('q', b'>', 0) => {
                // XTVERSION
                let reply = format!("\x1bP>|odango {}\x1b\\", env!("CARGO_PKG_VERSION"));
                self.responses.extend_from_slice(reply.as_bytes());
            }
            ('q', 0, b' ') => {
                // DECSCUSR
                let style = args.first().copied().unwrap_or(0);
                self.modes.cursor_shape = match style {
                    0 => CursorShape::Default,
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                // 0 is the user's default, blink included (`cursor_blink`).
                self.modes.cursor_blink = matches!(style, 1 | 3 | 5);
            }
            ('d', 0, 0) => {
                let x = self.cursor.x;
                self.goto_origin(x, n - 1);
            }
            ('g', 0, 0) => match args.first().copied().unwrap_or(0) {
                0 => self.tabs[self.cursor.x] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            ('h', 0, 0) => args.iter().for_each(|&m| self.set_mode(m, true)),
            ('l', 0, 0) => args.iter().for_each(|&m| self.set_mode(m, false)),
            ('h', b'?', 0) => args.iter().for_each(|&m| self.set_private_mode(m, true)),
            ('l', b'?', 0) => args.iter().for_each(|&m| self.set_private_mode(m, false)),
            ('m', 0, 0) => self.sgr(params),
            ('n', 0, 0) => match args.first() {
                Some(5) => self.responses.extend_from_slice(b"\x1b[0n"),
                Some(6) => {
                    let top = self.addressable().0;
                    let reply = format!(
                        "\x1b[{};{}R",
                        self.cursor.y - top.min(self.cursor.y) + 1,
                        self.cursor.x + 1
                    );
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                _ => {}
            },
            // Light or dark (contour's color scheme report).
            ('n', b'?', 0) if args.first() == Some(&996) => self.report_color_scheme(),
            ('p', b'?', b'$') => {
                // DECRQM (private modes)
                let mode = args.first().copied().unwrap_or(0);
                let reply = format!("\x1b[?{mode};{}$y", self.private_mode_state(mode));
                self.responses.extend_from_slice(reply.as_bytes());
            }
            ('p', 0, b'$') => {
                let mode = args.first().copied().unwrap_or(0);
                let state = match mode {
                    4 => 2 - self.modes.insert as u8,
                    _ => 0,
                };
                let reply = format!("\x1b[{mode};{state}$y");
                self.responses.extend_from_slice(reply.as_bytes());
            }
            ('p', 0, b'!') => self.soft_reset(),
            ('r', 0, 0) => {
                let top = arg(args, 0, 1) as usize - 1;
                let bottom = (arg(args, 1, self.rows as u16) as usize).min(self.rows) - 1;
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.goto_origin(0, 0);
                }
            }
            ('s', 0, 0) => self.saved_cursor = Some(self.cursor),
            ('u', 0, 0) => {
                if let Some(c) = self.saved_cursor {
                    self.cursor = c;
                }
            }
            ('u', b'?' | b'>' | b'<' | b'=', 0) => self.kitty_keyboard(marker, args),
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
            ([], b'=') => self.modes.app_keypad = true,
            ([], b'>') => self.modes.app_keypad = false,
            ([g @ (b'(' | b')')], set) => {
                self.cursor.charsets[(*g == b')') as usize] = set == b'0';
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
                self.kitty_stacks = [Vec::new(), Vec::new()];
                *self.color_overrides = [None; COLOR_COUNT];
                self.selection = None;
                self.graphics = Default::default();
                self.upload = None;
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn string_dispatch(&mut self, kind: u8, data: &[u8]) {
        match (kind, data.first()) {
            (b'_', Some(b'G')) => self.kitty_graphics(&data[1..]),
            (b'P', _) => self.dcs(data),
            (b']', _) => self.iterm2(data),
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let terminator = if bell_terminated { "\x07" } else { "\x1b\\" };
        match params {
            [b"0" | b"2", title @ ..] => {
                let title = title.join(&b';');
                self.title = Some(String::from_utf8_lossy(&title).into_owned());
                self.title_changed = true;
            }
            [b"4", pairs @ ..] => {
                for pair in pairs.chunks_exact(2) {
                    let Some(index) = std::str::from_utf8(pair[0])
                        .ok()
                        .and_then(|s| s.parse::<u8>().ok())
                    else {
                        continue;
                    };
                    let prefix = format!("4;{index}");
                    self.osc_color(index as usize, pair[1], &prefix, terminator);
                }
            }
            [code @ (b"10" | b"11" | b"12"), specs @ ..] => {
                // Each further spec addresses the next dynamic color.
                let first = (code[1] - b'0') as usize;
                for (i, spec) in specs.iter().enumerate().take(3 - first) {
                    let index = COLOR_FG + first + i;
                    let prefix = (10 + first + i).to_string();
                    self.osc_color(index, spec, &prefix, terminator);
                }
            }
            [b"104"] => {
                self.color_overrides[..256].fill(None);
                self.dirty = true;
            }
            [b"104", indices @ ..] => {
                for i in indices {
                    if let Some(i) = std::str::from_utf8(i)
                        .ok()
                        .and_then(|s| s.parse::<u8>().ok())
                    {
                        self.color_overrides[i as usize] = None;
                    }
                }
                self.dirty = true;
            }
            [code @ (b"110" | b"111" | b"112"), ..] => {
                self.color_overrides[COLOR_FG + (code[2] - b'0') as usize] = None;
                self.dirty = true;
            }
            [b"52", targets, data] => self.osc_clipboard(targets, data),
            [b"22", shape @ ..] => self.osc_pointer(&shape.join(&b';'), terminator),
            [b"7", url @ ..] => {
                let url = url.join(&b';');
                self.cwd = Some(String::from_utf8_lossy(&url).into_owned());
            }
            [b"8", params, uri @ ..] => self.osc_hyperlink(params, &uri.join(&b';')),
            [b"133", kind, args @ ..] => self.osc_133(kind, args),
            // ConEmu's `9;<n>;…` (progress and friends) are not notifications.
            [b"9", n, ..] if !n.is_empty() && n.iter().all(u8::is_ascii_digit) => {}
            [b"9", body @ ..] => self.notify(String::new(), &body.join(&b';')),
            [b"777", b"notify", title, body @ ..] => {
                let title = String::from_utf8_lossy(title).into_owned();
                self.notify(title, &body.join(&b';'));
            }
            _ => {}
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
    fn row_versions_change_with_the_rows() {
        let mut t = Term::new(20, 4);
        t.advance(b"one\r\ntwo\r\n");
        let v = |t: &Term| {
            (0..4)
                .map(|y| t.visible_row(y).version())
                .collect::<Vec<_>>()
        };
        let before = v(&t);
        // Writing on row 2 changes only row 2.
        t.advance(b"three");
        let after = v(&t);
        assert_eq!(before[..2], after[..2]);
        assert_ne!(before[2], after[2]);
        assert_eq!(before[3], after[3]);
        // Erasing and attribute changes count too.
        t.advance(b"\x1b[1;1H\x1b[K");
        assert_ne!(v(&t)[0], after[0]);
        // Scrolling: every screen position shows a row of another version.
        let before = v(&t);
        t.advance(b"\x1b[4;1H\r\n");
        let after = v(&t);
        for y in 0..4 {
            assert_ne!(before[y], after[y], "row {y}");
        }
        // Equal versions never hide different contents: a version seen
        // before is not reused for other cells.
        let all: std::collections::HashSet<_> = before.iter().chain(&after).collect();
        assert!(all.len() >= 5);
    }

    #[test]
    fn simple_width_matches_its_definition() {
        for c in (0..=char::MAX as u32).filter_map(char::from_u32) {
            let plain =
                !(c == PLACEHOLDER_CHAR || is_emoji_modifier(c) || is_regional_indicator(c));
            let want = c.width().filter(|w| plain && (1..=2).contains(w));
            assert_eq!(simple_width(c), want, "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn char_width_matches_unicode_width() {
        for c in (0..=char::MAX as u32).filter_map(char::from_u32) {
            assert_eq!(char_width(c), c.width(), "U+{:04X}", c as u32);
        }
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

    #[test]
    fn combining_marks_join_the_previous_cell() {
        let mut t = Term::new(10, 1);
        t.advance("e\u{301}x".as_bytes());
        let row = t.visible_row(0);
        assert!(row.cells[0].flags.contains(Flags::CLUSTER));
        assert_eq!(t.cluster(&row.cells[0]), Some("e\u{301}"));
        assert_eq!(row.cells[1].ch, 'x');
        // The same cluster is interned once.
        t.advance("\r\x1b[Ke\u{301}".as_bytes());
        assert_eq!(t.state.clusters.len(), 1);
    }

    #[test]
    fn mode_reports_and_mouse_modes() {
        let mut t = Term::new(10, 2);
        t.advance(b"\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?2026h");
        let m = t.modes();
        assert_eq!(m.mouse, MouseMode::Drag);
        assert_eq!(m.mouse_encoding, MouseEncoding::Sgr);
        assert!(m.focus_events && m.synchronized);
        t.advance(b"\x1b[?2026$p\x1b[?2026l\x1b[?2026$p\x1b[?9999$p");
        assert_eq!(
            t.take_responses(),
            b"\x1b[?2026;1$y\x1b[?2026;2$y\x1b[?9999;0$y"
        );
        t.advance(b"\x1b[?1002l");
        assert_eq!(t.modes().mouse, MouseMode::Off);
    }

    #[test]
    fn kitty_keyboard_stack() {
        let mut t = Term::new(10, 2);
        t.advance(b"\x1b[>1u\x1b[>11u\x1b[?u");
        assert_eq!(t.take_responses(), b"\x1b[?11u");
        // The alternate screen has its own stack.
        t.advance(b"\x1b[?1049h");
        assert_eq!(t.modes().kitty_keyboard, 0);
        t.advance(b"\x1b[?1049l\x1b[<u");
        assert_eq!(t.modes().kitty_keyboard, 1);
        t.advance(b"\x1b[=2;2u");
        assert_eq!(t.modes().kitty_keyboard, 3);
        t.advance(b"\x1b[<5u");
        assert_eq!(t.modes().kitty_keyboard, 0);
    }

    #[test]
    fn dynamic_colors() {
        let mut t = Term::new(10, 2);
        let mut defaults = [[0u8; 3]; COLOR_COUNT];
        defaults[COLOR_BG] = [0x1d, 0x1a, 0x21];
        t.set_default_colors(defaults);
        t.advance(b"\x1b]11;?\x07");
        assert_eq!(t.take_responses(), b"\x1b]11;rgb:1d1d/1a1a/2121\x07");
        t.advance(b"\x1b]4;1;#ff0000\x1b\\\x1b]4;1;?\x1b\\");
        assert_eq!(t.color_override(1), Some([255, 0, 0]));
        assert_eq!(t.take_responses(), b"\x1b]4;1;rgb:ffff/0000/0000\x1b\\");
        t.advance(b"\x1b]104\x07");
        assert_eq!(t.color_override(1), None);
    }

    #[test]
    fn color_scheme_reports() {
        let mut t = Term::new(10, 2);
        let mut colors = xterm_colors();
        colors[COLOR_BG] = [20, 20, 30];
        t.set_default_colors(colors);
        t.advance(b"\x1b[?996n");
        assert_eq!(t.take_responses(), b"\x1b[?997;1n");
        // Off: switching says nothing.
        colors[COLOR_BG] = [250, 250, 240];
        t.set_default_colors(colors);
        assert!(t.take_responses().is_empty());
        t.advance(b"\x1b[?2031h\x1b[?2031$p");
        assert_eq!(t.take_responses(), b"\x1b[?2031;1$y");
        colors[COLOR_BG] = [10, 10, 10];
        t.set_default_colors(colors);
        assert_eq!(t.take_responses(), b"\x1b[?997;1n");
        // Same darkness: no report.
        colors[COLOR_BG] = [30, 0, 0];
        t.set_default_colors(colors);
        assert!(t.take_responses().is_empty());
        colors[COLOR_BG] = [255, 255, 255];
        t.set_default_colors(colors);
        assert_eq!(t.take_responses(), b"\x1b[?997;2n");
    }

    #[test]
    fn sgr_pixel_mouse_mode() {
        let mut t = Term::new(10, 2);
        t.advance(b"\x1b[?1016h");
        assert_eq!(t.modes().mouse_encoding, MouseEncoding::SgrPixels);
        t.advance(b"\x1b[?1016$p");
        assert_eq!(t.take_responses(), b"\x1b[?1016;1$y");
        t.advance(b"\x1b[?1016l");
        assert_eq!(t.modes().mouse_encoding, MouseEncoding::X10);
    }

    #[test]
    fn osc22_pointer_shapes() {
        let mut t = Term::new(10, 2);
        assert_eq!(t.pointer_shape(), None);
        t.advance(b"\x1b]22;pointer\x07");
        assert_eq!(t.pointer_shape(), Some("pointer"));
        t.advance(b"\x1b]22;>wait\x1b\\");
        assert_eq!(t.pointer_shape(), Some("wait"));
        t.advance(b"\x1b]22;<\x1b\\");
        assert_eq!(t.pointer_shape(), Some("pointer"));
        t.advance(b"\x1b]22;?pointer,bogus,__current__\x1b\\");
        assert_eq!(t.take_responses(), b"\x1b]22;1,0,pointer\x1b\\");
        t.advance(b"\x1b]22;bogus\x07");
        assert_eq!(t.pointer_shape(), None);
        t.advance(b"\x1b]22;text\x07\x1b]22;\x07");
        assert_eq!(t.pointer_shape(), None);
    }

    #[test]
    fn osc52_sets_clipboard_but_never_reads_it() {
        let mut t = Term::new(10, 2);
        t.advance(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;p;d29ybGQ=\x07\x1b]52;c;?\x07");
        let reqs = t.take_clipboard_requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!((reqs[0].primary, reqs[0].text.as_str()), (false, "hello"));
        assert_eq!((reqs[1].primary, reqs[1].text.as_str()), (true, "world"));
        assert!(t.take_responses().is_empty());
    }

    #[test]
    fn dec_line_drawing_and_insert_mode() {
        let mut t = Term::new(10, 2);
        t.advance(b"\x1b(0lqk\x1b(Bx");
        assert_eq!(text(&t, 0), "┌─┐x");
        t.advance(b"\r\n abc\r\x1b[4hX\x1b[4l");
        assert_eq!(text(&t, 1), "X abc");
    }

    #[test]
    fn origin_mode_addresses_the_scroll_region() {
        let mut t = Term::new(10, 6);
        t.advance(b"\x1b[3;5r\x1b[?6h\x1b[1;1HA\x1b[9;1HB\x1b[6n");
        assert_eq!(text(&t, 2), "A");
        assert_eq!(text(&t, 4), "B");
        assert_eq!(t.take_responses(), b"\x1b[3;2R");
    }

    #[test]
    fn private_sgr_like_sequences_are_not_sgr() {
        let mut t = Term::new(10, 1);
        t.advance(b"\x1b[>4;1mA");
        assert_eq!(t.visible_row(0).cells[0].flags, Flags::empty());
        assert_eq!(t.visible_row(0).cells[0].fg, Color::Default);
    }

    #[test]
    fn cursor_shape() {
        let mut t = Term::new(10, 1);
        t.advance(b"\x1b[6 q");
        assert_eq!(t.modes().cursor_shape, CursorShape::Bar);
        assert!(!t.modes().cursor_blink);
        t.advance(b"\x1b[3 q");
        assert_eq!(t.modes().cursor_shape, CursorShape::Underline);
        assert!(t.modes().cursor_blink);
        // 0: back to the user's shape and blink setting.
        t.advance(b"\x1b[0 q");
        assert_eq!(t.modes().cursor_shape, CursorShape::Default);
        assert!(!t.modes().cursor_blink);
    }

    #[test]
    fn selection_simple_word_line() {
        use crate::{Point, SelectionKind};
        let mut t = Term::new(10, 4);
        t.advance(b"foo bar.baz\r\nqux  \r\nend");
        // "foo bar.ba" + wrapped "z", then "qux", "end".
        let p = |line, col| Point { line, col };
        t.start_selection(SelectionKind::Simple, p(0, 4));
        t.update_selection(p(3, 1));
        assert_eq!(t.selection_text().as_deref(), Some("bar.baz\nqux\nen"));
        t.start_selection(SelectionKind::Word, p(0, 5));
        assert_eq!(t.selection_text().as_deref(), Some("bar.baz"));
        t.start_selection(SelectionKind::Line, p(1, 0));
        assert_eq!(t.selection_text().as_deref(), Some("foo bar.baz"));
        t.start_selection(SelectionKind::Block, p(0, 0));
        t.update_selection(p(3, 1));
        assert_eq!(t.selection_text().as_deref(), Some("fo\nz\nqu\nen"));
    }

    #[test]
    fn selection_follows_scrolling_output() {
        use crate::{Point, SelectionKind};
        let mut t = Term::new(10, 2);
        t.advance(b"one\r\ntwo");
        t.start_selection(SelectionKind::Word, Point { line: 1, col: 0 });
        t.advance(b"\r\nthree");
        assert_eq!(t.selection_text().as_deref(), Some("two"));
        let spans = t.selection_spans();
        assert_eq!(spans.row(0), Some(0..3));
        assert_eq!(spans.row(1), None);
    }

    #[test]
    fn shrinking_keeps_text_above_the_cursor() {
        let mut t = Term::new(10, 10);
        t.advance(b"one\r\ntwo\r\n");
        t.resize(10, 4);
        assert_eq!(t.visible_row(0).cells[0].ch, 'o');
        assert_eq!(t.cursor().y, 2);
        // Once the cursor is near the bottom, the top goes to scrollback.
        t.advance(b"a\r\nb\r\nc");
        t.resize(10, 2);
        assert_eq!(t.visible_row(1).cells[0].ch, 'c');
        assert_eq!(t.cursor().y, 1);
    }

    fn uri_at(t: &Term, x: usize, y: usize) -> Option<String> {
        t.hyperlink(&t.visible_row(y).cells[x])
            .map(|l| l.uri.clone())
    }

    #[test]
    fn hyperlinks() {
        let mut t = Term::new(20, 2);
        t.advance(b"a\x1b]8;;https://a.example/x;y\x1b\\bc\x1b[0;31md\x1b]8;;\x07e");
        assert_eq!(uri_at(&t, 0, 0), None);
        assert_eq!(uri_at(&t, 1, 0).as_deref(), Some("https://a.example/x;y"));
        // SGR 0 does not end the link.
        assert_eq!(uri_at(&t, 3, 0).as_deref(), Some("https://a.example/x;y"));
        assert_eq!(t.visible_row(0).cells[3].fg, Color::Indexed(1));
        assert_eq!(uri_at(&t, 4, 0), None);
        let row = t.visible_row(0);
        assert_eq!(t.link_id(&row.cells[1]), t.link_id(&row.cells[3]));

        // A link keeps its underline color and the other way round.
        t.advance(b"\r\n\x1b[58:2::1:2:3m\x1b]8;id=k;file:///tmp\x1b\\f\x1b[59mg\x1b]8;;\x1b\\h");
        let row = t.visible_row(1);
        assert_eq!(t.underline_color(&row.cells[0]), Some(Color::Rgb(1, 2, 3)));
        assert_eq!(uri_at(&t, 0, 1).as_deref(), Some("file:///tmp"));
        assert_eq!(t.hyperlink(&row.cells[0]).unwrap().id.as_deref(), Some("k"));
        assert_eq!(t.underline_color(&row.cells[1]), None);
        assert_eq!(uri_at(&t, 1, 1).as_deref(), Some("file:///tmp"));
        assert_eq!(t.underline_color(&row.cells[2]), None);
        assert_eq!(uri_at(&t, 2, 1), None);
    }

    #[test]
    fn hyperlink_table_is_compacted() {
        let mut t = Term::new(10, 3);
        t.state.decos = Decos::with_limits(8, 8);
        t.advance(b"\x1b]8;;keep\x07\x1b[58;5;3mk\x1b[58:2::9:9:9mK\x1b]8;;\x07\x1b[59m");
        // Many links, each overwritten right away (in the same cells).
        for i in 0..50 {
            t.advance(format!("\x1b[3;1H\x1b]8;;u{i}\x07x\x1b]8;;\x07").as_bytes());
        }
        for i in 0..50 {
            t.advance(format!("\x1b[2;1H\x1b]8;;v{i}\x07z").as_bytes());
        }
        assert_eq!(uri_at(&t, 0, 1).as_deref(), Some("v49"));
        assert_eq!(uri_at(&t, 0, 2).as_deref(), Some("u49"));
        let row = t.visible_row(0);
        assert_eq!(t.hyperlink(&row.cells[0]).unwrap().uri, "keep");
        assert_eq!(t.hyperlink(&row.cells[1]).unwrap().uri, "keep");
        assert_eq!(t.underline_color(&row.cells[0]), Some(Color::Indexed(3)));
        assert_eq!(t.underline_color(&row.cells[1]), Some(Color::Rgb(9, 9, 9)));
        // The pen's open link survived compaction too.
        t.advance(b"y");
        assert_eq!(uri_at(&t, 1, 1).as_deref(), Some("v49"));
    }

    #[test]
    fn notifications() {
        let mut t = Term::new(10, 1);
        t.advance(b"\x1b]9;done; ok\x07\x1b]9;4;1;50\x07\x1b]777;notify;Build;finished\x1b\\");
        assert_eq!(
            t.take_notifications(),
            vec![
                Notification {
                    title: String::new(),
                    body: "done; ok".into()
                },
                Notification {
                    title: "Build".into(),
                    body: "finished".into()
                },
            ]
        );
        assert!(t.take_notifications().is_empty());
    }

    #[test]
    fn grapheme_cluster_mode() {
        let flag = "\u{1F1EF}\u{1F1F5}"; // 🇯🇵
        let heart = "\u{2764}\u{FE0F}"; // ❤️
        let mut t = Term::new(10, 2);
        // Without 2027: code point widths.
        t.advance(format!("{heart}x\r\n").as_bytes());
        assert_eq!(t.visible_row(0).cells[1].ch, 'x');
        t.advance(b"\x1b[?2027$p");
        assert_eq!(t.take_responses(), b"\x1b[?2027;2$y");
        t.advance(format!("\x1b[?2027h{heart}x{flag}y").as_bytes());
        let row = t.visible_row(1);
        assert!(row.cells[0].flags.contains(Flags::WIDE));
        assert_eq!(t.cluster(&row.cells[0]), Some(heart));
        assert_eq!(row.cells[2].ch, 'x');
        assert!(row.cells[3].flags.contains(Flags::WIDE));
        assert_eq!(t.cluster(&row.cells[3]), Some(flag));
        assert_eq!(row.cells[5].ch, 'y');
        assert_eq!(t.cursor().x, 6);
        t.advance(b"\x1b[?2027$p");
        assert_eq!(t.take_responses(), b"\x1b[?2027;1$y");
    }

    #[test]
    fn underline_styles_and_colors() {
        let mut t = Term::new(10, 1);
        t.advance(b"\x1b[4:3;58:2::1:2:3mA\x1b[21;58;5;9mB\x1b[4:0mC\x1b[4;59mD\x1b[0mE");
        let row = t.visible_row(0).clone();
        let style = |x: usize| row.cells[x].flags.underline_style();
        assert_eq!(style(0), UnderlineStyle::Curly);
        assert_eq!(t.underline_color(&row.cells[0]), Some(Color::Rgb(1, 2, 3)));
        assert_eq!(style(1), UnderlineStyle::Double);
        assert_eq!(t.underline_color(&row.cells[1]), Some(Color::Indexed(9)));
        assert_eq!(style(2), UnderlineStyle::None);
        assert!(!row.cells[2].flags.contains(Flags::UNDERLINE));
        assert_eq!(style(3), UnderlineStyle::Single);
        assert_eq!(t.underline_color(&row.cells[3]), None);
        assert_eq!(style(4), UnderlineStyle::None);
    }

    #[test]
    fn emoji_modifiers_and_zwj_sequences_stay_in_one_cell() {
        let mut term = Term::new(10, 2);
        term.advance("👍🏽👩\u{200D}💻x".as_bytes());
        let row = term.visible_row(0);
        assert_eq!(term.cluster(&row.cells[0]), Some("👍🏽"));
        assert_eq!(term.cluster(&row.cells[2]), Some("👩\u{200D}💻"));
        assert_eq!(row.cells[4].ch, 'x');
        assert_eq!(term.cursor().x, 5);
    }

    #[test]
    fn wide_and_combined_text_round_trips_through_selection() {
        use crate::{Point, SelectionKind};
        let mut t = Term::new(10, 1);
        t.advance("あe\u{301}".as_bytes());
        t.start_selection(SelectionKind::Simple, Point { line: 0, col: 1 });
        t.update_selection(Point { line: 0, col: 2 });
        assert_eq!(t.selection_text().as_deref(), Some("あe\u{301}"));
    }
}
