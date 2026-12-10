//! Reference implementations. Every SIMD kernel must match these exactly.

#[inline]
pub fn is_printable_ascii(b: u8) -> bool {
    b.wrapping_sub(0x20) < 0x5f
}

#[inline]
pub fn is_text(b: u8) -> bool {
    b >= 0x20 && b != 0x7f
}

pub fn printable_ascii_run(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| !is_printable_ascii(b))
        .unwrap_or(bytes.len())
}

pub fn text_run(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| !is_text(b))
        .unwrap_or(bytes.len())
}
