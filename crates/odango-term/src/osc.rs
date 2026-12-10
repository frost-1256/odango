//! Helpers for OSC payloads: X11 color specs and base64 (OSC 52).

/// Parse an X11 color spec: `rgb:r/g/b` (1–4 hex digits per channel) or
/// `#rgb`, `#rrggbb`, `#rrrgggbbb`, `#rrrrggggbbbb`.
pub(crate) fn parse_color(spec: &[u8]) -> Option<[u8; 3]> {
    let spec = std::str::from_utf8(spec).ok()?;
    if let Some(rest) = spec.strip_prefix("rgb:") {
        let mut out = [0u8; 3];
        let mut parts = rest.split('/');
        for slot in &mut out {
            *slot = scale_hex(parts.next()?)?;
        }
        return parts.next().is_none().then_some(out);
    }
    let hex = spec.strip_prefix('#')?;
    if hex.is_empty() || hex.len() % 3 != 0 || hex.len() > 12 {
        return None;
    }
    let n = hex.len() / 3;
    let mut out = [0u8; 3];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = scale_hex(&hex[i * n..(i + 1) * n])?;
    }
    Some(out)
}

/// 1–4 hex digits, scaled to 8 bits (`f` → 255, `80` → 128, `ffff` → 255).
fn scale_hex(digits: &str) -> Option<u8> {
    if digits.is_empty() || digits.len() > 4 {
        return None;
    }
    let v = u32::from_str_radix(digits, 16).ok()?;
    let max = (1u32 << (4 * digits.len())) - 1;
    Some(((v * 255 + max / 2) / max) as u8)
}

/// `rgb:rrrr/gggg/bbbb`, the form xterm replies with.
pub(crate) fn format_color([r, g, b]: [u8; 3]) -> String {
    let w = |c: u8| u16::from(c) * 0x101;
    format!("rgb:{:04x}/{:04x}/{:04x}", w(r), w(g), w(b))
}

/// Standard base64 (padding optional); `None` on invalid input.
pub(crate) fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for &c in input {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_specs() {
        assert_eq!(parse_color(b"rgb:ff/80/00"), Some([255, 128, 0]));
        assert_eq!(parse_color(b"rgb:ffff/0000/8080"), Some([255, 0, 128]));
        assert_eq!(parse_color(b"rgb:f/0/f"), Some([255, 0, 255]));
        assert_eq!(parse_color(b"#1d1a21"), Some([0x1d, 0x1a, 0x21]));
        assert_eq!(parse_color(b"#fff"), Some([255, 255, 255]));
        assert_eq!(parse_color(b"rgb:ff/80"), None);
        assert_eq!(parse_color(b"red"), None);
        assert_eq!(format_color([255, 0, 0x1d]), "rgb:ffff/0000/1d1d");
    }

    #[test]
    fn base64() {
        assert_eq!(base64_decode(b"aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64_decode(b"aGVsbG8").as_deref(), Some(&b"hello"[..]));
        assert_eq!(
            base64_decode("44GC44GE".as_bytes()).as_deref(),
            Some("あい".as_bytes())
        );
        assert_eq!(base64_decode(b"!!"), None);
    }
}
