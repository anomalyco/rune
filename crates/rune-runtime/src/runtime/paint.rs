//! Paint pass, reuse cache, pixel snapping, layer caches, text/shape/border/shadow/band painting
//! and retained paint state.
use super::*;

#[doc(hidden)] pub mod bands;
#[doc(hidden)] pub mod blend;
#[doc(hidden)] pub mod border;
#[doc(hidden)] pub mod build;
pub use build::scaled::ScaledPaint;
pub use build::snapshot::{CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
#[doc(hidden)] pub mod cache_layer;
#[doc(hidden)] pub mod caches;
#[doc(hidden)] pub use caches::PaintSlotExt;
#[doc(hidden)] pub mod content;
#[doc(hidden)] pub mod exit_mask;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod helpers;
#[doc(hidden)] pub mod inh;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/keep/stub.rs"]
#[doc(hidden)] pub mod keep;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[path = "paint/reclip/rest.rs"]
#[doc(hidden)] pub mod keep_rest;
#[doc(hidden)] pub use keep::cycle::dot_cycle::HostDotCycleDraw;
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
        #[doc(hidden)] pub fn build(&mut self) -> bool { <Self as crate::runtime::paint::build::PaintBuildCoreExt>::build(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn apply_sticky_inh_active(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(crate::el::StickyEdge, f32, bool)>, sticky_x: Option<(crate::el::StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32 { <Self as crate::runtime::paint::build::cold::sticky::PaintBuildColdStickyCoreExt>::apply_sticky_inh_active(self, i, node_parent, p, sticky_y, sticky_x, pinh, pinh_clips, pcold_buf, layers) }
        #[inline(always)]
        #[doc(hidden)] pub fn sticky_pinned_base_y(&self, v: usize) -> (f32, f64, f32, Option<InhCold>) { <Self as crate::runtime::paint::build::cold::sticky::PaintBuildColdStickyCoreExt>::sticky_pinned_base_y(self, v) }
        /// Read-only snapshot of the currently active in-app payload drag session, if any.
        #[inline(always)]
        pub fn active_app_drag(&self) -> Option<ActiveAppDragInfo> { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::active_app_drag(self) }
        /// Logical rect `[x, y, w, h]` of the in-app drag preview drawn on the last frame, if any.
        #[inline(always)]
        pub fn app_drag_preview_rect(&self) -> Option<[f32; 4]> { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::app_drag_preview_rect(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn app_drag_view_dirty(&self) -> bool { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::app_drag_view_dirty(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn app_drag_window_pointer(&self) -> Option<(f32, f32)> { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::app_drag_window_pointer(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn init_app_drag_preview(&mut self, node_idx: usize, origin: (f32, f32), spec: &crate::app_drag::AppDragSourceSpec) -> ([f32; 2], [f32; 2], std::rc::Rc<std::cell::RefCell<Option<PreparedDragPreview>>>) { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::init_app_drag_preview(self, node_idx, origin, spec) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn label_drag_preview_fill(&mut self, label: &str) -> Color { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::label_drag_preview_fill(self, label) }
        #[inline(always)]
        #[doc(hidden)] pub fn source_drag_rect(&self, node_idx: usize) -> Option<[f32; 4]> { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::source_drag_rect(self, node_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_app_drag_preview(&mut self, app: &dyn ViewDriver, committed: bool) { <Self as crate::runtime::paint::build::drag_preview::PaintBuildDragPreviewCoreExt>::sync_app_drag_preview(self, app, committed) }
        #[inline(always)]
        #[doc(hidden)] pub fn carry_paint(&mut self, keep_live_instances: bool) -> PaintCarry<'_> { <Self as crate::runtime::paint::build::drag_preview::paint_carry::PaintBuildDragPreviewPaintCarryCoreExt>::carry_paint(self, keep_live_instances) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> { <Self as crate::runtime::paint::build::scaled::PaintBuildScaledCoreExt>::paint_at_scale(self, scale) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> { <Self as crate::runtime::paint::build::scaled::PaintBuildScaledCoreExt>::paint_rect_at_scale(self, rect, scale) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> { <Self as crate::runtime::paint::build::scaled::PaintBuildScaledCoreExt>::paint_subtree_at_scale(self, key, scale) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn debug_scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool) { <Self as crate::runtime::paint::build::scroll_pose::rigid::PaintBuildScrollPoseRigidCoreExt>::debug_scroll_rigid_motion_y(self, i, st) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame { <Self as crate::runtime::paint::build::snapshot::PaintBuildSnapshotCoreExt>::frame_snapshot(self, app, dt) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn snapshot_tooltip(&mut self, r_px: [f32; 4], bounds_pt: [f32; 4], radius_pt: f32, fill: Color, ring: Option<(f32, Color)>, alpha: f32, s: f32, has_shadow: bool, has_arrow: bool, has_content: bool) -> [f32; 4] { <Self as crate::runtime::paint::build::snapshot::PaintBuildSnapshotCoreExt>::snapshot_tooltip(self, r_px, bounds_pt, radius_pt, fill, ring, alpha, s, has_shadow, has_arrow, has_content) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_headless_shape(&self, active_only: bool) -> bool { <Self as crate::runtime::paint::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::has_dirty_headless_shape(self, active_only) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn headless_shown_pixels_current(&self) -> bool { <Self as crate::runtime::paint::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::headless_shown_pixels_current(self) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool { <Self as crate::runtime::paint::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::step_headless(self, app, dt) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::frame_snapshot(self, app, dt) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_headless_shape(&self, arg0: bool) -> bool { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::has_dirty_headless_shape(self, arg0) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn headless_shown_pixels_current(&self) -> bool { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::headless_shown_pixels_current(self) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn snapshot_tooltip(&mut self, arg0: [f32; 4], bounds_pt: [f32; 4], arg1: f32, arg2: Color, arg3: Option<(f32, Color)>, arg4: f32, arg5: f32, arg6: bool, arg7: bool, arg8: bool) -> [f32; 4] { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::snapshot_tooltip(self, arg0, bounds_pt, arg1, arg2, arg3, arg4, arg5, arg6, arg7, arg8) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn snapshot_tooltip_rows(&mut self, arg0: &[crate::runtime::input::help::draw::TipRow], arg1: [f32; 4], arg2: [f32; 2], arg3: f32, arg4: f32, arg5: f32, arg6: f32, arg7: &crate::HelpLook) { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::snapshot_tooltip_rows(self, arg0, arg1, arg2, arg3, arg4, arg5, arg6, arg7) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool { <Self as crate::runtime::paint::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::step_headless(self, app, dt) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn snapshot_tooltip_rows(&mut self, rows: &[crate::runtime::input::help::draw::TipRow], full: [f32; 4], pivot: [f32; 2], wrap: f32, k: f32, alpha: f32, s: f32, look: &crate::HelpLook) { <Self as crate::runtime::paint::build::snapshot::text::deco::PaintBuildSnapshotTextDecoCoreExt>::snapshot_tooltip_rows(self, rows, full, pivot, wrap, k, alpha, s, look) }
        #[inline(always)]
        #[doc(hidden)] pub fn prepare_subtree_capture(&mut self, key: &str) -> Result<SubtreeCapture, String> { <Self as crate::runtime::paint::build::subtree::PaintBuildSubtreeCoreExt>::prepare_subtree_capture(self, key) }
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
        #[doc(hidden)] pub fn sync_quiet_idle_upload_prefix(&mut self, patched: &[u32], pre: (u64, usize)) { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::sync_quiet_idle_upload_prefix(self, patched, pre) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_baseline_paint(&self, looped: bool) -> u64 { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::upload_baseline_paint(self, looped) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_prefix_proof(&self, looped: bool) -> Option<crate::render::UploadPrefixProof> { <Self as crate::runtime::paint::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::upload_prefix_proof(self, looped) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_is_unshifted_keep_copy(&self, i: usize, o_raw: u32, max_inst: usize) -> bool { <Self as crate::runtime::paint::keep::scan::upload_prefix::certify::PaintBuildUploadPrefixCertifyCoreExt>::subtree_is_unshifted_keep_copy(self, i, o_raw, max_inst) }
        #[inline(always)]
        #[doc(hidden)] pub fn node_has_live_animated_icon_impl(text: &mut crate::text::TextSystem, scene: &rune_motion::Scene, paint: &crate::runtime::paint::state::PaintState, t: f64, n: &Node) -> bool { <Self as crate::runtime::paint::cache_layer::PaintCacheLayerCoreExt>::node_has_live_animated_icon_impl(text, scene, paint, t, n) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_leaf_icon(&mut self, i: usize, b: &LeafBox, ic: &crate::text::IconSource, group: f32, text_color: Color) { <Self as crate::runtime::paint::content::icon::PaintContentIconCoreExt>::paint_leaf_icon(self, i, b, ic, group, text_color) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_active_shape(&self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::has_dirty_active_shape(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_passive_shape(&self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::has_dirty_passive_shape(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_shape_for_mode(&self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::has_dirty_shape_for_mode(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_dirty_versioned_shape(&self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::has_dirty_versioned_shape(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn repaint_dirty_versioned_shapes(&mut self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::repaint_dirty_versioned_shapes(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn shape_painted_rev(&self, node_id: NodeId, node_epoch: u32) -> Option<u64> { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::shape_painted_rev(self, node_id, node_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn try_splice_active_shapes_impl(&mut self) -> bool { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::try_splice_active_shapes_impl(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn with_passive_shape_mode_in<H: ?Sized, R>(host: &mut H, rt_mut: fn(&mut H) -> &mut Self, mode: crate::el::PassiveShapeMode, f: impl FnOnce(&mut H) -> R) -> R { <Self as crate::runtime::paint::content::shape::PaintContentShapeCoreExt>::with_passive_shape_mode_in(host, rt_mut, mode, f) }
        #[inline(always)]
        #[doc(hidden)] pub fn apply_loop_shape_splices_impl(&mut self, plan: LoopShapePlan) { <Self as crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt>::apply_loop_shape_splices_impl(self, plan) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn last_repaint_spliced(&self) -> bool { <Self as crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt>::last_repaint_spliced(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn plan_loop_shape_splices_impl(&mut self) -> Result<LoopShapePlan, &'static str> { <Self as crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt>::plan_loop_shape_splices_impl(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn predict_loop_shape_splices_impl(&mut self, plan: LoopShapePlan, predicted: &mut [Instance]) { <Self as crate::runtime::paint::content::shape_patch::PaintContentShapePatchCoreExt>::predict_loop_shape_splices_impl(self, plan, predicted) }
        #[inline(always)]
        #[doc(hidden)] pub fn try_splice_dirty_versioned_shapes_impl(&mut self) -> bool { <Self as crate::runtime::paint::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt>::try_splice_dirty_versioned_shapes_impl(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn try_splice_passive_frame_impl(&mut self) -> bool { <Self as crate::runtime::paint::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt>::try_splice_passive_frame_impl(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_selectable_text_impl(&mut self, leaf: &mut TextLeaf, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)]) { <Self as crate::runtime::paint::content::text::field::PaintContentTextFieldCoreExt>::paint_selectable_text_impl(self, leaf, sel_ranges, mark_ranges) }
        #[inline(always)]
        #[doc(hidden)] pub fn paint_text_field_impl(&mut self, leaf: &mut TextLeaf) { <Self as crate::runtime::paint::content::text::field::PaintContentTextFieldCoreExt>::paint_text_field_impl(self, leaf) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_dynamic_or_unowned_element_shader(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_dynamic_or_unowned_element_shader(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_hard_caret_slot(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_hard_caret_slot(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_running_painted_loop(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_running_painted_loop(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_loop_slots_eligible(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_loop_slots_eligible(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_moved_clean(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_moved_clean(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_scene_and_moved_clean(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_scene_and_moved_clean(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn try_patch_quiet_loops(&mut self, has_dirty_shapes: bool) -> Option<bool> { <Self as crate::runtime::paint::keep::cycle::quiet::PaintCycleQuietCoreExt>::try_patch_quiet_loops(self, has_dirty_shapes) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn apply_rotations_with(&mut self, turns: &[f32], patched: &mut Vec<u32>, include_prior_dirty: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::apply_rotations_with(self, turns, patched, include_prior_dirty) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn bump_loop_steps_for_test(&mut self) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::bump_loop_steps_for_test(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn cycle_paint(&self) -> (u64, Vec<u32>) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::cycle_paint(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn cycle_shape_spliced(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::cycle_shape_spliced(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn icon_slots_ready_impl(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::icon_slots_ready_impl(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn instances_digest_key(&self) -> (u64, u64, u64, usize) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::instances_digest_key(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_check_on(&self) -> bool { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_check_on(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_checked(&mut self) -> Option<(usize, f32)> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_checked(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step(self, dt) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_checked(self, dt) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_into(&mut self, dt: f64, out: &mut Vec<u32>) -> Result<(), &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_into(self, dt, out) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_with_check(self, dt, check) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn paint_count(&self) -> u64 { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::paint_count(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn predict_icon_slots_impl(&mut self, t: f64, predicted: &mut [Instance]) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::predict_icon_slots_impl(self, t, predicted) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::rotation_turns(self, wall, t) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn sample_cycle_slots_with(&mut self, patched: &mut Vec<u32>, include_prior_dirty: bool) { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::sample_cycle_slots_with(self, patched, include_prior_dirty) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn sample_icon_slots_impl(&mut self, patched: &mut Vec<u32>) -> Option<f64> { <Self as crate::runtime::paint::keep::cycle::step::PaintCycleStepCoreExt>::sample_icon_slots_impl(self, patched) }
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
        #[doc(hidden)] pub fn paint_cycle_tick(&mut self) -> bool { <Self as crate::runtime::paint::keep::cycle::step::tick::PaintCycleStepTickCoreExt>::paint_cycle_tick(self) }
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
        #[doc(hidden)] pub fn cycle_paint(&self) -> (u64, Vec<u32>) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::cycle_paint(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn cycle_shape_spliced(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::cycle_shape_spliced(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn finish_upload_prefix_splice(&mut self, arg0: (u64, usize), arg1: (usize, usize), arg2: bool, arg3: bool, arg4: bool) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::finish_upload_prefix_splice(self, arg0, arg1, arg2, arg3, arg4) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_dynamic_or_unowned_element_shader(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_dynamic_or_unowned_element_shader(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_hard_caret_slot(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_hard_caret_slot(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn has_running_painted_loop(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_running_painted_loop(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn icon_slots_ready_impl(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::icon_slots_ready_impl(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn instances_digest_key(&self) -> (u64, u64, u64, usize) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::instances_digest_key(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_check_on(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_check_on(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_checked(&mut self) -> Option<(usize, f32)> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_checked(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step(&mut self, arg0: f64) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_step(self, arg0) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn loop_step_checked(&mut self, arg0: f64) -> Result<Vec<u32>, &'static str> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_step_checked(self, arg0) }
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
        #[doc(hidden)] pub fn paint_count(&self) -> u64 { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::paint_count(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn paint_cycle_tick(&mut self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::paint_cycle_tick(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn predict_icon_slots_impl(&mut self, arg0: f64, arg1: &mut [Instance]) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::predict_icon_slots_impl(self, arg0, arg1) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_loop_slots_eligible(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_loop_slots_eligible(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_moved_clean(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_moved_clean(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn quiet_scene_and_moved_clean(&self) -> bool { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_scene_and_moved_clean(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn restore_unchanged_upload_prefix(&mut self) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::restore_unchanged_upload_prefix(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn sample_icon_slots_impl(&mut self, arg0: &mut Vec<u32>) -> Option<f64> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::sample_icon_slots_impl(self, arg0) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn set_paint_keep_copies(&mut self, copies: bool) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::set_paint_keep_copies(self, copies) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn sync_quiet_idle_upload_prefix(&mut self, arg0: &[u32], arg1: (u64, usize)) { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::sync_quiet_idle_upload_prefix(self, arg0, arg1) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn try_patch_quiet_loops(&mut self, arg0: bool) -> Option<bool> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::try_patch_quiet_loops(self, arg0) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_baseline_paint(&self, arg0: bool) -> u64 { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::upload_baseline_paint(self, arg0) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)]
        #[doc(hidden)] pub fn upload_prefix_proof(&self, arg0: bool) -> Option<crate::render::UploadPrefixProof> { <Self as crate::runtime::paint::keep::runtime::PaintKeepStubRuntimeCoreExt>::upload_prefix_proof(self, arg0) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[cfg(debug_assertions)]
        #[inline(always)]
        #[doc(hidden)] pub fn keep_check(&mut self, r: usize) { <Self as crate::runtime::paint::keep::scan::records::PaintKeepScanRecordsDebugCoreExt>::keep_check(self, r) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> { <Self as crate::runtime::paint::keep::scan::records::PaintKeepScanRecords2CoreExt>::needs_gpu_element_label(self, why, instance_index) }
        #[inline(always)]
        #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { <Self as crate::runtime::paint::native_view::PaintNativeViewCoreExt>::native_views(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn check_resting_raster(&mut self) { <Self as crate::runtime::paint::raster_check::PaintRasterCheckCoreExt>::check_resting_raster(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn scroll_chrome_memo_key(&self, vp_idx: usize) -> u64 { <Self as crate::runtime::paint::retained::chrome::fade::PaintRetainedChromeFadeCoreExt>::scroll_chrome_memo_key(self, vp_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_captured_drawn_rects_for_frame(&self, frame: &crate::present::PresentedFrame, plan: Option<&PosePlan>) { <Self as crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::sync_captured_drawn_rects_for_frame(self, frame, plan) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_captured_drawn_rects_latest(&self) { <Self as crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::sync_captured_drawn_rects_latest(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn wants_pending_pose_arm(&self) -> bool { <Self as crate::runtime::paint::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::wants_pending_pose_arm(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_has_static_fallback_trait(&self, root_idx: usize) -> bool { <Self as crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt>::subtree_has_static_fallback_trait(self, root_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn subtree_has_unshiftable_shape(&self, root_idx: usize) -> bool { <Self as crate::runtime::paint::retained::fallback::fresh_paint::PaintRetainedFallbackFreshPaintCoreExt>::subtree_has_unshiftable_shape(self, root_idx) }
        #[inline(always)]
        #[doc(hidden)] pub fn armed_pose_idle_unchanged(&self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::armed_pose_idle_unchanged(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::can_pose_only_frame(self) }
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
        #[doc(hidden)] pub fn finish_retained_pose_wheel_burst(&mut self) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::finish_retained_pose_wheel_burst(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn invalidate_armed_pose_from_host(&mut self, reason: PoseRejectReason) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::invalidate_armed_pose_from_host(self, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::note_wheel_rejected_for_pose(self, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn pre_poll_for_pose(&mut self, app: &mut dyn AppDriver) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::pre_poll_for_pose(self, app) }
        #[inline(always)]
        #[doc(hidden)] pub fn prepare_deferred_touch_coast_for_pose(&mut self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::prepare_deferred_touch_coast_for_pose(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn present_clock_s(&self) -> f64 { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::present_clock_s(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn present_event_time_s(&self) -> f64 { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::present_event_time_s(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn reconcile_retired_pose_frame(&mut self) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::reconcile_retired_pose_frame(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_captured_text_coverage(&mut self, leaf: &TextLeaf) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::record_captured_text_coverage(self, leaf) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_pose_gate_rejection(&mut self, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::record_pose_gate_rejection(self, wheel_only, other_input, runtime_pose, resize_or_moving, comp_or_srgb) }
        #[inline(always)]
        #[doc(hidden)] pub fn request_lazy_pose_arm_for_passthrough_wheel(&mut self, viewport_id: NodeId) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::request_lazy_pose_arm_for_passthrough_wheel(self, viewport_id) }
        #[inline(always)]
        #[doc(hidden)] pub fn request_lazy_pose_arm_for_touch_coast(&mut self, viewport_id: NodeId) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::request_lazy_pose_arm_for_touch_coast(self, viewport_id) }
        #[inline(always)]
        #[doc(hidden)] pub fn retained_keep_open_state(&mut self, i: usize, keep: bool) -> (bool, u8) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::retained_keep_open_state(self, i, keep) }
        #[inline(always)]
        #[doc(hidden)] pub fn retained_scroll_observers_settled(&self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::retained_scroll_observers_settled(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn retire_and_reconcile_failed_pose(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::retire_and_reconcile_failed_pose(self, encoded_frame_id, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn route_programmatic_scroll_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, moved: bool, no_structural_mutation: bool) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::route_programmatic_scroll_to_retained_pose(self, viewport_id, new_offset, moved, no_structural_mutation) }
        #[inline(always)]
        #[doc(hidden)] pub fn route_touch_scroll_to_retained_pose(&mut self, viewport_id: NodeId, before_offset: Option<(f64, f64)>) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::route_touch_scroll_to_retained_pose(self, viewport_id, before_offset) }
        #[inline(always)]
        #[doc(hidden)] pub fn route_wheel_notch_to_retained_pose(&mut self, viewport_id: NodeId, aim_y: f64, moved: bool) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::route_wheel_notch_to_retained_pose(self, viewport_id, aim_y, moved) }
        #[inline(always)]
        #[doc(hidden)] pub fn route_wheel_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, residual_delta: Vec2, moved: bool) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::route_wheel_to_retained_pose(self, viewport_id, new_offset, residual_delta, moved) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_pose_only(&mut self, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only(self, target_size_px, atlas_epoch, binding_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_pose_only_with_coast(&mut self, dt_s: f64, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only_with_coast(self, dt_s, target_size_px, atlas_epoch, binding_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_pose_only_with_driver(&mut self, app: &mut dyn AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only_with_driver(self, app, target_size_px, atlas_epoch, binding_epoch) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retained_present_after_motion(&mut self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::step_retained_present_after_motion(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_presented_scroll_chrome_for_input(&mut self) { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::sync_presented_scroll_chrome_for_input(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn sync_retained_present_for_upload(&mut self) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::sync_retained_present_for_upload(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn verify_armed_virtual_window_live(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::verify_armed_virtual_window_live(self, armed, candidate_scroll) }
        #[inline(always)]
        #[doc(hidden)] pub fn verify_armed_virtual_window_live_for_slide(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason> { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::verify_armed_virtual_window_live_for_slide(self, armed, candidate_scroll) }
        #[inline(always)]
        #[doc(hidden)] pub fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool { <Self as crate::runtime::paint::retained::latch::PaintRetainedLatchCoreExt>::viewport_allows_pose_only_scroll(self, viewport_id) }
        #[inline(always)]
        #[doc(hidden)] pub fn ensure_present_bridge(&mut self, prefer_threaded: bool) -> &mut PresentBridge { <Self as crate::runtime::paint::retained::PaintRetainedCoreExt>::ensure_present_bridge(self, prefer_threaded) }
        #[inline(always)]
        #[doc(hidden)] pub fn auto_pose_viewport(&self) -> Option<rune_motion::NodeId> { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::auto_pose_viewport(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn lazy_pose_arm_viewport(&self) -> Option<rune_motion::NodeId> { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::lazy_pose_arm_viewport(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_chrome_memo_key(&self, id: RetainedLayerId, key: u64) { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::record_chrome_memo_key(self, id, key) }
        #[inline(always)]
        #[doc(hidden)] pub fn record_close_ineligible_memo(&mut self, id: RetainedLayerId, scroll_offset: [f32; 2], half_span: [f32; 2], traits: LayerTraits, reason: FallbackReason) { <Self as crate::runtime::paint::retained::passthrough::PaintRetainedPassthroughCoreExt>::record_close_ineligible_memo(self, id, scroll_offset, half_span, traits, reason) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_active_retained_layers(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_active_retained_layers(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_busy_retained_layers(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_busy_retained_layers(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_pending_present_confirmations(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_pending_present_confirmations(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn has_uncomposited_retained_frame(&self) -> bool { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::has_uncomposited_retained_frame(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn invalidate_pose_for_programmatic_scroll(&mut self) { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::invalidate_pose_for_programmatic_scroll(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn last_composited_present_frame_id(&self) -> Option<crate::present::FrameId> { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::last_composited_present_frame_id(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn present_pose_telemetry(&self) -> PoseTelemetry { <Self as crate::runtime::paint::retained::pose::PaintRetainedPoseCoreExt>::present_pose_telemetry(self) }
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
        #[doc(hidden)] pub fn sync_scroll_observers_before_build(&mut self, app: &mut dyn crate::runtime::AppDriver, completions_queued: bool, observer_snaps: bool, sources: &mut u16, waits: &mut Option<f64>, animating: &mut bool) -> bool { <Self as crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::sync_scroll_observers_before_build(self, app, completions_queued, observer_snaps, sources, waits, animating) }
        #[inline(always)]
        #[doc(hidden)] pub fn try_slide_armed_visible_rows_for_pose(&mut self, app: &mut dyn crate::runtime::AppDriver) -> Result<(), (PoseRejectReason, bool)> { <Self as crate::runtime::paint::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::try_slide_armed_visible_rows_for_pose(self, app) }
        #[inline(always)]
        #[doc(hidden)] pub fn web_images(&self) -> &[WebImageDraw] { <Self as crate::runtime::paint::web_image::PaintWebImageCoreExt>::web_images(self) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn frame_meta(&self, why: u16, script_step: Option<String>) -> FrameMeta { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::frame_meta(self, why, script_step) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn motion_probes(&self) -> HashMap<(String, bool), NodeMotionProbe> { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::motion_probes(self) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn paints(&self) -> HashMap<(String, bool), Paint> { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::paints(self) }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        #[inline(always)]
        #[doc(hidden)] pub fn rich_scroll_samples(&self) -> Vec<ScrollSample> { <Self as crate::runtime::paint_probe::PaintProbeCoreExt>::rich_scroll_samples(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn evict_offscreen_text(&mut self, viewports: f32, budget: std::time::Duration) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::evict_offscreen_text(self, viewports, budget) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text(&mut self) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text_near(&mut self) { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near(self) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text_near_for(&mut self, action: &crate::runtime::input::action::Action) { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near_for(self, action) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text_near_node(&mut self, target: usize) { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near_node(self, target) }
        #[inline(always)]
        #[doc(hidden)] pub fn fill_text_within(&mut self, budget: std::time::Duration, reach: Option<f32>, scope: crate::runtime::text_fill::TextFillScope) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_within(self, budget, reach, scope) }
        #[inline(always)]
        #[doc(hidden)] pub fn step_retired_text(&mut self, quiet_skip: bool) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::step_retired_text(self, quiet_skip) }
        #[inline(always)]
        #[doc(hidden)] pub fn text_fill_due(&self) -> bool { <Self as crate::runtime::text_fill::PaintTextFillCoreExt>::text_fill_due(self) }
    }

    impl crate::runtime::paint::state::PaintState {
        #[inline(always)] #[doc(hidden)] pub fn rest(&mut self, live_nodes: usize, live_inst: usize, live_hits: [usize; 5], live_marks: usize, live_sticky_frames: usize, idle_rest: bool, tree: &crate::runtime::types::TreeState) { <Self as super::caches::PaintStateCachesExt>::rest(self, live_nodes, live_inst, live_hits, live_marks, live_sticky_frames, idle_rest, tree) }
        #[inline(always)] #[doc(hidden)] pub fn clear_isolated_caches(&mut self) { <Self as super::caches::PaintStateCachesExt>::clear_isolated_caches(self) }
        #[inline(always)] #[doc(hidden)] pub fn keep_check_mismatches(&self) -> usize { <Self as super::caches::PaintStateCachesExt>::keep_check_mismatches(self) }
        #[inline(always)] #[doc(hidden)] pub fn reset_keep_frame_counts(&mut self) { <Self as super::caches::PaintStateCachesExt>::reset_keep_frame_counts(self) }
        #[inline(always)] #[doc(hidden)] pub fn keep_frame_counts(&self) -> (u32, u32) { <Self as super::caches::PaintStateCachesExt>::keep_frame_counts(self) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn keep_last_kept(&self) -> usize { <Self as super::caches::PaintStateCachesExt>::keep_last_kept(self) }
        #[inline(always)] #[doc(hidden)] pub fn set_paint_keep_copies(&mut self, copies: bool) { <Self as super::caches::PaintStateCachesExt>::set_paint_keep_copies(self, copies) }
        #[inline(always)] #[doc(hidden)] pub fn set_paint_keep_strict(&mut self, strict: bool) { <Self as super::caches::PaintStateCachesExt>::set_paint_keep_strict(self, strict) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn keep_mut(&mut self) -> &mut super::keep::PaintKeep { <Self as super::caches::PaintStateCachesExt>::keep_mut(self) }
        #[inline(always)] #[doc(hidden)] pub fn scale_settling(&self) -> bool { <Self as super::caches::PaintStateCachesExt>::scale_settling(self) }
        #[inline(always)] #[doc(hidden)] pub fn prune_static_scales(&mut self, scene: &rune_motion::Scene) { <Self as super::caches::PaintStateCachesExt>::prune_static_scales(self, scene) }
        #[inline(always)] #[doc(hidden)] pub fn record_static_scale_target(&mut self, id: NodeId, target: f32) { <Self as super::caches::PaintStateCachesExt>::record_static_scale_target(self, id, target) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn tracks_static_scale(&self, id: NodeId) -> bool { <Self as super::caches::PaintStateCachesExt>::tracks_static_scale(self, id) }
        #[inline(always)] #[doc(hidden)] pub fn prune_caches(&mut self, has_cache: bool, scene: &rune_motion::Scene, resident_caches: &mut std::collections::HashMap<u64, u64>) { <Self as super::caches::PaintStateCachesExt>::prune_caches(self, has_cache, scene, resident_caches) }
        #[inline(always)] #[doc(hidden)] pub fn begin_frame(&mut self) { <Self as super::caches::PaintStateCachesExt>::begin_frame(self) }
        #[inline(always)] #[doc(hidden)] pub fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) { <Self as super::caches::PaintStateCachesExt>::record_moved(self, ids) }
        #[inline(always)] #[doc(hidden)] pub fn note_cycle_other_deadline(&mut self) { <Self as super::caches::PaintStateCachesExt>::note_cycle_other_deadline(self) }
        #[inline(always)] #[doc(hidden)] pub fn take_cycle_check_clock(&mut self) -> Option<f64> { <Self as super::caches::PaintStateCachesExt>::take_cycle_check_clock(self) }
        #[inline(always)] #[doc(hidden)] pub fn take_cycle_check_t(&mut self) -> Option<f64> { <Self as super::caches::PaintStateCachesExt>::take_cycle_check_t(self) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn text_quad_count(&self) -> usize { <Self as super::caches::PaintStateCachesExt>::text_quad_count(self) }
        #[inline(always)] #[doc(hidden)] pub fn copy_kept_drawn_scale(&mut self, i: usize, o: usize, len: usize) { <Self as super::caches::PaintStateCachesExt>::copy_kept_drawn_scale(self, i, o, len) }
        #[inline(always)] #[doc(hidden)] pub fn fast(&self) -> Option<&super::content::shape_patch::PaintFastState> { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast(self) }
        #[inline(always)] #[doc(hidden)] pub fn fast_mut(&mut self) -> Option<&mut super::content::shape_patch::PaintFastState> { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast_mut(self) }
        #[inline(always)] #[doc(hidden)] pub fn fast_or_insert(&mut self) -> &mut super::content::shape_patch::PaintFastState { <Self as super::content::shape_patch::PaintStateShapePatchExt>::fast_or_insert(self) }
        #[inline(always)] #[doc(hidden)] pub fn scratch_retained_bytes(&self) -> usize { <Self as super::paint_ext::PaintStateReclipRestExt>::scratch_retained_bytes(self) }
        #[inline(always)] #[doc(hidden)] pub fn release_hidden(&mut self) { <Self as super::paint_ext::PaintStateReclipRestExt>::release_hidden(self) }
        #[inline(always)] #[doc(hidden)] pub fn draw_text_flights(&mut self, flights: &mut Vec<crate::flight::TextFlight>, nodes: &[Node], tables: &crate::runtime::types::NodeTables, scene: &rune_motion::Scene, text: &mut crate::text::TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool { <Self as super::text_flights::PaintStateTextFlightsExt>::draw_text_flights(self, flights, nodes, tables, scene, text, images, instances, s, now, reduced, viewport) }
        #[inline(always)] #[doc(hidden)] pub fn paint_grid(&mut self, node: NodeId, flow: crate::el::Flow, s: f32, g: &crate::el::grid::Grid, r: [f32; 4], r_exact: [f32; 4], clip: [f32; 4], fade: [f32; 4], o: f32, glyph_count: &mut usize, text: &mut crate::text::TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>) { <Self as super::grid::PaintStateGridExt>::paint_grid(self, node, flow, s, g, r, r_exact, clip, fade, o, glyph_count, text, images, instances) }
        #[inline(always)] #[doc(hidden)] pub fn has_presenter(&self) -> bool { <Self as super::retained::latch::PaintStateRetainedLatchExt>::has_presenter(self) }
        #[inline(always)] #[doc(hidden)] pub fn has_active_retained_layers(&self) -> bool { <Self as super::retained::latch::PaintStateRetainedLatchExt>::has_active_retained_layers(self) }
        #[inline(always)] #[doc(hidden)] pub fn has_untracked_recomposite_effects(&self) -> bool { <Self as super::retained::fallback::PaintStateRetainedFallbackExt>::has_untracked_recomposite_effects(self) }
        #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn is_snapshot(&self) -> bool { <Self as super::build::snapshot::PaintStateBuildSnapshotExt>::is_snapshot(self) }
        #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn is_snapshot(&self) -> bool { <Self as super::build::snapshot::stub::PaintStateBuildSnapshotStubExt>::is_snapshot(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready(&self) -> bool { <Self as super::keep::scan::PaintStateKeepScanExt>::idle_paint_state_ready(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready_ignoring_moved(&self) -> bool { <Self as super::keep::scan::PaintStateKeepScanExt>::idle_paint_state_ready_ignoring_moved(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn material_flags_bits(&self) -> u8 { <Self as super::keep::scan::PaintStateKeepScanExt>::material_flags_bits(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn keep_off_once(&self) -> bool { <Self as super::keep::scan::PaintStateKeepScanExt>::keep_off_once(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn advance_keep_frame(&mut self) { <Self as super::keep::scan::PaintStateKeepScanExt>::advance_keep_frame(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn record_idle_skip_hits(&mut self, node_count: usize) { <Self as super::keep::scan::PaintStateKeepScanExt>::record_idle_skip_hits(self, node_count) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { <Self as super::keep::scan::PaintStateKeepScanExt>::native_views(self) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn push_native_view(&mut self, draw: NativeViewDraw) { <Self as super::keep::scan::PaintStateKeepScanExt>::push_native_view(self, draw) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool { <Self as super::keep::scan::PaintStateKeepScanExt>::note_unresolved_anchor(self, path, key) }
        #[cfg(any(test, feature = "test-helpers"))]
        #[inline(always)] #[doc(hidden)] pub fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw) { <Self as super::keep::scan::PaintStateKeepScanExt>::push_element_shader_for_test(self, draw) }
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        #[inline(always)] #[doc(hidden)] pub fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> { <Self as super::keep::slide::PaintStateSlideExt>::slide_counter_parent(nodes, motion, i) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready(&self) -> bool { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::idle_paint_state_ready(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready_ignoring_moved(&self) -> bool { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::idle_paint_state_ready_ignoring_moved(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn material_flags_bits(&self) -> u8 { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::material_flags_bits(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn keep_off_once(&self) -> bool { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::keep_off_once(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn advance_keep_frame(&mut self) { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::advance_keep_frame(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn record_idle_skip_hits(&mut self, node_count: usize) { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::record_idle_skip_hits(self, node_count) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::native_views(self) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn push_native_view(&mut self, draw: NativeViewDraw) { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::push_native_view(self, draw) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::note_unresolved_anchor(self, path, key) }
        #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
        #[inline(always)] #[doc(hidden)] pub fn slide_counter_parent(nodes: &[Node], motion: &crate::runtime::tracks::MotionState, i: usize) -> Option<usize> { <Self as super::keep::runtime::PaintStateKeepStubRuntimeExt>::slide_counter_parent(nodes, motion, i) }
    }
}
