//! X11 clipboard and primary selection.
//!
//! X11 has no clipboard storage: the owner of a selection must answer every
//! paste request itself for as long as it owns it. A background thread with
//! its own connection and an invisible window does that, and also performs
//! our own paste requests (which are answered by events).
//!
//! Limits: transfers are sent in one piece (no INCR), which covers text up to
//! the server's maximum request size (usually 16 MB); an INCR answer from
//! another program is treated as an empty clipboard.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

/// How long a paste waits for the selection owner to answer.
const PASTE_TIMEOUT: Duration = Duration::from_millis(1000);

enum Cmd {
    Store {
        primary: bool,
        text: String,
    },
    Load {
        primary: bool,
        reply: Sender<Option<String>>,
    },
}

pub struct X11Clipboard {
    cmds: Sender<Cmd>,
    wake: UnixStream,
}

impl X11Clipboard {
    /// Start the selection thread, which connects to `$DISPLAY` (off the
    /// main thread: connecting and interning atoms are round trips). If that
    /// fails, copies are dropped and pastes come back empty.
    pub fn new() -> Option<Self> {
        let (tx, rx) = channel();
        let (wake, wake_rx) = UnixStream::pair().ok()?;
        std::thread::Builder::new()
            .name("odango-x11-clipboard".into())
            .spawn(move || {
                let worker = XCBConnection::connect(None)
                    .map_err(Into::into)
                    .and_then(|(conn, screen)| Worker::new(conn, screen));
                match worker {
                    Ok(w) => w.run(rx, wake_rx),
                    Err(e) => eprintln!("odango: X11 clipboard unavailable: {e}"),
                }
            })
            .ok()?;
        Some(Self { cmds: tx, wake })
    }

    fn send(&mut self, cmd: Cmd) -> bool {
        self.cmds.send(cmd).is_ok() && self.wake.write_all(&[1]).is_ok()
    }

    pub fn store(&mut self, primary: bool, text: String) {
        self.send(Cmd::Store { primary, text });
    }

    pub fn load(&mut self, primary: bool) -> Option<String> {
        let (reply, rx) = channel();
        if !self.send(Cmd::Load { primary, reply }) {
            return None;
        }
        rx.recv_timeout(PASTE_TIMEOUT + Duration::from_millis(200))
            .ok()
            .flatten()
    }
}

struct Atoms {
    clipboard: u32,
    primary: u32,
    targets: u32,
    utf8: u32,
    text: u32,
    text_plain: u32,
    incr: u32,
    /// Property on our window that pastes are delivered into.
    transfer: u32,
}

struct Worker {
    conn: XCBConnection,
    window: Window,
    atoms: Atoms,
    /// Text we own, per selection.
    clipboard: Option<String>,
    primary: Option<String>,
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

impl Worker {
    fn new(conn: XCBConnection, screen: usize) -> Res<Self> {
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        let names: [&[u8]; 7] = [
            b"CLIPBOARD",
            b"TARGETS",
            b"UTF8_STRING",
            b"TEXT",
            b"text/plain;charset=utf-8",
            b"INCR",
            b"ODANGO_SELECTION",
        ];
        // Send all requests before waiting for any reply.
        let cookies = names
            .iter()
            .map(|n| conn.intern_atom(false, n))
            .collect::<Result<Vec<_>, _>>()?;
        let mut ids = Vec::with_capacity(names.len());
        for c in cookies {
            ids.push(c.reply()?.atom);
        }
        Ok(Self {
            conn,
            window,
            atoms: Atoms {
                clipboard: ids[0],
                primary: AtomEnum::PRIMARY.into(),
                targets: ids[1],
                utf8: ids[2],
                text: ids[3],
                text_plain: ids[4],
                incr: ids[5],
                transfer: ids[6],
            },
            clipboard: None,
            primary: None,
        })
    }

    fn selection(&self, primary: bool) -> u32 {
        if primary {
            self.atoms.primary
        } else {
            self.atoms.clipboard
        }
    }

    fn run(mut self, cmds: Receiver<Cmd>, mut wake: UnixStream) {
        let _ = wake.set_nonblocking(true);
        loop {
            if self.pump().is_err() {
                return;
            }
            let woken = {
                let mut fds = [
                    PollFd::new(&self.conn, PollFlags::IN),
                    PollFd::new(&wake, PollFlags::IN),
                ];
                if poll(&mut fds, None).is_err() {
                    continue;
                }
                fds[1].revents()
            };
            if woken.contains(PollFlags::IN) {
                let mut buf = [0u8; 64];
                while matches!(wake.read(&mut buf), Ok(n) if n > 0) {}
                while let Ok(cmd) = cmds.try_recv() {
                    match cmd {
                        Cmd::Store { primary, text } => {
                            let _ = self.own(primary, text);
                        }
                        Cmd::Load { primary, reply } => {
                            let _ = reply.send(self.paste(primary).ok().flatten());
                        }
                    }
                }
            }
            if woken.contains(PollFlags::HUP) {
                // The terminal is gone.
                return;
            }
        }
    }

    /// Handle queued events; `Err` if the connection broke.
    fn pump(&mut self) -> Res<()> {
        while let Some(event) = self.conn.poll_for_event()? {
            self.handle(event)?;
        }
        self.conn.flush()?;
        Ok(())
    }

    fn handle(&mut self, event: Event) -> Res<()> {
        match event {
            Event::SelectionRequest(req) => self.answer(&req)?,
            Event::SelectionClear(e) => {
                // Someone else copied: stop serving our text.
                if e.selection == self.atoms.clipboard {
                    self.clipboard = None;
                } else if e.selection == self.atoms.primary {
                    self.primary = None;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn own(&mut self, primary: bool, text: String) -> Res<()> {
        let sel = self.selection(primary);
        self.conn
            .set_selection_owner(self.window, sel, CURRENT_TIME)?;
        let owner = self.conn.get_selection_owner(sel)?.reply()?.owner;
        if owner == self.window {
            *if primary {
                &mut self.primary
            } else {
                &mut self.clipboard
            } = Some(text);
        }
        Ok(())
    }

    /// Another program pastes from us.
    fn answer(&mut self, req: &SelectionRequestEvent) -> Res<()> {
        let text = if req.selection == self.atoms.clipboard {
            self.clipboard.as_deref()
        } else if req.selection == self.atoms.primary {
            self.primary.as_deref()
        } else {
            None
        };
        // Obsolete clients leave the property unset and expect the target.
        let property = if req.property == NONE {
            req.target
        } else {
            req.property
        };
        let a = &self.atoms;
        let delivered = match text {
            None => false,
            Some(_) if req.target == a.targets => {
                let targets = [
                    a.targets,
                    a.utf8,
                    a.text,
                    a.text_plain,
                    AtomEnum::STRING.into(),
                ];
                self.conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )?;
                true
            }
            Some(text)
                if [a.utf8, a.text, a.text_plain, AtomEnum::STRING.into()]
                    .contains(&req.target) =>
            {
                self.conn.change_property8(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    req.target,
                    text.as_bytes(),
                )?;
                true
            }
            Some(_) => false,
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if delivered { property } else { NONE },
        };
        self.conn
            .send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
        Ok(())
    }

    /// We paste: ask the owner to convert, wait for its answer.
    fn paste(&mut self, primary: bool) -> Res<Option<String>> {
        let own = if primary {
            &self.primary
        } else {
            &self.clipboard
        };
        if let Some(text) = own {
            return Ok(Some(text.clone()));
        }
        let sel = self.selection(primary);
        self.conn.convert_selection(
            self.window,
            sel,
            self.atoms.utf8,
            self.atoms.transfer,
            CURRENT_TIME,
        )?;
        self.conn.flush()?;
        let deadline = Instant::now() + PASTE_TIMEOUT;
        loop {
            while let Some(event) = self.conn.poll_for_event()? {
                match event {
                    Event::SelectionNotify(e) if e.requestor == self.window => {
                        if e.property == NONE {
                            return Ok(None);
                        }
                        let prop = self
                            .conn
                            .get_property(
                                true,
                                self.window,
                                self.atoms.transfer,
                                AtomEnum::ANY,
                                0,
                                u32::MAX / 4,
                            )?
                            .reply()?;
                        if prop.type_ == self.atoms.incr {
                            return Ok(None);
                        }
                        return Ok(String::from_utf8(prop.value).ok());
                    }
                    other => self.handle(other)?,
                }
            }
            self.conn.flush()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let timeout = Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            };
            let mut fds = [PollFd::new(&self.conn, PollFlags::IN)];
            let _ = poll(&mut fds, Some(&timeout));
        }
    }
}
