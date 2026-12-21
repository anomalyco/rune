//! Dual-magic bundle-level binary delta engine (`rnpatch-v1` + `ocpatch-v1`: `rune-patch` + Zstd).
//!
//! Accepts both `("rnpatch-v1", b"RNPATCH1")` and legacy `("ocpatch-v1", b"OCPTCH01")` patches
//! while rejecting mismatched magic/format headers.
//!
//! Default features compile only the streaming `apply` path with a bounded 2 MiB [`cow::PageCache`]
//! and optional copy-on-write cloning (`CloneFileFn`). Enable `feature = "diff"` for suffix-array
//! patch generation with Gear-anchor `>= 1 MiB` shift-skip and `reheader_patch`.

#![forbid(unsafe_code)]

pub mod apply;
pub mod cow;
#[cfg(feature = "diff")]
pub mod diff;
#[cfg(feature = "diff")]
mod feeder;
pub mod format;
#[cfg(feature = "diff")]
mod gear;

pub use apply::{
    ApplyHooks, ApplyStats, apply_patch, apply_patch_reader_with, apply_patch_reader_with_digest,
    inspect_patch,
    inspect_patch_with_format,
};
pub use cow::{CACHE_PAGE_SIZE, CACHE_SLOTS, CloneFileFn, DIRTY_BLOCK_BYTES, PAGE_CACHE_BYTES};
#[cfg(feature = "diff")]
pub use diff::{DiffOptions, DiffStats, ReheaderStats, create_patch, reheader_patch};
pub use format::{Entry, OC_FORMAT_NAME, OC_MAGIC, PatchManifest, RUNE_FORMAT_NAME, RUNE_MAGIC};
