//! `#[inline]` latch-guarded entry points for `runtime::paint::retained`.
//!
//! When `rune_core::render_used::retained_layer_used()` is `false` (no `El::retained_layer`,
//! active virtual list eligible for auto-pose, imperative `Runtime::present_send_property` /
//! `Runtime::present_apply_patch` call, or direct `Renderer::{arm_pose_ui, stage_pose_op,
//! arm_and_draw_pose}` call has occurred), LTO
//! folds each guard to its empty/no-op fast path and dead-strips the `#[cold] #[inline(never)]`
//! `*_impl` bodies, `PresentBridge` construction/commit/composition, and `PoseGpuState` encoding
//! without feature flags.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use std::sync::atomic::Ordering;

use rune_motion::{NodeId, Vec2};

use super::keep::{BASE_CAPTURE_SLOT, RetainedKeepState};
use super::{BakedRetainedFallback, RetainedOpenArgs};
use crate::present::{ArmedPoseLayer, FrameId, PosePlan, PoseRejectReason, PresentBridge};
use crate::runtime::paint::content::TextLeaf;
use crate::runtime::paint::inh::{Inh, InhCold};
use crate::runtime::paint::keep::PaintRec;
use crate::runtime::paint::state::PaintState;
use crate::runtime::{AppDriver, RuntimeCore};

#[inline(always)]
pub(super) fn used() -> bool {
    PresentBridge::ENABLED && rune_core::render_used::retained_layer_used()
}

/// Latches `RETAINED_LAYER` when `PresentBridge::ENABLED` and an active `El::virtual_rows` /
/// `El::virtual_grid` / `El::virtualize` list can lazily promote a vertical scrollport onto the
/// implicit auto-pose path without an explicit `El::retained_layer`.
///
/// Only checks `PresentBridge::ENABLED` and `USED_VIRTUAL` (never `RETAINED_LAYER`), so binaries
/// without retained layers or virtual lists fold the branch to `false` first and discard the
/// `mark_retained_layer()` store before folding `RETAINED_LAYER` to `false`.
#[inline(always)]
fn latch_if_virtual_active(rt: &RuntimeCore) {
    if PresentBridge::ENABLED
        && crate::el::used::USED_VIRTUAL.load(Ordering::Relaxed)
        && !rt.commit.virtuals.is_empty()
        && !crate::runtime::paint::spatial::spatial_nodes_enabled()
    {
        rune_core::render_used::mark_retained_layer();
    }
}

impl PaintStateRetainedLatchExt for PaintState {
    /// Returns `true` when the lazy independent presentation bridge has been allocated.
    #[inline]
    fn has_presenter(&self) -> bool {
        used() && self.present.is_some()
    }

    /// Returns `true` while any eligible retained layer (or manual patch session) is live.
    #[inline]
    fn has_active_retained_layers(&self) -> bool {
        used()
            && self
                .present
                .as_deref()
                .is_some_and(PresentBridge::has_active_layers)
    }

    /// Returns `true` while retained presentation is animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    fn has_busy_retained_layers(&self) -> bool {
        used()
            && self
                .present
                .as_deref()
                .is_some_and(PresentBridge::has_busy_layers)
    }

    /// Returns `true` when the presenter bridge is manually driven outside `El::retained_layer`.
    #[inline]
    fn has_manual_retained_layers(&self) -> bool {
        used()
            && self
                .present
                .as_deref()
                .is_some_and(PresentBridge::is_manual_active)
    }

    /// Eligible retained layers already captured during the current `build()`.
    #[inline]
    fn eligible_retained_capture_count(&self) -> usize {
        if !used() {
            return 0;
        }
        self.present
            .as_deref()
            .map_or(0, PresentBridge::eligible_capture_count)
    }

    /// Returns `true` while `build()` is currently painting inside an active retained capture.
    #[inline]
    fn is_capturing_retained(&self) -> bool {
        used()
            && self
                .present
                .as_deref()
                .and_then(|p| p.open_capture.as_ref())
                .is_some_and(|c| c.children_active)
    }

    /// Returns `true` when a retained capture slot is open (including fixed-viewport roots before
    /// child capture activates).
    #[inline]
    fn has_open_retained_capture(&self) -> bool {
        used()
            && self
                .present
                .as_deref()
                .is_some_and(|p| p.open_capture.is_some())
    }

    /// Expanded viewport cull rectangle in device pixels while capturing inside an active retained
    /// layer (falling back to `outer_clip_px` once off-screen overscan crosses the instance cap).
    #[inline]
    fn retained_capture_cull_px(&self) -> Option<[f32; 4]> {
        if !used() {
            return None;
        }
        self.present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .filter(|c| c.children_active)
            .map(|c| {
                if c.budget_exceeded {
                    c.outer_clip_px
                } else {
                    c.cull_rect_px
                }
            })
    }

    /// Returns `true` when a retained capture drained instances inside an ancestor layer opened at
    /// `layer_start` during this frame's `build()`.
    #[inline]
    fn retained_drained_after(&self, layer_start: usize) -> bool {
        used()
            && self
                .present
                .as_deref()
                .is_some_and(|p| p.drained_after(layer_start))
    }

    /// Bitmask of glyph atlas pages sampled by live retained layer `Arc<Vec<Instance>>` buffers.
    #[inline]
    fn pinned_retained_glyph_pages(&self) -> u32 {
        if !used() {
            return 0;
        }
        self.present
            .as_deref()
            .map_or(0, PresentBridge::pinned_glyph_pages)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateRetainedLatchExt {
    fn has_presenter(&self) -> bool;
    fn has_active_retained_layers(&self) -> bool;
    fn has_busy_retained_layers(&self) -> bool;
    fn has_manual_retained_layers(&self) -> bool;
    fn eligible_retained_capture_count(&self) -> usize;
    fn is_capturing_retained(&self) -> bool;
    fn has_open_retained_capture(&self) -> bool;
    fn retained_capture_cull_px(&self) -> Option<[f32; 4]>;
    fn retained_drained_after(&self, layer_start: usize) -> bool;
    fn pinned_retained_glyph_pages(&self) -> u32;
}

impl RetainedKeepState {
    /// Swaps current-frame retained keep metadata into `prev_*` at the start of a new paint.
    #[inline]
    #[doc(hidden)] pub fn swap(&mut self) {
        if used() {
            self.swap_impl();
        }
    }

    /// Clears current-frame retained keep buffers before a same-frame retry pass without touching
    /// `prev_*`.
    #[inline]
    #[doc(hidden)] pub fn clear_cur(&mut self) {
        if used() {
            self.clear_cur_impl();
        }
    }

    /// Clears captured descendant `El::drawn_rect_into` bindings at the start of a real paint pass,
    /// retaining allocated capacity for steady-state reuse.
    #[inline]
    #[doc(hidden)] pub fn clear_drawn_rects(&mut self) {
        if used() {
            self.clear_drawn_rects_impl();
        }
    }

    /// Releases excess swap capacity on rest and periodic active trim.
    #[inline]
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool) {
        if used() {
            self.rest_impl(idle_rest);
        }
    }

    /// Approximate Rust heap bytes held by retained keep metadata and raw hit swap buffers.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        if !used() {
            return 0;
        }
        self.retained_bytes_impl()
    }
}

impl PaintRetainedLatchCoreExt for RuntimeCore {
    /// Presenter clock timestamp in seconds matching either the window's monotonic wall epoch or
    /// the deterministic headless virtual clock.
    #[inline]
    fn present_clock_s(&self) -> f64 {
        if !used() || self.wall_start.is_none() {
            return self.clock;
        }
        self.paint
            .present
            .as_deref()
            .map_or(self.clock, PresentBridge::wall_now_s)
    }

    /// Event timestamp in presenter seconds for pointer hit-testing against `PresentedFrame`.
    #[inline]
    fn present_event_time_s(&self) -> f64 {
        if !used() || self.wall_start.is_none() {
            return self.clock;
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return self.clock;
        };
        if let Some(at) = crate::input::time::current() {
            return bridge.secs_for_instant(at);
        }
        bridge.wall_now_s()
    }

    /// Restores the non-retained base instance, mark, and overlay-hit streams before
    /// `PaintKeep::keep_swap()` runs.
    #[inline]
    fn begin_retained_paint(&mut self) {
        latch_if_virtual_active(self);
        if used() {
            self.begin_retained_paint_impl();
        }
    }

    /// Opens capture for node `args.node_index` when it carries `El::retained_layer` or is the
    /// active implicit auto-pose virtual scrollport.
    #[inline]
    fn maybe_open_retained_layer(
        &mut self,
        args: RetainedOpenArgs,
        baked: Option<BakedRetainedFallback>,
        clip: &mut [f32; 4],
        pinh_clip: &mut [f32; 4],
        rounded: &mut Option<([f32; 4], [f32; 4])>,
        visible: &mut bool,
    ) {
        if used() {
            self.maybe_open_retained_layer_impl(args, baked, clip, pinh_clip, rounded, visible);
        }
    }

    /// Closes an enclosing ancestor `Kind::Layer` without folding when a retained child drained
    /// inside it; returns `true` if handled (leaving `folded = false`).
    #[inline]
    fn close_retained_ancestor_layer(&mut self, start: usize) -> bool {
        if !used() || !self.paint.retained_drained_after(start) {
            return false;
        }
        self.instances.push(crate::render::Instance::end_layer());
        if let Some(&mark) = self.marks.get(start) {
            self.marks.push(mark);
        }
        true
    }

    /// Returns `true` when the currently open retained capture is rooted at `node_index`.
    #[inline]
    fn retained_capture_is_node(&self, node_index: usize) -> bool {
        used()
            && self
                .paint
                .present
                .as_deref()
                .and_then(|p| p.open_capture.as_ref())
                .is_some_and(|c| c.node_index == node_index)
    }

    /// Returns `true` when closing layers to `to_parent` exits the currently open retained capture.
    #[inline]
    fn retained_capture_exits(
        &self,
        to_parent: Option<Option<usize>>,
    ) -> bool {
        if !used() {
            return false;
        }
        let Some(cap) = self
            .paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
        else {
            return false;
        };
        let Some(mut parent) = to_parent else {
            return true;
        };
        while let Some(p) = parent {
            if p == cap.node_index {
                return false;
            }
            parent = self.tree.nodes[p].parent();
        }
        true
    }

    /// Layer stack depth recorded when the currently open retained capture began.
    #[inline]
    fn retained_capture_layer_depth(&self) -> usize {
        if !used() {
            return 0;
        }
        self.paint
            .present
            .as_deref()
            .and_then(|p| p.open_capture.as_ref())
            .map_or(0, |c| c.layer_depth)
    }

    /// Finalizes the open retained capture right after its own inner `Kind::Layer` scopes closed
    /// and right before any enclosing ancestor `Kind::Layer` closes.
    #[inline]
    fn close_open_retained_capture(&mut self) {
        if used() {
            self.close_open_retained_capture_impl();
        }
    }

    /// Commits captured retained layers and composites the active `PresentedFrame` into
    /// `self.instances` and `self.hit.overlay_hits`.
    #[inline]
    fn finish_retained_paint(&mut self) {
        if used() {
            self.finish_retained_paint_impl();
        }
    }

    #[inline]
    fn maybe_prepare_retained_fallback_paint(
        &mut self,
        i: usize,
        s: f32,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
    ) -> Option<BakedRetainedFallback> {
        if !used() {
            return None;
        }
        self.maybe_prepare_retained_fallback_paint_impl(i, s, pinh, pcold_buf)
    }

    #[inline]
    fn apply_baked_retained_fallback_scroll(
        &mut self,
        i: usize,
        s: f32,
        dx: &mut f32,
        dy: &mut f32,
        next_rigid: &mut [f32; 2],
        next_cold: &mut InhCold,
    ) -> bool {
        if !used() {
            return false;
        }
        self.apply_baked_retained_fallback_scroll_impl(i, s, dx, dy, next_rigid, next_cold)
    }

    #[inline]
    fn take_retained_fallback_retry(
        &mut self,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> bool {
        if !used() {
            return false;
        }
        self.take_retained_fallback_retry_impl(layers)
    }

    #[inline]
    fn record_captured_text_coverage(&mut self, leaf: &TextLeaf) {
        if used() {
            self.record_captured_text_coverage_impl(leaf);
        }
    }

    #[inline]
    fn sync_presented_scroll_chrome_for_input(&mut self) {
        if used() {
            self.sync_presented_scroll_chrome_for_input_impl();
        }
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn clear_retained_pose_chrome_watch(&mut self) {
        if used() {
            self.clear_retained_pose_chrome_watch_impl();
        }
    }

    #[inline]
    fn reconcile_retired_pose_frame(&mut self) {
        if used() {
            self.reconcile_retired_pose_frame_impl();
        }
    }

    #[inline]
    fn retire_and_reconcile_failed_pose(
        &mut self,
        encoded_frame_id: FrameId,
        reason: PoseRejectReason,
    ) {
        if used() {
            self.retire_and_reconcile_failed_pose_impl(encoded_frame_id, reason);
        }
    }

    #[inline]
    fn retained_scroll_observers_settled(&self) -> bool {
        if !used() {
            return true;
        }
        self.retained_scroll_observers_settled_impl()
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn invalidate_armed_pose_from_host(&mut self, reason: PoseRejectReason) {
        if used() {
            self.invalidate_armed_pose_from_host_impl(reason);
        }
    }

    #[inline]
    fn route_wheel_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        residual_delta: Vec2,
        moved: bool,
    ) -> bool {
        if !used() {
            return false;
        }
        self.paint.deferred_touch_coast_pan = None;
        self.route_wheel_to_retained_pose_checked(viewport_id, new_offset, residual_delta, moved)
            .is_ok()
    }

    #[inline]
    fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason) {
        if used() {
            self.note_wheel_rejected_for_pose_impl(reason);
        }
    }

    #[inline]
    fn route_programmatic_scroll_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        moved: bool,
        no_structural_mutation: bool,
    ) -> bool {
        latch_if_virtual_active(self);
        if !used() {
            return false;
        }
        self.route_programmatic_scroll_to_retained_pose_impl(
            viewport_id,
            new_offset,
            moved,
            no_structural_mutation,
        )
    }

    #[inline]
    fn finish_retained_pose_wheel_burst(&mut self) {
        if used() {
            self.finish_retained_pose_wheel_burst_impl();
        }
    }

    #[inline]
    fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool {
        used() && self.viewport_allows_pose_only_scroll_impl(viewport_id)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.can_pose_only_frame_with_options(false, false)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn can_pose_only_frame_ignoring_poll(&self) -> bool {
        used() && self.can_pose_only_frame_with_options(false, true).is_ok()
    }

    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn can_pose_only_frame_with_touch_coast(&self) -> Result<(), PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.can_pose_only_frame_with_options(true, false)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn step_retained_pose_only(
        &mut self,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.step_retained_pose_only_with_dt(None, target_size_px, atlas_epoch, binding_epoch)
    }

    #[inline]
    fn step_retained_present_after_motion(&mut self) -> bool {
        used() && self.step_retained_present_after_motion_impl()
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn sync_retained_present_for_upload(&mut self) -> bool {
        used() && self.sync_retained_present_for_upload_impl()
    }

    #[inline]
    fn route_touch_scroll_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        before_offset: Option<(f64, f64)>,
    ) -> bool {
        used() && self.route_touch_scroll_to_retained_pose_impl(viewport_id, before_offset)
    }

    #[inline]
    fn request_lazy_pose_arm_for_touch_coast(&mut self, viewport_id: NodeId) {
        if used() {
            self.request_lazy_pose_arm_for_touch_coast_impl(viewport_id);
        }
    }

    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn prepare_deferred_touch_coast_for_pose(&mut self) -> bool {
        used() && self.prepare_deferred_touch_coast_for_pose_impl()
    }

    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn step_retained_pose_only_with_coast(
        &mut self,
        dt_s: f64,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.step_retained_pose_only_with_coast_impl(
            dt_s,
            target_size_px,
            atlas_epoch,
            binding_epoch,
        )
    }

    #[inline]
    fn route_wheel_notch_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        aim_y: f64,
        moved: bool,
    ) -> bool {
        used() && self.route_wheel_notch_to_retained_pose_impl(viewport_id, aim_y, moved)
    }

    #[inline]
    fn request_lazy_pose_arm_for_passthrough_wheel(
        &mut self,
        viewport_id: NodeId,
    ) {
        if used() {
            self.request_lazy_pose_arm_for_passthrough_wheel_impl(viewport_id);
        }
    }

    #[inline]
    fn record_pose_gate_rejection(
        &mut self,
        wheel_only: bool,
        other_input: bool,
        runtime_pose: Result<(), PoseRejectReason>,
        resize_or_moving: bool,
        comp_or_srgb: bool,
    ) {
        if used() {
            self.record_pose_gate_rejection_impl(
                wheel_only,
                other_input,
                runtime_pose,
                resize_or_moving,
                comp_or_srgb,
            );
        }
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn can_pre_poll_for_pose(&self, app_wake_pending: bool) -> bool {
        used() && self.can_pre_poll_for_pose_impl(app_wake_pending)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn pre_poll_for_pose(&mut self, app: &mut dyn AppDriver) -> bool {
        if !used() {
            return true;
        }
        self.pre_poll_for_pose_impl(app)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn step_retained_pose_only_with_driver(
        &mut self,
        app: &mut dyn AppDriver,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.step_retained_pose_only_with_driver_impl(
            app,
            target_size_px,
            atlas_epoch,
            binding_epoch,
        )
    }

    #[inline]
    fn verify_armed_virtual_window_live(
        &self,
        armed: &ArmedPoseLayer,
        candidate_scroll: Option<(f64, f64)>,
    ) -> Result<(), PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.verify_armed_virtual_window_live_inner(armed, candidate_scroll, false)
    }

    #[inline]
    fn verify_armed_virtual_window_live_for_slide(
        &self,
        armed: &ArmedPoseLayer,
        candidate_scroll: Option<(f64, f64)>,
    ) -> Result<(), PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.verify_armed_virtual_window_live_inner(armed, candidate_scroll, true)
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn armed_pose_idle_unchanged(&self) -> bool {
        used() && self.armed_pose_idle_unchanged_impl()
    }

    #[inline]
    fn dirty_images_safe_for_pose_only(&self) -> bool {
        used() && self.dirty_images_safe_for_pose_only_impl()
    }

    #[inline]
    #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_keep_open_state(
        &mut self,
        i: usize,
        keep: bool,
    ) -> (bool, u8) {
        if !used() {
            return (keep, BASE_CAPTURE_SLOT);
        }
        self.retained_keep_open_state_impl(i, keep)
    }

    #[inline]
    #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_unmark_owner_slot(&self, owner: usize) -> u8 {
        if !used() {
            return self.paint.keep.or_init().recs[owner].capture_slot();
        }
        self.retained_unmark_owner_slot_impl(owner)
    }

    #[inline]
    #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_keep_slot_matches(&self, was_slot: u8) -> bool {
        if !used() {
            return was_slot == BASE_CAPTURE_SLOT;
        }
        self.retained_keep_slot_matches_impl(was_slot)
    }

    #[inline]
    #[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn retained_keep_can_copy(
        &self,
        r: PaintRec,
        span: (usize, usize, usize),
        geom: (bool, [f32; 4], [f32; 4], [f32; 2]),
    ) -> bool {
        used() && self.retained_keep_can_copy_impl(r, span, geom)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedLatchCoreExt {
    fn present_clock_s(&self) -> f64;
    fn present_event_time_s(&self) -> f64;
    fn begin_retained_paint(&mut self);
    fn maybe_open_retained_layer(&mut self, args: RetainedOpenArgs, baked: Option<BakedRetainedFallback>, clip: &mut [f32; 4], pinh_clip: &mut [f32; 4], rounded: &mut Option<([f32; 4], [f32; 4])>, visible: &mut bool);
    fn close_retained_ancestor_layer(&mut self, start: usize) -> bool;
    fn retained_capture_is_node(&self, node_index: usize) -> bool;
    fn retained_capture_exits(&self, to_parent: Option<Option<usize>>) -> bool;
    fn retained_capture_layer_depth(&self) -> usize;
    fn close_open_retained_capture(&mut self);
    fn finish_retained_paint(&mut self);
    fn maybe_prepare_retained_fallback_paint(&mut self, i: usize, s: f32, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>) -> Option<BakedRetainedFallback>;
    fn apply_baked_retained_fallback_scroll(&mut self, i: usize, s: f32, dx: &mut f32, dy: &mut f32, next_rigid: &mut [f32; 2], next_cold: &mut InhCold) -> bool;
    fn take_retained_fallback_retry(&mut self, layers: &mut Vec<(usize, usize, usize)>) -> bool;
    fn record_captured_text_coverage(&mut self, leaf: &TextLeaf);
    fn sync_presented_scroll_chrome_for_input(&mut self);
    fn clear_retained_pose_chrome_watch(&mut self);
    fn reconcile_retired_pose_frame(&mut self);
    fn retire_and_reconcile_failed_pose(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason);
    fn retained_scroll_observers_settled(&self) -> bool;
    fn invalidate_armed_pose_from_host(&mut self, reason: PoseRejectReason);
    fn route_wheel_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, residual_delta: Vec2, moved: bool) -> bool;
    fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason);
    fn route_programmatic_scroll_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, moved: bool, no_structural_mutation: bool) -> bool;
    fn finish_retained_pose_wheel_burst(&mut self);
    fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool;
    fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason>;
    fn can_pose_only_frame_ignoring_poll(&self) -> bool;
    fn can_pose_only_frame_with_touch_coast(&self) -> Result<(), PoseRejectReason>;
    fn step_retained_pose_only(&mut self, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn step_retained_present_after_motion(&mut self) -> bool;
    fn sync_retained_present_for_upload(&mut self) -> bool;
    fn route_touch_scroll_to_retained_pose(&mut self, viewport_id: NodeId, before_offset: Option<(f64, f64)>) -> bool;
    fn request_lazy_pose_arm_for_touch_coast(&mut self, viewport_id: NodeId);
    fn prepare_deferred_touch_coast_for_pose(&mut self) -> bool;
    fn step_retained_pose_only_with_coast(&mut self, dt_s: f64, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn route_wheel_notch_to_retained_pose(&mut self, viewport_id: NodeId, aim_y: f64, moved: bool) -> bool;
    fn request_lazy_pose_arm_for_passthrough_wheel(&mut self, viewport_id: NodeId);
    fn record_pose_gate_rejection(&mut self, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool);
    fn can_pre_poll_for_pose(&self, app_wake_pending: bool) -> bool;
    fn pre_poll_for_pose(&mut self, app: &mut dyn AppDriver) -> bool;
    fn step_retained_pose_only_with_driver(&mut self, app: &mut dyn AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn verify_armed_virtual_window_live(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason>;
    fn verify_armed_virtual_window_live_for_slide(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason>;
    fn armed_pose_idle_unchanged(&self) -> bool;
    fn dirty_images_safe_for_pose_only(&self) -> bool;
    fn retained_keep_open_state(&mut self, i: usize, keep: bool) -> (bool, u8);
    fn retained_unmark_owner_slot(&self, owner: usize) -> u8;
    fn retained_keep_slot_matches(&self, was_slot: u8) -> bool;
    fn retained_keep_can_copy(&self, r: PaintRec, span: (usize, usize, usize), geom: (bool, [f32; 4], [f32; 4], [f32; 2])) -> bool;
}
