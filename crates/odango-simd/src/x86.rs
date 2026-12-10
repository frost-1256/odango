//! Hand-written x86-64 kernels (`std::arch`).
//!
//! Byte classification uses signed compares: bytes >= 0x80 are negative as i8,
//! so `b > 0x1f && b < 0x7f` (signed) is exactly "printable ASCII".

use std::arch::x86_64::*;

use crate::scalar;

// ---- SSE2 (x86-64 baseline) ----

#[target_feature(enable = "sse2")]
unsafe fn sse2_printable_mask(p: *const u8) -> u32 {
    unsafe {
        let v = _mm_loadu_si128(p.cast());
        let ok = _mm_and_si128(
            _mm_cmpgt_epi8(v, _mm_set1_epi8(0x1f)),
            _mm_cmplt_epi8(v, _mm_set1_epi8(0x7f)),
        );
        !(_mm_movemask_epi8(ok) as u32) & 0xffff
    }
}

#[target_feature(enable = "sse2")]
unsafe fn sse2_control_mask(p: *const u8) -> u32 {
    unsafe {
        let v = _mm_loadu_si128(p.cast());
        // Unsigned b < 0x20  <=>  signed 0 <= b < 0x20.
        let c0 = _mm_and_si128(
            _mm_cmplt_epi8(v, _mm_set1_epi8(0x20)),
            _mm_cmpgt_epi8(v, _mm_set1_epi8(-1)),
        );
        let del = _mm_cmpeq_epi8(v, _mm_set1_epi8(0x7f));
        _mm_movemask_epi8(_mm_or_si128(c0, del)) as u32
    }
}

#[inline]
fn run16(bytes: &[u8], mask: unsafe fn(*const u8) -> u32, tail: fn(&[u8]) -> usize) -> usize {
    let mut i = 0;
    while i + 16 <= bytes.len() {
        // SAFETY: 16 bytes are in bounds; SSE2 is part of the x86-64 baseline.
        let m = unsafe { mask(bytes.as_ptr().add(i)) };
        if m != 0 {
            return i + m.trailing_zeros() as usize;
        }
        i += 16;
    }
    i + tail(&bytes[i..])
}

pub fn sse2_printable_ascii_run(bytes: &[u8]) -> usize {
    run16(bytes, sse2_printable_mask, scalar::printable_ascii_run)
}

pub fn sse2_text_run(bytes: &[u8]) -> usize {
    run16(bytes, sse2_control_mask, scalar::text_run)
}

// ---- AVX2 ----

#[target_feature(enable = "avx2")]
unsafe fn avx2_run(bytes: &[u8], printable: bool) -> usize {
    unsafe {
        let mut i = 0;
        let p = bytes.as_ptr();
        while i + 32 <= bytes.len() {
            let v = _mm256_loadu_si256(p.add(i).cast());
            let bad = if printable {
                let ok = _mm256_and_si256(
                    _mm256_cmpgt_epi8(v, _mm256_set1_epi8(0x1f)),
                    _mm256_cmpgt_epi8(_mm256_set1_epi8(0x7f), v),
                );
                !(_mm256_movemask_epi8(ok) as u32)
            } else {
                let c0 = _mm256_and_si256(
                    _mm256_cmpgt_epi8(_mm256_set1_epi8(0x20), v),
                    _mm256_cmpgt_epi8(v, _mm256_set1_epi8(-1)),
                );
                let del = _mm256_cmpeq_epi8(v, _mm256_set1_epi8(0x7f));
                _mm256_movemask_epi8(_mm256_or_si256(c0, del)) as u32
            };
            if bad != 0 {
                return i + bad.trailing_zeros() as usize;
            }
            i += 32;
        }
        // Finish with one SSE2 step, then scalar.
        let rest = &bytes[i..];
        i + if printable {
            sse2_printable_ascii_run(rest)
        } else {
            sse2_text_run(rest)
        }
    }
}

pub fn avx2_printable_ascii_run(bytes: &[u8]) -> usize {
    // SAFETY: only selected after `is_x86_feature_detected!("avx2")`.
    unsafe { avx2_run(bytes, true) }
}

pub fn avx2_text_run(bytes: &[u8]) -> usize {
    // SAFETY: only selected after `is_x86_feature_detected!("avx2")`.
    unsafe { avx2_run(bytes, false) }
}
