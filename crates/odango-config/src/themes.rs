//! Bundled color themes. A config picks one with `theme = "name"` (or a
//! dark / light pair); `~/.config/odango/themes/<name>.toml` adds more, in
//! the same format as the config file's `[colors]` table, and Ghostty theme
//! files (`palette = 0=#…` lines) work as they are (see `ghostty_theme`).
//!
//! The palettes are those the themes publish for terminals (all under open
//! licenses).

use crate::{Palette, Rgb};

/// A bundled theme's colors (0xRRGGBB).
struct Theme {
    name: &'static str,
    background: u32,
    foreground: u32,
    cursor: u32,
    /// Text under a block cursor (`None`: the background).
    cursor_text: Option<u32>,
    selection: u32,
    ansi: [u32; 16],
}

/// Names of the bundled themes, for messages and listings.
pub const BUILTIN: &[&str] = &[
    "odango",
    "odango-light",
    "catppuccin-mocha",
    "catppuccin-macchiato",
    "catppuccin-frappe",
    "catppuccin-latte",
    "dracula",
    "tokyo-night",
    "tokyo-night-storm",
    "tokyo-night-moon",
    "tokyo-night-day",
    "gruvbox-dark",
    "gruvbox-dark-hard",
    "gruvbox-light",
    "gruvbox-material-dark",
    "nord",
    "solarized-dark",
    "solarized-light",
    "one-dark",
    "one-light",
    "rose-pine",
    "rose-pine-moon",
    "rose-pine-dawn",
    "kanagawa-wave",
    "kanagawa-dragon",
    "kanagawa-lotus",
    "everforest-dark",
    "everforest-light",
    "monokai",
    "monokai-pro",
    "github-dark",
    "github-dark-dimmed",
    "github-light",
    "ayu-dark",
    "ayu-mirage",
    "ayu-light",
    "night-owl",
    "palenight",
    "material-darker",
    "tomorrow-night",
    "tomorrow",
    "nightfox",
    "carbonfox",
    "dayfox",
    "iceberg-dark",
    "iceberg-light",
    "horizon",
    "synthwave-84",
    "cyberdream",
    "poimandres",
    "oxocarbon",
    "moonfly",
    "zenburn",
    "sonokai",
    "melange-dark",
    "vesper",
    "flexoki-dark",
    "flexoki-light",
    "doom-one",
    "snazzy",
    "cobalt2",
    "vscode-dark",
    "vscode-light",
    "tango-dark",
    "xterm",
];

const THEMES: &[Theme] = &[
    Theme {
        name: "odango-light",
        background: 0xf7f2ea,
        foreground: 0x3a3340,
        cursor: 0xd9708a,
        cursor_text: None,
        selection: 0xecc9d3,
        ansi: [
            0x3a3340, 0xc4455d, 0x4f8a3c, 0xa8741a, 0x3d6fb0, 0x9a4fb5, 0x2f8a80, 0xe6ded3,
            0x7a7080, 0xd9607a, 0x63a34e, 0xc08a2a, 0x5585c8, 0xb065cc, 0x3fa395, 0xfaf6ef,
        ],
    },
    Theme {
        name: "catppuccin-mocha",
        background: 0x1e1e2e,
        foreground: 0xcdd6f4,
        cursor: 0xf5e0dc,
        cursor_text: Some(0x1e1e2e),
        selection: 0x585b70,
        ansi: [
            0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
            0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
        ],
    },
    Theme {
        name: "catppuccin-macchiato",
        background: 0x24273a,
        foreground: 0xcad3f5,
        cursor: 0xf4dbd6,
        cursor_text: Some(0x24273a),
        selection: 0x5b6078,
        ansi: [
            0x494d64, 0xed8796, 0xa6da95, 0xeed49f, 0x8aadf4, 0xf5bde6, 0x8bd5ca, 0xb8c0e0,
            0x5b6078, 0xed8796, 0xa6da95, 0xeed49f, 0x8aadf4, 0xf5bde6, 0x8bd5ca, 0xa5adcb,
        ],
    },
    Theme {
        name: "catppuccin-frappe",
        background: 0x303446,
        foreground: 0xc6d0f5,
        cursor: 0xf2d5cf,
        cursor_text: Some(0x303446),
        selection: 0x626880,
        ansi: [
            0x51576d, 0xe78284, 0xa6d189, 0xe5c890, 0x8caaee, 0xf4b8e4, 0x81c8be, 0xb5bfe2,
            0x626880, 0xe78284, 0xa6d189, 0xe5c890, 0x8caaee, 0xf4b8e4, 0x81c8be, 0xa5adce,
        ],
    },
    Theme {
        name: "catppuccin-latte",
        background: 0xeff1f5,
        foreground: 0x4c4f69,
        cursor: 0xdc8a78,
        cursor_text: Some(0xeff1f5),
        selection: 0xacb0be,
        ansi: [
            0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
            0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
        ],
    },
    Theme {
        name: "dracula",
        background: 0x282a36,
        foreground: 0xf8f8f2,
        cursor: 0xf8f8f2,
        cursor_text: Some(0x282a36),
        selection: 0x44475a,
        ansi: [
            0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
            0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
        ],
    },
    Theme {
        name: "tokyo-night",
        background: 0x1a1b26,
        foreground: 0xc0caf5,
        cursor: 0xc0caf5,
        cursor_text: None,
        selection: 0x33467c,
        ansi: [
            0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
            0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
        ],
    },
    Theme {
        name: "tokyo-night-storm",
        background: 0x24283b,
        foreground: 0xc0caf5,
        cursor: 0xc0caf5,
        cursor_text: None,
        selection: 0x364a82,
        ansi: [
            0x1d202f, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
            0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
        ],
    },
    Theme {
        name: "tokyo-night-moon",
        background: 0x222436,
        foreground: 0xc8d3f5,
        cursor: 0xc8d3f5,
        cursor_text: None,
        selection: 0x2d3f76,
        ansi: [
            0x1b1d2b, 0xff757f, 0xc3e88d, 0xffc777, 0x82aaff, 0xc099ff, 0x86e1fc, 0x828bb8,
            0x444a73, 0xff757f, 0xc3e88d, 0xffc777, 0x82aaff, 0xc099ff, 0x86e1fc, 0xc8d3f5,
        ],
    },
    Theme {
        name: "tokyo-night-day",
        background: 0xe1e2e7,
        foreground: 0x3760bf,
        cursor: 0x3760bf,
        cursor_text: None,
        selection: 0xb7c1e3,
        ansi: [
            0xe9e9ed, 0xf52a65, 0x587539, 0x8c6c3e, 0x2e7de9, 0x9854f1, 0x007197, 0x6172b0,
            0xa1a6c5, 0xf52a65, 0x587539, 0x8c6c3e, 0x2e7de9, 0x9854f1, 0x007197, 0x3760bf,
        ],
    },
    Theme {
        name: "gruvbox-dark",
        background: 0x282828,
        foreground: 0xebdbb2,
        cursor: 0xebdbb2,
        cursor_text: None,
        selection: 0x504945,
        ansi: [
            0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
            0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
        ],
    },
    Theme {
        name: "gruvbox-dark-hard",
        background: 0x1d2021,
        foreground: 0xebdbb2,
        cursor: 0xebdbb2,
        cursor_text: None,
        selection: 0x504945,
        ansi: [
            0x1d2021, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
            0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
        ],
    },
    Theme {
        name: "gruvbox-light",
        background: 0xfbf1c7,
        foreground: 0x3c3836,
        cursor: 0x3c3836,
        cursor_text: None,
        selection: 0xd5c4a1,
        ansi: [
            0xfbf1c7, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0x7c6f64,
            0x928374, 0x9d0006, 0x79740e, 0xb57614, 0x076678, 0x8f3f71, 0x427b58, 0x3c3836,
        ],
    },
    Theme {
        name: "gruvbox-material-dark",
        background: 0x282828,
        foreground: 0xd4be98,
        cursor: 0xd4be98,
        cursor_text: None,
        selection: 0x45403d,
        ansi: [
            0x3c3836, 0xea6962, 0xa9b665, 0xd8a657, 0x7daea3, 0xd3869b, 0x89b482, 0xd4be98,
            0x928374, 0xea6962, 0xa9b665, 0xd8a657, 0x7daea3, 0xd3869b, 0x89b482, 0xddc7a1,
        ],
    },
    Theme {
        name: "nord",
        background: 0x2e3440,
        foreground: 0xd8dee9,
        cursor: 0xd8dee9,
        cursor_text: None,
        selection: 0x434c5e,
        ansi: [
            0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
            0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
        ],
    },
    Theme {
        name: "solarized-dark",
        background: 0x002b36,
        foreground: 0x839496,
        cursor: 0x93a1a1,
        cursor_text: None,
        selection: 0x073642,
        ansi: SOLARIZED,
    },
    Theme {
        name: "solarized-light",
        background: 0xfdf6e3,
        foreground: 0x657b83,
        cursor: 0x586e75,
        cursor_text: None,
        selection: 0xeee8d5,
        ansi: SOLARIZED,
    },
    Theme {
        name: "one-dark",
        background: 0x282c34,
        foreground: 0xabb2bf,
        cursor: 0x528bff,
        cursor_text: None,
        selection: 0x3e4451,
        ansi: [
            0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
            0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
        ],
    },
    Theme {
        name: "one-light",
        background: 0xfafafa,
        foreground: 0x383a42,
        cursor: 0x526fff,
        cursor_text: None,
        selection: 0xe5e5e6,
        ansi: [
            0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7,
            0x696c77, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xfafafa,
        ],
    },
    Theme {
        name: "rose-pine",
        background: 0x191724,
        foreground: 0xe0def4,
        cursor: 0x524f67,
        cursor_text: Some(0xe0def4),
        selection: 0x403d52,
        ansi: [
            0x26233a, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
            0x6e6a86, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
        ],
    },
    Theme {
        name: "rose-pine-moon",
        background: 0x232136,
        foreground: 0xe0def4,
        cursor: 0x56526e,
        cursor_text: Some(0xe0def4),
        selection: 0x44415a,
        ansi: [
            0x393552, 0xeb6f92, 0x3e8fb0, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xea9a97, 0xe0def4,
            0x6e6a86, 0xeb6f92, 0x3e8fb0, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xea9a97, 0xe0def4,
        ],
    },
    Theme {
        name: "rose-pine-dawn",
        background: 0xfaf4ed,
        foreground: 0x575279,
        cursor: 0xcecacd,
        cursor_text: Some(0x575279),
        selection: 0xdfdad9,
        ansi: [
            0xf2e9e1, 0xb4637a, 0x286983, 0xea9d34, 0x56949f, 0x907aa9, 0xd7827e, 0x575279,
            0x9893a5, 0xb4637a, 0x286983, 0xea9d34, 0x56949f, 0x907aa9, 0xd7827e, 0x575279,
        ],
    },
    Theme {
        name: "kanagawa-wave",
        background: 0x1f1f28,
        foreground: 0xdcd7ba,
        cursor: 0xc8c093,
        cursor_text: None,
        selection: 0x2d4f67,
        ansi: [
            0x090618, 0xc34043, 0x76946a, 0xc0a36e, 0x7e9cd8, 0x957fb8, 0x6a9589, 0xc8c093,
            0x727169, 0xe82424, 0x98bb6c, 0xe6c384, 0x7fb4ca, 0x938aa9, 0x7aa89f, 0xdcd7ba,
        ],
    },
    Theme {
        name: "kanagawa-dragon",
        background: 0x181616,
        foreground: 0xc5c9c5,
        cursor: 0xc8c093,
        cursor_text: None,
        selection: 0x2d4f67,
        ansi: [
            0x0d0c0c, 0xc4746e, 0x8a9a7b, 0xc4b28a, 0x8ba4b0, 0xa292a3, 0x8ea4a2, 0xc8c093,
            0xa6a69c, 0xe46876, 0x87a987, 0xe6c384, 0x7fb4ca, 0x938aa9, 0x7aa89f, 0xc5c9c5,
        ],
    },
    Theme {
        name: "kanagawa-lotus",
        background: 0xf2ecbc,
        foreground: 0x545464,
        cursor: 0x43436c,
        cursor_text: None,
        selection: 0xc9cbd1,
        ansi: [
            0x1f1f28, 0xc84053, 0x6f894e, 0x77713f, 0x4d699b, 0xb35b79, 0x597b75, 0x545464,
            0x8a8980, 0xd7474b, 0x6e915f, 0x836f4a, 0x6693bf, 0x624c83, 0x5e857a, 0x43436c,
        ],
    },
    Theme {
        name: "everforest-dark",
        background: 0x2d353b,
        foreground: 0xd3c6aa,
        cursor: 0xd3c6aa,
        cursor_text: None,
        selection: 0x543a48,
        ansi: [
            0x475258, 0xe67e80, 0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xd3c6aa,
            0x7a8478, 0xe67e80, 0xa7c080, 0xdbbc7f, 0x7fbbb3, 0xd699b6, 0x83c092, 0xe8dfc9,
        ],
    },
    Theme {
        name: "everforest-light",
        background: 0xfdf6e3,
        foreground: 0x5c6a72,
        cursor: 0x5c6a72,
        cursor_text: None,
        selection: 0xeaedc8,
        ansi: [
            0x5c6a72, 0xf85552, 0x8da101, 0xdfa000, 0x3a94c5, 0xdf69ba, 0x35a77c, 0xe0dcc7,
            0xa6b0a0, 0xf85552, 0x8da101, 0xdfa000, 0x3a94c5, 0xdf69ba, 0x35a77c, 0xf4f0d9,
        ],
    },
    Theme {
        name: "monokai",
        background: 0x272822,
        foreground: 0xf8f8f2,
        cursor: 0xf8f8f0,
        cursor_text: None,
        selection: 0x49483e,
        ansi: [
            0x272822, 0xf92672, 0xa6e22e, 0xf4bf75, 0x66d9ef, 0xae81ff, 0xa1efe4, 0xf8f8f2,
            0x75715e, 0xf92672, 0xa6e22e, 0xf4bf75, 0x66d9ef, 0xae81ff, 0xa1efe4, 0xf9f8f5,
        ],
    },
    Theme {
        name: "monokai-pro",
        background: 0x2d2a2e,
        foreground: 0xfcfcfa,
        cursor: 0xfcfcfa,
        cursor_text: None,
        selection: 0x5b595c,
        ansi: [
            0x403e41, 0xff6188, 0xa9dc76, 0xffd866, 0xfc9867, 0xab9df2, 0x78dce8, 0xfcfcfa,
            0x727072, 0xff6188, 0xa9dc76, 0xffd866, 0xfc9867, 0xab9df2, 0x78dce8, 0xfcfcfa,
        ],
    },
    Theme {
        name: "github-dark",
        background: 0x0d1117,
        foreground: 0xe6edf3,
        cursor: 0x2f81f7,
        cursor_text: None,
        selection: 0x264f78,
        ansi: [
            0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xb1bac4,
            0x6e7681, 0xffa198, 0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d4dd, 0xffffff,
        ],
    },
    Theme {
        name: "github-dark-dimmed",
        background: 0x22272e,
        foreground: 0xadbac7,
        cursor: 0x539bf5,
        cursor_text: None,
        selection: 0x2e4c77,
        ansi: [
            0x545d68, 0xf47067, 0x57ab5a, 0xc69026, 0x539bf5, 0xb083f0, 0x39c5cf, 0x909dab,
            0x636e7b, 0xff938a, 0x6bc46d, 0xdaaa3f, 0x6cb6ff, 0xdcbdfb, 0x56d4dd, 0xcdd9e5,
        ],
    },
    Theme {
        name: "github-light",
        background: 0xffffff,
        foreground: 0x1f2328,
        cursor: 0x0969da,
        cursor_text: None,
        selection: 0xb6e3ff,
        ansi: [
            0x24292f, 0xcf222e, 0x116329, 0x4d2d00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
            0x57606a, 0xa40e26, 0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
        ],
    },
    Theme {
        name: "ayu-dark",
        background: 0x0b0e14,
        foreground: 0xbfbdb6,
        cursor: 0xe6b450,
        cursor_text: None,
        selection: 0x1b3a5b,
        ansi: [
            0x11151c, 0xea6c73, 0x7fd962, 0xf9af4f, 0x53bdfa, 0xcda1fa, 0x90e1c6, 0xc7c7c7,
            0x686868, 0xf07178, 0xaad94c, 0xffb454, 0x59c2ff, 0xd2a6ff, 0x95e6cb, 0xffffff,
        ],
    },
    Theme {
        name: "ayu-mirage",
        background: 0x1f2430,
        foreground: 0xcccac2,
        cursor: 0xffcc66,
        cursor_text: None,
        selection: 0x33415e,
        ansi: [
            0x171b24, 0xed8274, 0x87d96c, 0xfacc6e, 0x6dcbfa, 0xdabafa, 0x90e1c6, 0xc7c7c7,
            0x686868, 0xf28779, 0xd5ff80, 0xffd173, 0x73d0ff, 0xdfbfff, 0x95e6cb, 0xffffff,
        ],
    },
    Theme {
        name: "ayu-light",
        background: 0xf8f9fa,
        foreground: 0x5c6166,
        cursor: 0xffaa33,
        cursor_text: None,
        selection: 0xd1e4f4,
        ansi: [
            0x000000, 0xea6c6d, 0x6cbf43, 0xeca944, 0x3199e1, 0x9e75c7, 0x46ba94, 0xbababa,
            0x686868, 0xf07171, 0x86b300, 0xf2ae49, 0x399ee6, 0xa37acc, 0x4cbf99, 0xd1d1d1,
        ],
    },
    Theme {
        name: "night-owl",
        background: 0x011627,
        foreground: 0xd6deeb,
        cursor: 0x80a4c2,
        cursor_text: None,
        selection: 0x1d3b53,
        ansi: [
            0x011627, 0xef5350, 0x22da6e, 0xaddb67, 0x82aaff, 0xc792ea, 0x21c7a8, 0xffffff,
            0x575656, 0xef5350, 0x22da6e, 0xffeb95, 0x82aaff, 0xc792ea, 0x7fdbca, 0xffffff,
        ],
    },
    Theme {
        name: "palenight",
        background: 0x292d3e,
        foreground: 0xa6accd,
        cursor: 0xffcc00,
        cursor_text: None,
        selection: 0x444267,
        ansi: [
            0x292d3e, 0xf07178, 0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xd0d0d0,
            0x434758, 0xff8b92, 0xddffa7, 0xffe585, 0x9cc4ff, 0xe1acff, 0xa3f7ff, 0xffffff,
        ],
    },
    Theme {
        name: "material-darker",
        background: 0x212121,
        foreground: 0xeeffff,
        cursor: 0xffcc00,
        cursor_text: None,
        selection: 0x404040,
        ansi: [
            0x212121, 0xf07178, 0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xeeffff,
            0x4a4a4a, 0xf07178, 0xc3e88d, 0xffcb6b, 0x82aaff, 0xc792ea, 0x89ddff, 0xffffff,
        ],
    },
    Theme {
        name: "tomorrow-night",
        background: 0x1d1f21,
        foreground: 0xc5c8c6,
        cursor: 0xc5c8c6,
        cursor_text: None,
        selection: 0x373b41,
        ansi: [
            0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6,
            0x969896, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xffffff,
        ],
    },
    Theme {
        name: "tomorrow",
        background: 0xffffff,
        foreground: 0x4d4d4c,
        cursor: 0x4d4d4c,
        cursor_text: None,
        selection: 0xd6d6d6,
        ansi: [
            0x000000, 0xc82829, 0x718c00, 0xeab700, 0x4271ae, 0x8959a8, 0x3e999f, 0xd6d6d6,
            0x8e908c, 0xc82829, 0x718c00, 0xeab700, 0x4271ae, 0x8959a8, 0x3e999f, 0xffffff,
        ],
    },
    Theme {
        name: "nightfox",
        background: 0x192330,
        foreground: 0xcdcecf,
        cursor: 0xcdcecf,
        cursor_text: None,
        selection: 0x2b3b51,
        ansi: [
            0x393b44, 0xc94f6d, 0x81b29a, 0xdbc074, 0x719cd6, 0x9d79d6, 0x63cdcf, 0xdfdfe0,
            0x575860, 0xd16983, 0x8ebaa4, 0xe0c989, 0x86abdc, 0xbaa1e2, 0x7ad5d6, 0xe4e4e5,
        ],
    },
    Theme {
        name: "carbonfox",
        background: 0x161616,
        foreground: 0xf2f4f8,
        cursor: 0xf2f4f8,
        cursor_text: None,
        selection: 0x2a2a2a,
        ansi: [
            0x282828, 0xee5396, 0x25be6a, 0x08bdba, 0x78a9ff, 0xbe95ff, 0x33b1ff, 0xdfdfe0,
            0x484848, 0xf16da6, 0x46c880, 0x2dc7c4, 0x8cb6ff, 0xc8a5ff, 0x52bdff, 0xe4e4e5,
        ],
    },
    Theme {
        name: "dayfox",
        background: 0xf6f2ee,
        foreground: 0x3d2b5a,
        cursor: 0x3d2b5a,
        cursor_text: None,
        selection: 0xe7d2be,
        ansi: [
            0x352c24, 0xa5222f, 0x396847, 0xac5402, 0x2848a9, 0x6e33ce, 0x287980, 0xf2e9e1,
            0x534c45, 0xb3434e, 0x577f63, 0xb86e28, 0x4863b6, 0x8452d5, 0x488d93, 0xf4ece6,
        ],
    },
    Theme {
        name: "iceberg-dark",
        background: 0x161821,
        foreground: 0xc6c8d1,
        cursor: 0xc6c8d1,
        cursor_text: None,
        selection: 0x272c42,
        ansi: [
            0x1e2132, 0xe27878, 0xb4be82, 0xe2a478, 0x84a0c6, 0xa093c7, 0x89b8c2, 0xc6c8d1,
            0x6b7089, 0xe98989, 0xc0ca8e, 0xe9b189, 0x91acd1, 0xada0d3, 0x95c4ce, 0xd2d4de,
        ],
    },
    Theme {
        name: "iceberg-light",
        background: 0xe8e9ec,
        foreground: 0x33374c,
        cursor: 0x33374c,
        cursor_text: None,
        selection: 0xc9cdd7,
        ansi: [
            0xdcdfe7, 0xcc517a, 0x668e3d, 0xc57339, 0x2d539e, 0x7759b4, 0x3f83a6, 0x33374c,
            0x8389a3, 0xcc3768, 0x598030, 0xb6662d, 0x22478e, 0x6845ad, 0x327698, 0x262a3f,
        ],
    },
    Theme {
        name: "horizon",
        background: 0x1c1e26,
        foreground: 0xe0e0e0,
        cursor: 0xe95378,
        cursor_text: None,
        selection: 0x2e303e,
        ansi: [
            0x16161c, 0xe95678, 0x29d398, 0xfab795, 0x26bbd9, 0xee64ac, 0x59e1e3, 0xd5d8da,
            0x5b5858, 0xec6a88, 0x3fdaa4, 0xfbc3a7, 0x3fc4de, 0xf075b5, 0x6be4e6, 0xd5d8da,
        ],
    },
    Theme {
        name: "synthwave-84",
        background: 0x262335,
        foreground: 0xf0eff1,
        cursor: 0xff7edb,
        cursor_text: None,
        selection: 0x463465,
        ansi: [
            0x262335, 0xfe4450, 0x72f1b8, 0xfede5d, 0x03edf9, 0xff7edb, 0x03edf9, 0xf0eff1,
            0x614d85, 0xfe4450, 0x72f1b8, 0xf97e72, 0x03edf9, 0xff7edb, 0x03edf9, 0xffffff,
        ],
    },
    Theme {
        name: "cyberdream",
        background: 0x16181a,
        foreground: 0xffffff,
        cursor: 0xffffff,
        cursor_text: None,
        selection: 0x3c4048,
        ansi: [
            0x16181a, 0xff6e5e, 0x5eff6c, 0xf1ff5e, 0x5ea1ff, 0xbd5eff, 0x5ef1ff, 0xffffff,
            0x3c4048, 0xff6e5e, 0x5eff6c, 0xf1ff5e, 0x5ea1ff, 0xbd5eff, 0x5ef1ff, 0xffffff,
        ],
    },
    Theme {
        name: "poimandres",
        background: 0x1b1e28,
        foreground: 0xa6accd,
        cursor: 0xa6accd,
        cursor_text: None,
        selection: 0x303340,
        ansi: [
            0x1b1e28, 0xd0679d, 0x5de4c7, 0xfffac2, 0x89ddff, 0xfcc5e9, 0xadd7ff, 0xffffff,
            0xa6accd, 0xd0679d, 0x5de4c7, 0xfffac2, 0xadd7ff, 0xfae4fc, 0x89ddff, 0xffffff,
        ],
    },
    Theme {
        name: "oxocarbon",
        background: 0x161616,
        foreground: 0xf2f4f8,
        cursor: 0xf2f4f8,
        cursor_text: None,
        selection: 0x393939,
        ansi: [
            0x262626, 0xee5396, 0x42be65, 0xffe97b, 0x33b1ff, 0xff7eb6, 0x3ddbd9, 0xdde1e6,
            0x393939, 0xee5396, 0x42be65, 0xffe97b, 0x33b1ff, 0xff7eb6, 0x3ddbd9, 0xffffff,
        ],
    },
    Theme {
        name: "moonfly",
        background: 0x080808,
        foreground: 0xbdbdbd,
        cursor: 0x9e9e9e,
        cursor_text: None,
        selection: 0x323437,
        ansi: [
            0x323437, 0xff5454, 0x8cc85f, 0xe3c78a, 0x80a0ff, 0xcf87e8, 0x79dac8, 0xc6c6c6,
            0x949494, 0xff5189, 0x36c692, 0xc6c684, 0x74b2ff, 0xae81ff, 0x85dc85, 0xe4e4e4,
        ],
    },
    Theme {
        name: "zenburn",
        background: 0x3f3f3f,
        foreground: 0xdcdccc,
        cursor: 0x73635a,
        cursor_text: None,
        selection: 0x21322f,
        ansi: [
            0x4d4d4d, 0x705050, 0x60b48a, 0xf0dfaf, 0x506070, 0xdc8cc3, 0x8cd0d3, 0xdcdccc,
            0x709080, 0xdca3a3, 0xc3bf9f, 0xe0cf9f, 0x94bff3, 0xec93d3, 0x93e0e3, 0xffffff,
        ],
    },
    Theme {
        name: "sonokai",
        background: 0x2c2e34,
        foreground: 0xe2e2e3,
        cursor: 0xe2e2e3,
        cursor_text: None,
        selection: 0x3b3e48,
        ansi: [
            0x181819, 0xfc5d7c, 0x9ed072, 0xe7c664, 0x76cce0, 0xb39df3, 0xf39660, 0xe2e2e3,
            0x7f8490, 0xfc5d7c, 0x9ed072, 0xe7c664, 0x76cce0, 0xb39df3, 0xf39660, 0xe2e2e3,
        ],
    },
    Theme {
        name: "melange-dark",
        background: 0x292522,
        foreground: 0xece1d7,
        cursor: 0xece1d7,
        cursor_text: None,
        selection: 0x403a36,
        ansi: [
            0x34302c, 0xbd8183, 0x78997a, 0xe49b5d, 0x7f91b2, 0xb380b0, 0x7b9695, 0xc1a78e,
            0x867462, 0xd47766, 0x85b695, 0xebc06d, 0xa3a9ce, 0xcf9bc2, 0x89b3b6, 0xece1d7,
        ],
    },
    Theme {
        name: "vesper",
        background: 0x101010,
        foreground: 0xffffff,
        cursor: 0xffc799,
        cursor_text: None,
        selection: 0x232323,
        ansi: [
            0x101010, 0xf5a191, 0x90b99f, 0xe6b99d, 0xaca1cf, 0xe29eca, 0xea83a5, 0xa0a0a0,
            0x7e7e7e, 0xff8080, 0x99ffe4, 0xffc799, 0xb9aeda, 0xecaad6, 0xf591b2, 0xffffff,
        ],
    },
    Theme {
        name: "flexoki-dark",
        background: 0x100f0f,
        foreground: 0xcecdc3,
        cursor: 0xcecdc3,
        cursor_text: None,
        selection: 0x403e3c,
        ansi: [
            0x100f0f, 0xd14d41, 0x879a39, 0xd0a215, 0x4385be, 0xce5d97, 0x3aa99f, 0x878580,
            0x575653, 0xaf3029, 0x66800b, 0xad8301, 0x205ea6, 0xa02f6f, 0x24837b, 0xcecdc3,
        ],
    },
    Theme {
        name: "flexoki-light",
        background: 0xfffcf0,
        foreground: 0x100f0f,
        cursor: 0x100f0f,
        cursor_text: None,
        selection: 0xcecdc3,
        ansi: [
            0x100f0f, 0xaf3029, 0x66800b, 0xad8301, 0x205ea6, 0xa02f6f, 0x24837b, 0x6f6e69,
            0xb7b5ac, 0xd14d41, 0x879a39, 0xd0a215, 0x4385be, 0xce5d97, 0x3aa99f, 0xcecdc3,
        ],
    },
    Theme {
        name: "doom-one",
        background: 0x282c34,
        foreground: 0xbbc2cf,
        cursor: 0x51afef,
        cursor_text: None,
        selection: 0x42444b,
        ansi: [
            0x1c1f24, 0xff6c6b, 0x98be65, 0xecbe7b, 0x51afef, 0xc678dd, 0x46d9ff, 0xdfdfdf,
            0x5b6268, 0xff6c6b, 0x98be65, 0xecbe7b, 0x51afef, 0xc678dd, 0x46d9ff, 0xbbc2cf,
        ],
    },
    Theme {
        name: "snazzy",
        background: 0x282a36,
        foreground: 0xeff0eb,
        cursor: 0x97979b,
        cursor_text: None,
        selection: 0x3e404f,
        ansi: [
            0x282a36, 0xff5c57, 0x5af78e, 0xf3f99d, 0x57c7ff, 0xff6ac1, 0x9aedfe, 0xf1f1f0,
            0x686868, 0xff5c57, 0x5af78e, 0xf3f99d, 0x57c7ff, 0xff6ac1, 0x9aedfe, 0xeff0eb,
        ],
    },
    Theme {
        name: "cobalt2",
        background: 0x193549,
        foreground: 0xffffff,
        cursor: 0xf0cc09,
        cursor_text: None,
        selection: 0x185294,
        ansi: [
            0x000000, 0xff0000, 0x38de21, 0xffe50a, 0x1460d2, 0xff005d, 0x00bbbb, 0xbbbbbb,
            0x555555, 0xf40e17, 0x3bd01d, 0xedc809, 0x5555ff, 0xff55ff, 0x6ae3fa, 0xffffff,
        ],
    },
    Theme {
        name: "vscode-dark",
        background: 0x1e1e1e,
        foreground: 0xcccccc,
        cursor: 0xffffff,
        cursor_text: None,
        selection: 0x264f78,
        ansi: [
            0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5,
            0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xe5e5e5,
        ],
    },
    Theme {
        name: "vscode-light",
        background: 0xffffff,
        foreground: 0x333333,
        cursor: 0x000000,
        cursor_text: None,
        selection: 0xadd6ff,
        ansi: [
            0x000000, 0xcd3131, 0x00bc00, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555,
            0x666666, 0xcd3131, 0x14ce14, 0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
        ],
    },
    Theme {
        name: "tango-dark",
        background: 0x2e3436,
        foreground: 0xd3d7cf,
        cursor: 0xd3d7cf,
        cursor_text: None,
        selection: 0x555753,
        ansi: [
            0x2e3436, 0xcc0000, 0x4e9a06, 0xc4a000, 0x3465a4, 0x75507b, 0x06989a, 0xd3d7cf,
            0x555753, 0xef2929, 0x8ae234, 0xfce94f, 0x729fcf, 0xad7fa8, 0x34e2e2, 0xeeeeec,
        ],
    },
    Theme {
        name: "xterm",
        background: 0x000000,
        foreground: 0xe5e5e5,
        cursor: 0xe5e5e5,
        cursor_text: None,
        selection: 0x4d4d4d,
        ansi: [
            0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5,
            0x7f7f7f, 0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
        ],
    },
];

/// A bundled theme by name.
pub fn builtin(name: &str) -> Option<Palette> {
    if name == "odango" {
        return Some(Palette::default());
    }
    let t = THEMES.iter().find(|t| t.name == name)?;
    let h = Rgb::hex;
    Some(Palette {
        foreground: h(t.foreground),
        background: h(t.background),
        cursor: h(t.cursor),
        cursor_text: h(t.cursor_text.unwrap_or(t.background)),
        selection_background: h(t.selection),
        selection_foreground: None,
        ansi: t.ansi.map(h),
        ui: crate::UiColors::default(),
        extended: Vec::new(),
    })
}

/// Solarized's terminal mapping (the same for dark and light).
const SOLARIZED: [u32; 16] = [
    0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5, 0x002b36,
    0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
];

/// A Ghostty theme file (`background = 282a36`, `palette = 0=#21222c`,
/// `cursor-color`, `cursor-text`, `selection-background`,
/// `selection-foreground`), over the default palette. Unknown keys are
/// ignored, bad values reported.
pub fn ghostty_theme(text: &str, w: &mut Vec<String>) -> Palette {
    let mut p = Palette::default();
    let color = |v: &str| {
        let hex = v.trim().trim_start_matches('#');
        (hex.len() == 6)
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten()
            .map(Rgb::hex)
    };
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));
        let bad = |w: &mut Vec<String>| w.push(format!("line {}: bad value `{value}`", n + 1));
        match key {
            "palette" => match value.split_once('=') {
                Some((i, c)) => match (i.trim().parse::<u8>(), color(c)) {
                    (Ok(i), Some(c)) => p.set_indexed(i, c),
                    _ => bad(w),
                },
                None => bad(w),
            },
            "background"
            | "foreground"
            | "cursor-color"
            | "cursor-text"
            | "selection-background"
            | "selection-foreground" => {
                let Some(c) = color(value) else {
                    bad(w);
                    continue;
                };
                match key {
                    "background" => p.background = c,
                    "foreground" => p.foreground = c,
                    "cursor-color" => p.cursor = c,
                    "cursor-text" => p.cursor_text = c,
                    "selection-background" => p.selection_background = c,
                    _ => p.selection_foreground = Some(c),
                }
            }
            _ => {}
        }
    }
    p
}

/// Whether a palette is a light theme (by its background).
pub fn is_light(p: &Palette) -> bool {
    let Rgb(r, g, b) = p.background;
    0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32 > 128.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_theme_exists() {
        for name in BUILTIN {
            assert!(builtin(name).is_some(), "{name}");
        }
        assert_eq!(BUILTIN.len(), THEMES.len() + 1);
        assert!(builtin("nope").is_none());
    }

    #[test]
    fn light_themes_are_named_so() {
        for name in BUILTIN {
            let light = is_light(&builtin(name).unwrap());
            let named = ["light", "latte", "dawn", "day", "lotus", "tomorrow"]
                .iter()
                .any(|s| name.contains(s))
                && *name != "tomorrow-night";
            assert_eq!(light, named, "{name}");
        }
    }

    #[test]
    fn ghostty_theme_files() {
        let mut w = Vec::new();
        let p = ghostty_theme(
            "palette = 0=#21222c\npalette = 17=#123456\nbackground = 282a36\n\
             cursor-color = #f8f8f2\nselection-foreground = ffffff\nbold-color = x\nbackground = nope\n",
            &mut w,
        );
        assert_eq!(p.ansi[0], Rgb::hex(0x21222c));
        assert_eq!(p.indexed(17), Rgb::hex(0x123456));
        assert_eq!(p.background, Rgb::hex(0x282a36));
        assert_eq!(p.cursor, Rgb::hex(0xf8f8f2));
        assert_eq!(p.selection_foreground, Some(Rgb::hex(0xffffff)));
        assert_eq!(w.len(), 1, "{w:?}");
    }
}
