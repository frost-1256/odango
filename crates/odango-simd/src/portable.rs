//! `std::simd` implementations (any architecture).

use std::simd::prelude::*;

use crate::scalar;

const LANES: usize = 32;
type V = Simd<u8, LANES>;

#[inline]
fn run(bytes: &[u8], bad: impl Fn(V) -> Mask<i8, LANES>, tail: fn(&[u8]) -> usize) -> usize {
    let mut i = 0;
    while i + LANES <= bytes.len() {
        let v = V::from_slice(&bytes[i..i + LANES]);
        let m = bad(v).to_bitmask();
        if m != 0 {
            return i + m.trailing_zeros() as usize;
        }
        i += LANES;
    }
    i + tail(&bytes[i..])
}

pub fn printable_ascii_run(bytes: &[u8]) -> usize {
    run(
        bytes,
        |v| (v - V::splat(0x20)).simd_ge(V::splat(0x5f)),
        scalar::printable_ascii_run,
    )
}

pub fn text_run(bytes: &[u8]) -> usize {
    run(
        bytes,
        |v| v.simd_lt(V::splat(0x20)) | v.simd_eq(V::splat(0x7f)),
        scalar::text_run,
    )
}
