//! Process-seeded, chunk-invariant 128-bit folded-multiply [`Hasher`] for memo digests.
//!
//! Replaces dual SipHash-1-3 (`DefaultHasher`) lanes with a safe, zero-dependency,
//! wyhash-inspired 128-bit folded-multiply compressor. Every `write` and integer `write_*`
//! method consumes the exact same native-endian byte stream regardless of chunk boundaries,
//! so buffered adapters produce identical digests to direct writes.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::LazyLock;

// wyhash final4 default secrets (odd, balanced Hamming weight, high pairwise distance).
const SECRET0: u64 = 0xa076_1d64_78bd_642f;
const SECRET1: u64 = 0xe703_7ed1_a0b4_28db;
const SECRET2: u64 = 0x8ebc_6af0_9c88_c6e3;
const SECRET3: u64 = 0x5899_65cc_7537_4cc3;

static DIGEST_SEEDS: LazyLock<(u64, u64)> = LazyLock::new(|| {
    (
        RandomState::new().hash_one(SECRET0),
        RandomState::new().hash_one(SECRET1),
    )
});

#[inline]
fn fold_mix(x: u64, y: u64) -> u64 {
    let full = u128::from(x).wrapping_mul(u128::from(y));
    (full as u64) ^ ((full >> 64) as u64)
}

/// Process-seeded, chunk-invariant 128-bit folded-multiply hasher fed in a single traversal of
/// the input.
///
/// Shared with `rune-kit`'s Markdown memoising so a subtree digest hashes each input once in
/// both crates.
#[doc(hidden)]
#[derive(Clone)]
pub struct PairHasher {
    a: u64,
    b: u64,
    tail: [u8; 8],
    ntail: usize,
    len: u64,
}

impl PairHasher {
    #[inline]
    pub fn new() -> Self {
        let (a, b) = *DIGEST_SEEDS;
        Self { a, b, tail: [0; 8], ntail: 0, len: 0 }
    }

    #[inline]
    fn compress(&mut self, word: u64) {
        let na = self.a ^ fold_mix(self.a ^ word ^ SECRET0, self.b ^ SECRET1);
        let nb = self.b ^ fold_mix(self.b ^ word ^ SECRET2, self.a ^ SECRET3);
        self.a = na.wrapping_add(SECRET1);
        self.b = nb.wrapping_add(SECRET3);
    }

    #[inline]
    fn write_small<const N: usize>(&mut self, bytes: [u8; N]) {
        let next = self.ntail + N;
        if next < 8 {
            self.tail[self.ntail..next].copy_from_slice(&bytes);
            self.ntail = next;
            self.len = self.len.wrapping_add(N as u64);
        } else if next == 8 {
            self.tail[self.ntail..8].copy_from_slice(&bytes);
            let word = u64::from_ne_bytes(self.tail);
            self.ntail = 0;
            self.len = self.len.wrapping_add(N as u64);
            self.compress(word);
        } else {
            self.write(&bytes);
        }
    }

    #[inline]
    pub fn finish128(&self) -> (u64, u64) {
        let mut padded = [0u8; 8];
        padded[..self.ntail].copy_from_slice(&self.tail[..self.ntail]);
        let rem = u64::from_ne_bytes(padded);
        let a0 = self.a ^ rem ^ SECRET0;
        let b0 = self.b ^ self.len ^ SECRET1;
        let m0 = fold_mix(a0, b0 ^ SECRET2);
        let m1 = fold_mix(b0, a0 ^ SECRET3);
        let lo = fold_mix(m0 ^ self.len ^ SECRET1, m1 ^ rem ^ SECRET0);
        let hi = fold_mix(m1 ^ self.len ^ SECRET3, m0 ^ rem ^ SECRET2);
        (lo, hi)
    }
}

impl Default for PairHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for PairHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.finish128().0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        self.len = self.len.wrapping_add(bytes.len() as u64);
        if self.ntail > 0 {
            let need = 8 - self.ntail;
            if bytes.len() < need {
                self.tail[self.ntail..self.ntail + bytes.len()].copy_from_slice(bytes);
                self.ntail += bytes.len();
                return;
            }
            let (head, rest) = bytes.split_at(need);
            self.tail[self.ntail..8].copy_from_slice(head);
            let word = u64::from_ne_bytes(self.tail);
            self.ntail = 0;
            self.compress(word);
            bytes = rest;
        }
        while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
            self.compress(u64::from_ne_bytes(*chunk));
            bytes = rest;
        }
        if !bytes.is_empty() {
            self.tail[..bytes.len()].copy_from_slice(bytes);
            self.ntail = bytes.len();
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_small(i.to_ne_bytes());
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_small(i.to_ne_bytes());
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_small(i.to_ne_bytes());
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        if self.ntail == 0 {
            self.len = self.len.wrapping_add(8);
            self.compress(i);
        } else {
            self.write(&i.to_ne_bytes());
        }
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        if self.ntail == 0 {
            self.len = self.len.wrapping_add(16);
            #[cfg(target_endian = "little")]
            {
                self.compress(i as u64);
                self.compress((i >> 64) as u64);
            }
            #[cfg(target_endian = "big")]
            {
                self.compress((i >> 64) as u64);
                self.compress(i as u64);
            }
        } else {
            self.write(&i.to_ne_bytes());
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        #[cfg(target_pointer_width = "64")]
        self.write_u64(i as u64);
        #[cfg(target_pointer_width = "32")]
        self.write_u32(i as u32);
        #[cfg(not(any(target_pointer_width = "64", target_pointer_width = "32")))]
        self.write(&i.to_ne_bytes());
    }

    #[inline]
    fn write_i8(&mut self, i: i8) {
        self.write_u8(i as u8);
    }

    #[inline]
    fn write_i16(&mut self, i: i16) {
        self.write_u16(i as u16);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn write_i128(&mut self, i: i128) {
        self.write_u128(i as u128);
    }

    #[inline]
    fn write_isize(&mut self, i: isize) {
        self.write_usize(i as usize);
    }
}

#[cfg(test)]
mod tests {
    use std::hash::Hasher;

    use super::PairHasher;

    fn hash_all(bytes: &[u8]) -> (u64, u64) {
        let mut h = PairHasher::new();
        h.write(bytes);
        h.finish128()
    }

    #[test]
    fn chunk_invariance_and_trailing_zero_separation() {
        let data: Vec<u8> = (0..103u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let expected = hash_all(&data);
        for step in [1usize, 2, 3, 5, 7, 8, 9, 16, 31, 64] {
            let mut h = PairHasher::new();
            for chunk in data.chunks(step) {
                h.write(chunk);
            }
            assert_eq!(h.finish128(), expected, "step={step}");
        }

        // Trailing zero bytes change total length and must not collide.
        let z0 = hash_all(b"");
        let z1 = hash_all(b"\0");
        let z2 = hash_all(b"\0\0");
        let z8 = hash_all(&[0u8; 8]);
        assert_ne!(z0, z1);
        assert_ne!(z1, z2);
        assert_ne!(z2, z8);

        // Single-bit flip perturbs both 64-bit output lanes.
        let mut flipped = data.clone();
        flipped[50] ^= 1;
        let (a0, b0) = expected;
        let (a1, b1) = hash_all(&flipped);
        assert_ne!(a0, a1);
        assert_ne!(b0, b1);
    }
}
