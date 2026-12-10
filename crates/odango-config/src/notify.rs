//! Desktop notifications (`org.freedesktop.Notifications`), sent from one
//! background thread over the tiny D-Bus client in [`crate::dbus`].

use std::io;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};

use crate::dbus::{Bus, pad, put_string, put_u32};

/// Show a notification (best effort; failures are dropped). Returns at once.
pub fn send(title: &str, body: &str) {
    type Queue = Sender<(String, String)>;
    static QUEUE: OnceLock<Option<Queue>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<(String, String)>();
        std::thread::Builder::new()
            .name("odango-notify".into())
            .spawn(move || {
                let mut bus: Option<Bus> = None;
                for (title, body) in rx {
                    // Reconnect once if the old connection went away.
                    for _ in 0..2 {
                        let b = match bus.take() {
                            Some(b) => b,
                            None => match Bus::connect() {
                                Ok(b) => b,
                                Err(_) => break,
                            },
                        };
                        let mut b = b;
                        match notify(&mut b, &title, &body) {
                            Ok(()) => {
                                bus = Some(b);
                                break;
                            }
                            Err(e) => {
                                if std::env::var_os("ODANGO_DEBUG_DBUS").is_some() {
                                    eprintln!("odango: notification: {e}");
                                }
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(tx)
    });
    if let Some(tx) = queue {
        let _ = tx.send((title.to_owned(), body.to_owned()));
    }
}

fn notify(bus: &mut Bus, title: &str, body: &str) -> io::Result<()> {
    // Notify(s app_name, u replaces_id, s app_icon, s summary, s body,
    //        as actions, a{sv} hints, i expire_timeout) -> u id
    let msg = notify_body(title, body);
    bus.call_with(
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        "susssasa{sv}i",
        &msg,
    )?;
    Ok(())
}

fn notify_body(title: &str, body: &str) -> Vec<u8> {
    let summary = if title.is_empty() { "odango" } else { title };
    let mut msg = Vec::new();
    put_string(&mut msg, "odango");
    put_u32(&mut msg, 0);
    put_string(&mut msg, "utilities-terminal");
    put_string(&mut msg, summary);
    put_string(&mut msg, body);
    put_u32(&mut msg, 0); // no actions
    put_u32(&mut msg, 0); // no hints; dict entries are 8-aligned
    pad(&mut msg, 8);
    put_u32(&mut msg, u32::MAX); // -1: the server's default timeout
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_layout() {
        let b = notify_body("", "hi");
        // "odango": len 6 + 6 bytes + NUL = 11, padded to 12; u32 0 at 12.
        assert_eq!(&b[0..4], &6u32.to_le_bytes());
        assert_eq!(&b[4..11], b"odango\0");
        assert_eq!(&b[12..16], &0u32.to_le_bytes());
        // Ends with: actions len, hints len, (pad to 8), timeout.
        assert_eq!(&b[b.len() - 4..], &u32::MAX.to_le_bytes());
        assert_eq!((b.len() - 4) % 8, 0);
    }

    /// Shows a real notification: `cargo test -- --ignored live_notify`.
    #[test]
    #[ignore]
    fn live_notify() {
        let mut bus = Bus::connect().unwrap();
        notify(&mut bus, "odango", "test notification").unwrap();
    }
}
