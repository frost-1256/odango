//! Scrollback search: an incremental query over a pane's scrollback and
//! screen, with every match highlighted and one selected.

use odango_mux::PaneId;
use odango_render::Highlight;
use odango_term::regex::Regex;
use odango_term::{Point, Term};

/// A cell in coordinates that don't move as output scrolls:
/// (content line + `Term::history_base`, column).
type Anchor = (i64, usize);

pub struct Search {
    /// The pane being searched.
    pub pane: PaneId,
    pub query: String,
    /// Treat the query as a regular expression (else literal text).
    pub regex: bool,
    /// The query is not a valid regular expression.
    pub invalid: bool,
    matches: Vec<(Anchor, Anchor)>,
    current: Option<usize>,
}

impl Search {
    pub fn new(pane: PaneId) -> Self {
        Self {
            pane,
            query: String::new(),
            regex: false,
            invalid: false,
            matches: Vec::new(),
            current: None,
        }
    }

    /// Case-insensitive unless the query has an uppercase letter.
    fn compile(&self) -> Option<Regex> {
        if self.query.is_empty() {
            return None;
        }
        let pattern = if self.regex {
            self.query.clone()
        } else {
            odango_term::regex::escape(&self.query)
        };
        let smart = if self.query.chars().any(char::is_uppercase) {
            ""
        } else {
            "(?i)"
        };
        Regex::new(&format!("{smart}(?m){pattern}")).ok()
    }

    /// Search again (after the query or the text changed). The selected
    /// match stays on the same text when it still matches; otherwise the
    /// newest match above the bottom of the view is selected.
    pub fn run(&mut self, term: &mut Term) {
        let previous = self.current.map(|i| self.matches[i].0);
        self.matches.clear();
        self.current = None;
        self.invalid = false;
        let Some(re) = self.compile() else {
            self.invalid = !self.query.is_empty();
            return;
        };
        let base = term.history_base() as i64;
        let anchor = |p: Point| (p.line as i64 + base, p.col);
        self.matches = term
            .search(&re)
            .into_iter()
            .map(|(a, b)| (anchor(a), anchor(b)))
            .filter(|(a, b)| a <= b)
            .collect();
        if self.matches.is_empty() {
            return;
        }
        let bottom = (
            term.rows() as i64 - 1 - term.display_offset() as i64 + base,
            usize::MAX,
        );
        let limit = previous.unwrap_or(bottom);
        self.current = Some(
            self.matches
                .iter()
                .rposition(|m| m.0 <= limit)
                .unwrap_or(self.matches.len() - 1),
        );
        self.reveal(term);
    }

    /// Select the next older (`older`) or newer match, wrapping around.
    pub fn step(&mut self, term: &mut Term, older: bool) {
        self.run(term);
        let n = self.matches.len();
        let Some(i) = self.current else { return };
        self.current = Some(if older { (i + n - 1) % n } else { (i + 1) % n });
        self.reveal(term);
    }

    /// Scroll the view so the selected match is visible.
    fn reveal(&self, term: &mut Term) {
        let Some(i) = self.current else { return };
        let base = term.history_base() as i64;
        let line = (self.matches[i].0.0 - base) as isize;
        let rows = term.rows() as isize;
        let top = -(term.display_offset() as isize);
        if line >= top && line < top + rows {
            return;
        }
        // Put it a third of the way down the view.
        let want = (rows / 3 - line).max(0);
        term.scroll_display(want - term.display_offset() as isize);
    }

    /// "3/17", or "0/0".
    pub fn status(&self) -> String {
        match self.current {
            Some(i) => format!("{}/{}", i + 1, self.matches.len()),
            None => format!("0/{}", self.matches.len()),
        }
    }

    /// The matches still in the scrollback, in content coordinates.
    pub fn highlights(&self, term: &Term) -> Vec<Highlight> {
        let base = term.history_base() as i64;
        let first = term.first_line() as i64;
        let point = |(line, col): Anchor| Point {
            line: (line - base) as isize,
            col,
        };
        self.matches
            .iter()
            .enumerate()
            .filter(|(_, (a, _))| a.0 - base >= first)
            .map(|(i, &(a, b))| Highlight {
                start: point(a),
                end: point(b),
                current: Some(i) == self.current,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_steps_and_follows_scrolling() {
        let mut t = Term::new(20, 3);
        t.advance(b"apple one\r\nApple two\r\nbanana\r\napple three");
        let mut s = Search::new(0);
        s.query = "apple".into();
        s.run(&mut t);
        // Smart case: all three; the newest is selected first.
        assert_eq!(s.status(), "3/3");
        s.step(&mut t, true);
        assert_eq!(s.status(), "2/3");
        s.step(&mut t, false);
        s.step(&mut t, false);
        assert_eq!(s.status(), "1/3");

        s.query = "Apple".into();
        s.run(&mut t);
        assert_eq!(s.status(), "1/1");
        let h = s.highlights(&t);
        assert_eq!(h[0].start, Point { line: 0, col: 0 });
        t.advance(b"\r\nx\r\ny");
        // The highlight moved up with its text.
        assert_eq!(s.highlights(&t)[0].start, Point { line: -2, col: 0 });

        s.regex = true;
        s.query = "app(le".into();
        s.run(&mut t);
        assert!(s.invalid);
        s.query = r"t\w+".into();
        s.run(&mut t);
        assert_eq!(s.matches.len(), 2); // "two", "three"
    }
}
