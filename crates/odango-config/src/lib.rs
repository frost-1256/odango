//! Configuration. The prototype only has built-in defaults; TOML loading comes in M2.

/// 8-bit sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Self((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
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
    /// Font size in logical pixels (multiplied by the window scale factor).
    pub font_size: f32,
    /// Inner padding in logical pixels.
    pub padding: f32,
    pub palette: Palette,
    /// Program to run instead of `$SHELL`.
    pub shell: Option<String>,
    pub scroll_lines: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: "monospace".into(),
            font_size: 16.0,
            padding: 12.0,
            palette: Palette::default(),
            shell: None,
            scroll_lines: 3,
        }
    }
}

impl Config {
    /// Defaults with environment overrides (temporary until the config file lands).
    pub fn load() -> Self {
        let mut c = Self::default();
        if let Ok(f) = std::env::var("ODANGO_FONT") {
            c.font_family = f;
        }
        if let Some(s) = std::env::var("ODANGO_FONT_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
        {
            c.font_size = s;
        }
        c
    }
}
