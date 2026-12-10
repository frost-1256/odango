//! Text selection.
//!
//! Points are in *content* coordinates: line 0 is the top row of the live
//! screen and negative lines are scrollback, so a selection stays on the same
//! text while the view scrolls and while new output pushes lines into the
//! scrollback (the terminal shifts it then, see `State::scroll_up`).

use crate::cell::Flags;
use crate::grid::Row;
use crate::term::{State, Term};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    /// 0 = top row of the live screen; negative = scrollback.
    pub line: isize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character-wise (single click and drag).
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole logical lines (triple click).
    Line,
    /// Rectangle (Alt / Ctrl + drag).
    Block,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Selection {
    pub kind: SelectionKind,
    pub anchor: Point,
    pub head: Point,
}

/// Characters that end a word for double-click selection.
const WORD_SEPARATORS: &str = " \t,│`|:\"'()[]{}<>";

impl State {
    pub(crate) fn line(&self, line: isize) -> Option<&Row> {
        if line >= 0 {
            self.grid.rows.get(line as usize)
        } else {
            let sb = &self.grid.scrollback;
            let back = line.unsigned_abs();
            (back <= sb.len()).then(|| &sb[sb.len() - back])
        }
    }

    fn first_line(&self) -> isize {
        -(self.grid.scrollback.len() as isize)
    }

    /// Shift the selection after `n` lines moved from the screen into the
    /// scrollback (`dropped` of them fell off the end of the scrollback).
    pub(crate) fn selection_scrolled(&mut self, n: usize) {
        let Some(sel) = &mut self.selection else {
            return;
        };
        sel.anchor.line -= n as isize;
        sel.head.line -= n as isize;
        let first = -(self.grid.scrollback.len() as isize);
        if sel.anchor.line.min(sel.head.line) < first {
            self.selection = None;
        }
    }

    fn is_separator(&self, p: Point) -> bool {
        match self.line(p.line).and_then(|r| r.cells.get(p.col)) {
            Some(cell) if cell.flags.contains(Flags::CLUSTER) => false,
            Some(cell) => WORD_SEPARATORS.contains(cell.ch),
            None => true,
        }
    }

    /// The point before `p`, following soft wraps; `None` at a hard line start.
    fn prev_in_line(&self, p: Point) -> Option<Point> {
        if p.col > 0 {
            return Some(Point {
                col: p.col - 1,
                ..p
            });
        }
        let prev = p.line - 1;
        let row = self.line(prev)?;
        row.wrapped.then(|| Point {
            line: prev,
            col: self.cols - 1,
        })
    }

    /// The point after `p`, following soft wraps; `None` at a hard line end.
    fn next_in_line(&self, p: Point) -> Option<Point> {
        if p.col + 1 < self.cols {
            return Some(Point {
                col: p.col + 1,
                ..p
            });
        }
        let row = self.line(p.line)?;
        (row.wrapped && self.line(p.line + 1).is_some()).then(|| Point {
            line: p.line + 1,
            col: 0,
        })
    }

    fn word_start(&self, mut p: Point) -> Point {
        if self.is_separator(p) {
            return p;
        }
        while let Some(prev) = self.prev_in_line(p) {
            if self.is_separator(prev) {
                break;
            }
            p = prev;
        }
        p
    }

    fn word_end(&self, mut p: Point) -> Point {
        if self.is_separator(p) {
            return p;
        }
        while let Some(next) = self.next_in_line(p) {
            if self.is_separator(next) {
                break;
            }
            p = next;
        }
        p
    }

    fn line_start(&self, mut line: isize) -> Point {
        while self.line(line - 1).is_some_and(|r| r.wrapped) {
            line -= 1;
        }
        Point { line, col: 0 }
    }

    fn line_end(&self, mut line: isize) -> Point {
        while self.line(line).is_some_and(|r| r.wrapped) && self.line(line + 1).is_some() {
            line += 1;
        }
        Point {
            line,
            col: self.cols - 1,
        }
    }

    /// Normalized, expanded selection bounds (inclusive).
    pub(crate) fn selection_bounds(&self) -> Option<(Point, Point, SelectionKind)> {
        let sel = self.selection?;
        let (mut start, mut end) = if sel.anchor <= sel.head {
            (sel.anchor, sel.head)
        } else {
            (sel.head, sel.anchor)
        };
        match sel.kind {
            SelectionKind::Simple => {}
            SelectionKind::Word => {
                start = self.word_start(start);
                end = self.word_end(end);
            }
            SelectionKind::Line => {
                start = self.line_start(start.line);
                end = self.line_end(end.line);
            }
            SelectionKind::Block => {
                let (l, r) = (
                    sel.anchor.col.min(sel.head.col),
                    sel.anchor.col.max(sel.head.col),
                );
                start.col = l;
                end.col = r;
            }
        }
        // A wide character is selected as a whole.
        if self
            .line(start.line)
            .and_then(|r| r.cells.get(start.col))
            .is_some_and(|c| c.flags.contains(Flags::WIDE_SPACER))
            && start.col > 0
        {
            start.col -= 1;
        }
        if self
            .line(end.line)
            .and_then(|r| r.cells.get(end.col))
            .is_some_and(|c| c.flags.contains(Flags::WIDE))
        {
            end.col = (end.col + 1).min(self.cols - 1);
        }
        let first = self.first_line();
        start.line = start.line.max(first);
        Some((start, end, sel.kind))
    }
}

impl Term {
    /// Content point for the cell at viewport position (`col`, `row`).
    pub fn viewport_point(&self, col: usize, row: usize) -> Point {
        let s = &self.state;
        Point {
            line: row.min(s.rows - 1) as isize - s.display_offset as isize,
            col: col.min(s.cols - 1),
        }
    }

    pub fn start_selection(&mut self, kind: SelectionKind, at: Point) {
        self.state.selection = Some(Selection {
            kind,
            anchor: at,
            head: at,
        });
        self.state.dirty = true;
    }

    pub fn update_selection(&mut self, to: Point) {
        if let Some(sel) = &mut self.state.selection {
            sel.head = to;
            self.state.dirty = true;
        }
    }

    pub fn clear_selection(&mut self) {
        if self.state.selection.take().is_some() {
            self.state.dirty = true;
        }
    }

    pub fn has_selection(&self) -> bool {
        self.state.selection.is_some()
    }

    /// Selected columns of viewport row `row` as `start..end`, if any.
    /// Call once per frame via [`Term::selection_spans`] instead when drawing.
    pub fn selection_spans(&self) -> SelectionSpans {
        let s = &self.state;
        SelectionSpans {
            bounds: s.selection_bounds(),
            display_offset: s.display_offset as isize,
            cols: s.cols,
        }
    }

    /// The selected text: soft-wrapped lines are joined, trailing blanks of
    /// each line are dropped.
    pub fn selection_text(&self) -> Option<String> {
        let s = &self.state;
        let (start, end, kind) = s.selection_bounds()?;
        let mut out = String::new();
        for line in start.line..=end.line {
            let Some(row) = s.line(line) else { continue };
            let (from, to) = match kind {
                SelectionKind::Block => (start.col, end.col),
                _ => (
                    if line == start.line { start.col } else { 0 },
                    if line == end.line {
                        end.col
                    } else {
                        s.cols - 1
                    },
                ),
            };
            let mut text = String::new();
            for cell in row.cells.iter().take(to + 1).skip(from) {
                if cell.flags.contains(Flags::WIDE_SPACER) {
                    continue;
                }
                match self.cluster(cell) {
                    Some(cluster) => text.push_str(cluster),
                    None => text.push(cell.ch),
                }
            }
            let soft = row.wrapped && kind != SelectionKind::Block && line != end.line;
            if soft {
                out.push_str(&text);
            } else {
                out.push_str(text.trim_end_matches(' '));
                if line != end.line {
                    out.push('\n');
                }
            }
        }
        Some(out)
    }
}

/// Per-row selected column ranges for drawing.
pub struct SelectionSpans {
    bounds: Option<(Point, Point, SelectionKind)>,
    display_offset: isize,
    cols: usize,
}

impl SelectionSpans {
    /// Selected columns of viewport row `row`, as `start..end`.
    pub fn row(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let (start, end, kind) = self.bounds?;
        let line = row as isize - self.display_offset;
        if line < start.line || line > end.line {
            return None;
        }
        Some(match kind {
            SelectionKind::Block => start.col..end.col + 1,
            _ => {
                let from = if line == start.line { start.col } else { 0 };
                let to = if line == end.line {
                    end.col + 1
                } else {
                    self.cols
                };
                from..to
            }
        })
    }
}
