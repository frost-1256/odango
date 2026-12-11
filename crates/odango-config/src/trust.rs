//! Which modules the user allowed to run (docs/DESIGN.md §8.16).
//!
//! A module runs as the user, with no sandbox, so odango only starts one
//! the user said yes to. The answer is kept per module directory together
//! with a SHA-256 of everything in it: change a file (a `git pull`, an
//! edit, someone else's hand) and odango asks again.
//!
//! The list lives in `$XDG_STATE_HOME/odango/modules.allow` (by default
//! `~/.local/state/odango/`), away from the config, which may be shared or
//! generated: copying someone's config never copies their answers.

use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Not hashed: they change on their own (git, Python's bytecode cache).
const SKIP: &[&str] = &[".git", "__pycache__"];
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 512 << 20;
const MAX_DEPTH: usize = 16;

/// The fingerprint of a module directory: SHA-256 (hex) over every file's
/// path, executable bit and contents, in name order. Symbolic links are
/// followed (home-manager links modules into the Nix store).
pub fn fingerprint(dir: &Path) -> io::Result<String> {
    let mut walk = Walk {
        hash: Sha256::new(),
        files: 0,
        bytes: 0,
        buf: vec![0; 64 << 10],
    };
    walk.dir(dir, "", 0)?;
    Ok(hex(&walk.hash.finish()))
}

struct Walk {
    hash: Sha256,
    files: usize,
    bytes: u64,
    buf: Vec<u8>,
}

impl Walk {
    fn dir(&mut self, dir: &Path, rel: &str, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(io::Error::other(format!("{rel}: nested too deep")));
        }
        let mut names: Vec<_> = std::fs::read_dir(dir)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<_>>()?;
        names.sort();
        for name in names {
            let Some(name) = name.to_str().map(str::to_owned) else {
                return Err(io::Error::other(format!("{rel}: a file name is not UTF-8")));
            };
            if SKIP.contains(&name.as_str()) {
                continue;
            }
            let path = dir.join(&name);
            let rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let meta = std::fs::metadata(&path)?;
            if meta.is_dir() {
                self.hash.update(b"d\0");
                self.hash.update(rel.as_bytes());
                self.hash.update(b"\0");
                self.dir(&path, &rel, depth + 1)?;
            } else if meta.is_file() {
                self.files += 1;
                self.bytes += meta.len();
                if self.files > MAX_FILES || self.bytes > MAX_BYTES {
                    return Err(io::Error::other("too many or too large files to check"));
                }
                let exec = meta.permissions().mode() & 0o111 != 0;
                self.hash.update(if exec { b"x\0" } else { b"f\0" });
                self.hash.update(rel.as_bytes());
                self.hash.update(b"\0");
                self.hash.update(&meta.len().to_le_bytes());
                let mut file = std::fs::File::open(&path)?;
                let mut read = 0u64;
                loop {
                    let n = file.read(&mut self.buf)?;
                    if n == 0 {
                        break;
                    }
                    read += n as u64;
                    self.hash.update(&self.buf[..n]);
                }
                if read != meta.len() {
                    return Err(io::Error::other(format!("{rel}: changed while reading")));
                }
            }
            // Sockets and FIFOs: nothing to run.
        }
        Ok(())
    }
}

/// The default place for the list.
pub fn store_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(state.join("odango/modules.allow"))
}

/// The allowed modules: (fingerprint, module directory).
#[derive(Default, Debug)]
pub struct Trust {
    entries: Vec<(String, PathBuf)>,
}

impl Trust {
    /// Read the list (a missing or unreadable file is an empty list).
    pub fn load(path: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let entries = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let (hash, dir) = l.split_once(' ')?;
                (hash.len() == 64 && !dir.is_empty()).then(|| (hash.into(), dir.into()))
            })
            .collect();
        Self { entries }
    }

    pub fn is_allowed(&self, dir: &Path, fingerprint: &str) -> bool {
        self.entries
            .iter()
            .any(|(h, d)| d == dir && h == fingerprint)
    }

    /// Whether `dir` was allowed with some (maybe older) contents.
    pub fn knows(&self, dir: &Path) -> bool {
        self.entries.iter().any(|(_, d)| d == dir)
    }

    /// Allow `dir` as it is now (replacing an older answer).
    pub fn allow(&mut self, dir: &Path, fingerprint: &str) {
        self.revoke(dir);
        self.entries.push((fingerprint.into(), dir.into()));
    }

    pub fn revoke(&mut self, dir: &Path) -> bool {
        let n = self.entries.len();
        self.entries.retain(|(_, d)| d != dir);
        self.entries.len() != n
    }

    /// Write the list (only the user can read or write it).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = String::from(
            "# Modules odango may run: SHA-256 of the module directory, then its path.\n\
             # Edit with `odango modules allow|revoke NAME`.\n",
        );
        for (hash, dir) in &self.entries {
            let Some(d) = dir.to_str().filter(|d| !d.contains('\n')) else {
                continue;
            };
            text.push_str(&format!("{hash} {d}\n"));
        }
        let tmp = path.with_extension("allow.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 (FIPS 180-4). Small and only for fingerprints, so no crate.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            filled: 0,
            length: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let n = (64 - self.filled).min(data.len());
            self.block[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled == 64 {
                let block = self.block;
                self.compress(&block);
                self.filled = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.length.wrapping_mul(8);
        self.update(&[0x80]);
        while self.filled != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0; 32];
        for (o, s) in out.chunks_exact_mut(4).zip(self.state) {
            o.copy_from_slice(&s.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex(&h.finish())
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Split across updates the same as in one.
        let million = vec![b'a'; 1_000_000];
        let mut h = Sha256::new();
        for c in million.chunks(997) {
            h.update(c);
        }
        assert_eq!(
            hex(&h.finish()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn fingerprints_follow_the_contents() {
        let root = std::env::temp_dir().join(format!("odango-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("lib/__pycache__")).unwrap();
        std::fs::write(root.join("module.toml"), "run = \"x\"\n").unwrap();
        std::fs::write(root.join("lib/a.py"), "print(1)\n").unwrap();
        let first = fingerprint(&root).unwrap();
        assert_eq!(first, fingerprint(&root).unwrap());
        // Bytecode caches do not count.
        std::fs::write(root.join("lib/__pycache__/a.pyc"), "junk").unwrap();
        assert_eq!(first, fingerprint(&root).unwrap());
        // Contents, new files and the executable bit do.
        std::fs::write(root.join("lib/a.py"), "print(2)\n").unwrap();
        let second = fingerprint(&root).unwrap();
        assert_ne!(first, second);
        std::fs::write(root.join("lib/b.py"), "").unwrap();
        let third = fingerprint(&root).unwrap();
        assert_ne!(second, third);
        std::fs::set_permissions(
            root.join("lib/b.py"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_ne!(third, fingerprint(&root).unwrap());

        let store = root.join("state/modules.allow");
        let mut t = Trust::load(&store);
        let dir = root.join("lib");
        assert!(!t.is_allowed(&dir, &first) && !t.knows(&dir));
        t.allow(&dir, &first);
        t.allow(&dir, &second);
        t.save(&store).unwrap();
        let t = Trust::load(&store);
        assert!(t.is_allowed(&dir, &second) && !t.is_allowed(&dir, &first));
        assert!(t.knows(&dir));
        let mode = std::fs::metadata(&store).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let mut t = t;
        assert!(t.revoke(&dir) && !t.knows(&dir));
        let _ = std::fs::remove_dir_all(&root);
    }
}
