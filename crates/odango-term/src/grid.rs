use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cell::Cell;

static VERSION: AtomicU64 = AtomicU64::new(1);

/// A number no row had before (see [`Row::version`]).
#[inline]
pub(crate) fn next_version() -> u64 {
    VERSION.fetch_add(1, Ordering::Relaxed)
}

/// One line of cells.
#[derive(Clone)]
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
    /// See [`Row::version`].
    pub(crate) version: u64,
}

pub(crate) const MARK_PROMPT: u8 = 1;
pub(crate) const MARK_OUTPUT: u8 = 2;
pub(crate) const MARK_HAS_STATUS: u8 = 4;

impl std::fmt::Debug for Row {
    /// The contents (not the `version`, which says nothing about them).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Row")
            .field("cells", &self.cells)
            .field("wrapped", &self.wrapped)
            .field("occ", &self.occ)
            .field("marks", &self.marks)
            .field("status", &self.status)
            .finish()
    }
}

impl Row {
    pub fn new(cols: usize, blank: Cell) -> Self {
        let occ = if blank == Cell::default() { 0 } else { cols };
        Self {
            cells: filled(cols, blank),
            wrapped: false,
            occ,
            marks: 0,
            status: 0,
            version: next_version(),
        }
    }

    /// Changes whenever the row may have changed: rows handed out for
    /// writing get a number never used before. Equal versions mean equal
    /// rows (a clone keeps its version until either copy is written), so a
    /// renderer can skip unchanged rows without comparing cells.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn reset(&mut self, blank: Cell) {
        self.version = next_version();
        if blank == Cell::default() {
            fill(&mut self.cells[..self.occ], blank);
            self.occ = 0;
        } else {
            fill(&mut self.cells, blank);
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
        self.version = next_version();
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

/// `cells.fill(blank)` as a loop of `u128` stores: `slice::fill` copies the
/// cell field by field. Clearing rows is most of scrolling.
#[inline]
pub(crate) fn fill(cells: &mut [Cell], blank: Cell) {
    // SAFETY: `cells` is valid for `len` writes.
    unsafe { fill_raw(cells.as_mut_ptr(), cells.len(), blank) }
}

/// Write `blank` into `len` cells at `p` as 16-byte stores (the compiler
/// vectorizes the loop; there is no call, which matters for the short
/// stretches clearing usually touches).
///
/// # Safety
/// `p` must be valid for writing `len` cells.
#[inline]
unsafe fn fill_raw(p: *mut Cell, len: usize, blank: Cell) {
    // Built from the fields: reading the cell as an integer would read
    // padding (see `cell_bits`).
    let bits = crate::cell::cell_bits(&blank);
    let p = p.cast::<u128>();
    for i in 0..len {
        // SAFETY: in bounds per the caller; `Cell` is only 4-aligned; the
        // bits are a valid cell's.
        unsafe { p.add(i).write_unaligned(bits) };
    }
}

/// `vec![blank; len]`, filled the way [`fill`] does.
pub(crate) fn filled(len: usize, blank: Cell) -> Vec<Cell> {
    let mut v: Vec<Cell> = Vec::with_capacity(len);
    // SAFETY: the capacity is `len`; all `len` cells are written before
    // `set_len`.
    unsafe {
        fill_raw(v.as_mut_ptr(), len, blank);
        v.set_len(len);
    }
    v
}

/// A deque of rows that stamps a new [`Row::version`] on every row it hands
/// out for writing. Reading goes through `Deref`; there is deliberately no
/// `DerefMut`, so every way to change a row is one of the methods here.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rows(VecDeque<Row>);

impl std::ops::Deref for Rows {
    type Target = VecDeque<Row>;
    #[inline]
    fn deref(&self) -> &VecDeque<Row> {
        &self.0
    }
}

impl std::ops::Index<usize> for Rows {
    type Output = Row;
    #[inline]
    fn index(&self, i: usize) -> &Row {
        &self.0[i]
    }
}

impl std::ops::IndexMut<usize> for Rows {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut Row {
        let row = &mut self.0[i];
        row.version = next_version();
        row
    }
}

impl<'a> IntoIterator for &'a Rows {
    type Item = &'a Row;
    type IntoIter = std::collections::vec_deque::Iter<'a, Row>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl FromIterator<Row> for Rows {
    fn from_iter<I: IntoIterator<Item = Row>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl Rows {
    pub fn get_mut(&mut self, i: usize) -> Option<&mut Row> {
        let row = self.0.get_mut(i)?;
        row.version = next_version();
        Some(row)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Row> {
        self.0.iter_mut().map(|row| {
            row.version = next_version();
            row
        })
    }

    pub fn remove(&mut self, i: usize) -> Option<Row> {
        self.0.remove(i)
    }

    /// (A row taken out may have been changed before it comes back.)
    pub fn insert(&mut self, i: usize, mut row: Row) {
        row.version = next_version();
        self.0.insert(i, row);
    }

    pub fn push_back(&mut self, mut row: Row) {
        row.version = next_version();
        self.0.push_back(row);
    }

    pub fn pop_front(&mut self) -> Option<Row> {
        self.0.pop_front()
    }

    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn drain<R: std::ops::RangeBounds<usize>>(
        &mut self,
        range: R,
    ) -> std::collections::vec_deque::Drain<'_, Row> {
        self.0.drain(range)
    }
}

/// Visible screen plus (for the primary screen) scrollback.
#[derive(Clone, Debug)]
pub(crate) struct Grid {
    pub rows: Rows,
    pub scrollback: Rows,
    pub scrollback_limit: usize,
    pub cols: usize,
}

impl Grid {
    pub fn new(cols: usize, rows: usize, scrollback_limit: usize) -> Self {
        Self {
            rows: (0..rows).map(|_| Row::new(cols, Cell::default())).collect(),
            scrollback: Rows::default(),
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
