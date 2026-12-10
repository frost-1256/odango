//! A tiny purpose-built D-Bus client (connect, authenticate, call a method,
//! receive signals) instead of a general D-Bus library: each job here is a few
//! hundred bytes on a Unix socket, and a full library would cost more binary
//! size and dependencies than the rest of the config crate.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;

pub(crate) const METHOD_CALL: u8 = 1;
pub(crate) const METHOD_RETURN: u8 = 2;
pub(crate) const ERROR: u8 = 3;
pub(crate) const SIGNAL: u8 = 4;

pub(crate) struct Bus {
    sock: UnixStream,
    serial: u32,
    pub(crate) big_endian: bool,
}

pub(crate) struct Message {
    pub(crate) kind: u8,
    reply_serial: Option<u32>,
    pub(crate) member: Option<String>,
    pub(crate) body: Vec<u8>,
}

impl Bus {
    pub(crate) fn connect() -> io::Result<Self> {
        let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| io::Error::other("no session bus"))?;
        let path = addr
            .split(';')
            .find_map(|a| a.strip_prefix("unix:path="))
            .map(|p| p.split(',').next().unwrap_or(p).to_owned())
            .ok_or_else(|| io::Error::other(format!("unsupported bus address {addr}")))?;
        let mut sock = UnixStream::connect(path)?;
        let uid = rustix::process::getuid().as_raw().to_string();
        let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
        sock.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        let line = read_line(&mut sock)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::other(format!("auth refused: {line}")));
        }
        sock.write_all(b"BEGIN\r\n")?;
        let mut bus = Self {
            sock,
            serial: 0,
            big_endian: false,
        };
        bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            &[],
        )?;
        Ok(bus)
    }

    /// Call a method whose arguments are all strings; returns the reply body.
    pub(crate) fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: &[&str],
    ) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        for a in args {
            put_string(&mut body, a);
        }
        let sig = "s".repeat(args.len());
        self.call_with(dest, path, iface, member, &sig, &body)
    }

    /// Call a method with a body already marshalled (little-endian) for
    /// signature `sig`; returns the reply body.
    pub(crate) fn call_with(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> io::Result<Vec<u8>> {
        self.serial += 1;
        let serial = self.serial;
        let mut fields = Vec::new();
        field(&mut fields, 1, b'o', path);
        field(&mut fields, 2, b's', iface);
        field(&mut fields, 3, b's', member);
        field(&mut fields, 6, b's', dest);
        if !sig.is_empty() {
            field(&mut fields, 8, b'g', sig);
        }
        let mut msg = vec![b'l', METHOD_CALL, 0, 1];
        msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
        msg.extend_from_slice(&serial.to_le_bytes());
        msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        msg.extend_from_slice(&fields);
        pad(&mut msg, 8);
        msg.extend_from_slice(body);
        self.sock.write_all(&msg)?;

        loop {
            let reply = self.read_message()?;
            if reply.reply_serial != Some(serial) {
                continue;
            }
            return match reply.kind {
                METHOD_RETURN => Ok(reply.body),
                _ => Err(io::Error::other(format!("{member} failed"))),
            };
        }
    }

    pub(crate) fn read_message(&mut self) -> io::Result<Message> {
        let mut head = [0u8; 16];
        self.sock.read_exact(&mut head)?;
        self.big_endian = head[0] == b'B';
        let u32_at = |b: &[u8], i: usize| {
            let v: [u8; 4] = b[i..i + 4].try_into().unwrap();
            if head[0] == b'B' {
                u32::from_be_bytes(v)
            } else {
                u32::from_le_bytes(v)
            }
        };
        let body_len = u32_at(&head, 4) as usize;
        let fields_len = u32_at(&head, 12) as usize;
        if body_len > 1 << 20 || fields_len > 1 << 16 {
            return Err(io::Error::other("oversized message"));
        }
        let padded = fields_len.div_ceil(8) * 8;
        let mut rest = vec![0u8; padded + body_len];
        self.sock.read_exact(&mut rest)?;

        // Header fields: a(yv), offsets relative to the message start (16).
        let mut all = head.to_vec();
        all.extend_from_slice(&rest[..fields_len]);
        let mut f = Body {
            data: &all,
            pos: 16,
            big_endian: self.big_endian,
        };
        let mut msg = Message {
            kind: head[1],
            reply_serial: None,
            member: None,
            body: rest[padded..].to_vec(),
        };
        while f.pos < all.len() {
            f.align(8);
            let Some(code) = f.byte() else { break };
            let Some(sig) = f.signature() else { break };
            match (code, sig.as_str()) {
                (5, "u") => msg.reply_serial = f.u32(),
                (3, "s") => msg.member = f.string(),
                (_, "s" | "o") => {
                    f.string();
                }
                (_, "g") => {
                    f.signature();
                }
                (_, "u") => {
                    f.u32();
                }
                _ => break,
            }
        }
        if msg.kind == ERROR && msg.reply_serial.is_none() {
            return Err(io::Error::other("bus error"));
        }
        Ok(msg)
    }
}

fn read_line(sock: &mut UnixStream) -> io::Result<String> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        sock.read_exact(&mut b)?;
        line.push(b[0]);
        if line.len() > 512 {
            return Err(io::Error::other("auth line too long"));
        }
    }
    Ok(String::from_utf8_lossy(&line[..line.len() - 2]).into_owned())
}

pub(crate) fn pad(buf: &mut Vec<u8>, align: usize) {
    buf.resize(buf.len().div_ceil(align) * align, 0);
}

pub(crate) fn put_u32(buf: &mut Vec<u8>, v: u32) {
    pad(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn put_string(buf: &mut Vec<u8>, s: &str) {
    pad(buf, 4);
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

/// One header field (code, variant of `ty`) into the fields array, whose
/// offsets start at 16 in the message (so 8-alignment matches).
fn field(buf: &mut Vec<u8>, code: u8, ty: u8, value: &str) {
    pad(buf, 8);
    buf.extend_from_slice(&[code, 1, ty, 0]);
    if ty == b'g' {
        buf.push(value.len() as u8);
        buf.extend_from_slice(value.as_bytes());
        buf.push(0);
    } else {
        put_string(buf, value);
    }
}

/// Reader for the few D-Bus types used here.
pub(crate) struct Body<'a> {
    data: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl<'a> Body<'a> {
    pub(crate) fn new(data: &'a [u8], big_endian: bool) -> Self {
        Self {
            data,
            pos: 0,
            big_endian,
        }
    }

    fn align(&mut self, n: usize) {
        self.pos = self.pos.div_ceil(n) * n;
    }

    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4);
        let v: [u8; 4] = self.data.get(self.pos..self.pos + 4)?.try_into().ok()?;
        self.pos += 4;
        Some(if self.big_endian {
            u32::from_be_bytes(v)
        } else {
            u32::from_le_bytes(v)
        })
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        let s = self.data.get(self.pos..self.pos + len)?;
        self.pos += len + 1;
        String::from_utf8(s.to_vec()).ok()
    }

    fn signature(&mut self) -> Option<String> {
        let len = self.byte()? as usize;
        let s = self.data.get(self.pos..self.pos + len)?;
        self.pos += len + 1;
        String::from_utf8(s.to_vec()).ok()
    }

    /// A variant holding a `u32` (also accepts nested variants).
    pub(crate) fn variant_u32(&mut self) -> Option<u32> {
        match self.signature()?.as_str() {
            "u" => self.u32(),
            "v" => self.variant_u32(),
            _ => None,
        }
    }
}
