//! Compact retained layout store (`LayoutStore`) driving Taffy 0.15's solver directly.
//!
//! Keeps Taffy's Flexbox, CSS Grid, Block, out-of-flow positioning, and intrinsic sizing
//! algorithms while replacing `TaffyTree`'s `SlotMap`s, 552-byte inline `Style`, 408-byte
//! inline `Cache`, dual 92-byte `Layout`s, and per-node child `Vec`s with 144-byte dense
//! `RetainedSlot`s, 48-byte `CompactStyle`, 56-byte `CompactCache`, and flat child arenas.

// Every module except native OS stack continuation in `stack` forbids `unsafe`.
#![cfg_attr(
    not(any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )),
    forbid(unsafe_code)
)]

mod aspect;
#[cfg(test)]
mod aspect_tests;
#[cfg(any(test, feature = "baseline-taffy"))]
mod baseline_store;
mod cache;
#[cfg(test)]
mod fit_content_tests;
mod flex;
mod grid;
#[cfg(test)]
mod grid_tests;
#[cfg(test)]
mod pack_trim_tests;
pub mod prelude;
mod scratch;
#[cfg(test)]
mod scratch_tests;
mod stack;
#[cfg(test)]
mod stack_tests;
mod store;
mod style;
#[cfg(test)]
mod tests;
mod view;

pub use aspect::compute_leaf_layout;
#[cfg(any(test, feature = "baseline-taffy"))]
pub use baseline_store::BaselineLayoutStore;
#[cfg(any(test, feature = "baseline-taffy"))]
pub use baseline_store::baseline_storage_stats;
pub use cache::CacheOverflowPool;
pub use cache::CompactCache;
pub use cache::NO_OVERFLOW;
pub use flex::cull::MIN_SCROLL_CULL_ROWS;
pub use flex::cull::ScrollCullResult;
pub use flex::cull::ScrollCullTarget;
#[doc(hidden)]
pub use stack::maybe_grow;
pub use stack::stack_grow_count;
pub use store::BoxLayout;
pub use store::LayoutStore;
pub use store::ParkedSlotLayout;
pub use store::SlotChildIter;
pub use store::SlotId;
pub use store::StorageStats;
pub use style::CompactStyle;
pub use taffy::DetailedGridInfo;
pub use taffy::DetailedGridItemsInfo;
pub use taffy::DetailedGridTracksInfo;
#[cfg(any(test, feature = "baseline-taffy"))]
pub use taffy::TaffyTree as BaselineTaffyTree;
pub use view::register_block_layout;
pub use view::register_css_grid_layout;

#[cfg(not(feature = "baseline-taffy"))]
pub type LayoutEngine = LayoutStore;

#[cfg(feature = "baseline-taffy")]
pub type LayoutEngine = BaselineLayoutStore;
