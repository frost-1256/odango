//! `odango settings`: a full-screen editor for `config.toml`.
//!
//! Write settings without remembering TOML key names: arrows change values,
//! Enter edits text, `s` saves. The file is edited in place with comments and
//! unlisted keys kept, and running odango windows hot-reload it, so the
//! settings screen can be used as a live control panel (run it in a pane).
//!
//! Keys: `↑`/`↓` or `j`/`k` move, `←`/`→` or `h`/`l` change, Space toggles,
//! Enter edits text / cycles the theme, PgUp/PgDn page, Home/End jump,
//! `s` saves, `r` reloads from disk, `?` help, `q` quits. `1` / `2` (or
//! `[` / `]`) switch between the settings and the installed modules.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use odango_config::edit::SettingsEditor;
use odango_config::keys::{Action, Keybindings};
use odango_config::modules::Manifest;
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
    /// One of a fixed set of strings (`tab_bar`, `tab_bar_position`).
    Choice {
        options: &'static [&'static str],
    },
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
    Choice(String),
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Settings,
    Modules,
}

struct App {
    path: PathBuf,
    page: Page,
    /// Installed modules (disabled ones too), for the Modules page.
    modules: Vec<Manifest>,
    module_warnings: Vec<String>,
    module_selected: usize,
    /// The keys from the file, to show what each module action is bound to.
    keys: Keybindings,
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
                section: "",
                key: "theme",
                label: "theme",
                kind: Kind::Theme,
                value: Value::Theme(theme_name.clone()),
                original: Value::Theme(theme_name),
            },
            Row {
                section: "",
                key: "tab_bar",
                label: "tab_bar",
                kind: Kind::Choice {
                    options: &["auto", "always", "never"],
                },
                value: Value::Choice(config.tab_bar.as_str().into()),
                original: Value::Choice(config.tab_bar.as_str().into()),
            },
            Row {
                section: "",
                key: "tab_bar_position",
                label: "tab_bar_position",
                kind: Kind::Choice {
                    options: &["top", "bottom"],
                },
                value: Value::Choice(config.tab_bar_position.as_str().into()),
                original: Value::Choice(config.tab_bar_position.as_str().into()),
            },
            Row {
                section: "",
                key: "tab_bar_height",
                label: "tab_bar_height",
                kind: Kind::Float {
                    step: 1.0,
                    min: 0.0,
                    max: 100.0,
                },
                value: Value::Float(config.tab_bar_height),
                original: Value::Float(config.tab_bar_height),
            },
            Row {
                section: "",
                key: "tab_width",
                label: "tab_width",
                kind: Kind::Float {
                    step: 10.0,
                    min: 40.0,
                    max: 400.0,
                },
                value: Value::Float(config.tab_width),
                original: Value::Float(config.tab_width),
            },
            Row {
                section: "",
                key: "pane_gap",
                label: "pane_gap",
                kind: Kind::Float {
                    step: 1.0,
                    min: 0.0,
                    max: 32.0,
                },
                value: Value::Float(config.pane_gap),
                original: Value::Float(config.pane_gap),
            },
            Row {
                section: "",
                key: "font_family",
                label: "font_family",
                kind: Kind::Text,
                value: Value::Text(config.font_family.clone()),
                original: Value::Text(config.font_family.clone()),
            },
            Row {
                section: "",
                key: "font_features",
                label: "font_features",
                kind: Kind::Features,
                value: Value::Features(config.font_features.clone()),
                original: Value::Features(config.font_features.clone()),
            },
            Row {
                section: "",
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
            row_text(
                "font_family_bold",
                config.font_family_bold.clone().unwrap_or_default(),
            ),
            row_text(
                "font_family_italic",
                config.font_family_italic.clone().unwrap_or_default(),
            ),
            row_text(
                "font_family_bold_italic",
                config.font_family_bold_italic.clone().unwrap_or_default(),
            ),
            row_bool("font_synthetic_style", config.font_synthetic_style),
            Row {
                section: "",
                key: "font_variations",
                label: "font_variations",
                kind: Kind::Features,
                value: Value::Features(config.font_variations.clone()),
                original: Value::Features(config.font_variations.clone()),
            },
            row_float(
                "adjust_baseline",
                config.adjust_baseline,
                (1.0, -50.0, 50.0),
            ),
            row_float(
                "adjust_underline_position",
                config.adjust_underline_position,
                (1.0, -50.0, 50.0),
            ),
            row_float(
                "adjust_stroke_thickness",
                config.adjust_stroke_thickness,
                (1.0, -10.0, 20.0),
            ),
            row_float("line_height", config.line_height, (0.05, 0.5, 3.0)),
            row_float("cell_width", config.cell_width, (0.05, 0.5, 3.0)),
            row_bool("bold_is_bright", config.bold_is_bright),
            row_float(
                "minimum_contrast",
                config.minimum_contrast,
                (0.5, 1.0, 21.0),
            ),
            row_float("cursor_opacity", config.cursor_opacity, (0.05, 0.0, 1.0)),
            row_float(
                "padding_x",
                config.padding_x.unwrap_or(config.padding),
                (1.0, 0.0, 500.0),
            ),
            row_float(
                "padding_y",
                config.padding_y.unwrap_or(config.padding),
                (1.0, 0.0, 500.0),
            ),
            row_bool("padding_balance", config.padding_balance),
            row_bool("window_decorations", config.window_decorations),
            row_text(
                "window_title",
                config.window_title.clone().unwrap_or_default(),
            ),
            row_bool("mouse_hide_while_typing", config.mouse_hide_while_typing),
            row_choice(
                "cursor_style",
                &["block", "bar", "underline"],
                config.cursor_style.as_str(),
            ),
            Row {
                section: "",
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
                section: "",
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
                section: "",
                key: "background_blur",
                label: "background_blur",
                kind: Kind::Bool,
                value: Value::Bool(config.background_blur),
                original: Value::Bool(config.background_blur),
            },
            row_bool("background_opacity_cells", config.background_opacity_cells),
            row_text(
                "background_image",
                config
                    .background_image
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            row_float(
                "background_image_opacity",
                config.background_image_opacity,
                (0.05, 0.0, 1.0),
            ),
            row_choice(
                "background_image_fit",
                &["cover", "contain", "stretch", "tile", "center"],
                config.background_image_fit.as_str(),
            ),
            Row {
                section: "",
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
                section: "",
                key: "animation",
                label: "animation",
                kind: Kind::Bool,
                value: Value::Bool(config.animation),
                original: Value::Bool(config.animation),
            },
            Row {
                section: "",
                key: "animation_speed",
                label: "animation_speed",
                kind: Kind::Float {
                    step: 0.1,
                    min: 0.1,
                    max: 5.0,
                },
                value: Value::Float(config.animation_speed),
                original: Value::Float(config.animation_speed),
            },
            Row {
                section: "",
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
                section: "",
                key: "custom_shader_animation",
                label: "custom_shader_animation",
                kind: Kind::Bool,
                value: Value::Bool(config.custom_shader_animation),
                original: Value::Bool(config.custom_shader_animation),
            },
            Row {
                section: "",
                key: "shell",
                label: "shell",
                kind: Kind::Text,
                value: Value::Text(config.shell.clone().unwrap_or_default()),
                original: Value::Text(config.shell.clone().unwrap_or_default()),
            },
            Row {
                section: "",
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
                section: "",
                key: "cursor_blink",
                label: "cursor_blink",
                kind: Kind::Bool,
                value: Value::Bool(config.cursor_blink),
                original: Value::Bool(config.cursor_blink),
            },
            Row {
                section: "",
                key: "cursor_blink_interval_ms",
                label: "cursor_blink_interval_ms",
                kind: Kind::Integer {
                    step: 10,
                    min: 100,
                    max: 5000,
                },
                value: Value::Integer(config.cursor_blink_interval_ms as i64),
                original: Value::Integer(config.cursor_blink_interval_ms as i64),
            },
            Row {
                section: "",
                key: "confirm_close",
                label: "confirm_close",
                kind: Kind::Bool,
                value: Value::Bool(config.confirm_close),
                original: Value::Bool(config.confirm_close),
            },
            Row {
                section: "",
                key: "enable_modules",
                label: "enable_modules",
                kind: Kind::Bool,
                value: Value::Bool(config.enable_modules),
                original: Value::Bool(config.enable_modules),
            },
            Row {
                section: "",
                key: "shell_integration",
                label: "shell_integration",
                kind: Kind::Bool,
                value: Value::Bool(config.shell_integration),
                original: Value::Bool(config.shell_integration),
            },
            Row {
                section: "",
                key: "term",
                label: "term",
                kind: Kind::Text,
                value: Value::Text(config.term.clone()),
                original: Value::Text(config.term.clone()),
            },
            Row {
                section: "",
                key: "prewarm",
                label: "prewarm",
                kind: Kind::Bool,
                value: Value::Bool(config.prewarm),
                original: Value::Bool(config.prewarm),
            },
            Row {
                section: "",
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
                section: "",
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
            Row {
                section: "",
                key: "keybindings",
                label: "keybindings",
                kind: Kind::Choice {
                    options: odango_config::keys::PRESETS,
                },
                value: Value::Choice(config.keybindings.clone()),
                original: Value::Choice(config.keybindings.clone()),
            },
        ];
        // Sections and their order come from one table (also used to place
        // keys the screen adds to the file).
        let mut rows = rows;
        for row in &mut rows {
            row.section = odango_config::categories::category(row.key).unwrap_or("Other");
        }
        rows.sort_by_key(|r| odango_config::categories::place(r.key).unwrap_or((usize::MAX, 0)));
        let (modules, module_warnings) = scan_modules(&path);
        let message = odango_config::edit::managed_by_nix(&path).then(|| {
            (
                "This file is managed by Nix: changes here cannot be saved.".to_owned(),
                Msg::Info,
            )
        });
        Self {
            path,
            page: Page::Settings,
            modules,
            module_warnings,
            module_selected: 0,
            keys: config.keys.clone(),
            rows,
            selected: 0,
            scroll: 0,
            size: (80, 24),
            base: config.palette,
            theme_locked,
            editing: None,
            help: false,
            message,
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
            Key::Char('1') => self.page = Page::Settings,
            Key::Char('2') => self.page = Page::Modules,
            Key::Char('[') | Key::Char(']') => {
                self.page = match self.page {
                    Page::Settings => Page::Modules,
                    Page::Modules => Page::Settings,
                }
            }
            _ if self.page == Page::Modules => return Ok(self.modules_key(key)),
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

    /// Keys on the Modules page. False to quit.
    fn modules_key(&mut self, key: Key) -> bool {
        let n = self.modules.len();
        match key {
            Key::Up | Key::Char('k') => {
                self.module_selected = self.module_selected.saturating_sub(1)
            }
            Key::Down | Key::Char('j') => {
                self.module_selected = (self.module_selected + 1).min(n.saturating_sub(1))
            }
            Key::Home | Key::Char('g') => self.module_selected = 0,
            Key::End | Key::Char('G') => self.module_selected = n.saturating_sub(1),
            Key::Char(' ') | Key::Enter => self.toggle_module(),
            Key::Char('r') => {
                let name = self
                    .modules
                    .get(self.module_selected)
                    .map(|m| m.name.clone());
                (self.modules, self.module_warnings) = scan_modules(&self.path);
                self.module_selected = name
                    .and_then(|n| self.modules.iter().position(|m| m.name == n))
                    .unwrap_or(0);
                self.message = Some(("Modules rescanned.".into(), Msg::Info));
            }
            Key::Char('?') => self.help = true,
            Key::Esc => self.message = None,
            Key::Char('q') | Key::CtrlC => {
                if self.dirty() && !self.quit_confirm {
                    self.quit_confirm = true;
                    self.message = Some((
                        "Unsaved changes: q again to quit, s to save.".into(),
                        Msg::Bad,
                    ));
                } else {
                    return false;
                }
            }
            Key::Char('s') | Key::CtrlS => self.save(),
            _ => {}
        }
        true
    }

    fn toggle_module(&mut self) {
        let Some(m) = self.modules.get_mut(self.module_selected) else {
            return;
        };
        let on = !m.enabled;
        match odango_config::modules::set_enabled(&m.dir, on) {
            Ok(()) => {
                m.enabled = on;
                let what = if on { "on" } else { "off" };
                self.message = Some((
                    format!("{} turned {what}; reopen windows to apply.", m.name),
                    Msg::Good,
                ));
            }
            Err(e) => {
                let hint = if odango_config::edit::managed_by_nix(&m.dir) {
                    " (managed by Nix: change it in your Nix config)"
                } else {
                    ""
                };
                self.message = Some((format!("{}: {e}{hint}", m.name), Msg::Bad));
            }
        }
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
            Kind::Theme | Kind::Choice { .. } => self.adjust(1),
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
            (Kind::Choice { options }, Value::Choice(choice)) => {
                let at = options.iter().position(|o| *o == choice).unwrap_or(0);
                let next = (at as isize + dir as isize).rem_euclid(options.len() as isize);
                *choice = options[next as usize].into();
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
                if self.rows[edit.row].key == "font_family"
                    && let Value::Text(family) = &value
                {
                    self.message = Some(check_font(family));
                }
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
                    (Kind::Float { .. }, Value::Float(v)) => {
                        // f32 values like 1.2 would otherwise be written as
                        // 1.2000000476837158.
                        let v = ((*v as f64) * 1000.0).round() / 1000.0;
                        file.set_float(row.key, v);
                    }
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
                    (Kind::Choice { .. }, Value::Choice(choice)) => {
                        file.set_str(row.key, choice);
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
        // One line above the footer describes the selected setting.
        let list_height = footer.saturating_sub(list_top + 1).max(1);
        if selected_line < self.scroll {
            self.scroll = selected_line;
        }
        if selected_line >= self.scroll + list_height {
            self.scroll = selected_line + 1 - list_height;
        }
        let longest = self.rows.iter().map(|r| r.label.width()).max().unwrap_or(0);
        let label_width = (longest + 1).min(cols / 2).max(10);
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
        if self.page == Page::Settings
            && selected_line >= self.scroll
            && selected_line < self.scroll + list_height
        {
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
        out.push_str("\x1b[1m odango settings\x1b[0m  ");
        for (page, label) in [(Page::Settings, "1 Settings"), (Page::Modules, "2 Modules")] {
            if page == self.page {
                sgr_bg(&mut out, p.selection_background);
                sgr_fg(&mut out, p.selection_foreground.unwrap_or(p.foreground));
                let _ = write!(out, " {label} ");
            } else {
                sgr_bg(&mut out, p.background);
                sgr_fg(&mut out, dim(p.foreground));
                let _ = write!(out, " {label} ");
            }
        }
        out.push_str("\x1b[0m");
        let path = format!("{} ", self.display_path());
        // After the title and the page tabs (43 columns).
        let path = truncate(&path, cols.saturating_sub(46));
        if cols > path.width() + 45 {
            let at = cols - path.width() + 1;
            let _ = write!(out, "\x1b[1;{}H", at);
            sgr_bg(&mut out, p.background);
            sgr_fg(&mut out, dim(p.foreground));
            out.push_str(&path);
            out.push_str("\x1b[0m");
        }

        // The sections, the current one marked (Tab / Shift+Tab move).
        if self.page == Page::Settings {
            let current = self.rows[self.selected].section;
            let mut sections: Vec<&str> = Vec::new();
            for r in &self.rows {
                if sections.last() != Some(&r.section) {
                    sections.push(r.section);
                }
            }
            out.push_str("\x1b[2;1H");
            sgr_bg(&mut out, p.background);
            let mut used = 1;
            out.push(' ');
            for name in sections {
                let w = name.width() + 2;
                if used + w > cols {
                    break;
                }
                if name == current {
                    sgr_bg(&mut out, p.selection_background);
                    sgr_fg(&mut out, p.selection_foreground.unwrap_or(p.foreground));
                    out.push_str("\x1b[1m");
                } else {
                    sgr_bg(&mut out, p.background);
                    sgr_fg(&mut out, dim(p.foreground));
                }
                let _ = write!(out, " {name} ");
                out.push_str("\x1b[0m");
                used += w;
            }
        }

        let entries = if self.page == Page::Modules {
            self.draw_modules(&mut out, cols, list_top, list_height, &p);
            Vec::new()
        } else {
            entries
        };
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

        // What the selected setting is.
        if self.page == Page::Settings && self.editing.is_none() {
            let _ = write!(out, "\x1b[{};1H", footer);
            sgr_bg(&mut out, p.background);
            sgr_fg(&mut out, p.foreground);
            out.push_str(&truncate(
                &format!(" {}", describe(self.rows[self.selected].key)),
                cols,
            ));
            out.push_str("\x1b[0m");
        }

        // Footer: keys for what is focused now.
        let help = if self.editing.is_some() {
            "Enter save · Esc cancel · ←/→ move · Ctrl+U clear"
        } else if self.page == Page::Modules {
            "↑↓ move · Space on/off · r rescan · 1 settings · ? help · q quit"
        } else {
            "↑↓ move · Tab section · ←→ change · Space toggle · Enter edit · s save · r reload · 2 modules · ? help · q quit"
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
            (Kind::Choice { .. }, Value::Choice(choice)) => {
                out.push_str(&truncate(choice, avail));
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

    /// The Modules page: each module with its actions and their keys.
    fn draw_modules(&self, out: &mut String, cols: usize, top: usize, height: usize, p: &Palette) {
        let mut lines: Vec<(String, Rgb, bool)> = Vec::new();
        let mut selected_line = 0;
        let enabled = self
            .rows
            .iter()
            .any(|r| r.key == "enable_modules" && r.value == Value::Bool(true));
        if !enabled {
            lines.push((
                "  Modules are off: turn on enable_modules (Terminal) to run them.".into(),
                p.foreground,
                false,
            ));
            lines.push((String::new(), p.foreground, false));
        }
        if self.modules.is_empty() {
            let dir = odango_config::modules::dir_for(&self.path)
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            lines.push(("  No modules installed.".into(), p.foreground, false));
            lines.push((
                format!("  Put one in {dir}/<name>/module.toml (see examples/modules)."),
                dim(p.foreground),
                false,
            ));
        }
        for (i, m) in self.modules.iter().enumerate() {
            if i == self.module_selected {
                selected_line = lines.len();
            }
            let state = if m.enabled { "on " } else { "off" };
            let start = if m.startup {
                "with the window"
            } else {
                "on first use"
            };
            let run = match &m.run {
                odango_config::modules::Run::Shell(s) => s.clone(),
                odango_config::modules::Run::Argv(a) => a.join(" "),
            };
            let mark = if i == self.module_selected {
                "▸"
            } else {
                " "
            };
            lines.push((
                format!("{mark} {:<22}{state}  {start}  ·  {run}", m.name),
                p.foreground,
                i == self.module_selected,
            ));
            let fade = if m.enabled {
                dim(p.foreground)
            } else {
                dim(dim(p.foreground))
            };
            if !m.events.is_empty() {
                lines.push((
                    format!("      events   {}", m.events.join(", ")),
                    fade,
                    false,
                ));
            }
            for (action, title) in &m.actions {
                let full = format!("{}.{action}", m.name);
                let key = Action::parse(&full)
                    .and_then(|a| self.keys.key_label(a))
                    .unwrap_or_else(|| "no key".into());
                lines.push((format!("      {full:<28}{title:<28}{key}"), fade, false));
            }
            lines.push((String::new(), p.foreground, false));
        }
        for w in &self.module_warnings {
            lines.push((format!("  ! {w}"), p.ansi[1], false));
        }
        let scroll = selected_line.saturating_sub(height.saturating_sub(4));
        for (n, (text, color, selected)) in lines.iter().skip(scroll).take(height).enumerate() {
            let _ = write!(out, "\x1b[{};1H", top + n + 1);
            if *selected {
                sgr_bg(out, p.selection_background);
                sgr_fg(out, p.selection_foreground.unwrap_or(p.foreground));
            } else {
                sgr_bg(out, p.background);
                sgr_fg(out, *color);
            }
            let text = truncate(text, cols);
            out.push_str(&text);
            if *selected {
                for _ in text.width()..cols {
                    out.push(' ');
                }
            }
            out.push_str("\x1b[0m");
        }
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
            ("1 / 2  [ / ]", "settings / modules page"),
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

/// Modules next to the config file, disabled ones too.
fn scan_modules(config: &std::path::Path) -> (Vec<Manifest>, Vec<String>) {
    odango_config::modules::dir_for(config)
        .map(|d| odango_config::modules::discover_all(&d))
        .unwrap_or_default()
}

/// What a font name resolves to, as a status message.
fn check_font(family: &str) -> (String, Msg) {
    match odango_font::resolve_family(family) {
        None => (
            "Cannot ask fontconfig (fc-match) about fonts.".into(),
            Msg::Bad,
        ),
        Some(r) if !r.found => (
            format!(
                "No font named \u{201c}{family}\u{201d}: {} would be used instead. Names are in `fc-list : family`.",
                r.family
            ),
            Msg::Bad,
        ),
        Some(r) if !r.monospace => (
            format!(
                "{} {} is not fixed-width: text will look uneven.",
                r.family, r.style
            ),
            Msg::Bad,
        ),
        Some(r) => (format!("Font: {} {}", r.family, r.style), Msg::Good),
    }
}

fn row_bool(key: &'static str, v: bool) -> Row {
    Row {
        section: "",
        key,
        label: key,
        kind: Kind::Bool,
        value: Value::Bool(v),
        original: Value::Bool(v),
    }
}

fn row_float(key: &'static str, v: f32, (step, min, max): (f32, f32, f32)) -> Row {
    Row {
        section: "",
        key,
        label: key,
        kind: Kind::Float { step, min, max },
        value: Value::Float(v),
        original: Value::Float(v),
    }
}

fn row_text(key: &'static str, v: String) -> Row {
    Row {
        section: "",
        key,
        label: key,
        kind: Kind::Text,
        value: Value::Text(v.clone()),
        original: Value::Text(v),
    }
}

fn row_choice(key: &'static str, options: &'static [&'static str], v: &str) -> Row {
    Row {
        section: "",
        key,
        label: key,
        kind: Kind::Choice { options },
        value: Value::Choice(v.into()),
        original: Value::Choice(v.into()),
    }
}

/// One line about a setting, shown under the list.
fn describe(key: &str) -> &'static str {
    match key {
        "theme" => "Color theme. ←/→ previews; \"custom\" is the [colors] table in the file.",
        "tab_bar" => "When to show the tab bar: auto (with 2+ tabs), always, never.",
        "tab_bar_position" => "Tab bar at the top or the bottom of the window.",
        "tab_bar_height" => "Tab bar height in pixels (0 = font height + 8).",
        "tab_width" => "Width of one tab in pixels.",
        "pane_gap" => "Pixels between split panes (0 = none).",
        "font_family" => {
            "Font name as in `fc-list : family`. Add a style to pick one: \"HackGen Console NF Bold\"."
        }
        "font_features" => {
            "OpenType features, comma separated: -calt,-liga (no ligatures), ss01 (stylistic set), cv02=1 (variant), zero (slashed 0)."
        }
        "font_size" => "Font size in pixels (times the screen's scale).",
        "padding" => "Space around the terminal, in pixels.",
        "background_opacity" => {
            "1 = opaque; lower lets the desktop show through (going below 1 needs a new window)."
        }
        "background_blur" => {
            "Blur what shows through a translucent window (off = see through clearly; the strength is the compositor's)."
        }
        "background_opacity_cells" => {
            "Colored cell backgrounds (TUIs, ls) get background_opacity too instead of staying opaque."
        }
        "background_image" => "PNG behind the text (empty = none; relative to the config file).",
        "background_image_opacity" => "How strongly the background image shows (0 to 1).",
        "background_image_fit" => {
            "cover (fill, crop), contain (whole image), stretch, tile, center (own size)."
        }
        "line_height" => "Cell height as a multiple of the font's (1.2 = 20% more line spacing).",
        "cell_width" => "Cell width as a multiple of the font's (letter spacing).",
        "bold_is_bright" => "Bold text in the 8 basic colors uses their bright variants.",
        "minimum_contrast" => {
            "Lowest text / background contrast ratio (1 = off, 4.5 = WCAG AA); faint text is adjusted."
        }
        "cursor_style" => "Cursor shape unless the program sets one: block, bar, underline.",
        "font_family_bold" => "Font for bold text (empty = the font's own Bold, else emboldened).",
        "font_family_italic" => {
            "Font for italic text (empty = the font's own Italic, else slanted)."
        }
        "font_family_bold_italic" => "Font for bold italic text (empty = the font's own).",
        "font_synthetic_style" => {
            "Embolden / slant the regular font when the family has no bold / italic face."
        }
        "font_variations" => {
            "Variable font axes, comma separated: wght=450 (weight), wdth=90, slnt=-10."
        }
        "adjust_baseline" => "Pixels to move the text down (negative: up).",
        "adjust_underline_position" => "Pixels to move underlines down (negative: up).",
        "adjust_stroke_thickness" => {
            "Pixels added to underline, strikethrough and box line thickness."
        }
        "cursor_opacity" => "Cursor opacity (below 1 the text under a block cursor shows through).",
        "padding_x" => "Left and right padding in pixels (instead of padding).",
        "padding_y" => "Top and bottom padding in pixels (instead of padding).",
        "padding_balance" => "Center the text, splitting the leftover space over both sides.",
        "window_decorations" => "Title bar drawn by the desktop (where it draws one).",
        "window_title" => "A fixed window title (empty = the running program's).",
        "mouse_hide_while_typing" => {
            "Hide the mouse pointer while typing; moving it brings it back."
        }
        "inactive_pane_dim" => "Fade the panes that don't have focus (0 = not at all).",
        "animation" => "Animate the cursor, scrolling and pane layout changes.",
        "animation_speed" => "Animation speed: 2 = twice as fast.",
        "custom_shader" => "A Shadertoy-style GLSL file drawn over the whole window.",
        "custom_shader_animation" => "Redraw every frame for shaders that use iTime (costs power).",
        "shell" => "Program for new panes (empty = $SHELL).",
        "term" => "TERM for new panes: xterm-odango (odango's terminfo) or e.g. xterm-256color.",
        "prewarm" => {
            "Keep the next window ready in an idle background process: odango opens in a few ms."
        }
        "scroll_lines" => "Lines per mouse wheel step.",
        "cursor_blink" => "Blink the cursor even when the program doesn't ask for it.",
        "cursor_blink_interval_ms" => "Cursor blink interval in milliseconds.",
        "confirm_close" => "Ask before closing a pane, tab or window with programs still running.",
        "enable_modules" => {
            "Run modules (modules/ next to the config). Off by default; each module still asks \
             before it first runs, and again whenever its files change."
        }
        "shell_integration" => {
            "Prompt marks for zsh / bash / fish: jump between prompts, copy output, command notifications."
        }
        "notify_command_seconds" => {
            "Notify when a command that ran this long finishes out of view (0 = off)."
        }
        "dropdown_height" => {
            "Height of the dropdown window (odango quake), as a share of the screen."
        }
        "keybindings" => {
            "Key preset: odango, vim-like (hjkl), tmux (Ctrl+B prefix), wezterm, kitty. [keys] in the file adjusts it."
        }
        _ => "",
    }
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

    #[test]
    fn rows_are_grouped_in_category_order() {
        let mut app = app("");
        assert_eq!(app.rows[0].key, "theme");
        assert!(
            app.rows.iter().all(|r| r.section != "Other"),
            "a row has no category"
        );
        let order: Vec<_> = app
            .rows
            .iter()
            .map(|r| odango_config::categories::place(r.key).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]));
        // Tab goes to the first row of the next section.
        app.selected = 0;
        app.next_section(1);
        assert_eq!(app.rows[app.selected].section, "Font");
        assert_eq!(app.rows[app.selected - 1].section, "Theme");
    }

    fn app(text: &str) -> App {
        // One directory per call: the tests run in parallel.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("odango-settings-{}-{n}", std::process::id()));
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
    fn every_row_is_described() {
        let app = app("");
        for row in &app.rows {
            assert!(!describe(row.key).is_empty(), "{}", row.key);
        }
    }

    #[test]
    fn modules_page_lists_and_toggles() {
        let mut app = app("");
        let dir = odango_config::modules::dir_for(&app.path)
            .unwrap()
            .join("git");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("module.toml"),
            "run = \"x\"\n[actions]\nlazygit = \"Open\"\n",
        )
        .unwrap();
        app.key(Key::Char('2')).unwrap();
        assert_eq!(app.page, Page::Modules);
        app.key(Key::Char('r')).unwrap();
        assert_eq!(app.modules.len(), 1);
        app.key(Key::Char(' ')).unwrap();
        assert!(!app.modules[0].enabled);
        let (on, _) = odango_config::modules::discover(dir.parent().unwrap());
        assert!(on.is_empty());
        app.key(Key::Char('1')).unwrap();
        assert_eq!(app.page, Page::Settings);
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
    fn tab_bar_choices_round_trip() {
        let mut app = app("");
        let mode = app.rows.iter().position(|r| r.key == "tab_bar").unwrap();
        app.selected = mode;
        app.adjust(1);
        assert_eq!(app.rows[mode].value, Value::Choice("always".into()));
        let pos = app
            .rows
            .iter()
            .position(|r| r.key == "tab_bar_position")
            .unwrap();
        app.selected = pos;
        app.adjust(1);
        assert_eq!(app.rows[pos].value, Value::Choice("bottom".into()));
        app.save();
        let (c, w) = Config::parse(&std::fs::read_to_string(&app.path).unwrap()).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.tab_bar, odango_config::TabBar::Always);
        assert_eq!(c.tab_bar_position, odango_config::TabBarPosition::Bottom);
        let _ = std::fs::remove_dir_all(app.path.parent().unwrap());
    }

    #[test]
    fn animation_settings_round_trip() {
        let mut app = app("");
        let speed = app
            .rows
            .iter()
            .position(|r| r.key == "animation_speed")
            .unwrap();
        app.selected = speed;
        for _ in 0..12 {
            app.adjust(1);
        }
        assert_eq!(app.rows[speed].value, Value::Float(2.2));
        let blink = app
            .rows
            .iter()
            .position(|r| r.key == "cursor_blink_interval_ms")
            .unwrap();
        app.selected = blink;
        app.adjust(-1);
        assert_eq!(app.rows[blink].value, Value::Integer(520));
        app.save();
        let (c, w) = Config::parse(&std::fs::read_to_string(&app.path).unwrap()).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.animation_speed, 2.2);
        assert_eq!(c.cursor_blink_interval_ms, 520);
        let text = std::fs::read_to_string(&app.path).unwrap();
        assert!(text.contains("animation_speed = 2.2"), "{text}");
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
