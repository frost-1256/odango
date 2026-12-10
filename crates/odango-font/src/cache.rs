//! On-disk cache of fontconfig answers, so warm starts spawn no `fc-match`.
//!
//! File: `$XDG_CACHE_HOME/odango/fonts` (plain text):
//! ```text
//! v1 <fingerprint of the fontconfig setup>
//! primary <pattern>\t<path>\t<index>
//! fallback <path>\t<index>
//! ```
//! The whole cache is discarded when the fingerprint changes (fontconfig
//! configuration edited, NixOS rebuild, fonts installed in the user font dir).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const VERSION: &str = "v1";

pub struct MatchCache {
    file: Option<PathBuf>,
    fingerprint: String,
    primary: Vec<(String, PathBuf, u32)>,
    fallbacks: Vec<(PathBuf, u32)>,
}

impl MatchCache {
    pub fn open() -> Self {
        let file = cache_dir().map(|d| d.join("odango").join("fonts"));
        let fingerprint = fingerprint();
        let mut cache = Self {
            file,
            fingerprint,
            primary: Vec::new(),
            fallbacks: Vec::new(),
        };
        if let Some(text) = cache.file.as_ref().and_then(|f| fs::read_to_string(f).ok()) {
            cache.parse(&text);
        }
        cache
    }

    fn parse(&mut self, text: &str) {
        let mut lines = text.lines();
        if lines.next() != Some(&format!("{VERSION} {}", self.fingerprint)) {
            return;
        }
        for line in lines {
            if let Some(rest) = line.strip_prefix("primary ") {
                let mut it = rest.split('\t');
                if let (Some(p), Some(path), Some(idx)) = (it.next(), it.next(), it.next())
                    && let Ok(idx) = idx.parse()
                {
                    self.primary.push((p.to_owned(), PathBuf::from(path), idx));
                }
            } else if let Some(rest) = line.strip_prefix("fallback ") {
                let mut it = rest.split('\t');
                if let (Some(path), Some(idx)) = (it.next(), it.next())
                    && let Ok(idx) = idx.parse()
                {
                    self.fallbacks.push((PathBuf::from(path), idx));
                }
            }
        }
    }

    pub fn primary(&self, pattern: &str) -> Option<(PathBuf, u32)> {
        self.primary
            .iter()
            .find(|(p, path, _)| p == pattern && path.exists())
            .map(|(_, path, idx)| (path.clone(), *idx))
    }

    pub fn fallbacks(&self) -> &[(PathBuf, u32)] {
        &self.fallbacks
    }

    pub fn set_primary(&mut self, pattern: &str, hit: &(PathBuf, u32)) {
        self.primary.retain(|(p, ..)| p != pattern);
        self.primary
            .push((pattern.to_owned(), hit.0.clone(), hit.1));
        self.save();
    }

    pub fn add_fallback(&mut self, hit: &(PathBuf, u32)) {
        if !self.fallbacks.contains(hit) {
            self.fallbacks.push(hit.clone());
            self.save();
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let mut out = format!("{VERSION} {}\n", self.fingerprint);
        for (p, path, idx) in &self.primary {
            out += &format!("primary {p}\t{}\t{idx}\n", path.display());
        }
        for (path, idx) in &self.fallbacks {
            out += &format!("fallback {}\t{idx}\n", path.display());
        }
        if let Some(dir) = file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        // Write-then-rename so a concurrent reader never sees a partial file.
        let tmp = file.with_extension(format!("tmp{}", std::process::id()));
        if fs::write(&tmp, out).is_ok() {
            let _ = fs::rename(&tmp, file);
        }
    }
}

fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
}

/// Identify the fontconfig setup: resolved config file paths (Nix store paths
/// change on rebuild) plus modification times of user config and font dirs.
fn fingerprint() -> String {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    let mut parts = Vec::new();
    for p in [
        Path::new("/etc/fonts/fonts.conf"),
        Path::new("/etc/fonts/conf.d"),
    ] {
        parts.push(
            fs::canonicalize(p)
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        );
    }
    for p in [
        config_home.join("fontconfig"),
        data_home.join("fonts"),
        home.join(".fonts"),
    ] {
        parts.push(mtime(&p));
    }
    if let Some(f) = std::env::var_os("FONTCONFIG_FILE") {
        parts.push(f.to_string_lossy().into_owned());
    }
    // Stable 64-bit FNV-1a; no need for a cryptographic hash here.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in parts.join("\u{1}").bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    format!("{h:016x}")
}

fn mtime(p: &Path) -> String {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_default()
}
