//! Zero-dependency, `#![forbid(unsafe_code)]`, iterative, SoA retained CSS layout engine for Rune.
//!
//! Replaces external layout solver dependencies and OS stack-switching with:
//! - Phase-aligned SoA storage (`SlotMeta`, `LayoutStyle`, `CompactCache`, `BoxLayout`) in
//!   [`LayoutStore`].
//! - Compact 48-byte inline [`LayoutStyle`] backed by `Rc` two-tier cold storage (`BoxModelStyle`
//!   and `<= 64 B` [`GridStyle`]).
//! - A single concrete, non-generic iterative solver driven by an explicit heap work stack,
//!   keeping OS call-stack usage `O(1)` regardless of tree depth.

#![forbid(unsafe_code)]

mod cache;
mod flex;
pub mod geom;
#[cfg(any(feature = "css-grid", test))]
mod grid;
#[cfg(test)]
mod layout_tests;
pub mod length;
pub mod prelude;
mod scratch;
mod solver;
mod store;
mod style;
pub mod types;

pub use cache::CacheOverflowPool;
pub use cache::CompactCache;
pub use cache::NO_OVERFLOW;
pub use flex::cull::MIN_SCROLL_CULL_ROWS;
pub use flex::cull::ScrollCullResult;
pub use flex::cull::ScrollCullTarget;
pub use geom::AbsoluteAxis;
pub use geom::AbstractAxis;
pub use geom::AvailableSpace;
pub use geom::Line;
pub use geom::MaybeMath;
pub use geom::MaybeResolve;
pub use geom::Point;
pub use geom::Rect;
pub use geom::ResolveOrZero;
pub use geom::Size;
pub use length::AutoRepeatMode;
pub use length::CompactLength;
pub use length::Dimension;
pub use length::GridLine;
pub use length::GridPlacement;
pub use length::GridStyle;
pub use length::GridTemplateComponent;
pub use length::GridTrack;
pub use length::LengthPercentage;
pub use length::LengthPercentageAuto;
pub use length::RepetitionCount;
pub use length::TrackDef;
pub use length::TrackSizingFunction;
pub use length::TrackTag;
pub use scratch::ScratchGaugeHook;
pub use scratch::set_scratch_gauge_hook;
pub use solver::MeasureFn;
pub use solver::leaf::compute_leaf_layout;
pub use solver::register_block_layout;
#[doc(hidden)]
pub use solver::css_grid_used;
pub use solver::register_css_grid_layout;
pub use store::BoxLayout;
pub use store::LayoutStore;
pub use store::ParkedSlotLayout;
#[doc(hidden)]
pub use store::PrevBoxesCursor;
#[doc(hidden)]
pub use store::RehydrateSlot;
pub use store::SlotChildIter;
pub use store::SlotId;
pub use store::StorageStats;
pub use style::CompactStyle;
pub use style::LayoutStyle;
pub use types::DetailedGridInfo;
pub use types::DetailedGridItemsInfo;
pub use types::DetailedGridTracksInfo;
pub use types::DetailedLayoutInfo;
pub use types::Layout;
pub use types::LayoutInput;
pub use types::LayoutOutput;
pub use types::NodeId;
pub use types::Style;

/// Default retained layout engine alias.
pub type LayoutEngine = LayoutStore;
