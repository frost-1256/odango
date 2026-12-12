//! odango's terminfo entry (`xterm-odango`).
//!
//! The compiled entry is built into the binary and written once per version
//! to the cache directory; shells get `TERM=xterm-odango` with `TERMINFO`
//! pointing there (ncurses still falls back to the system database for
//! other names). The Nix package also installs it under `share/terminfo`, so
//! programs that drop `TERMINFO` (sudo) find it in the profile.
//!
//! Without the entry (no cache directory, or `term` set to another name in
//! the config) shells get `xterm-256color`, which every host knows.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const NAME: &str = "xterm-odango";
/// The name shells get when odango's entry is not available.
pub const FALLBACK: &str = "xterm-256color";

const COMPILED: &[u8] = include_bytes!("../terminfo/x/xterm-odango");

/// (TERM, TERMINFO) for new shells.
static TERM: Mutex<Option<(String, Option<PathBuf>)>> = Mutex::new(None);

/// Use `term` for shells spawned from now on. For `xterm-odango` the entry
/// is written to the cache directory first; if that fails shells get
/// `xterm-256color`.
pub fn set(term: &str) -> io::Result<()> {
    let value = if term == NAME {
        match install(&crate::integration::cache_dir()?) {
            Ok(dir) => (NAME.to_owned(), Some(dir)),
            Err(e) => {
                *TERM.lock().unwrap_or_else(|e| e.into_inner()) = Some((FALLBACK.to_owned(), None));
                return Err(e);
            }
        }
    } else {
        (term.to_owned(), None)
    };
    *TERM.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
    Ok(())
}

/// TERM and TERMINFO for a new shell.
pub(crate) fn current() -> (String, Option<PathBuf>) {
    TERM.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| (FALLBACK.to_owned(), None))
}

/// Write the compiled entry under `base` (if this version's is not there
/// yet) and return the directory to use as `TERMINFO`.
pub fn install(base: &Path) -> io::Result<PathBuf> {
    let dir = base
        .join("odango")
        .join("terminfo")
        .join(format!("{:016x}", fnv(COMPILED)));
    let file = dir.join("x").join(NAME);
    if std::fs::read(&file).ok().as_deref() != Some(COMPILED) {
        std::fs::create_dir_all(file.parent().unwrap())?;
        // Written next to it and renamed: a shell starting meanwhile never
        // sees half a file.
        let tmp = dir
            .join("x")
            .join(format!(".{NAME}.{}", std::process::id()));
        std::fs::write(&tmp, COMPILED)?;
        std::fs::rename(&tmp, &file)?;
    }
    Ok(dir)
}

fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_entry_is_xterm_odango() {
        // Extended-number format magic (ncurses 6.1+) or the legacy one.
        let magic = u16::from_le_bytes([COMPILED[0], COMPILED[1]]);
        assert!(magic == 0o1036 || magic == 0o432, "magic {magic:o}");
        let names = &COMPILED[12..];
        assert!(names.starts_with(b"xterm-odango|"));
    }

    #[test]
    fn install_writes_the_entry_once() {
        let base = std::env::temp_dir().join(format!("odango-terminfo-{}", std::process::id()));
        let dir = install(&base).unwrap();
        assert_eq!(std::fs::read(dir.join("x").join(NAME)).unwrap(), COMPILED);
        assert_eq!(install(&base).unwrap(), dir);
        std::fs::remove_dir_all(base).unwrap();
    }
}
