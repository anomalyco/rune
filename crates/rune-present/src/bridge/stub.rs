//! Inert no-op [`PresentBridge`] stub compiled when `retained-layers` is disabled outside
//! `cfg(test)`.
//!
//! Keeps every public `bridge` type, field, constant, and method signature intact so downstream
//! crates (`rune`, `rune-render`, `rune-el`) compile unchanged while omitting the retained-layer
//! capture, diff/commit, recycle-pool, composition-splice, host-feedback, and GPU pose bodies.

use std::sync::Arc;

use rune_core::time::Instant;
use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;

#[cfg(not(target_arch = "wasm32"))]
use super::BridgeFrameHook;
use super::latch::used;
use super::{CapturedLayer, FallbackPose, OpenRetainedCapture, SelectedTargets};
use crate::composite::CompositeShifts;
use crate::content::{
    LayerContentKey, RetainedLayerContent, RetainedLayerSpec, RetainedTargetBinding,
};
use crate::feedback::PresenterFeedback;
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::geom::PresentRect;
use crate::patch::{PatchApplyError, PropertyUpdate, ScenePatch};
use crate::query::{HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust};
use crate::timing::encoded::FrameEncoded;
use crate::timing::presented::{FramePresented, PresentedOutcome};
use crate::types::{
    FallbackReason, FrameId, ResourceFence, RetainedLayerId, SceneGeneration, TargetGeneration,
    TargetId,
};

/// Inert [`PresentBridge`] stub retaining only the public fields inspected by downstream crates.
///
/// Always behaves as an unlatched empty bridge (`super::latch::used() == false`) with zero
/// background threads, zero presenter executors, and zero heap allocations on construction.
pub struct PresentBridge {
    epoch: Instant,
    pub open_capture: Option<OpenRetainedCapture>,
    pub fallback_fresh_ids: Vec<(RetainedLayerId, FallbackReason)>,
    pub retry_fallback_build: bool,
    pub open_fallback_baked: Option<(usize, bool, Vec2, bool)>,
    pub frame_captures: Vec<CapturedLayer>,
    pub drained_z_slots: Vec<usize>,
    pub chrome_paint_spans: Vec<(NodeId, u32, u32, bool)>,
    pub contents: Vec<RetainedLayerContent>,
    pub base_instances: Vec<Instance>,
    pub base_marks: Option<Vec<u32>>,
    pub base_overlay_hits: Vec<[f32; 4]>,
    pub base_surface_offsets: Vec<u32>,
    pub base_shader_offsets: Vec<u32>,
    pub base_mask_offsets: Vec<u32>,
    pub shifts: CompositeShifts,
}

impl PresentBridge {
    #[inline]
    fn empty(epoch: Instant) -> Self {
        Self {
            epoch,
            open_capture: None,
            fallback_fresh_ids: Vec::new(),
            retry_fallback_build: false,
            open_fallback_baked: None,
            frame_captures: Vec::new(),
            drained_z_slots: Vec::new(),
            chrome_paint_spans: Vec::new(),
            contents: Vec::new(),
            base_instances: Vec::new(),
            base_marks: None,
            base_overlay_hits: Vec::new(),
            base_surface_offsets: Vec::new(),
            base_shader_offsets: Vec::new(),
            base_mask_offsets: Vec::new(),
            shifts: CompositeShifts::default(),
        }
    }

    // --- latch.rs ---

    #[inline]
    pub fn new(
        _viewport: PresentRect,
        _dpi_scale: f32,
        _virtual_clock: bool,
        _prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        Self::empty(epoch)
    }

    #[doc(hidden)]
    #[inline]
    pub fn new_latched(
        _viewport: PresentRect,
        _dpi_scale: f32,
        _virtual_clock: bool,
        _prefer_threaded: bool,
        epoch: Instant,
    ) -> Self {
        Self::empty(epoch)
    }

    #[inline]
    pub fn has_busy_layers(&self) -> bool {
        used()
    }

    #[inline]
    pub fn has_upload_prefix_blocker(&self) -> bool {
        used()
    }

    #[inline]
    pub fn has_captured_id(&self, _id: RetainedLayerId) -> bool {
        used()
    }

    #[inline]
    pub fn has_pending_confirmations(&self) -> bool {
        used()
    }

    #[inline]
    pub fn max_pending_drawable_seq(&self) -> Option<u64> {
        None
    }

    #[inline]
    pub fn has_independent_present_layer(&self) -> bool {
        used()
    }

    #[inline]
    pub fn single_layer_wants_independent_present(&self) -> bool {
        used()
    }

    #[cfg(target_os = "windows")]
    #[inline]
    pub fn extend_waiting_drawables(&self, _out: &mut Vec<u64>) {}

    #[inline]
    pub fn has_uncomposited_frame(&self) -> bool {
        used()
    }

    #[inline]
    pub fn begin_paint(
        &mut self,
        _instances: &mut Vec<Instance>,
        _marks: &mut Vec<u32>,
        _overlay_hits: &mut Vec<[f32; 4]>,
    ) {
    }

    #[inline]
    pub fn reset_retry_pass(&mut self) {}

    #[inline]
    pub fn clear_base_stream(&mut self) {}

    // --- mod.rs ---

    #[doc(hidden)]
    #[inline]
    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    #[inline]
    pub fn scene_gen(&self) -> SceneGeneration {
        SceneGeneration(0)
    }

    #[inline]
    pub fn secs_for_instant(&self, _at: Instant) -> f64 {
        0.0
    }

    #[inline]
    pub fn has_active_layers(&self) -> bool {
        used()
    }

    #[inline]
    pub fn pending_present_count(&self) -> usize {
        0
    }

    #[inline]
    pub fn set_host_supports_present_feedback(&mut self, _supported: bool) {}

    #[inline]
    pub fn uses_confirmed_only_hits(&self) -> bool {
        used()
    }

    #[inline]
    pub fn clear_pending_confirmations(&mut self) {}

    #[inline]
    pub fn pinned_glyph_pages(&self) -> u32 {
        0
    }

    #[inline]
    pub fn drained_after(&self, _layer_start: usize) -> bool {
        used()
    }

    #[inline]
    pub fn has_base_stream(&self) -> bool {
        used()
    }

    #[inline]
    pub fn invalidate_base_fingerprint(&mut self) {}

    #[inline]
    pub fn take_built_this_frame(&mut self) -> bool {
        used()
    }

    // --- base_sync.rs ---

    #[inline]
    pub fn is_manual_active(&self) -> bool {
        used()
    }

    #[inline]
    pub fn eligible_capture_count(&self) -> usize {
        0
    }

    #[inline]
    pub fn composited_offset_for_capture(&self, base_index: usize, _retained_slot: usize) -> usize {
        base_index
    }

    #[inline]
    pub fn sync_base_instances_from_composited(
        &mut self,
        _composited: &[Instance],
        _patched: &[u32],
    ) -> bool {
        true
    }

    #[inline]
    pub fn splice_base_instances(
        &mut self,
        _base_start: usize,
        _base_end: usize,
        _new_slice: &[Instance],
        _mark: Option<u32>,
    ) {
    }

    #[inline]
    pub fn insert_base_instances_at_capture(
        &mut self,
        _base_at: usize,
        _retained_slot: usize,
        _new_slice: &[Instance],
        _mark: Option<u32>,
    ) {
    }

    #[inline]
    pub fn remap_saved_instances(
        &mut self,
        _needs_remap: impl FnMut(&[Instance]) -> bool,
        _remap: impl FnMut(&mut [Instance]) -> bool,
    ) -> bool {
        used()
    }

    // --- commit.rs ---

    #[inline]
    pub fn prev_content(&self, _id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        None
    }

    #[inline]
    pub fn refresh_glyph_pages(&mut self) {}

    #[inline]
    pub fn alloc_content_key(&mut self) -> LayerContentKey {
        LayerContentKey(0)
    }

    #[inline]
    pub fn target_generation_for(&mut self, _id: TargetId) -> TargetGeneration {
        TargetGeneration(0)
    }

    #[inline]
    pub fn commit_captures(
        &mut self,
        _viewport: PresentRect,
        _dpi_scale: f32,
        _now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn send_property(
        &mut self,
        _update: PropertyUpdate,
        _now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn apply_external_patch(
        &mut self,
        _patch: ScenePatch,
        _now_s: f64,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        Err(PatchApplyError::Stopped)
    }

    #[inline]
    pub fn sample_or_latest(&mut self, _now_s: f64) -> Option<Arc<PresentedFrame>> {
        None
    }

    // --- executor.rs ---

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn threaded_spawn_count(&self) -> u64 {
        0
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn shutdown_worker_for_test(&mut self) {}

    #[inline]
    pub fn is_threaded(&self) -> bool {
        used()
    }

    #[inline]
    pub fn worker_wakeups(&self) -> u64 {
        0
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        used()
    }

    #[inline]
    pub fn next_wake_deadline(&self) -> Option<Instant> {
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn attach_host_waker(&mut self, _waker: &rune_core::Waker) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn clear_wake_pending(&self) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn set_frame_hook(&mut self, _hook: Option<BridgeFrameHook>) {}

    #[inline]
    pub fn set_refresh_hz(&mut self, _hz: f64) {}

    #[inline]
    pub fn sync_surface_swap_gen(&mut self, _swap_gen: u64) {}

    #[inline]
    pub fn notify_surface_changed(&mut self) {}

    #[inline]
    pub fn notify_device_lost(&mut self) {}

    // --- pool.rs ---

    #[inline]
    pub fn take_pooled_instance_arc(&mut self, _min_cap: usize) -> Arc<Vec<Instance>> {
        Arc::new(Vec::new())
    }

    #[inline]
    pub fn take_pooled_mark_arc(&mut self, _min_cap: usize) -> Arc<Vec<u32>> {
        Arc::new(Vec::new())
    }

    #[inline]
    pub fn take_pooled_targets(&mut self, _min_cap: usize) -> Vec<RetainedTargetBinding> {
        Vec::new()
    }

    #[inline]
    pub fn take_pooled_wheel_targets(&mut self, _min_cap: usize) -> Vec<(NodeId, PresentRect)> {
        Vec::new()
    }

    #[inline]
    pub fn take_pooled_help_targets(
        &mut self,
        _min_cap: usize,
    ) -> Vec<(NodeId, PresentRect, usize, Option<usize>)> {
        Vec::new()
    }

    #[inline]
    pub fn take_pooled_overlay_local_rects(&mut self, _min_cap: usize) -> Vec<PresentRect> {
        Vec::new()
    }

    #[inline]
    pub fn take_pooled_overlay_occluders(&mut self) -> Vec<PresentRect> {
        Vec::new()
    }

    #[doc(hidden)]
    #[inline]
    pub fn pooled_instance_arc_count(&self) -> usize {
        0
    }

    // --- host_hit.rs ---

    #[inline]
    pub fn fallback_pose_for(&self, _spec: &RetainedLayerSpec) -> FallbackPose {
        FallbackPose {
            translation: Vec2::ZERO,
            opacity: 1.0,
            scroll_delta: Vec2::ZERO,
            force_isolated: false,
            has_active_motion: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn save_base_and_composite(
        &mut self,
        _frame: &PresentedFrame,
        _instances: &mut Vec<Instance>,
        _marks: &mut Vec<u32>,
        _overlay_hits: &mut Vec<[f32; 4]>,
        _track_marks: bool,
        _surface_offsets: impl Iterator<Item = u32>,
        _shader_offsets: impl Iterator<Item = u32>,
        _mask_offsets: impl Iterator<Item = u32>,
    ) {
    }

    #[inline]
    pub fn recomposite_from_base(
        &mut self,
        _frame: &PresentedFrame,
        _instances: &mut Vec<Instance>,
        _marks: &mut Vec<u32>,
        _overlay_hits: &mut Vec<[f32; 4]>,
        _track_marks: bool,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn last_composited_frame_id(&self) -> Option<FrameId> {
        None
    }

    #[inline]
    pub fn effective_hit_query(&self, query: &HitQuery) -> HitQuery {
        *query
    }

    #[inline]
    pub fn select_frame_for_query(
        &self,
        _query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
        Err(HitRejectReason::NoPresentedFrame)
    }

    #[inline]
    pub fn is_occluded_by_overlay(&self, _id: RetainedLayerId, _point: Vec2) -> bool {
        used()
    }

    #[inline]
    pub fn hit_test_presented(&self, _query: &HitQuery) -> HitOutcome {
        HitOutcome::Rejected(HitRejectReason::NoPresentedFrame)
    }

    #[inline]
    pub fn content_for(&self, _id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        None
    }

    #[inline]
    pub fn content_for_node(&self, _node_id: NodeId) -> Option<&RetainedLayerContent> {
        None
    }

    #[inline]
    pub fn presented_content_pose(
        &self,
        _content: &RetainedLayerContent,
        _event_time_s: f64,
    ) -> Option<(Vec2, Vec2, [f32; 4])> {
        None
    }

    #[inline]
    pub fn presented_node_offset(&self, _node_id: NodeId, _event_time_s: f64) -> Option<Vec2> {
        None
    }

    #[inline]
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn frame(&self, _frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        None
    }

    #[inline]
    pub fn frame_status(&self, _frame_id: FrameId) -> Option<FrameStatus> {
        None
    }

    #[inline]
    pub fn frame_timing(&self, _frame_id: FrameId) -> Option<FrameTiming> {
        None
    }

    #[inline]
    pub fn history_evictions(&self) -> u64 {
        0
    }

    #[inline]
    pub fn stats(&self) -> PresentCadenceStats {
        PresentCadenceStats::default()
    }

    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        used()
    }

    #[inline]
    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        Vec::new()
    }

    #[inline]
    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        Vec::new()
    }

    #[inline]
    pub fn drain_released_fences_batch(&mut self, _max_count: usize) -> Vec<ResourceFence> {
        Vec::new()
    }

    // --- host_hit/feedback.rs ---

    #[inline]
    pub fn note_host_frame_encoded(
        &mut self,
        _frame_seq: Option<u64>,
        _drawable_seq: Option<u64>,
        _presents_at: Option<Instant>,
    ) {
    }

    #[inline]
    pub fn note_host_frame_encoded_for_id(
        &mut self,
        _present_frame_id: FrameId,
        _frame_seq: Option<u64>,
        _drawable_seq: Option<u64>,
        _presents_at: Option<Instant>,
    ) {
    }

    #[inline]
    pub fn record_frame_encoded(&mut self, _frame_id: FrameId, _encoded: &FrameEncoded) -> bool {
        used()
    }

    #[inline]
    pub fn record_frame_presented(
        &mut self,
        _frame_id: FrameId,
        _presented: &FramePresented,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn record_frame_presented_by_seq(&mut self, _presented: &FramePresented) -> bool {
        used()
    }

    #[inline]
    pub fn apply_drawable_outcome(
        &mut self,
        _drawable_seq: u64,
        _outcome: PresentedOutcome,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn set_frame_target_present(&mut self, _frame_id: FrameId, _target_present_s: f64) -> bool {
        used()
    }

    #[inline]
    pub fn confirm_presented(&mut self, _frame_id: FrameId, _actual_present_s: f64) -> bool {
        used()
    }

    #[inline]
    pub fn mark_discarded(&mut self, _frame_id: FrameId) -> bool {
        used()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn mark_discarded_range(&mut self, _lo: FrameId, _hi: FrameId, _keep: &[FrameId]) {}

    #[inline]
    pub fn retire_gpu_frame(&mut self, _frame_id: FrameId) {}

    // --- host_hit/teardown.rs ---

    #[inline]
    pub fn trim_unused(&mut self) {}

    #[inline]
    pub fn rest(&mut self, _idle_rest: bool) -> bool {
        used()
    }

    #[inline]
    pub fn shutdown(&mut self) {}

    #[doc(hidden)]
    #[inline]
    pub fn gen_table_lens(&self) -> (usize, usize) {
        (0, 0)
    }

    #[inline]
    pub fn approx_heap_bytes(&self) -> usize {
        0
    }

    #[inline]
    pub fn wall_now_s(&self) -> f64 {
        0.0
    }
}
