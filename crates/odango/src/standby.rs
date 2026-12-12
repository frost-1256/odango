//! A prewarmed process for the next window (`prewarm = true`).
//!
//! Starting a window costs about 20 ms (mostly the GPU driver) and the shell
//! some tens more. So once a window is up, odango starts `odango --standby`
//! in the background: it loads the driver, the fonts and the shell like a
//! normal start, but makes no window and listens on a socket instead. A plain
//! `odango` connects to it first and hands over its directory, environment,
//! stdio and start time; the standby makes the window (a few ms) and the
//! launcher exits. The window then starts the next standby.
//!
//! - The shell started ahead is kept only if the launch's directory and
//!   environment are the standby's (e.g. two launches from the same
//!   compositor key binding); otherwise a new one is spawned with the
//!   launch's. Each standby is started with the last launch's, so the chain
//!   follows how odango is usually opened.
//! - A standby whose config file changed since it started declines; the
//!   launcher starts normally.
//! - Sockets are per binary, display and config location: a rebuilt odango
//!   uses its own and tells older standbys on the same display to quit.

use std::ffi::OsString;
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

/// The hidden flag a standby is started with.
pub const ARG: &str = "--standby";

const GO: u8 = b'G';
const QUIT: u8 = b'Q';
const ACCEPT: u8 = b'y';
const DECLINE: u8 = b'n';

/// Not compared when deciding whether the shell started ahead fits a launch.
const VOLATILE: &[&str] = &[
    "_",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "XDG_ACTIVATION_TOKEN",
    "DESKTOP_STARTUP_ID",
    "ODANGO_TRACE_STARTUP",
];

/// Not passed on to the next standby.
const ONE_SHOT: &[&str] = &[
    "XDG_ACTIVATION_TOKEN",
    "DESKTOP_STARTUP_ID",
    "ODANGO_TRACE_STARTUP",
];

/// A launch handed to the standby.
#[derive(Clone)]
pub struct Request {
    /// When the launcher started (for `ODANGO_TRACE_STARTUP`).
    pub started: Instant,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    /// The launcher's stdin, stdout and stderr.
    pub stdio: std::sync::Arc<Vec<OwnedFd>>,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("cwd", &self.cwd)
            .finish_non_exhaustive()
    }
}

impl Request {
    pub fn var(&self, name: &str) -> Option<&OsString> {
        self.env.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    /// Whether a shell started in `cwd` with `env` is the one this launch
    /// would have started.
    pub fn fits(&self, cwd: &Path, env: &[(OsString, OsString)]) -> bool {
        same_dir(&self.cwd, cwd) && stable(&self.env) == stable(env)
    }
}

impl Request {
    /// What keeps [`Request::fits`] from holding (for `ODANGO_TRACE_STARTUP`).
    pub fn differences(&self, cwd: &Path, env: &[(OsString, OsString)]) -> Vec<String> {
        let mut out = Vec::new();
        if !same_dir(&self.cwd, cwd) {
            out.push(format!(
                "directory {} vs {}",
                self.cwd.display(),
                cwd.display()
            ));
        }
        let (a, b) = (stable(&self.env), stable(env));
        for (k, v) in &a {
            if !b.iter().any(|(k2, v2)| k2 == k && v2 == v) {
                out.push(format!("{} differs or is new", k.to_string_lossy()));
            }
        }
        for (k, _) in &b {
            if !a.iter().any(|(k2, _)| k2 == k) {
                out.push(format!("{} is gone", k.to_string_lossy()));
            }
        }
        out
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn stable(env: &[(OsString, OsString)]) -> Vec<&(OsString, OsString)> {
    let mut v: Vec<_> = env
        .iter()
        .filter(|(k, _)| !VOLATILE.iter().any(|n| k == n))
        .collect();
    v.sort();
    v
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for &b in p.iter().chain([0u8].iter()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// `(directory, prefix shared by standbys on this display, our name)`.
fn names() -> Option<(PathBuf, String, String)> {
    let var = |n: &str| std::env::var_os(n).unwrap_or_default();
    let display = fnv(&[
        var("WAYLAND_DISPLAY").as_bytes(),
        var("DISPLAY").as_bytes(),
        odango_config::Config::path()
            .unwrap_or_default()
            .as_os_str()
            .as_bytes(),
    ]);
    let exe = std::fs::read_link("/proc/self/exe").ok()?;
    let prefix = format!("standby-{display:016x}-");
    let name = format!("{prefix}{:016x}", fnv(&[exe.as_os_str().as_bytes()]));
    Some((odango_mux::session::socket_dir(), prefix, name))
}

fn monotonic_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Launcher: hand this launch to a standby. `true` if one took it (the
/// window is its business now).
pub fn hand_off() -> bool {
    if std::env::var_os("ODANGO_NO_PREWARM").is_some() {
        return false;
    }
    let Some((dir, _, name)) = names() else {
        return false;
    };
    let Ok(stream) = UnixStream::connect(dir.join(format!("{name}.sock"))) else {
        return false;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut body = Vec::with_capacity(8192);
    body.extend_from_slice(&monotonic_ns().to_le_bytes());
    let cwd = cwd.as_os_str().as_bytes();
    body.extend_from_slice(&(cwd.len() as u32).to_le_bytes());
    body.extend_from_slice(cwd);
    for (k, v) in std::env::vars_os() {
        body.extend_from_slice(k.as_bytes());
        body.push(b'=');
        body.extend_from_slice(v.as_bytes());
        body.push(0);
    }
    send(&stream, GO, &body, true).is_ok() && reply(&stream) == Some(ACCEPT)
}

/// The header (tag, body length) goes with the stdio descriptors.
fn send(stream: &UnixStream, tag: u8, body: &[u8], stdio: bool) -> std::io::Result<()> {
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..].copy_from_slice(&(body.len() as u32).to_le_bytes());
    let fds = [
        rustix::stdio::stdin(),
        rustix::stdio::stdout(),
        rustix::stdio::stderr(),
    ];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if stdio {
        control.push(SendAncillaryMessage::ScmRights(&fds));
    }
    let sent = rustix::net::sendmsg(
        stream,
        &[IoSlice::new(&header)],
        &mut control,
        SendFlags::empty(),
    )?;
    if sent != header.len() {
        return Err(std::io::ErrorKind::WriteZero.into());
    }
    (&*stream).write_all(body)
}

fn reply(stream: &UnixStream) -> Option<u8> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut b = [0u8];
    (&*stream).read_exact(&mut b).ok()?;
    Some(b[0])
}

/// What a standby was started with, to notice a changed config.
fn config_stamp() -> Option<SystemTime> {
    let path = odango_config::Config::path()?;
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// What the standby's thread reports to the event loop.
#[derive(Debug, Clone)]
pub enum Event {
    Go(Request),
    Quit,
}

/// A standby waiting for a launch: holds the lock that keeps a second one
/// from starting. Dropping it (when the launch is taken) lets the window
/// start the next.
pub struct Standby {
    _lock: OwnedFd,
    dir: PathBuf,
    prefix: String,
    name: String,
}

impl Standby {
    /// Take the standby lock. `None` if another standby holds it.
    pub fn lock() -> Option<Self> {
        let (dir, prefix, name) = names()?;
        std::fs::create_dir_all(&dir).ok()?;
        let lock = rustix::fs::open(
            dir.join(format!("{name}.lock")),
            rustix::fs::OFlags::CREATE | rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .ok()?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).ok()?;
        Some(Self {
            _lock: lock,
            dir,
            prefix,
            name,
        })
    }

    /// Listen for one launch (or a request to quit) on a thread.
    pub fn listen(&self, on_event: impl Fn(Event) + Send + 'static) -> Option<()> {
        // Older binaries' standbys on this display would never be used again.
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let file = entry.file_name();
                let file = file.to_string_lossy();
                if file.starts_with(&self.prefix)
                    && file.ends_with(".sock")
                    && !file.starts_with(&self.name)
                    && let Ok(stream) = UnixStream::connect(entry.path())
                {
                    let _ = send(&stream, QUIT, &[], false);
                }
            }
        }
        let path = self.dir.join(format!("{}.sock", self.name));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).ok()?;
        let stamp = config_stamp();
        std::thread::Builder::new()
            .name("odango-standby".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    match receive(&stream) {
                        Some(Received::Quit) => {
                            let _ = std::fs::remove_file(&path);
                            on_event(Event::Quit);
                            return;
                        }
                        Some(Received::Go(request)) => {
                            // Nobody else may get this process.
                            let _ = std::fs::remove_file(&path);
                            if config_stamp() != stamp {
                                let _ = (&stream).write_all(&[DECLINE]);
                                on_event(Event::Quit);
                            } else {
                                let _ = (&stream).write_all(&[ACCEPT]);
                                on_event(Event::Go(request));
                            }
                            return;
                        }
                        None => {}
                    }
                }
            })
            .ok()?;
        Some(())
    }
}

enum Received {
    Go(Request),
    Quit,
}

fn receive(stream: &UnixStream) -> Option<Received> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut header = [0u8; 5];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = rustix::net::recvmsg(
        stream,
        &mut [IoSliceMut::new(&mut header)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )
    .ok()?;
    let mut stdio = Vec::new();
    for msg in control.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = msg {
            stdio.extend(fds);
        }
    }
    if got.bytes < header.len() {
        (&*stream).read_exact(&mut header[got.bytes..]).ok()?;
    }
    let len = u32::from_le_bytes(header[1..].try_into().ok()?) as usize;
    if len > 1 << 22 {
        return None;
    }
    let mut body = vec![0u8; len];
    (&*stream).read_exact(&mut body).ok()?;
    match header[0] {
        QUIT => Some(Received::Quit),
        GO => parse(&body, stdio).map(Received::Go),
        _ => None,
    }
}

fn parse(body: &[u8], stdio: Vec<OwnedFd>) -> Option<Request> {
    let started_ns = u64::from_le_bytes(body.get(..8)?.try_into().ok()?);
    let cwd_len = u32::from_le_bytes(body.get(8..12)?.try_into().ok()?) as usize;
    let cwd = PathBuf::from(OsString::from_vec(body.get(12..12 + cwd_len)?.to_vec()));
    let env = body[12 + cwd_len..]
        .split(|&b| b == 0)
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| {
            let eq = kv.iter().position(|&b| b == b'=')?;
            Some((
                OsString::from_vec(kv[..eq].to_vec()),
                OsString::from_vec(kv[eq + 1..].to_vec()),
            ))
        })
        .collect();
    let ago = Duration::from_nanos(monotonic_ns().saturating_sub(started_ns));
    Some(Request {
        started: Instant::now().checked_sub(ago).unwrap_or_else(Instant::now),
        cwd,
        env,
        stdio: std::sync::Arc::new(stdio.into_iter().take(3).collect()),
    })
}

/// Point our stdio at the launcher's.
pub fn adopt_stdio(stdio: &[OwnedFd]) {
    if let [stdin, stdout, stderr] = stdio {
        let _ = rustix::stdio::dup2_stdin(stdin.as_fd());
        let _ = rustix::stdio::dup2_stdout(stdout.as_fd());
        let _ = rustix::stdio::dup2_stderr(stderr.as_fd());
    }
}

/// Window: start the next standby (unless one is waiting) with the given
/// launch's directory and environment, detached from us.
pub fn spawn_next(cwd: &Path, env: &[(OsString, OsString)]) {
    let Some((dir, _, name)) = names() else {
        return;
    };
    // A waiting standby holds the lock.
    if let Ok(lock) = std::fs::File::open(dir.join(format!("{name}.lock")))
        && rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockShared).is_err()
    {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(ARG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    cmd.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    // Meant for one window only.
    for n in ONE_SHOT {
        cmd.env_remove(n);
    }
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            rustix::process::setsid()?;
            Ok(())
        });
    }
    if let Ok(mut child) = cmd.spawn() {
        // Reap it if it exits while we run (e.g. another took the lock).
        let _ = std::thread::Builder::new()
            .name("odango-standby-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut body = Vec::new();
        body.extend_from_slice(&monotonic_ns().to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(b"/tmp");
        body.extend_from_slice(b"A=1\0B=x=y\0");
        send(&a, GO, &body, true).unwrap();
        let Some(Received::Go(r)) = receive(&b) else {
            panic!("no request");
        };
        assert_eq!(r.cwd, PathBuf::from("/tmp"));
        assert_eq!(r.var("B").unwrap(), "x=y");
        assert_eq!(r.stdio.len(), 3);
        assert!(r.started <= Instant::now());
    }

    #[test]
    fn volatile_variables_do_not_matter() {
        let env = |extra: &str| -> Vec<(OsString, OsString)> {
            vec![("HOME".into(), "/h".into()), (extra.into(), "1".into())]
        };
        let r = Request {
            started: Instant::now(),
            cwd: "/".into(),
            env: env("XDG_ACTIVATION_TOKEN"),
            stdio: Default::default(),
        };
        assert!(r.fits(Path::new("/"), &env("SHLVL")));
        assert!(!r.fits(Path::new("/"), &env("FOO")));
        assert!(!r.fits(Path::new("/tmp"), &env("SHLVL")));
    }
}
