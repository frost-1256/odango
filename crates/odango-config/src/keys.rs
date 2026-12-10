//! Key bindings: terminal actions on key combinations.
//!
//! ```toml
//! [keys]
//! "ctrl+shift+t" = "new_tab"
//! "alt+1" = "goto_tab_1"
//! "ctrl+shift+w" = "none"      # unbind: the key goes to the application
//! ```
//!
//! Keys are named after the key without modifiers: `ctrl+shift+1`, not
//! `ctrl+!`. Named keys: `tab`, `enter`, `escape`, `backspace`, `insert`,
//! `delete`, `home`, `end`, `pageup`, `pagedown`, `left`, `right`, `up`,
//! `down`, `space`, `f1`..`f24`.

/// Something the terminal does instead of sending the key to the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Paste,
    PastePrimary,
    NewTab,
    /// Close the active pane (and its tab when it was the last one).
    ClosePane,
    NextTab,
    PrevTab,
    /// 1-based.
    GotoTab(u8),
    MoveTabLeft,
    MoveTabRight,
    SplitRight,
    SplitDown,
    Focus(Dir),
    Resize(Dir),
    ToggleZoom,
    FontBigger,
    FontSmaller,
    FontReset,
    ScrollPageUp,
    ScrollPageDown,
    ScrollToTop,
    ScrollToBottom,
    /// Scroll to the previous / next shell prompt (shell integration).
    JumpPromptUp,
    JumpPromptDown,
    /// Select and copy the last command's output (shell integration).
    CopyLastOutput,
    /// Search the scrollback.
    Search,
    /// Run any action by name.
    CommandPalette,
    /// Label URLs, paths, hashes on screen; a label copies one.
    QuickSelect,
    /// Label the URLs on screen; a label opens one.
    OpenUrl,
    /// Move over the text with vi keys and select / copy it.
    CopyMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Actions without a parameter: config name, action, title.
const SIMPLE: &[(&str, Action, &str)] = {
    use Action::*;
    &[
        ("copy", Copy, "Copy"),
        ("paste", Paste, "Paste"),
        ("paste_primary", PastePrimary, "Paste primary selection"),
        ("new_tab", NewTab, "New tab"),
        ("close_pane", ClosePane, "Close pane"),
        ("next_tab", NextTab, "Next tab"),
        ("prev_tab", PrevTab, "Previous tab"),
        ("move_tab_left", MoveTabLeft, "Move tab left"),
        ("move_tab_right", MoveTabRight, "Move tab right"),
        ("split_right", SplitRight, "Split right"),
        ("split_down", SplitDown, "Split down"),
        ("toggle_zoom", ToggleZoom, "Zoom pane"),
        ("font_bigger", FontBigger, "Font bigger"),
        ("font_smaller", FontSmaller, "Font smaller"),
        ("font_reset", FontReset, "Font reset"),
        ("scroll_page_up", ScrollPageUp, "Scroll half a page up"),
        (
            "scroll_page_down",
            ScrollPageDown,
            "Scroll half a page down",
        ),
        ("scroll_to_top", ScrollToTop, "Scroll to top"),
        ("scroll_to_bottom", ScrollToBottom, "Scroll to bottom"),
        ("jump_prompt_up", JumpPromptUp, "Jump to previous prompt"),
        ("jump_prompt_down", JumpPromptDown, "Jump to next prompt"),
        (
            "copy_last_output",
            CopyLastOutput,
            "Copy last command output",
        ),
        ("search", Search, "Search scrollback"),
        ("command_palette", CommandPalette, "Command palette"),
        ("quick_select", QuickSelect, "Quick select (copy)"),
        ("open_url", OpenUrl, "Open URL on screen"),
        ("copy_mode", CopyMode, "Copy mode (vi keys)"),
    ]
};

impl Action {
    /// Every action: config name, action and a title (command palette).
    pub fn all() -> Vec<(String, Action, String)> {
        let mut out: Vec<_> = SIMPLE
            .iter()
            .map(|&(n, a, t)| (n.to_owned(), a, t.to_owned()))
            .collect();
        for (d, dir, title) in [
            ("left", Dir::Left, "left"),
            ("right", Dir::Right, "right"),
            ("up", Dir::Up, "up"),
            ("down", Dir::Down, "down"),
        ] {
            out.push((
                format!("focus_{d}"),
                Action::Focus(dir),
                format!("Focus pane {title}"),
            ));
            out.push((
                format!("resize_{d}"),
                Action::Resize(dir),
                format!("Resize pane {title}"),
            ));
        }
        for n in 1..=9u8 {
            out.push((
                format!("goto_tab_{n}"),
                Action::GotoTab(n),
                format!("Go to tab {n}"),
            ));
        }
        out
    }

    fn parse(name: &str) -> Option<Self> {
        if let Some(&(_, a, _)) = SIMPLE.iter().find(|(n, ..)| *n == name) {
            return Some(a);
        }
        if let Some(n) = name.strip_prefix("goto_tab_") {
            return n
                .parse()
                .ok()
                .filter(|n| (1..=99).contains(n))
                .map(Action::GotoTab);
        }
        let dir = |d: &str| match d {
            "left" => Some(Dir::Left),
            "right" => Some(Dir::Right),
            "up" => Some(Dir::Up),
            "down" => Some(Dir::Down),
            _ => None,
        };
        if let Some(d) = name.strip_prefix("focus_") {
            return dir(d).map(Action::Focus);
        }
        if let Some(d) = name.strip_prefix("resize_") {
            return dir(d).map(Action::Resize);
        }
        None
    }
}

/// A key with modifiers, as written in the config (`ctrl+shift+t`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
    /// Lowercase character (`t`, `1`, `=`) or key name (`tab`, `pageup`).
    pub key: String,
}

impl std::fmt::Display for KeyCombo {
    /// `Ctrl+Shift+T`
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.logo, "Super+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        let mut chars = self.key.chars();
        match chars.next() {
            Some(c) => write!(f, "{}{}", c.to_uppercase(), chars.as_str()),
            None => Ok(()),
        }
    }
}

impl KeyCombo {
    pub fn parse(spec: &str) -> Option<Self> {
        let mut combo = KeyCombo {
            ctrl: false,
            shift: false,
            alt: false,
            logo: false,
            key: String::new(),
        };
        let spec = spec.trim().to_lowercase();
        // `ctrl++` binds the plus key.
        let (mods, key) = match spec.strip_suffix("++") {
            Some(m) => (m, "+"),
            None => spec.rsplit_once('+').unwrap_or(("", spec.as_str())),
        };
        for m in mods.split('+').filter(|m| !m.is_empty()) {
            match m {
                "ctrl" | "control" => combo.ctrl = true,
                "shift" => combo.shift = true,
                "alt" | "meta" => combo.alt = true,
                "super" | "logo" | "cmd" => combo.logo = true,
                _ => return None,
            }
        }
        let key = match key {
            "" => return None,
            "plus" => "+",
            "minus" => "-",
            "equal" => "=",
            "esc" => "escape",
            "return" => "enter",
            "pgup" => "pageup",
            "pgdn" => "pagedown",
            k => k,
        };
        // A single character, or a known name.
        let named = [
            "tab",
            "enter",
            "escape",
            "backspace",
            "insert",
            "delete",
            "home",
            "end",
            "pageup",
            "pagedown",
            "left",
            "right",
            "up",
            "down",
            "space",
        ];
        let is_f = key
            .strip_prefix('f')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=24).contains(&n));
        if key.chars().count() != 1 && !named.contains(&key) && !is_f {
            return None;
        }
        combo.key = key.to_owned();
        Some(combo)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Keybindings {
    bindings: Vec<(KeyCombo, Action)>,
}

impl Default for Keybindings {
    fn default() -> Self {
        use Action::*;
        let mut b = vec![
            ("ctrl+shift+c", Copy),
            ("ctrl+shift+v", Paste),
            ("shift+insert", PastePrimary),
            ("ctrl+shift+t", NewTab),
            ("ctrl+shift+w", ClosePane),
            ("ctrl+tab", NextTab),
            ("ctrl+shift+tab", PrevTab),
            ("ctrl+pagedown", NextTab),
            ("ctrl+pageup", PrevTab),
            ("ctrl+shift+pageup", MoveTabLeft),
            ("ctrl+shift+pagedown", MoveTabRight),
            ("ctrl+shift+e", SplitRight),
            ("ctrl+shift+o", SplitDown),
            ("ctrl+shift+z", ToggleZoom),
            ("ctrl+shift+left", Focus(Dir::Left)),
            ("ctrl+shift+right", Focus(Dir::Right)),
            ("ctrl+shift+up", Focus(Dir::Up)),
            ("ctrl+shift+down", Focus(Dir::Down)),
            ("ctrl+shift+alt+left", Resize(Dir::Left)),
            ("ctrl+shift+alt+right", Resize(Dir::Right)),
            ("ctrl+shift+alt+up", Resize(Dir::Up)),
            ("ctrl+shift+alt+down", Resize(Dir::Down)),
            ("ctrl+=", FontBigger),
            ("ctrl++", FontBigger),
            ("ctrl+-", FontSmaller),
            ("ctrl+0", FontReset),
            ("shift+pageup", ScrollPageUp),
            ("shift+pagedown", ScrollPageDown),
            ("shift+home", ScrollToTop),
            ("shift+end", ScrollToBottom),
            ("ctrl+shift+k", JumpPromptUp),
            ("ctrl+shift+j", JumpPromptDown),
            ("ctrl+shift+g", CopyLastOutput),
            ("ctrl+shift+f", Search),
            ("ctrl+shift+p", CommandPalette),
            ("ctrl+shift+space", QuickSelect),
            ("ctrl+shift+l", OpenUrl),
            ("ctrl+shift+x", CopyMode),
        ]
        .into_iter()
        .map(|(k, a)| (KeyCombo::parse(k).expect(k), a))
        .collect::<Vec<_>>();
        for n in 1..=9u8 {
            let key = KeyCombo::parse(&format!("ctrl+shift+{n}")).unwrap();
            b.push((key, GotoTab(n)));
        }
        Self { bindings: b }
    }
}

impl Keybindings {
    /// The first key bound to `action`.
    pub fn key_for(&self, action: Action) -> Option<&KeyCombo> {
        self.bindings
            .iter()
            .find(|&&(_, a)| a == action)
            .map(|(k, _)| k)
    }

    pub fn lookup(&self, combo: &KeyCombo) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(k, _)| k == combo)
            .map(|&(_, a)| a)
    }

    /// Apply a `[keys]` table over the defaults.
    pub(crate) fn parse(&mut self, t: &toml::Table, w: &mut Vec<String>) {
        for (spec, value) in t {
            let Some(combo) = KeyCombo::parse(spec) else {
                w.push(format!("keys: cannot read key `{spec}`"));
                continue;
            };
            let Some(name) = value.as_str() else {
                w.push(format!("keys.\"{spec}\" must be an action name"));
                continue;
            };
            self.bindings.retain(|(k, _)| *k != combo);
            if name == "none" {
                continue;
            }
            match Action::parse(name) {
                Some(action) => self.bindings.push((combo, action)),
                None => w.push(format!("keys.\"{spec}\": unknown action `{name}`")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_round_trips() {
        for (name, action, title) in Action::all() {
            assert_eq!(Action::parse(&name), Some(action), "{name}");
            assert!(!title.is_empty());
        }
        let k = Keybindings::default();
        assert_eq!(
            k.key_for(Action::NewTab).unwrap().to_string(),
            "Ctrl+Shift+T"
        );
        assert_eq!(k.key_for(Action::NextTab).unwrap().to_string(), "Ctrl+Tab");
    }

    #[test]
    fn parse_combos() {
        let c = KeyCombo::parse("Ctrl+Shift+T").unwrap();
        assert!(c.ctrl && c.shift && !c.alt && !c.logo);
        assert_eq!(c.key, "t");
        assert_eq!(KeyCombo::parse("ctrl++").unwrap().key, "+");
        assert_eq!(KeyCombo::parse("ctrl+plus").unwrap().key, "+");
        assert_eq!(KeyCombo::parse("alt+PgUp").unwrap().key, "pageup");
        assert_eq!(KeyCombo::parse("f12").unwrap().key, "f12");
        assert!(KeyCombo::parse("ctrl+banana").is_none());
        assert!(KeyCombo::parse("hyper+t").is_none());
    }

    #[test]
    fn overrides_and_unbinding() {
        let mut k = Keybindings::default();
        let t: toml::Table = r#"
            "ctrl+shift+t" = "none"
            "alt+1" = "goto_tab_1"
            "alt+h" = "focus_left"
            "alt+x" = "explode"
        "#
        .parse()
        .unwrap();
        let mut w = Vec::new();
        k.parse(&t, &mut w);
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(k.lookup(&KeyCombo::parse("ctrl+shift+t").unwrap()), None);
        assert_eq!(
            k.lookup(&KeyCombo::parse("alt+1").unwrap()),
            Some(Action::GotoTab(1))
        );
        assert_eq!(
            k.lookup(&KeyCombo::parse("alt+h").unwrap()),
            Some(Action::Focus(Dir::Left))
        );
        assert_eq!(
            k.lookup(&KeyCombo::parse("ctrl+shift+3").unwrap()),
            Some(Action::GotoTab(3))
        );
    }
}
