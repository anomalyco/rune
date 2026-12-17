//! Paint pass, reuse cache, pixel snapping, layer caches, text/shape/border/shadow/band painting
//! and retained paint state.
use super::*;

#[doc(hidden)] pub mod bands;
#[doc(hidden)] pub mod blend;
#[doc(hidden)] pub mod border;
#[doc(hidden)] pub mod build;
/// Isolated scale-override paint payload bound to Rune's concrete surface handle.
#[cfg(feature = "media")]
pub type ScaledPaint = rune_render::ScaledPaint<crate::NativeSurface>;
/// Isolated scale-override paint payload when the `media` feature is disabled.
#[cfg(not(feature = "media"))]
pub type ScaledPaint = rune_render::ScaledPaint;
pub use build::snapshot::types::{CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
#[doc(hidden)] pub mod cache_layer;
#[doc(hidden)] pub mod caches;
#[doc(hidden)] pub use caches::PaintSlotExt;
#[doc(hidden)] pub mod content;
#[doc(hidden)] pub mod exit_mask;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod hooks;
#[doc(hidden)] pub mod inh;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/keep/stub.rs"]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/reclip/rest.rs"]
#[doc(hidden)] pub mod keep_rest;
#[doc(hidden)] pub use state::HostDotCycleDraw;
#[doc(hidden)] pub mod native_view;
#[doc(hidden)] pub mod pixel_snap;
#[doc(hidden)] pub mod quads;
#[doc(hidden)] pub mod raster_check;
#[doc(hidden)] pub mod retained;
#[doc(hidden)] pub mod shadow;
#[doc(hidden)] pub mod shape;
#[doc(hidden)] pub mod slots;
#[doc(hidden)] pub mod soft_edges;
#[doc(hidden)] pub mod state;
#[doc(hidden)] pub mod text_flights;
#[doc(hidden)] pub mod tracks;
#[doc(hidden)] pub mod web_image;

// Moving paint-module prelude aliases kept local to `runtime::paint` (so moving submodules still
// import them via `use super::*;` without exposing them from `runtime.rs` to staying core files).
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
pub(crate) mod paint_ext {
    pub(crate) use crate::runtime::paint::border::PaintBorderCoreExt;
    pub(crate) use crate::runtime::paint::build::cold::PaintBuildColdCoreExt;
    pub(crate) use crate::runtime::paint::build::cold::sticky::PaintBuildColdStickyCoreExt;
    pub(crate) use crate::runtime::paint::build::PaintBuildCoreExt;
    pub(crate) use crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt;
    pub(crate) use crate::runtime::paint::build::drag_preview::paint_carry::PaintBuildDragPreviewPaintCarryCoreExt;
    pub(crate) use crate::runtime::paint::build::finish::cold::PaintBuildFinishColdCoreExt;
    pub(crate) use crate::runtime::paint::build::finish::PaintBuildFinishCoreExt;
    pub(crate) use crate::runtime::paint::build::finish::frame::PaintBuildFinishFrameCoreExt;
    pub(crate) use crate::runtime::paint::build::hit_geom::PaintBuildHitGeomCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::cold::PaintBuildLayersColdCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::PaintBuildLayersCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::drop_shadow::PaintBuildLayersDropShadowCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::motion_blur::PaintBuildLayersMotionBlurCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::scroll_fade_blur::PaintBuildLayersScrollFadeBlurCoreExt;
    pub(crate) use crate::runtime::paint::build::pose::PaintBuildPoseCoreExt;
    pub(crate) use crate::runtime::paint::build::primitives::cold::PaintBuildPrimitivesColdCoreExt;
    pub(crate) use crate::runtime::paint::build::primitives::PaintBuildPrimitivesCoreExt;
    pub(crate) use crate::runtime::paint::build::scaled::PaintBuildScaledCoreExt;
    pub(crate) use crate::runtime::paint::build::scaled::walk::PaintBuildScaledWalkCoreExt;
    pub(crate) use crate::runtime::paint::build::scaled::walk::node::PaintBuildScaledWalkNodeCoreExt;
    pub(crate) use crate::runtime::paint::build::scroll_pose::PaintBuildScrollPoseCoreExt;
    pub(crate) use crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigid2CoreExt;
    pub(crate) use crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigidCoreExt;
    pub(crate) use crate::runtime::paint::build::slow_paths::PaintBuildSlowPathsCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::PaintBuildSnapshotCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::layers::PaintBuildSnapshotLayersCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::masked_layout::PaintBuildSnapshotMaskedLayoutCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::node::PaintBuildSnapshotNodeCoreExt;
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    pub(crate) use crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::text::carets::PaintBuildSnapshotTextCaretsCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::text::PaintBuildSnapshotTextCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::text::deco::PaintBuildSnapshotTextDecoCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::text::field::PaintBuildSnapshotTextFieldCoreExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::text::redacted::PaintBuildSnapshotTextRedactedCoreExt;
    pub(crate) use crate::runtime::paint::build::subtree::PaintBuildSubtreeCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::upload_prefix::certify::PaintBuildUploadPrefixCertifyCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::upload_prefix::retained::PaintBuildUploadPrefixRetainedCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::upload_prefix::spans::PaintBuildUploadPrefixSpansCoreExt;
    pub(crate) use crate::runtime::paint::cache_layer::PaintCacheLayerCoreExt;
    pub(crate) use crate::runtime::paint::caches::PaintSlotExt;
    pub(crate) use crate::runtime::paint::content::clip::PaintContentClipCoreExt;
    pub(crate) use crate::runtime::paint::content::PaintContentCoreExt;
    pub(crate) use crate::runtime::paint::content::icon::PaintContentIconCoreExt;
    pub(crate) use crate::runtime::paint::content::shape::PaintContentShapeCoreExt;
    pub(crate) use crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt;
    pub(crate) use crate::runtime::paint::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt;
    pub(crate) use crate::runtime::paint::content::text::PaintContentTextCoreExt;
    pub(crate) use crate::runtime::paint::content::text::deco::PaintContentTextDecoCoreExt;
    pub(crate) use crate::runtime::paint::content::text::field::PaintContentTextFieldCoreExt;
    pub(crate) use crate::runtime::paint::content::text::glyphs::PaintContentTextGlyphsCoreExt;
    pub(crate) use crate::runtime::paint::content::text::path::PaintContentTextPathCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::dot_cycle::PaintCycleDotCycleCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::fast::PaintCycleFastCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::layers::PaintCycleLayersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::scroll::PaintCycleScrollCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::step::retained::PaintCycleStepRetainedCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::step::tick::PaintCycleStepTickCoreExt;
    pub(crate) use crate::runtime::paint::helpers::PaintHelpersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::buffers::PaintKeepBuffersCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::PaintKeepCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::close::PaintKeepCloseCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::copy::PaintKeepCopyCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::layout_shift::PaintKeepLayoutShiftCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::layout_shift::offscreen::PaintKeepLayoutShiftOffscreenCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::pages::PaintKeepPagesCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::records::PaintKeepScanRecords2CoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsCoreExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    #[cfg(debug_assertions)]
    pub(crate) use crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsDebugCoreExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    pub(crate) use crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt;
    pub(crate) use crate::runtime::paint::native_view::PaintNativeViewCoreExt;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint_probe::PaintProbeCoreExt;
    pub(crate) use crate::runtime::paint::raster_check::PaintRasterCheckCoreExt;
    pub(crate) use crate::runtime::paint::retained::chrome::PaintRetainedChromeCoreExt;
    pub(crate) use crate::runtime::paint::retained::chrome::fade::PaintRetainedChromeFadeCoreExt;
    pub(crate) use crate::runtime::paint::retained::PaintRetainedCoreExt;
    pub(crate) use crate::runtime::paint::retained::coverage::PaintRetainedCoverageCoreExt;
    pub(crate) use crate::runtime::paint::retained::coverage::text::PaintRetainedCoverageTextCoreExt;
    pub(crate) use crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt;
    pub(crate) use crate::runtime::paint::retained::fallback::PaintRetainedFallbackCoreExt;
    pub(crate) use crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt;
    pub(crate) use crate::runtime::paint::retained::fallback::traits::PaintRetainedFallbackTraitsCoreExt;
    pub(crate) use crate::runtime::paint::retained::keep::PaintRetainedKeepCoreExt;
    pub(crate) use crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt;
    pub(crate) use crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt;
    pub(crate) use crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt;
    pub(crate) use crate::runtime::paint::retained::touch_pose::PaintRetainedTouchPoseCoreExt;
    pub(crate) use crate::runtime::paint::retained::virtual_window::auto_pose::PaintRetainedVirtualWindowAutoPoseCoreExt;
    pub(crate) use crate::runtime::paint::retained::virtual_window::PaintRetainedVirtualWindowCoreExt;
    pub(crate) use crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt;
    pub(crate) use crate::runtime::paint::retained::wheel_pose::PaintRetainedWheelPoseCoreExt;
    pub(crate) use crate::runtime::text_fill::PaintTextFillCoreExt;
    pub(crate) use crate::runtime::paint::web_image::PaintWebImageCoreExt;
    pub(crate) use crate::runtime::paint::build::layers::PaintStateBuildLayersExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::PaintStateBuildSnapshotExt;
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::build::snapshot::layers::PaintStateBuildSnapshotLayersExt;
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    pub(crate) use crate::runtime::paint::build::snapshot::stub::PaintStateBuildSnapshotStubExt;
    pub(crate) use crate::runtime::paint::cache_layer::close::PaintStateCacheLayerCloseExt;
    pub(crate) use crate::runtime::paint::caches::PaintStateCachesExt;
    pub(crate) use crate::runtime::paint::content::shape_patch::PaintStateShapePatchExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::fast::PaintStateCycleFastExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::cycle::layers::PaintStateCycleLayersExt;
    pub(crate) use crate::runtime::paint::grid::PaintStateGridExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::scan::PaintStateKeepScanExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    pub(crate) use crate::runtime::paint::keep::runtime::PaintStateKeepStubRuntimeExt;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint_probe::PaintStateProbeExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::reclip::rest::PaintStateReclipRestExt;
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    pub(crate) use crate::runtime::paint::keep_rest::PaintStateReclipRestExt;
    pub(crate) use crate::runtime::paint::retained::coverage::PaintStateRetainedCoverageExt;
    pub(crate) use crate::runtime::paint::retained::fallback::PaintStateRetainedFallbackExt;
    pub(crate) use crate::runtime::paint::retained::latch::PaintStateRetainedLatchExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::slide::PaintStateSlideExt;
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    pub(crate) use crate::runtime::paint::keep::slide::marquee::PaintStateSlideMarqueeExt;
    pub(crate) use crate::runtime::paint::text_flights::PaintStateTextFlightsExt;
}

/// Thin `#[inline(always)]` inherent [`RuntimeCore`] forwarders for paint extension-trait methods
/// called outside the `runtime/paint/**`, `runtime/paint_probe.rs`, and `runtime/text_fill.rs`
/// slice (including retained `crates/rune` tests and sibling prep slices), keeping this prep PR
/// independently compilable.
#[allow(unused_imports, clippy::too_many_arguments, clippy::type_complexity)]
mod core_fwd {
    use rune_motion::{NodeId, Vec2};
    use crate::app_drag::ActiveAppDragInfo;
    use crate::color::Color;
    use crate::native_view::NativeViewDraw;
    use crate::present::{
        ArmedPoseLayer, FallbackReason, FrameId, LayerTraits, PosePlan, PoseRejectReason,
        PoseTelemetry, PresentBridge, RetainedLayerId,
    };
    use crate::render::{Instance, SubtreeCapture};
    use crate::runtime::{AppDriver, Node, RuntimeCore, ViewDriver};
    #[cfg(any(test, feature = "test-helpers"))]
    use crate::runtime::types::ScrollState;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    use crate::runtime::HashMap;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    use rune_el::runtime_pods::motion_gate::{FrameMeta, NodeMotionProbe, Paint, ScrollSample};
    use crate::web_image::WebImageDraw;
    use super::build::drag_preview::{PreparedDragPreview, paint_carry::PaintCarry};
    use super::content::{LeafBox, TextLeaf, shape_patch::LoopShapePlan};
    use super::inh::{Inh, InhCold};
    use super::{ScaledPaint, SnapshotFrame};

    impl RuntimeCore {
        #[inline(always)]
        #[doc(hidden)] pub fn apply_sticky_inh_active(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(crate::el::StickyEdge, f32, bool)>, sticky_x: Option<(crate::el::StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32 { <Self as crate::runtime::paint::build::cold::sticky::PaintBuildColdStickyCoreExt>::apply_sticky_inh_active(self, i, node_parent, p, sticky_y, sticky_x, pinh, pinh_clips, pcold_buf, layers) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn label_drag_preview_fill(&mut self, label: &str) -> Color { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::label_drag_preview_fill(self, label) }
        #[inline(always)]
        #[doc(hidden)] pub fn carry_paint(&mut self, keep_live_instances: bool) -> PaintCarry<'_> { <Self as crate::runtime::paint::build::drag_preview::paint_carry::PaintBuildDragPreviewPaintCarryCoreExt>::carry_paint(self, keep_live_instances) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn debug_scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool) { <Self as crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigidCoreExt>::debug_scroll_rigid_motion_y(self, i, st) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn cert_frame_preconditions(&self) -> bool { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::cert_frame_preconditions(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn finish_upload_prefix_splice(&mut self, pre: (u64, usize), dirty: (usize, usize), any_delta: bool, check_enclosing_layers: bool, allow_promote_hold: bool) { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::finish_upload_prefix_splice(self, pre, dirty, any_delta, check_enclosing_layers, allow_promote_hold) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn note_upload_prefix_loop_patch(&mut self, patched: &[u32]) { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::note_upload_prefix_loop_patch(self, patched) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn note_upload_prefix_submitted(&mut self, paint: u64, proof: Option<crate::render::UploadPrefixProof>, len: usize) { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::note_upload_prefix_submitted(self, paint, proof, len) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn restore_unchanged_upload_prefix(&mut self) { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::restore_unchanged_upload_prefix(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_baseline_paint(&self, looped: bool) -> u64 { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::upload_baseline_paint(self, looped) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_is_unshifted_keep_copy(&self, i: usize, o_raw: u32, max_inst: usize) -> bool { <Self as crate::runtime::paint::keep::scan::upload_prefix::certify::PaintBuildUploadPrefixCertifyCoreExt>::subtree_is_unshifted_keep_copy(self, i, o_raw, max_inst) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_versioned_shape(&self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::has_dirty_versioned_shape(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn repaint_dirty_versioned_shapes(&mut self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::repaint_dirty_versioned_shapes(self) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn last_repaint_spliced(&self) -> bool { <Self as crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt>::last_repaint_spliced(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn apply_rotations_with(&mut self, turns: &[f32], patched: &mut Vec<u32>, include_prior_dirty: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::apply_rotations_with(self, turns, patched, include_prior_dirty) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn bump_loop_steps_for_test(&mut self) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::bump_loop_steps_for_test(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn cycle_shape_spliced(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::cycle_shape_spliced(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn instances_digest_key(&self) -> (u64, u64, u64, usize) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::instances_digest_key(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_into(&mut self, dt: f64, out: &mut Vec<u32>) -> Result<(), &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_into(self, dt, out) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_with_check(self, dt, check) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::rotation_turns(self, wall, t) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn sample_cycle_slots_with(&mut self, patched: &mut Vec<u32>, include_prior_dirty: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::sample_cycle_slots_with(self, patched, include_prior_dirty) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn set_loop_check_clock(&mut self, clock: f64) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::set_loop_check_clock(self, clock) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn set_paint_keep_copies(&mut self, copies: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::set_paint_keep_copies(self, copies) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn set_paint_keep_force_copy(&mut self, on: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::set_paint_keep_force_copy(self, on) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn prepare_virtual_origins(&mut self, n: usize) { <Self as crate::runtime::paint::keep::buffers::PaintKeepBuffersCoreExt>::prepare_virtual_origins(self, n) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn reconcile_virtual_origin_steps(&mut self, n: usize, same_topo: bool) { <Self as crate::runtime::paint::keep::buffers::PaintKeepBuffersCoreExt>::reconcile_virtual_origin_steps(self, n, same_topo) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn keep_finish_retry_begin(&mut self, evicted_pages: u32) { <Self as crate::runtime::paint::keep::pages::PaintKeepPagesCoreExt>::keep_finish_retry_begin(self, evicted_pages) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn cycle_shape_spliced(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::cycle_shape_spliced(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn finish_upload_prefix_splice(&mut self, arg0: (u64, usize), arg1: (usize, usize), arg2: bool, arg3: bool, arg4: bool) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::finish_upload_prefix_splice(self, arg0, arg1, arg2, arg3, arg4) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn instances_digest_key(&self) -> (u64, u64, u64, usize) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::instances_digest_key(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_into(&mut self, arg0: f64, arg1: &mut Vec<u32>) -> Result<(), &'static str> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_step_into(self, arg0, arg1) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::needs_gpu_element_label(self, why, instance_index) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn note_upload_prefix_submitted(&mut self, arg0: u64, arg1: Option<crate::render::UploadPrefixProof>, arg2: usize) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::note_upload_prefix_submitted(self, arg0, arg1, arg2) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn restore_unchanged_upload_prefix(&mut self) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::restore_unchanged_upload_prefix(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn set_paint_keep_copies(&mut self, copies: bool) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::set_paint_keep_copies(self, copies) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_baseline_paint(&self, arg0: bool) -> u64 { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::upload_baseline_paint(self, arg0) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(debug_assertions)]
        #[inline(always)]
        #[doc(hidden)] pub fn keep_check(&mut self, r: usize) { <Self as crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsDebugCoreExt>::keep_check(self, r) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> { <Self as crate::runtime::paint::keep::scan::records::PaintKeepScanRecords2CoreExt>::needs_gpu_element_label(self, why, instance_index) }
        #[inline(always)]
        #[doc(hidden)] pub fn scroll_chrome_memo_key(&self, vp_idx: usize) -> u64 { <Self as crate::runtime::paint::retained::chrome::fade::PaintRetainedChromeFadeCoreExt>::scroll_chrome_memo_key(self, vp_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_captured_drawn_rects_for_frame(&self, frame: &crate::present::PresentedFrame, plan: Option<&PosePlan>) { <Self as crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::sync_captured_drawn_rects_for_frame(self, frame, plan) }
        #[inline(always)]
        #[doc(hidden)] pub fn wants_pending_pose_arm(&self) -> bool { <Self as crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::wants_pending_pose_arm(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_has_static_fallback_trait(&self, root_idx: usize) -> bool { <Self as crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt>::subtree_has_static_fallback_trait(self, root_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_has_unshiftable_shape(&self, root_idx: usize) -> bool { <Self as crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt>::subtree_has_unshiftable_shape(self, root_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn armed_pose_idle_unchanged(&self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::armed_pose_idle_unchanged(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn can_pose_only_frame_ignoring_poll(&self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::can_pose_only_frame_ignoring_poll(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn can_pose_only_frame_with_touch_coast(&self) -> Result<(), PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::can_pose_only_frame_with_touch_coast(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn can_pre_poll_for_pose(&self, app_wake_pending: bool) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::can_pre_poll_for_pose(self, app_wake_pending) }
        #[inline(always)]
        #[doc(hidden)] pub fn clear_retained_pose_chrome_watch(&mut self) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::clear_retained_pose_chrome_watch(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn dirty_images_safe_for_pose_only(&self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::dirty_images_safe_for_pose_only(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn invalidate_armed_pose_from_host(&mut self, reason: PoseRejectReason) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::invalidate_armed_pose_from_host(self, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn pre_poll_for_pose(&mut self, app: &mut dyn AppDriver) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::pre_poll_for_pose(self, app) }
        #[inline(always)]
        #[doc(hidden)] pub fn prepare_deferred_touch_coast_for_pose(&mut self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::prepare_deferred_touch_coast_for_pose(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn reconcile_retired_pose_frame(&mut self) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::reconcile_retired_pose_frame(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_captured_text_coverage(&mut self, leaf: &TextLeaf) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::record_captured_text_coverage(self, leaf) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_pose_gate_rejection(&mut self, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::record_pose_gate_rejection(self, wheel_only, other_input, runtime_pose, resize_or_moving, comp_or_srgb) }
        #[inline(always)]
        #[doc(hidden)] pub fn retained_keep_open_state(&mut self, i: usize, keep: bool) -> (bool, u8) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::retained_keep_open_state(self, i, keep) }
        #[inline(always)]
        #[doc(hidden)] pub fn retire_and_reconcile_failed_pose(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::retire_and_reconcile_failed_pose(self, encoded_frame_id, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_pose_only_with_coast(&mut self, dt_s: f64, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only_with_coast(self, dt_s, target_size_px, atlas_epoch, binding_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_pose_only_with_driver(&mut self, app: &mut dyn AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only_with_driver(self, app, target_size_px, atlas_epoch, binding_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn verify_armed_virtual_window_live(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::verify_armed_virtual_window_live(self, armed, candidate_scroll) }
        #[inline(always)]
        #[doc(hidden)] pub fn auto_pose_viewport(&self) -> Option<rune_motion::NodeId> { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::auto_pose_viewport(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_chrome_memo_key(&self, id: RetainedLayerId, key: u64) { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::record_chrome_memo_key(self, id, key) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_close_ineligible_memo(&mut self, id: RetainedLayerId, scroll_offset: [f32; 2], half_span: [f32; 2], traits: LayerTraits, reason: FallbackReason) { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::record_close_ineligible_memo(self, id, scroll_offset, half_span, traits, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_busy_retained_layers(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_busy_retained_layers(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_pending_present_confirmations(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_pending_present_confirmations(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_uncomposited_retained_frame(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_uncomposited_retained_frame(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn last_composited_present_frame_id(&self) -> Option<crate::present::FrameId> { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::last_composited_present_frame_id(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn retained_present_animating(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::retained_present_animating(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant> { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::retained_present_wake_deadline(self) }
        #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn wants_present_feedback(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::wants_present_feedback(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn touch_coast_animating(&self) -> bool { <Self as crate::runtime::paint::retained::touch_pose::PaintRetainedTouchPoseCoreExt>::touch_coast_animating(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn is_auto_pose_virtual_viewport(&self, vp_idx: usize) -> bool { <Self as crate::runtime::paint::retained::virtual_window::auto_pose::PaintRetainedVirtualWindowAutoPoseCoreExt>::is_auto_pose_virtual_viewport(self, vp_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_continuous_pose_blocker(&self) -> bool { <Self as crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::has_continuous_pose_blocker(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn pose_chrome_effect_rects_clear(&self, target_viewport: Option<NodeId>) -> bool { <Self as crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::pose_chrome_effect_rects_clear(self, target_viewport) }
        #[inline(always)]
        #[doc(hidden)] pub fn try_slide_armed_visible_rows_for_pose(&mut self, app: &mut dyn crate::runtime::AppDriver) -> Result<(), (PoseRejectReason, bool)> { <Self as crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::try_slide_armed_visible_rows_for_pose(self, app) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn frame_meta(&self, why: u16, script_step: Option<String>) -> FrameMeta { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::frame_meta(self, why, script_step) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn motion_probes(&self) -> HashMap<(String, bool), NodeMotionProbe> { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::motion_probes(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text_within(&mut self, budget: std::time::Duration, reach: Option<f32>, scope: crate::runtime::text_fill::TextFillScope) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_within(self, budget, reach, scope) }
        #[inline(always)]
        #[doc(hidden)] pub fn text_fill_due(&self) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::text_fill_due(self) }
    }

    impl crate::runtime::paint::state::PaintState {
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn keep_mut(&mut self) -> &mut super::keep::PaintKeep { <Self as super::caches::PaintStateCachesExt>::keep_mut(self) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn tracks_static_scale(&self, id: NodeId) -> bool { <Self as super::caches::PaintStateCachesExt>::tracks_static_scale(self, id) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn text_quad_count(&self) -> usize { <Self as super::caches::PaintStateCachesExt>::text_quad_count(self) }
        #[inline(always)] #[doc(hidden)] pub fn copy_kept_drawn_scale(&mut self, i: usize, o: usize, len: usize) { <Self as super::caches::PaintStateCachesExt>::copy_kept_drawn_scale(self, i, o, len) }
        #[inline(always)] #[doc(hidden)] pub fn fast(&self) -> Option<&super::content::shape_patch::PaintFastState> { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast(self) }
        #[inline(always)] #[doc(hidden)] pub fn fast_mut(&mut self) -> Option<&mut super::content::shape_patch::PaintFastState> { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast_mut(self) }
        #[inline(always)] #[doc(hidden)] pub fn fast_or_insert(&mut self) -> &mut super::content::shape_patch::PaintFastState { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast_or_insert(self) }
        #[inline(always)] #[doc(hidden)] pub fn has_untracked_recomposite_effects(&self) -> bool { <Self as super::retained::fallback::PaintStateRetainedFallbackExt>::has_untracked_recomposite_effects(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { <Self as super::keep::scan::PaintStateKeepScanExt>::native_views(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn push_native_view(&mut self, draw: NativeViewDraw) { <Self as super::keep::scan::PaintStateKeepScanExt>::push_native_view(self, draw) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw) { <Self as super::keep::scan::PaintStateKeepScanExt>::push_element_shader_for_test(self, draw) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> { <Self as super::keep::slide::PaintStateSlideExt>::slide_counter_parent(nodes, motion, i) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::native_views(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn push_native_view(&mut self, draw: NativeViewDraw) { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::push_native_view(self, draw) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::slide_counter_parent(nodes, motion, i) }
    }
}
