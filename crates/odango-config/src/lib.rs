//! Configuration: built-in defaults, overlaid with
//! `$XDG_CONFIG_HOME/odango/config.toml` (or `$ODANGO_CONFIG`), then the
//! `ODANGO_FONT` / `ODANGO_FONT_SIZE` environment overrides.
//!
//! The file is optional and every key in it is too. Mistakes never stop the
//! terminal from starting: bad values are reported and keep their default.

use std::path::{Path, PathBuf};

pub mod appearance;
pub mod categories;
mod dbus;
pub mod edit;
pub mod keys;
pub mod modules;
pub mod notify;
pub mod themes;
pub mod trust;
mod watch;
pub use watch::watch;

/// 8-bit sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Self((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    /// `self` blended towards `other` by `t` (0 = self, 1 = other).
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }
}

/// How `background_image` covers the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFit {
    /// Scaled to fill the window, cropped to keep its shape.
    #[default]
    Cover,
    /// Scaled to fit inside the window, whole.
    Contain,
    /// Stretched to the window.
    Stretch,
    /// Repeated at its own size.
    Tile,
    /// At its own size in the middle.
    Center,
}

impl ImageFit {
    pub const ALL: [Self; 5] = [
        Self::Cover,
        Self::Contain,
        Self::Stretch,
        Self::Tile,
        Self::Center,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
            Self::Tile => "tile",
            Self::Center => "center",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

/// The cursor's shape when the application does not pick one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
}

impl CursorStyle {
    pub const ALL: [Self; 3] = [Self::Block, Self::Bar, Self::Underline];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Bar => "bar",
            Self::Underline => "underline",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

/// When the tab bar is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabBar {
    /// Only with more than one tab.
    #[default]
    Auto,
    Always,
    Never,
}

impl TabBar {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

/// Where the tab bar sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabBarPosition {
    #[default]
    Top,
    Bottom,
}

impl TabBarPosition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    pub selection_background: Rgb,
    /// `None` keeps the text's own color.
    pub selection_foreground: Option<Rgb>,
    /// ANSI 0-15.
    pub ansi: [Rgb; 16],
    /// Tab bar and split colors; unset ones are mixed from the others.
    pub ui: UiColors,
    /// Colors 16-255 that differ from the standard cube and gray ramp
    /// (`[colors.palette]`).
    pub extended: Vec<(u8, Rgb)>,
}

/// Colors of odango's own interface (`[colors]` keys of the same names).
/// `None` derives the color from the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UiColors {
    pub tab_bar_background: Option<Rgb>,
    pub tab_active_background: Option<Rgb>,
    pub tab_active_foreground: Option<Rgb>,
    pub tab_inactive_foreground: Option<Rgb>,
    /// The gaps between split panes.
    pub split: Option<Rgb>,
}

impl UiColors {
    pub const KEYS: [&str; 5] = [
        "tab_bar_background",
        "tab_active_background",
        "tab_active_foreground",
        "tab_inactive_foreground",
        "split",
    ];

    fn slot(&mut self, key: &str) -> Option<&mut Option<Rgb>> {
        Some(match key {
            "tab_bar_background" => &mut self.tab_bar_background,
            "tab_active_background" => &mut self.tab_active_background,
            "tab_active_foreground" => &mut self.tab_active_foreground,
            "tab_inactive_foreground" => &mut self.tab_inactive_foreground,
            "split" => &mut self.split,
            _ => return None,
        })
    }

    /// The value of `[colors] key` (`None` when unset or not a UI color).
    pub fn get(&self, key: &str) -> Option<Rgb> {
        let mut copy = *self;
        copy.slot(key).and_then(|s| *s)
    }
}

impl Default for Palette {
    /// "Odango": a soft dark theme in the three colors of hanami dango
    /// (sakura pink, rice white, matcha green) on a warm night background.
    fn default() -> Self {
        Self {
            foreground: Rgb::hex(0xe9e2d8),
            background: Rgb::hex(0x1d1a21),
            cursor: Rgb::hex(0xf4a7b9),
            cursor_text: Rgb::hex(0x1d1a21),
            selection_background: Rgb::hex(0x5c4560),
            selection_foreground: None,
            ansi: [
                Rgb::hex(0x2c2833), // black
                Rgb::hex(0xe88a9a), // red
                Rgb::hex(0x9cc98a), // green (matcha)
                Rgb::hex(0xe8c58a), // yellow (kinako)
                Rgb::hex(0x8ab4e8), // blue
                Rgb::hex(0xc99ae0), // magenta
                Rgb::hex(0x88cfc4), // cyan
                Rgb::hex(0xd9d0c4), // white
                Rgb::hex(0x5a5363), // bright black
                Rgb::hex(0xf4a7b9), // bright red (sakura)
                Rgb::hex(0xb7e0a3), // bright green
                Rgb::hex(0xf2d7a6), // bright yellow
                Rgb::hex(0xa9c9f2), // bright blue
                Rgb::hex(0xdcb6ee), // bright magenta
                Rgb::hex(0xa6e3d9), // bright cyan
                Rgb::hex(0xfaf6ef), // bright white (rice)
            ],
            ui: UiColors::default(),
            extended: Vec::new(),
        }
    }
}

impl Palette {
    /// Set one of the 256 colors.
    pub fn set_indexed(&mut self, n: u8, c: Rgb) {
        if n < 16 {
            self.ansi[n as usize] = c;
        } else {
            self.extended.retain(|(i, _)| *i != n);
            self.extended.push((n, c));
        }
    }

    pub fn tab_bar_background(&self) -> Rgb {
        (self.ui.tab_bar_background).unwrap_or(self.background.mix(self.foreground, 0.04))
    }

    pub fn tab_active_background(&self) -> Rgb {
        (self.ui.tab_active_background).unwrap_or(self.background.mix(self.foreground, 0.12))
    }

    pub fn tab_active_foreground(&self) -> Rgb {
        self.ui.tab_active_foreground.unwrap_or(self.foreground)
    }

    pub fn tab_inactive_foreground(&self) -> Rgb {
        (self.ui.tab_inactive_foreground).unwrap_or(self.foreground.mix(self.background, 0.45))
    }

    pub fn split(&self) -> Rgb {
        (self.ui.split).unwrap_or(self.background.mix(self.foreground, 0.16))
    }

    /// Resolve a 256-color index.
    pub fn indexed(&self, i: u8) -> Rgb {
        if i >= 16
            && let Some(&(_, c)) = self.extended.iter().find(|(n, _)| *n == i)
        {
            return c;
        }
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Rgb(v, v, v)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// fontconfig pattern for the primary font.
    pub font_family: String,
    /// OpenType features for shaping: `"calt"`, `"-liga"` (off), `"cv01=2"`.
    pub font_features: Vec<String>,
    /// Font size in logical pixels (multiplied by the window scale factor).
    pub font_size: f32,
    /// Fonts for bold, italic and bold italic text. Unset: the primary
    /// family's own faces (synthesized when it has none).
    pub font_family_bold: Option<String>,
    pub font_family_italic: Option<String>,
    pub font_family_bold_italic: Option<String>,
    /// Embolden / slant the primary face for styles its family lacks.
    pub font_synthetic_style: bool,
    /// Variable font axis values: `"wght=450"`.
    pub font_variations: Vec<String>,
    /// Families for ranges of characters (`[font_codepoint_map]`), first
    /// match first.
    pub font_codepoint_map: Vec<(Vec<std::ops::RangeInclusive<u32>>, String)>,
    /// Logical pixels to move the text down (negative: up).
    pub adjust_baseline: f32,
    /// Logical pixels to move underlines down (negative: up).
    pub adjust_underline_position: f32,
    /// Logical pixels added to underline, strikethrough and box-drawing
    /// line thickness.
    pub adjust_stroke_thickness: f32,
    /// Inner padding in logical pixels.
    pub padding: f32,
    /// Horizontal / vertical padding instead of `padding`.
    pub padding_x: Option<f32>,
    pub padding_y: Option<f32>,
    /// Center the cell grid, splitting the space it leaves over both sides.
    pub padding_balance: bool,
    /// Server-side window decorations (title bar) where the desktop draws them.
    pub window_decorations: bool,
    /// A fixed window title instead of the active pane's.
    pub window_title: Option<String>,
    /// Hide the mouse pointer while typing (it comes back when moved).
    pub mouse_hide_while_typing: bool,
    /// Opacity of the cursor (0-1).
    pub cursor_opacity: f32,
    /// The active colors. With a dark / light theme pair this is one of
    /// `schemes`, picked by [`Config::apply_scheme`].
    pub palette: Palette,
    /// `(dark, light)` palettes when the theme follows the desktop's
    /// light / dark preference.
    pub schemes: Option<Box<(Palette, Palette)>>,
    /// Program to run instead of `$SHELL`.
    pub shell: Option<String>,
    pub scroll_lines: usize,
    /// Blink the cursor even when the application does not ask for it.
    pub cursor_blink: bool,
    /// Ask before closing a pane or window with a program other than the
    /// shell running, a tab with several panes, or a window with several tabs.
    pub confirm_close: bool,
    /// Run modules at all (`modules/`, docs/DESIGN.md §8.11 and §8.16).
    /// Off by default: a module is a program that runs as the user.
    pub enable_modules: bool,
    /// Load odango's shell integration (prompt marks) into zsh, bash and fish.
    pub shell_integration: bool,
    /// `TERM` for shells: `xterm-odango` (odango's own terminfo entry, so
    /// programs know what it supports) or any other name, e.g.
    /// `xterm-256color` for software that only knows the common ones.
    pub term: String,
    /// Keep the next window ready in a background process (GPU driver,
    /// fonts and shell already started), so `odango` opens in a few
    /// milliseconds. Costs one idle process.
    pub prewarm: bool,
    /// Notify when a command that ran at least this long finishes while its
    /// pane is not in view (needs shell integration); 0 turns it off.
    pub notify_command_seconds: f32,
    /// Opacity of the default background (0 = clear, 1 = opaque). Takes
    /// effect at startup when it is below 1 (the window needs an alpha
    /// channel); later changes only change the amount.
    pub background_opacity: f32,
    /// Ask the compositor to blur what is behind a translucent window.
    pub background_blur: bool,
    /// Make cells with a background color of their own (TUIs, `ls`
    /// colors) as translucent as the default background, not opaque.
    pub background_opacity_cells: bool,
    /// PNG drawn behind the text; relative paths are relative to the config
    /// file's directory.
    pub background_image: Option<PathBuf>,
    /// Opacity of `background_image` over the background color.
    pub background_image_opacity: f32,
    pub background_image_fit: ImageFit,
    /// How much to fade the panes that do not have focus (0 = not at all).
    pub inactive_pane_dim: f32,
    /// Animate the cursor, scrolling and pane layout changes.
    pub animation: bool,
    /// Speed multiplier for the animations: 2 = twice as fast.
    pub animation_speed: f32,
    /// Cursor blink interval in milliseconds.
    pub cursor_blink_interval_ms: u32,
    /// The cursor's shape unless the application sets one (DECSCUSR).
    pub cursor_style: CursorStyle,
    /// Cell height as a multiple of the font's line height.
    pub line_height: f32,
    /// Cell width as a multiple of the font's advance (letter spacing).
    pub cell_width: f32,
    /// Draw bold text in the 8 basic colors with their bright variants.
    pub bold_is_bright: bool,
    /// Lowest contrast ratio (1-21, WCAG) between text and its background;
    /// text below it is lightened or darkened. 1 = off.
    pub minimum_contrast: f32,
    /// When to show the tab bar.
    pub tab_bar: TabBar,
    /// Top or bottom of the window.
    pub tab_bar_position: TabBarPosition,
    /// Logical height of the tab bar (0 = font height + 8).
    pub tab_bar_height: f32,
    /// Logical width of one tab.
    pub tab_width: f32,
    /// Logical width of the gaps between panes (0 = none).
    pub pane_gap: f32,
    /// Post-processing shader (GLSL with a Shadertoy-style `mainImage`);
    /// relative paths are relative to the config file's directory.
    pub custom_shader: Option<PathBuf>,
    /// Redraw continuously while a custom shader is set, for shaders that
    /// animate with `iTime` (costs a frame per vsync).
    pub custom_shader_animation: bool,
    /// Height of a dropdown window (`--dropdown`, `odango quake`) as a
    /// fraction of the screen.
    pub dropdown_height: f32,
    /// The keybinding preset (`odango`, `vim-like`, `tmux`, `wezterm`, `kitty`)
    /// that `[keys]` adjusts.
    pub keybindings: String,
    pub keys: keys::Keybindings,
    /// Files merged in with `config_file` (watched for changes too).
    pub config_files: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: "monospace".into(),
            font_features: Vec::new(),
            font_size: 16.0,
            font_family_bold: None,
            font_family_italic: None,
            font_family_bold_italic: None,
            font_synthetic_style: true,
            font_variations: Vec::new(),
            font_codepoint_map: Vec::new(),
            adjust_baseline: 0.0,
            adjust_underline_position: 0.0,
            adjust_stroke_thickness: 0.0,
            padding: 12.0,
            padding_x: None,
            padding_y: None,
            padding_balance: false,
            window_decorations: true,
            window_title: None,
            mouse_hide_while_typing: false,
            cursor_opacity: 1.0,
            palette: Palette::default(),
            schemes: None,
            shell: None,
            scroll_lines: 3,
            cursor_blink: false,
            confirm_close: true,
            enable_modules: false,
            shell_integration: true,
            term: "xterm-odango".to_owned(),
            prewarm: true,
            notify_command_seconds: 10.0,
            background_opacity: 1.0,
            background_blur: false,
            background_opacity_cells: false,
            background_image: None,
            background_image_opacity: 1.0,
            background_image_fit: ImageFit::Cover,
            inactive_pane_dim: 0.2,
            animation: true,
            animation_speed: 1.0,
            cursor_blink_interval_ms: 530,
            cursor_style: CursorStyle::Block,
            line_height: 1.0,
            cell_width: 1.0,
            bold_is_bright: true,
            minimum_contrast: 1.0,
            tab_bar: TabBar::Auto,
            tab_bar_position: TabBarPosition::Top,
            tab_bar_height: 0.0,
            tab_width: 150.0,
            pane_gap: 3.0,
            custom_shader: None,
            custom_shader_animation: false,
            dropdown_height: 0.5,
            keybindings: "odango".into(),
            keys: keys::Keybindings::default(),
            config_files: Vec::new(),
        }
    }
}

impl Config {
    /// Where the config file is looked for.
    pub fn path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("ODANGO_CONFIG") {
            return Some(p.into());
        }
        let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
        };
        Some(base.join("odango").join("config.toml"))
    }

    /// Defaults, the config file, then environment overrides. Problems are
    /// printed to stderr and otherwise ignored.
    pub fn load() -> Self {
        let mut c = Self::default();
        if let Some(path) = Self::path() {
            match Self::read(&path) {
                Ok(Some((file, warnings))) => {
                    c = file;
                    for w in warnings {
                        eprintln!("odango: {}: {w}", path.display());
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("odango: {}: {e}", path.display()),
            }
        }
        c.apply_env();
        c
    }

    /// Re-read the file for a hot reload. `Err` keeps the current config.
    pub fn reload() -> Result<(Self, Vec<String>), String> {
        let path = Self::path().ok_or("no config path")?;
        let (mut c, warnings) = Self::read(&path)?.unwrap_or_default();
        c.apply_env();
        Ok((c, warnings))
    }

    /// Whether the colors follow the desktop's light / dark preference.
    pub fn follows_system(&self) -> bool {
        self.schemes.is_some()
    }

    /// Pick the dark or light palette (no-op without a theme pair).
    pub fn apply_scheme(&mut self, dark: bool) {
        if let Some(pair) = &self.schemes {
            self.palette = if dark { pair.0.clone() } else { pair.1.clone() };
        }
    }

    /// `Ok(None)` when there is no file.
    fn read(path: &Path) -> Result<Option<(Self, Vec<String>)>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let mut table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        let mut w = Vec::new();
        let mut files = Vec::new();
        include_files(&mut table, path, &mut files, &mut w, 0);
        let (mut c, more) = Self::parse_table(table)?;
        w.extend(more);
        c.config_files = files;
        if let Some(shader) = &c.custom_shader {
            c.custom_shader = Some(resolve_path(&shader.to_string_lossy(), path));
        }
        if let Some(image) = &c.background_image {
            c.background_image = Some(resolve_path(&image.to_string_lossy(), path));
        }
        Ok(Some((c, w)))
    }

    /// Parse config file text over the defaults. Unknown keys and bad values
    /// become warnings; only a TOML syntax error fails.
    pub fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        Self::parse_table(table)
    }

    fn parse_table(table: toml::Table) -> Result<(Self, Vec<String>), String> {
        let mut c = Self::default();
        let mut w = Vec::new();
        // The theme first, so `[colors]` can adjust it.
        if let Some(theme) = table.get("theme") {
            c.parse_theme(theme, &mut w);
        }
        // The preset before `[keys]`, which adjusts it.
        if let Some(value) = table.get("keybindings") {
            match value
                .as_str()
                .and_then(|n| Some((n, keys::Keybindings::preset(n)?)))
            {
                Some((name, preset)) => {
                    c.keybindings = name.into();
                    c.keys = preset;
                }
                None => w.push(format!(
                    "keybindings must be one of {}",
                    keys::PRESETS.join(", ")
                )),
            }
        }
        for (key, value) in &table {
            match key.as_str() {
                "theme" | "keybindings" => {}
                "font_family" => set(&mut c.font_family, string(value), key, &mut w),
                "font_features" => {
                    let list = value.as_array().and_then(|a| {
                        a.iter()
                            .map(|v| v.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    });
                    match list {
                        Some(list) => c.font_features = list,
                        None => w.push("`font_features` must be a list of strings".into()),
                    }
                }
                "font_size" => set(&mut c.font_size, number(value, 1.0..=500.0), key, &mut w),
                "font_family_bold" => set(&mut c.font_family_bold, opt_string(value), key, &mut w),
                "font_family_italic" => {
                    set(&mut c.font_family_italic, opt_string(value), key, &mut w)
                }
                "font_family_bold_italic" => {
                    set(&mut c.font_family_bold_italic, opt_string(value), key, &mut w)
                }
                "font_synthetic_style" => {
                    set(&mut c.font_synthetic_style, value.as_bool(), key, &mut w)
                }
                "font_variations" => {
                    let list = value.as_array().and_then(|a| {
                        a.iter()
                            .map(|v| v.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    });
                    match list {
                        Some(list) => c.font_variations = list,
                        None => w.push("`font_variations` must be a list of strings".into()),
                    }
                }
                "font_codepoint_map" => match value.as_table() {
                    Some(t) => {
                        c.font_codepoint_map.clear();
                        for (ranges, family) in t {
                            match (parse_codepoints(ranges), family.as_str()) {
                                (Some(r), Some(f)) => {
                                    c.font_codepoint_map.push((r, f.to_owned()))
                                }
                                (None, _) => w.push(format!(
                                    "font_codepoint_map: bad ranges `{ranges}` (use \"U+E000-U+F8FF,U+2500\")"
                                )),
                                (_, None) => w.push(format!(
                                    "font_codepoint_map: `{ranges}` must name a font family"
                                )),
                            }
                        }
                    }
                    None => w.push("`font_codepoint_map` must be a table".into()),
                },
                "adjust_baseline" => {
                    set(&mut c.adjust_baseline, number(value, -50.0..=50.0), key, &mut w)
                }
                "adjust_underline_position" => set(
                    &mut c.adjust_underline_position,
                    number(value, -50.0..=50.0),
                    key,
                    &mut w,
                ),
                "adjust_stroke_thickness" => set(
                    &mut c.adjust_stroke_thickness,
                    number(value, -10.0..=20.0),
                    key,
                    &mut w,
                ),
                "padding" => set(&mut c.padding, number(value, 0.0..=500.0), key, &mut w),
                "padding_x" => set(
                    &mut c.padding_x,
                    number(value, 0.0..=500.0).map(Some),
                    key,
                    &mut w,
                ),
                "padding_y" => set(
                    &mut c.padding_y,
                    number(value, 0.0..=500.0).map(Some),
                    key,
                    &mut w,
                ),
                "padding_balance" => set(&mut c.padding_balance, value.as_bool(), key, &mut w),
                "window_decorations" => {
                    set(&mut c.window_decorations, value.as_bool(), key, &mut w)
                }
                "window_title" => set(&mut c.window_title, opt_string(value), key, &mut w),
                "mouse_hide_while_typing" => {
                    set(&mut c.mouse_hide_while_typing, value.as_bool(), key, &mut w)
                }
                "cursor_opacity" => {
                    set(&mut c.cursor_opacity, number(value, 0.0..=1.0), key, &mut w)
                }
                // Read by `read` (other files merged into this one).
                "config_file" => {}
                "shell" => set(&mut c.shell, string(value).map(Some), key, &mut w),
                "scroll_lines" => set(
                    &mut c.scroll_lines,
                    number(value, 1.0..=100.0).map(|n| n as usize),
                    key,
                    &mut w,
                ),
                "cursor_blink" => set(&mut c.cursor_blink, value.as_bool(), key, &mut w),
                "confirm_close" => set(&mut c.confirm_close, value.as_bool(), key, &mut w),
                "enable_modules" => set(&mut c.enable_modules, value.as_bool(), key, &mut w),
                "shell_integration" => set(&mut c.shell_integration, value.as_bool(), key, &mut w),
                "term" => set(
                    &mut c.term,
                    string(value).filter(|t| !t.is_empty() && !t.contains(['/', '\0'])),
                    key,
                    &mut w,
                ),
                "prewarm" => set(&mut c.prewarm, value.as_bool(), key, &mut w),
                "notify_command_seconds" => set(
                    &mut c.notify_command_seconds,
                    number(value, 0.0..=86400.0),
                    key,
                    &mut w,
                ),
                "background_opacity" => set(
                    &mut c.background_opacity,
                    number(value, 0.0..=1.0),
                    key,
                    &mut w,
                ),
                "background_blur" => set(&mut c.background_blur, value.as_bool(), key, &mut w),
                "background_opacity_cells" => {
                    set(&mut c.background_opacity_cells, value.as_bool(), key, &mut w)
                }
                "background_image" => match value.as_str() {
                    Some("") => c.background_image = None,
                    // Resolved against the file's directory in `read`.
                    Some(p) => c.background_image = Some(PathBuf::from(p)),
                    None => w.push("`background_image` must be a path".into()),
                },
                "background_image_opacity" => set(
                    &mut c.background_image_opacity,
                    number(value, 0.0..=1.0),
                    key,
                    &mut w,
                ),
                "background_image_fit" => match value.as_str().and_then(ImageFit::parse) {
                    Some(v) => c.background_image_fit = v,
                    None => w.push(
                        "`background_image_fit` must be \"cover\", \"contain\", \"stretch\", \"tile\" or \"center\""
                            .into(),
                    ),
                },
                "cursor_style" => match value.as_str().and_then(CursorStyle::parse) {
                    Some(v) => c.cursor_style = v,
                    None => w.push(
                        "`cursor_style` must be \"block\", \"bar\" or \"underline\"".into(),
                    ),
                },
                "line_height" => set(&mut c.line_height, number(value, 0.5..=3.0), key, &mut w),
                "cell_width" => set(&mut c.cell_width, number(value, 0.5..=3.0), key, &mut w),
                "bold_is_bright" => set(&mut c.bold_is_bright, value.as_bool(), key, &mut w),
                "minimum_contrast" => set(
                    &mut c.minimum_contrast,
                    number(value, 1.0..=21.0),
                    key,
                    &mut w,
                ),
                "inactive_pane_dim" => set(
                    &mut c.inactive_pane_dim,
                    number(value, 0.0..=1.0),
                    key,
                    &mut w,
                ),
                "animation" => set(&mut c.animation, value.as_bool(), key, &mut w),
                "animation_speed" => set(
                    &mut c.animation_speed,
                    number(value, 0.1..=5.0),
                    key,
                    &mut w,
                ),
                "cursor_blink_interval_ms" => set(
                    &mut c.cursor_blink_interval_ms,
                    number(value, 100.0..=5000.0).map(|n| n as u32),
                    key,
                    &mut w,
                ),
                "tab_bar" => match value.as_str().and_then(TabBar::parse) {
                    Some(v) => c.tab_bar = v,
                    None => w.push("`tab_bar` must be \"auto\", \"always\" or \"never\"".into()),
                },
                "tab_bar_position" => match value.as_str().and_then(TabBarPosition::parse) {
                    Some(v) => c.tab_bar_position = v,
                    None => w.push("`tab_bar_position` must be \"top\" or \"bottom\"".into()),
                },
                "tab_bar_height" => set(
                    &mut c.tab_bar_height,
                    number(value, 0.0..=100.0),
                    key,
                    &mut w,
                ),
                "tab_width" => set(&mut c.tab_width, number(value, 40.0..=400.0), key, &mut w),
                "pane_gap" => set(&mut c.pane_gap, number(value, 0.0..=32.0), key, &mut w),
                "custom_shader" => match value.as_str() {
                    Some("") => c.custom_shader = None,
                    // Resolved against the file's directory in `read`.
                    Some(p) => c.custom_shader = Some(PathBuf::from(p)),
                    None => w.push("`custom_shader` must be a path".into()),
                },
                "custom_shader_animation" => {
                    set(&mut c.custom_shader_animation, value.as_bool(), key, &mut w)
                }
                "dropdown_height" => set(
                    &mut c.dropdown_height,
                    number(value, 0.1..=1.0),
                    key,
                    &mut w,
                ),
                "keys" => match value.as_table() {
                    Some(t) => c.keys.parse(t, &mut w),
                    None => w.push("`keys` must be a table".into()),
                },
                "colors" => match value.as_table() {
                    Some(t) => {
                        c.palette.parse(t, &mut w);
                        if let Some(pair) = &mut c.schemes {
                            // Warnings were already reported once.
                            pair.0.parse(t, &mut Vec::new());
                            pair.1.parse(t, &mut Vec::new());
                        }
                    }
                    None => w.push("`colors` must be a table".into()),
                },
                _ => w.push(format!("unknown key `{key}`")),
            }
        }
        Ok((c, w))
    }

    /// `theme = "name"` or `theme = { dark = "name", light = "name" }`.
    fn parse_theme(&mut self, value: &toml::Value, w: &mut Vec<String>) {
        if let Some(name) = value.as_str() {
            if let Some(p) = load_theme(name, w) {
                self.palette = p;
            }
            return;
        }
        let Some(t) = value.as_table() else {
            w.push("`theme` must be a name or { dark = \"…\", light = \"…\" }".into());
            return;
        };
        let pick = |key: &str, w: &mut Vec<String>| match t.get(key).and_then(|v| v.as_str()) {
            Some(name) => load_theme(name, w),
            None => {
                w.push(format!("`theme.{key}` must be a theme name"));
                None
            }
        };
        let (Some(dark), Some(light)) = (pick("dark", w), pick("light", w)) else {
            return;
        };
        for key in t.keys().filter(|k| *k != "dark" && *k != "light") {
            w.push(format!("unknown key `theme.{key}`"));
        }
        self.palette = dark.clone();
        self.schemes = Some(Box::new((dark, light)));
    }

    fn apply_env(&mut self) {
        if let Ok(f) = std::env::var("ODANGO_FONT") {
            self.font_family = f;
        }
        if let Some(s) = std::env::var("ODANGO_FONT_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
        {
            self.font_size = s;
        }
    }
}

impl Palette {
    fn parse(&mut self, t: &toml::Table, w: &mut Vec<String>) {
        for (key, value) in t {
            let slot = match key.as_str() {
                "foreground" => &mut self.foreground,
                "background" => &mut self.background,
                "cursor" => &mut self.cursor,
                "cursor_text" => &mut self.cursor_text,
                "selection_background" => &mut self.selection_background,
                "selection_foreground" => {
                    set(
                        &mut self.selection_foreground,
                        color(value).map(Some),
                        key,
                        w,
                    );
                    continue;
                }
                "palette" => {
                    match value.as_table() {
                        Some(t) => {
                            for (n, v) in t {
                                match (n.parse::<u8>(), color(v)) {
                                    (Ok(n), Some(c)) => self.set_indexed(n, c),
                                    _ => w.push(format!(
                                        "`colors.palette.{n}`: expected 0-255 = \"#rrggbb\""
                                    )),
                                }
                            }
                        }
                        None => w.push("`colors.palette` must be a table of index = color".into()),
                    }
                    continue;
                }
                "ansi" => {
                    match value.as_array() {
                        Some(a) if a.len() == 16 => {
                            for (i, v) in a.iter().enumerate() {
                                set(&mut self.ansi[i], color(v), &format!("colors.ansi[{i}]"), w);
                            }
                        }
                        _ => w.push("`colors.ansi` must be a list of 16 colors".into()),
                    }
                    continue;
                }
                k => {
                    match self.ui.slot(k) {
                        // "" unsets it (back to the derived color).
                        Some(slot) if value.as_str() == Some("") => *slot = None,
                        Some(slot) => set(slot, color(value).map(Some), &format!("colors.{k}"), w),
                        None => w.push(format!("unknown key `colors.{key}`")),
                    }
                    continue;
                }
            };
            set(slot, color(value), &format!("colors.{key}"), w);
        }
    }
}

/// A bundled theme, or `themes/<name>.toml` next to the config file.
/// A theme by name: bundled, or `themes/<name>.toml` next to the config.
pub fn theme(name: &str) -> Option<Palette> {
    load_theme(name, &mut Vec::new())
}

/// Names of every theme: the bundled ones, then the user's and Ghostty's
/// (sorted).
pub fn theme_names() -> Vec<String> {
    let mut names: Vec<String> = themes::BUILTIN.iter().map(|s| s.to_string()).collect();
    let mut dirs: Vec<PathBuf> = Config::path()
        .and_then(|p| Some(p.parent()?.join("themes")))
        .into_iter()
        .collect();
    dirs.extend(ghostty_theme_dirs());
    let mut user = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            if !e.path().is_file() {
                continue;
            }
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            let name = name.strip_suffix(".toml").unwrap_or(&name).to_owned();
            if !name.starts_with('.') && !names.contains(&name) && !user.contains(&name) {
                user.push(name);
            }
        }
    }
    user.sort();
    names.extend(user);
    names
}

fn load_theme(name: &str, w: &mut Vec<String>) -> Option<Palette> {
    if let Some(p) = themes::builtin(name) {
        return Some(p);
    }
    let candidates = theme_files(name);
    let Some(file) = candidates.iter().find(|f| f.is_file()) else {
        w.push(format!(
            "unknown theme `{name}` (`odango themes` lists them; or create {})",
            candidates
                .first()
                .map_or("themes/<name>.toml".into(), |f| f.display().to_string())
        ));
        return None;
    };
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            w.push(format!("{}: {e}", file.display()));
            return None;
        }
    };
    let mut theme_warnings = Vec::new();
    // TOML (`[colors]` keys) unless it reads as a Ghostty theme file.
    let p = match text.parse::<toml::Table>() {
        Ok(table) if !table.contains_key("palette") || table["palette"].is_table() => {
            let mut p = Palette::default();
            p.parse(&table, &mut theme_warnings);
            p
        }
        _ => themes::ghostty_theme(&text, &mut theme_warnings),
    };
    w.extend(
        theme_warnings
            .into_iter()
            .map(|m| format!("{}: {m}", file.display())),
    );
    Some(p)
}

/// Where a theme that is not bundled may be: a path, or a name in
/// odango's `themes/` (`.toml` or a Ghostty file) and Ghostty's theme
/// directories.
fn theme_files(name: &str) -> Vec<PathBuf> {
    if name.contains('/') {
        let base = Config::path().unwrap_or_default();
        return vec![resolve_path(name, &base)];
    }
    let mut out = Vec::new();
    if let Some(dir) = Config::path().and_then(|p| Some(p.parent()?.join("themes"))) {
        out.push(dir.join(format!("{name}.toml")));
        out.push(dir.join(name));
    }
    for dir in ghostty_theme_dirs() {
        out.push(dir.join(name));
    }
    out
}

/// Ghostty's theme directories: the user's, and those of an installed
/// Ghostty (`$GHOSTTY_RESOURCES_DIR`, the XDG data dirs).
fn ghostty_theme_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")));
    if let Some(c) = config {
        dirs.push(c.join("ghostty").join("themes"));
    }
    if let Some(r) = std::env::var_os("GHOSTTY_RESOURCES_DIR") {
        dirs.push(PathBuf::from(r).join("themes"));
    }
    let data =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for d in data.split(':').filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d).join("ghostty").join("themes"));
    }
    dirs
}

/// Merge the files named by `config_file` into `table` (theirs win, tables
/// merge key by key), in order, recursively. `?path` may be missing.
fn include_files(
    table: &mut toml::Table,
    from: &Path,
    files: &mut Vec<PathBuf>,
    w: &mut Vec<String>,
    depth: usize,
) {
    let Some(list) = table.remove("config_file") else {
        return;
    };
    let names: Vec<String> = match list {
        toml::Value::String(s) => vec![s],
        toml::Value::Array(a) => a
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => {
            w.push("`config_file` must be a path or a list of paths".into());
            return;
        }
    };
    if depth >= 8 {
        w.push("config_file: nested too deeply".into());
        return;
    }
    for name in names {
        let (optional, name) = match name.strip_prefix('?') {
            Some(n) => (true, n),
            None => (false, name.as_str()),
        };
        let path = resolve_path(name, from);
        if files.contains(&path) {
            continue;
        }
        files.push(path.clone());
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                if !(optional && e.kind() == std::io::ErrorKind::NotFound) {
                    w.push(format!("config_file {}: {e}", path.display()));
                }
                continue;
            }
        };
        let mut sub: toml::Table = match text.parse() {
            Ok(t) => t,
            Err(e) => {
                w.push(format!("config_file {}: {e}", path.display()));
                continue;
            }
        };
        include_files(&mut sub, &path, files, w, depth + 1);
        merge_tables(table, sub);
    }
}

fn merge_tables(into: &mut toml::Table, from: toml::Table) {
    for (k, v) in from {
        match (into.get_mut(&k), v) {
            (Some(toml::Value::Table(a)), toml::Value::Table(b)) => merge_tables(a, b),
            (_, v) => {
                into.insert(k, v);
            }
        }
    }
}

fn set<T>(slot: &mut T, value: Option<T>, key: &str, w: &mut Vec<String>) {
    match value {
        Some(v) => *slot = v,
        None => w.push(format!("invalid value for `{key}`")),
    }
}

fn string(v: &toml::Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// A string where `""` means unset.
fn opt_string(v: &toml::Value) -> Option<Option<String>> {
    v.as_str().map(|s| (!s.is_empty()).then(|| s.to_owned()))
}

/// `"U+E000-U+F8FF,U+2500"` (or bare hex) as code point ranges.
pub fn parse_codepoints(s: &str) -> Option<Vec<std::ops::RangeInclusive<u32>>> {
    let point = |p: &str| {
        let p = p.trim();
        let hex = p
            .strip_prefix("U+")
            .or_else(|| p.strip_prefix("u+"))
            .or_else(|| p.strip_prefix("0x"))
            .unwrap_or(p);
        u32::from_str_radix(hex, 16).ok().filter(|&c| c <= 0x10ffff)
    };
    s.split(',')
        .map(|part| match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (point(a)?, point(b)?);
                (a <= b).then_some(a..=b)
            }
            None => point(part).map(|c| c..=c),
        })
        .collect()
}

fn number(v: &toml::Value, range: std::ops::RangeInclusive<f64>) -> Option<f32> {
    let n = v.as_float().or_else(|| v.as_integer().map(|i| i as f64))?;
    range.contains(&n).then_some(n as f32)
}

/// `"#rrggbb"` or `"#rgb"`.
fn color(v: &toml::Value) -> Option<Rgb> {
    let hex = v.as_str()?.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(Rgb::hex(n)),
        3 => {
            let d = |s: u32| ((n >> s) & 0xf) as u8 * 0x11;
            Some(Rgb(d(8), d(4), d(0)))
        }
        _ => None,
    }
}

/// `~/x` from the home directory, `x` from the config file's directory.
fn resolve_path(p: &str, config: &Path) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let p = PathBuf::from(p);
    if p.is_absolute() {
        return p;
    }
    config.parent().map_or(p.clone(), |dir| dir.join(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_like_keys() {
        let (c, w) = Config::parse(
            r##"
            font_family_bold = "Iosevka Heavy"
            font_family_italic = ""
            font_synthetic_style = false
            font_variations = ["wght=450"]
            adjust_baseline = -1
            padding_x = 20
            padding_balance = true
            window_decorations = false
            window_title = "work"
            mouse_hide_while_typing = true
            cursor_opacity = 0.5
            [font_codepoint_map]
            "U+E000-U+F8FF,U+F0000-U+FFFFD" = "Symbols Nerd Font Mono"
            "2500" = "DejaVu Sans Mono"
            [colors.palette]
            1 = "#ff0000"
            200 = "#123456"
            "##,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.font_family_bold.as_deref(), Some("Iosevka Heavy"));
        assert_eq!(c.font_family_italic, None);
        assert!(!c.font_synthetic_style);
        assert_eq!(c.font_variations, ["wght=450"]);
        assert_eq!(c.adjust_baseline, -1.0);
        assert_eq!((c.padding_x, c.padding_y), (Some(20.0), None));
        assert!(c.padding_balance && !c.window_decorations && c.mouse_hide_while_typing);
        assert_eq!(c.window_title.as_deref(), Some("work"));
        assert_eq!(c.cursor_opacity, 0.5);
        let nerd = c
            .font_codepoint_map
            .iter()
            .find(|(_, f)| f == "Symbols Nerd Font Mono")
            .unwrap();
        assert_eq!(nerd.0, [0xe000..=0xf8ff, 0xf0000..=0xffffd]);
        assert_eq!(c.palette.ansi[1], Rgb(255, 0, 0));
        assert_eq!(c.palette.indexed(200), Rgb::hex(0x123456));
        assert_eq!(c.palette.indexed(201), Palette::default().indexed(201));

        assert_eq!(
            parse_codepoints("U+41,U+43-U+44"),
            Some(vec![0x41..=0x41, 0x43..=0x44])
        );
        assert_eq!(parse_codepoints("U+42-U+41"), None);
        assert_eq!(parse_codepoints("zz"), None);
    }

    #[test]
    fn config_file_includes_merge_over_the_file() {
        let dir = std::env::temp_dir().join(format!("odango-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "config_file = [\"colors.toml\", \"?missing.toml\"]\nfont_size = 13\n[colors]\nforeground = \"#111111\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("colors.toml"),
            "padding = 3\n[colors]\nbackground = \"#222222\"\n",
        )
        .unwrap();
        let (c, w) = Config::read(&dir.join("config.toml")).unwrap().unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.font_size, c.padding), (13.0, 3.0));
        // Tables merge key by key.
        assert_eq!(c.palette.foreground, Rgb::hex(0x111111));
        assert_eq!(c.palette.background, Rgb::hex(0x222222));
        assert_eq!(c.config_files.len(), 2);
        // A required file that is missing is reported.
        std::fs::write(dir.join("config.toml"), "config_file = \"nope.toml\"\n").unwrap();
        let (_, w) = Config::read(&dir.join("config.toml")).unwrap().unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn appearance_keys() {
        let (c, w) = Config::parse(
            r##"
            background_opacity_cells = true
            background_image = "wall.png"
            background_image_opacity = 0.3
            background_image_fit = "tile"
            cursor_style = "bar"
            line_height = 1.2
            cell_width = 1.1
            bold_is_bright = false
            minimum_contrast = 4.5
            [colors]
            tab_bar_background = "#101010"
            split = "#ff0000"
            "##,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!(c.background_opacity_cells);
        assert_eq!(c.background_image, Some(PathBuf::from("wall.png")));
        assert_eq!(c.background_image_opacity, 0.3);
        assert_eq!(c.background_image_fit, ImageFit::Tile);
        assert_eq!(c.cursor_style, CursorStyle::Bar);
        assert_eq!((c.line_height, c.cell_width), (1.2, 1.1));
        assert!(!c.bold_is_bright);
        assert_eq!(c.minimum_contrast, 4.5);
        assert_eq!(c.palette.tab_bar_background(), Rgb(16, 16, 16));
        assert_eq!(c.palette.split(), Rgb(255, 0, 0));
        // Unset UI colors are mixed from the palette.
        let p = Palette::default();
        assert_eq!(p.tab_active_foreground(), p.foreground);
        assert_eq!(p.split(), p.background.mix(p.foreground, 0.16));

        let (_, w) = Config::parse(
            "background_image_fit = \"zoom\"\ncursor_style = 1\nline_height = 9\n[colors]\nsplit = 3",
        )
        .unwrap();
        assert_eq!(w.len(), 4, "{w:?}");
    }

    #[test]
    fn shader_paths() {
        let cfg = Path::new("/home/me/.config/odango/config.toml");
        assert_eq!(
            resolve_path("shaders/crt.glsl", cfg),
            Path::new("/home/me/.config/odango/shaders/crt.glsl")
        );
        assert_eq!(resolve_path("/x.glsl", cfg), Path::new("/x.glsl"));
    }

    #[test]
    fn keybinding_presets() {
        use keys::{Action, KeyCombo};
        let key = |k: &str| KeyCombo::parse(k).unwrap();
        // `[keys]` adjusts the preset.
        let (c, w) =
            Config::parse("keybindings = \"tmux\"\n[keys]\n\"ctrl+b t\" = \"new_tab\"\n").unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.keybindings, "tmux");
        assert_eq!(
            c.keys.lookup_sequence(&key("ctrl+b"), &key("t")),
            Some(Action::NewTab)
        );
        assert_eq!(
            c.keys.lookup_sequence(&key("ctrl+b"), &key("c")),
            Some(Action::NewTab)
        );
        let (c, w) = Config::parse("keybindings = \"emacs\"").unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(c.keybindings, "odango");
    }

    #[test]
    fn empty_file_is_the_defaults() {
        let (c, w) = Config::parse("").unwrap();
        assert!(w.is_empty());
        assert_eq!(c.font_size, Config::default().font_size);
    }

    #[test]
    fn animation_speed_and_blink_interval() {
        let (c, w) =
            Config::parse("animation_speed = 0.5\ncursor_blink_interval_ms = 800").unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.animation_speed, 0.5);
        assert_eq!(c.cursor_blink_interval_ms, 800);
        let (c, w) = Config::parse("animation_speed = 0\ncursor_blink_interval_ms = 10").unwrap();
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(c.animation_speed, Config::default().animation_speed);
        assert_eq!(
            c.cursor_blink_interval_ms,
            Config::default().cursor_blink_interval_ms
        );
    }

    #[test]
    fn tab_bar_and_layout_options() {
        let (c, w) = Config::parse(
            r#"
            tab_bar = "always"
            tab_bar_position = "bottom"
            tab_bar_height = 30
            tab_width = 180
            pane_gap = 0
            "#,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.tab_bar, TabBar::Always);
        assert_eq!(c.tab_bar_position, TabBarPosition::Bottom);
        assert_eq!(c.tab_bar_height, 30.0);
        assert_eq!(c.tab_width, 180.0);
        assert_eq!(c.pane_gap, 0.0);
        let (c, w) =
            Config::parse("tab_bar = \"sometimes\"\ntab_bar_position = \"left\"\ntab_width = 10")
                .unwrap();
        assert_eq!(w.len(), 3, "{w:?}");
        assert_eq!(c.tab_bar, TabBar::Auto);
        assert_eq!(c.tab_bar_position, TabBarPosition::Top);
        assert_eq!(c.tab_width, Config::default().tab_width);
    }

    #[test]
    fn dropdown_height() {
        let (c, w) = Config::parse("dropdown_height = 0.75").unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.dropdown_height, 0.75);
        // Out of range warns and keeps the default.
        let (c, w) = Config::parse("dropdown_height = 0").unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(c.dropdown_height, Config::default().dropdown_height);
    }

    #[test]
    fn values_and_colors() {
        let (c, w) = Config::parse(
            r##"
            font_family = "HackGen Console NF"
            font_size = 13.5
            padding = 4
            cursor_blink = true
            [colors]
            background = "#000"
            selection_foreground = "#ffffff"
            "##,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.font_family, "HackGen Console NF");
        assert_eq!(c.font_size, 13.5);
        assert_eq!(c.padding, 4.0);
        assert!(c.cursor_blink);
        assert_eq!(c.palette.background, Rgb(0, 0, 0));
        assert_eq!(c.palette.selection_foreground, Some(Rgb(255, 255, 255)));
    }

    #[test]
    fn mistakes_warn_and_keep_defaults() {
        let (c, w) = Config::parse(
            r##"
            font_size = "big"
            nonsense = 1
            [colors]
            foreground = "red"
            ansi = ["#000"]
            "##,
        )
        .unwrap();
        assert_eq!(w.len(), 4, "{w:?}");
        assert_eq!(c.font_size, Config::default().font_size);
        assert_eq!(c.palette.foreground, Palette::default().foreground);
    }

    #[test]
    fn themes_and_overrides() {
        let (c, w) = Config::parse(
            r##"
            theme = "nord"
            [colors]
            cursor = "#ff0000"
            "##,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        let nord = themes::builtin("nord").unwrap();
        assert_eq!(c.palette.background, nord.background);
        assert_eq!(c.palette.cursor, Rgb(255, 0, 0));
        assert!(!c.follows_system());

        let (mut c, w) = Config::parse(
            r##"
            theme = { dark = "odango", light = "odango-light" }
            [colors]
            cursor = "#00ff00"
            "##,
        )
        .unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!(c.follows_system());
        assert_eq!(c.palette.background, Palette::default().background);
        c.apply_scheme(false);
        let light = themes::builtin("odango-light").unwrap();
        assert_eq!(c.palette.background, light.background);
        assert_eq!(c.palette.cursor, Rgb(0, 255, 0));

        let (c, w) = Config::parse(r#"theme = "nope""#).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(c.palette, Palette::default());
    }

    #[test]
    fn syntax_errors_fail() {
        assert!(Config::parse("font_size = ").is_err());
    }
}
