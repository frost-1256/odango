//! Copy mode: move a cursor over the screen and scrollback with vi keys,
//! select (`v` / `V` / `Ctrl+V`) and copy (`y`), without the mouse.

use odango_mux::PaneId;
use odango_term::{Flags, Point, SelectionKind, Term};

/// A key, as copy mode sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum In {
    Char(char),
    Ctrl(char),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Escape,
    Enter,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Exit,
    /// Copy this text and leave copy mode.
    Copy(String),
}

pub struct CopyMode {
    pub pane: PaneId,
    /// In content coordinates (0 = top of the screen, negative = scrollback).
    pub cursor: Point,
    /// Selection in progress: its kind (the anchor lives in the terminal).
    visual: Option<SelectionKind>,
    anchor: Point,
    /// `g` was typed (waiting for the second `g`).
    pending_g: bool,
}

/// Character classes for word motions: blank, word, punctuation.
fn class(c: char) -> u8 {
    if c == ' ' || c == '\0' || c == '\t' {
        0
    } else if c.is_alphanumeric() || c == '_' || !c.is_ascii() {
        1
    } else {
        2
    }
}

impl CopyMode {
    /// Start at the terminal cursor when it is in view, else at the bottom
    /// left of the view.
    pub fn new(pane: PaneId, term: &Term) -> Self {
        let offset = term.display_offset() as isize;
        let cursor = if offset == 0 {
            Point {
                line: term.cursor().y as isize,
                col: term.cursor().x.min(term.cols() - 1),
            }
        } else {
            Point {
                line: term.rows() as isize - 1 - offset,
                col: 0,
            }
        };
        Self {
            pane,
            cursor,
            visual: None,
            anchor: cursor,
            pending_g: false,
        }
    }

    pub fn visual(&self) -> Option<SelectionKind> {
        self.visual
    }

    /// The cell's character (spacers of wide characters count as blank).
    fn ch(term: &Term, p: Point) -> char {
        term.line_row(p.line)
            .and_then(|r| r.cells.get(p.col))
            .map_or(' ', |c| {
                if c.flags.contains(Flags::WIDE_SPACER) {
                    ' '
                } else {
                    c.ch
                }
            })
    }

    fn is_spacer(term: &Term, p: Point) -> bool {
        term.line_row(p.line)
            .and_then(|r| r.cells.get(p.col))
            .is_some_and(|c| c.flags.contains(Flags::WIDE_SPACER))
    }

    fn last_line(term: &Term) -> isize {
        term.rows() as isize - 1
    }

    /// The next cell in reading order (`None` at the very end).
    fn next(term: &Term, p: Point) -> Option<Point> {
        if p.col + 1 < term.cols() {
            Some(Point {
                col: p.col + 1,
                ..p
            })
        } else if p.line < Self::last_line(term) {
            Some(Point {
                line: p.line + 1,
                col: 0,
            })
        } else {
            None
        }
    }

    fn prev(term: &Term, p: Point) -> Option<Point> {
        if p.col > 0 {
            Some(Point {
                col: p.col - 1,
                ..p
            })
        } else if p.line > term.first_line() {
            Some(Point {
                line: p.line - 1,
                col: term.cols() - 1,
            })
        } else {
            None
        }
    }

    /// Start of the next word (`w`).
    fn word_forward(term: &Term, mut p: Point) -> Point {
        let start = class(Self::ch(term, p));
        let line = p.line;
        // Leave the current word.
        if start != 0 {
            while let Some(n) = Self::next(term, p) {
                p = n;
                if p.line != line || class(Self::ch(term, p)) != start {
                    break;
                }
            }
        }
        // Skip blanks.
        while class(Self::ch(term, p)) == 0 {
            match Self::next(term, p) {
                Some(n) => p = n,
                None => break,
            }
        }
        p
    }

    /// Start of the current or previous word (`b`).
    fn word_backward(term: &Term, mut p: Point) -> Point {
        // Step back once, then over blanks.
        if let Some(n) = Self::prev(term, p) {
            p = n;
        }
        while class(Self::ch(term, p)) == 0 {
            match Self::prev(term, p) {
                Some(n) => p = n,
                None => return p,
            }
        }
        let c = class(Self::ch(term, p));
        while let Some(n) = Self::prev(term, p) {
            if n.line != p.line || class(Self::ch(term, n)) != c {
                break;
            }
            p = n;
        }
        p
    }

    /// End of the current or next word (`e`).
    fn word_end(term: &Term, mut p: Point) -> Point {
        if let Some(n) = Self::next(term, p) {
            p = n;
        }
        while class(Self::ch(term, p)) == 0 {
            match Self::next(term, p) {
                Some(n) => p = n,
                None => return p,
            }
        }
        let c = class(Self::ch(term, p));
        while let Some(n) = Self::next(term, p) {
            if n.line != p.line || class(Self::ch(term, n)) != c {
                break;
            }
            p = n;
        }
        p
    }

    /// Last non-blank column of a line (0 when empty).
    fn line_end(term: &Term, line: isize) -> usize {
        (0..term.cols())
            .rev()
            .find(|&c| class(Self::ch(term, Point { line, col: c })) != 0)
            .unwrap_or(0)
    }

    fn first_non_blank(term: &Term, line: isize) -> usize {
        (0..term.cols())
            .find(|&c| class(Self::ch(term, Point { line, col: c })) != 0)
            .unwrap_or(0)
    }

    pub fn key(&mut self, term: &mut Term, key: In) -> Outcome {
        let rows = term.rows() as isize;
        let top = -(term.display_offset() as isize);
        let first = term.first_line();
        let last = Self::last_line(term);
        let mut p = self.cursor;
        let g = std::mem::take(&mut self.pending_g);
        let vertical = |p: Point, d: isize| Point {
            line: (p.line + d).clamp(first, last),
            ..p
        };
        match key {
            In::Char('h') | In::Left => {
                p.col = p.col.saturating_sub(1);
                if Self::is_spacer(term, p) {
                    p.col = p.col.saturating_sub(1);
                }
            }
            In::Char('l') | In::Right => {
                p.col = (p.col + 1).min(term.cols() - 1);
                if Self::is_spacer(term, p) && p.col + 1 < term.cols() {
                    p.col += 1;
                }
            }
            In::Char('k') | In::Up => p = vertical(p, -1),
            In::Char('j') | In::Down => p = vertical(p, 1),
            In::Char('0') | In::Home => p.col = 0,
            In::Char('^') => p.col = Self::first_non_blank(term, p.line),
            In::Char('$') | In::End => p.col = Self::line_end(term, p.line),
            In::Char('w') => p = Self::word_forward(term, p),
            In::Char('b') => p = Self::word_backward(term, p),
            In::Char('e') => p = Self::word_end(term, p),
            In::Char('g') if g => {
                p = Point {
                    line: first,
                    col: 0,
                }
            }
            In::Char('g') => {
                self.pending_g = true;
                return Outcome::Stay;
            }
            In::Char('G') => p = Point { line: last, col: 0 },
            In::Char('H') => p.line = top,
            In::Char('M') => p.line = top + rows / 2,
            In::Char('L') => p.line = top + rows - 1,
            In::Ctrl('u') => p = vertical(p, -(rows / 2)),
            In::Ctrl('d') => p = vertical(p, rows / 2),
            In::Ctrl('b') | In::PageUp => p = vertical(p, -rows),
            In::Ctrl('f') | In::PageDown => p = vertical(p, rows),
            In::Char('v') => self.toggle_visual(term, SelectionKind::Simple),
            In::Char('V') => self.toggle_visual(term, SelectionKind::Line),
            In::Ctrl('v') => self.toggle_visual(term, SelectionKind::Block),
            In::Char('y') | In::Enter => {
                if self.visual.is_none() {
                    // Nothing selected: the cursor's line.
                    term.select_lines(p.line, p.line);
                }
                let text = term.selection_text().unwrap_or_default();
                term.clear_selection();
                return Outcome::Copy(text);
            }
            In::Escape | In::Ctrl('c') | In::Ctrl('[') if self.visual.is_some() => {
                self.visual = None;
                term.clear_selection();
            }
            In::Escape | In::Ctrl('c') | In::Ctrl('[') | In::Char('q') => {
                term.clear_selection();
                return Outcome::Exit;
            }
            _ => {}
        }
        if Self::is_spacer(term, p) {
            p.col = p.col.saturating_sub(1);
        }
        self.cursor = p;
        if self.visual.is_some() {
            term.update_selection(p);
        }
        // Keep the cursor in view.
        if p.line < top {
            term.scroll_display(top - p.line);
        } else if p.line > top + rows - 1 {
            term.scroll_display(top + rows - 1 - p.line);
        }
        Outcome::Stay
    }

    fn toggle_visual(&mut self, term: &mut Term, kind: SelectionKind) {
        if self.visual == Some(kind) {
            self.visual = None;
            term.clear_selection();
            return;
        }
        if self.visual.is_none() {
            self.anchor = self.cursor;
        }
        self.visual = Some(kind);
        term.start_selection(kind, self.anchor);
        term.update_selection(self.cursor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(text: &str) -> Term {
        let mut t = Term::new(20, 4);
        t.advance(text.as_bytes());
        t
    }

    fn keys(m: &mut CopyMode, t: &mut Term, keys: &str) -> Outcome {
        let mut out = Outcome::Stay;
        for c in keys.chars() {
            out = m.key(t, In::Char(c));
        }
        out
    }

    #[test]
    fn word_motions() {
        let mut t = term("foo.bar  baz\r\nnext");
        let mut m = CopyMode::new(1, &t);
        m.cursor = Point { line: 0, col: 0 };
        keys(&mut m, &mut t, "w");
        assert_eq!(m.cursor.col, 3); // the `.`
        keys(&mut m, &mut t, "w");
        assert_eq!(m.cursor.col, 4); // `bar`
        keys(&mut m, &mut t, "w");
        assert_eq!(m.cursor.col, 9); // `baz`
        keys(&mut m, &mut t, "w");
        assert_eq!(m.cursor, Point { line: 1, col: 0 }); // next line
        keys(&mut m, &mut t, "b");
        assert_eq!(m.cursor, Point { line: 0, col: 9 });
        keys(&mut m, &mut t, "e");
        assert_eq!(m.cursor.col, 11);
        keys(&mut m, &mut t, "0");
        assert_eq!(m.cursor.col, 0);
        keys(&mut m, &mut t, "$");
        assert_eq!(m.cursor.col, 11);
    }

    #[test]
    fn select_and_copy() {
        let mut t = term("hello world\r\nsecond");
        let mut m = CopyMode::new(1, &t);
        m.cursor = Point { line: 0, col: 0 };
        keys(&mut m, &mut t, "wv");
        let out = keys(&mut m, &mut t, "ey");
        assert_eq!(out, Outcome::Copy("world".into()));
        assert!(!t.has_selection());
        // `y` without a selection copies the line.
        let mut m = CopyMode::new(1, &t);
        m.cursor = Point { line: 1, col: 3 };
        assert_eq!(keys(&mut m, &mut t, "y"), Outcome::Copy("second".into()));
        // Lines.
        let mut m = CopyMode::new(1, &t);
        m.cursor = Point { line: 0, col: 3 };
        let out = keys(&mut m, &mut t, "Vjy");
        assert_eq!(out, Outcome::Copy("hello world\nsecond".into()));
    }

    #[test]
    fn moving_into_the_scrollback_scrolls() {
        let mut t = term("1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7");
        let mut m = CopyMode::new(1, &t);
        assert_eq!(m.cursor, Point { line: 3, col: 1 });
        keys(&mut m, &mut t, "gg");
        assert_eq!(m.cursor, Point { line: -3, col: 0 });
        assert_eq!(t.display_offset(), 3);
        keys(&mut m, &mut t, "G");
        assert_eq!(t.display_offset(), 0);
        // Escape leaves visual mode first, then copy mode.
        keys(&mut m, &mut t, "v");
        assert_eq!(m.key(&mut t, In::Escape), Outcome::Stay);
        assert_eq!(m.key(&mut t, In::Escape), Outcome::Exit);
    }
}
