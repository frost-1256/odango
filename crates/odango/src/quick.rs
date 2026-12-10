//! Quick select: label the URLs, paths, hashes and addresses on screen and
//! pick one with a key or two.

use odango_mux::PaneId;
use odango_term::regex::Regex;
use odango_term::{Point, Term, URL_PATTERN};

/// Label letters, home row first.
const ALPHABET: &str = "asdfghjklqwertyuiopzxcvbnm";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Any kind of item; the label copies it (uppercase: types it).
    Copy,
    /// URLs only; the label opens it.
    OpenUrl,
}

pub struct Item {
    pub label: String,
    pub text: String,
    pub start: Point,
    pub end: Point,
}

pub struct QuickSelect {
    pub pane: PaneId,
    pub mode: Mode,
    pub items: Vec<Item>,
    /// Label letters typed so far.
    pub typed: String,
}

/// What the user picked.
pub enum Pick {
    /// Keep waiting for more letters.
    More,
    /// No label starts with what was typed.
    None,
    /// `text`, and whether the label was typed in uppercase.
    Item(String, bool),
}

fn patterns(mode: Mode) -> Vec<Regex> {
    let url = Regex::new(URL_PATTERN).unwrap();
    if mode == Mode::OpenUrl {
        return vec![url];
    }
    [
        // UUIDs
        r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        // Paths: anything with a slash in it (`./x`, `~/x`, `/x`, `a/b`)
        r"(?:~|\.{1,2})?/?[\w.@+-]+(?:/[\w.@+-]*)+|[~.]{1,2}/",
        // Git hashes and other long hex
        r"\b[0-9a-f]{7,40}\b",
        // IPv4 with an optional port
        r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5})?\b",
    ]
    .into_iter()
    .map(|p| Regex::new(p).unwrap())
    .chain(std::iter::once(url))
    .collect()
}

/// `n` labels: single letters when they suffice, else two letters each (so
/// no label is a prefix of another).
fn labels(n: usize) -> Vec<String> {
    let letters: Vec<char> = ALPHABET.chars().collect();
    if n <= letters.len() {
        return letters.iter().take(n).map(|c| c.to_string()).collect();
    }
    letters
        .iter()
        .flat_map(|&a| letters.iter().map(move |&b| format!("{a}{b}")))
        .take(n)
        .collect()
}

impl QuickSelect {
    /// Items on the visible screen of `term`; the ones nearest the bottom get
    /// the first labels. `None` if there is nothing to pick.
    pub fn new(pane: PaneId, mode: Mode, term: &Term) -> Option<Self> {
        let top = -(term.display_offset() as isize);
        let res = patterns(mode);
        let refs: Vec<&Regex> = res.iter().collect();
        let found = term.find_all(top..top + term.rows() as isize, &refs);
        if found.is_empty() {
            return None;
        }
        let labels = labels(found.len());
        let items = found
            .into_iter()
            .rev()
            .zip(labels)
            .map(|((text, start, end), label)| Item {
                label,
                text,
                start,
                end,
            })
            .collect();
        Some(Self {
            pane,
            mode,
            items,
            typed: String::new(),
        })
    }

    /// Add a typed letter.
    pub fn type_char(&mut self, c: char) -> Pick {
        let upper = c.is_uppercase();
        self.typed.extend(c.to_lowercase());
        if let Some(item) = self.items.iter().find(|i| i.label == self.typed) {
            return Pick::Item(item.text.clone(), upper);
        }
        if self.items.iter().any(|i| i.label.starts_with(&self.typed)) {
            Pick::More
        } else {
            Pick::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_labels() {
        let mut t = Term::new(60, 4);
        t.advance(b"commit 3f2a9c1d in ~/src/odango\r\n");
        t.advance(b"server 192.168.1.20:8080 docs https://example.org/a\r\n");
        let q = QuickSelect::new(0, Mode::Copy, &t).unwrap();
        let texts: Vec<_> = q
            .items
            .iter()
            .map(|i| (i.label.as_str(), i.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                ("a", "https://example.org/a"),
                ("s", "192.168.1.20:8080"),
                ("d", "~/src/odango"),
                ("f", "3f2a9c1d"),
            ]
        );
        let urls = QuickSelect::new(0, Mode::OpenUrl, &t).unwrap();
        assert_eq!(urls.items.len(), 1);
    }

    #[test]
    fn two_letter_labels() {
        let l = labels(30);
        assert_eq!(l[0], "aa");
        assert_eq!(l[29], "sf");
        let mut q = QuickSelect {
            pane: 0,
            mode: Mode::Copy,
            items: l
                .into_iter()
                .map(|label| Item {
                    text: format!("x{label}"),
                    label,
                    start: Point { line: 0, col: 0 },
                    end: Point { line: 0, col: 0 },
                })
                .collect(),
            typed: String::new(),
        };
        assert!(matches!(q.type_char('a'), Pick::More));
        assert!(matches!(q.type_char('S'), Pick::Item(ref t, true) if t == "xas"));
        let mut q2 = QuickSelect {
            typed: String::new(),
            ..q
        };
        assert!(matches!(q2.type_char('z'), Pick::None));
    }
}
