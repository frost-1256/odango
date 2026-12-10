//! The desktop's light / dark preference, from the XDG desktop portal
//! (`org.freedesktop.appearance` `color-scheme`), followed live.
//!
//! This is a tiny purpose-built D-Bus client (connect, authenticate, call one
//! method, receive one signal) instead of a general D-Bus library: the whole
//! job is a few hundred bytes on a Unix socket, and a full library would
//! cost more binary size and dependencies than the rest of the config crate.
//!
//! The last answer is cached (`~/.cache/odango/color-scheme`) so the first
//! frame is drawn in the right colors without waiting for D-Bus.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// The cached preference from the last run: `Some(true)` = dark.
pub fn cached() -> Option<bool> {
    match std::fs::read(cache_path()?).ok()?.as_slice() {
        b"dark" => Some(true),
        b"light" => Some(false),
        _ => None,
    }
}

/// Remember `dark` for the next start (best effort).
pub fn store_cache(dark: bool) {
    if let Some(path) = cache_path() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, if dark { "dark" } else { "light" });
    }
}

fn cache_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    };
    Some(base.join("odango").join("color-scheme"))
}

/// Report the preference now and on every change (`true` = dark), from a
/// background thread. Returns `false` if the thread could not be started;
/// a missing portal or bus just means no reports.
pub fn watch(changed: impl Fn(bool) + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name("odango-appearance".into())
        .spawn(move || {
            if let Err(e) = follow(&changed) {
                if std::env::var_os("ODANGO_DEBUG_DBUS").is_some() {
                    eprintln!("odango: color scheme: {e}");
                }
            }
        })
        .is_ok()
}

fn follow(changed: &impl Fn(bool)) -> io::Result<()> {
    let mut bus = Bus::connect()?;
    bus.call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        &[&format!(
            "type='signal',interface='{SETTINGS}',member='SettingChanged',\
             arg0='{NAMESPACE}',arg1='{KEY}'"
        )],
    )?;
    let reply = bus.call(PORTAL, PORTAL_PATH, SETTINGS, "ReadOne", &[NAMESPACE, KEY]);
    let value = match reply {
        Ok(body) => Body::new(&body, bus.big_endian).variant_u32(),
        // Portals before version 2 only have `Read`, which wraps the value
        // in one more variant.
        Err(_) => {
            let body = bus.call(PORTAL, PORTAL_PATH, SETTINGS, "Read", &[NAMESPACE, KEY])?;
            Body::new(&body, bus.big_endian).variant_u32()
        }
    };
    if let Some(v) = value {
        changed(is_dark(v));
    }
    loop {
        let msg = bus.read_message()?;
        if msg.kind != SIGNAL || msg.member.as_deref() != Some("SettingChanged") {
            continue;
        }
        let mut b = Body::new(&msg.body, bus.big_endian);
        let (Some(ns), Some(key)) = (b.string(), b.string()) else {
            continue;
        };
        if ns == NAMESPACE
            && key == KEY
            && let Some(v) = b.variant_u32()
        {
            changed(is_dark(v));
        }
    }
}

/// 0 = no preference, 1 = prefer dark, 2 = prefer light.
fn is_dark(v: u32) -> bool {
    v == 1
}

// ------------------------------------------------------------ D-Bus plumbing

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

struct Bus {
    sock: UnixStream,
    serial: u32,
    big_endian: bool,
}

struct Message {
    kind: u8,
    reply_serial: Option<u32>,
    member: Option<String>,
    body: Vec<u8>,
}

impl Bus {
    fn connect() -> io::Result<Self> {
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
    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: &[&str],
    ) -> io::Result<Vec<u8>> {
        self.serial += 1;
        let serial = self.serial;
        let mut body = Vec::new();
        for a in args {
            put_string(&mut body, a);
        }
        let sig = "s".repeat(args.len());

        let mut fields = Vec::new();
        field(&mut fields, 1, b'o', path);
        field(&mut fields, 2, b's', iface);
        field(&mut fields, 3, b's', member);
        field(&mut fields, 6, b's', dest);
        if !sig.is_empty() {
            field(&mut fields, 8, b'g', &sig);
        }
        let mut msg = vec![b'l', METHOD_CALL, 0, 1];
        msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
        msg.extend_from_slice(&serial.to_le_bytes());
        msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        msg.extend_from_slice(&fields);
        pad(&mut msg, 8);
        msg.extend_from_slice(&body);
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

    fn read_message(&mut self) -> io::Result<Message> {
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

fn pad(buf: &mut Vec<u8>, align: usize) {
    buf.resize(buf.len().div_ceil(align) * align, 0);
}

fn put_string(buf: &mut Vec<u8>, s: &str) {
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
struct Body<'a> {
    data: &'a [u8],
    pos: usize,
    big_endian: bool,
}

impl<'a> Body<'a> {
    fn new(data: &'a [u8], big_endian: bool) -> Self {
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

    fn string(&mut self) -> Option<String> {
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
    fn variant_u32(&mut self) -> Option<u32> {
        match self.signature()?.as_str() {
            "u" => self.u32(),
            "v" => self.variant_u32(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_parsing() {
        // SettingChanged body: (s namespace, s key, v <u 1>).
        let mut body = Vec::new();
        put_string(&mut body, NAMESPACE);
        put_string(&mut body, KEY);
        body.extend_from_slice(&[1, b'u', 0]);
        pad(&mut body, 4);
        body.extend_from_slice(&1u32.to_le_bytes());
        let mut b = Body::new(&body, false);
        assert_eq!(b.string().as_deref(), Some(NAMESPACE));
        assert_eq!(b.string().as_deref(), Some(KEY));
        assert_eq!(b.variant_u32(), Some(1));

        // Read's reply: v <v <u 2>>.
        let mut body = vec![1, b'v', 0, 1, b'u', 0];
        pad(&mut body, 4);
        body.extend_from_slice(&2u32.to_le_bytes());
        let mut b = Body::new(&body, false);
        assert_eq!(b.variant_u32(), Some(2));
    }

    /// Talks to the real session bus: `cargo test -- --ignored live_portal`.
    #[test]
    #[ignore]
    fn live_portal() {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(watch(move |dark| tx.send(dark).unwrap()));
        let dark = rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("portal answered");
        eprintln!("portal says dark = {dark}");
    }
}
