//! Fast, non-cryptographic 64-bit hashing for trusted internal keys.
//!
//! Combines a multiplicative polynomial integer hash with a 26-bit rotation
//! finalizer (Steele & Vigna MCG multiplier) and a wyhash-style folded
//! multiply-mix byte-slice compressor. Not collision-resistant: never use on
//! untrusted external keys exposed to HashDoS.

use core::hash::{BuildHasher, Hash, Hasher};

const K: u64 = 0xf135_7aea_2e62_a9c5;
const SEED1: u64 = 0x243f_6a88_85a3_08d3;
const SEED2: u64 = 0x1319_8a2e_0370_7344;
const PREVENT_TRIVIAL_ZERO_COLLAPSE: u64 = 0xa409_3822_299f_31d0;

/// Fast, non-cryptographic 64-bit [`Hasher`] for trusted internal keys.
#[derive(Clone, Debug, Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    /// Creates a zero-seeded [`FxHasher`].
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { hash: 0 }
    }

    /// Creates an [`FxHasher`] initialized with `seed`.
    #[inline]
    #[must_use]
    pub const fn with_seed(seed: u64) -> Self {
        Self { hash: seed }
    }

    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = self.hash.wrapping_add(word).wrapping_mul(K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.add_to_hash(hash_bytes(bytes));
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        self.add_to_hash(i as u64);
        self.add_to_hash((i >> 64) as u64);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash.rotate_left(26)
    }
}

/// Zero-sized [`BuildHasher`] producing [`FxHasher`] instances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher::new()
    }
}

/// Hashes a single value with a fresh [`FxHasher`].
#[inline]
#[must_use]
pub fn hash_one<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = FxHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Computes a fast 64-bit wyhash-style digest of `bytes` with the default seed.
#[inline]
#[must_use]
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    hash_bytes_with_seed(bytes, 0)
}

/// Computes a fast 64-bit wyhash-style digest of `bytes` using `seed`.
#[inline]
#[must_use]
pub fn hash_bytes_with_seed(bytes: &[u8], seed: u64) -> u64 {
    let len = bytes.len();
    let mut s0 = SEED1 ^ seed;
    let mut s1 = SEED2 ^ seed.rotate_left(31);

    if len <= 16 {
        if len >= 8 {
            s0 ^= u64::from_le_bytes(bytes[0..8].try_into().unwrap());
            s1 ^= u64::from_le_bytes(bytes[len - 8..].try_into().unwrap());
        } else if len >= 4 {
            s0 ^= u64::from(u32::from_le_bytes(bytes[0..4].try_into().unwrap()));
            s1 ^= u64::from(u32::from_le_bytes(bytes[len - 4..].try_into().unwrap()));
        } else if len > 0 {
            let lo = bytes[0];
            let mid = bytes[len / 2];
            let hi = bytes[len - 1];
            s0 ^= u64::from(lo);
            s1 ^= (u64::from(hi) << 8) | u64::from(mid);
        }
    } else {
        let mut bulk = &bytes[..len - 1];
        while let Some((chunk, rest)) = bulk.split_first_chunk::<16>() {
            let x = u64::from_le_bytes(chunk[..8].try_into().unwrap());
            let y = u64::from_le_bytes(chunk[8..].try_into().unwrap());
            let mixed = multiply_mix(s0 ^ x, PREVENT_TRIVIAL_ZERO_COLLAPSE ^ y);
            s0 = s1;
            s1 = mixed;
            bulk = rest;
        }

        let suffix = &bytes[len - 16..];
        s0 ^= u64::from_le_bytes(suffix[0..8].try_into().unwrap());
        s1 ^= u64::from_le_bytes(suffix[8..16].try_into().unwrap());
    }

    multiply_mix(s0, s1) ^ (len as u64)
}

#[inline]
fn multiply_mix(x: u64, y: u64) -> u64 {
    if cfg!(any(
        all(
            target_pointer_width = "64",
            not(any(target_arch = "sparc64", target_arch = "wasm64")),
        ),
        target_arch = "aarch64",
        target_arch = "x86_64",
        all(target_family = "wasm", target_feature = "wide-arithmetic"),
    )) {
        let full = u128::from(x).wrapping_mul(u128::from(y));
        (full as u64) ^ ((full >> 64) as u64)
    } else {
        let lx = x as u32;
        let ly = y as u32;
        let hx = (x >> 32) as u32;
        let hy = (y >> 32) as u32;
        let afull = u64::from(lx).wrapping_mul(u64::from(hy));
        let bfull = u64::from(hx).wrapping_mul(u64::from(ly));
        afull ^ bfull.rotate_right(32)
    }
}
