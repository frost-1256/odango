//! Shell integration: make zsh, bash and fish load odango's scripts (prompt
//! marks, OSC 133) without the user editing their shell config.
//!
//! - zsh: `ZDOTDIR` points at a directory whose `.zshenv` puts the user's
//!   `ZDOTDIR` back, runs their `.zshenv` and loads the integration.
//! - bash: started as `bash --posix` with `ENV` set to the script, which
//!   leaves POSIX mode and runs `~/.bashrc` itself.
//! - fish: a `vendor_conf.d` directory is put first in `XDG_DATA_DIRS`.
//!
//! The scripts are written once per version to the cache directory.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

const FILES: &[(&str, &str)] = &[
    (
        "zsh/.zshenv",
        include_str!("../shell-integration/zshenv.zsh"),
    ),
    (
        "zsh/odango.zsh",
        include_str!("../shell-integration/odango.zsh"),
    ),
    (
        "bash/odango.bash",
        include_str!("../shell-integration/odango.bash"),
    ),
    (
        "fish/fish/vendor_conf.d/odango.fish",
        include_str!("../shell-integration/odango.fish"),
    ),
];

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Write the scripts (if this version's are not there yet) and use them for
/// shells spawned from now on.
pub fn enable() -> io::Result<()> {
    enable_in(&cache_dir()?)
}

pub(crate) fn cache_dir() -> io::Result<PathBuf> {
    Ok(
        match std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => {
                PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("no HOME"))?)
                    .join(".cache")
            }
        },
    )
}

/// [`enable`] with the scripts under `base` instead of the cache directory.
pub fn enable_in(base: &Path) -> io::Result<()> {
    let dir = base
        .join("odango")
        .join("shell-integration")
        .join(format!("{:016x}", fingerprint()));
    if !dir.is_dir() {
        write_all(&dir)?;
    }
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    Ok(())
}

/// Stop setting up integration for new shells.
pub fn disable() {
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// FNV-1a of the scripts, so an upgrade writes a fresh directory.
fn fingerprint() -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (name, text) in FILES {
        for b in name.bytes().chain(text.bytes()) {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// Write into a temporary directory and rename it into place, so a shell
/// never sees half-written scripts.
fn write_all(dir: &Path) -> io::Result<()> {
    let parent = dir.parent().ok_or_else(|| io::Error::other("bad path"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    for (name, text) in FILES {
        let path = tmp.join(name);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, text)?;
    }
    match std::fs::rename(&tmp, dir) {
        Ok(()) => Ok(()),
        // Another odango got there first.
        Err(_) if dir.is_dir() => {
            let _ = std::fs::remove_dir_all(&tmp);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Set up `cmd` (about to run `program`) to load the integration.
pub(crate) fn apply(cmd: &mut Command, program: &OsStr) {
    let Some(dir) = DIR.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let name = Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("");
    match name {
        "zsh" => {
            match std::env::var_os("ZDOTDIR") {
                Some(orig) => cmd.env("ODANGO_ZDOTDIR", orig),
                None => cmd.env_remove("ODANGO_ZDOTDIR"),
            };
            cmd.env("ZDOTDIR", dir.join("zsh"));
        }
        "bash" => {
            match std::env::var_os("ENV") {
                Some(orig) => cmd.env("ODANGO_BASH_ENV", orig),
                None => cmd.env_remove("ODANGO_BASH_ENV"),
            };
            cmd.arg("--posix").env("ENV", dir.join("bash/odango.bash"));
        }
        "fish" => {
            let orig = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty());
            let mut dirs = OsString::from(dir.join("fish"));
            dirs.push(":");
            dirs.push(
                orig.as_deref()
                    .unwrap_or(OsStr::new("/usr/local/share:/usr/share")),
            );
            cmd.env("ODANGO_FISH_XDG_DATA_DIRS", orig.unwrap_or_default())
                .env("XDG_DATA_DIRS", dirs);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Pty, WinSize};
    use std::io::{Read, Write};

    /// Run `input` in `shell` with integration and a scratch `HOME`; returns
    /// everything the shell printed.
    fn run(shell: &str, home: &Path, input: &str) -> Option<String> {
        if !Path::new(shell).exists() {
            return None;
        }
        let size = WinSize {
            cols: 200,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = Pty::spawn_env(
            Some(OsStr::new(shell)),
            size,
            None,
            &[("HOME", home.as_os_str()), ("PS1", OsStr::new("$ "))],
        )
        .unwrap();
        let mut w = pty.writer().unwrap();
        w.write_all(input.as_bytes()).unwrap();
        let mut r = pty.reader().unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("odango-integ-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn zsh_and_bash_mark_prompts() {
        let home = scratch("home");
        enable_in(&home.join("cache")).unwrap();
        std::fs::write(home.join(".zshenv"), "export FROM_ZSHENV=yes\n").unwrap();
        std::fs::write(home.join(".zshrc"), "PS1='$ '\n").unwrap();
        std::fs::write(home.join(".bashrc"), "FROM_BASHRC=yes\n").unwrap();

        let script =
            "false\necho \"[$FROM_ZSHENV$FROM_BASHRC|${ZDOTDIR-unset}|${ENV-unset}]\"\nexit\n";
        for shell in ["/run/current-system/sw/bin/zsh", "/bin/zsh", "/usr/bin/zsh"].into_iter() {
            let Some(out) = run(shell, &home, script) else {
                continue;
            };
            assert!(out.contains("\x1b]133;A\x07"), "{shell}: {out:?}");
            assert!(out.contains("\x1b]133;C\x07"), "{shell}: {out:?}");
            assert!(out.contains("\x1b]133;D;1\x07"), "{shell}: {out:?}");
            // The user's .zshenv ran and ZDOTDIR is back to what it was.
            assert!(out.contains("[yes|unset|"), "{shell}: {out:?}");
            break;
        }
        for shell in [
            "/run/current-system/sw/bin/bash",
            "/bin/bash",
            "/usr/bin/bash",
        ] {
            let Some(out) = run(shell, &home, script) else {
                continue;
            };
            assert!(out.contains("\x1b]133;A\x07"), "{shell}: {out:?}");
            assert!(out.contains("\x1b]133;C\x07"), "{shell}: {out:?}");
            assert!(out.contains("\x1b]133;D;1\x07"), "{shell}: {out:?}");
            // ~/.bashrc ran, ENV did not leak.
            assert!(out.contains("[yes|"), "{shell}: {out:?}");
            assert!(out.contains("|unset]"), "{shell}: {out:?}");
            break;
        }
        if let Some(fish) = std::env::var_os("ODANGO_TEST_FISH") {
            let out = run(
                fish.to_str().unwrap(),
                &home,
                "false\necho \"[$XDG_DATA_DIRS]\"\nexit\n",
            )
            .unwrap();
            assert!(out.contains("\x1b]133;A\x07"), "fish: {out:?}");
            assert!(out.contains("\x1b]133;D;1\x07"), "fish: {out:?}");
            // Our directory is gone from XDG_DATA_DIRS again.
            assert!(!out.contains("shell-integration"), "fish: {out:?}");
        }
        disable();
        let _ = std::fs::remove_dir_all(&home);
    }
}
