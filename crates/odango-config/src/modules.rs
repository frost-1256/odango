//! Module manifests: `modules/<name>/module.toml` next to the config file.
//!
//! ```toml
//! run = "python3 main.py"     # a shell command line, run in the module's directory
//! # run = ["./main", "--x"]   # or the program and its arguments
//! start = "lazy"              # "lazy" (on its first action) or "startup"
//! events = ["command_finished", "pane_opened", "pane_closed", "focus_changed", "bell",
//!           "title_changed", "copy", "resize", "key"]
//! enabled = true
//!
//! [actions]                   # bindable as "<module>.<action>"
//! lazygit = "Open lazygit"
//! ```
//!
//! A module that subscribes to events starts with the window. The protocol
//! itself is in the `odango` crate (`modules.rs`, `docs/DESIGN.md` §8.11).

use std::path::{Path, PathBuf};

/// Events a module can subscribe to (the `action` event always comes).
pub const EVENTS: &[&str] = &[
    "command_finished",
    "pane_opened",
    "pane_closed",
    "focus_changed",
    "bell",
    "title_changed",
    "copy",
    "resize",
    "key",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Run {
    /// `sh -c LINE`
    Shell(String),
    /// Program and arguments.
    Argv(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// The directory name; action names start with it.
    pub name: String,
    pub dir: PathBuf,
    pub run: Run,
    pub startup: bool,
    pub events: Vec<String>,
    /// `(action, title)`, in file order.
    pub actions: Vec<(String, String)>,
    /// `enabled = false` turns it off without removing it.
    pub enabled: bool,
}

/// `a-z 0-9 _ -`: module and action names (`git.lazygit`).
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The modules directory for a config file.
pub fn dir_for(config: &Path) -> Option<PathBuf> {
    Some(config.parent()?.join("modules"))
}

/// Every enabled module under `dir`, sorted by name, and warnings about
/// the ones that cannot be read.
pub fn discover(dir: &Path) -> (Vec<Manifest>, Vec<String>) {
    let (mut found, w) = discover_all(dir);
    found.retain(|m| m.enabled);
    (found, w)
}

/// Like [`discover`], disabled modules included (the settings screen).
pub fn discover_all(dir: &Path) -> (Vec<Manifest>, Vec<String>) {
    let mut found = Vec::new();
    let mut w = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (found, w);
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("module.toml").is_file())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        if !valid_name(&name) {
            w.push(format!(
                "module `{name}`: directory names are a-z, 0-9, _ and -"
            ));
            continue;
        }
        let text = match std::fs::read_to_string(dir.join("module.toml")) {
            Ok(t) => t,
            Err(e) => {
                w.push(format!("module `{name}`: {e}"));
                continue;
            }
        };
        match parse(&name, &dir, &text, &mut w) {
            Ok(m) => found.push(m),
            Err(e) => w.push(format!("module `{name}`: {e}")),
        }
    }
    (found, w)
}

/// One manifest.
pub fn parse(name: &str, dir: &Path, text: &str, w: &mut Vec<String>) -> Result<Manifest, String> {
    let t: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let enabled = t.get("enabled").and_then(toml::Value::as_bool) != Some(false);
    let run = match t.get("run") {
        Some(toml::Value::String(s)) if !s.trim().is_empty() => Run::Shell(s.clone()),
        Some(toml::Value::Array(a)) if !a.is_empty() => Run::Argv(
            a.iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or("`run` must be a string or a list of strings")?,
        ),
        _ => return Err("`run` must be a string or a list of strings".into()),
    };
    let mut events = Vec::new();
    if let Some(v) = t.get("events") {
        let list = v.as_array().ok_or("`events` must be a list")?;
        for e in list {
            match e.as_str() {
                Some(e) if EVENTS.contains(&e) => events.push(e.to_owned()),
                _ => w.push(format!(
                    "module `{name}`: unknown event {e:?} (known: {})",
                    EVENTS.join(", ")
                )),
            }
        }
    }
    let startup = match t.get("start").map(|v| v.as_str()) {
        None | Some(Some("lazy")) => !events.is_empty(),
        Some(Some("startup")) => true,
        _ => return Err("`start` must be \"lazy\" or \"startup\"".into()),
    };
    let mut actions = Vec::new();
    if let Some(v) = t.get("actions") {
        let table = v.as_table().ok_or("`actions` must be a table")?;
        for (action, title) in table {
            if !valid_name(action) {
                w.push(format!(
                    "module `{name}`: action `{action}`: names are a-z, 0-9, _ and -"
                ));
                continue;
            }
            let title = title.as_str().unwrap_or(action).to_owned();
            actions.push((action.clone(), title));
        }
    }
    for key in t.keys() {
        if !["run", "start", "events", "actions", "enabled"].contains(&key.as_str()) {
            w.push(format!("module `{name}`: unknown key `{key}`"));
        }
    }
    Ok(Manifest {
        name: name.to_owned(),
        dir: dir.to_owned(),
        run,
        startup,
        events,
        actions,
        enabled,
    })
}

/// Turn a module on or off: `enabled = …` in its `module.toml`, the rest of
/// the file as it was.
pub fn set_enabled(dir: &Path, on: bool) -> std::io::Result<()> {
    let path = dir.join("module.toml");
    let text = std::fs::read_to_string(&path)?;
    std::fs::write(&path, with_enabled(&text, on))
}

fn with_enabled(text: &str, on: bool) -> String {
    let line = format!("enabled = {on}");
    let mut out = String::with_capacity(text.len() + line.len() + 1);
    let mut done = false;
    let mut top = true;
    for l in text.split_inclusive('\n') {
        let t = l.trim_start();
        if t.starts_with('[') {
            top = false;
        }
        let is_enabled = t
            .strip_prefix("enabled")
            .is_some_and(|rest| rest.trim_start().starts_with('='));
        if top && !done && is_enabled {
            out.push_str(&line);
            out.push('\n');
            done = true;
        } else {
            out.push_str(l);
        }
    }
    if done { out } else { format!("{line}\n{text}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(text: &str) -> (Result<Manifest, String>, Vec<String>) {
        let mut w = Vec::new();
        (parse("git", Path::new("/m/git"), text, &mut w), w)
    }

    #[test]
    fn reads_a_manifest() {
        let (m, w) = manifest(
            "run = \"python3 main.py\"\nevents = [\"bell\", \"key\", \"nope\"]\n\
             [actions]\nlazygit = \"Open lazygit\"\nstatus = \"Status\"\n",
        );
        let m = m.unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(m.run, Run::Shell("python3 main.py".into()));
        assert_eq!(m.events, ["bell", "key"]);
        // Subscribing to events means starting with the window.
        assert!(m.startup);
        assert_eq!(m.actions[0], ("lazygit".into(), "Open lazygit".into()));
    }

    #[test]
    fn lazy_argv_disabled_and_broken() {
        let (m, w) = manifest("run = [\"./main\", \"-v\"]\n[actions]\nx = \"X\"");
        let m = m.unwrap();
        assert!(w.is_empty());
        assert!(!m.startup);
        assert_eq!(m.run, Run::Argv(vec!["./main".into(), "-v".into()]));
        assert!(!manifest("run = \"x\"\nenabled = false").0.unwrap().enabled);
        assert!(manifest("start = \"lazy\"").0.is_err());
        assert!(manifest("run = \"x\"\nstart = \"never\"").0.is_err());
    }

    #[test]
    fn toggles_enabled_in_place() {
        let text = "# git\nrun = \"x\"\nenabled = true\n[actions]\nenabled = \"y\"\n";
        assert_eq!(
            with_enabled(text, false),
            "# git\nrun = \"x\"\nenabled = false\n[actions]\nenabled = \"y\"\n"
        );
        assert_eq!(
            with_enabled("run = \"x\"\n", false),
            "enabled = false\nrun = \"x\"\n"
        );
    }

    #[test]
    fn discovers_directories() {
        let root = std::env::temp_dir().join(format!("odango-mods-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, text) in [
            ("b", "run = \"b\""),
            ("a", "run = \"a\""),
            ("Bad", "run = \"x\""),
            ("off", "run = \"x\"\nenabled = false"),
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("module.toml"), text).unwrap();
        }
        std::fs::create_dir_all(root.join("empty")).unwrap();
        let (found, w) = discover(&root);
        let names: Vec<_> = found.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(discover_all(&root).0.len(), 3);
        set_enabled(&root.join("off"), true).unwrap();
        assert_eq!(discover(&root).0.len(), 3);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
