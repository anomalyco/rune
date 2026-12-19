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
use super::latch::{FULL_POSE_STATE, used};
use super::{CapturedLayer, OpenRetainedCapture};
use crate::composite::CompositeShifts;
use crate::content::{LayerContentKey, RetainedLayerContent, RetainedTargetBinding};
use crate::frame::PresentedFrame;
use crate::geom::PresentRect;
use crate::patch::{PatchApplyError, PropertyUpdate, ScenePatch};
use crate::pose::{
    ArmedPoseLayer, PoseFastPathEffect, PoseFastPathState, PosePlan, PoseRejectReason, PoseSubmit,
};
use crate::types::{
    FallbackReason, FrameId, RetainedLayerId, SceneGeneration, TargetGeneration, TargetId,
};

mod host_pose;
pub use host_pose::{ArmAttemptEvent, ArmAttemptState, step_arm_attempt};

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
    pub fn has_pose_diverged_baseline(&self) -> bool {
        used()
    }

    #[inline]
    pub fn clear_pose_diverged_baseline(&mut self, _submitted_len: usize) {}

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

    #[inline]
    pub fn pose_state(&self) -> &PoseFastPathState {
        &FULL_POSE_STATE
    }

    #[inline]
    pub fn slide_armed_visible_rows(&mut self, _first_vis: usize, _end_vis: usize) -> bool {
        used()
    }

    #[inline]
    pub fn slide_armed_visible_rows_at(
        &mut self,
        _first_vis: usize,
        _end_vis: usize,
        _raw_list_offset: f64,
        _snapped_list_offset: f64,
    ) -> bool {
        used()
    }

    #[inline]
    pub fn can_take_pose_only_frame(&self) -> bool {
        used()
    }

    #[inline]
    pub fn commit_armed_pose(&mut self, _armed: ArmedPoseLayer) -> PoseFastPathEffect {
        PoseFastPathEffect::None
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn try_begin_pose_frame(
        &mut self,
        _now_s: f64,
        _viewport: PresentRect,
        _dpi_scale: f32,
        _target_size_px: [u32; 2],
        _atlas_epoch: u64,
        _binding_epoch: u64,
        _overlay_hits: &mut Vec<[f32; 4]>,
    ) -> Result<PosePlan, PoseRejectReason> {
        Err(PoseRejectReason::NoArmedLayer)
    }

    #[inline]
    pub fn note_pose_submit_succeeded(&mut self, _encoded_frame_id: FrameId) {}

    #[inline]
    pub fn note_pose_submit_succeeded_with_stats(
        &mut self,
        _encoded_frame_id: FrameId,
        _submit: PoseSubmit,
    ) {
    }

    #[inline]
    pub fn note_pose_submit_failed(
        &mut self,
        _encoded_frame_id: FrameId,
        _reason: PoseRejectReason,
    ) {
    }

    #[inline]
    pub fn invalidate_pose(
        &mut self,
        _reason: PoseRejectReason,
        _authoritative_offset: Option<Vec2>,
        _residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        PoseFastPathEffect::None
    }

    #[inline]
    pub fn invalidate_pose_transient_wake(
        &mut self,
        _reason: PoseRejectReason,
        _authoritative_offset: Option<Vec2>,
        _residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        PoseFastPathEffect::None
    }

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

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn note_lease_frame_presented(&mut self, _frame_id: FrameId, _translation: Vec2) {}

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
}
