//! Which group each top-level setting belongs to: the sections of
//! `odango settings`, and where that screen puts a key it adds to
//! `config.toml` (next to the others of its group).

/// `(group, keys)`, in display order. Tables (`[colors]`, `[keys]`,
/// `[font_codepoint_map]`) are not here: they have their own headers.
pub const CATEGORIES: &[(&str, &[&str])] = &[
    ("Theme", &["theme", "bold_is_bright", "minimum_contrast"]),
    (
        "Font",
        &[
            "font_family",
            "font_family_bold",
            "font_family_italic",
            "font_family_bold_italic",
            "font_size",
            "font_features",
            "font_variations",
            "font_synthetic_style",
            "line_height",
            "cell_width",
            "adjust_baseline",
            "adjust_underline_position",
            "adjust_stroke_thickness",
        ],
    ),
    (
        "Cursor",
        &[
            "cursor_style",
            "cursor_opacity",
            "cursor_blink",
            "cursor_blink_interval_ms",
        ],
    ),
    (
        "Window",
        &[
            "padding",
            "padding_x",
            "padding_y",
            "padding_balance",
            "window_decorations",
            "window_title",
            "dropdown_height",
        ],
    ),
    (
        "Background",
        &[
            "background_opacity",
            "background_opacity_cells",
            "background_blur",
            "background_image",
            "background_image_opacity",
            "background_image_fit",
        ],
    ),
    (
        "Tabs & panes",
        &[
            "tab_bar",
            "tab_bar_position",
            "tab_bar_height",
            "tab_width",
            "pane_gap",
            "inactive_pane_dim",
        ],
    ),
    (
        "Effects",
        &[
            "animation",
            "animation_speed",
            "custom_shader",
            "custom_shader_animation",
        ],
    ),
    (
        "Shell & behavior",
        &[
            "shell",
            "shell_integration",
            "term",
            "prewarm",
            "scroll_lines",
            "notify_command_seconds",
            "confirm_close",
            "mouse_hide_while_typing",
        ],
    ),
    ("Keys", &["keybindings"]),
    ("Modules", &["enable_modules"]),
    ("Files", &["config_file"]),
];

/// The group of `key` and its place in [`CATEGORIES`]: `(group index,
/// key index)`.
pub fn place(key: &str) -> Option<(usize, usize)> {
    CATEGORIES
        .iter()
        .enumerate()
        .find_map(|(g, (_, keys))| keys.iter().position(|k| *k == key).map(|i| (g, i)))
}

/// The group name of `key`.
pub fn category(key: &str) -> Option<&'static str> {
    place(key).map(|(g, _)| CATEGORIES[g].0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_once() {
        let mut seen = std::collections::HashSet::new();
        for (_, keys) in CATEGORIES {
            for k in *keys {
                assert!(seen.insert(*k), "{k} is in two groups");
            }
        }
        assert_eq!(category("font_size"), Some("Font"));
        assert_eq!(place("theme"), Some((0, 0)));
        assert_eq!(category("nope"), None);
    }

    /// Every top-level value the config reads has a group.
    #[test]
    fn covers_the_config_keys() {
        let src = include_str!("lib.rs");
        let start = src.find("fn parse_table").unwrap();
        let body = &src[start..];
        let mut missing = Vec::new();
        let mut found = 0;
        for line in body.lines() {
            let t = line.trim_start();
            // `"key" => …` and `"a" | "b" => …` match arms on the root keys.
            if !t.starts_with('"') || !t.contains("=>") {
                continue;
            }
            let arms = t.split("=>").next().unwrap();
            for k in arms.split('|') {
                let k = k.trim().trim_matches('"');
                if matches!(k, "keys" | "colors" | "font_codepoint_map") {
                    continue;
                }
                found += 1;
                if place(k).is_none() {
                    missing.push(k.to_owned());
                }
            }
            if t.starts_with("\"dropdown_height\"") {
                break;
            }
        }
        assert!(
            found > 50,
            "only {found} keys found: did parse_table change?"
        );
        assert!(missing.is_empty(), "no group for {missing:?}");
    }
}
