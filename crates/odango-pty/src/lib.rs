//! PTY spawning and I/O.

pub mod integration;
pub mod terminfo;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use rustix::fs::{Mode, OFlags};
use rustix::pty::OpenptFlags;
use rustix::termios::{self, InputModes, OptionalActions, Winsize};

/// Terminal size in cells and pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl WinSize {
    fn to_winsize(self) -> Winsize {
        Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: self.cols.saturating_mul(self.cell_width),
            ws_ypixel: self.rows.saturating_mul(self.cell_height),
        }
    }
}

/// Environment variables the terminal set for its own process only.
static PRIVATE_ENV: Mutex<Vec<OsString>> = Mutex::new(Vec::new());

/// Keep the environment variable `name` out of every child spawned from now
/// on: for settings the terminal applies to itself (e.g. GPU driver tuning)
/// that must not leak into the shell and the programs it runs.
pub fn hide_env_from_children(name: impl Into<OsString>) {
    PRIVATE_ENV
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(name.into());
}

/// A child process attached to a pseudo terminal.
pub struct Pty {
    master: OwnedFd,
    child: Child,
}

impl Pty {
    /// Spawn `program` (or `$SHELL`, falling back to `/bin/sh`) on a new PTY.
    pub fn spawn(program: Option<&OsStr>, size: WinSize) -> io::Result<Self> {
        Self::spawn_in(program, size, None)
    }

    /// [`Pty::spawn`] in directory `cwd` (ignored if it no longer exists).
    pub fn spawn_in(
        program: Option<&OsStr>,
        size: WinSize,
        cwd: Option<&std::path::Path>,
    ) -> io::Result<Self> {
        Self::spawn_env(program, size, cwd, &[])
    }

    /// [`Pty::spawn_in`] with extra environment variables for the child.
    pub fn spawn_env(
        program: Option<&OsStr>,
        size: WinSize,
        cwd: Option<&std::path::Path>,
        env: &[(&str, &OsStr)],
    ) -> io::Result<Self> {
        Self::spawn_inner(program, &[], size, cwd, env, None)
    }

    /// [`Pty::spawn_in`] with `base` as the whole environment instead of
    /// odango's own (a launch handed to a prewarmed process brings its own).
    /// `SHELL` is taken from `base` too.
    pub fn spawn_with_env(
        program: Option<&OsStr>,
        size: WinSize,
        cwd: Option<&std::path::Path>,
        base: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> io::Result<Self> {
        Self::spawn_inner(program, &[], size, cwd, &[], Some(base))
    }

    /// Run a shell command line (`/bin/sh -c COMMAND`) instead of a shell.
    pub fn spawn_command(
        command: &str,
        size: WinSize,
        cwd: Option<&std::path::Path>,
        env: &[(&str, &OsStr)],
    ) -> io::Result<Self> {
        let args = [OsStr::new("-c"), OsStr::new(command)];
        Self::spawn_inner(Some(OsStr::new("/bin/sh")), &args, size, cwd, env, None)
    }

    fn spawn_inner(
        program: Option<&OsStr>,
        args: &[&OsStr],
        size: WinSize,
        cwd: Option<&std::path::Path>,
        env: &[(&str, &OsStr)],
        base: Option<&[(std::ffi::OsString, std::ffi::OsString)]>,
    ) -> io::Result<Self> {
        let master =
            rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
        rustix::pty::grantpt(&master)?;
        rustix::pty::unlockpt(&master)?;
        let name = rustix::pty::ptsname(&master, Vec::new())?;
        let slave = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;

        termios::tcsetwinsize(&master, size.to_winsize())?;
        let mut attrs = termios::tcgetattr(&slave)?;
        attrs.input_modes.insert(InputModes::IUTF8);
        termios::tcsetattr(&slave, OptionalActions::Now, &attrs)?;

        let shell = match base {
            Some(base) => base
                .iter()
                .find(|(k, _)| k == "SHELL")
                .map(|(_, v)| v.clone()),
            None => std::env::var_os("SHELL"),
        };
        let program = program
            .or(shell.as_deref())
            .unwrap_or(OsStr::new("/bin/sh"));

        let mut cmd = Command::new(program);
        if let Some(base) = base {
            cmd.env_clear().envs(base.iter().map(|(k, v)| (k, v)));
        }
        cmd.args(args);
        cmd.stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "odango")
            .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        let (term, terminfo) = terminfo::current();
        cmd.env("TERM", term);
        match terminfo {
            Some(dir) => cmd.env("TERMINFO", dir),
            // A TERMINFO from odango's own environment (odango started
            // inside odango) may not have the name we pass.
            None => cmd.env_remove("TERMINFO"),
        };
        if let Some(dir) = cwd.filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        for name in PRIVATE_ENV.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            cmd.env_remove(name);
        }
        cmd.envs(env.iter().copied());
        if args.is_empty() {
            integration::apply(&mut cmd, program);
        }
        unsafe {
            // Runs in the child between fork and exec: only async-signal-safe syscalls.
            cmd.pre_exec(|| {
                rustix::process::setsid()?;
                rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        Ok(Self { master, child })
    }

    /// A handle for reading output from the child.
    pub fn reader(&self) -> io::Result<File> {
        Ok(File::from(self.master.try_clone()?))
    }

    /// A handle for writing input to the child.
    pub fn writer(&self) -> io::Result<File> {
        Ok(File::from(self.master.try_clone()?))
    }

    /// Put the PTY in non-blocking mode (for an epoll-driven reader).
    ///
    /// This affects every handle from [`Pty::reader`] / [`Pty::writer`] (they share
    /// one open file description); write with [`write_all`] to handle `EAGAIN`.
    pub fn set_nonblocking(&self) -> io::Result<()> {
        let flags = rustix::fs::fcntl_getfl(&self.master)?;
        rustix::fs::fcntl_setfl(&self.master, flags | OFlags::NONBLOCK)?;
        Ok(())
    }

    pub fn resize(&self, size: WinSize) -> io::Result<()> {
        termios::tcsetwinsize(self.master.as_fd(), size.to_winsize())?;
        Ok(())
    }

    pub fn child_id(&self) -> u32 {
        self.child.id()
    }

    /// The name of the program in the foreground of the terminal when it is
    /// not the spawned shell itself (e.g. `vim` started from the shell).
    pub fn foreground_job(&self) -> Option<String> {
        let pgrp = termios::tcgetpgrp(self.master.as_fd()).ok()?;
        if pgrp.as_raw_nonzero().get() as u32 == self.child.id() {
            return None;
        }
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", pgrp.as_raw_nonzero()));
        Some(match comm {
            Ok(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => "a program".to_owned(),
        })
    }
}

/// `write_all` that also works on a non-blocking descriptor: waits for
/// writability instead of failing with `WouldBlock`.
pub fn write_all(file: &File, mut buf: &[u8]) -> io::Result<()> {
    use std::io::Write;
    while !buf.is_empty() {
        match (&*file).write(buf) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [rustix::event::PollFd::new(
                    file,
                    rustix::event::PollFlags::OUT,
                )];
                rustix::event::poll(&mut fds, None)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Hang up the session like a real terminal closing.
        if let Some(pid) = rustix::process::Pid::from_raw(self.child.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::HUP);
        }
        let _ = self.child.try_wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn runs_a_command() {
        let size = WinSize {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = Pty::spawn(Some(OsStr::new("/bin/sh")), size).unwrap();
        let mut w = pty.writer().unwrap();
        std::io::Write::write_all(&mut w, b"stty size; exit\n").unwrap();
        let mut r = pty.reader().unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        // The read fails with EIO once the child exits.
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert!(String::from_utf8_lossy(&out).contains("24 80"));
    }

    #[test]
    fn reports_the_foreground_job() {
        let size = WinSize {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = Pty::spawn(Some(OsStr::new("/bin/sh")), size).unwrap();
        let wait_for = |want: Option<&str>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let job = pty.foreground_job();
                if job.as_deref() == want {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "got {job:?}, want {want:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        // Drain output so the shell never blocks on a full PTY buffer.
        let mut r = pty.reader().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while matches!(r.read(&mut buf), Ok(n) if n > 0) {}
        });
        wait_for(None);
        let mut w = pty.writer().unwrap();
        std::io::Write::write_all(&mut w, b"sleep 30\n").unwrap();
        wait_for(Some("sleep"));
        std::io::Write::write_all(&mut w, b"\x03").unwrap();
        wait_for(None);
    }
}
