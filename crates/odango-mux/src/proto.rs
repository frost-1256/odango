//! The session protocol: messages between `odango server` and its clients
//! (the GUI, `odango attach`, `odango cli`) over a Unix socket.
//!
//! Each frame is a little-endian `u32` length, then a type byte and the
//! payload. Both ends must be the same odango build: the first message is
//! [`Msg::Hello`] with the version, and the server refuses others (the
//! terminal snapshots inside [`Msg::PaneState`] are version specific).

use std::io::{self, Read, Write};

use crate::PaneId;

/// Largest frame accepted (a snapshot with a long scrollback is big).
const MAX_FRAME: usize = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientKind {
    /// A window: gets every pane's state and output.
    Gui,
    /// `odango attach` in a terminal: same as a window.
    Tui,
    /// `odango cli`: requests only.
    Cli,
}

/// What a client asks about a pane ([`Msg::Query`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Query {
    /// The foreground program, when it is not the shell.
    ForegroundJob,
    /// The shell's working directory.
    Cwd,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    // Client -> server.
    Hello {
        version: String,
        kind: ClientKind,
    },
    Spawn {
        req: u32,
        size: [u16; 4],
        cwd: Option<String>,
        /// A shell command line to run instead of the shell.
        command: Option<String>,
    },
    Input {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    Resize {
        pane: PaneId,
        size: [u16; 4],
    },
    Kill {
        pane: PaneId,
    },
    /// The tabs and splits changed (encoded by `layout::encode`).
    SetLayout {
        layout: Vec<u8>,
    },
    /// The client's default colors (answers to OSC 10 / 11 queries).
    SetColors {
        rgb: Vec<u8>,
    },
    Query {
        req: u32,
        pane: PaneId,
        what: Query,
    },
    /// An `odango cli` command line.
    Command {
        req: u32,
        args: Vec<String>,
    },

    // Server -> client.
    /// Answer to `Hello`: refused (with a reason) or accepted.
    Welcome {
        ok: bool,
        message: String,
    },
    Layout {
        layout: Vec<u8>,
    },
    /// A pane's whole terminal (`Term::snapshot`); its output follows.
    PaneState {
        pane: PaneId,
        snapshot: Vec<u8>,
    },
    Output {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    /// The pane's terminal was resized (in order with its output).
    Resized {
        pane: PaneId,
        cols: u16,
        rows: u16,
        /// Cell size in pixels (image placement).
        cell: [u16; 2],
    },
    Exited {
        pane: PaneId,
    },
    /// The initial state after `Welcome` is complete.
    Ready,
    Reply {
        req: u32,
        ok: bool,
        data: Vec<u8>,
    },
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }
    fn size(&mut self, s: [u16; 4]) {
        for v in s {
            self.u16(v);
        }
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        (self.0.len() >= n).then(|| {
            let (a, b) = self.0.split_at(n);
            self.0 = b;
            a
        })
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.to_vec())
    }
    fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn size(&mut self) -> Option<[u16; 4]> {
        Some([self.u16()?, self.u16()?, self.u16()?, self.u16()?])
    }
}

impl Msg {
    /// The whole frame, length prefix included.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(vec![0; 4]);
        match self {
            Msg::Hello { version, kind } => {
                w.u8(1);
                w.str(version);
                w.u8(match kind {
                    ClientKind::Gui => 0,
                    ClientKind::Tui => 1,
                    ClientKind::Cli => 2,
                });
            }
            Msg::Spawn {
                req,
                size,
                cwd,
                command,
            } => {
                w.u8(2);
                w.u32(*req);
                w.size(*size);
                for s in [cwd, command] {
                    w.u8(s.is_some() as u8);
                    if let Some(s) = s {
                        w.str(s);
                    }
                }
            }
            Msg::Input { pane, bytes } => {
                w.u8(3);
                w.u32(*pane);
                w.bytes(bytes);
            }
            Msg::Resize { pane, size } => {
                w.u8(4);
                w.u32(*pane);
                w.size(*size);
            }
            Msg::Kill { pane } => {
                w.u8(5);
                w.u32(*pane);
            }
            Msg::SetLayout { layout } => {
                w.u8(6);
                w.bytes(layout);
            }
            Msg::SetColors { rgb } => {
                w.u8(7);
                w.bytes(rgb);
            }
            Msg::Query { req, pane, what } => {
                w.u8(8);
                w.u32(*req);
                w.u32(*pane);
                w.u8(match what {
                    Query::ForegroundJob => 0,
                    Query::Cwd => 1,
                });
            }
            Msg::Command { req, args } => {
                w.u8(9);
                w.u32(*req);
                w.u32(args.len() as u32);
                for a in args {
                    w.str(a);
                }
            }
            Msg::Welcome { ok, message } => {
                w.u8(64);
                w.u8(*ok as u8);
                w.str(message);
            }
            Msg::Layout { layout } => {
                w.u8(65);
                w.bytes(layout);
            }
            Msg::PaneState { pane, snapshot } => {
                w.u8(66);
                w.u32(*pane);
                w.bytes(snapshot);
            }
            Msg::Output { pane, bytes } => {
                w.u8(67);
                w.u32(*pane);
                w.bytes(bytes);
            }
            Msg::Resized {
                pane,
                cols,
                rows,
                cell,
            } => {
                w.u8(68);
                w.u32(*pane);
                w.u16(*cols);
                w.u16(*rows);
                w.u16(cell[0]);
                w.u16(cell[1]);
            }
            Msg::Exited { pane } => {
                w.u8(69);
                w.u32(*pane);
            }
            Msg::Ready => w.u8(70),
            Msg::Reply { req, ok, data } => {
                w.u8(71);
                w.u32(*req);
                w.u8(*ok as u8);
                w.bytes(data);
            }
        }
        let len = (w.0.len() - 4) as u32;
        w.0[..4].copy_from_slice(&len.to_le_bytes());
        w.0
    }

    /// One frame's body (without the length prefix).
    pub fn decode(body: &[u8]) -> Option<Msg> {
        let mut r = R(body);
        let msg = match r.u8()? {
            1 => Msg::Hello {
                version: r.string()?,
                kind: match r.u8()? {
                    0 => ClientKind::Gui,
                    1 => ClientKind::Tui,
                    2 => ClientKind::Cli,
                    _ => return None,
                },
            },
            2 => Msg::Spawn {
                req: r.u32()?,
                size: r.size()?,
                cwd: if r.u8()? != 0 {
                    Some(r.string()?)
                } else {
                    None
                },
                command: if r.u8()? != 0 {
                    Some(r.string()?)
                } else {
                    None
                },
            },
            3 => Msg::Input {
                pane: r.u32()?,
                bytes: r.bytes()?,
            },
            4 => Msg::Resize {
                pane: r.u32()?,
                size: r.size()?,
            },
            5 => Msg::Kill { pane: r.u32()? },
            6 => Msg::SetLayout { layout: r.bytes()? },
            7 => Msg::SetColors { rgb: r.bytes()? },
            8 => Msg::Query {
                req: r.u32()?,
                pane: r.u32()?,
                what: match r.u8()? {
                    0 => Query::ForegroundJob,
                    1 => Query::Cwd,
                    _ => return None,
                },
            },
            9 => {
                let req = r.u32()?;
                let n = r.u32()? as usize;
                let args = (0..n.min(4096))
                    .map(|_| r.string())
                    .collect::<Option<_>>()?;
                Msg::Command { req, args }
            }
            64 => Msg::Welcome {
                ok: r.u8()? != 0,
                message: r.string()?,
            },
            65 => Msg::Layout { layout: r.bytes()? },
            66 => Msg::PaneState {
                pane: r.u32()?,
                snapshot: r.bytes()?,
            },
            67 => Msg::Output {
                pane: r.u32()?,
                bytes: r.bytes()?,
            },
            68 => Msg::Resized {
                pane: r.u32()?,
                cols: r.u16()?,
                rows: r.u16()?,
                cell: [r.u16()?, r.u16()?],
            },
            69 => Msg::Exited { pane: r.u32()? },
            70 => Msg::Ready,
            71 => Msg::Reply {
                req: r.u32()?,
                ok: r.u8()? != 0,
                data: r.bytes()?,
            },
            _ => return None,
        };
        r.0.is_empty().then_some(msg)
    }
}

/// Read one message (blocking). `Ok(None)` at end of stream.
pub fn read_msg(r: &mut impl Read) -> io::Result<Option<Msg>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too big"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Msg::decode(&body)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad message"))
}

pub fn write_msg(w: &mut impl Write, msg: &Msg) -> io::Result<()> {
    w.write_all(&msg.encode())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_round_trips() {
        let msgs = vec![
            Msg::Hello {
                version: "0.1.0".into(),
                kind: ClientKind::Tui,
            },
            Msg::Spawn {
                req: 7,
                size: [80, 24, 8, 16],
                cwd: Some("/tmp".into()),
                command: Some("htop -d 10".into()),
            },
            Msg::Spawn {
                req: 8,
                size: [1, 2, 3, 4],
                cwd: None,
                command: None,
            },
            Msg::Input {
                pane: 3,
                bytes: b"ls\r".to_vec(),
            },
            Msg::Resize {
                pane: 3,
                size: [100, 30, 9, 18],
            },
            Msg::Kill { pane: 4 },
            Msg::SetLayout {
                layout: b"t1".to_vec(),
            },
            Msg::SetColors { rgb: vec![1, 2, 3] },
            Msg::Query {
                req: 1,
                pane: 2,
                what: Query::Cwd,
            },
            Msg::Command {
                req: 2,
                args: vec!["send-text".into(), "hi".into()],
            },
            Msg::Welcome {
                ok: false,
                message: "version".into(),
            },
            Msg::Layout { layout: vec![] },
            Msg::PaneState {
                pane: 1,
                snapshot: vec![9; 100],
            },
            Msg::Output {
                pane: 1,
                bytes: b"\x1b[1m".to_vec(),
            },
            Msg::Resized {
                pane: 1,
                cols: 80,
                rows: 24,
                cell: [9, 18],
            },
            Msg::Exited { pane: 1 },
            Msg::Ready,
            Msg::Reply {
                req: 3,
                ok: true,
                data: b"vim".to_vec(),
            },
        ];
        let mut stream = Vec::new();
        for m in &msgs {
            write_msg(&mut stream, m).unwrap();
        }
        let mut r = &stream[..];
        for m in &msgs {
            assert_eq!(read_msg(&mut r).unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_msg(&mut r).unwrap(), None);
    }

    #[test]
    fn bad_frames_are_errors() {
        let mut frame = Msg::Ready.encode();
        frame.push(0); // trailing byte inside the body
        frame[0] += 1;
        assert!(read_msg(&mut &frame[..]).is_err());
        assert!(read_msg(&mut &[2u8, 0, 0, 0, 200, 1][..]).is_err());
    }
}
