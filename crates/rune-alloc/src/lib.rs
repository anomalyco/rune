//! Zero-dependency, `#![forbid(unsafe_code)]`, `#![no_std]` + `alloc` core
//! container, hashing, byte-search, and bitflags primitives.
//!
//! # Modules & Types
//!
//! - **Inline-buffered vectors:** [`SmallVec`] stores up to `N` `Default + Copy`
//!   elements inline with contiguous `&[T]` / `&mut [T]` slices (`Deref` /
//!   `DerefMut`) before spilling to `Vec<T>`. [`SmallBuf`] stores up to `N`
//!   arbitrary (non-`Copy`, non-`Default`) elements inline in `[Option<T>; N]`
//!   with zero `unsafe` code before spilling to `Vec<T>`.
//! - **Fast hashing:** [`FxHasher`] and [`FxBuildHasher`] combine a 64-bit
//!   multiplicative polynomial integer hash with a wyhash-style 16-byte-chunk
//!   byte-slice compressor ([`hash_bytes`], [`hash_bytes_with_seed`],
//!   [`hash_one`]). Intended for trusted internal keys only; not
//!   HashDoS-resistant.
//! - **Compact hash tables:** [`FlatMap`] and [`FlatSet`] implement
//!   open-addressing Robin-Hood hashing with a 3/4 max load factor, niche-packed
//!   `NonZeroU64` cached hashes, zero-tombstone backward-shift deletion,
//!   fallible `try_reserve`, and a standard [`Entry`] API.
//! - **SWAR byte search:** [`memchr`], [`memchr2`], [`memchr3`], [`memrchr`],
//!   [`memrchr2`], and [`memrchr3`] scan 8 bytes per iteration using safe
//!   `u64` word-at-a-time arithmetic via `chunks_exact(8)` / `rchunks_exact(8)`.
//!   [`memmem`] and [`rmemmem`] add first-and-last-byte-accelerated substring
//!   search.
//! - **Bitflags:** [`bitflags!`] generates `bitflags` 2-compatible strongly
//!   typed bitmask structs with `const` flag operations, bitwise operators,
//!   `Extend` / `FromIterator`, and `iter_names`.
//! - **Compact sorting:** [`sort`] provides shared non-generic integer/pair sorts,
//!   in-place unstable comparison sorting, `f32` total-order keys, and stable
//!   `u64`-keyed sorting without per-caller `ipnsort`/`driftsort` bloat.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

mod flags;
mod flat_map;
mod flat_set;
mod hash;
mod memchr;
mod small_buf;
mod small_vec;
pub mod sort;

pub use alloc::collections::TryReserveError;
#[doc(hidden)]
pub use flags::BitFlagsSpec;
#[doc(hidden)]
pub use flags::FlagBits;
pub use flags::FlagsIter;
pub use flags::FlagsIterNames;
#[doc(hidden)]
pub use flags::__bitflags_str_eq;
pub use flat_map::Entry;
pub use flat_map::FlatMap;
pub use flat_map::IntoIter;
pub use flat_map::Iter;
pub use flat_map::IterMut;
pub use flat_map::OccupiedEntry;
pub use flat_map::VacantEntry;
pub use flat_set::FlatSet;
pub use flat_set::SetIntoIter;
pub use flat_set::SetIter;
pub use hash::FxBuildHasher;
pub use hash::FxHasher;
pub use hash::hash_bytes;
pub use hash::hash_bytes_with_seed;
pub use hash::hash_one;
pub use memchr::memchr;
pub use memchr::memchr2;
pub use memchr::memchr3;
pub use memchr::memmem;
pub use memchr::memrchr;
pub use memchr::memrchr2;
pub use memchr::memrchr3;
pub use memchr::rmemmem;
pub use small_buf::SmallBuf;
pub use small_buf::SmallBufIntoIter;
pub use small_buf::SmallBufIter;
pub use small_buf::SmallBufIterMut;
pub use small_vec::SmallVec;
pub use small_vec::SmallVecIntoIter;

/// Produces a `TryReserveError` representing arithmetic/capacity overflow without
/// needing an unstable constructor (works even when the caller's element type is
/// a zero-sized type).
#[cold]
#[inline(never)]
pub(crate) fn capacity_overflow() -> TryReserveError {
    let mut probe = Vec::<u8>::new();
    probe
        .try_reserve(usize::MAX)
        .expect_err("reserving usize::MAX bytes must fail with capacity overflow")
}
