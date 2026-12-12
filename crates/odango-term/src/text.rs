//! Screen text as strings, for searching and finding URLs.
//!
//! A *logical line* is a run of rows joined by soft wraps. Its text keeps the
//! cell of every character, so a match in the string maps back to cells.

use std::ops::Range;

use crate::cell::{Cell, Flags};
use crate::selection::Point;
use crate::term::Term;

/// One logical line as text.
#[derive(Clone, Debug, Default)]
pub struct LineText {
    pub text: String,
    /// Byte offset in `text` where each character starts, in order.
    starts: Vec<usize>,
    /// The cell each character came from (parallel to `starts`).
    points: Vec<Point>,
}

impl LineText {
    /// The cells covered by the byte range `range` of `text`, as the first
    /// and last cell (inclusive). `None` for an empty range.
    pub fn cells(&self, range: Range<usize>) -> Option<(Point, Point)> {
        if range.is_empty() {
            return None;
        }
        let first = self
            .starts
            .partition_point(|&s| s <= range.start)
            .checked_sub(1)?;
        let last = self
            .starts
            .partition_point(|&s| s < range.end)
            .checked_sub(1)?;
        Some((self.points[first], self.points[last]))
    }

    /// The byte offset of the character at (or covering) `p`.
    pub fn offset_of(&self, p: Point) -> Option<usize> {
        let i = self.points.partition_point(|&q| q <= p).checked_sub(1)?;
        (self.points[i].line == p.line).then(|| self.starts[i])
    }

    /// The first and last content line of this logical line.
    pub fn lines(&self) -> Option<(isize, isize)> {
        Some((self.points.first()?.line, self.points.last()?.line))
    }
}

/// URLs: a scheme from a short list, then characters allowed in URLs.
pub const URL_PATTERN: &str =
    r"(?:https?://|ftp://|file://|mailto:)[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+";

impl Term {
    /// First content line of the scrollback (negative, or 0 if empty).
    pub fn first_line(&self) -> isize {
        -(self.state.grid.scrollback.len() as isize)
    }

    /// The logical line containing content line `line`: from the row after
    /// the previous hard line break to the next hard line break. Trailing
    /// blanks are left out.
    pub fn logical_line(&self, line: isize) -> Option<LineText> {
        self.logical_line_within(line, isize::MIN..isize::MAX)
    }

    /// `logical_line`, but only the rows in content lines `bounds` (so a
    /// line soft-wrapped over thousands of rows costs no more than `bounds`).
    pub fn logical_line_within(&self, line: isize, bounds: Range<isize>) -> Option<LineText> {
        let s = &self.state;
        s.line(line)?;
        let mut first = line;
        while first > bounds.start && s.line(first - 1).is_some_and(|r| r.wrapped) {
            first -= 1;
        }
        let mut out = LineText::default();
        let mut l = first;
        while l < bounds.end
            && let Some(row) = s.line(l)
        {
            let end = if !row.wrapped {
                row.occupied()
            } else if row.cells.last().is_some_and(|c| *c == Cell::default())
                && s.line(l + 1)
                    .and_then(|r| r.cells.first())
                    .is_some_and(|c| c.flags.contains(Flags::WIDE))
            {
                // The last column was skipped by a wide character that did
                // not fit.
                row.cells.len() - 1
            } else {
                row.cells.len()
            };
            for (col, cell) in row.cells[..end].iter().enumerate() {
                if cell.flags.contains(Flags::WIDE_SPACER) {
                    continue;
                }
                out.starts.push(out.text.len());
                out.points.push(Point { line: l, col });
                match self.cluster(cell) {
                    Some(c) => out.text.push_str(c),
                    None => out.text.push(cell.ch),
                }
            }
            if !row.wrapped {
                break;
            }
            l += 1;
        }
        // Trailing blanks (the end of a wrapped line may be padding).
        let trimmed = out.text.trim_end_matches(' ').len();
        let keep = out.starts.partition_point(|&st| st < trimmed);
        out.text.truncate(trimmed);
        out.starts.truncate(keep);
        out.points.truncate(keep);
        Some(out)
    }

    /// The URL written as plain text at `p`, with its first and last cell.
    pub fn url_at(&self, p: Point) -> Option<(String, Point, Point)> {
        let line = self.logical_line(p.line)?;
        let at = line.offset_of(p)?;
        url_regex()
            .find_iter(&line.text)
            .map(|m| trim_url(&line.text, m.range()))
            .find(|r| r.contains(&at))
            .and_then(|r| {
                let (a, b) = line.cells(r.clone())?;
                Some((line.text[r].to_owned(), a, b))
            })
    }

    /// The row at content line `line` (0 = top of the screen, negative =
    /// scrollback), ignoring the display offset.
    pub fn line_row(&self, line: isize) -> Option<&crate::Row> {
        self.state.line(line)
    }

    /// How many lines have scrolled off the top of the screen so far. A
    /// content line `l` stays the same text as `l + history_base()` while
    /// output keeps scrolling (until it falls off the scrollback).
    pub fn history_base(&self) -> u64 {
        self.state.scrolled
    }

    /// Every match of `re` in the scrollback and screen, top to bottom, as
    /// first and last cell. Matches can span soft-wrapped rows.
    pub fn search(&self, re: &regex::Regex) -> Vec<(Point, Point)> {
        let mut out = Vec::new();
        let mut l = self.first_line();
        let end = self.rows() as isize;
        while l < end {
            let Some(line) = self.logical_line(l) else {
                l += 1;
                continue;
            };
            let next = line.lines().map_or(l + 1, |(_, last)| last + 1);
            for m in re.find_iter(&line.text) {
                if let Some(cells) = line.cells(m.range()) {
                    out.push(cells);
                }
            }
            l = next.max(l + 1);
        }
        out
    }

    /// Matches of any of `patterns` in content lines `lines` (whole logical
    /// lines are searched), top to bottom. Where matches overlap, the one
    /// that starts first wins, then the longer one.
    pub fn find_all(
        &self,
        lines: Range<isize>,
        patterns: &[&regex::Regex],
    ) -> Vec<(String, Point, Point)> {
        let mut out = Vec::new();
        let mut l = lines.start;
        while l < lines.end {
            let Some(line) = self.logical_line(l) else {
                l += 1;
                continue;
            };
            let next = line.lines().map_or(l + 1, |(_, last)| last + 1);
            let mut found: Vec<Range<usize>> = Vec::new();
            for re in patterns {
                for m in re.find_iter(&line.text) {
                    found.push(trim_url(&line.text, m.range()));
                }
            }
            found.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
            let mut end = 0;
            for r in found {
                if r.start < end || r.is_empty() {
                    continue;
                }
                end = r.end;
                if let Some((a, b)) = line.cells(r.clone())
                    && a.line >= lines.start
                    && b.line < lines.end
                {
                    out.push((line.text[r].to_owned(), a, b));
                }
            }
            l = next.max(l + 1);
        }
        out
    }

    /// Matches of each of `patterns` in content lines `lines`, as (pattern
    /// index, first cell, last cell), for highlighting what is on screen.
    /// Logical lines are searched, but no further than `reach` rows outside
    /// `lines`. A pattern's capture group `group` (0 = the whole match) is
    /// what is returned; matches may overlap.
    pub fn find_styled(
        &self,
        lines: Range<isize>,
        reach: isize,
        patterns: &[(&regex::Regex, usize)],
    ) -> Vec<(usize, Point, Point)> {
        let mut out = Vec::new();
        if patterns.is_empty() {
            return out;
        }
        let bounds = lines.start.saturating_sub(reach)..lines.end.saturating_add(reach);
        let mut l = lines.start;
        let mut locs = Vec::new();
        while l < lines.end {
            let Some(line) = self.logical_line_within(l, bounds.clone()) else {
                l += 1;
                continue;
            };
            let next = line.lines().map_or(l + 1, |(_, last)| last + 1);
            for (i, (re, group)) in patterns.iter().enumerate() {
                if *group == 0 {
                    for m in re.find_iter(&line.text) {
                        if let Some((a, b)) = line.cells(m.range()) {
                            out.push((i, a, b));
                        }
                    }
                    continue;
                }
                locs.clear();
                let mut at = 0;
                let mut slots = re.capture_locations();
                while at <= line.text.len()
                    && let Some(m) = re.captures_read_at(&mut slots, &line.text, at)
                {
                    if let Some((s, e)) = slots.get(*group) {
                        locs.push(s..e);
                    }
                    at = if m.end() > m.start() {
                        m.end()
                    } else {
                        // Step over the character after an empty match.
                        line.text[m.end()..]
                            .chars()
                            .next()
                            .map_or(usize::MAX, |c| m.end() + c.len_utf8())
                    };
                }
                for r in locs.drain(..) {
                    if let Some((a, b)) = line.cells(r) {
                        out.push((i, a, b));
                    }
                }
            }
            l = next.max(l + 1);
        }
        out.retain(|(_, a, b)| b.line >= lines.start && a.line < lines.end);
        out
    }

    /// All plain-text URLs in content lines `lines`, by logical line.
    pub fn urls_in(&self, lines: Range<isize>) -> Vec<(String, Point, Point)> {
        let mut out = Vec::new();
        let mut l = lines.start;
        while l < lines.end {
            let Some(line) = self.logical_line(l) else {
                l += 1;
                continue;
            };
            let next = line.lines().map_or(l + 1, |(_, last)| last + 1);
            for m in url_regex().find_iter(&line.text) {
                let r = trim_url(&line.text, m.range());
                if let Some((a, b)) = line.cells(r.clone()) {
                    out.push((line.text[r].to_owned(), a, b));
                }
            }
            l = next.max(l + 1);
        }
        out
    }
}

fn url_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(URL_PATTERN).unwrap())
}

/// Drop trailing punctuation that is more likely prose than URL, and closing
/// brackets without an opening one in the URL (`(see https://x.org/a)`).
fn trim_url(text: &str, mut r: Range<usize>) -> Range<usize> {
    loop {
        let s = &text[r.clone()];
        let Some(last) = s.chars().next_back() else {
            return r;
        };
        let unbalanced = |open: char, close: char| {
            last == close && s.matches(close).count() > s.matches(open).count()
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'')
            || unbalanced('(', ')')
            || unbalanced('[', ']')
        {
            r.end -= 1;
        } else {
            return r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_matches_by_pattern_and_group() {
        let mut t = Term::new(10, 4);
        t.advance(b"ERROR: x\r\nok\r\nwarn=abcdefghijkl");
        let err = regex::Regex::new("ERROR").unwrap();
        let kv = regex::Regex::new("(\\w+)=(\\w+)").unwrap();
        let found = t.find_styled(0..4, 8, &[(&err, 0), (&kv, 2)]);
        let p = |line, col| Point { line, col };
        assert_eq!(found, vec![(0, p(0, 0), p(0, 4)), (1, p(2, 5), p(3, 6))]);
        // Only line 3 asked for: the match that wraps into it still counts,
        // the one above does not.
        let found = t.find_styled(3..4, 8, &[(&err, 0), (&kv, 2)]);
        assert_eq!(found, vec![(1, p(2, 5), p(3, 6))]);
        // No reach: the wrapped line is cut at the view.
        let found = t.find_styled(3..4, 0, &[(&kv, 0)]);
        assert!(found.is_empty());
    }

    #[test]
    fn logical_lines_join_soft_wraps() {
        let mut t = Term::new(5, 4);
        t.advance("abcdefgh\r\nあいう".as_bytes());
        let line = t.logical_line(0).unwrap();
        assert_eq!(line.text, "abcdefgh");
        assert_eq!(t.logical_line(1).unwrap().text, "abcdefgh");
        assert_eq!(
            line.cells(5..7),
            Some((Point { line: 1, col: 0 }, Point { line: 1, col: 1 }))
        );
        let wide = t.logical_line(3).unwrap();
        assert_eq!(wide.text, "あいう");
        assert_eq!(
            wide.cells(6..9),
            Some((Point { line: 3, col: 0 }, Point { line: 3, col: 0 }))
        );
        // "い" is 3 bytes at offset 3, in cells 2-3.
        assert_eq!(
            wide.cells(3..6),
            Some((Point { line: 2, col: 2 }, Point { line: 2, col: 2 }))
        );
        assert_eq!(wide.offset_of(Point { line: 2, col: 3 }), Some(3));
    }

    #[test]
    fn search_spans_wraps_and_survives_scrolling() {
        let mut t = Term::new(6, 3);
        t.advance("foo bar\r\nBAR baz\r\nあbar".as_bytes());
        let re = regex::Regex::new("(?i)bar").unwrap();
        let found = t.search(&re);
        assert_eq!(found.len(), 3);
        // "bar" of the first line wraps onto its second row.
        assert_eq!(
            found[0],
            (Point { line: -2, col: 4 }, Point { line: -1, col: 0 })
        );
        let base = t.history_base();
        let abs = found[2].0.line + base as isize;
        t.advance(b"\r\nmore\r\nlines");
        // The same text, after two more lines scrolled away.
        let line = abs - t.history_base() as isize;
        assert_eq!(t.search(&re)[2].0.line, line);
        assert_eq!(t.history_base(), base + 2);
    }

    #[test]
    fn find_all_prefers_first_and_longest() {
        let mut t = Term::new(40, 2);
        t.advance(b"see https://a.org/x/y and ./src/main.rs");
        let url = regex::Regex::new(URL_PATTERN).unwrap();
        let path = regex::Regex::new(r"[\w.~-]*/[\w./-]+").unwrap();
        let found: Vec<String> = t
            .find_all(0..2, &[&path, &url])
            .into_iter()
            .map(|f| f.0)
            .collect();
        assert_eq!(found, ["https://a.org/x/y", "./src/main.rs"]);
    }

    #[test]
    fn finds_urls() {
        let mut t = Term::new(20, 4);
        t.advance(b"see (https://example.org/a_(b)/c).\r\nmailto:x@y.z, ok");
        let (url, a, b) = t.url_at(Point { line: 1, col: 2 }).unwrap();
        assert_eq!(url, "https://example.org/a_(b)/c");
        assert_eq!(a, Point { line: 0, col: 5 });
        assert_eq!(b, Point { line: 1, col: 11 });
        assert_eq!(t.url_at(Point { line: 0, col: 2 }), None);
        let (url, ..) = t.url_at(Point { line: 2, col: 0 }).unwrap();
        assert_eq!(url, "mailto:x@y.z");
        let all: Vec<String> = t.urls_in(-5..4).into_iter().map(|u| u.0).collect();
        assert_eq!(all, ["https://example.org/a_(b)/c", "mailto:x@y.z"]);
    }
}
