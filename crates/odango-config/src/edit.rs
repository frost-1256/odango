//! Writing settings back to `config.toml` (`odango settings`).
//!
//! `toml_edit` is used instead of re-serializing the parsed config so that
//! comments, ordering and keys the settings screen does not know about
//! (`[colors]`, `[keys]`, …) stay exactly as they were.
//!
//! Saves are atomic: the new text goes to a temporary file next to the config
//! and is renamed over it. A running odango therefore never reads a half
//! written file, and its file watcher sees the rename.

use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Value};

/// A config file open for editing.
pub struct SettingsEditor {
    path: PathBuf,
    doc: DocumentMut,
}

impl SettingsEditor {
    /// Read `path`; a missing file starts empty. A file that does not parse is
    /// refused, so saving can never destroy a config with a syntax error.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let doc = text
            .parse::<DocumentMut>()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { path, doc })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The theme name in the file (`theme = "…"`), if it is a single name.
    /// A dark / light pair or no key at all gives `None`.
    pub fn theme(&self) -> Option<&str> {
        self.doc.get("theme").and_then(Item::as_str)
    }

    pub fn has_theme(&self) -> bool {
        self.doc.contains_key("theme")
    }

    pub fn remove(&mut self, key: &str) {
        self.doc.remove(key);
    }

    pub fn set_bool(&mut self, key: &str, value: bool) {
        self.set(key, Value::from(value));
    }

    pub fn set_int(&mut self, key: &str, value: i64) {
        self.set(key, Value::from(value));
    }

    pub fn set_float(&mut self, key: &str, value: f64) {
        self.set(key, Value::from(value));
    }

    pub fn set_str(&mut self, key: &str, value: &str) {
        self.set(key, Value::from(value));
    }

    pub fn set_strings<I, S>(&mut self, key: &str, values: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let array = Array::from_iter(values.into_iter().map(|s| Value::from(s.into())));
        self.set(key, Value::Array(array));
    }

    /// Replace (or add) a root key, keeping the existing value's decor: the
    /// space after `=` and an inline comment (`font_size = 14 # size`) stay.
    /// The key's leading comment is kept by `toml_edit` by itself.
    fn set(&mut self, key: &str, value: Value) {
        let decor = self
            .doc
            .get(key)
            .and_then(Item::as_value)
            .map(|v| v.decor().clone());
        let mut value = value;
        let new = decor.is_none() && !self.doc.contains_key(key);
        if let Some(decor) = decor {
            *value.decor_mut() = decor;
        }
        self.doc[key] = Item::Value(value);
        if new {
            self.place_new(key);
        }
    }

    /// Move a key just added next to the others of its group
    /// (`categories`), so the file stays grouped: after the last key of the
    /// same group, else after the last key of an earlier group under a
    /// `# Group` comment, else (only later groups, or none) at the end
    /// under that comment. Everything else keeps its place.
    fn place_new(&mut self, key: &str) {
        use crate::categories::{CATEGORIES, place};
        let Some((group, _)) = place(key) else {
            return;
        };
        let table = self.doc.as_table_mut();
        let others: Vec<String> = table
            .iter()
            .map(|(k, _)| k.to_owned())
            .filter(|k| k != key)
            .collect();
        let group_of = |k: &str| place(k).map(|(g, _)| g);
        let same = others.iter().rposition(|k| group_of(k) == Some(group));
        if same.is_none() {
            let any_values = table.iter().any(|(k, item)| k != key && item.is_value());
            let header = if any_values {
                format!("\n# {}\n", CATEGORIES[group].0)
            } else {
                format!("# {}\n", CATEGORIES[group].0)
            };
            if let Some(mut k) = table.key_mut(key) {
                k.leaf_decor_mut().set_prefix(header);
            }
        }
        let anchor = same.or_else(|| {
            others
                .iter()
                .rposition(|k| group_of(k).is_some_and(|g| g < group))
        });
        let Some(anchor) = anchor else {
            return;
        };
        let mut rank: std::collections::HashMap<&str, usize> = others
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i * 2))
            .collect();
        rank.insert(key, anchor * 2 + 1);
        table.sort_values_by(|a, _, b, _| {
            let r = |k: &toml_edit::Key| rank.get(k.get()).copied().unwrap_or(usize::MAX);
            r(a).cmp(&r(b))
        });
    }

    /// Write the file (atomically). The parent directory is created if needed.
    ///
    /// A symlinked config (dotfiles, home-manager) keeps being a symlink: the
    /// target is written, then the link is re-created (same destination) so
    /// the config directory's watcher sees the change. A read-only target
    /// (the Nix store) fails with its error instead of replacing the link.
    pub fn save(&self) -> Result<(), String> {
        if managed_by_nix(&self.path) {
            return Err(format!(
                "{} is managed by Nix (read-only): change programs.odango.settings instead",
                self.path.display()
            ));
        }
        let text = self.doc.to_string();
        let dir = match self.path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let link = std::fs::symlink_metadata(&self.path)
            .ok()
            .filter(|m| m.file_type().is_symlink())
            .map(|_| std::fs::read_link(&self.path))
            .transpose()
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let target = match &link {
            Some(link) if link.is_relative() => dir.join(link),
            Some(link) => link.clone(),
            None => self.path.clone(),
        };
        write_atomic(&target, &text)?;
        if let Some(link) = link {
            // Re-point the link at the same place: a fresh directory entry,
            // which is what `watch` looks for. (`write_atomic` changed the
            // target, possibly in a directory nobody watches.)
            let name = self
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "config.toml".into());
            let tmp = dir.join(format!(".{name}.link"));
            let _ = std::fs::remove_file(&tmp);
            std::os::unix::fs::symlink(&link, &tmp)
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &self.path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("{}: {e}", self.path.display())
            })?;
        }
        Ok(())
    }
}

/// Whether `path` resolves into the Nix store (home-manager's
/// `programs.odango`), where nothing can be written.
pub fn managed_by_nix(path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|p| p.starts_with("/nix/store"))
}

/// Write `text` to `path` through a temporary file in the same directory, so
/// readers never see a half written file. Keeps the file's permissions.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".into());
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    // Keep the permissions of the file being replaced (a renamed file would
    // otherwise get the write's umask instead).
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("odango-edit-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    #[test]
    fn missing_file_starts_empty_and_is_created() {
        let path = temp("missing");
        let mut editor = SettingsEditor::open(path.clone()).unwrap();
        editor.set_bool("animation", false);
        editor.set_str("font_family", "HackGen");
        editor.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let (c, w) = crate::Config::parse(&text).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!(!c.animation);
        assert_eq!(c.font_family, "HackGen");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn comments_and_other_tables_are_kept() {
        let path = temp("comments");
        std::fs::write(
            &path,
            "# my config\nfont_size = 14 # points\n\n[colors]\nbackground = \"#000000\" # ink\n\n[keys]\n\"ctrl+shift+t\" = \"new_tab\"\n",
        )
        .unwrap();
        let mut editor = SettingsEditor::open(path.clone()).unwrap();
        editor.set_float("font_size", 16.0);
        editor.set_bool("animation", false);
        editor.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my config"), "{text}");
        assert!(text.contains("font_size = 16.0 # points"), "{text}");
        assert!(text.contains("[colors]"), "{text}");
        assert!(text.contains("background = \"#000000\" # ink"), "{text}");
        assert!(text.contains("\"ctrl+shift+t\""), "{text}");
        // The new root key must precede the tables.
        let anim = text.find("animation").unwrap();
        let colors = text.find("[colors]").unwrap();
        assert!(anim < colors, "{text}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn strings_lists_and_removal() {
        let path = temp("values");
        std::fs::write(&path, "shell = \"zsh\"\nfont_features = [\"calt\"]\n").unwrap();
        let mut editor = SettingsEditor::open(path.clone()).unwrap();
        assert_eq!(editor.theme(), None);
        editor.remove("shell");
        editor.set_strings("font_features", ["-liga", "ss01"]);
        editor.set_str("theme", "nord");
        assert_eq!(editor.theme(), Some("nord"));
        editor.save().unwrap();
        let (c, w) = crate::Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.shell, None);
        assert_eq!(c.font_features, ["-liga", "ss01"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn broken_file_is_refused() {
        let path = temp("broken");
        std::fs::write(&path, "font_size = ").unwrap();
        assert!(SettingsEditor::open(path.clone()).is_err());
        // And it is still there, untouched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "font_size = ");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn changing_the_first_key_keeps_its_comment() {
        let dir = std::env::temp_dir().join(format!("odango-edit-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "# my settings\ntheme = \"nord\"\nfont_size = 14\n").unwrap();
        let mut e = SettingsEditor::open(path.clone()).unwrap();
        e.set_str("theme", "gruvbox-dark");
        e.set_str("font_family", "x");
        e.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my settings"), "{text}");
        assert!(text.contains("theme = \"gruvbox-dark\""), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod symlink_tests {
    use super::*;

    #[test]
    fn symlinked_config_stays_a_link_and_target_is_written() {
        let dir = std::env::temp_dir().join(format!("odango-edit-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        let target = dir.join("real/config.toml");
        std::fs::write(&target, "# dotfiles\nfont_size = 12\n").unwrap();
        let link = dir.join("cfg/config.toml");
        std::os::unix::fs::symlink("../real/config.toml", &link).unwrap();

        let mut e = SettingsEditor::open(link.clone()).unwrap();
        e.set_float("font_size", 18.0);
        e.save().unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("../real/config.toml")
        );
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("# dotfiles"), "{text}");
        assert!(text.contains("font_size = 18.0"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod grouping_tests {
    use super::*;

    fn editor(text: &str) -> SettingsEditor {
        SettingsEditor {
            path: PathBuf::from("/nonexistent/config.toml"),
            doc: text.parse().unwrap(),
        }
    }

    #[test]
    fn new_keys_join_their_group() {
        let mut e = editor(
            "# mine\ntheme = \"nord\"\nfont_family = \"Hack\"\n\nshell = \"zsh\" # login\n\n\
             [keys]\n\"ctrl+t\" = \"new_tab\"\n",
        );
        // Next to the other font key, before `shell`.
        e.set_float("font_size", 14.0);
        // No cursor key yet: after the font group, with a heading.
        e.set_str("cursor_style", "bar");
        // A later group than everything: at the end of the values.
        e.set_bool("enable_modules", true);
        // Changing a key leaves it where it is.
        e.set_str("theme", "dracula");
        assert_eq!(
            e.doc.to_string(),
            "# mine\ntheme = \"dracula\"\nfont_family = \"Hack\"\nfont_size = 14.0\n\
             \n# Cursor\ncursor_style = \"bar\"\n\nshell = \"zsh\" # login\n\
             \n# Modules\nenable_modules = true\n\n\
             [keys]\n\"ctrl+t\" = \"new_tab\"\n"
        );
    }

    #[test]
    fn an_empty_file_gets_headings_without_a_blank_first_line() {
        let mut e = editor("");
        e.set_float("font_size", 13.0);
        e.set_str("theme", "nord");
        assert_eq!(
            e.doc.to_string(),
            "# Font\nfont_size = 13.0\n\n# Theme\ntheme = \"nord\"\n"
        );
    }
}
