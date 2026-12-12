//! Input → bytes for the PTY: keyboard (xterm legacy encoding and the kitty
//! keyboard protocol), mouse reports and paste.
//!
//! The encoders work on plain data ([`KeyInput`]) so they can be tested
//! without a window system; `main` builds that from winit events.

use odango_term::MouseEncoding;
use winit::keyboard::{Key, KeyLocation, NamedKey};

/// Modifier state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub logo: bool,
}

impl Mods {
    /// xterm / kitty modifier parameter: 1 + shift + 2*alt + 4*ctrl + 8*super.
    fn param(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8 + 8 * self.logo as u8
    }
    fn any(self) -> bool {
        self.shift || self.alt || self.ctrl || self.logo
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

/// One key event, independent of the window system.
#[derive(Clone, Debug)]
pub struct KeyInput {
    /// The key with modifiers applied (Shift+a → "A").
    pub logical: Key,
    /// The key without modifiers (Shift+a → "a").
    pub unmodified: Key,
    /// Text the key produces, if any.
    pub text: Option<String>,
    pub mods: Mods,
    pub kind: KeyKind,
    pub location: KeyLocation,
}

/// Terminal modes that affect key encoding.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyModes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    /// Kitty keyboard protocol flags.
    pub kitty: u8,
}

const KITTY_DISAMBIGUATE: u8 = 1;
const KITTY_EVENT_TYPES: u8 = 2;
const KITTY_ALTERNATE_KEYS: u8 = 4;
const KITTY_ALL_AS_ESCAPES: u8 = 8;
const KITTY_ASSOCIATED_TEXT: u8 = 16;

pub fn encode_key(key: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    if modes.kitty & (KITTY_DISAMBIGUATE | KITTY_ALL_AS_ESCAPES) != 0 {
        return encode_kitty(key, modes);
    }
    if key.kind == KeyKind::Release {
        return None;
    }
    encode_legacy(key, modes)
}

// --- legacy (xterm) ---------------------------------------------------------

fn encode_legacy(key: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    let mods = key.mods;
    let m = mods.param() & 0x7; // no super in legacy sequences
    let (alt, ctrl, shift) = (mods.alt, mods.ctrl, mods.shift);

    let cursor = |c: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{c}").into_bytes()
        } else if modes.app_cursor {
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

    if modes.app_keypad
        && key.location == KeyLocation::Numpad
        && !mods.any()
        && let Some(c) = keypad_app_char(&key.logical)
    {
        return Some(format!("\x1bO{c}").into_bytes());
    }

    match &key.logical {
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
            _ => return text_bytes(key, alt),
        }),
        Key::Character(s) if ctrl => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => match control_code(c) {
                    Some(b) => Some(simple(&[b])),
                    None => text_bytes(key, alt),
                },
                _ => text_bytes(key, alt),
            }
        }
        _ => text_bytes(key, alt),
    }
}

fn text_bytes(key: &KeyInput, alt: bool) -> Option<Vec<u8>> {
    let t = key.text.as_deref().filter(|t| !t.is_empty())?;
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

/// DECKPAM: keypad keys → the final byte of `ESC O x`.
fn keypad_app_char(key: &Key) -> Option<char> {
    Some(match key {
        Key::Named(NamedKey::Enter) => 'M',
        Key::Character(s) => match s.as_str() {
            "0" => 'p',
            "1" => 'q',
            "2" => 'r',
            "3" => 's',
            "4" => 't',
            "5" => 'u',
            "6" => 'v',
            "7" => 'w',
            "8" => 'x',
            "9" => 'y',
            "*" => 'j',
            "+" => 'k',
            "," => 'l',
            "-" => 'm',
            "." => 'n',
            "/" => 'o',
            "=" => 'X',
            _ => return None,
        },
        _ => return None,
    })
}

// --- kitty keyboard protocol ----------------------------------------------

/// How a key is spelled in the kitty protocol.
enum KittyKey {
    /// `CSI code ... u`
    Code(u32),
    /// `CSI 1;mods X` / `CSI X`
    Letter(char),
    /// `CSI n;mods ~`
    Tilde(u32),
}

fn kitty_key(key: &Key, location: KeyLocation) -> Option<KittyKey> {
    use KittyKey::*;
    let right = location == KeyLocation::Right;
    Some(match key {
        Key::Character(s) => {
            let mut chars = s.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Code(c.to_lowercase().next().unwrap_or(c) as u32)
        }
        Key::Named(k) => match k {
            NamedKey::Escape => Code(27),
            NamedKey::Enter => Code(13),
            NamedKey::Tab => Code(9),
            NamedKey::Backspace => Code(127),
            NamedKey::Space => Code(32),
            NamedKey::Insert => Tilde(2),
            NamedKey::Delete => Tilde(3),
            NamedKey::ArrowLeft => Letter('D'),
            NamedKey::ArrowRight => Letter('C'),
            NamedKey::ArrowUp => Letter('A'),
            NamedKey::ArrowDown => Letter('B'),
            NamedKey::PageUp => Tilde(5),
            NamedKey::PageDown => Tilde(6),
            NamedKey::Home => Letter('H'),
            NamedKey::End => Letter('F'),
            NamedKey::CapsLock => Code(57358),
            NamedKey::ScrollLock => Code(57359),
            NamedKey::NumLock => Code(57360),
            NamedKey::PrintScreen => Code(57361),
            NamedKey::Pause => Code(57362),
            NamedKey::ContextMenu => Code(57363),
            NamedKey::F1 => Letter('P'),
            NamedKey::F2 => Letter('Q'),
            NamedKey::F3 => Tilde(13),
            NamedKey::F4 => Letter('S'),
            NamedKey::F5 => Tilde(15),
            NamedKey::F6 => Tilde(17),
            NamedKey::F7 => Tilde(18),
            NamedKey::F8 => Tilde(19),
            NamedKey::F9 => Tilde(20),
            NamedKey::F10 => Tilde(21),
            NamedKey::F11 => Tilde(23),
            NamedKey::F12 => Tilde(24),
            NamedKey::Shift => Code(if right { 57447 } else { 57441 }),
            NamedKey::Control => Code(if right { 57448 } else { 57442 }),
            NamedKey::Alt => Code(if right { 57449 } else { 57443 }),
            NamedKey::Super | NamedKey::Meta => Code(if right { 57450 } else { 57444 }),
            _ => return None,
        },
        _ => return None,
    })
}

fn is_modifier_key(key: &Key) -> bool {
    matches!(
        key,
        Key::Named(
            NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::Meta
        )
    )
}

fn encode_kitty(key: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    let flags = modes.kitty;
    let all = flags & KITTY_ALL_AS_ESCAPES != 0;
    let mods = key.mods;
    let text = key
        .text
        .as_deref()
        .filter(|t| !t.chars().any(char::is_control));

    if is_modifier_key(&key.unmodified) && !all {
        return None;
    }
    if key.kind == KeyKind::Release && flags & KITTY_EVENT_TYPES == 0 {
        return None;
    }

    if !all {
        // Disambiguate only: plain typing stays plain text.
        let plain_mods = !mods.ctrl && !mods.alt && !mods.logo;
        if let Some(t) = text
            && plain_mods
        {
            if key.kind == KeyKind::Release {
                return None;
            }
            return Some(t.as_bytes().to_vec());
        }
        // Enter, Tab and Backspace stay legacy when unmodified, so a shell
        // still works after a program exits without popping its flags.
        if let Key::Named(NamedKey::Enter | NamedKey::Tab | NamedKey::Backspace) = key.unmodified
            && !mods.any()
        {
            if key.kind == KeyKind::Release {
                return None;
            }
            return encode_legacy(key, KeyModes { kitty: 0, ..modes });
        }
    }

    let spelled = kitty_key(&key.unmodified, key.location).or_else(|| {
        // Keys winit has no name for: fall back to the produced character.
        text.and_then(|t| t.chars().next())
            .map(|c| KittyKey::Code(c as u32))
    })?;

    let event = match key.kind {
        KeyKind::Press => None,
        KeyKind::Repeat => Some(2),
        KeyKind::Release => Some(3),
    }
    .filter(|_| flags & KITTY_EVENT_TYPES != 0);
    let m = mods.param();
    let mut mod_field = String::new();
    if m > 1 || event.is_some() {
        mod_field = m.to_string();
        if let Some(e) = event {
            mod_field.push_str(&format!(":{e}"));
        }
    }

    Some(
        match spelled {
            KittyKey::Letter(c) => {
                if mod_field.is_empty() {
                    format!("\x1b[{c}")
                } else {
                    format!("\x1b[1;{mod_field}{c}")
                }
            }
            KittyKey::Tilde(n) => {
                if mod_field.is_empty() {
                    format!("\x1b[{n}~")
                } else {
                    format!("\x1b[{n};{mod_field}~")
                }
            }
            KittyKey::Code(code) => {
                let mut s = format!("\x1b[{code}");
                if flags & KITTY_ALTERNATE_KEYS != 0
                    && mods.shift
                    && let Key::Character(shifted) = &key.logical
                    && let Some(sc) = shifted.chars().next()
                    && sc as u32 != code
                {
                    s.push_str(&format!(":{}", sc as u32));
                }
                let with_text = all
                    && flags & KITTY_ASSOCIATED_TEXT != 0
                    && key.kind != KeyKind::Release
                    && text.is_some();
                if !mod_field.is_empty() || with_text {
                    s.push(';');
                    s.push_str(if mod_field.is_empty() {
                        "1"
                    } else {
                        &mod_field
                    });
                }
                if with_text {
                    let cps: Vec<String> = text
                        .unwrap_or_default()
                        .chars()
                        .map(|c| (c as u32).to_string())
                        .collect();
                    s.push(';');
                    s.push_str(&cps.join(":"));
                }
                s.push('u');
                s
            }
        }
        .into_bytes(),
    )
}

// --- mouse -----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    /// Motion with no button held.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Encode a mouse report. `col` / `row` are 0-based cells, `pixel` the
/// 0-based pixel position in the pane (for mode 1016).
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    mods: Mods,
    (col, row): (usize, usize),
    pixel: (u32, u32),
    encoding: MouseEncoding,
) -> Option<Vec<u8>> {
    let base = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::WheelLeft => 66,
        MouseButton::WheelRight => 67,
    };
    let mut code: u32 = base;
    if action == MouseAction::Motion {
        code += 32;
    }
    code += 4 * mods.shift as u32 + 8 * mods.alt as u32 + 16 * mods.ctrl as u32;
    let (x, y) = if encoding == MouseEncoding::SgrPixels {
        (pixel.0 + 1, pixel.1 + 1)
    } else {
        (col as u32 + 1, row as u32 + 1)
    };

    if matches!(encoding, MouseEncoding::Sgr | MouseEncoding::SgrPixels) {
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    // The older encodings cannot say which button was released.
    if action == MouseAction::Release {
        code = (code & !3) | 3;
    }
    match encoding {
        MouseEncoding::Urxvt => Some(format!("\x1b[{};{x};{y}M", code + 32).into_bytes()),
        MouseEncoding::Utf8 => {
            let mut s = String::from("\x1b[M");
            for v in [code + 32, x + 32, y + 32] {
                s.push(char::from_u32(v.min(2047))?);
            }
            Some(s.into_bytes())
        }
        _ => {
            // One byte each: coordinates beyond 223 cannot be reported.
            if x + 32 > 255 || y + 32 > 255 {
                return None;
            }
            Some(vec![
                0x1b,
                b'[',
                b'M',
                (code + 32) as u8,
                (x + 32) as u8,
                (y + 32) as u8,
            ])
        }
    }
}

// --- paste -----------------------------------------------------------------

/// Bytes to send for pasted text.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // Strip anything that could end the bracket early.
        let clean: String = text.replace("\x1b[201~", "").replace('\x1b', "");
        let mut v = Vec::with_capacity(clean.len() + 12);
        v.extend_from_slice(b"\x1b[200~");
        v.extend_from_slice(clean.as_bytes());
        v.extend_from_slice(b"\x1b[201~");
        v
    } else {
        // Line endings as typed: Enter sends CR.
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(logical: Key, unmodified: Key, text: Option<&str>, mods: Mods) -> KeyInput {
        KeyInput {
            logical,
            unmodified,
            text: text.map(str::to_owned),
            mods,
            kind: KeyKind::Press,
            location: KeyLocation::Standard,
        }
    }
    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }
    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
        logo: false,
    };
    const SHIFT: Mods = Mods {
        shift: true,
        ctrl: false,
        alt: false,
        logo: false,
    };
    const NONE: Mods = Mods {
        shift: false,
        ctrl: false,
        alt: false,
        logo: false,
    };

    fn enc(k: &KeyInput, kitty: u8) -> Option<String> {
        encode_key(
            k,
            KeyModes {
                kitty,
                ..Default::default()
            },
        )
        .map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn legacy_keys() {
        assert_eq!(
            enc(&key(ch("a"), ch("a"), Some("a"), NONE), 0).as_deref(),
            Some("a")
        );
        assert_eq!(
            enc(&key(ch("c"), ch("c"), None, CTRL), 0).as_deref(),
            Some("\x03")
        );
        let up = Key::Named(NamedKey::ArrowUp);
        assert_eq!(
            enc(&key(up.clone(), up.clone(), None, NONE), 0).as_deref(),
            Some("\x1b[A")
        );
        assert_eq!(
            enc(&key(up.clone(), up, None, CTRL), 0).as_deref(),
            Some("\x1b[1;5A")
        );
        let mut release = key(ch("a"), ch("a"), Some("a"), NONE);
        release.kind = KeyKind::Release;
        assert_eq!(enc(&release, 0), None);
    }

    #[test]
    fn kitty_disambiguate() {
        // Plain text stays text; Shift+letter too.
        assert_eq!(
            enc(&key(ch("a"), ch("a"), Some("a"), NONE), 1).as_deref(),
            Some("a")
        );
        assert_eq!(
            enc(&key(ch("A"), ch("a"), Some("A"), SHIFT), 1).as_deref(),
            Some("A")
        );
        // Ctrl+c is no longer ambiguous with ETX.
        assert_eq!(
            enc(&key(ch("c"), ch("c"), None, CTRL), 1).as_deref(),
            Some("\x1b[99;5u")
        );
        // Escape becomes CSI 27 u; Enter stays CR unless modified.
        let esc = Key::Named(NamedKey::Escape);
        assert_eq!(
            enc(&key(esc.clone(), esc, None, NONE), 1).as_deref(),
            Some("\x1b[27u")
        );
        let enter = Key::Named(NamedKey::Enter);
        assert_eq!(
            enc(&key(enter.clone(), enter.clone(), Some("\r"), NONE), 1).as_deref(),
            Some("\r")
        );
        assert_eq!(
            enc(&key(enter.clone(), enter, Some("\r"), SHIFT), 1).as_deref(),
            Some("\x1b[13;2u")
        );
        // F3 differs from legacy.
        let f3 = Key::Named(NamedKey::F3);
        assert_eq!(
            enc(&key(f3.clone(), f3, None, NONE), 1).as_deref(),
            Some("\x1b[13~")
        );
        // Modifier keys alone are not reported without flag 8.
        let shift = Key::Named(NamedKey::Shift);
        assert_eq!(enc(&key(shift.clone(), shift, None, SHIFT), 1), None);
    }

    #[test]
    fn kitty_event_types_and_all_keys() {
        let mut k = key(ch("a"), ch("a"), Some("a"), NONE);
        assert_eq!(enc(&k, 1 | 8).as_deref(), Some("\x1b[97u"));
        k.kind = KeyKind::Repeat;
        assert_eq!(enc(&k, 1 | 2 | 8).as_deref(), Some("\x1b[97;1:2u"));
        k.kind = KeyKind::Release;
        assert_eq!(enc(&k, 1 | 2 | 8).as_deref(), Some("\x1b[97;1:3u"));
        assert_eq!(enc(&k, 1 | 8), None);
        // Associated text and the shifted key.
        let k = key(ch("A"), ch("a"), Some("A"), SHIFT);
        assert_eq!(enc(&k, 8 | 4 | 16).as_deref(), Some("\x1b[97:65;2;65u"));
        // Modifier keys themselves with flag 8.
        let ctrl = Key::Named(NamedKey::Control);
        assert_eq!(
            enc(&key(ctrl.clone(), ctrl, None, CTRL), 8).as_deref(),
            Some("\x1b[57442;5u")
        );
        let up = Key::Named(NamedKey::ArrowUp);
        let mut k = key(up.clone(), up, None, NONE);
        k.kind = KeyKind::Release;
        assert_eq!(enc(&k, 1 | 2).as_deref(), Some("\x1b[1;1:3A"));
    }

    #[test]
    fn mouse_encodings() {
        let s = |b: Option<Vec<u8>>| String::from_utf8(b.unwrap()).unwrap();
        let ctrl = Mods {
            ctrl: true,
            ..Default::default()
        };
        assert_eq!(
            s(encode_mouse(
                MouseButton::Left,
                MouseAction::Press,
                Mods::default(),
                (4, 9),
                (0, 0),
                MouseEncoding::Sgr
            )),
            "\x1b[<0;5;10M"
        );
        assert_eq!(
            s(encode_mouse(
                MouseButton::Left,
                MouseAction::Release,
                ctrl,
                (4, 9),
                (0, 0),
                MouseEncoding::Sgr
            )),
            "\x1b[<16;5;10m"
        );
        assert_eq!(
            s(encode_mouse(
                MouseButton::Left,
                MouseAction::Motion,
                Mods::default(),
                (0, 0),
                (0, 0),
                MouseEncoding::Sgr
            )),
            "\x1b[<32;1;1M"
        );
        assert_eq!(
            s(encode_mouse(
                MouseButton::WheelUp,
                MouseAction::Press,
                Mods::default(),
                (0, 0),
                (0, 0),
                MouseEncoding::Sgr
            )),
            "\x1b[<64;1;1M"
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Right,
                MouseAction::Release,
                Mods::default(),
                (0, 0),
                (0, 0),
                MouseEncoding::X10
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 3, 33, 33])
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseAction::Press,
                Mods::default(),
                (300, 0),
                (0, 0),
                MouseEncoding::X10
            ),
            None
        );
        assert_eq!(
            s(encode_mouse(
                MouseButton::Middle,
                MouseAction::Press,
                Mods::default(),
                (1, 2),
                (0, 0),
                MouseEncoding::Urxvt
            )),
            "\x1b[33;2;3M"
        );
        // 1016: pixels in the pane instead of cells.
        assert_eq!(
            s(encode_mouse(
                MouseButton::Left,
                MouseAction::Release,
                Mods::default(),
                (4, 9),
                (45, 190),
                MouseEncoding::SgrPixels
            )),
            "\x1b[<0;46;191m"
        );
    }

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~");
    }
}
