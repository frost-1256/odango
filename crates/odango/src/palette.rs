//! Command palette: every action by name, narrowed down by typing.

use odango_config::keys::{Action, Keybindings};

/// What an entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Action(Action),
    /// Switch to this color theme (previewed while selected).
    Theme(String),
}

pub struct Entry {
    pub command: Command,
    pub title: String,
    /// Config name (`split_right`), matched too.
    name: String,
    /// The key bound to it, for display (`Ctrl+Shift+E`).
    pub key: Option<String>,
}

pub struct Palette {
    pub query: String,
    /// Index into [`Palette::matches`].
    pub selected: usize,
    entries: Vec<Entry>,
}

/// Rows of results shown at once.
pub const VISIBLE: usize = 10;

impl Palette {
    /// Every action, then the modules' (`(git.lazygit, title)`), then every
    /// theme in `themes`.
    pub fn new(keys: &Keybindings, modules: Vec<(String, String)>, themes: Vec<String>) -> Self {
        let mut entries: Vec<Entry> = Action::all()
            .into_iter()
            .filter(|(_, a, _)| *a != Action::CommandPalette)
            .map(|(name, action, title)| Entry {
                key: keys.key_label(action),
                command: Command::Action(action),
                title,
                name,
            })
            .collect();
        entries.extend(modules.into_iter().filter_map(|(name, title)| {
            let action = Action::parse(&name)?;
            Some(Entry {
                key: keys.key_label(action),
                command: Command::Action(action),
                title,
                name,
            })
        }));
        entries.extend(themes.into_iter().map(|theme| Entry {
            title: format!("Theme: {theme}"),
            name: format!("theme {theme}"),
            key: None,
            command: Command::Theme(theme),
        }));
        Self {
            query: String::new(),
            selected: 0,
            entries,
        }
    }

    /// Entries matching the query, best first (all of them, in order, for
    /// an empty query).
    pub fn matches(&self) -> Vec<&Entry> {
        let mut scored: Vec<(i32, usize, &Entry)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let s = score(&self.query, &e.title).max(score(&self.query, &e.name));
                s.map(|s| (s, i, e))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, e)| e).collect()
    }

    pub fn move_selection(&mut self, delta: isize) {
        let n = self.matches().len();
        if n > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(n as isize) as usize;
        }
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected = 0;
    }

    pub fn chosen(&self) -> Option<Command> {
        self.matches().get(self.selected).map(|e| e.command.clone())
    }

    /// The theme under the selection, if it is one (to preview it).
    pub fn chosen_theme(&self) -> Option<String> {
        match self.chosen()? {
            Command::Theme(name) => Some(name),
            Command::Action(_) => None,
        }
    }

    /// The first visible row, so the selection stays in view.
    pub fn scroll(&self) -> usize {
        self.selected.saturating_sub(VISIBLE - 1)
    }
}

/// Fuzzy match: the query's characters appear in `text` in order (ignoring
/// case). Higher is better: consecutive characters and word starts score.
fn score(query: &str, text: &str) -> Option<i32> {
    if query.trim().is_empty() {
        return Some(0);
    }
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
    for q in query.chars().flat_map(char::to_lowercase) {
        if q == ' ' {
            continue;
        }
        let i = pos + text[pos..].iter().position(|&c| c == q)?;
        score += 1;
        if prev.is_some_and(|p| p + 1 == i) {
            score += 5;
        }
        if i == 0 || matches!(text[i - 1], ' ' | '_') {
            score += 8;
        }
        prev = Some(i);
        pos = i + 1;
    }
    // Shorter titles first among equals.
    Some(score * 64 - text.len() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_order() {
        let themes = vec!["nord".to_owned(), "gruvbox-dark".to_owned()];
        let mut p = Palette::new(&Keybindings::default(), Vec::new(), themes);
        let action = |a| Some(Command::Action(a));
        assert_eq!(p.matches().len(), Action::all().len() - 1 + 2);
        assert_eq!(p.chosen(), action(Action::Copy));
        p.set_query("split r".into());
        assert_eq!(p.chosen(), action(Action::SplitRight));
        p.set_query("nt".into());
        assert_eq!(p.chosen(), action(Action::NewTab));
        p.set_query("srch".into());
        assert_eq!(p.chosen(), action(Action::Search));
        p.set_query("nord".into());
        assert_eq!(p.chosen_theme().as_deref(), Some("nord"));
        p.set_query("zzzz".into());
        assert_eq!(p.chosen(), None);
        p.set_query("tab".into());
        let n = p.matches().len();
        p.move_selection(-1);
        assert_eq!(p.selected, n - 1);
        let e = &p.matches()[0];
        assert!(e.key.is_some());
    }
}
