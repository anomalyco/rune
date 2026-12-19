//! Paint pass, reuse cache, pixel snapping, layer caches, text/shape/border/shadow/band painting
//! and retained paint state.
#[allow(unused_imports)]
use super::*;

#[allow(unused_imports)]
pub use rune_runtime::runtime::paint::{
    CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, ScaledPaint,
    SnapshotFrame, UnsupportedPaint,
};
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_runtime::runtime::paint::{
    HostDotCycleDraw, blend, exit_mask, inh, soft_edges, spatial, state, tracks,
};

#[doc(hidden)] pub mod bands;
#[doc(hidden)] pub mod border;
#[doc(hidden)] pub mod build;
#[doc(hidden)] pub mod cache_layer;
#[doc(hidden)] pub mod caches;
#[doc(hidden)] pub use caches::PaintSlotExt;
#[doc(hidden)] pub mod content;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod hooks;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/keep/stub.rs"]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/reclip/rest.rs"]
#[doc(hidden)] pub mod keep_rest;
#[doc(hidden)] pub mod native_view;
#[doc(hidden)] pub mod pixel_snap;
#[doc(hidden)] pub mod quads;
#[doc(hidden)] pub mod raster_check;
#[doc(hidden)] pub mod retained;
#[doc(hidden)] pub mod shadow;
#[doc(hidden)] pub mod shape;
#[doc(hidden)] pub mod slots;
#[doc(hidden)] pub mod text_flights;
#[doc(hidden)] pub mod web_image;

// Moving paint-module prelude aliases kept local to `runtime::paint` (so moving submodules still
// import them via `use super::*;`).
#[allow(unused_imports)]
use self::cache_layer::{ActiveCache, NodeCache, RasterPass, RasterPhase, ScaleSettle};
#[allow(unused_imports)]
use self::helpers::*;
#[allow(unused_imports)]
use self::{
    border as border_paint, content as paint_content, keep as paint_keep, shadow as shadow_paint,
    slots as paint_slots,
};

/// Crate-local extension traits holding [`RuntimeCore`] and [`state::PaintState`] paint methods
/// so `runtime/paint/**`, `runtime/paint_probe.rs`, and `runtime/text_fill.rs` contain zero
/// inherent `impl RuntimeCore` or `impl PaintState` blocks ahead of extracting
/// `crates/rune-runtime-paint` (outside `state/**`, `blend.rs`, `exit_mask.rs`, and
/// `mod core_fwd` below).
#[allow(unused_imports)]
#[doc(hidden)]
pub mod paint_ext {
    #[doc(hidden)] pub use crate::runtime::paint::border::PaintBorderCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::cold::PaintBuildColdCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::cold::sticky::PaintBuildColdStickyCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::PaintBuildCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::drag_preview::paint_carry::PaintBuildDragPreviewPaintCarryCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::finish::cold::PaintBuildFinishColdCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::finish::PaintBuildFinishCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::finish::frame::PaintBuildFinishFrameCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::hit_geom::PaintBuildHitGeomCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::cold::PaintBuildLayersColdCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::PaintBuildLayersCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::drop_shadow::PaintBuildLayersDropShadowCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::motion_blur::PaintBuildLayersMotionBlurCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::scroll_fade_blur::PaintBuildLayersScrollFadeBlurCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::pose::PaintBuildPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::primitives::cold::PaintBuildPrimitivesColdCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::primitives::PaintBuildPrimitivesCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scaled::PaintBuildScaledCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scaled::walk::PaintBuildScaledWalkCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scaled::walk::node::PaintBuildScaledWalkNodeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scroll_pose::PaintBuildScrollPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigid2CoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigidCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::slow_paths::PaintBuildSlowPathsCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::spatial_scope::PaintBuildSpatialScopeCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::PaintBuildSnapshotCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::grid::PaintBuildSnapshotGridCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::layers::PaintBuildSnapshotLayersCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::masked_layout::PaintBuildSnapshotMaskedLayoutCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::node::PaintBuildSnapshotNodeCoreExt;
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::text::carets::PaintBuildSnapshotTextCaretsCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::text::PaintBuildSnapshotTextCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::text::deco::PaintBuildSnapshotTextDecoCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::text::field::PaintBuildSnapshotTextFieldCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::text::redacted::PaintBuildSnapshotTextRedactedCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::subtree::PaintBuildSubtreeCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::upload_prefix::certify::PaintBuildUploadPrefixCertifyCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::upload_prefix::retained::PaintBuildUploadPrefixRetainedCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::upload_prefix::spans::PaintBuildUploadPrefixSpansCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::cache_layer::PaintCacheLayerCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::caches::PaintSlotExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::clip::PaintContentClipCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::PaintContentCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::icon::PaintContentIconCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::content::live_fill::PaintContentLiveFillCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::shape::PaintContentShapeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::text::PaintContentTextCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::text::deco::PaintContentTextDecoCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::text::field::PaintContentTextFieldCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::text::glyphs::PaintContentTextGlyphsCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::text::path::PaintContentTextPathCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::dot_cycle::PaintCycleDotCycleCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::fast::PaintCycleFastCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::layers::PaintCycleLayersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::offset::PaintCycleOffsetCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::scroll::PaintCycleScrollCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::step::retained::PaintCycleStepRetainedCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::step::tick::PaintCycleStepTickCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::helpers::PaintHelpersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::buffers::PaintKeepBuffersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::PaintKeepCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::close::PaintKeepCloseCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::copy::PaintKeepCopyCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::layout_shift::PaintKeepLayoutShiftCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::layout_shift::offscreen::PaintKeepLayoutShiftOffscreenCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::pages::PaintKeepPagesCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::records::PaintKeepScanRecords2CoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsDebugCoreExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::native_view::PaintNativeViewCoreExt;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint_probe::PaintProbeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::raster_check::PaintRasterCheckCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::chrome::PaintRetainedChromeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::chrome::fade::PaintRetainedChromeFadeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::PaintRetainedCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::coverage::PaintRetainedCoverageCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::coverage::text::PaintRetainedCoverageTextCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::fallback::PaintRetainedFallbackCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::fallback::traits::PaintRetainedFallbackTraitsCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::keep::PaintRetainedKeepCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::scroll_fade::PaintRetainedScrollFadeCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::stationary::PaintRetainedStationaryCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::touch_pose::PaintRetainedTouchPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::virtual_window::auto_pose::PaintRetainedVirtualWindowAutoPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::virtual_window::PaintRetainedVirtualWindowCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::wheel_pose::PaintRetainedWheelPoseCoreExt;
    #[doc(hidden)] pub use crate::runtime::text_fill::PaintTextFillCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::web_image::PaintWebImageCoreExt;
    #[doc(hidden)] pub use crate::runtime::paint::build::layers::PaintStateBuildLayersExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::PaintStateBuildSnapshotExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::layers::PaintStateBuildSnapshotLayersExt;
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    #[doc(hidden)] pub use crate::runtime::paint::build::snapshot::stub::PaintStateBuildSnapshotStubExt;
    #[doc(hidden)] pub use crate::runtime::paint::cache_layer::close::PaintStateCacheLayerCloseExt;
    #[doc(hidden)] pub use crate::runtime::paint::caches::PaintStateCachesExt;
    #[doc(hidden)] pub use crate::runtime::paint::content::shape_patch::PaintStateShapePatchExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::fast::PaintStateCycleFastExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::cycle::layers::PaintStateCycleLayersExt;
    #[doc(hidden)] pub use crate::runtime::paint::grid::PaintStateGridExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::scan::PaintStateKeepScanExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::runtime::PaintStateKeepStubRuntimeExt;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint_probe::PaintStateProbeExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::reclip::rest::PaintStateReclipRestExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    #[doc(hidden)] pub use crate::runtime::paint::keep_rest::PaintStateReclipRestExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::coverage::PaintStateRetainedCoverageExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::fallback::PaintStateRetainedFallbackExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::latch::PaintStateRetainedLatchExt;
    #[doc(hidden)] pub use crate::runtime::paint::retained::stationary::PaintStateRetainedStationaryExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::slide::PaintStateSlideExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub use crate::runtime::paint::keep::slide::marquee::PaintStateSlideMarqueeExt;
    #[doc(hidden)] pub use crate::runtime::paint::text_flights::PaintStateTextFlightsExt;
}
