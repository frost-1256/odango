//! Session / tab / pane management (built-in multiplexer).
//!
//! One I/O thread serves every pane: it waits on all PTYs with epoll, parses
//! whatever is readable and tells the UI which panes changed
//! (`docs/DESIGN.md` §5.3). Tabs and splits (M3) build on [`Mux`].

pub mod layout;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::mem;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use odango_term::Term;
use rustix::buffer::spare_capacity;
use rustix::event::{EventfdFlags, epoll};

pub use odango_pty::{Pty, WinSize as PaneSize, integration};

pub type PaneId = u32;

/// Events sent from the I/O thread to the UI.
#[derive(Debug, Clone, Copy)]
pub enum MuxEvent {
    /// New output was parsed; redraw when convenient.
    Wakeup(PaneId),
    /// The pane's child process exited.
    Exited(PaneId),
}

/// State shared between a pane and the I/O thread.
struct Shared {
    term: Mutex<Term>,
    /// A Wakeup was sent and the UI has not drawn since (coalesces wakeups).
    wakeup_pending: AtomicBool,
}

pub struct Pane {
    id: PaneId,
    shared: Arc<Shared>,
    pty: Pty,
    writer: File,
}

impl Pane {
    pub fn id(&self) -> PaneId {
        self.id
    }

    /// Lock the terminal state. Also re-arms wakeups for this pane.
    pub fn lock_term(&self) -> MutexGuard<'_, Term> {
        self.shared.wakeup_pending.store(false, Ordering::Release);
        self.shared.term.lock().unwrap()
    }

    /// Send input to the child.
    pub fn write(&self, bytes: &[u8]) {
        let _ = odango_pty::write_all(&self.writer, bytes);
    }

    /// The shell's working directory: what it reported (OSC 7), else what
    /// the kernel says about the shell process.
    pub fn cwd(&self) -> Option<std::path::PathBuf> {
        let reported = self.lock_term().cwd().and_then(file_url_path);
        reported.or_else(|| std::fs::read_link(format!("/proc/{}/cwd", self.pty.child_id())).ok())
    }

    /// The program running in the foreground, if it isn't the shell.
    pub fn foreground_job(&self) -> Option<String> {
        self.pty.foreground_job()
    }

    pub fn resize(&self, size: PaneSize) {
        self.shared
            .term
            .lock()
            .unwrap()
            .resize(size.cols as usize, size.rows as usize);
        let _ = self.pty.resize(size);
    }
}

/// The path of a `file://host/path` URL (percent-decoded).
fn file_url_path(url: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    Some(std::ffi::OsString::from_vec(out).into())
}

enum Command {
    Add {
        id: PaneId,
        reader: File,
        responder: File,
        shared: Arc<Shared>,
    },
    Remove(PaneId),
    Shutdown,
}

/// Owns all panes and the I/O thread.
pub struct Mux {
    panes: HashMap<PaneId, Pane>,
    next_id: PaneId,
    commands: Arc<Mutex<Vec<Command>>>,
    wake: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

/// epoll user data for the command eventfd.
const WAKE_TOKEN: u64 = u64::MAX;
/// Bytes read from one pane per wakeup before moving to the next (fairness).
const READ_BUDGET: usize = 4 << 20;
const READ_BUFFER: usize = 1 << 16;

impl Mux {
    pub fn new(notify: impl Fn(MuxEvent) + Send + 'static) -> io::Result<Self> {
        let epoll = epoll::create(epoll::CreateFlags::CLOEXEC)?;
        let wake = Arc::new(rustix::event::eventfd(
            0,
            EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK,
        )?);
        epoll::add(
            &epoll,
            &*wake,
            epoll::EventData::new_u64(WAKE_TOKEN),
            epoll::EventFlags::IN,
        )?;
        let commands = Arc::new(Mutex::new(Vec::new()));

        let io = IoThread {
            epoll,
            wake: wake.clone(),
            commands: commands.clone(),
            panes: HashMap::new(),
            notify,
        };
        let thread = thread::Builder::new()
            .name("odango-io".into())
            .spawn(move || io.run())?;
        Ok(Self {
            panes: HashMap::new(),
            next_id: 1,
            commands,
            wake,
            thread: Some(thread),
        })
    }

    pub fn spawn_pane(
        &mut self,
        program: Option<&std::ffi::OsStr>,
        size: PaneSize,
        cwd: Option<&std::path::Path>,
    ) -> io::Result<PaneId> {
        let pty = Pty::spawn_in(program, size, cwd)?;
        self.add_pane(pty, size)
    }

    /// Adopt an already spawned PTY (e.g. one started at process start, before
    /// the window existed). It is resized to `size`.
    pub fn add_pane(&mut self, pty: Pty, size: PaneSize) -> io::Result<PaneId> {
        pty.set_nonblocking()?;
        pty.resize(size)?;
        let shared = Arc::new(Shared {
            term: Mutex::new(Term::new(size.cols as usize, size.rows as usize)),
            wakeup_pending: AtomicBool::new(false),
        });
        let id = self.next_id;
        self.next_id += 1;
        self.send(Command::Add {
            id,
            reader: pty.reader()?,
            responder: pty.writer()?,
            shared: shared.clone(),
        });
        let writer = pty.writer()?;
        self.panes.insert(
            id,
            Pane {
                id,
                shared,
                pty,
                writer,
            },
        );
        Ok(id)
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.get(&id)
    }

    /// Every live pane, in no particular order.
    pub fn pane_ids(&self) -> impl Iterator<Item = PaneId> + '_ {
        self.panes.keys().copied()
    }

    pub fn remove_pane(&mut self, id: PaneId) {
        if self.panes.remove(&id).is_some() {
            self.send(Command::Remove(id));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    fn send(&self, cmd: Command) {
        self.commands.lock().unwrap().push(cmd);
        let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
    }
}

impl Drop for Mux {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct IoPane {
    reader: File,
    responder: File,
    shared: Arc<Shared>,
}

struct IoThread<N> {
    epoll: OwnedFd,
    wake: Arc<OwnedFd>,
    commands: Arc<Mutex<Vec<Command>>>,
    panes: HashMap<PaneId, IoPane>,
    notify: N,
}

impl<N: Fn(MuxEvent)> IoThread<N> {
    fn run(mut self) {
        let mut events = Vec::with_capacity(64);
        let mut buf = vec![0u8; READ_BUFFER];
        loop {
            events.clear();
            match epoll::wait(&self.epoll, spare_capacity(&mut events), None) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return,
            }
            for ev in &events {
                let token = ev.data.u64();
                if token == WAKE_TOKEN {
                    if !self.handle_commands() {
                        return;
                    }
                } else {
                    self.read_pane(token as PaneId, &mut buf);
                }
            }
        }
    }

    /// Returns false on shutdown.
    fn handle_commands(&mut self) -> bool {
        let mut counter = [0u8; 8];
        let _ = rustix::io::read(&*self.wake, &mut counter);
        let commands = mem::take(&mut *self.commands.lock().unwrap());
        for cmd in commands {
            match cmd {
                Command::Add {
                    id,
                    reader,
                    responder,
                    shared,
                } => {
                    let flags = epoll::EventFlags::IN | epoll::EventFlags::RDHUP;
                    if epoll::add(
                        &self.epoll,
                        reader.as_fd(),
                        epoll::EventData::new_u64(id as u64),
                        flags,
                    )
                    .is_ok()
                    {
                        self.panes.insert(
                            id,
                            IoPane {
                                reader,
                                responder,
                                shared,
                            },
                        );
                    }
                }
                Command::Remove(id) => {
                    if let Some(p) = self.panes.remove(&id) {
                        let _ = epoll::delete(&self.epoll, p.reader.as_fd());
                    }
                }
                Command::Shutdown => return false,
            }
        }
        true
    }

    fn read_pane(&mut self, id: PaneId, buf: &mut [u8]) {
        let Some(pane) = self.panes.get_mut(&id) else {
            return;
        };
        let mut total = 0;
        let mut exited = false;
        while total < READ_BUDGET {
            let n = match pane.reader.read(buf) {
                Ok(0) => {
                    exited = true;
                    break;
                }
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // EIO: the child closed the terminal.
                Err(_) => {
                    exited = true;
                    break;
                }
            };
            total += n;
            let responses = {
                let mut term = pane.shared.term.lock().unwrap();
                term.advance(&buf[..n]);
                term.take_responses()
            };
            if !responses.is_empty() {
                let _ = odango_pty::write_all(&pane.responder, &responses);
            }
        }
        if total > 0 && !pane.shared.wakeup_pending.swap(true, Ordering::AcqRel) {
            (self.notify)(MuxEvent::Wakeup(id));
        }
        if exited {
            let p = self.panes.remove(&id).unwrap();
            let _ = epoll::delete(&self.epoll, p.reader.as_fd());
            (self.notify)(MuxEvent::Exited(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn size() -> PaneSize {
        PaneSize {
            cols: 40,
            rows: 10,
            cell_width: 8,
            cell_height: 16,
        }
    }

    #[test]
    fn many_panes_on_one_thread() {
        let (tx, rx) = mpsc::channel();
        let mut mux = Mux::new(move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();
        let ids: Vec<_> = (0..8)
            .map(|_| {
                mux.spawn_pane(Some("/bin/sh".as_ref()), size(), None)
                    .unwrap()
            })
            .collect();
        for (i, &id) in ids.iter().enumerate() {
            mux.pane(id)
                .unwrap()
                .write(format!("echo pane-{i}; exit\n").as_bytes());
        }
        let mut exited = Vec::new();
        while exited.len() < ids.len() {
            match rx.recv_timeout(Duration::from_secs(10)).expect("timed out") {
                MuxEvent::Exited(id) => exited.push(id),
                MuxEvent::Wakeup(_) => {}
            }
        }
        for (i, &id) in ids.iter().enumerate() {
            let term = mux.pane(id).unwrap().lock_term();
            let text: String = (0..term.rows())
                .flat_map(|y| term.visible_row(y).cells.iter().map(|c| c.ch).chain(['\n']))
                .collect();
            assert!(text.contains(&format!("pane-{i}")), "pane {i}: {text}");
        }
    }

    #[test]
    fn file_urls() {
        use std::path::Path;
        assert_eq!(
            super::file_url_path("file://host/home/me/my%20dir").as_deref(),
            Some(Path::new("/home/me/my dir"))
        );
        assert_eq!(
            super::file_url_path("file:///tmp").as_deref(),
            Some(Path::new("/tmp"))
        );
        assert_eq!(super::file_url_path("http://x/y"), None);
    }
}
