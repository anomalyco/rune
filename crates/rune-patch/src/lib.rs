//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` binary diff
//! and streaming patch crate compatible with the `bidiff` / `bipatch` 1.0.0 wire
//! format.
//!
//! # Wire format
//!
//! - 8-byte header: little-endian magic `0x0000_B1DF` ([`MAGIC`]) followed by
//!   little-endian version `0x0000_1000` ([`VERSION`]).
//! - Zero or more consecutive `(add, copy, seek)` records terminated by EOF on a
//!   record boundary:
//!   - `add_len`: unsigned base-128 varint (`u64`), followed by `add_len`
//!     differential bytes added wrapping (`old[i].wrapping_add(diff[i])`) while
//!     advancing the base cursor.
//!   - `copy_len`: unsigned base-128 varint (`u64`), followed by `copy_len`
//!     literal bytes copied verbatim into the output.
//!   - `seek`: ZigZag-encoded signed base-128 varint (`i64`) applied relative to
//!     the base cursor after `add`.
//!
//! # Capabilities
//!
//! - **Patching:** [`patch`], [`patch_with_limit`], [`patch_into`],
//!   [`patch_into_with_limit`], and incremental [`SliceReader`] operate in pure
//!   `#![no_std]` + `alloc`. With the default `std` feature enabled, `Reader`
//!   implements `std::io::Read` over arbitrary `Read` patch streams and
//!   `Read + Seek` base inputs using a bounded 8 KiB scratch buffer (two 4 KiB
//!   staging halves), checked cursor/output arithmetic, lossless `WouldBlock`
//!   resumption, and deferred error reporting after returning completed bytes.
//! - **Diffing:** [`diff`], [`diff_with_params`], [`diff_into`], and
//!   [`diff_into_with_params`] build an `O(n log n)` pure-Rust prefix-doubling
//!   suffix array using fallible `try_reserve_exact` allocations. Lower-level
//!   [`diff_matches`], [`Translator`], [`Writer`], [`Match`], [`Control`], and
//!   [`DiffParams`] allow callers to splice anchor-skipped spans directly into a
//!   single `bidiff` stream.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod diff;
mod error;
mod patch;
#[cfg(feature = "std")]
mod reader;
mod suffix;
mod varint;

pub use diff::Control;
pub use diff::DiffParams;
pub use diff::Match;
pub use diff::Translator;
pub use diff::Writer;
pub use diff::diff;
pub use diff::diff_into;
pub use diff::diff_into_with_params;
pub use diff::diff_matches;
pub use diff::diff_with_params;
pub use error::PatchError;
pub use patch::HEADER_LEN;
pub use patch::MAGIC;
pub use patch::SliceReader;
pub use patch::VERSION;
pub use patch::patch;
pub use patch::patch_into;
pub use patch::patch_into_with_limit;
pub use patch::patch_with_limit;
#[cfg(feature = "std")]
pub use reader::Reader;
