//! Detachable sessions (`docs/DESIGN.md` §5.2): a server process owns the
//! panes; windows, `odango attach` and `odango cli` connect to it over a
//! Unix socket.
//!
//! A client keeps a copy of every pane's terminal: on attach the server
//! sends a snapshot of each (`Term::snapshot`), then the same PTY output and
//! resizes it applies to its own, in the same order, under the same lock.
//! The copy stays identical, scrollback included, so drawing, search,
//! selection and copy mode all work locally without asking the server.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use odango_term::Term;

use crate::layout::{self, Split, Tab};
use crate::proto::{ClientKind, Msg, Query, read_msg, write_msg};
use crate::{Mux, MuxEvent, PaneId, PaneSize, Shared, Tap, Tapped};

/// The protocol needs both ends to be the same build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Directory of the session sockets: `$XDG_RUNTIME_DIR/odango`, else
/// `/tmp/odango-<uid>`.
pub fn socket_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join("odango"),
        None => PathBuf::from(format!(
            "/tmp/odango-{}",
            rustix::process::getuid().as_raw()
        )),
    }
}

pub fn socket_path(name: &str) -> PathBuf {
    socket_dir().join(format!("{name}.sock"))
}

/// A session name usable as a file name.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.')
}

/// Names of the sessions whose server answers.
pub fn list_sessions() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(socket_dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            let name = name.strip_suffix(".sock")?.to_owned();
            UnixStream::connect(socket_path(&name)).ok()?;
            Some(name)
        })
        .collect();
    names.sort();
    names
}

/// Start `odango server NAME` (as `exe`) in the background unless it runs,
/// and wait until it accepts connections.
pub fn ensure_server(name: &str, exe: &Path) -> io::Result<()> {
    let path = socket_path(name);
    if UnixStream::connect(&path).is_ok() {
        return Ok(());
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("server")
        .arg(name)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Its own session: it outlives this terminal / window.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let _ = rustix::process::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    // Reap it if it fails early; a running server is reparented anyway.
    thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..200 {
        if UnixStream::connect(&path).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("session server `{name}` did not start"),
    ))
}

// ---------------------------------------------------------------------------
// Client side

/// `(ok, data)` of a reply.
type ReplyTx = Sender<(bool, Vec<u8>)>;

/// A client's connection: sends requests, and its reader thread applies the
/// server's messages to the pane copies.
pub struct Link {
    writer: Mutex<UnixStream>,
    next_req: AtomicU32,
    pending: Mutex<HashMap<u32, ReplyTx>>,
    panes: Mutex<HashMap<PaneId, Arc<Shared>>>,
    closed: AtomicBool,
}

impl Link {
    pub(crate) fn send(&self, msg: &Msg) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let mut w = self.writer.lock().unwrap();
        if write_msg(&mut *w, msg).is_err() {
            self.closed.store(true, Ordering::Relaxed);
        }
    }

    /// Send a request and wait for its reply.
    fn request(&self, make: impl FnOnce(u32) -> Msg, timeout: Duration) -> Option<(bool, Vec<u8>)> {
        let req = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(req, tx);
        self.send(&make(req));
        let reply = rx.recv_timeout(timeout).ok();
        self.pending.lock().unwrap().remove(&req);
        reply
    }

    pub(crate) fn query(&self, pane: PaneId, what: Query) -> Option<String> {
        let (ok, data) = self.request(
            |req| Msg::Query { req, pane, what },
            Duration::from_millis(500),
        )?;
        ok.then(|| String::from_utf8(data).ok())?
    }

    pub(crate) fn spawn(
        &self,
        size: PaneSize,
        cwd: Option<&Path>,
        command: Option<&str>,
    ) -> io::Result<PaneId> {
        let cwd = cwd.and_then(|c| c.to_str()).map(str::to_owned);
        let command = command.map(str::to_owned);
        let size = [size.cols, size.rows, size.cell_width, size.cell_height];
        let spawn = |req| Msg::Spawn {
            req,
            size,
            cwd,
            command,
        };
        match self.request(spawn, Duration::from_secs(10)) {
            Some((true, data)) => data
                .try_into()
                .map(u32::from_le_bytes)
                .map_err(|_| io::Error::other("bad reply")),
            Some((false, data)) => Err(io::Error::other(
                String::from_utf8_lossy(&data).into_owned(),
            )),
            None => Err(io::Error::other("the session server did not answer")),
        }
    }

    pub(crate) fn panes(&self) -> Vec<(PaneId, Arc<Shared>)> {
        let panes = self.panes.lock().unwrap();
        panes.iter().map(|(id, s)| (*id, s.clone())).collect()
    }

    pub(crate) fn forget(&self, id: PaneId) {
        self.panes.lock().unwrap().remove(&id);
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self
            .writer
            .lock()
            .unwrap()
            .shutdown(std::net::Shutdown::Both);
    }

    /// Apply one message from the server. Err: a pane's state could not be
    /// loaded (a client without it must not touch the session's tabs).
    fn handle(&self, msg: Msg, notify: &dyn Fn(MuxEvent)) -> io::Result<()> {
        match msg {
            Msg::PaneState { pane, snapshot } => {
                let term = Term::restore(&snapshot).ok_or_else(|| {
                    io::Error::other(format!("cannot load the state of pane {pane}"))
                })?;
                self.panes
                    .lock()
                    .unwrap()
                    .insert(pane, Shared::new(term, None));
                notify(MuxEvent::PanesChanged);
                notify(MuxEvent::Wakeup(pane));
            }
            Msg::Output { pane, bytes } => {
                let Some(shared) = self.panes.lock().unwrap().get(&pane).cloned() else {
                    return Ok(());
                };
                {
                    let mut term = shared.term.lock().unwrap();
                    term.advance(&bytes);
                    // The server's terminal answers the application.
                    term.take_responses();
                }
                if !shared.wakeup_pending.swap(true, Ordering::AcqRel) {
                    notify(MuxEvent::Wakeup(pane));
                }
            }
            Msg::Resized {
                pane,
                cols,
                rows,
                cell,
            } => {
                if let Some(shared) = self.panes.lock().unwrap().get(&pane) {
                    let mut term = shared.term.lock().unwrap();
                    term.resize(cols as usize, rows as usize);
                    term.set_cell_size(cell[0] as u32, cell[1] as u32);
                    drop(term);
                    notify(MuxEvent::Wakeup(pane));
                }
            }
            Msg::Exited { pane } => {
                if self.panes.lock().unwrap().remove(&pane).is_some() {
                    notify(MuxEvent::Exited(pane));
                }
            }
            Msg::Layout { layout } => notify(MuxEvent::Layout(layout)),
            Msg::Reply { req, ok, data } => {
                if let Some(tx) = self.pending.lock().unwrap().remove(&req) {
                    let _ = tx.send((ok, data));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// A session's tabs as `mux` can show them: panes it does not have are left
/// out. With `adopt`, panes in no tab get tabs of their own (a client that
/// went away before telling the server where its new pane went).
pub fn tabs_for(mux: &Mux, layout: &[u8], adopt: bool) -> (Vec<Tab>, usize) {
    let (mut tabs, active) = layout::decode(layout).unwrap_or_default();
    for tab in &mut tabs {
        for pane in tab.panes() {
            if mux.pane(pane).is_none() {
                tab.remove(pane);
            }
        }
    }
    tabs.retain(|t| t.panes().iter().all(|p| mux.pane(*p).is_some()));
    if adopt {
        let mut orphans: Vec<PaneId> = mux
            .pane_ids()
            .filter(|p| !tabs.iter().any(|t| t.contains(*p)))
            .collect();
        orphans.sort_unstable();
        for pane in orphans {
            let id = tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1;
            tabs.push(Tab::new(id, pane));
        }
    }
    let active = active.min(tabs.len().saturating_sub(1));
    (tabs, active)
}

/// What [`connect`] returns.
pub struct Attached {
    pub mux: Mux,
    /// The session's tabs (`layout::decode`); empty for a new session.
    pub layout: Vec<u8>,
}

fn hello(stream: &mut UnixStream, kind: ClientKind) -> io::Result<()> {
    write_msg(
        stream,
        &Msg::Hello {
            version: VERSION.into(),
            kind,
        },
    )?;
    match read_msg(stream)? {
        Some(Msg::Welcome { ok: true, .. }) => Ok(()),
        Some(Msg::Welcome { ok: false, message }) => Err(io::Error::other(message)),
        _ => Err(io::Error::other("not an odango session server")),
    }
}

/// Attach to session `name` as a window or TUI: the panes' state is loaded
/// before this returns; afterwards `notify` gets the updates.
pub fn connect(
    name: &str,
    kind: ClientKind,
    notify: impl Fn(MuxEvent) + Send + 'static,
) -> io::Result<Attached> {
    let mut stream = UnixStream::connect(socket_path(name))?;
    hello(&mut stream, kind)?;
    let link = Arc::new(Link {
        writer: Mutex::new(stream.try_clone()?),
        next_req: AtomicU32::new(1),
        pending: Mutex::new(HashMap::new()),
        panes: Mutex::new(HashMap::new()),
        closed: AtomicBool::new(false),
    });
    let mut reader = BufReader::with_capacity(1 << 16, stream);
    // The initial state, up to `Ready`.
    let mut layout = Vec::new();
    loop {
        match read_msg(&mut reader)? {
            Some(Msg::Ready) => break,
            Some(Msg::Layout { layout: l }) => layout = l,
            Some(msg) => link.handle(msg, &|_| {})?,
            None => return Err(io::Error::other("the session server hung up")),
        }
    }
    let reader_link = link.clone();
    thread::Builder::new()
        .name("odango-session".into())
        .spawn(move || {
            while let Ok(Some(msg)) = read_msg(&mut reader) {
                if reader_link.handle(msg, &notify).is_err() {
                    break;
                }
            }
            reader_link.closed.store(true, Ordering::Relaxed);
            for (_, tx) in reader_link.pending.lock().unwrap().drain() {
                drop(tx);
            }
            notify(MuxEvent::Disconnected);
        })?;
    let mut mux = Mux::remote(link);
    mux.layout_received(layout.clone());
    Ok(Attached { mux, layout })
}

/// Run one `odango cli` command against session `name`; its output text.
pub fn command(name: &str, args: Vec<String>) -> io::Result<String> {
    let mut stream = UnixStream::connect(socket_path(name))
        .map_err(|e| io::Error::new(e.kind(), format!("session `{name}`: {e}")))?;
    hello(&mut stream, ClientKind::Cli)?;
    write_msg(&mut stream, &Msg::Command { req: 1, args })?;
    loop {
        match read_msg(&mut stream)? {
            Some(Msg::Reply { ok, data, .. }) => {
                let text = String::from_utf8_lossy(&data).into_owned();
                return if ok {
                    Ok(text)
                } else {
                    Err(io::Error::other(text))
                };
            }
            Some(_) => continue,
            None => return Err(io::Error::other("the session server hung up")),
        }
    }
}

// ---------------------------------------------------------------------------
// Server side

pub struct ServerOptions {
    /// Program for new panes (`None` = `$SHELL`).
    pub shell: Option<OsString>,
}

type ClientId = u32;

enum Event {
    Accept(UnixStream),
    Msg(ClientId, Msg),
    Gone(ClientId),
    Mux(MuxEvent),
}

/// Who gets each pane's output: client queues, by pane.
#[derive(Default)]
struct Subscribers {
    queues: HashMap<ClientId, Sender<Arc<[u8]>>>,
    panes: HashMap<PaneId, Vec<ClientId>>,
}

impl Subscribers {
    fn send(&self, pane: PaneId, frame: &Arc<[u8]>) {
        for cid in self.panes.get(&pane).into_iter().flatten() {
            if let Some(q) = self.queues.get(cid) {
                let _ = q.send(frame.clone());
            }
        }
    }
}

struct Client {
    kind: ClientKind,
    queue: Sender<Arc<[u8]>>,
}

struct Server {
    name: String,
    opts: ServerOptions,
    mux: Mux,
    subs: Arc<Mutex<Subscribers>>,
    clients: HashMap<ClientId, Client>,
    tabs: Vec<Tab>,
    active_tab: usize,
    colors: Option<Vec<[u8; 3]>>,
}

/// Run the server of session `name` until its last pane exits.
pub fn serve(name: &str, opts: ServerOptions) -> io::Result<()> {
    let dir = socket_dir();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let path = socket_path(name);
    if UnixStream::connect(&path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("session `{name}` is already running"),
        ));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

    let (tx, rx) = mpsc::channel::<Event>();
    let subs: Arc<Mutex<Subscribers>> = Arc::default();
    let tap_subs = subs.clone();
    let tap: Tap = Arc::new(move |pane, what| {
        let msg = match what {
            Tapped::Output(bytes) => Msg::Output {
                pane,
                bytes: bytes.to_vec(),
            },
            Tapped::Resized(cols, rows, cell) => Msg::Resized {
                pane,
                cols,
                rows,
                cell,
            },
        };
        tap_subs.lock().unwrap().send(pane, &msg.encode().into());
    });
    let mux_tx = tx.clone();
    let mux = Mux::with_tap(
        move |ev| {
            let _ = mux_tx.send(Event::Mux(ev));
        },
        Some(tap),
    )?;
    let accept_tx = tx.clone();
    thread::Builder::new()
        .name("odango-accept".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if accept_tx.send(Event::Accept(stream)).is_err() {
                    break;
                }
            }
        })?;

    let mut server = Server {
        name: name.to_owned(),
        opts,
        mux,
        subs,
        clients: HashMap::new(),
        tabs: Vec::new(),
        active_tab: 0,
        colors: None,
    };
    let result = server.run(&tx, rx);
    let _ = std::fs::remove_file(&path);
    result
}

impl Server {
    fn run(&mut self, tx: &Sender<Event>, rx: Receiver<Event>) -> io::Result<()> {
        let mut next_client: ClientId = 1;
        // A server nobody uses goes away (e.g. its first window failed).
        let mut ever_had_panes = false;
        loop {
            let ev = match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(ev) => ev,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.mux.is_empty() && self.clients.is_empty() {
                        return Ok(());
                    }
                    continue;
                }
                Err(_) => return Ok(()),
            };
            match ev {
                Event::Accept(stream) => {
                    let id = next_client;
                    next_client += 1;
                    self.accept(id, stream, tx.clone());
                }
                Event::Gone(id) => {
                    self.clients.remove(&id);
                    let mut subs = self.subs.lock().unwrap();
                    subs.queues.remove(&id);
                    for list in subs.panes.values_mut() {
                        list.retain(|c| *c != id);
                    }
                    drop(subs);
                    if self.mux.is_empty() && self.clients.is_empty() && ever_had_panes {
                        return Ok(());
                    }
                }
                Event::Msg(id, msg) => {
                    if self.message(id, msg) {
                        return Ok(());
                    }
                }
                Event::Mux(MuxEvent::Exited(pane)) => {
                    self.pane_gone(pane);
                }
                Event::Mux(_) => {}
            }
            ever_had_panes |= !self.mux.is_empty();
            if ever_had_panes && self.mux.is_empty() {
                // The last shell exited: the session is over.
                return Ok(());
            }
        }
    }

    fn accept(&mut self, id: ClientId, stream: UnixStream, tx: Sender<Event>) {
        let Ok(write_half) = stream.try_clone() else {
            return;
        };
        let (queue, frames) = mpsc::channel::<Arc<[u8]>>();
        // Writer: a slow client never blocks the PTY reader.
        let _ = thread::Builder::new()
            .name("odango-client-w".into())
            .spawn(move || {
                let mut w = io::BufWriter::with_capacity(1 << 16, write_half);
                while let Ok(frame) = frames.recv() {
                    if w.write_all(&frame).is_err() {
                        break;
                    }
                    // Batch what is already queued into one write.
                    while let Ok(more) = frames.try_recv() {
                        if w.write_all(&more).is_err() {
                            return;
                        }
                    }
                    if w.flush().is_err() {
                        break;
                    }
                }
                let _ = w.get_ref().shutdown(std::net::Shutdown::Both);
            });
        let _ = thread::Builder::new()
            .name("odango-client-r".into())
            .spawn(move || {
                let mut r = BufReader::new(stream);
                while let Ok(Some(msg)) = read_msg(&mut r) {
                    if tx.send(Event::Msg(id, msg)).is_err() {
                        return;
                    }
                }
                let _ = tx.send(Event::Gone(id));
            });
        self.clients.insert(
            id,
            Client {
                kind: ClientKind::Cli,
                queue,
            },
        );
    }

    fn send(&self, id: ClientId, msg: &Msg) {
        if let Some(c) = self.clients.get(&id) {
            let _ = c.queue.send(msg.encode().into());
        }
    }

    /// Every window / TUI, except `except`.
    fn broadcast(&self, msg: &Msg, except: Option<ClientId>) {
        let frame: Arc<[u8]> = msg.encode().into();
        for (id, c) in &self.clients {
            if Some(*id) != except && c.kind != ClientKind::Cli {
                let _ = c.queue.send(frame.clone());
            }
        }
    }

    fn layout(&self) -> Vec<u8> {
        layout::encode(&self.tabs, self.active_tab)
    }

    /// Send `pane`'s snapshot to `clients` and subscribe them to its output,
    /// atomically with respect to the output.
    fn subscribe(&self, pane: PaneId, clients: &[ClientId]) {
        let Some(p) = self.mux.pane(pane) else { return };
        let term = p.lock_term();
        let frame: Arc<[u8]> = Msg::PaneState {
            pane,
            snapshot: term.snapshot(),
        }
        .encode()
        .into();
        let mut subs = self.subs.lock().unwrap();
        for &cid in clients {
            if let Some(c) = self.clients.get(&cid) {
                let _ = c.queue.send(frame.clone());
                subs.queues.insert(cid, c.queue.clone());
                let list = subs.panes.entry(pane).or_default();
                if !list.contains(&cid) {
                    list.push(cid);
                }
            }
        }
        drop(term);
    }

    fn viewers(&self) -> Vec<ClientId> {
        self.clients
            .iter()
            .filter(|(_, c)| c.kind != ClientKind::Cli)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Returns true to shut the server down.
    fn message(&mut self, id: ClientId, msg: Msg) -> bool {
        match msg {
            Msg::Hello { version, kind } => {
                if version != VERSION {
                    self.send(
                        id,
                        &Msg::Welcome {
                            ok: false,
                            message: format!(
                                "the session server is odango {VERSION}, this is {version}"
                            ),
                        },
                    );
                    return false;
                }
                if let Some(c) = self.clients.get_mut(&id) {
                    c.kind = kind;
                }
                self.send(
                    id,
                    &Msg::Welcome {
                        ok: true,
                        message: String::new(),
                    },
                );
                if kind != ClientKind::Cli {
                    self.send(
                        id,
                        &Msg::Layout {
                            layout: self.layout(),
                        },
                    );
                    let panes: Vec<PaneId> = self.mux.pane_ids().collect();
                    for pane in panes {
                        self.subscribe(pane, &[id]);
                    }
                }
                self.send(id, &Msg::Ready);
            }
            Msg::Spawn {
                req,
                size,
                cwd,
                command,
            } => {
                let reply =
                    match self.spawn(size, cwd.as_deref().map(Path::new), command.as_deref()) {
                        Ok(pane) => Msg::Reply {
                            req,
                            ok: true,
                            data: pane.to_le_bytes().to_vec(),
                        },
                        Err(e) => Msg::Reply {
                            req,
                            ok: false,
                            data: e.to_string().into_bytes(),
                        },
                    };
                self.send(id, &reply);
            }
            Msg::Input { pane, bytes } => {
                if let Some(p) = self.mux.pane(pane) {
                    p.write(&bytes);
                }
            }
            Msg::Resize { pane, size } => {
                if let Some(p) = self.mux.pane(pane) {
                    p.resize(PaneSize {
                        cols: size[0].max(1),
                        rows: size[1].max(1),
                        cell_width: size[2],
                        cell_height: size[3],
                    });
                }
            }
            Msg::Kill { pane } => {
                if self.mux.pane(pane).is_some() {
                    self.pane_gone(pane);
                }
            }
            Msg::SetLayout { layout } => {
                if let Some((tabs, active)) = layout::decode(&layout) {
                    self.tabs = tabs;
                    self.active_tab = active;
                    self.broadcast(&Msg::Layout { layout }, Some(id));
                }
            }
            Msg::SetColors { rgb } => {
                let colors: Vec<[u8; 3]> =
                    rgb.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
                if let Ok(table) = <[[u8; 3]; odango_term::COLOR_COUNT]>::try_from(colors.clone()) {
                    for pane in self.mux.pane_ids().collect::<Vec<_>>() {
                        if let Some(p) = self.mux.pane(pane) {
                            let report = {
                                let mut term = p.lock_term();
                                term.set_default_colors(table);
                                term.take_responses()
                            };
                            // Light / dark reports (mode 2031).
                            if !report.is_empty() {
                                p.write(&report);
                            }
                        }
                    }
                    self.colors = Some(colors);
                }
            }
            Msg::Query { req, pane, what } => {
                let answer = self.mux.pane(pane).and_then(|p| match what {
                    Query::ForegroundJob => p.foreground_job(),
                    Query::Cwd => p.cwd().map(|c| c.to_string_lossy().into_owned()),
                });
                self.send(
                    id,
                    &Msg::Reply {
                        req,
                        ok: answer.is_some(),
                        data: answer.unwrap_or_default().into_bytes(),
                    },
                );
            }
            Msg::Command { req, args } => {
                let (ok, text, shutdown) = match self.command(&args) {
                    Ok(Some(text)) => (true, text, false),
                    Ok(None) => (true, String::new(), true),
                    Err(e) => (false, e, false),
                };
                self.send(
                    id,
                    &Msg::Reply {
                        req,
                        ok,
                        data: text.into_bytes(),
                    },
                );
                if shutdown {
                    // Let the reply go out first.
                    thread::sleep(Duration::from_millis(50));
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn spawn(
        &mut self,
        size: [u16; 4],
        cwd: Option<&Path>,
        command: Option<&str>,
    ) -> io::Result<PaneId> {
        let size = PaneSize {
            cols: size[0].max(1),
            rows: size[1].max(1),
            cell_width: size[2],
            cell_height: size[3],
        };
        let next = self.mux.next_pane_id().to_string();
        let env: [(&str, &OsStr); 2] = [
            ("ODANGO_SESSION", OsStr::new(&self.name)),
            ("ODANGO_PANE", OsStr::new(&next)),
        ];
        let pane = match command {
            Some(c) => self.mux.spawn_command(c, size, cwd, &env)?,
            None => self
                .mux
                .spawn_pane_env(self.opts.shell.as_deref(), size, cwd, &env)?,
        };
        if let (Some(colors), Some(p)) = (&self.colors, self.mux.pane(pane))
            && let Ok(table) = <[[u8; 3]; odango_term::COLOR_COUNT]>::try_from(colors.clone())
        {
            p.lock_term().set_default_colors(table);
        }
        self.subscribe(pane, &self.viewers());
        Ok(pane)
    }

    fn pane_gone(&mut self, pane: PaneId) {
        self.mux.remove_pane(pane);
        {
            let mut subs = self.subs.lock().unwrap();
            subs.panes.remove(&pane);
        }
        let mut i = 0;
        while i < self.tabs.len() {
            if self.tabs[i].contains(pane) && self.tabs[i].remove(pane) {
                self.tabs.remove(i);
                if self.active_tab > i || self.active_tab >= self.tabs.len() {
                    self.active_tab = self.active_tab.saturating_sub(1);
                }
            } else {
                i += 1;
            }
        }
        self.broadcast(&Msg::Exited { pane }, None);
    }

    /// The pane a command means: the given id, else the active one.
    fn target(&self, arg: Option<&String>) -> Result<PaneId, String> {
        match arg.map(String::as_str).filter(|a| !a.is_empty()) {
            Some(a) => {
                let id = a.parse().map_err(|_| format!("bad pane id `{a}`"))?;
                if self.mux.pane(id).is_some() {
                    Ok(id)
                } else {
                    Err(format!("no pane {id}"))
                }
            }
            None => self
                .tabs
                .get(self.active_tab)
                .map(Tab::active)
                .or_else(|| self.mux.pane_ids().min())
                .ok_or_else(|| "the session has no panes".to_owned()),
        }
    }

    fn size_of(&self, pane: PaneId) -> [u16; 4] {
        self.mux.pane(pane).map_or([80, 24, 0, 0], |p| {
            let t = p.lock_term();
            [t.cols() as u16, t.rows() as u16, 0, 0]
        })
    }

    /// `Ok(None)`: shut down.
    fn command(&mut self, args: &[String]) -> Result<Option<String>, String> {
        let arg = |i: usize| args.get(i);
        match args.first().map(String::as_str) {
            Some("list") => {
                let mut out = String::new();
                for (i, tab) in self.tabs.iter().enumerate() {
                    let mark = if i == self.active_tab { " *" } else { "" };
                    out.push_str(&format!("tab {}{mark}\n", tab.id));
                    for pane in tab.panes() {
                        let Some(p) = self.mux.pane(pane) else {
                            continue;
                        };
                        let mark = if pane == tab.active() { " *" } else { "" };
                        let (size, title) = {
                            let t = p.lock_term();
                            (
                                format!("{}x{}", t.cols(), t.rows()),
                                t.title().unwrap_or("").to_owned(),
                            )
                        };
                        let cwd = p.cwd().map(|c| c.display().to_string()).unwrap_or_default();
                        out.push_str(&format!("  pane {pane}{mark}  {size}  {cwd}  {title}\n"));
                    }
                }
                Ok(Some(out))
            }
            Some("send-text") => {
                let pane = self.target(arg(1))?;
                let text = arg(2).ok_or("send-text: no text")?;
                if let Some(p) = self.mux.pane(pane) {
                    p.write(text.as_bytes());
                }
                Ok(Some(String::new()))
            }
            Some("capture") => {
                let pane = self.target(arg(1))?;
                let p = self.mux.pane(pane).ok_or("no pane")?;
                let t = p.lock_term();
                let mut out = String::new();
                for y in 0..t.rows() {
                    let line: String = t
                        .visible_row(y)
                        .cells
                        .iter()
                        .filter(|c| !c.flags.contains(odango_term::Flags::WIDE_SPACER))
                        .map(|c| match t.cluster(c) {
                            Some(s) => s.to_owned(),
                            None if c.ch == '\0' => " ".into(),
                            None => c.ch.to_string(),
                        })
                        .collect();
                    out.push_str(line.trim_end());
                    out.push('\n');
                }
                Ok(Some(out))
            }
            Some("split") => {
                let pane = self.target(arg(1))?;
                let split = match arg(2).map(String::as_str) {
                    Some("down") => Split::Rows,
                    _ => Split::Columns,
                };
                let ti = self
                    .tabs
                    .iter()
                    .position(|t| t.contains(pane))
                    .ok_or("the pane is in no tab")?;
                let cwd = self.mux.pane(pane).and_then(|p| p.cwd());
                let new = self
                    .spawn(self.size_of(pane), cwd.as_deref(), None)
                    .map_err(|e| e.to_string())?;
                self.tabs[ti].set_active(pane);
                self.tabs[ti].split(split, new);
                self.active_tab = ti;
                self.broadcast(
                    &Msg::Layout {
                        layout: self.layout(),
                    },
                    None,
                );
                Ok(Some(format!("{new}\n")))
            }
            Some("new-tab") => {
                let size = self
                    .target(None)
                    .map(|p| self.size_of(p))
                    .unwrap_or([80, 24, 0, 0]);
                let new = self.spawn(size, None, None).map_err(|e| e.to_string())?;
                let id = self.tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1;
                self.tabs.push(Tab::new(id, new));
                self.active_tab = self.tabs.len() - 1;
                self.broadcast(
                    &Msg::Layout {
                        layout: self.layout(),
                    },
                    None,
                );
                Ok(Some(format!("{new}\n")))
            }
            Some("focus") => {
                let pane = self.target(arg(1))?;
                let ti = self
                    .tabs
                    .iter()
                    .position(|t| t.contains(pane))
                    .ok_or("the pane is in no tab")?;
                self.tabs[ti].set_active(pane);
                self.active_tab = ti;
                self.broadcast(
                    &Msg::Layout {
                        layout: self.layout(),
                    },
                    None,
                );
                Ok(Some(String::new()))
            }
            Some("kill-pane") => {
                let pane = self.target(arg(1))?;
                self.pane_gone(pane);
                self.broadcast(
                    &Msg::Layout {
                        layout: self.layout(),
                    },
                    None,
                );
                Ok(Some(String::new()))
            }
            Some("kill-session") => Ok(None),
            Some(other) => Err(format!("unknown command `{other}`")),
            None => Err("no command".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_names() {
        assert!(valid_name("work"));
        assert!(valid_name("a-b_c.1"));
        assert!(!valid_name(""));
        assert!(!valid_name("../x"));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("a b"));
    }

    fn screen(mux: &Mux, pane: PaneId) -> String {
        let p = mux.pane(pane).unwrap();
        let t = p.lock_term();
        (0..t.rows())
            .map(|y| {
                let line: String = t.visible_row(y).cells.iter().map(|c| c.ch).collect();
                line.replace('\0', " ").trim_end().to_owned() + "\n"
            })
            .collect()
    }

    fn wait_for(rx: &Receiver<MuxEvent>, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            if std::time::Instant::now() > deadline {
                panic!("timed out");
            }
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
    }

    /// A server, a window that spawns a pane and types into it, a second
    /// client attaching later with the same screen, and `odango cli`.
    #[test]
    fn attach_detach_round_trip() {
        let dir = std::env::temp_dir().join(format!("odango-session-test-{}", std::process::id()));
        // SAFETY: nextest runs each test in its own process.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
        let name = "t";
        let server = thread::spawn(move || {
            serve(
                name,
                ServerOptions {
                    shell: Some("/bin/sh".into()),
                },
            )
        });
        let path = socket_path(name);
        wait_for(&mpsc::channel().1, || UnixStream::connect(&path).is_ok());

        let (tx, rx) = mpsc::channel();
        let mut a = connect(name, ClientKind::Gui, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        assert!(a.layout.is_empty() || layout::decode(&a.layout).unwrap().0.is_empty());
        let size = PaneSize {
            cols: 40,
            rows: 10,
            cell_width: 8,
            cell_height: 16,
        };
        let pane = a.mux.spawn_pane(None, size, None).unwrap();
        a.mux.set_layout(layout::encode(&[Tab::new(1, pane)], 0));
        a.mux
            .pane(pane)
            .unwrap()
            .write(b"echo hel''lo; printf '\\033]2;ttl\\007'\n");
        wait_for(&rx, || screen(&a.mux, pane).contains("hello\n"));

        // A second client sees the same screen, title included.
        let (tx2, rx2) = mpsc::channel();
        let b = connect(name, ClientKind::Tui, move |e| {
            let _ = tx2.send(e);
        })
        .unwrap();
        assert_eq!(layout::decode(&b.layout).unwrap().0.len(), 1);
        wait_for(&rx, || {
            a.mux.pane(pane).unwrap().lock_term().title() == Some("ttl")
        });
        // (Both copies get the same bytes; one may be further along.)
        wait_for(&rx2, || screen(&b.mux, pane) == screen(&a.mux, pane));
        assert_eq!(b.mux.pane(pane).unwrap().lock_term().title(), Some("ttl"));

        // Resizes reach every copy in order with the output.
        a.mux
            .pane(pane)
            .unwrap()
            .resize(PaneSize { cols: 30, ..size });
        a.mux.pane(pane).unwrap().write(b"echo ag''ain\n");
        wait_for(&rx2, || screen(&b.mux, pane).contains("again\n"));
        wait_for(&rx, || screen(&a.mux, pane).contains("again\n"));
        assert_eq!(b.mux.pane(pane).unwrap().lock_term().cols(), 30);
        // (Both copies get the same bytes; one may be further along.)
        wait_for(&rx2, || screen(&b.mux, pane) == screen(&a.mux, pane));
        // Resized and straight back before the server answered (split then
        // zoom): the copy still shows the old size, the second one counts.
        let p = a.mux.pane(pane).unwrap();
        p.resize(PaneSize { cols: 20, ..size });
        p.resize(PaneSize { cols: 30, ..size });
        p.write(b"echo co''ls; tput cols\n");
        wait_for(&rx, || screen(&a.mux, pane).contains("cols\n30\n"));
        assert_eq!(a.mux.pane(pane).unwrap().foreground_job(), None);
        assert_eq!(
            a.mux.pane(pane).unwrap().cwd(),
            std::env::current_dir().ok()
        );

        // The CLI.
        let list = command(name, vec!["list".into()]).unwrap();
        assert!(list.contains(&format!("pane {pane} *  30x10")), "{list}");
        wait_for(&rx, || {
            command(name, vec!["capture".into()]).unwrap() == screen(&a.mux, pane)
        });
        let new = command(name, vec!["split".into(), String::new(), "down".into()]).unwrap();
        let new: PaneId = new.trim().parse().unwrap();
        wait_for(&rx, || {
            a.mux.sync();
            a.mux.pane(new).is_some()
        });
        assert!(command(name, vec!["nope".into()]).is_err());
        a.mux.pane(pane).unwrap().write(b"sleep 30\n");
        wait_for(&rx, || {
            a.mux.pane(pane).unwrap().foreground_job().as_deref() == Some("sleep")
        });

        // Detaching leaves the session running.
        drop(b);
        drop(a);
        assert!(command(name, vec!["list".into()]).unwrap().contains("pane"));
        command(name, vec!["kill-session".into()]).unwrap();
        server.join().unwrap().unwrap();
        assert!(!socket_path(name).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
