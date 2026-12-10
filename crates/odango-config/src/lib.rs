//! Configuration: built-in defaults, overlaid with
//! `$XDG_CONFIG_HOME/odango/config.toml` (or `$ODANGO_CONFIG`), then the
//! `ODANGO_FONT` / `ODANGO_FONT_SIZE` environment overrides.
//!
//! The file is optional and every key in it is too. Mistakes never stop the
//! terminal from starting: bad values are reported and keep their default.

use std::path::{Path, PathBuf};

pub mod appearance;
mod dbus;
pub mod edit;
pub mod keys;
pub mod notify;
pub mod themes;
mod watch;
pub use watch::watch;

/// 8-bit sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Self((v >> 16) as u8, (v >> 8) as u8, v as u8)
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
        }
    }
}

impl Palette {
    /// Resolve a 256-color index.
    pub fn indexed(&self, i: u8) -> Rgb {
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
    /// Inner padding in logical pixels.
    pub padding: f32,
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
    /// Ask before closing a pane or the window while a program other than
    /// the shell is running in it.
    pub confirm_close: bool,
    /// Load odango's shell integration (prompt marks) into zsh, bash and fish.
    pub shell_integration: bool,
    /// Notify when a command that ran at least this long finishes while its
    /// pane is not in view (needs shell integration); 0 turns it off.
    pub notify_command_seconds: f32,
    /// Opacity of the default background (0 = clear, 1 = opaque). Takes
    /// effect at startup when it is below 1 (the window needs an alpha
    /// channel); later changes only change the amount.
    pub background_opacity: f32,
    /// Ask the compositor to blur what is behind a translucent window.
    pub background_blur: bool,
    /// How much to fade the panes that do not have focus (0 = not at all).
    pub inactive_pane_dim: f32,
    /// Animate the cursor, scrolling and pane layout changes.
    pub animation: bool,
    /// Post-processing shader (GLSL with a Shadertoy-style `mainImage`);
    /// relative paths are relative to the config file's directory.
    pub custom_shader: Option<PathBuf>,
    /// Redraw continuously while a custom shader is set, for shaders that
    /// animate with `iTime` (costs a frame per vsync).
    pub custom_shader_animation: bool,
    /// Height of a dropdown window (`--dropdown`, `odango quake`) as a
    /// fraction of the screen.
    pub dropdown_height: f32,
    pub keys: keys::Keybindings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: "monospace".into(),
            font_features: Vec::new(),
            font_size: 16.0,
            padding: 12.0,
            palette: Palette::default(),
            schemes: None,
            shell: None,
            scroll_lines: 3,
            cursor_blink: false,
            confirm_close: true,
            shell_integration: true,
            notify_command_seconds: 10.0,
            background_opacity: 1.0,
            background_blur: false,
            inactive_pane_dim: 0.2,
            animation: true,
            custom_shader: None,
            custom_shader_animation: false,
            dropdown_height: 0.5,
            keys: keys::Keybindings::default(),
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
        let (mut c, w) = Self::parse(&text)?;
        if let Some(shader) = &c.custom_shader {
            c.custom_shader = Some(resolve_path(&shader.to_string_lossy(), path));
        }
        Ok(Some((c, w)))
    }

    /// Parse config file text over the defaults. Unknown keys and bad values
    /// become warnings; only a TOML syntax error fails.
    pub fn parse(text: &str) -> Result<(Self, Vec<String>), String> {
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        let mut c = Self::default();
        let mut w = Vec::new();
        // The theme first, so `[colors]` can adjust it.
        if let Some(theme) = table.get("theme") {
            c.parse_theme(theme, &mut w);
        }
        for (key, value) in &table {
            match key.as_str() {
                "theme" => {}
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
                "padding" => set(&mut c.padding, number(value, 0.0..=500.0), key, &mut w),
                "shell" => set(&mut c.shell, string(value).map(Some), key, &mut w),
                "scroll_lines" => set(
                    &mut c.scroll_lines,
                    number(value, 1.0..=100.0).map(|n| n as usize),
                    key,
                    &mut w,
                ),
                "cursor_blink" => set(&mut c.cursor_blink, value.as_bool(), key, &mut w),
                "confirm_close" => set(&mut c.confirm_close, value.as_bool(), key, &mut w),
                "shell_integration" => set(&mut c.shell_integration, value.as_bool(), key, &mut w),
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
                "inactive_pane_dim" => set(
                    &mut c.inactive_pane_dim,
                    number(value, 0.0..=1.0),
                    key,
                    &mut w,
                ),
                "animation" => set(&mut c.animation, value.as_bool(), key, &mut w),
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
                _ => {
                    w.push(format!("unknown key `colors.{key}`"));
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

/// Names of every theme: the bundled ones, then the user's (sorted).
pub fn theme_names() -> Vec<String> {
    let mut names: Vec<String> = themes::BUILTIN.iter().map(|s| s.to_string()).collect();
    let dir = Config::path().and_then(|p| Some(p.parent()?.join("themes")));
    if let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) {
        let mut user: Vec<String> = entries
            .filter_map(|e| {
                let name = e.ok()?.file_name().into_string().ok()?;
                Some(name.strip_suffix(".toml")?.to_owned())
            })
            .filter(|n| !names.contains(n))
            .collect();
        user.sort();
        names.extend(user);
    }
    names
}

fn load_theme(name: &str, w: &mut Vec<String>) -> Option<Palette> {
    if let Some(p) = themes::builtin(name) {
        return Some(p);
    }
    let file = Config::path()?
        .parent()?
        .join("themes")
        .join(format!("{name}.toml"));
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(_) => {
            w.push(format!(
                "unknown theme `{name}` (bundled: {}; or create {})",
                themes::BUILTIN.join(", "),
                file.display()
            ));
            return None;
        }
    };
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            w.push(format!("{}: {e}", file.display()));
            return None;
        }
    };
    let mut p = Palette::default();
    let mut theme_warnings = Vec::new();
    p.parse(&table, &mut theme_warnings);
    w.extend(
        theme_warnings
            .into_iter()
            .map(|m| format!("{}: {m}", file.display())),
    );
    Some(p)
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
    fn shader_paths() {
        let cfg = Path::new("/home/me/.config/odango/config.toml");
        assert_eq!(
            resolve_path("shaders/crt.glsl", cfg),
            Path::new("/home/me/.config/odango/shaders/crt.glsl")
        );
        assert_eq!(resolve_path("/x.glsl", cfg), Path::new("/x.glsl"));
    }

    #[test]
    fn empty_file_is_the_defaults() {
        let (c, w) = Config::parse("").unwrap();
        assert!(w.is_empty());
        assert_eq!(c.font_size, Config::default().font_size);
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
