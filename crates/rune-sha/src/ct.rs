//! Constant-time byte-slice comparison, safe memory wiping, and lowercase hex encoding.

#![forbid(unsafe_code)]

#[cfg(feature = "alloc")]
use alloc::string::String;
use core::hint::black_box;
use core::sync::atomic::{Ordering, compiler_fence};

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Compares `a` and `b` for equality without exiting early on the first differing byte.
///
/// Length mismatch (`a.len() ^ b.len()`) is folded into the OR-accumulator, and each XORed byte
/// pair as well as the final accumulator passes through [`core::hint::black_box`] to stay free of
/// `unsafe` while discouraging short-circuiting. Iteration covers `min(a.len(), b.len())` bytes,
/// so slice length differences are not hidden from a timing observer; equal-length digests and
/// HMAC tags are compared over every byte.
#[must_use]
#[inline]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= usize::from(black_box(x ^ y));
    }
    black_box(diff) == 0
}

/// Encodes `bytes` as a lowercase ASCII hexadecimal string (`0-9`, `a-f`).
#[cfg(feature = "alloc")]
#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX_LOWER[(byte >> 4) as usize] as char);
        out.push(HEX_LOWER[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Writes lowercase ASCII hexadecimal digits for `bytes` into `out` and returns the written prefix
/// as `&str`.
///
/// # Panics
///
/// Panics if `out.len() < bytes.len() * 2`.
pub fn hex_lower_into<'a>(bytes: &[u8], out: &'a mut [u8]) -> &'a str {
    let needed = bytes.len() * 2;
    assert!(
        out.len() >= needed,
        "hex output buffer too small: need {needed} bytes, got {}",
        out.len()
    );
    for (i, &byte) in bytes.iter().enumerate() {
        out[i * 2] = HEX_LOWER[(byte >> 4) as usize];
        out[i * 2 + 1] = HEX_LOWER[(byte & 0x0f) as usize];
    }
    core::str::from_utf8(&out[..needed]).expect("lowercase hex digits are valid ASCII")
}

/// Encodes a 32-byte digest as 64 lowercase ASCII hex bytes without allocating.
#[must_use]
pub const fn hex_lower_32(digest: &[u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    let mut i = 0;
    while i < 32 {
        let byte = digest[i];
        out[i * 2] = HEX_LOWER[(byte >> 4) as usize];
        out[i * 2 + 1] = HEX_LOWER[(byte & 0x0f) as usize];
        i += 1;
    }
    out
}

/// Encodes a 64-byte digest as 128 lowercase ASCII hex bytes without allocating.
#[must_use]
pub const fn hex_lower_64(digest: &[u8; 64]) -> [u8; 128] {
    let mut out = [0u8; 128];
    let mut i = 0;
    while i < 64 {
        let byte = digest[i];
        out[i * 2] = HEX_LOWER[(byte >> 4) as usize];
        out[i * 2 + 1] = HEX_LOWER[(byte & 0x0f) as usize];
        i += 1;
    }
    out
}

/// Best-effort dead-store-resistant byte-slice wipe without `unsafe`.
#[inline]
pub(crate) fn wipe_bytes(buf: &mut [u8]) {
    buf.fill(0);
    black_box(buf);
    compiler_fence(Ordering::SeqCst);
}

/// Best-effort dead-store-resistant `u32`-slice wipe without `unsafe`.
#[inline]
pub(crate) fn wipe_u32(buf: &mut [u32]) {
    buf.fill(0);
    black_box(buf);
    compiler_fence(Ordering::SeqCst);
}

/// Best-effort dead-store-resistant `u64`-slice wipe without `unsafe`.
#[inline]
pub(crate) fn wipe_u64(buf: &mut [u64]) {
    buf.fill(0);
    black_box(buf);
    compiler_fence(Ordering::SeqCst);
}
