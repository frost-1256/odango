//! `odango settings`: a full-screen editor for `config.toml`.
//!
//! Write settings without remembering TOML key names: arrows change values,
//! Enter edits text, `s` saves. The file is edited in place with comments and
//! unlisted keys kept, and running odango windows hot-reload it, so the
//! settings screen can be used as a live control panel (run it in a pane).
//!
//! Keys: `↑`/`↓` or `j`/`k` move, `←`/`→` or `h`/`l` change, Space toggles,
//! Enter edits text / cycles the theme, PgUp/PgDn page, Home/End jump,
//! `s` saves, `r` reloads from disk, `?` help, `q` quits.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use odango_config::edit::SettingsEditor;
use odango_config::{Config, Palette, Rgb, theme, theme_names};
use unicode_width::UnicodeWidthStr;

use crate::rawterm::{RawMode, term_size};

/// How long a lone `ESC` waits for the rest of an escape sequence.
const ESC_TIMEOUT: Duration = Duration::from_millis(40);

pub fn run() -> Result<(), Box<dyn Error>> {
    let path = Config::path().ok_or("no config path (is $HOME set?)")?;
    // The editor is opened once to report a syntax error before switching to
    // the alternate screen, and to learn the theme name; saves re-open it so
    // edits made elsewhere while this screen was open are kept.
    let editor = SettingsEditor::open(path.clone())?;
    let config = match std::fs::read_to_string(&path) {
        Ok(text) => {
            Config::parse(&text)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(format!("{}: {e}", path.display()).into()),
    };
    let mut app = App::new(path, &editor, config);

    let raw = RawMode::enter()?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("odango-settings-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            return;
                        }
                    }
                }
            }
        })?;

    app.size = term_size();
    app.draw()?;
    let mut input = Vec::new();
    let mut last_input = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(bytes) => {
                input.extend_from_slice(&bytes);
                last_input = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {
                if input.first() == Some(&0x1b) && last_input.elapsed() >= ESC_TIMEOUT {
                    // A lone ESC (or an escape sequence this screen does not
                    // know): treat it as ESC and drop the rest.
                    input.clear();
                    if !app.key(Key::Esc)? {
                        break;
                    }
                    app.draw()?;
                    continue;
                }
                let size = term_size();
                if size != app.size {
                    app.size = size;
                    app.draw()?;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let keys = parse_keys(&mut input);
        let mut quit = false;
        for key in keys {
            if !app.key(key)? {
                quit = true;
                break;
            }
        }
        if quit {
            break;
        }
        app.draw()?;
    }
    drop(raw);
    Ok(())
}

// ---------------------------------------------------------------- model

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Bool,
    Float {
        step: f32,
        min: f32,
        max: f32,
    },
    Integer {
        step: i64,
        min: i64,
        max: i64,
    },
    Text,
    /// Comma separated list of strings (`font_features`).
    Features,
    Theme,
}

#[derive(Clone, PartialEq, Debug)]
enum Value {
    Bool(bool),
    Float(f32),
    Integer(i64),
    Text(String),
    Features(Vec<String>),
    /// `None` = no `theme` key (default palette plus `[colors]`).
    Theme(Option<String>),
}

struct Row {
    section: &'static str,
    key: &'static str,
    label: &'static str,
    kind: Kind,
    value: Value,
    original: Value,
}

struct Edit {
    row: usize,
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
}

#[derive(Clone, Copy)]
enum Msg {
    Info,
    Good,
    Bad,
}

struct App {
    path: PathBuf,
    rows: Vec<Row>,
    selected: usize,
    /// First visible entry line.
    scroll: usize,
    size: (u16, u16),
    /// Palette from the file (with `[colors]` overrides), for the "custom"
    /// theme and theme pairs.
    base: Palette,
    /// `theme = { dark = …, light = … }`: leave the pair alone.
    theme_locked: bool,
    editing: Option<Edit>,
    help: bool,
    message: Option<(String, Msg)>,
    quit_confirm: bool,
    reload_confirm: bool,
}

impl App {
    fn new(path: PathBuf, editor: &SettingsEditor, config: Config) -> Self {
        let theme_locked = config.schemes.is_some();
        let theme_name = if theme_locked {
            None
        } else {
            editor.theme().map(str::to_owned)
        };
        let rows = vec![
            Row {
                section: "Appearance",
                key: "theme",
                label: "theme",
                kind: Kind::Theme,
                value: Value::Theme(theme_name.clone()),
                original: Value::Theme(theme_name),
            },
            Row {
                section: "Appearance",
                key: "font_family",
                label: "font_family",
                kind: Kind::Text,
                value: Value::Text(config.font_family.clone()),
                original: Value::Text(config.font_family.clone()),
            },
            Row {
                section: "Appearance",
                key: "font_features",
                label: "font_features",
                kind: Kind::Features,
                value: Value::Features(config.font_features.clone()),
                original: Value::Features(config.font_features.clone()),
            },
            Row {
                section: "Appearance",
                key: "font_size",
                label: "font_size",
                kind: Kind::Float {
                    step: 1.0,
                    min: 4.0,
                    max: 200.0,
                },
                value: Value::Float(config.font_size),
                original: Value::Float(config.font_size),
            },
            Row {
                section: "Appearance",
                key: "padding",
                label: "padding",
                kind: Kind::Float {
                    step: 1.0,
                    min: 0.0,
                    max: 200.0,
                },
                value: Value::Float(config.padding),
                original: Value::Float(config.padding),
            },
            Row {
                section: "Appearance",
                key: "background_opacity",
                label: "background_opacity",
                kind: Kind::Float {
                    step: 0.05,
                    min: 0.0,
                    max: 1.0,
                },
                value: Value::Float(config.background_opacity),
                original: Value::Float(config.background_opacity),
            },
            Row {
                section: "Appearance",
                key: "background_blur",
                label: "background_blur",
                kind: Kind::Bool,
                value: Value::Bool(config.background_blur),
                original: Value::Bool(config.background_blur),
            },
            Row {
                section: "Appearance",
                key: "inactive_pane_dim",
                label: "inactive_pane_dim",
                kind: Kind::Float {
                    step: 0.05,
                    min: 0.0,
                    max: 1.0,
                },
                value: Value::Float(config.inactive_pane_dim),
                original: Value::Float(config.inactive_pane_dim),
            },
            Row {
                section: "Appearance",
                key: "animation",
                label: "animation",
                kind: Kind::Bool,
                value: Value::Bool(config.animation),
                original: Value::Bool(config.animation),
            },
            Row {
                section: "Appearance",
                key: "custom_shader",
                label: "custom_shader",
                kind: Kind::Text,
                value: Value::Text(
                    config
                        .custom_shader
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
                original: Value::Text(
                    config
                        .custom_shader
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
            },
            Row {
                section: "Appearance",
                key: "custom_shader_animation",
                label: "custom_shader_animation",
                kind: Kind::Bool,
                value: Value::Bool(config.custom_shader_animation),
                original: Value::Bool(config.custom_shader_animation),
            },
            Row {
                section: "Terminal",
                key: "shell",
                label: "shell",
                kind: Kind::Text,
                value: Value::Text(config.shell.clone().unwrap_or_default()),
                original: Value::Text(config.shell.clone().unwrap_or_default()),
            },
            Row {
                section: "Terminal",
                key: "scroll_lines",
                label: "scroll_lines",
                kind: Kind::Integer {
                    step: 1,
                    min: 1,
                    max: 100,
                },
                value: Value::Integer(config.scroll_lines as i64),
                original: Value::Integer(config.scroll_lines as i64),
            },
            Row {
                section: "Terminal",
                key: "cursor_blink",
                label: "cursor_blink",
                kind: Kind::Bool,
                value: Value::Bool(config.cursor_blink),
                original: Value::Bool(config.cursor_blink),
            },
            Row {
                section: "Terminal",
                key: "confirm_close",
                label: "confirm_close",
                kind: Kind::Bool,
                value: Value::Bool(config.confirm_close),
                original: Value::Bool(config.confirm_close),
            },
            Row {
                section: "Terminal",
                key: "shell_integration",
                label: "shell_integration",
                kind: Kind::Bool,
                value: Value::Bool(config.shell_integration),
                original: Value::Bool(config.shell_integration),
            },
            Row {
                section: "Terminal",
                key: "notify_command_seconds",
                label: "notify_command_seconds",
                kind: Kind::Float {
                    step: 1.0,
                    min: 0.0,
                    max: 86_400.0,
                },
                value: Value::Float(config.notify_command_seconds),
                original: Value::Float(config.notify_command_seconds),
            },
            Row {
                section: "Window",
                key: "dropdown_height",
                label: "dropdown_height",
                kind: Kind::Float {
                    step: 0.05,
                    min: 0.1,
                    max: 1.0,
                },
                value: Value::Float(config.dropdown_height),
                original: Value::Float(config.dropdown_height),
            },
        ];
        Self {
            path,
            rows,
            selected: 0,
            scroll: 0,
            size: (80, 24),
            base: config.palette,
            theme_locked,
            editing: None,
            help: false,
            message: None,
            quit_confirm: false,
            reload_confirm: false,
        }
    }

    fn dirty(&self) -> bool {
        self.rows.iter().any(|r| r.value != r.original)
    }

    fn palette(&self) -> Palette {
        if self.theme_locked {
            return self.base.clone();
        }
        match &self.rows[0].value {
            Value::Theme(Some(name)) => theme(name).unwrap_or_else(|| self.base.clone()),
            _ => self.base.clone(),
        }
    }

    // ------------------------------------------------------------ actions

    /// Handle a key. Returns `false` when the screen should close.
    fn key(&mut self, key: Key) -> Result<bool, Box<dyn Error>> {
        if self.help {
            self.help = false;
            return Ok(true);
        }
        if self.editing.is_some() {
            self.edit_key(key);
            return Ok(true);
        }
        // A message is for the last action; navigating clears it.
        if !matches!(
            key,
            Key::Char('q') | Key::CtrlC | Key::Char('s') | Key::CtrlS
        ) {
            self.message = None;
        }
        if !matches!(
            key,
            Key::Char('q') | Key::CtrlC | Key::Char('r') | Key::Char('s') | Key::CtrlS
        ) {
            self.quit_confirm = false;
            self.reload_confirm = false;
        }
        match key {
            Key::Up | Key::Char('k') => self.move_by(-1),
            Key::Down | Key::Char('j') => self.move_by(1),
            Key::PageUp => self.move_by(-10),
            Key::PageDown => self.move_by(10),
            Key::Home | Key::Char('g') => self.select(0),
            Key::End | Key::Char('G') => self.select(self.rows.len() - 1),
            Key::Tab => self.next_section(1),
            Key::BackTab => self.next_section(-1),
            Key::Left | Key::Char('h') => self.adjust(-1),
            Key::Right | Key::Char('l') => self.adjust(1),
            Key::Char(' ') => self.activate(),
            Key::Enter => self.enter(),
            Key::Char('s') | Key::CtrlS => self.save(),
            Key::Char('r') => self.reload()?,
            Key::Char('?') => self.help = true,
            Key::Esc => {
                self.message = None;
            }
            Key::Char('q') | Key::CtrlC => {
                if self.dirty() && !self.quit_confirm {
                    self.quit_confirm = true;
                    self.message = Some((
                        "Unsaved changes: q again to quit, s to save.".into(),
                        Msg::Bad,
                    ));
                } else {
                    return Ok(false);
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len() - 1);
    }

    fn move_by(&mut self, delta: isize) {
        let next = self.selected as isize + delta;
        self.select(next.clamp(0, self.rows.len() as isize - 1) as usize);
    }

    fn next_section(&mut self, dir: isize) {
        let section = self.rows[self.selected].section;
        let mut i = self.selected as isize;
        loop {
            i += dir;
            if i < 0 || i >= self.rows.len() as isize {
                return;
            }
            if self.rows[i as usize].section != section {
                self.select(i as usize);
                return;
            }
        }
    }

    fn activate(&mut self) {
        match &self.rows[self.selected].kind {
            Kind::Bool => self.adjust(1),
            Kind::Text | Kind::Features => self.start_edit(),
            Kind::Theme => self.adjust(1),
            Kind::Float { .. } | Kind::Integer { .. } => {}
        }
    }

    fn enter(&mut self) {
        match &self.rows[self.selected].kind {
            Kind::Text | Kind::Features => self.start_edit(),
            _ => self.activate(),
        }
    }

    fn adjust(&mut self, dir: i32) {
        let i = self.selected;
        let kind = self.rows[i].kind;
        match (&kind, &mut self.rows[i].value) {
            (Kind::Bool, Value::Bool(v)) => *v = !*v,
            (Kind::Float { step, min, max }, Value::Float(v)) => {
                let n = *v + *step * dir as f32;
                *v = ((n * 1000.0).round() / 1000.0).clamp(*min, *max);
            }
            (Kind::Integer { step, min, max }, Value::Integer(v)) => {
                *v = (*v + *step * dir as i64).clamp(*min, *max);
            }
            (Kind::Theme, Value::Theme(name)) => {
                if self.theme_locked {
                    self.message = Some((
                        "theme is a dark/light pair; edit it in the file.".into(),
                        Msg::Bad,
                    ));
                    return;
                }
                let mut names: Vec<Option<String>> = vec![None];
                names.extend(theme_names().into_iter().map(Some));
                // Keep an unknown name (typo, user theme since removed) in the
                // cycle so the arrow keys can move away from it.
                if let Some(current) = name.as_ref()
                    && !names.iter().any(|n| n.as_ref() == Some(current))
                {
                    names.push(Some(current.clone()));
                }
                let at = names.iter().position(|n| n == name).unwrap_or(0);
                let next = (at as isize + dir as isize).rem_euclid(names.len() as isize);
                *name = names[next as usize].clone();
            }
            _ => {}
        }
    }

    fn start_edit(&mut self) {
        let i = self.selected;
        let text = match &self.rows[i].value {
            Value::Text(s) => s.clone(),
            Value::Features(list) => list.join(", "),
            _ => return,
        };
        let cursor = text.len();
        self.editing = Some(Edit {
            row: i,
            text,
            cursor,
        });
    }

    fn edit_key(&mut self, key: Key) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        match key {
            Key::Esc => self.editing = None,
            Key::Enter => {
                let edit = self.editing.take().unwrap();
                let text = edit.text.trim().to_string();
                let value = match self.rows[edit.row].kind {
                    Kind::Features => Value::Features(
                        text.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    ),
                    _ => Value::Text(text),
                };
                self.rows[edit.row].value = value;
            }
            Key::Backspace => {
                if let Some(prev) = edit.text[..edit.cursor].chars().next_back() {
                    let at = edit.cursor - prev.len_utf8();
                    edit.text.remove(at);
                    edit.cursor = at;
                }
            }
            Key::Delete => {
                if edit.cursor < edit.text.len() {
                    edit.text.remove(edit.cursor);
                }
            }
            Key::Left => {
                if let Some(prev) = edit.text[..edit.cursor].chars().next_back() {
                    edit.cursor -= prev.len_utf8();
                }
            }
            Key::Right => {
                if let Some(next) = edit.text[edit.cursor..].chars().next() {
                    edit.cursor += next.len_utf8();
                }
            }
            Key::Home | Key::CtrlA => edit.cursor = 0,
            Key::End | Key::CtrlE => edit.cursor = edit.text.len(),
            Key::CtrlU => {
                edit.text.clear();
                edit.cursor = 0;
            }
            Key::Char(c) => {
                edit.text.insert(edit.cursor, c);
                edit.cursor += c.len_utf8();
            }
            _ => {}
        }
    }

    fn save(&mut self) {
        if !self.dirty() {
            self.message = Some(("No changes to save.".into(), Msg::Info));
            return;
        }
        let result = (|| -> Result<(), String> {
            let mut file = SettingsEditor::open(self.path.clone())?;
            for row in &self.rows {
                if row.value == row.original {
                    continue;
                }
                match (&row.kind, &row.value) {
                    (Kind::Bool, Value::Bool(v)) => file.set_bool(row.key, *v),
                    (Kind::Float { .. }, Value::Float(v)) => file.set_float(row.key, *v as f64),
                    (Kind::Integer { .. }, Value::Integer(v)) => file.set_int(row.key, *v),
                    (Kind::Text, Value::Text(s)) => {
                        if s.trim().is_empty() {
                            file.remove(row.key);
                        } else {
                            file.set_str(row.key, s.trim());
                        }
                    }
                    (Kind::Features, Value::Features(list)) => {
                        if list.is_empty() {
                            file.remove(row.key);
                        } else {
                            file.set_strings(row.key, list.iter().cloned());
                        }
                    }
                    (Kind::Theme, Value::Theme(name)) => {
                        if self.theme_locked {
                            continue;
                        }
                        match name {
                            Some(name) => file.set_str("theme", name),
                            None => {
                                if file.has_theme() {
                                    file.remove("theme");
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            file.save()
        })();
        match result {
            Ok(()) => {
                for row in &mut self.rows {
                    row.original = row.value.clone();
                }
                // "custom" and the default palette now mean the saved file's
                // colors, not the ones from when the screen opened.
                if let Ok(text) = std::fs::read_to_string(&self.path)
                    && let Ok((config, _)) = Config::parse(&text)
                {
                    self.base = config.palette;
                    self.theme_locked = config.schemes.is_some();
                }
                self.message = Some((
                    format!(
                        "Saved {}. Running windows reload it automatically.",
                        self.display_path()
                    ),
                    Msg::Good,
                ));
                self.quit_confirm = false;
            }
            Err(e) => self.message = Some((format!("Not saved: {e}"), Msg::Bad)),
        }
    }

    fn reload(&mut self) -> Result<(), Box<dyn Error>> {
        if self.dirty() && !self.reload_confirm {
            self.reload_confirm = true;
            self.message = Some((
                "Unsaved changes: r again to discard them and reload.".into(),
                Msg::Bad,
            ));
            return Ok(());
        }
        let editor = SettingsEditor::open(self.path.clone())?;
        let config = match std::fs::read_to_string(&self.path) {
            Ok(text) => {
                Config::parse(&text)
                    .map_err(|e| format!("{}: {e}", self.path.display()))?
                    .0
            }
            Err(_) => Config::default(),
        };
        let selected = self.selected;
        *self = App::new(self.path.clone(), &editor, config);
        self.selected = selected.min(self.rows.len() - 1);
        self.message = Some(("Reloaded from disk.".into(), Msg::Info));
        Ok(())
    }

    fn display_path(&self) -> String {
        let path = self.path.to_string_lossy();
        if let Some(home) = std::env::var_os("HOME")
            && let Some(rest) = path.strip_prefix(&*home.to_string_lossy())
        {
            return format!("~{rest}");
        }
        path.into_owned()
    }

    // ------------------------------------------------------------ drawing

    fn draw(&mut self) -> std::io::Result<()> {
        let (cols, rows) = self.size;
        let cols = cols.max(20) as usize;
        let rows = rows.max(6) as usize;
        let p = self.palette();
        let mut out = String::with_capacity(16 * 1024);
        // Synchronized output keeps the redraw from flickering.
        out.push_str("\x1b[?2026h");

        // Entries: section headers + rows.
        let entries = self.entries();
        let selected_line = entries
            .iter()
            .position(|e| matches!(e, Entry::Row(i) if *i == self.selected))
            .unwrap_or(0);
        let list_top = 2usize; // 0-based row
        let footer = rows.saturating_sub(2);
        let list_height = footer.saturating_sub(list_top).max(1);
        if selected_line < self.scroll {
            self.scroll = selected_line;
        }
        if selected_line >= self.scroll + list_height {
            self.scroll = selected_line + 1 - list_height;
        }
        let label_width = 24.min(cols / 2).max(10);
        let value_col = label_width + 4;

        // Paint the screen with the palette background first (the terminal's
        // own background belongs to whatever theme the *outer* terminal has,
        // which is wrong while a theme is being previewed), then the selected
        // line with the selection color. Content is drawn over this.
        for y in 1..=rows {
            let _ = write!(out, "\x1b[{y};1H");
            sgr_bg(&mut out, p.background);
            for _ in 0..cols {
                out.push(' ');
            }
            out.push_str("\x1b[0m");
        }
        if selected_line >= self.scroll && selected_line < self.scroll + list_height {
            let y = list_top + (selected_line - self.scroll) + 1;
            let _ = write!(out, "\x1b[{y};1H");
            sgr_bg(&mut out, p.selection_background);
            for _ in 0..cols {
                out.push(' ');
            }
            out.push_str("\x1b[0m");
        }

        // Title.
        out.push_str("\x1b[1;1H");
        sgr_bg(&mut out, p.background);
        sgr_fg(&mut out, p.cursor);
        out.push_str("\x1b[1m odango settings\x1b[0m");
        let path = format!("{} ", self.display_path());
        let path = truncate(&path, cols.saturating_sub(20));
        if cols > path.width() + 18 {
            let at = cols - path.width() + 1;
            let _ = write!(out, "\x1b[1;{}H", at);
            sgr_bg(&mut out, p.background);
            sgr_fg(&mut out, dim(p.foreground));
            out.push_str(&path);
            out.push_str("\x1b[0m");
        }

        for (n, entry) in entries
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(list_height)
        {
            let y = list_top + (n - self.scroll) + 1;
            let _ = write!(out, "\x1b[{y};1H");
            match entry {
                Entry::Section(name) => {
                    sgr_bg(&mut out, p.background);
                    sgr_fg(&mut out, p.cursor);
                    out.push_str("\x1b[1m");
                    let _ = write!(out, "── {name} ");
                    let used = 3 + name.width();
                    for _ in used..cols {
                        out.push('─');
                    }
                    out.push_str("\x1b[0m");
                }
                Entry::Row(i) => {
                    let row = &self.rows[*i];
                    let selected = *i == self.selected;
                    if selected {
                        sgr_bg(&mut out, p.selection_background);
                        sgr_fg(&mut out, p.selection_foreground.unwrap_or(p.foreground));
                        out.push_str("▸ ");
                    } else {
                        sgr_bg(&mut out, p.background);
                        out.push_str("  ");
                    }
                    let label = truncate(row.label, label_width);
                    out.push_str(&label);
                    let pad = label_width.saturating_sub(label.width()) + 2;
                    for _ in 0..pad {
                        out.push(' ');
                    }
                    if let Some(edit) = &self.editing
                        && edit.row == *i
                    {
                        sgr_bg(&mut out, p.selection_background);
                        sgr_fg(&mut out, p.selection_foreground.unwrap_or(p.foreground));
                        let avail = cols.saturating_sub(value_col);
                        let (text, _) = edit_view(&edit.text, edit.cursor, avail);
                        out.push_str(&text);
                    } else {
                        self.draw_value(
                            &mut out,
                            row,
                            selected,
                            &p,
                            cols.saturating_sub(value_col),
                        );
                    }
                    out.push_str("\x1b[0m");
                }
            }
        }

        // Footer: keys for what is focused now.
        let help = if self.editing.is_some() {
            "Enter save · Esc cancel · ←/→ move · Ctrl+U clear"
        } else {
            "↑↓ move · ←→ change · Space toggle · Enter edit · s save · r reload · ? help · q quit"
        };
        let _ = write!(out, "\x1b[{};1H", footer + 1);
        sgr_bg(&mut out, p.background);
        sgr_fg(&mut out, dim(p.foreground));
        out.push_str(&truncate(help, cols));
        out.push_str("\x1b[0m");

        // Status line.
        let _ = write!(out, "\x1b[{};1H", rows);
        sgr_bg(&mut out, p.background);
        let (text, color) = match &self.message {
            Some((m, Msg::Info)) => (m.clone(), dim(p.foreground)),
            Some((m, Msg::Good)) => (m.clone(), p.ansi[2]),
            Some((m, Msg::Bad)) => (m.clone(), p.ansi[1]),
            None if self.dirty() => ("● unsaved changes".into(), p.ansi[3]),
            None => ("no changes".into(), dim(p.foreground)),
        };
        sgr_fg(&mut out, color);
        out.push_str(&truncate(&text, cols));
        out.push_str("\x1b[0m");

        if self.help {
            self.draw_help(&mut out, cols, rows, &p);
        }

        // The cursor is only shown inside a text field.
        match (&self.editing, self.cursor_position(value_col)) {
            (Some(_), Some((x, y))) if !self.help => {
                let _ = write!(out, "\x1b[?25h\x1b[{};{}H", y + 1, x + 1);
            }
            _ => out.push_str("\x1b[?25l"),
        }
        out.push_str("\x1b[?2026l");

        let mut stdout = std::io::stdout().lock();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()
    }

    fn draw_value(&self, out: &mut String, row: &Row, selected: bool, p: &Palette, avail: usize) {
        match (&row.kind, &row.value) {
            (Kind::Bool, Value::Bool(v)) => {
                if *v {
                    sgr_fg(out, p.ansi[2]);
                    out.push_str("on");
                } else {
                    sgr_fg(out, dim(p.foreground));
                    out.push_str("off");
                }
            }
            (Kind::Float { .. }, Value::Float(v)) => {
                out.push_str(&fmt_num(*v));
            }
            (Kind::Integer { .. }, Value::Integer(v)) => {
                out.push_str(&v.to_string());
            }
            (Kind::Text, Value::Text(s)) => {
                if s.is_empty() {
                    sgr_fg(out, dim(p.foreground));
                    out.push_str("(none)");
                } else {
                    out.push_str(&truncate(s, avail));
                }
            }
            (Kind::Features, Value::Features(list)) => {
                if list.is_empty() {
                    sgr_fg(out, dim(p.foreground));
                    out.push_str("(none)");
                } else {
                    out.push_str(&truncate(&list.join(", "), avail));
                }
            }
            (Kind::Theme, Value::Theme(name)) => {
                if self.theme_locked {
                    sgr_fg(out, dim(p.foreground));
                    out.push_str("dark / light pair (edit in file)");
                    return;
                }
                let name = name.as_deref().unwrap_or("custom");
                let shown = truncate(name, avail.saturating_sub(6));
                sgr_fg(out, p.background);
                out.push_str("\x1b[48;2;");
                write_rgb_raw(out, p.background);
                out.push('m');
                out.push_str("\x1b[38;2;");
                write_rgb_raw(out, p.cursor);
                out.push('m');
                out.push_str(" ● ");
                sgr_fg(out, p.foreground);
                out.push_str("\x1b[48;2;");
                write_rgb_raw(out, p.background);
                out.push('m');
                out.push_str(" ● ");
                sgr_fg(out, p.ansi[1]);
                out.push_str("● ");
                sgr_fg(out, p.ansi[2]);
                out.push_str("● ");
                sgr_fg(out, p.ansi[4]);
                out.push_str("● ");
                out.push_str("\x1b[0m");
                if selected {
                    sgr_bg(out, p.selection_background);
                    sgr_fg(out, p.selection_foreground.unwrap_or(p.foreground));
                } else {
                    sgr_bg(out, p.background);
                }
                out.push_str(&shown);
            }
            _ => {}
        }
    }

    /// Where the terminal cursor goes (0-based column, row) for the text being
    /// edited, if that row is visible.
    fn cursor_position(&self, value_col: usize) -> Option<(usize, usize)> {
        let edit = self.editing.as_ref()?;
        let entries = self.entries();
        let line = entries
            .iter()
            .position(|e| matches!(e, Entry::Row(i) if *i == edit.row))?;
        let list_top = 2usize;
        let footer = self.size.1 as usize;
        let list_height = footer.saturating_sub(2).saturating_sub(list_top).max(1);
        if line < self.scroll || line >= self.scroll + list_height {
            return None;
        }
        let y = list_top + (line - self.scroll);
        let avail = (self.size.0 as usize).saturating_sub(value_col);
        let (_, x) = edit_view(&edit.text, edit.cursor, avail);
        Some((value_col + x, y))
    }

    fn entries(&self) -> Vec<Entry> {
        let mut entries = Vec::with_capacity(self.rows.len() + 3);
        let mut section = "";
        for (i, row) in self.rows.iter().enumerate() {
            if row.section != section {
                section = row.section;
                entries.push(Entry::Section(section));
            }
            entries.push(Entry::Row(i));
        }
        entries
    }

    fn draw_help(&self, out: &mut String, cols: usize, rows: usize, p: &Palette) {
        let lines = [
            ("↑ / k", "move up"),
            ("↓ / j", "move down"),
            ("← / →  h / l", "change a value"),
            ("Space", "toggle a switch"),
            ("Enter", "edit text, cycle theme"),
            ("PgUp / PgDn", "move a page"),
            ("Home / End  g / G", "first / last"),
            ("Tab / Shift+Tab", "next / previous section"),
            ("s  Ctrl+S", "save (running windows reload)"),
            ("r", "reload from disk"),
            ("q  Ctrl+C", "quit"),
        ];
        let width = 64.min(cols.saturating_sub(4));
        let height = lines.len() + 4;
        let top = (rows.saturating_sub(height)) / 2;
        let left = (cols.saturating_sub(width)) / 2;
        // An opaque box over the list.
        for y in top..top + height {
            let _ = write!(out, "\x1b[{};{}H", y + 1, left + 1);
            sgr_bg(out, p.background);
            for _ in 0..width {
                out.push(' ');
            }
            out.push_str("\x1b[0m");
        }
        for y in top..top + height {
            let _ = write!(out, "\x1b[{};{}H", y + 1, left + 1);
            sgr_bg(out, p.background);
            if y == top || y == top + height - 1 {
                sgr_fg(out, p.cursor);
                for _ in 0..width {
                    out.push('─');
                }
                out.push_str("\x1b[0m");
            } else if y == top + 1 {
                sgr_fg(out, p.cursor);
                out.push_str(" odango settings");
                for _ in 16..width {
                    out.push(' ');
                }
                out.push_str("\x1b[0m");
            } else if let Some((key, what)) = lines.get(y - top - 2) {
                sgr_fg(out, p.ansi[6]);
                let _ = write!(out, " {key:<20}");
                sgr_fg(out, p.foreground);
                let used = 21;
                let _ = write!(out, "{what:<pad$}", pad = width.saturating_sub(used));
                out.push_str("\x1b[0m");
            }
        }
    }
}

enum Entry {
    Section(&'static str),
    Row(usize),
}

fn fmt_num(v: f32) -> String {
    if (v - v.round()).abs() < 0.001 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn dim(c: Rgb) -> Rgb {
    Rgb(
        (c.0 as u16 * 2 / 5) as u8,
        (c.1 as u16 * 2 / 5) as u8,
        (c.2 as u16 * 2 / 5) as u8,
    )
}

fn sgr_fg(out: &mut String, c: Rgb) {
    out.push_str("\x1b[38;2;");
    write_rgb_raw(out, c);
    out.push('m');
}

fn sgr_bg(out: &mut String, c: Rgb) {
    out.push_str("\x1b[48;2;");
    write_rgb_raw(out, c);
    out.push('m');
}

fn write_rgb_raw(out: &mut String, c: Rgb) {
    use std::fmt::Write as _;
    let _ = write!(out, "{};{};{}", c.0, c.1, c.2);
}

/// The visible part of an edit field, scrolled so the cursor stays in view,
/// and the cursor's column relative to the start.
fn edit_view(text: &str, cursor: usize, avail: usize) -> (String, usize) {
    let before = &text[..cursor];
    if before.width() < avail.saturating_sub(1) {
        let shown = truncate(text, avail);
        return (shown, before.width());
    }
    // Long text with the cursor far right: show the tail, starting on a char
    // boundary, with a leading ellipsis.
    let room = avail.saturating_sub(1);
    let mut start = cursor;
    let mut used = 0;
    for (i, c) in before.char_indices().rev() {
        let w = c.to_string().width();
        if used + w > room {
            start = i + c.len_utf8();
            break;
        }
        used += w;
        start = i;
    }
    let mut shown = String::from("…");
    shown.push_str(&text[start..]);
    (truncate(&shown, avail), 1 + text[start..cursor].width())
}

/// Cut `s` to `max` terminal cells, with `…` when it had to be shortened.
fn truncate(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0;
    for c in s.chars() {
        let w = c.to_string().width();
        if width + w > max.saturating_sub(1) {
            break;
        }
        out.push(c);
        width += w;
    }
    out.push('…');
    out
}

// ---------------------------------------------------------------- input

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    CtrlA,
    CtrlC,
    CtrlE,
    CtrlS,
    CtrlU,
    Char(char),
}

/// Take complete keys off the front of `buf`; an incomplete escape sequence
/// stays for the next read.
fn parse_keys(buf: &mut Vec<u8>) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let b = buf[i];
        match b {
            0x1b => {
                if i + 1 >= buf.len() {
                    break;
                }
                match buf[i + 1] {
                    b'[' => {
                        // Parameters (0x20..0x3f) end at a final byte.
                        let mut j = i + 2;
                        while j < buf.len() && !(0x40..=0x7e).contains(&buf[j]) {
                            j += 1;
                        }
                        if j >= buf.len() {
                            break;
                        }
                        let params = &buf[i + 2..j];
                        let key = match (buf[j], params) {
                            (b'A', _) => Some(Key::Up),
                            (b'B', _) => Some(Key::Down),
                            (b'C', _) => Some(Key::Right),
                            (b'D', _) => Some(Key::Left),
                            (b'H', _) => Some(Key::Home),
                            (b'F', _) => Some(Key::End),
                            (b'Z', _) => Some(Key::BackTab),
                            (b'~', b"1") | (b'~', b"7") => Some(Key::Home),
                            (b'~', b"2") => None, // Insert
                            (b'~', b"3") => Some(Key::Delete),
                            (b'~', b"4") | (b'~', b"8") => Some(Key::End),
                            (b'~', b"5") => Some(Key::PageUp),
                            (b'~', b"6") => Some(Key::PageDown),
                            // Bracketed paste markers: the text follows.
                            (b'~', b"200") | (b'~', b"201") => None,
                            _ => None,
                        };
                        if let Some(key) = key {
                            keys.push(key);
                        }
                        i = j + 1;
                    }
                    b'O' => {
                        if i + 2 >= buf.len() {
                            break;
                        }
                        match buf[i + 2] {
                            b'H' => keys.push(Key::Home),
                            b'F' => keys.push(Key::End),
                            _ => {}
                        }
                        i += 3;
                    }
                    _ => {
                        // ESC followed by something else: a lone ESC.
                        keys.push(Key::Esc);
                        i += 1;
                    }
                }
            }
            0x01 => {
                keys.push(Key::CtrlA);
                i += 1;
            }
            0x03 => {
                keys.push(Key::CtrlC);
                i += 1;
            }
            0x05 => {
                keys.push(Key::CtrlE);
                i += 1;
            }
            0x13 => {
                keys.push(Key::CtrlS);
                i += 1;
            }
            0x15 => {
                keys.push(Key::CtrlU);
                i += 1;
            }
            b'\r' | b'\n' => {
                keys.push(Key::Enter);
                i += 1;
            }
            b'\t' => {
                keys.push(Key::Tab);
                i += 1;
            }
            0x7f => {
                keys.push(Key::Backspace);
                i += 1;
            }
            0x20..=0x7e => {
                keys.push(Key::Char(b as char));
                i += 1;
            }
            _ if b < 0x20 => i += 1, // other control keys
            _ => {
                // UTF-8: take as many bytes as the lead byte promises.
                let len = match b {
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf7 => 4,
                    _ => 1,
                };
                if i + len > buf.len() {
                    break;
                }
                match std::str::from_utf8(&buf[i..i + len]) {
                    Ok(s) => {
                        if let Some(c) = s.chars().next() {
                            keys.push(Key::Char(c));
                        }
                        i += len;
                    }
                    Err(_) => i += 1,
                }
            }
        }
    }
    buf.drain(..i);
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_arrows_and_navigation() {
        let mut buf = b"\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F".to_vec();
        assert_eq!(
            parse_keys(&mut buf),
            [
                Key::Up,
                Key::Down,
                Key::Right,
                Key::Left,
                Key::Home,
                Key::End
            ]
        );
        assert!(buf.is_empty());
        let mut buf = b"\x1b[5~\x1b[6~\x1b[3~\x1b[Z".to_vec();
        assert_eq!(
            parse_keys(&mut buf),
            [Key::PageUp, Key::PageDown, Key::Delete, Key::BackTab]
        );
    }

    #[test]
    fn incomplete_sequences_wait_and_lone_esc_is_kept() {
        let mut buf = b"\x1b[".to_vec();
        assert!(parse_keys(&mut buf).is_empty());
        assert_eq!(buf, b"\x1b[");
        buf.push(b'A');
        assert_eq!(parse_keys(&mut buf), [Key::Up]);
        assert!(buf.is_empty());
        // A lone ESC is not consumed here; `run` delivers it after a timeout.
        let mut buf = vec![0x1b];
        assert!(parse_keys(&mut buf).is_empty());
        assert_eq!(buf, vec![0x1b]);
    }

    #[test]
    fn utf8_and_control_keys() {
        let mut buf = "あi\t\r\x7f".as_bytes().to_vec();
        assert_eq!(
            parse_keys(&mut buf),
            [
                Key::Char('あ'),
                Key::Char('i'),
                Key::Tab,
                Key::Enter,
                Key::Backspace
            ]
        );
        let mut buf = vec![0x01, 0x03, 0x13, 0x15];
        assert_eq!(
            parse_keys(&mut buf),
            [Key::CtrlA, Key::CtrlC, Key::CtrlS, Key::CtrlU]
        );
    }

    fn app(text: &str) -> App {
        let dir = std::env::temp_dir().join(format!("odango-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        let editor = SettingsEditor::open(path.clone()).unwrap();
        let (config, w) = Config::parse(text).unwrap();
        assert!(w.is_empty(), "{w:?}");
        App::new(path, &editor, config)
    }

    #[test]
    fn rows_adjust_within_bounds() {
        let mut app = app("");
        let opacity = app
            .rows
            .iter()
            .position(|r| r.key == "background_opacity")
            .unwrap();
        app.selected = opacity;
        for _ in 0..40 {
            app.adjust(1);
        }
        assert_eq!(app.rows[opacity].value, Value::Float(1.0));
        for _ in 0..40 {
            app.adjust(-1);
        }
        assert_eq!(app.rows[opacity].value, Value::Float(0.0));
        let blur = app
            .rows
            .iter()
            .position(|r| r.key == "background_blur")
            .unwrap();
        app.selected = blur;
        app.adjust(1);
        assert_eq!(app.rows[blur].value, Value::Bool(true));
        assert!(app.dirty());
    }

    #[test]
    fn text_edit_round_trip() {
        let mut app = app("");
        let family = app
            .rows
            .iter()
            .position(|r| r.key == "font_family")
            .unwrap();
        app.selected = family;
        app.start_edit();
        assert_eq!(app.editing.as_ref().unwrap().text, "monospace");
        app.edit_key(Key::CtrlU);
        for c in "HackGen Console NF".chars() {
            app.edit_key(Key::Char(c));
        }
        app.edit_key(Key::Enter);
        assert_eq!(
            app.rows[family].value,
            Value::Text("HackGen Console NF".into())
        );
        assert!(app.dirty());
    }

    #[test]
    fn features_are_comma_separated() {
        let mut app = app("");
        let features = app
            .rows
            .iter()
            .position(|r| r.key == "font_features")
            .unwrap();
        app.selected = features;
        app.start_edit();
        for c in "calt, -liga ,, ss01".chars() {
            app.edit_key(Key::Char(c));
        }
        app.edit_key(Key::Enter);
        assert_eq!(
            app.rows[features].value,
            Value::Features(vec!["calt".into(), "-liga".into(), "ss01".into()])
        );
    }

    #[test]
    fn theme_cycles_through_names_and_back() {
        let mut app = app("theme = \"nord\"\n");
        assert_eq!(app.rows[0].value, Value::Theme(Some("nord".into())));
        app.selected = 0;
        app.adjust(1);
        assert_eq!(
            app.rows[0].value,
            Value::Theme(Some("solarized-dark".into()))
        );
        app.adjust(-1);
        assert_eq!(app.rows[0].value, Value::Theme(Some("nord".into())));
        // Past the start is "custom" (no theme key).
        for _ in 0..=theme_names().len() {
            if app.rows[0].value == Value::Theme(None) {
                break;
            }
            app.adjust(-1);
        }
        assert_eq!(app.rows[0].value, Value::Theme(None));
    }

    #[test]
    fn save_writes_only_changes_and_keeps_comments() {
        let mut app =
            app("# keep me\nfont_size = 14 # points\n\n[colors]\nbackground = \"#000000\"\n");
        let size = app.rows.iter().position(|r| r.key == "font_size").unwrap();
        app.selected = size;
        app.adjust(1);
        app.save();
        let text = std::fs::read_to_string(&app.path).unwrap();
        assert!(text.contains("# keep me"), "{text}");
        assert!(text.contains("font_size = 15.0 # points"), "{text}");
        assert!(text.contains("[colors]"), "{text}");
        assert!(!app.dirty());
        let (c, w) = Config::parse(&text).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.font_size, 15.0);
        let _ = std::fs::remove_dir_all(app.path.parent().unwrap());
    }

    #[test]
    fn edit_view_keeps_the_cursor_visible() {
        // Short text is shown whole.
        assert_eq!(edit_view("abc", 3, 10), ("abc".into(), 3));
        // Long text shows its tail and the cursor column relative to it.
        assert_eq!(edit_view("abcdef", 6, 4), ("…def".into(), 4));
        // Wide characters count two cells.
        assert_eq!(edit_view("あい", 6, 10), ("あい".into(), 4));
    }

    #[test]
    fn save_removes_cleared_text() {
        let mut app = app("shell = \"zsh\"\n");
        let shell = app.rows.iter().position(|r| r.key == "shell").unwrap();
        app.selected = shell;
        app.start_edit();
        app.edit_key(Key::CtrlU);
        app.edit_key(Key::Enter);
        app.save();
        let text = std::fs::read_to_string(&app.path).unwrap();
        assert!(!text.contains("shell"), "{text}");
        let _ = std::fs::remove_dir_all(app.path.parent().unwrap());
    }
}
