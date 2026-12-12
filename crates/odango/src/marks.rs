//! Output highlighting by modules (`docs/DESIGN.md` §8.26): a module sends
//! regex rules once, and every frame they are matched against what is on
//! screen. The module never sees or holds up the output; matching only
//! reruns when a visible row changed, and only over the visible rows.

use std::collections::HashMap;

use odango_config::Palette;
use odango_mux::PaneId;
use odango_render::{Mark, MarkStyle};
use odango_term::regex::{Regex, RegexBuilder};
use odango_term::{Point, Term};
use serde_json::Value;

use crate::overlay::Color;

/// Most rules in one set, and sets one module may hold.
pub const MAX_RULES: usize = 64;
pub const MAX_SETS: usize = 16;
/// Logical lines are matched this many rows beyond the view, so a match
/// that starts above the top row still lights the part on screen.
const REACH: isize = 64;

/// One pattern and how its matches are drawn.
#[derive(Debug)]
pub struct Rule {
    re: Regex,
    /// The capture group drawn (0 = the whole match).
    group: usize,
    fg: Option<Color>,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

/// A module's named list of rules, for one pane or all of them.
#[derive(Debug)]
struct RuleSet {
    module: usize,
    name: String,
    pane: Option<PaneId>,
    rules: Vec<Rule>,
}

/// What a pane's matches were computed from.
#[derive(PartialEq)]
struct Key {
    generation: u64,
    base: u64,
    offset: usize,
    rows: usize,
    versions: Vec<u64>,
}

struct Cached {
    key: Key,
    /// (set, rule, first cell, last cell).
    found: Vec<(usize, usize, Point, Point)>,
    used: bool,
}

#[derive(Default)]
pub struct Marks {
    sets: Vec<RuleSet>,
    /// Bumped whenever `sets` changes (drops every cached match).
    generation: u64,
    cache: HashMap<PaneId, Cached>,
}

impl Marks {
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// Replace (or, with no rules, remove) the module's set `name`.
    pub fn set(
        &mut self,
        module: usize,
        name: &str,
        pane: Option<PaneId>,
        rules: Vec<Rule>,
    ) -> Result<(), String> {
        let at = self
            .sets
            .iter()
            .position(|s| s.module == module && s.name == name);
        match (at, rules.is_empty()) {
            (Some(i), true) => {
                self.sets.remove(i);
            }
            (None, true) => return Ok(()),
            (Some(i), false) => {
                self.sets[i].pane = pane;
                self.sets[i].rules = rules;
            }
            (None, false) => {
                if self.sets.iter().filter(|s| s.module == module).count() >= MAX_SETS {
                    return Err(format!("at most {MAX_SETS} highlight sets per module"));
                }
                self.sets.push(RuleSet {
                    module,
                    name: name.to_owned(),
                    pane,
                    rules,
                });
            }
        }
        self.changed();
        Ok(())
    }

    /// Remove the module's set `name`, or all its sets. True if any went.
    pub fn clear(&mut self, module: usize, name: Option<&str>) -> bool {
        let before = self.sets.len();
        self.sets
            .retain(|s| s.module != module || name.is_some_and(|n| n != s.name));
        let gone = self.sets.len() != before;
        if gone {
            self.changed();
        }
        gone
    }

    pub fn clear_all(&mut self) {
        self.sets.clear();
        self.changed();
    }

    fn changed(&mut self) {
        self.generation += 1;
        if self.sets.is_empty() {
            self.cache.clear();
        }
    }

    /// The marks to draw over pane `id` this frame.
    pub fn marks(&mut self, id: PaneId, term: &Term, palette: &Palette) -> Vec<Mark> {
        if !self.sets.iter().any(|s| s.pane.is_none_or(|p| p == id)) {
            self.cache.remove(&id);
            return Vec::new();
        }
        // The rows drawn, plus one each side for smooth scrolling.
        let top = -(term.display_offset() as isize) - 1;
        let lines = top..top + term.rows() as isize + 2;
        let versions: Vec<u64> = lines
            .clone()
            .map(|l| term.line_row(l).map_or(0, |r| r.version()))
            .collect();
        let key = Key {
            generation: self.generation,
            base: term.history_base(),
            offset: term.display_offset(),
            rows: term.rows(),
            versions,
        };
        let cached = match self.cache.get_mut(&id) {
            Some(c) if c.key == key => c,
            _ => {
                let mut index = Vec::new();
                let mut patterns = Vec::new();
                for (s, set) in self.sets.iter().enumerate() {
                    if set.pane.is_some_and(|p| p != id) {
                        continue;
                    }
                    for (r, rule) in set.rules.iter().enumerate() {
                        index.push((s, r));
                        patterns.push((&rule.re, rule.group));
                    }
                }
                let found = term
                    .find_styled(lines, REACH, &patterns)
                    .into_iter()
                    .map(|(i, a, b)| (index[i].0, index[i].1, a, b))
                    .collect();
                self.cache.insert(
                    id,
                    Cached {
                        key,
                        found,
                        used: false,
                    },
                );
                self.cache.get_mut(&id).unwrap()
            }
        };
        cached.used = true;
        // In the order of the sets and their rules (per logical line), so
        // a later rule wins where two style the same cell.
        cached
            .found
            .iter()
            .map(|&(s, r, start, end)| {
                let rule = &self.sets[s].rules[r];
                Mark {
                    start,
                    end,
                    style: MarkStyle {
                        fg: rule.fg.map(|c| c.resolve(palette)),
                        bg: rule.bg.map(|c| c.resolve(palette)),
                        bold: rule.bold,
                        italic: rule.italic,
                        underline: rule.underline,
                    },
                }
            })
            .collect()
    }

    /// After a frame: forget panes that were not drawn.
    pub fn sweep(&mut self) {
        self.cache.retain(|_, c| std::mem::take(&mut c.used));
    }
}

/// Parse a `highlight` command's `rules`.
pub fn parse_rules(v: Option<&Value>) -> Result<Vec<Rule>, String> {
    let list = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(v) => v.as_array().ok_or("`rules` must be a list")?,
    };
    if list.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} rules per set"));
    }
    list.iter()
        .enumerate()
        .map(|(i, v)| parse_rule(v).map_err(|e| format!("rules[{i}]: {e}")))
        .collect()
}

fn parse_rule(v: &Value) -> Result<Rule, String> {
    let pattern = v
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or("no `pattern`")?;
    let re = RegexBuilder::new(pattern)
        .case_insensitive(v.get("ignore_case").and_then(Value::as_bool) == Some(true))
        .size_limit(1 << 20)
        .build()
        .map_err(|e| e.to_string())?;
    let group = match v.get("group") {
        None | Some(Value::Null) => 0,
        Some(Value::String(name)) => (0..re.captures_len())
            .find(|&i| re.capture_names().nth(i).flatten() == Some(name.as_str()))
            .ok_or(format!("no group `{name}` in the pattern"))?,
        Some(n) => n
            .as_u64()
            .map(|n| n as usize)
            .filter(|&n| n < re.captures_len())
            .ok_or(format!(
                "`group`: a name or 0-{} (groups in the pattern)",
                re.captures_len() - 1
            ))?,
    };
    let color = |k: &str| -> Result<Option<Color>, String> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(c) => Color::parse(c).map(Some).ok_or(format!(
                "`{k}`: \"#rrggbb\", 0-255 or foreground/background/cursor/selection"
            )),
        }
    };
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let rule = Rule {
        re,
        group,
        fg: color("fg")?,
        bg: color("bg")?,
        bold: flag("bold"),
        italic: flag("italic"),
        underline: flag("underline"),
    };
    if rule.fg.is_none() && rule.bg.is_none() && !rule.bold && !rule.italic && !rule.underline {
        return Err("set at least one of fg, bg, bold, italic, underline".into());
    }
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules(v: Value) -> Vec<Rule> {
        parse_rules(Some(&v)).unwrap()
    }

    #[test]
    fn parses_rules_and_reports_errors() {
        let r = rules(json!([
            {"pattern": "ERROR", "fg": "#f00", "bold": true},
            {"pattern": "(?P<k>\\w+)=(\\w+)", "group": "k", "underline": true},
            {"pattern": "a(b)", "group": 1, "bg": 3},
        ]));
        assert_eq!(r[0].fg, Some(Color::Rgb(odango_config::Rgb(255, 0, 0))));
        assert_eq!(r[1].group, 1);
        assert_eq!(r[2].bg, Some(Color::Indexed(3)));
        let err = |v: Value| parse_rules(Some(&v)).unwrap_err();
        assert!(err(json!([{"pattern": "(", "bold": true}])).starts_with("rules[0]: "));
        assert!(err(json!([{"pattern": "a", "group": 1, "bold": true}])).contains("group"));
        assert!(err(json!([{"pattern": "a"}])).contains("at least one"));
        assert!(err(json!([{"fg": "#fff"}])).contains("pattern"));
        assert!(parse_rules(None).unwrap().is_empty());
    }

    #[test]
    fn marks_follow_the_screen_and_the_sets() {
        let palette = Palette::default();
        let mut t = Term::new(20, 3);
        t.advance(b"build: ERROR here\r\nok\r\n");
        let mut m = Marks::default();
        m.set(
            0,
            "e",
            None,
            rules(json!([{"pattern": "ERROR", "fg": "#ff0000"}])),
        )
        .unwrap();
        let found = m.marks(1, &t, &palette);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].start, Point { line: 0, col: 7 });
        assert_eq!(found[0].end, Point { line: 0, col: 11 });
        assert_eq!(found[0].style.fg, Some(odango_config::Rgb(255, 0, 0)));
        // Scrolled by new output: found again at its new line.
        t.advance(b"\r\n");
        let found = m.marks(1, &t, &palette);
        assert_eq!(found[0].start.line, -1);
        // A set for another pane doesn't apply here.
        m.set(
            0,
            "e",
            Some(9),
            rules(json!([{"pattern": "ok", "bold": true}])),
        )
        .unwrap();
        assert!(m.marks(1, &t, &palette).is_empty());
        assert_eq!(m.marks(9, &t, &palette).len(), 1);
        assert!(m.clear(0, None));
        assert!(m.is_empty());
        assert!(m.marks(9, &t, &palette).is_empty());
    }
}
