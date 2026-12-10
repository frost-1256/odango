//! Shell integration (OSC 133): where prompts and command output start, and
//! how commands ended.
//!
//! The shell marks its prompt (`A`), the start of command output (`C`) and
//! the end of a command with its exit status (`D;<status>`). Marks live on
//! the rows, so they scroll with the text and fall off with the scrollback.

use std::time::{Duration, Instant};

use crate::grid::{MARK_HAS_STATUS, MARK_OUTPUT, MARK_PROMPT, Row};
use crate::selection::{Point, SelectionKind};
use crate::term::{State, Term};

/// A command that finished (OSC 133;D after 133;C).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandFinished {
    /// Exit status, when the shell reported one.
    pub status: Option<i32>,
    pub elapsed: Duration,
}

impl State {
    fn line_mut(&mut self, line: isize) -> Option<&mut Row> {
        if line >= 0 {
            self.grid.rows.get_mut(line as usize)
        } else {
            let sb = &mut self.grid.scrollback;
            let back = line.unsigned_abs();
            let len = sb.len();
            (back <= len).then(|| &mut sb[len - back])
        }
    }

    pub(crate) fn osc_133(&mut self, kind: &[u8], args: &[&[u8]]) {
        let y = self.cursor.y;
        match kind {
            b"A" => {
                // A shell without `D` (or a command killed hard): the next
                // prompt ends the command.
                if self.command_started.is_some() {
                    self.finish_command(None);
                }
                self.grid.rows[y].marks |= MARK_PROMPT;
            }
            b"C" => {
                self.grid.rows[y].marks |= MARK_OUTPUT;
                self.command_started = Some(Instant::now());
            }
            b"D" => {
                let status = args
                    .first()
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .and_then(|s| s.parse::<i32>().ok());
                if self.command_started.is_some() {
                    self.finish_command(status);
                }
            }
            _ => {}
        }
    }

    fn finish_command(&mut self, status: Option<i32>) {
        let Some(started) = self.command_started.take() else {
            return;
        };
        if self.finished.len() < 16 {
            self.finished.push(CommandFinished {
                status,
                elapsed: started.elapsed(),
            });
        }
        // Record the status on the command's prompt row.
        if let Some(status) = status {
            let first = -(self.grid.scrollback.len() as isize);
            let mut line = self.cursor.y as isize;
            while line >= first {
                if let Some(row) = self.line_mut(line)
                    && row.marks & MARK_PROMPT != 0
                {
                    row.marks |= MARK_HAS_STATUS;
                    row.status = status.clamp(0, 255) as u8;
                    self.dirty = true;
                    break;
                }
                line -= 1;
            }
        }
    }
}

impl Term {
    /// Commands that finished since the last call (OSC 133;D).
    pub fn take_finished_commands(&mut self) -> Vec<CommandFinished> {
        std::mem::take(&mut self.state.finished)
    }

    /// Scroll the view so the `delta`-th prompt above (negative) or below
    /// (positive) the top of the view is at the top. Returns false if there
    /// is no such prompt (the view then goes to the bottom for `delta > 0`).
    pub fn scroll_to_prompt(&mut self, delta: isize) -> bool {
        let s = &self.state;
        let top = -(s.display_offset as isize);
        let first = self.first_line();
        let last = s.rows as isize - 1;
        let mut line = top;
        let mut left = delta.unsigned_abs();
        while left > 0 {
            line += delta.signum();
            if line < first || line > last {
                if delta > 0 {
                    self.scroll_to_bottom();
                }
                return false;
            }
            if s.line(line).is_some_and(Row::is_prompt) {
                left -= 1;
            }
        }
        let offset = (-line).max(0) as usize;
        if offset != self.state.display_offset {
            self.state.display_offset = offset;
            self.state.dirty = true;
        }
        true
    }

    /// The output of the last command (from its `C` mark to the line before
    /// the next prompt), as first and last line. Trailing blank lines are
    /// left out.
    pub fn last_output(&self) -> Option<(isize, isize)> {
        let s = &self.state;
        let first = self.first_line();
        let cursor = s.cursor.y as isize;
        let mut start = cursor;
        while !s.line(start)?.is_output_start() {
            start -= 1;
            if start < first {
                return None;
            }
        }
        // A prompt on the start line: the command printed nothing.
        if s.line(start)?.is_prompt() {
            return None;
        }
        let mut end = start;
        while end < cursor && !s.line(end + 1)?.is_prompt() {
            end += 1;
        }
        while end >= start && s.line(end)?.occupied() == 0 {
            end -= 1;
        }
        (end >= start).then_some((start, end))
    }

    /// Select whole lines `first..=last` (content coordinates).
    pub fn select_lines(&mut self, first: isize, last: isize) {
        let cols = self.cols();
        self.start_selection(
            SelectionKind::Line,
            Point {
                line: first,
                col: 0,
            },
        );
        self.update_selection(Point {
            line: last,
            col: cols - 1,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prompt `$ `, a command and its output, as a shell with integration
    /// writes it.
    fn command(t: &mut Term, cmd: &str, output: &str, status: i32) {
        t.advance(format!("\x1b]133;A\x07$ {cmd}\r\n\x1b]133;C\x07{output}").as_bytes());
        t.advance(format!("\x1b]133;D;{status}\x07").as_bytes());
    }

    #[test]
    fn marks_and_status() {
        let mut t = Term::new(20, 10);
        command(&mut t, "ls", "a\r\nb\r\n", 0);
        command(&mut t, "false", "", 1);
        t.advance(b"\x1b]133;A\x07$ ");
        let rows: Vec<_> = (0..6).map(|y| t.visible_row(y).clone()).collect();
        assert!(rows[0].is_prompt());
        assert_eq!(rows[0].exit_status(), Some(0));
        assert!(rows[1].is_output_start());
        assert!(rows[3].is_prompt());
        assert_eq!(rows[3].exit_status(), Some(1));
        // No output: the next prompt is on the row where output would start.
        assert!(rows[4].is_output_start() && rows[4].is_prompt());
        assert_eq!(rows[4].exit_status(), None);
        let done = t.take_finished_commands();
        assert_eq!(done.len(), 2);
        assert_eq!(done[1].status, Some(1));
        // `D` without a running command (an empty Enter) is ignored.
        t.advance(b"\x1b]133;D;0\x07");
        assert!(t.take_finished_commands().is_empty());
    }

    #[test]
    fn last_output_and_jumps() {
        let mut t = Term::new(20, 4);
        command(&mut t, "one", "1a\r\n1b\r\n", 0);
        command(&mut t, "two", "2a\r\n2b\r\n2c\r\n", 0);
        t.advance(b"\x1b]133;A\x07$ ");
        let (a, b) = t.last_output().unwrap();
        t.select_lines(a, b);
        assert_eq!(t.selection_text().as_deref(), Some("2a\n2b\n2c"));

        // Prompts are at lines -4 ("one"), -1 ("two") and 3 (last).
        assert_eq!(t.first_line(), -4);
        assert!(t.scroll_to_prompt(-1));
        assert_eq!(t.display_offset(), 1);
        assert!(t.scroll_to_prompt(-1));
        assert_eq!(t.display_offset(), 4);
        assert!(!t.scroll_to_prompt(-1));
        assert!(t.scroll_to_prompt(1));
        assert_eq!(t.display_offset(), 1);
        // The next prompt is on the live screen: the view goes to the bottom.
        assert!(t.scroll_to_prompt(1));
        assert_eq!(t.display_offset(), 0);
    }

    #[test]
    fn empty_output() {
        let mut t = Term::new(20, 4);
        command(&mut t, "true", "", 0);
        t.advance(b"\x1b]133;A\x07$ ");
        assert_eq!(t.last_output(), None);
    }
}
