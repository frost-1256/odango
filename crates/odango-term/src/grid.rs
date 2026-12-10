use std::collections::VecDeque;

use crate::cell::Cell;

/// One line of cells.
#[derive(Clone, Debug)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// The line continues on the next row (soft wrap).
    pub wrapped: bool,
    /// Upper bound of written cells: everything in `cells[occ..]` is `Cell::default()`.
    /// Lets clearing and drawing skip the empty right side of a line.
    pub(crate) occ: usize,
    /// Shell integration marks (OSC 133), see [`Row::is_prompt`].
    pub(crate) marks: u8,
    /// Exit status of the command run from this prompt (with `HAS_STATUS`).
    pub(crate) status: u8,
}

pub(crate) const MARK_PROMPT: u8 = 1;
pub(crate) const MARK_OUTPUT: u8 = 2;
pub(crate) const MARK_HAS_STATUS: u8 = 4;

impl Row {
    pub fn new(cols: usize, blank: Cell) -> Self {
        let occ = if blank == Cell::default() { 0 } else { cols };
        Self {
            cells: vec![blank; cols],
            wrapped: false,
            occ,
            marks: 0,
            status: 0,
        }
    }

    pub fn reset(&mut self, blank: Cell) {
        if blank == Cell::default() {
            self.cells[..self.occ].fill(blank);
            self.occ = 0;
        } else {
            self.cells.fill(blank);
            self.occ = self.cells.len();
        }
        self.wrapped = false;
        self.marks = 0;
    }

    /// A shell prompt starts on this row (OSC 133;A).
    pub fn is_prompt(&self) -> bool {
        self.marks & MARK_PROMPT != 0
    }

    /// A command's output starts on this row (OSC 133;C).
    pub fn is_output_start(&self) -> bool {
        self.marks & MARK_OUTPUT != 0
    }

    /// For a prompt row: the exit status of the command run from it, once
    /// it finished (OSC 133;D).
    pub fn exit_status(&self) -> Option<u8> {
        (self.marks & MARK_HAS_STATUS != 0).then_some(self.status)
    }

    pub fn resize(&mut self, cols: usize) {
        self.cells.resize(cols, Cell::default());
        self.occ = self.occ.min(cols);
    }

    /// Number of leading cells that may be non-blank.
    #[inline]
    pub fn occupied(&self) -> usize {
        self.occ
    }

    /// Record that cells up to `end` (exclusive) may have been written.
    #[inline]
    pub(crate) fn touch(&mut self, end: usize) {
        self.occ = self.occ.max(end.min(self.cells.len()));
    }
}

/// Visible screen plus (for the primary screen) scrollback.
#[derive(Clone, Debug)]
pub(crate) struct Grid {
    pub rows: VecDeque<Row>,
    pub scrollback: VecDeque<Row>,
    pub scrollback_limit: usize,
    pub cols: usize,
}

impl Grid {
    pub fn new(cols: usize, rows: usize, scrollback_limit: usize) -> Self {
        Self {
            rows: (0..rows).map(|_| Row::new(cols, Cell::default())).collect(),
            scrollback: VecDeque::new(),
            scrollback_limit,
            cols,
        }
    }

    pub fn push_scrollback(&mut self, row: Row) {
        let _ = self.push_scrollback_recycle(row);
    }

    /// Move `row` into scrollback without copying. Returns an allocation the
    /// caller can reuse (the evicted oldest line once the limit is reached).
    fn push_scrollback_recycle(&mut self, row: Row) -> Option<Row> {
        if self.scrollback_limit == 0 {
            return Some(row);
        }
        let evicted = if self.scrollback.len() >= self.scrollback_limit {
            self.scrollback.pop_front()
        } else {
            None
        };
        self.scrollback.push_back(row);
        evicted
    }

    /// Scroll lines `top..=bottom` up by `n`, filling with `blank`.
    /// Lines leaving the top of the screen go to scrollback when `save` is set.
    pub fn scroll_up(&mut self, top: usize, bottom: usize, n: usize, blank: Cell, save: bool) {
        let n = n.min(bottom + 1 - top);
        for _ in 0..n {
            let row = self.rows.remove(top).unwrap();
            let recycled = if save {
                self.push_scrollback_recycle(row)
            } else {
                Some(row)
            };
            let row = match recycled {
                Some(mut r) => {
                    r.resize(self.cols);
                    r.reset(blank);
                    r
                }
                None => Row::new(self.cols, blank),
            };
            self.rows.insert(bottom, row);
        }
    }

    /// Scroll lines `top..=bottom` down by `n`, filling with `blank`.
    pub fn scroll_down(&mut self, top: usize, bottom: usize, n: usize, blank: Cell) {
        let n = n.min(bottom + 1 - top);
        for _ in 0..n {
            let mut row = self.rows.remove(bottom).unwrap();
            row.reset(blank);
            self.rows.insert(top, row);
        }
    }

    /// Resize without reflow. Returns how many lines the content moved up.
    pub fn resize(&mut self, cols: usize, rows: usize, cursor_y: usize) -> usize {
        for row in self.rows.iter_mut().chain(self.scrollback.iter_mut()) {
            row.resize(cols);
        }
        self.cols = cols;

        let old = self.rows.len();
        let mut shifted = 0;
        if rows < old {
            // Drop the lines below the cursor first, then push lines from
            // the top into scrollback so the cursor line stays visible.
            let excess = old - rows;
            let below = old - 1 - cursor_y.min(old - 1);
            shifted = excess - excess.min(below);
            for _ in 0..shifted {
                let row = self.rows.pop_front().unwrap();
                self.push_scrollback(row);
            }
            self.rows.truncate(rows);
        } else {
            for _ in old..rows {
                self.rows.push_back(Row::new(cols, Cell::default()));
            }
        }
        shifted
    }
}
