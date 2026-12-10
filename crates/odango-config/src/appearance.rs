//! The desktop's light / dark preference, from the XDG desktop portal
//! (`org.freedesktop.appearance` `color-scheme`), followed live.
//!
//! Uses the tiny D-Bus client in [`crate::dbus`].
//!
//! The last answer is cached (`~/.cache/odango/color-scheme`) so the first
//! frame is drawn in the right colors without waiting for D-Bus.

use std::io;
use std::path::PathBuf;

use crate::dbus::{Body, Bus, SIGNAL};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::{pad, put_string};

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
