//! Key bindings: terminal actions on key combinations.
//!
//! ```toml
//! keybindings = "tmux"         # a preset: odango, vim-like, tmux, wezterm, kitty
//!
//! [keys]                       # over the preset
//! "ctrl+shift+t" = "new_tab"
//! "alt+1" = "goto_tab_1"
//! "ctrl+a c" = "new_tab"       # a two-key sequence (prefix, then key)
//! "ctrl+shift+w" = "none"      # unbind: the key goes to the application
//! "ctrl+b g" = "git.lazygit"  # an action of a module (`modules/git`)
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
    /// Close the active tab with all its panes.
    CloseTab,
    /// Focus the next / previous pane of the tab, in order.
    NextPane,
    PrevPane,
    NextTab,
    PrevTab,
    /// 1-based.
    GotoTab(u8),
    /// A module's action (`git.lazygit`), by [`ModuleAction`] id.
    Module(ModuleAction),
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
        ("close_tab", CloseTab, "Close tab"),
        ("next_pane", NextPane, "Next pane"),
        ("prev_pane", PrevPane, "Previous pane"),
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

    pub fn parse(name: &str) -> Option<Self> {
        if let Some(&(_, a, _)) = SIMPLE.iter().find(|(n, ..)| *n == name) {
            return Some(a);
        }
        if let Some(m) = ModuleAction::parse(name) {
            return Some(Action::Module(m));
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

/// A module action name (`module.action`), interned so [`Action`] stays
/// `Copy`. Any well-formed name is accepted: modules are found after the
/// config is read, and a binding to a missing one does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModuleAction(u32);

static MODULE_ACTIONS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

impl ModuleAction {
    /// `module.action` with both parts made of `a-z 0-9 _ -`.
    pub fn parse(name: &str) -> Option<Self> {
        let (module, action) = name.split_once('.')?;
        let ok = crate::modules::valid_name;
        if !ok(module) || !ok(action) {
            return None;
        }
        let mut names = MODULE_ACTIONS.lock().unwrap_or_else(|e| e.into_inner());
        let id = match names.iter().position(|n| n == name) {
            Some(i) => i,
            None => {
                names.push(name.to_owned());
                names.len() - 1
            }
        };
        Some(Self(id as u32))
    }

    /// `module.action`
    pub fn name(self) -> String {
        MODULE_ACTIONS.lock().unwrap_or_else(|e| e.into_inner())[self.0 as usize].clone()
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
        let modified = self.ctrl || self.alt || self.shift || self.logo;
        if !modified && self.key.chars().count() == 1 {
            return f.write_str(&self.key);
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

/// The keybinding presets (`keybindings = "…"`), named after where they
/// come from.
pub const PRESETS: &[&str] = &["odango", "vim-like", "tmux", "wezterm", "kitty"];

#[derive(Clone, Debug, PartialEq)]
pub struct Keybindings {
    bindings: Vec<(KeyCombo, Action)>,
    /// Two-key sequences: a prefix key, then a key (`ctrl+b c`).
    sequences: Vec<(KeyCombo, KeyCombo, Action)>,
}

impl Default for Keybindings {
    fn default() -> Self {
        Self::preset("odango").expect("odango preset")
    }
}

/// Terminal keys (clipboard, fonts, scrollback, search, ...) that the tmux
/// preset keeps next to its prefix keys.
const TERMINAL: &[(&str, Action)] = {
    use Action::*;
    &[
        ("ctrl+shift+c", Copy),
        ("ctrl+shift+v", Paste),
        ("shift+insert", PastePrimary),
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
};

/// odango's own: no prefix, Ctrl+Shift for everything.
const ODANGO: &[(&str, Action)] = {
    use Action::*;
    &[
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
    ]
};

/// Vim-like: Ctrl+Shift for everything, hjkl for focus, Alt for resize.
/// The terminal's own Ctrl+Shift+J/K/L are moved to U/D/O.
const VIM: &[(&str, Action)] = {
    use Action::*;
    &[
        ("ctrl+shift+t", NewTab),
        ("ctrl+shift+q", CloseTab),
        ("ctrl+shift+w", ClosePane),
        ("ctrl+tab", NextTab),
        ("ctrl+shift+tab", PrevTab),
        ("ctrl+pagedown", NextTab),
        ("ctrl+pageup", PrevTab),
        ("ctrl+shift+pageup", MoveTabLeft),
        ("ctrl+shift+pagedown", MoveTabRight),
        // hjkl, plus the arrow keys odango already uses.
        ("ctrl+shift+h", Focus(Dir::Left)),
        ("ctrl+shift+j", Focus(Dir::Down)),
        ("ctrl+shift+k", Focus(Dir::Up)),
        ("ctrl+shift+l", Focus(Dir::Right)),
        ("ctrl+shift+left", Focus(Dir::Left)),
        ("ctrl+shift+right", Focus(Dir::Right)),
        ("ctrl+shift+up", Focus(Dir::Up)),
        ("ctrl+shift+down", Focus(Dir::Down)),
        ("ctrl+shift+alt+h", Resize(Dir::Left)),
        ("ctrl+shift+alt+j", Resize(Dir::Down)),
        ("ctrl+shift+alt+k", Resize(Dir::Up)),
        ("ctrl+shift+alt+l", Resize(Dir::Right)),
        ("ctrl+shift+alt+left", Resize(Dir::Left)),
        ("ctrl+shift+alt+right", Resize(Dir::Right)),
        ("ctrl+shift+alt+up", Resize(Dir::Up)),
        ("ctrl+shift+alt+down", Resize(Dir::Down)),
        ("ctrl+shift+[", PrevPane),
        ("ctrl+shift+]", NextPane),
        ("ctrl+shift+s", SplitDown),
        ("ctrl+shift+\\", SplitRight),
        ("ctrl+shift+z", ToggleZoom),
        // The terminal actions that gave up j/k/l.
        ("ctrl+shift+u", JumpPromptUp),
        ("ctrl+shift+d", JumpPromptDown),
        ("ctrl+shift+o", OpenUrl),
    ]
};

/// WezTerm's defaults.
const WEZTERM: &[(&str, Action)] = {
    use Action::*;
    &[
        ("ctrl+shift+c", Copy),
        ("ctrl+shift+v", Paste),
        ("shift+insert", PastePrimary),
        ("ctrl+shift+t", NewTab),
        ("ctrl+shift+w", CloseTab),
        ("ctrl+tab", NextTab),
        ("ctrl+shift+tab", PrevTab),
        ("ctrl+pagedown", NextTab),
        ("ctrl+pageup", PrevTab),
        ("ctrl+shift+pageup", MoveTabLeft),
        ("ctrl+shift+pagedown", MoveTabRight),
        // Ctrl+Shift+Alt+% and Ctrl+Shift+Alt+" (by the character, so any
        // keyboard layout works).
        ("ctrl+alt+%", SplitRight),
        ("ctrl+alt+\"", SplitDown),
        ("ctrl+shift+left", Focus(Dir::Left)),
        ("ctrl+shift+right", Focus(Dir::Right)),
        ("ctrl+shift+up", Focus(Dir::Up)),
        ("ctrl+shift+down", Focus(Dir::Down)),
        ("ctrl+shift+alt+left", Resize(Dir::Left)),
        ("ctrl+shift+alt+right", Resize(Dir::Right)),
        ("ctrl+shift+alt+up", Resize(Dir::Up)),
        ("ctrl+shift+alt+down", Resize(Dir::Down)),
        ("ctrl+shift+z", ToggleZoom),
        ("ctrl+=", FontBigger),
        ("ctrl++", FontBigger),
        ("ctrl+-", FontSmaller),
        ("ctrl+0", FontReset),
        ("shift+pageup", ScrollPageUp),
        ("shift+pagedown", ScrollPageDown),
        ("ctrl+shift+f", Search),
        ("ctrl+shift+x", CopyMode),
        ("ctrl+shift+space", QuickSelect),
        ("ctrl+shift+p", CommandPalette),
    ]
};

/// kitty's defaults (kitty_mod = Ctrl+Shift). kitty's windows are panes
/// here; "new window" splits to the right and "next layout" zooms.
const KITTY: &[(&str, Action)] = {
    use Action::*;
    &[
        ("ctrl+shift+c", Copy),
        ("ctrl+shift+v", Paste),
        ("shift+insert", PastePrimary),
        ("ctrl+shift+pageup", ScrollPageUp),
        ("ctrl+shift+pagedown", ScrollPageDown),
        ("ctrl+shift+home", ScrollToTop),
        ("ctrl+shift+end", ScrollToBottom),
        ("ctrl+shift+z", JumpPromptUp),
        ("ctrl+shift+x", JumpPromptDown),
        ("ctrl+shift+g", CopyLastOutput),
        ("ctrl+shift+h", Search),
        ("ctrl+shift+enter", SplitRight),
        ("ctrl+shift+w", ClosePane),
        ("ctrl+shift+]", NextPane),
        ("ctrl+shift+[", PrevPane),
        ("ctrl+shift+l", ToggleZoom),
        ("ctrl+shift+right", NextTab),
        ("ctrl+shift+left", PrevTab),
        ("ctrl+shift+t", NewTab),
        ("ctrl+shift+q", CloseTab),
        ("ctrl+shift+.", MoveTabRight),
        ("ctrl+shift+,", MoveTabLeft),
        ("ctrl+shift+=", FontBigger),
        ("ctrl+shift++", FontBigger),
        ("ctrl+shift+-", FontSmaller),
        ("ctrl+shift+backspace", FontReset),
        ("ctrl+shift+e", OpenUrl),
        ("ctrl+shift+escape", CommandPalette),
    ]
};

/// tmux's defaults after the prefix (Ctrl+B). Tabs are tmux's windows.
const TMUX: &[(&str, Action)] = {
    use Action::*;
    &[
        ("c", NewTab),
        ("n", NextTab),
        ("p", PrevTab),
        ("&", CloseTab),
        ("%", SplitRight),
        ("\"", SplitDown),
        ("left", Focus(Dir::Left)),
        ("right", Focus(Dir::Right)),
        ("up", Focus(Dir::Up)),
        ("down", Focus(Dir::Down)),
        ("ctrl+left", Resize(Dir::Left)),
        ("ctrl+right", Resize(Dir::Right)),
        ("ctrl+up", Resize(Dir::Up)),
        ("ctrl+down", Resize(Dir::Down)),
        ("alt+left", Resize(Dir::Left)),
        ("alt+right", Resize(Dir::Right)),
        ("alt+up", Resize(Dir::Up)),
        ("alt+down", Resize(Dir::Down)),
        ("z", ToggleZoom),
        ("x", ClosePane),
        ("o", NextPane),
        (";", PrevPane),
        ("[", CopyMode),
        ("]", Paste),
        ("pageup", ScrollPageUp),
        ("f", Search),
        (":", CommandPalette),
        ("?", CommandPalette),
    ]
};

/// kitty's hints (`ctrl+shift+p` then a kind).
const KITTY_HINTS: &[&str] = &["f", "h", "w", "l", "n"];

impl Keybindings {
    pub fn preset(name: &str) -> Option<Self> {
        let key = |k: &str| KeyCombo::parse(k).unwrap_or_else(|| panic!("{k}"));
        let list = |l: &[(&str, Action)]| l.iter().map(|&(k, a)| (key(k), a)).collect::<Vec<_>>();
        let mut b = Self {
            bindings: Vec::new(),
            sequences: Vec::new(),
        };
        match name {
            "odango" => {
                b.bindings = list(TERMINAL);
                b.bindings.extend(list(ODANGO));
                for n in 1..=9u8 {
                    b.bindings
                        .push((key(&format!("ctrl+shift+{n}")), Action::GotoTab(n)));
                }
            }
            "vim-like" => {
                b.bindings = list(TERMINAL);
                // hjkl take over the terminal's J/K/L actions; U/D/O keep
                // those actions available.
                let freed = [
                    key("ctrl+shift+j"),
                    key("ctrl+shift+k"),
                    key("ctrl+shift+l"),
                ];
                b.bindings.retain(|(k, _)| !freed.contains(k));
                b.bindings.extend(list(VIM));
                for n in 1..=9u8 {
                    b.bindings
                        .push((key(&format!("ctrl+shift+{n}")), Action::GotoTab(n)));
                }
            }
            "wezterm" => {
                b.bindings = list(WEZTERM);
                for n in 1..=9u8 {
                    b.bindings
                        .push((key(&format!("ctrl+shift+{n}")), Action::GotoTab(n)));
                    b.bindings
                        .push((key(&format!("super+{n}")), Action::GotoTab(n)));
                }
            }
            "kitty" => {
                b.bindings = list(KITTY);
                let prefix = key("ctrl+shift+p");
                for k in KITTY_HINTS {
                    b.sequences
                        .push((prefix.clone(), key(k), Action::QuickSelect));
                }
            }
            "tmux" => {
                b.bindings = list(TERMINAL);
                let prefix = key("ctrl+b");
                for (k, a) in list(TMUX) {
                    b.sequences.push((prefix.clone(), k, a));
                }
                // Windows are numbered from 0 in tmux.
                for n in 0..=8u8 {
                    b.sequences
                        .push((prefix.clone(), key(&n.to_string()), Action::GotoTab(n + 1)));
                }
            }
            _ => return None,
        }
        Some(b)
    }

    /// The first key bound to `action`.
    pub fn key_for(&self, action: Action) -> Option<&KeyCombo> {
        self.bindings
            .iter()
            .find(|&&(_, a)| a == action)
            .map(|(k, _)| k)
    }

    /// How to type `action`: `Ctrl+Shift+T`, or `Ctrl+B %` for a sequence.
    pub fn key_label(&self, action: Action) -> Option<String> {
        if let Some(k) = self.key_for(action) {
            return Some(k.to_string());
        }
        self.sequences
            .iter()
            .find(|&&(_, _, a)| a == action)
            .map(|(p, k, _)| format!("{p} {k}"))
    }

    pub fn lookup(&self, combo: &KeyCombo) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(k, _)| k == combo)
            .map(|&(_, a)| a)
    }

    /// Whether `combo` starts a sequence.
    pub fn is_prefix(&self, combo: &KeyCombo) -> bool {
        self.sequences.iter().any(|(p, ..)| p == combo)
    }

    /// The action of `prefix` then `combo`.
    pub fn lookup_sequence(&self, prefix: &KeyCombo, combo: &KeyCombo) -> Option<Action> {
        self.sequences
            .iter()
            .find(|(p, k, _)| p == prefix && k == combo)
            .map(|&(_, _, a)| a)
    }

    /// Apply a `[keys]` table over the preset.
    pub(crate) fn parse(&mut self, t: &toml::Table, w: &mut Vec<String>) {
        for (spec, value) in t {
            let mut parts = spec.split_whitespace();
            let first = parts.next().and_then(KeyCombo::parse);
            let second = parts.next().map(KeyCombo::parse);
            let (Some(combo), None) = (first.clone(), parts.next()) else {
                w.push(format!("keys: cannot read key `{spec}`"));
                continue;
            };
            let second = match second {
                None => None,
                Some(Some(k)) => Some(k),
                Some(None) => {
                    w.push(format!("keys: cannot read key `{spec}`"));
                    continue;
                }
            };
            let Some(name) = value.as_str() else {
                w.push(format!("keys.\"{spec}\" must be an action name"));
                continue;
            };
            let action = match name {
                "none" => None,
                _ => match Action::parse(name) {
                    Some(a) => Some(a),
                    None => {
                        w.push(format!("keys.\"{spec}\": unknown action `{name}`"));
                        continue;
                    }
                },
            };
            match second {
                Some(key) => {
                    self.sequences
                        .retain(|(p, k, _)| !(*p == combo && *k == key));
                    if let Some(a) = action {
                        self.sequences.push((combo, key, a));
                    }
                }
                None => {
                    // A key of its own is no longer a prefix (`"ctrl+b" =
                    // "none"` gives Ctrl+B back to the application).
                    self.bindings.retain(|(k, _)| *k != combo);
                    self.sequences.retain(|(p, ..)| *p != combo);
                    if let Some(a) = action {
                        self.bindings.push((combo, a));
                    }
                }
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
    fn module_actions() {
        let a = Action::parse("git.lazygit").unwrap();
        assert_eq!(Action::parse("git.lazygit"), Some(a));
        assert_ne!(Action::parse("git.status"), Some(a));
        let Action::Module(m) = a else { panic!() };
        assert_eq!(m.name(), "git.lazygit");
        assert_eq!(Action::parse("git."), None);
        assert_eq!(Action::parse("Git.x"), None);
        assert_eq!(Action::parse("a.b.c"), None);
    }

    #[test]
    fn presets() {
        let key = |k: &str| KeyCombo::parse(k).unwrap();
        for name in PRESETS {
            let k = Keybindings::preset(name).unwrap();
            assert!(k.key_label(Action::NewTab).is_some(), "{name}");
            assert!(k.key_label(Action::SplitRight).is_some(), "{name}");
            assert_eq!(k.lookup(&key("ctrl+shift+c")), Some(Action::Copy), "{name}");
        }
        assert!(Keybindings::preset("emacs").is_none());
        let tmux = Keybindings::preset("tmux").unwrap();
        let b = key("ctrl+b");
        assert!(tmux.is_prefix(&b));
        assert_eq!(tmux.lookup(&b), None);
        assert_eq!(
            tmux.lookup_sequence(&b, &key("%")),
            Some(Action::SplitRight)
        );
        assert_eq!(
            tmux.lookup_sequence(&b, &key("\"")),
            Some(Action::SplitDown)
        );
        assert_eq!(
            tmux.lookup_sequence(&b, &key("0")),
            Some(Action::GotoTab(1))
        );
        assert_eq!(tmux.key_label(Action::NewTab).as_deref(), Some("Ctrl+B c"));
        let wez = Keybindings::preset("wezterm").unwrap();
        assert_eq!(wez.lookup(&key("ctrl+alt+%")), Some(Action::SplitRight));
        assert_eq!(wez.lookup(&key("ctrl+shift+w")), Some(Action::CloseTab));
        let kitty = Keybindings::preset("kitty").unwrap();
        assert_eq!(
            kitty.lookup(&key("ctrl+shift+enter")),
            Some(Action::SplitRight)
        );
        assert_eq!(kitty.lookup(&key("ctrl+shift+]")), Some(Action::NextPane));
        assert_eq!(
            kitty.lookup_sequence(&key("ctrl+shift+p"), &key("f")),
            Some(Action::QuickSelect)
        );
        let vim = Keybindings::preset("vim-like").unwrap();
        assert_eq!(
            vim.lookup(&key("ctrl+shift+h")),
            Some(Action::Focus(Dir::Left))
        );
        assert_eq!(
            vim.lookup(&key("ctrl+shift+j")),
            Some(Action::Focus(Dir::Down))
        );
        assert_eq!(
            vim.lookup(&key("ctrl+shift+k")),
            Some(Action::Focus(Dir::Up))
        );
        assert_eq!(
            vim.lookup(&key("ctrl+shift+l")),
            Some(Action::Focus(Dir::Right))
        );
        assert_eq!(
            vim.lookup(&key("ctrl+shift+alt+l")),
            Some(Action::Resize(Dir::Right))
        );
        assert_eq!(vim.lookup(&key("ctrl+shift+s")), Some(Action::SplitDown));
        assert_eq!(vim.lookup(&key("ctrl+shift+\\")), Some(Action::SplitRight));
        assert_eq!(vim.lookup(&key("ctrl+shift+u")), Some(Action::JumpPromptUp));
        assert_eq!(vim.lookup(&key("ctrl+shift+o")), Some(Action::OpenUrl));
        assert_eq!(vim.lookup(&key("ctrl+shift+c")), Some(Action::Copy));
    }

    #[test]
    fn keys_table_edits_sequences() {
        let mut k = Keybindings::preset("tmux").unwrap();
        let mut w = Vec::new();
        let t: toml::Table = r#"
            "ctrl+a c" = "new_tab"
            "ctrl+b x" = "none"
            "ctrl+a  %  extra" = "new_tab"
        "#
        .parse()
        .unwrap();
        k.parse(&t, &mut w);
        assert_eq!(w.len(), 1, "{w:?}");
        let key = |s: &str| KeyCombo::parse(s).unwrap();
        assert_eq!(
            k.lookup_sequence(&key("ctrl+a"), &key("c")),
            Some(Action::NewTab)
        );
        assert_eq!(k.lookup_sequence(&key("ctrl+b"), &key("x")), None);
        assert!(k.is_prefix(&key("ctrl+b")));
        // A key of its own stops being a prefix.
        let t: toml::Table = r#""ctrl+b" = "none""#.parse().unwrap();
        k.parse(&t, &mut w);
        assert!(!k.is_prefix(&key("ctrl+b")));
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
