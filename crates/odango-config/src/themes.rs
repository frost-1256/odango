//! Bundled color themes. A config picks one with `theme = "name"` (or a
//! dark / light pair); `~/.config/odango/themes/<name>.toml` adds more, in
//! the same format as the config file's `[colors]` table.

use crate::{Palette, Rgb};

/// Names of the bundled themes, for messages and listings.
pub const BUILTIN: &[&str] = &[
    "odango",
    "odango-light",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "gruvbox-dark",
    "gruvbox-light",
    "nord",
    "solarized-dark",
    "solarized-light",
];

/// A bundled theme by name.
pub fn builtin(name: &str) -> Option<Palette> {
    let h = Rgb::hex;
    // (background, foreground, cursor, selection, ansi 0-15)
    let (bg, fg, cursor, selection, ansi): (u32, u32, u32, u32, [u32; 16]) = match name {
        "odango" => return Some(Palette::default()),
        // Daytime dango: rice-paper background, the same three colors deepened
        // for contrast.
        "odango-light" => (
            0xf7f2ea,
            0x3a3340,
            0xd9708a,
            0xecc9d3,
            [
                0x3a3340, 0xc4455d, 0x4f8a3c, 0xa8741a, 0x3d6fb0, 0x9a4fb5, 0x2f8a80, 0xe6ded3,
                0x7a7080, 0xd9607a, 0x63a34e, 0xc08a2a, 0x5585c8, 0xb065cc, 0x3fa395, 0xfaf6ef,
            ],
        ),
        // The following are well-known open themes (MIT-licensed palettes).
        "catppuccin-mocha" => (
            0x1e1e2e,
            0xcdd6f4,
            0xf5e0dc,
            0x585b70,
            [
                0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
                0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
            ],
        ),
        "catppuccin-latte" => (
            0xeff1f5,
            0x4c4f69,
            0xdc8a78,
            0xacb0be,
            [
                0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
                0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
            ],
        ),
        "tokyo-night" => (
            0x1a1b26,
            0xc0caf5,
            0xc0caf5,
            0x33467c,
            [
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
                0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ],
        ),
        "gruvbox-dark" => (
            0x282828,
            0xebdbb2,
            0xebdbb2,
            0x504945,
            [
                0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
            ],
        ),
        "gruvbox-light" => (
            0xfbf1c7,
            0x3c3836,
            0x3c3836,
            0xd5c4a1,
            [
                0xfbf1c7, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0x7c6f64,
                0x928374, 0x9d0006, 0x79740e, 0xb57614, 0x076678, 0x8f3f71, 0x427b58, 0x3c3836,
            ],
        ),
        "nord" => (
            0x2e3440,
            0xd8dee9,
            0xd8dee9,
            0x434c5e,
            [
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ],
        ),
        "solarized-dark" => (0x002b36, 0x839496, 0x93a1a1, 0x073642, SOLARIZED),
        "solarized-light" => (0xfdf6e3, 0x657b83, 0x586e75, 0xeee8d5, SOLARIZED),
        _ => return None,
    };
    Some(Palette {
        foreground: h(fg),
        background: h(bg),
        cursor: h(cursor),
        cursor_text: h(bg),
        selection_background: h(selection),
        selection_foreground: None,
        ansi: ansi.map(h),
    })
}

/// Solarized's terminal mapping (the same for dark and light).
const SOLARIZED: [u32; 16] = [
    0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5, 0x002b36,
    0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_listed_theme_exists() {
        for name in super::BUILTIN {
            assert!(super::builtin(name).is_some(), "{name}");
        }
        assert!(super::builtin("nope").is_none());
    }
}
