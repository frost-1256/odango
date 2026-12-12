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

// ---- Cells (16-byte elements) ----

#[target_feature(enable = "sse2")]
unsafe fn sse2_expand_tail(dst: *mut [u8; 16], src: &[u8], t: __m128i) {
    for (i, &b) in src.iter().enumerate() {
        // SAFETY: the caller's `dst` has `src.len()` elements.
        unsafe {
            _mm_storeu_si128(
                dst.add(i).cast(),
                _mm_or_si128(t, _mm_cvtsi32_si128(b as i32)),
            );
        }
    }
}

pub fn sse2_expand_ascii16(dst: &mut [[u8; 16]], src: &[u8], template: [u8; 16]) {
    assert_eq!(dst.len(), src.len());
    // SAFETY: SSE2 is baseline on x86-64; lengths checked above.
    unsafe {
        let t = _mm_loadu_si128(template.as_ptr().cast());
        sse2_expand_tail(dst.as_mut_ptr(), src, t);
    }
}

#[target_feature(enable = "sse2")]
unsafe fn sse2_fill(dst: *mut [u8; 16], len: usize, v: __m128i) {
    let mut i = 0;
    // SAFETY: `i + k < len` for every store.
    unsafe {
        while i + 4 <= len {
            _mm_storeu_si128(dst.add(i).cast(), v);
            _mm_storeu_si128(dst.add(i + 1).cast(), v);
            _mm_storeu_si128(dst.add(i + 2).cast(), v);
            _mm_storeu_si128(dst.add(i + 3).cast(), v);
            i += 4;
        }
        while i < len {
            _mm_storeu_si128(dst.add(i).cast(), v);
            i += 1;
        }
    }
}

pub fn sse2_fill16(dst: &mut [[u8; 16]], pattern: [u8; 16]) {
    // SAFETY: SSE2 is baseline on x86-64; `dst` is valid for its length.
    unsafe {
        let v = _mm_loadu_si128(pattern.as_ptr().cast());
        sse2_fill(dst.as_mut_ptr(), dst.len(), v);
    }
}

/// Two cells per 32-byte store: byte `2k` of a 16-byte block goes to the
/// first byte of the low lane, byte `2k + 1` to the first byte of the high
/// lane; `vpshufb` zeroes the rest, and the template is ORed in.
#[target_feature(enable = "avx2")]
unsafe fn avx2_expand(dst: *mut [u8; 16], src: &[u8], t: __m128i) {
    macro_rules! mask {
        ($k:expr) => {
            _mm256_setr_epi8(
                2 * $k,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                2 * $k + 1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
            )
        };
    }
    let masks = [
        mask!(0),
        mask!(1),
        mask!(2),
        mask!(3),
        mask!(4),
        mask!(5),
        mask!(6),
        mask!(7),
    ];
    let t2 = _mm256_broadcastsi128_si256(t);
    let n = src.len();
    let mut i = 0;
    // SAFETY: loads stay within `src`, stores within the `n` elements at `dst`.
    unsafe {
        while i + 16 <= n {
            let v = _mm_loadu_si128(src.as_ptr().add(i).cast());
            let vv = _mm256_broadcastsi128_si256(v);
            let d = dst.add(i).cast::<__m256i>();
            for (k, &m) in masks.iter().enumerate() {
                _mm256_storeu_si256(d.add(k), _mm256_or_si256(_mm256_shuffle_epi8(vv, m), t2));
            }
            i += 16;
        }
        sse2_expand_tail(dst.add(i), &src[i..], t);
    }
}

pub fn avx2_expand_ascii16(dst: &mut [[u8; 16]], src: &[u8], template: [u8; 16]) {
    assert_eq!(dst.len(), src.len());
    // SAFETY: only selected after `is_x86_feature_detected!("avx2")`;
    // lengths checked above.
    unsafe {
        let t = _mm_loadu_si128(template.as_ptr().cast());
        avx2_expand(dst.as_mut_ptr(), src, t);
    }
}

#[target_feature(enable = "avx2")]
unsafe fn avx2_fill(dst: *mut [u8; 16], len: usize, v: __m128i) {
    let v2 = _mm256_broadcastsi128_si256(v);
    let mut i = 0;
    // SAFETY: every store is within the `len` elements at `dst`.
    unsafe {
        while i + 8 <= len {
            let d = dst.add(i).cast::<__m256i>();
            _mm256_storeu_si256(d, v2);
            _mm256_storeu_si256(d.add(1), v2);
            _mm256_storeu_si256(d.add(2), v2);
            _mm256_storeu_si256(d.add(3), v2);
            i += 8;
        }
        while i + 2 <= len {
            _mm256_storeu_si256(dst.add(i).cast(), v2);
            i += 2;
        }
        if i < len {
            _mm_storeu_si128(dst.add(i).cast(), v);
        }
    }
}

pub fn avx2_fill16(dst: &mut [[u8; 16]], pattern: [u8; 16]) {
    // SAFETY: only selected after `is_x86_feature_detected!("avx2")`.
    unsafe {
        let v = _mm_loadu_si128(pattern.as_ptr().cast());
        avx2_fill(dst.as_mut_ptr(), dst.len(), v);
    }
}
