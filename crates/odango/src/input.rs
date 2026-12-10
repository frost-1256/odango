//! Keyboard input → bytes for the PTY (xterm-compatible encoding).

use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};

pub fn key_to_bytes(ev: &KeyEvent, mods: ModifiersState, app_cursor: bool) -> Option<Vec<u8>> {
    let (shift, alt, ctrl) = (mods.shift_key(), mods.alt_key(), mods.control_key());
    // xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;

    let cursor = |c: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{c}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let ss3 = |c: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{c}").into_bytes()
        } else {
            format!("\x1bO{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[{n};{m}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    // Simple keys get an ESC prefix with Alt.
    let simple = |b: &[u8]| -> Vec<u8> {
        let mut v = Vec::with_capacity(b.len() + 1);
        if alt {
            v.push(0x1b);
        }
        v.extend_from_slice(b);
        v
    };

    match &ev.logical_key {
        Key::Named(k) => Some(match k {
            NamedKey::Enter => simple(b"\r"),
            NamedKey::Backspace => simple(if ctrl { b"\x08" } else { b"\x7f" }),
            NamedKey::Tab => {
                if shift {
                    b"\x1b[Z".to_vec()
                } else {
                    simple(b"\t")
                }
            }
            NamedKey::Escape => simple(b"\x1b"),
            NamedKey::Space => simple(if ctrl { b"\0" } else { b" " }),
            NamedKey::ArrowUp => cursor('A'),
            NamedKey::ArrowDown => cursor('B'),
            NamedKey::ArrowRight => cursor('C'),
            NamedKey::ArrowLeft => cursor('D'),
            NamedKey::Home => cursor('H'),
            NamedKey::End => cursor('F'),
            NamedKey::Insert => tilde(2),
            NamedKey::Delete => tilde(3),
            NamedKey::PageUp => tilde(5),
            NamedKey::PageDown => tilde(6),
            NamedKey::F1 => ss3('P'),
            NamedKey::F2 => ss3('Q'),
            NamedKey::F3 => ss3('R'),
            NamedKey::F4 => ss3('S'),
            NamedKey::F5 => tilde(15),
            NamedKey::F6 => tilde(17),
            NamedKey::F7 => tilde(18),
            NamedKey::F8 => tilde(19),
            NamedKey::F9 => tilde(20),
            NamedKey::F10 => tilde(21),
            NamedKey::F11 => tilde(23),
            NamedKey::F12 => tilde(24),
            _ => return text(ev, alt),
        }),
        Key::Character(s) if ctrl => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => match control_code(c) {
                    Some(b) => Some(simple(&[b])),
                    None => text(ev, alt),
                },
                _ => text(ev, alt),
            }
        }
        _ => text(ev, alt),
    }
}

fn text(ev: &KeyEvent, alt: bool) -> Option<Vec<u8>> {
    let t = ev.text.as_ref()?;
    if t.is_empty() {
        return None;
    }
    let mut v = Vec::with_capacity(t.len() + 1);
    if alt {
        v.push(0x1b);
    }
    v.extend_from_slice(t.as_bytes());
    Some(v)
}

/// Ctrl+key → C0 control code.
fn control_code(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | ' ' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}
