//! Fast, deterministic, non-cryptographic 64-bit pseudorandom number generators.
//!
//! For cryptographic secrets, keys, tokens, or UUID v4 generation, use
//! [`crate::fill_os_random`] instead of the generators in this module.

#![forbid(unsafe_code)]

use core::ops::{Bound, RangeBounds};

use crate::error::EntropyError;
use crate::os::{fill_os_random, os_u64};

const _: () = assert!(size_of::<usize>() <= 8);

const F32_SCALE: f32 = 1.0 / ((1_u32 << 24) as f32);
const F64_SCALE: f64 = 1.0 / ((1_u64 << 53) as f64);

/// Source of 64-bit pseudorandom words implemented by the generators in this crate.
pub trait RngCore {
    /// Advances the generator and returns the next 64-bit word.
    fn next_u64(&mut self) -> u64;
}

impl<R: RngCore + ?Sized> RngCore for &mut R {
    #[inline]
    fn next_u64(&mut self) -> u64 {
        (**self).next_u64()
    }
}

/// Fast 64-bit `SplitMix64` generator (Steele, Lea, and Flood 2014).
///
/// Primarily used to expand a single 64-bit seed into high-entropy initial states for wider
/// generators such as [`Xoshiro256StarStar`], and for deterministic simulations or tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    /// Creates a new `SplitMix64` generator from a 64-bit seed.
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Creates a new `SplitMix64` generator seeded from OS cryptographic entropy.
    pub fn from_os_entropy() -> Result<Self, EntropyError> {
        os_u64().map(Self::new)
    }

    /// Advances the generator and returns the next 64-bit pseudorandom word.
    #[inline]
    pub const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

impl RngCore for SplitMix64 {
    #[inline]
    fn next_u64(&mut self) -> u64 {
        Self::next_u64(self)
    }
}

/// Fast, 64-bit `wyrand` generator suited for shuffling, layout jitter, and lightweight
/// non-cryptographic randomness.
///
/// Uses a single 64-bit Weyl-sequence state (`0xA076_1D64_78BD_642F`) mixed through a widening
/// 64x64 -> 128-bit xor-fold multiply (`0xE703_7ED1_A0B4_28DB`), giving a full `2^64` period
/// for every seed including `0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WyRand {
    state: u64,
}

impl WyRand {
    /// Creates a new `WyRand` generator from a 64-bit seed.
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Creates a new `WyRand` generator seeded from OS cryptographic entropy.
    pub fn from_os_entropy() -> Result<Self, EntropyError> {
        os_u64().map(Self::new)
    }

    /// Advances the generator and returns the next 64-bit pseudorandom word.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0xA076_1D64_78BD_642F);
        let wide = u128::from(self.state) * u128::from(self.state ^ 0xE703_7ED1_A0B4_28DB);
        ((wide >> 64) as u64) ^ (wide as u64)
    }
}

impl RngCore for WyRand {
    #[inline]
    fn next_u64(&mut self) -> u64 {
        Self::next_u64(self)
    }
}

/// All-purpose 256-bit `xoshiro256**` generator (Blackman and Vigna 2018) with period
/// `2^256 - 1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xoshiro256StarStar {
    s: [u64; 4],
}

impl Xoshiro256StarStar {
    /// Creates a new `xoshiro256**` generator seeded from `seed` via [`SplitMix64`].
    #[inline]
    pub const fn new(seed: u64) -> Self {
        let mut seeder = SplitMix64::new(seed);
        let s0 = seeder.next_u64();
        let s1 = seeder.next_u64();
        let s2 = seeder.next_u64();
        let s3 = seeder.next_u64();
        Self {
            s: [s0, s1, s2, s3],
        }
    }

    /// Creates a generator directly from its 256-bit internal state.
    ///
    /// Because the all-zero state is a fixed point of `xoshiro256**`, `[0, 0, 0, 0]` is
    /// remapped to [`Self::new(0)`](Self::new) so output can never stall at zero.
    #[inline]
    pub const fn from_state(state: [u64; 4]) -> Self {
        if (state[0] | state[1] | state[2] | state[3]) == 0 {
            Self::new(0)
        } else {
            Self { s: state }
        }
    }

    /// Creates a new `xoshiro256**` generator seeded directly with 32 bytes of OS entropy.
    pub fn from_os_entropy() -> Result<Self, EntropyError> {
        let mut bytes = [0u8; 32];
        fill_os_random(&mut bytes)?;
        let mut state = [0u64; 4];
        for (slot, chunk) in state.iter_mut().zip(bytes.chunks_exact(8)) {
            let word: [u8; 8] = chunk
                .try_into()
                .expect("chunks_exact(8) always yields 8-byte slices");
            *slot = u64::from_le_bytes(word);
        }
        Ok(Self::from_state(state))
    }

    /// Advances the generator and returns the next 64-bit pseudorandom word.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;

        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];

        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);

        result
    }
}

impl RngCore for Xoshiro256StarStar {
    #[inline]
    fn next_u64(&mut self) -> u64 {
        Self::next_u64(self)
    }
}

#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[inline]
fn resolve_u64_bounds(range: impl RangeBounds<u64>) -> (u64, u64) {
    let start = match range.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s.checked_add(1).expect("range start overflowed u64"),
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&e) => e,
        Bound::Excluded(&e) => e.checked_sub(1).expect("empty range in gen_range_u64"),
        Bound::Unbounded => u64::MAX,
    };
    assert!(
        start <= end,
        "empty range in gen_range_u64: start ({start}) > end ({end})",
    );
    (start, end)
}

#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[inline]
fn resolve_usize_bounds(range: impl RangeBounds<usize>) -> (usize, usize) {
    let start = match range.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s.checked_add(1).expect("range start overflowed usize"),
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&e) => e,
        Bound::Excluded(&e) => e.checked_sub(1).expect("empty range in gen_range_usize"),
        Bound::Unbounded => usize::MAX,
    };
    assert!(
        start <= end,
        "empty range in gen_range_usize: start ({start}) > end ({end})",
    );
    (start, end)
}

#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[inline]
fn unbiased_u64<R: RngCore + ?Sized>(rng: &mut R, bound: u64) -> u64 {
    assert!(bound > 0, "upper bound must be greater than zero");
    let mut x = rng.next_u64();
    let mut wide = u128::from(x) * u128::from(bound);
    let mut low = wide as u64;
    if low < bound {
        let threshold = bound.wrapping_neg() % bound;
        while low < threshold {
            x = rng.next_u64();
            wide = u128::from(x) * u128::from(bound);
            low = wide as u64;
        }
    }
    (wide >> 64) as u64
}

#[inline]
fn gen_inclusive_u64<R: RngCore + ?Sized>(rng: &mut R, start: u64, end: u64) -> u64 {
    let span = end - start;
    if span == 0 {
        start
    } else if span == u64::MAX {
        rng.next_u64()
    } else {
        start.wrapping_add(unbiased_u64(rng, span + 1))
    }
}

#[inline]
fn fill_bytes_with<R: RngCore + ?Sized>(rng: &mut R, dest: &mut [u8]) {
    let mut chunks = dest.chunks_exact_mut(8);
    for chunk in &mut chunks {
        chunk.copy_from_slice(&rng.next_u64().to_le_bytes());
    }
    let rem = chunks.into_remainder();
    if !rem.is_empty() {
        let tail = rng.next_u64().to_le_bytes();
        rem.copy_from_slice(&tail[..rem.len()]);
    }
}

#[inline]
fn shuffle_slice<R: RngCore + ?Sized, T>(rng: &mut R, slice: &mut [T]) {
    let mut i = slice.len();
    while i > 1 {
        let j = unbiased_u64(rng, i as u64) as usize;
        i -= 1;
        slice.swap(i, j);
    }
}

#[inline]
fn bits_to_f32(bits: u64) -> f32 {
    ((bits >> 40) as f32) * F32_SCALE
}

#[inline]
fn bits_to_f64(bits: u64) -> f64 {
    ((bits >> 11) as f64) * F64_SCALE
}

macro_rules! impl_rng_helpers {
    ($ty:ty) => {
        impl $ty {
            /// Returns the top 32 bits of the next 64-bit word.
            #[inline]
            pub fn next_u32(&mut self) -> u32 {
                (self.next_u64() >> 32) as u32
            }

            /// Fills `dest` with little-endian pseudorandom bytes.
            #[inline]
            pub fn fill_bytes(&mut self, dest: &mut [u8]) {
                fill_bytes_with(self, dest);
            }

            /// Returns a uniformly distributed boolean taken from the highest output bit.
            #[inline]
            pub fn gen_bool(&mut self) -> bool {
                (self.next_u64() >> 63) != 0
            }

            /// Returns a uniformly distributed `f32` in the half-open interval `[0.0, 1.0)`.
            #[inline]
            pub fn gen_f32(&mut self) -> f32 {
                bits_to_f32(self.next_u64())
            }

            /// Returns a uniformly distributed `f64` in the half-open interval `[0.0, 1.0)`.
            #[inline]
            pub fn gen_f64(&mut self) -> f64 {
                bits_to_f64(self.next_u64())
            }

            /// Returns an unbiased `u64` in `0..bound` using Lemire's rejection method.
            ///
            /// # Panics
            ///
            /// Panics when `bound == 0`.
            #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
            #[inline]
            pub fn gen_below_u64(&mut self, bound: u64) -> u64 {
                unbiased_u64(self, bound)
            }

            /// Returns an unbiased `usize` in `0..bound` using Lemire's rejection method.
            ///
            /// # Panics
            ///
            /// Panics when `bound == 0`.
            #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
            #[inline]
            pub fn gen_below_usize(&mut self, bound: usize) -> usize {
                unbiased_u64(self, bound as u64) as usize
            }

            /// Returns an unbiased `u64` inside `range` using Lemire's rejection method.
            ///
            /// # Panics
            ///
            /// Panics when `range` is empty or its excluded start equals `u64::MAX`.
            #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
            #[inline]
            pub fn gen_range_u64(&mut self, range: impl RangeBounds<u64>) -> u64 {
                let (start, end) = resolve_u64_bounds(range);
                gen_inclusive_u64(self, start, end)
            }

            /// Returns an unbiased `usize` inside `range` using Lemire's rejection method.
            ///
            /// # Panics
            ///
            /// Panics when `range` is empty or its excluded start equals `usize::MAX`.
            #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
            #[inline]
            pub fn gen_range_usize(&mut self, range: impl RangeBounds<usize>) -> usize {
                let (start, end) = resolve_usize_bounds(range);
                gen_inclusive_u64(self, start as u64, end as u64) as usize
            }

            /// Shuffles `slice` uniformly in place using the Fisher-Yates algorithm.
            #[inline]
            pub fn shuffle<T>(&mut self, slice: &mut [T]) {
                shuffle_slice(self, slice);
            }
        }
    };
}

impl_rng_helpers!(SplitMix64);
impl_rng_helpers!(WyRand);
impl_rng_helpers!(Xoshiro256StarStar);
