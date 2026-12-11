//! The whole terminal as bytes: [`Term::snapshot`] and [`Term::restore`].
//!
//! A session server (`odango-mux::session`) sends a snapshot when a client
//! attaches, then the same PTY output it feeds its own terminal: the
//! client's copy stays identical, scrollback included, so search, selection
//! and copy mode work locally. The parser's state is included, so a
//! snapshot can be taken in the middle of an escape sequence.
//!
//! The format is private to one odango version (the session protocol checks
//! the version before anything else).

use std::collections::VecDeque;

use crate::cell::{Cell, Color, Flags};
use crate::grid::{Grid, Row};
use crate::term::Term;

/// Bumped whenever the encoding changes.
const MAGIC: &[u8; 8] = b"odango\x02\x00";

#[derive(Default)]
pub(crate) struct W(pub Vec<u8>);

impl W {
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.usize(v.len());
        self.0.extend_from_slice(v);
    }
    pub fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }
    pub fn opt_str(&mut self, v: Option<&str>) {
        self.bool(v.is_some());
        if let Some(s) = v {
            self.str(s);
        }
    }
    pub fn color(&mut self, c: Color) {
        match c {
            Color::Default => self.u8(0),
            Color::Indexed(i) => {
                self.u8(1);
                self.u8(i);
            }
            Color::Rgb(r, g, b) => {
                self.u8(2);
                self.0.extend_from_slice(&[r, g, b]);
            }
        }
    }
    pub fn cell(&mut self, c: &Cell) {
        self.u32(c.ch as u32);
        self.color(c.fg);
        self.color(c.bg);
        self.u16(c.flags.0);
        self.u16(c.ul);
    }
    pub fn row(&mut self, r: &Row) {
        self.usize(r.cells.len());
        self.usize(r.occ);
        // Cells past `occ` are blank by definition.
        for c in &r.cells[..r.occ.min(r.cells.len())] {
            self.cell(c);
        }
        self.bool(r.wrapped);
        self.u8(r.marks);
        self.u8(r.status);
    }
    pub fn rows(&mut self, rows: &VecDeque<Row>) {
        self.usize(rows.len());
        for r in rows {
            self.row(r);
        }
    }
    pub fn grid(&mut self, g: &Grid) {
        self.usize(g.cols);
        self.usize(g.scrollback_limit);
        self.rows(&g.rows);
        self.rows(&g.scrollback);
    }
}

pub(crate) struct R<'a> {
    b: &'a [u8],
}

impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.b.len() < n {
            return None;
        }
        let (a, rest) = self.b.split_at(n);
        self.b = rest;
        Some(a)
    }
    pub fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub fn bool(&mut self) -> Option<bool> {
        Some(self.u8()? != 0)
    }
    pub fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }
    /// A length that must fit in what is left (guards allocations).
    pub fn len(&mut self, item_size: usize) -> Option<usize> {
        let n = self.usize()?;
        (n.checked_mul(item_size.max(1))? <= self.b.len()).then_some(n)
    }
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.len(1)?;
        self.take(n)
    }
    pub fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
    pub fn opt_string(&mut self) -> Option<Option<String>> {
        if self.bool()? {
            Some(Some(self.string()?))
        } else {
            Some(None)
        }
    }
    pub fn color(&mut self) -> Option<Color> {
        Some(match self.u8()? {
            0 => Color::Default,
            1 => Color::Indexed(self.u8()?),
            2 => {
                let c = self.take(3)?;
                Color::Rgb(c[0], c[1], c[2])
            }
            _ => return None,
        })
    }
    pub fn cell(&mut self) -> Option<Cell> {
        Some(Cell {
            ch: char::from_u32(self.u32()?)?,
            fg: self.color()?,
            bg: self.color()?,
            flags: Flags(self.u16()?),
            ul: self.u16()?,
        })
    }
    pub fn row(&mut self) -> Option<Row> {
        let len = self.usize()?;
        let occ = self.len(8)?;
        if occ > len || len > 1 << 16 {
            return None;
        }
        let mut cells = Vec::with_capacity(len);
        for _ in 0..occ {
            cells.push(self.cell()?);
        }
        cells.resize(len, Cell::default());
        Some(Row {
            cells,
            occ,
            wrapped: self.bool()?,
            marks: self.u8()?,
            status: self.u8()?,
            version: crate::grid::next_version(),
        })
    }
    pub fn rows(&mut self) -> Option<crate::grid::Rows> {
        let n = self.len(19)?;
        (0..n).map(|_| self.row()).collect()
    }
    pub fn grid(&mut self) -> Option<Grid> {
        Some(Grid {
            cols: self.usize()?,
            scrollback_limit: self.usize()?,
            rows: self.rows()?,
            scrollback: self.rows()?,
        })
    }
    pub fn is_empty(&self) -> bool {
        self.b.is_empty()
    }
}

impl Term {
    /// Everything needed to continue this terminal elsewhere: screens,
    /// scrollback, cursor, modes, tables and the parser's state. Not
    /// included: the selection, the scroll position, and pending events
    /// (responses, title / bell / clipboard / notification events).
    pub fn snapshot(&self) -> Vec<u8> {
        let mut w = W::default();
        w.0.extend_from_slice(MAGIC);
        self.parser_ref().save(&mut w);
        self.state.save(&mut w);
        w.0
    }

    /// A terminal from [`Term::snapshot`]; `None` if the bytes are not one
    /// (or come from another version).
    pub fn restore(bytes: &[u8]) -> Option<Term> {
        let mut r = R::new(bytes.strip_prefix(MAGIC)?);
        let parser = crate::parser::Parser::load(&mut r)?;
        let state = crate::term::State::load(&mut r)?;
        r.is_empty().then(|| Term::from_parts(parser, state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything visible through the public API, for comparisons.
    fn fingerprint(t: &Term) -> String {
        let mut s = format!(
            "{}x{} cursor {:?} modes {:?} title {:?} cwd {:?} base {}\n",
            t.cols(),
            t.rows(),
            (
                t.cursor().x,
                t.cursor().y,
                t.cursor().pen,
                t.cursor().wrap_pending
            ),
            t.modes(),
            t.title(),
            t.cwd(),
            t.history_base(),
        );
        for line in t.first_line()..t.rows() as isize {
            let row = t.line_row(line).unwrap();
            s.push_str(&format!(
                "{line} {} {} {:?} |",
                row.wrapped,
                row.is_prompt(),
                row.exit_status()
            ));
            for c in &row.cells {
                let text = t.cluster(c).map(str::to_owned).unwrap_or(c.ch.to_string());
                s.push_str(&format!(
                    "{text}{:?}{:?}{:?}{:?}{:?}",
                    c.fg,
                    c.bg,
                    c.flags,
                    t.underline_color(c),
                    t.hyperlink(c)
                ));
            }
            s.push('\n');
        }
        s
    }

    const SAMPLE: &str = concat!(
        "\x1b]0;title\x07\x1b]7;file://host/tmp\x07",
        "\x1b]133;A\x07$ ls\r\n\x1b]133;C\x07",
        "plain \x1b[1;31mbold red\x1b[0m \x1b[4:3m\x1b[58:2::1:2:3mcurly\x1b[0m\r\n",
        "\x1b]8;id=x;https://example.com\x1b\\link\x1b]8;;\x1b\\ 日本語 e\u{301} 👩\u{200D}💻\r\n",
        "\x1b]133;D;1\x07",
        "a long line that wraps around the edge of the screen for sure\r\n",
        "\x1b[?1h\x1b[?2004h\x1b[?1006h\x1b[?1002h\x1b[5 q\x1b[>1u\x1b[2;5r\x1b[3;4H\x1b[38;5;200m",
    );

    fn sample() -> Term {
        let mut t = Term::new(20, 6);
        for i in 0..30 {
            t.advance(format!("line {i}\r\n").as_bytes());
        }
        t.advance(SAMPLE.as_bytes());
        t
    }

    #[test]
    fn round_trip() {
        let t = sample();
        let restored = Term::restore(&t.snapshot()).expect("restores");
        assert_eq!(fingerprint(&t), fingerprint(&restored));
        assert_eq!(t.snapshot(), restored.snapshot());
    }

    #[test]
    fn copies_stay_identical_under_more_output() {
        // Snapshot in the middle of an escape sequence and of a UTF-8
        // character, then feed both the same bytes.
        let mut t = sample();
        t.advance(b"\x1b[38;2;10");
        t.advance(&"日".as_bytes()[..1]);
        let mut copy = Term::restore(&t.snapshot()).unwrap();
        let rest: Vec<u8> = [&"日".as_bytes()[1..], b";20;30mcolored\r\n"].concat();
        for term in [&mut t, &mut copy] {
            term.advance(&rest);
            term.advance(b"\x1b[?1049hon the alternate screen\x1b[?1049l");
            term.resize(13, 9);
            term.advance(b"after resize\r\n");
        }
        assert_eq!(fingerprint(&t), fingerprint(&copy));
        assert_eq!(t.snapshot(), copy.snapshot());
    }

    #[test]
    fn alternate_screen_and_saved_cursor() {
        let mut t = sample();
        t.advance(b"\x1b7\x1b[?1049h\x1b[2Jfull screen app\x1b[5;5H");
        let copy = Term::restore(&t.snapshot()).unwrap();
        assert_eq!(fingerprint(&t), fingerprint(&copy));
        let mut a = t;
        let mut b = copy;
        a.advance(b"\x1b[?1049l\x1b8x");
        b.advance(b"\x1b[?1049l\x1b8x");
        assert_eq!(fingerprint(&a), fingerprint(&b));
    }

    /// Shell prompts: an OSC with many parameters, then a shorter one (the
    /// parser keeps the first one's boundaries around).
    #[test]
    fn after_osc_sequences() {
        let mut t = sample();
        t.advance(b"\x1b]133;A;cl=m;aid=12345\x07$ \x1b]2;x\x07\x1b]7;file://h/tmp\x1b\\");
        let copy = Term::restore(&t.snapshot()).expect("restores");
        assert_eq!(fingerprint(&t), fingerprint(&copy));
        // ... and in the middle of one.
        t.advance(b"\x1b]133;D;0");
        let mut copy = Term::restore(&t.snapshot()).expect("restores");
        for term in [&mut t, &mut copy] {
            term.advance(b";1\x07done");
        }
        assert_eq!(fingerprint(&t), fingerprint(&copy));
    }

    #[test]
    fn garbage_is_rejected() {
        let snap = sample().snapshot();
        assert!(Term::restore(&snap[..snap.len() - 1]).is_none());
        assert!(Term::restore(b"not a snapshot").is_none());
        let mut bad = snap.clone();
        bad.push(0);
        assert!(Term::restore(&bad).is_none());
    }
}
