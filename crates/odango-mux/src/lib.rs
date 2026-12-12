//! Session / tab / pane management (built-in multiplexer).
//!
//! One I/O thread serves every pane: it waits on all PTYs with epoll, parses
//! whatever is readable and tells the UI which panes changed
//! (`docs/DESIGN.md` §5.3). During a flood it only reads and leaves the
//! parsing to one parser thread, so the two overlap (§8.25). Tabs and splits
//! (M3) build on [`Mux`].

pub mod layout;
pub mod proto;
pub mod session;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::mem;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use odango_term::Term;
use rustix::buffer::spare_capacity;
use rustix::event::{EventfdFlags, epoll};

pub use odango_pty::{Pty, WinSize as PaneSize, integration, terminfo};

pub type PaneId = u32;

/// Events sent from the I/O thread (or the session connection) to the UI.
#[derive(Debug, Clone)]
pub enum MuxEvent {
    /// New output was parsed; redraw when convenient.
    Wakeup(PaneId),
    /// The pane's child process exited.
    Exited(PaneId),
    /// Session: panes appeared; call [`Mux::sync`].
    PanesChanged,
    /// Session: another client (or `odango cli`) changed the tabs.
    Layout(Vec<u8>),
    /// Session: the connection to the server is gone.
    Disconnected,
}

/// What happened to a pane's terminal, as seen by a [`Tap`].
pub enum Tapped<'a> {
    Output(&'a [u8]),
    /// Columns, rows, and the cell size in pixels.
    Resized(u16, u16, [u16; 2]),
}

/// Called with every change to a pane's terminal while its lock is held, so
/// a copy fed the same changes stays identical (the session server).
pub type Tap = Arc<dyn Fn(PaneId, Tapped) + Send + Sync>;

/// State shared between a pane and the I/O thread.
pub(crate) struct Shared {
    pub(crate) term: Mutex<Term>,
    /// A Wakeup was sent and the UI has not drawn since (coalesces wakeups).
    pub(crate) wakeup_pending: AtomicBool,
    tap: Option<Tap>,
}

impl Shared {
    pub(crate) fn new(term: Term, tap: Option<Tap>) -> Arc<Self> {
        Arc::new(Self {
            term: Mutex::new(term),
            wakeup_pending: AtomicBool::new(false),
            tap,
        })
    }
}

enum Backend {
    Local {
        pty: Pty,
        writer: File,
    },
    /// A pane of a session server; its terminal mirrors the server's.
    Remote {
        link: Arc<session::Link>,
        /// The last size asked of the server. The mirrored terminal lags
        /// behind it, so it cannot tell whether a resize is needed.
        sent: Mutex<Option<[u16; 4]>>,
    },
}

pub struct Pane {
    id: PaneId,
    shared: Arc<Shared>,
    backend: Backend,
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
        match &self.backend {
            Backend::Local { writer, .. } => {
                let _ = odango_pty::write_all(writer, bytes);
            }
            Backend::Remote { link, .. } => link.send(&proto::Msg::Input {
                pane: self.id,
                bytes: bytes.to_vec(),
            }),
        }
    }

    /// The shell's working directory: what it reported (OSC 7), else what
    /// the kernel says about the shell process.
    pub fn cwd(&self) -> Option<std::path::PathBuf> {
        let reported = self.lock_term().cwd().and_then(file_url_path);
        reported.or_else(|| match &self.backend {
            Backend::Local { pty, .. } => {
                std::fs::read_link(format!("/proc/{}/cwd", pty.child_id())).ok()
            }
            Backend::Remote { link, .. } => link
                .query(self.id, proto::Query::Cwd)
                .map(std::path::PathBuf::from),
        })
    }

    /// The program running in the foreground, if it isn't the shell.
    pub fn foreground_job(&self) -> Option<String> {
        match &self.backend {
            Backend::Local { pty, .. } => pty.foreground_job(),
            Backend::Remote { link, .. } => link.query(self.id, proto::Query::ForegroundJob),
        }
    }

    pub fn resize(&self, size: PaneSize) {
        match &self.backend {
            Backend::Local { pty, .. } => {
                {
                    let mut term = self.shared.term.lock().unwrap();
                    let before = (term.cols(), term.rows(), term.cell_size());
                    term.resize(size.cols as usize, size.rows as usize);
                    term.set_cell_size(size.cell_width as u32, size.cell_height as u32);
                    let (cw, ch) = term.cell_size();
                    if let Some(tap) = &self.shared.tap
                        && before != (term.cols(), term.rows(), (cw, ch))
                    {
                        tap(
                            self.id,
                            Tapped::Resized(
                                term.cols() as u16,
                                term.rows() as u16,
                                [cw as u16, ch as u16],
                            ),
                        );
                    }
                }
                let _ = pty.resize(size);
            }
            // The server resizes its terminal and the copy follows, in
            // order with the output (`Msg::Resized`).
            Backend::Remote { link, sent } => {
                let wanted = [size.cols, size.rows, size.cell_width, size.cell_height];
                let mut sent = sent.lock().unwrap();
                let mirrored = {
                    let t = self.shared.term.lock().unwrap();
                    (t.cols(), t.rows()) == (size.cols as usize, size.rows as usize)
                        && (size.cell_width == 0
                            || t.cell_size() == (size.cell_width as u32, size.cell_height as u32))
                };
                // Skip only when the mirror already has the size and no
                // other size is on its way (resized there and straight
                // back: the mirror still shows the old size).
                let same = mirrored
                    && sent.is_none_or(|s| {
                        s == wanted || (size.cell_width == 0 && s[..2] == wanted[..2])
                    });
                if !same {
                    link.send(&proto::Msg::Resize {
                        pane: self.id,
                        size: wanted,
                    });
                    *sent = Some(wanted);
                }
            }
        }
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
    /// Poll instead of sleeping until then (see [`Mux::expect_output`]).
    Spin(std::time::Instant),
    Shutdown,
}

/// Owns all panes, and either the I/O thread (local panes) or the
/// connection to a session server (remote panes).
pub struct Mux {
    panes: HashMap<PaneId, Pane>,
    next_id: PaneId,
    io: Option<Io>,
    remote: Option<Arc<session::Link>>,
    tap: Option<Tap>,
    /// Last layout sent to the server.
    sent_layout: Vec<u8>,
}

struct Io {
    commands: Arc<Mutex<Vec<Command>>>,
    wake: Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

/// epoll user data for the command eventfd.
const WAKE_TOKEN: u64 = u64::MAX;
/// Bytes read from one pane per wakeup before moving to the next (fairness).
const READ_BUDGET: usize = 4 << 20;
const READ_BUFFER: usize = 1 << 16;
/// Stop gathering reads when less than this is left in the buffer.
const READ_MIN_SPACE: usize = 4 << 10;
/// Buffers handed to the parser thread and not yet parsed, over all panes;
/// the I/O thread waits for one to free up beyond this.
const PARSE_QUEUE: usize = 8;

impl Mux {
    pub fn new(notify: impl Fn(MuxEvent) + Send + 'static) -> io::Result<Self> {
        Self::with_tap(notify, None)
    }

    /// A mux whose panes report every change to `tap` (session server).
    pub fn with_tap(
        notify: impl Fn(MuxEvent) + Send + 'static,
        tap: Option<Tap>,
    ) -> io::Result<Self> {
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

        let notify: Notify = Arc::new(Mutex::new(Box::new(notify)));
        let (jobs, job_rx) = sync_channel(PARSE_QUEUE);
        let (spare_tx, spare) = std::sync::mpsc::channel();
        let parser = {
            let notify = notify.clone();
            thread::Builder::new()
                .name("odango-parse".into())
                .spawn(move || parse_thread(job_rx, spare_tx, notify))?
        };
        let io = IoThread {
            epoll,
            wake: wake.clone(),
            commands: commands.clone(),
            panes: HashMap::new(),
            notify,
            spin_until: None,
            jobs: Some(jobs),
            spare,
            parser: Some(parser),
        };
        let thread = thread::Builder::new()
            .name("odango-io".into())
            .spawn(move || io.run())?;
        Ok(Self {
            panes: HashMap::new(),
            next_id: 1,
            io: Some(Io {
                commands,
                wake,
                thread: Some(thread),
            }),
            remote: None,
            tap,
            sent_layout: Vec::new(),
        })
    }

    /// A mux for the panes of a session server, over `link`.
    pub(crate) fn remote(link: Arc<session::Link>) -> Self {
        let mut mux = Self {
            panes: HashMap::new(),
            next_id: 1,
            io: None,
            remote: Some(link),
            tap: None,
            sent_layout: Vec::new(),
        };
        mux.sync();
        mux
    }

    /// Whether the panes live in a session server.
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// Session: pick up panes the server announced ([`MuxEvent::PanesChanged`]).
    pub fn sync(&mut self) {
        let Some(link) = &self.remote else { return };
        for (id, shared) in link.panes() {
            self.panes.entry(id).or_insert_with(|| Pane {
                id,
                shared,
                backend: Backend::Remote {
                    link: link.clone(),
                    sent: Mutex::new(None),
                },
            });
        }
    }

    /// Session: tell the server about the tabs (only when they changed).
    pub fn set_layout(&mut self, layout: Vec<u8>) {
        if let Some(link) = &self.remote
            && layout != self.sent_layout
        {
            link.send(&proto::Msg::SetLayout {
                layout: layout.clone(),
            });
            self.sent_layout = layout;
        }
    }

    /// Session: a layout came from the server; don't send it back.
    pub fn layout_received(&mut self, layout: Vec<u8>) {
        self.sent_layout = layout;
    }

    /// Session: the window's default colors, for the panes' color queries.
    pub fn set_default_colors(&self, colors: &[[u8; 3]]) {
        if let Some(link) = &self.remote {
            link.send(&proto::Msg::SetColors {
                rgb: colors.concat(),
            });
        }
    }

    pub fn spawn_pane(
        &mut self,
        program: Option<&std::ffi::OsStr>,
        size: PaneSize,
        cwd: Option<&std::path::Path>,
    ) -> io::Result<PaneId> {
        self.spawn_pane_env(program, size, cwd, &[])
    }

    /// Like [`Mux::spawn_pane`], with extra environment variables (local
    /// panes only; a session server sets its own).
    pub fn spawn_pane_env(
        &mut self,
        program: Option<&std::ffi::OsStr>,
        size: PaneSize,
        cwd: Option<&std::path::Path>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> io::Result<PaneId> {
        if let Some(link) = &self.remote {
            let id = link.spawn(size, cwd, None)?;
            self.sync();
            return Ok(id);
        }
        let pty = Pty::spawn_env(program, size, cwd, env)?;
        self.add_pane(pty, size)
    }

    /// A pane running a shell command line (`sh -c`) instead of a shell;
    /// it closes when the command exits.
    pub fn spawn_command(
        &mut self,
        command: &str,
        size: PaneSize,
        cwd: Option<&std::path::Path>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> io::Result<PaneId> {
        if let Some(link) = &self.remote {
            let id = link.spawn(size, cwd, Some(command))?;
            self.sync();
            return Ok(id);
        }
        let pty = Pty::spawn_command(command, size, cwd, env)?;
        self.add_pane(pty, size)
    }

    /// The id the next local pane will get.
    pub fn next_pane_id(&self) -> PaneId {
        self.next_id
    }

    /// Adopt an already spawned PTY (e.g. one started at process start, before
    /// the window existed). It is resized to `size`.
    pub fn add_pane(&mut self, pty: Pty, size: PaneSize) -> io::Result<PaneId> {
        if self.remote.is_some() {
            return Err(io::Error::other(
                "a session's panes are spawned by its server",
            ));
        }
        pty.set_nonblocking()?;
        pty.resize(size)?;
        let mut term = Term::new(size.cols as usize, size.rows as usize);
        term.set_cell_size(size.cell_width as u32, size.cell_height as u32);
        let shared = Shared::new(term, self.tap.clone());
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
                backend: Backend::Local { pty, writer },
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

    /// Close a pane (its process gets SIGHUP).
    pub fn remove_pane(&mut self, id: PaneId) {
        if self.panes.remove(&id).is_some() {
            match &self.remote {
                Some(link) => {
                    link.forget(id);
                    link.send(&proto::Msg::Kill { pane: id });
                }
                None => self.send(Command::Remove(id)),
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    /// Input was just sent and output is expected soon (the echo of a
    /// key): the I/O thread polls instead of sleeping for up to `window`, or
    /// until output arrives.
    pub fn expect_output(&self, window: std::time::Duration) {
        self.send(Command::Spin(std::time::Instant::now() + window));
    }

    fn send(&self, cmd: Command) {
        if let Some(io) = &self.io {
            io.commands.lock().unwrap().push(cmd);
            let _ = rustix::io::write(&*io.wake, &1u64.to_ne_bytes());
        }
    }
}

impl Drop for Mux {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(t) = self.io.as_mut().and_then(|io| io.thread.take()) {
            let _ = t.join();
        }
        if let Some(link) = &self.remote {
            link.close();
        }
    }
}

type Notify = Arc<Mutex<Box<dyn Fn(MuxEvent) + Send>>>;

fn notify(notify: &Notify, ev: MuxEvent) {
    (notify.lock().unwrap_or_else(|e| e.into_inner()))(ev);
}

struct IoPane {
    reader: File,
    sink: Arc<Sink>,
}

/// Where a pane's output goes: shared by the I/O and parser threads.
struct Sink {
    id: PaneId,
    responder: File,
    shared: Arc<Shared>,
    /// Buffers of this pane waiting in the parser thread. While any are,
    /// later output must queue behind them.
    queued: AtomicUsize,
}

impl Sink {
    fn parse(&self, bytes: &[u8]) {
        let responses = {
            let mut term = self.shared.term.lock().unwrap();
            term.advance(bytes);
            if let Some(tap) = &self.shared.tap {
                tap(self.id, Tapped::Output(bytes));
            }
            term.take_responses()
        };
        if !responses.is_empty() {
            let _ = odango_pty::write_all(&self.responder, &responses);
        }
    }

    fn wakeup(&self, notify: &Notify) {
        if !self.shared.wakeup_pending.swap(true, Ordering::AcqRel) {
            self::notify(notify, MuxEvent::Wakeup(self.id));
        }
    }
}

enum Job {
    Parse(Arc<Sink>, Vec<u8>),
    /// The pane's child exited; sent after its last output.
    Exited(PaneId),
}

/// Parses output the I/O thread read during a flood, so that reading (and
/// the kernel refilling the PTY's small buffer) overlaps with parsing.
fn parse_thread(jobs: Receiver<Job>, spare: std::sync::mpsc::Sender<Vec<u8>>, notify: Notify) {
    let fast = fast_cpus();
    let mut parsed = 0u32;
    for job in jobs {
        match job {
            Job::Parse(sink, buf) => {
                // Parsing a flood is the one thing here that is CPU-bound for
                // long, and on a CPU with slow cores the scheduler tends to
                // leave it on one (half the speed). Set again now and then:
                // startup gives every thread its CPU mask back once the GPU
                // driver is loaded, and output may already be flowing.
                if parsed % 64 == 0
                    && let Some(fast) = &fast
                {
                    let _ = rustix::thread::sched_setaffinity(None, fast);
                }
                parsed = parsed.wrapping_add(1);
                sink.parse(&buf);
                sink.queued.fetch_sub(1, Ordering::AcqRel);
                sink.wakeup(&notify);
                let _ = spare.send(buf);
            }
            Job::Exited(id) => self::notify(&notify, MuxEvent::Exited(id)),
        }
    }
}

/// On a CPU with fast and slow cores (Intel hybrid, big.LITTLE), the fast
/// ones this process may run on; `None` when all are alike. Cores within
/// 15% of the fastest count as fast (favored cores boost a little higher).
fn fast_cpus() -> Option<rustix::thread::CpuSet> {
    use rustix::thread::CpuSet;
    let allowed = rustix::thread::sched_getaffinity(None).ok()?;
    let count = allowed.count() as usize;
    let mut freqs = Vec::new();
    let mut cpu = 0;
    while freqs.len() < count && cpu < CpuSet::MAX_CPU {
        if allowed.is_set(cpu) {
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
            let khz: u64 = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
            freqs.push((cpu, khz));
        }
        cpu += 1;
    }
    let max = freqs.iter().map(|&(_, f)| f).max()?;
    let min = freqs.iter().map(|&(_, f)| f).min()?;
    if min * 100 >= max * 85 {
        return None;
    }
    let mut fast = CpuSet::new();
    for &(cpu, f) in &freqs {
        if f * 100 >= max * 85 {
            fast.set(cpu);
        }
    }
    Some(fast)
}

struct IoThread {
    epoll: OwnedFd,
    wake: Arc<OwnedFd>,
    commands: Arc<Mutex<Vec<Command>>>,
    panes: HashMap<PaneId, IoPane>,
    notify: Notify,
    spin_until: Option<std::time::Instant>,
    jobs: Option<SyncSender<Job>>,
    /// Parsed buffers coming back for reuse.
    spare: Receiver<Vec<u8>>,
    parser: Option<JoinHandle<()>>,
}

impl Drop for IoThread {
    fn drop(&mut self) {
        // Let the parser finish what it has, then stop.
        self.jobs = None;
        if let Some(t) = self.parser.take() {
            let _ = t.join();
        }
    }
}

impl IoThread {
    fn run(mut self) {
        let mut events = Vec::with_capacity(64);
        let mut buf = vec![0u8; READ_BUFFER];
        loop {
            events.clear();
            // Right after input, poll instead of sleeping: the echo is then
            // seen without the wakeup latency of an idle core.
            const NOW: rustix::event::Timespec = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let spinning = self
                .spin_until
                .is_some_and(|t| std::time::Instant::now() < t);
            if !spinning {
                self.spin_until = None;
            }
            let timeout = spinning.then_some(&NOW);
            match epoll::wait(&self.epoll, spare_capacity(&mut events), timeout) {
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
                                sink: Arc::new(Sink {
                                    id,
                                    responder,
                                    shared,
                                    queued: AtomicUsize::new(0),
                                }),
                            },
                        );
                    }
                }
                Command::Remove(id) => {
                    if let Some(p) = self.panes.remove(&id) {
                        let _ = epoll::delete(&self.epoll, p.reader.as_fd());
                    }
                }
                Command::Spin(until) => self.spin_until = Some(until),
                Command::Shutdown => return false,
            }
        }
        true
    }

    fn read_pane(&mut self, id: PaneId, buf: &mut Vec<u8>) {
        let Some(pane) = self.panes.get_mut(&id) else {
            return;
        };
        let mut total = 0;
        let mut exited = false;
        let mut handed_off = false;
        while total < READ_BUDGET && !exited {
            // A PTY read returns at most a few KiB (often ~1 KiB under a
            // flood), so gather reads until the PTY is drained or the buffer
            // is nearly full, and parse them under one lock: fewer lock
            // round trips and parser entries, warmer caches. Interactive
            // output is a single read, so this adds no latency.
            let mut len = 0;
            let mut drained = false;
            while len + READ_MIN_SPACE <= buf.len() {
                match pane.reader.read(&mut buf[len..]) {
                    Ok(0) => {
                        exited = true;
                        break;
                    }
                    Ok(n) => len += n,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        drained = true;
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // EIO: the child closed the terminal.
                    Err(_) => {
                        exited = true;
                        break;
                    }
                }
            }
            if len > 0 {
                total += len;
                let sink = &pane.sink;
                // Output that drained the PTY (a prompt, an echo) is parsed
                // right here, without a thread hop. A flood goes to the
                // parser thread so the next reads overlap with parsing; once
                // any of it is queued, the rest must queue behind it.
                let flood = !drained || sink.queued.load(Ordering::Acquire) > 0;
                match &self.jobs {
                    Some(jobs) if flood => {
                        let next = self
                            .spare
                            .try_recv()
                            .unwrap_or_else(|_| vec![0u8; READ_BUFFER]);
                        let mut full = mem::replace(buf, next);
                        full.truncate(len);
                        sink.queued.fetch_add(1, Ordering::AcqRel);
                        // Blocks while the parser is PARSE_QUEUE buffers behind.
                        if jobs.send(Job::Parse(sink.clone(), full)).is_err() {
                            sink.queued.fetch_sub(1, Ordering::AcqRel);
                        }
                        buf.resize(READ_BUFFER, 0);
                        handed_off = true;
                    }
                    _ => sink.parse(&buf[..len]),
                }
            }
            if drained {
                break;
            }
        }
        if total > 0 {
            self.spin_until = None;
        }
        // Handed-off output wakes the UI once it is parsed.
        let queued = pane.sink.queued.load(Ordering::Acquire) > 0;
        if total > 0 && !handed_off && !queued {
            pane.sink.wakeup(&self.notify);
        }
        if exited {
            let p = self.panes.remove(&id).unwrap();
            let _ = epoll::delete(&self.epoll, p.reader.as_fd());
            match &self.jobs {
                Some(jobs) if queued || handed_off => {
                    let _ = jobs.send(Job::Exited(id));
                }
                _ => notify(&self.notify, MuxEvent::Exited(id)),
            }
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
            if let MuxEvent::Exited(id) =
                rx.recv_timeout(Duration::from_secs(10)).expect("timed out")
            {
                exited.push(id);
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

    /// A flood goes through the parser thread: everything is parsed, in
    /// order, before the pane is reported gone.
    #[test]
    fn flood_is_parsed_before_exit() {
        let (tx, rx) = mpsc::channel();
        let mut mux = Mux::new(move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();
        let id = mux
            .spawn_command("seq 1 300000; echo flood-done", size(), None, &[])
            .unwrap();
        loop {
            if let MuxEvent::Exited(gone) =
                rx.recv_timeout(Duration::from_secs(20)).expect("timed out")
            {
                assert_eq!(gone, id);
                break;
            }
        }
        let term = mux.pane(id).unwrap().lock_term();
        let text: String = (0..term.rows())
            .flat_map(|y| term.visible_row(y).cells.iter().map(|c| c.ch).chain(['\n']))
            .collect();
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .collect();
        let n = lines.len();
        assert!(n >= 3, "{text}");
        assert_eq!(
            &lines[n - 3..],
            ["299999", "300000", "flood-done"],
            "{text}"
        );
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
