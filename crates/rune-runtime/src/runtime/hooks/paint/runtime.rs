//! Thin inherent `RuntimeCore` and `PaintState` dispatchers routing core-facing paint calls
//! through the lazy `OnceLock` tables in `super` (matching `runtime::web::hooks`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune_motion::{NodeId, Scene, Vec2};

use crate::app_drag::AppDragSourceSpec;
use crate::color::Color;
use crate::flight::TextFlight;
use crate::native_view::NativeViewDraw;
use crate::present::{
    ArmedPoseLayer, FrameId, PosePlan, PoseRejectReason, PoseTelemetry, PresentBridge,
};
use crate::render::{Instance, SubtreeCapture, UploadPrefixProof};
use crate::runtime::HashMap;
use crate::runtime::input::action::Action;
use crate::runtime::input::help::draw::TipRow;
use crate::runtime::paint::inh::InhCold;
use crate::runtime::paint::state::{PaintState, PreparedDragPreview};
use crate::runtime::paint::{ScaledPaint, SnapshotFrame};
use crate::runtime::{AppDriver, Node, RuntimeCore, ViewDriver, types};
use crate::text::TextSystem;
use crate::web_image::WebImageDraw;

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
impl RuntimeCore {
    #[inline(always)] #[doc(hidden)] pub fn build(&mut self) -> bool { super::build(self) }
    #[inline(always)] #[doc(hidden)] pub fn sticky_pinned_base_y(&self, v: usize) -> (f32, f64, f32, Option<InhCold>) { super::sticky_pinned_base_y(self, v) }
    #[inline(always)] #[doc(hidden)] pub fn app_drag_view_dirty(&self) -> bool { super::app_drag_view_dirty(self) }
    #[inline(always)] #[doc(hidden)] pub fn app_drag_window_pointer(&self) -> Option<(f32, f32)> { super::app_drag_window_pointer(self) }
    #[inline(always)] #[doc(hidden)] pub fn init_app_drag_preview(&mut self, node_idx: usize, origin: (f32, f32), spec: &AppDragSourceSpec) -> ([f32; 2], [f32; 2], Rc<RefCell<Option<PreparedDragPreview>>>) { super::init_app_drag_preview(self, node_idx, origin, spec) }
    #[inline(always)] #[doc(hidden)] pub fn sync_app_drag_preview(&mut self, app: &dyn ViewDriver, committed: bool) { super::sync_app_drag_preview(self, app, committed) }
    #[inline(always)] #[doc(hidden)] pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> { super::paint_at_scale(self, scale) }
    #[inline(always)] #[doc(hidden)] pub fn paint_at_scale_into(&mut self, scale: f32, out: &mut ScaledPaint) -> Result<(), String> { super::paint_at_scale_into(self, scale, out) }
    #[inline(always)] #[doc(hidden)] pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> { super::paint_rect_at_scale(self, rect, scale) }
    #[inline(always)] #[doc(hidden)] pub fn paint_rect_at_scale_into(&mut self, rect: [f32; 4], scale: f32, out: &mut ScaledPaint) -> Result<(), String> { super::paint_rect_at_scale_into(self, rect, scale, out) }
    #[inline(always)] #[doc(hidden)] pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> { super::paint_subtree_at_scale(self, key, scale) }
    #[inline(always)] #[doc(hidden)] pub fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame { super::frame_snapshot(self, app, dt) }
    #[inline(always)] #[doc(hidden)] pub fn snapshot_tooltip(&mut self, r_px: [f32; 4], bounds_pt: [f32; 4], radius_pt: f32, fill: Color, ring: Option<(f32, Color)>, alpha: f32, s: f32, has_shadow: bool, has_arrow: bool, has_content: bool) -> [f32; 4] { super::snapshot_tooltip(self, r_px, bounds_pt, radius_pt, fill, ring, alpha, s, has_shadow, has_arrow, has_content) }
    #[inline(always)] #[doc(hidden)] pub fn snapshot_tooltip_rows(&mut self, rows: &[TipRow], full: [f32; 4], pivot: [f32; 2], wrap: f32, k: f32, alpha: f32, s: f32, look: &crate::HelpLook) { super::snapshot_tooltip_rows(self, rows, full, pivot, wrap, k, alpha, s, look) }
    #[inline(always)] #[doc(hidden)] pub fn has_dirty_headless_shape(&self, active_only: bool) -> bool { super::has_dirty_headless_shape(self, active_only) }
    #[inline(always)] #[doc(hidden)] pub fn headless_shown_pixels_current(&self) -> bool { super::headless_shown_pixels_current(self) }
    #[inline(always)] #[doc(hidden)] pub fn step_headless(&mut self, app: &mut dyn AppDriver, dt: f64) -> bool { super::step_headless(self, app, dt) }
    #[inline(always)] #[doc(hidden)] pub fn prepare_subtree_capture(&mut self, key: &str) -> Result<SubtreeCapture, String> { super::prepare_subtree_capture(self, key) }
    #[inline(always)] #[doc(hidden)] pub fn prepare_subtree_capture_with(&mut self, key: &str, options: crate::el::SubtreeCaptureOptions) -> Result<SubtreeCapture, String> { super::prepare_subtree_capture_with(self, key, options) }
    #[inline(always)] #[doc(hidden)] pub fn sync_quiet_idle_upload_prefix(&mut self, patched: &[u32], pre: (u64, usize)) { super::sync_quiet_idle_upload_prefix(self, patched, pre) }
    #[inline(always)] #[doc(hidden)] pub fn upload_prefix_proof(&self, looped: bool) -> Option<UploadPrefixProof> { super::upload_prefix_proof(self, looped) }
    #[inline(always)] #[doc(hidden)] pub fn has_dirty_active_shape(&self) -> bool { super::has_dirty_active_shape(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_dirty_passive_shape(&self) -> bool { super::has_dirty_passive_shape(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_dirty_shape_for_mode(&self) -> bool { super::has_dirty_shape_for_mode(self) }
    #[inline(always)] #[doc(hidden)] pub fn shape_painted_rev(&self, node_id: NodeId, node_epoch: u32) -> Option<u64> { super::shape_painted_rev(self, node_id, node_epoch) }
    #[inline(always)] #[doc(hidden)] pub fn has_dynamic_or_unowned_element_shader(&self) -> bool { super::has_dynamic_or_unowned_element_shader(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_hard_caret_slot(&self) -> bool { super::has_hard_caret_slot(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_running_painted_loop(&self) -> bool { super::has_running_painted_loop(self) }
    #[inline(always)] #[doc(hidden)] pub fn quiet_loop_slots_eligible(&self) -> bool { super::quiet_loop_slots_eligible(self) }
    #[inline(always)] #[doc(hidden)] pub fn quiet_moved_clean(&self) -> bool { super::quiet_moved_clean(self) }
    #[inline(always)] #[doc(hidden)] pub fn quiet_scene_and_moved_clean(&self) -> bool { super::quiet_scene_and_moved_clean(self) }
    #[inline(always)] #[doc(hidden)] pub fn try_patch_quiet_loops(&mut self, has_dirty_shapes: bool) -> Option<bool> { super::try_patch_quiet_loops(self, has_dirty_shapes) }
    #[inline(always)] #[doc(hidden)] pub fn cycle_paint(&self) -> (u64, Vec<u32>) { super::cycle_paint(self) }
    #[inline(always)] #[doc(hidden)] pub fn loop_check_on(&self) -> bool { super::loop_check_on(self) }
    #[inline(always)] #[doc(hidden)] pub fn loop_checked(&mut self) -> Option<(usize, f32)> { super::loop_checked(self) }
    #[inline(always)] #[doc(hidden)] pub fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { super::loop_step(self, dt) }
    #[inline(always)] #[doc(hidden)] pub fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> { super::loop_step_checked(self, dt) }
    #[inline(always)] #[doc(hidden)] pub fn paint_count(&self) -> u64 { super::paint_count(self) }
    #[inline(always)] #[doc(hidden)] pub fn paint_cycle_tick(&mut self) -> bool { super::paint_cycle_tick(self) }
    #[inline(always)] #[doc(hidden)] pub fn native_views(&self) -> &[NativeViewDraw] { &self.paint.native_views }
    #[inline(always)] #[doc(hidden)] pub fn web_images(&self) -> &[WebImageDraw] { &self.paint.web_images }
    #[inline(always)] #[doc(hidden)] pub fn check_resting_raster(&mut self) { super::check_resting_raster(self) }
    #[inline(always)] #[doc(hidden)] pub fn sync_captured_drawn_rects_latest(&self) { super::sync_captured_drawn_rects_latest(self) }
    #[inline(always)] #[doc(hidden)] pub fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason> { super::can_pose_only_frame(self) }
    #[inline(always)] #[doc(hidden)] pub fn finish_retained_pose_wheel_burst(&mut self) { super::finish_retained_pose_wheel_burst(self) }
    #[inline(always)] #[doc(hidden)] pub fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason) { super::note_wheel_rejected_for_pose(self, reason) }
    #[inline(always)] #[doc(hidden)] pub fn present_clock_s(&self) -> f64 { super::present_clock_s(self) }
    #[inline(always)] #[doc(hidden)] pub fn present_event_time_s(&self) -> f64 { super::present_event_time_s(self) }
    #[inline(always)] #[doc(hidden)] pub fn request_lazy_pose_arm_for_passthrough_wheel(&mut self, viewport_id: NodeId) { super::request_lazy_pose_arm_for_passthrough_wheel(self, viewport_id) }
    #[inline(always)] #[doc(hidden)] pub fn request_lazy_pose_arm_for_touch_coast(&mut self, viewport_id: NodeId) { super::request_lazy_pose_arm_for_touch_coast(self, viewport_id) }
    #[inline(always)] #[doc(hidden)] pub fn retained_scroll_observers_settled(&self) -> bool { super::retained_scroll_observers_settled(self) }
    #[inline(always)] #[doc(hidden)] pub fn route_programmatic_scroll_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, moved: bool, no_structural_mutation: bool) -> bool { super::route_programmatic_scroll_to_retained_pose(self, viewport_id, new_offset, moved, no_structural_mutation) }
    #[inline(always)] #[doc(hidden)] pub fn route_touch_scroll_to_retained_pose(&mut self, viewport_id: NodeId, before_offset: Option<(f64, f64)>) -> bool { super::route_touch_scroll_to_retained_pose(self, viewport_id, before_offset) }
    #[inline(always)] #[doc(hidden)] pub fn route_wheel_notch_to_retained_pose(&mut self, viewport_id: NodeId, aim_y: f64, moved: bool) -> bool { super::route_wheel_notch_to_retained_pose(self, viewport_id, aim_y, moved) }
    #[inline(always)] #[doc(hidden)] pub fn route_wheel_to_retained_pose(&mut self, viewport_id: NodeId, new_offset: Vec2, residual_delta: Vec2, moved: bool) -> bool { super::route_wheel_to_retained_pose(self, viewport_id, new_offset, residual_delta, moved) }
    #[inline(always)] #[doc(hidden)] pub fn step_retained_pose_only(&mut self, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { super::step_retained_pose_only(self, target_size_px, atlas_epoch, binding_epoch) }
    #[inline(always)] #[doc(hidden)] pub fn step_retained_present_after_motion(&mut self) -> bool { super::step_retained_present_after_motion(self) }
    #[inline(always)] #[doc(hidden)] pub fn sync_presented_scroll_chrome_for_input(&mut self) { super::sync_presented_scroll_chrome_for_input(self) }
    #[inline(always)] #[doc(hidden)] pub fn sync_retained_present_for_upload(&mut self) -> bool { super::sync_retained_present_for_upload(self) }
    #[inline(always)] #[doc(hidden)] pub fn verify_armed_virtual_window_live_for_slide(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason> { super::verify_armed_virtual_window_live_for_slide(self, armed, candidate_scroll) }
    #[inline(always)] #[doc(hidden)] pub fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool { super::viewport_allows_pose_only_scroll(self, viewport_id) }
    #[inline(always)] #[doc(hidden)] pub fn ensure_present_bridge(&mut self, prefer_threaded: bool) -> &mut PresentBridge { super::ensure_present_bridge(self, prefer_threaded) }
    #[inline(always)] #[doc(hidden)] pub fn lazy_pose_arm_viewport(&self) -> Option<NodeId> { super::lazy_pose_arm_viewport(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_active_retained_layers(&self) -> bool { super::has_active_retained_layers(&self.paint) }
    #[inline(always)] #[doc(hidden)] pub fn invalidate_pose_for_programmatic_scroll(&mut self) { super::invalidate_pose_for_programmatic_scroll(self) }
    #[inline(always)] #[doc(hidden)] pub fn present_pose_telemetry(&self) -> PoseTelemetry { super::present_pose_telemetry(self) }
    #[inline(always)] #[doc(hidden)] pub fn sync_scroll_observers_before_build(&mut self, app: &mut dyn AppDriver, completions_queued: bool, observer_snaps: bool, sources: &mut u16, waits: &mut Option<f64>, animating: &mut bool) -> bool { super::sync_scroll_observers_before_build(self, app, completions_queued, observer_snaps, sources, waits, animating) }
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)] #[doc(hidden)] pub fn paints(&self) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint> { super::paints(self) }
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[inline(always)] #[doc(hidden)] pub fn rich_scroll_samples(&self) -> Vec<rune_el::runtime_pods::motion_gate::ScrollSample> { super::rich_scroll_samples(self) }
    #[inline(always)] #[doc(hidden)] pub fn evict_offscreen_text(&mut self, viewports: f32, budget: Duration) -> bool { super::evict_offscreen_text(self, viewports, budget) }
    #[inline(always)] #[doc(hidden)] pub fn fill_text(&mut self) -> bool { super::fill_text(self) }
    #[inline(always)] #[doc(hidden)] pub fn fill_text_near(&mut self) { super::fill_text_near(self) }
    #[inline(always)] #[doc(hidden)] pub fn fill_text_near_for(&mut self, action: &Action) { super::fill_text_near_for(self, action) }
    #[inline(always)] #[doc(hidden)] pub fn fill_text_near_node(&mut self, target: usize) { super::fill_text_near_node(self, target) }
    #[inline(always)] #[doc(hidden)] pub fn step_retired_text(&mut self, quiet_skip: bool) -> bool { super::step_retired_text(self, quiet_skip) }
    #[inline(always)] #[doc(hidden)] pub fn has_dirty_versioned_shape(&self) -> bool { super::has_dirty_versioned_shape(self) }
    #[inline(always)] #[doc(hidden)] pub fn repaint_dirty_versioned_shapes(&mut self) -> bool { super::repaint_dirty_versioned_shapes(self) }
    #[inline(always)] #[doc(hidden)] pub fn note_upload_prefix_submitted(&mut self, paint: u64, proof: Option<UploadPrefixProof>, len: usize) { super::note_upload_prefix_submitted(self, paint, proof, len) }
    #[inline(always)] #[doc(hidden)] pub fn restore_unchanged_upload_prefix(&mut self) { super::restore_unchanged_upload_prefix(self) }
    #[inline(always)] #[doc(hidden)] pub fn upload_baseline_paint(&self, looped: bool) -> u64 { super::upload_baseline_paint(self, looped) }
    #[inline(always)] #[doc(hidden)] pub fn instances_digest_key(&self) -> (u64, u64, u64, usize) { super::instances_digest_key(self) }
    #[inline(always)] #[doc(hidden)] pub fn loop_step_into(&mut self, dt: f64, out: &mut Vec<u32>) -> Result<(), &'static str> { super::loop_step_into(self, dt, out) }
    #[inline(always)] #[doc(hidden)] pub fn needs_gpu_element_label(&self, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> { super::needs_gpu_element_label(self, why, instance_index) }
    #[inline(always)] #[doc(hidden)] pub fn wants_pending_pose_arm(&self) -> bool { super::wants_pending_pose_arm(self) }
    #[inline(always)] #[doc(hidden)] pub fn armed_pose_idle_unchanged(&self) -> bool { super::armed_pose_idle_unchanged(self) }
    #[inline(always)] #[doc(hidden)] pub fn can_pose_only_frame_ignoring_poll(&self) -> bool { super::can_pose_only_frame_ignoring_poll(self) }
    #[inline(always)] #[doc(hidden)] pub fn can_pre_poll_for_pose(&self, app_wake_pending: bool) -> bool { super::can_pre_poll_for_pose(self, app_wake_pending) }
    #[inline(always)] #[doc(hidden)] pub fn clear_retained_pose_chrome_watch(&mut self) { super::clear_retained_pose_chrome_watch(self) }
    #[inline(always)] #[doc(hidden)] pub fn dirty_images_safe_for_pose_only(&self) -> bool { super::dirty_images_safe_for_pose_only(self) }
    #[inline(always)] #[doc(hidden)] pub fn invalidate_armed_pose_from_host(&mut self, reason: PoseRejectReason) { super::invalidate_armed_pose_from_host(self, reason) }
    #[inline(always)] #[doc(hidden)] pub fn pre_poll_for_pose(&mut self, app: &mut dyn AppDriver) -> bool { super::pre_poll_for_pose(self, app) }
    #[inline(always)] #[doc(hidden)] pub fn reconcile_retired_pose_frame(&mut self) { super::reconcile_retired_pose_frame(self) }
    #[inline(always)] #[doc(hidden)] pub fn record_pose_gate_rejection(&mut self, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool) { super::record_pose_gate_rejection(self, wheel_only, other_input, runtime_pose, resize_or_moving, comp_or_srgb) }
    #[inline(always)] #[doc(hidden)] pub fn retire_and_reconcile_failed_pose(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) { super::retire_and_reconcile_failed_pose(self, encoded_frame_id, reason) }
    #[inline(always)] #[doc(hidden)] pub fn step_retained_pose_only_with_driver(&mut self, app: &mut dyn AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { super::step_retained_pose_only_with_driver(self, app, target_size_px, atlas_epoch, binding_epoch) }
    #[inline(always)] #[doc(hidden)] pub fn has_busy_retained_layers(&self) -> bool { super::has_busy_retained_layers(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_pending_present_confirmations(&self) -> bool { super::has_pending_present_confirmations(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_uncomposited_retained_frame(&self) -> bool { super::has_uncomposited_retained_frame(self) }
    #[inline(always)] #[doc(hidden)] pub fn last_composited_present_frame_id(&self) -> Option<FrameId> { super::last_composited_present_frame_id(self) }
    #[inline(always)] #[doc(hidden)] pub fn retained_present_animating(&self) -> bool { super::retained_present_animating(self) }
    #[inline(always)] #[doc(hidden)] pub fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant> { super::retained_present_wake_deadline(self) }
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[inline(always)] #[doc(hidden)] pub fn wants_present_feedback(&self) -> bool { super::has_active_retained_layers(&self.paint) }
    #[inline(always)] #[doc(hidden)] pub fn has_continuous_pose_blocker(&self) -> bool { super::has_continuous_pose_blocker(self) }
    #[inline(always)] #[doc(hidden)] pub fn prepare_pose_arm_staging(&mut self) -> bool { super::prepare_pose_arm_staging(self) }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
impl PaintState {
    #[inline(always)] #[doc(hidden)] pub fn rest(&mut self, live_nodes: usize, live_inst: usize, live_hits: [usize; 5], live_marks: usize, live_sticky_frames: usize, idle_rest: bool, tree: &types::TreeState) { super::rest(self, live_nodes, live_inst, live_hits, live_marks, live_sticky_frames, idle_rest, tree) }
    #[inline(always)] #[doc(hidden)] pub fn clear_isolated_caches(&mut self) { super::clear_isolated_caches(self) }
    #[inline(always)] #[doc(hidden)] pub fn keep_check_mismatches(&self) -> usize { super::keep_check_mismatches(self) }
    #[inline(always)] #[doc(hidden)] pub fn reset_keep_frame_counts(&mut self) { super::reset_keep_frame_counts(self) }
    #[inline(always)] #[doc(hidden)] pub fn keep_frame_counts(&self) -> (u32, u32) { super::keep_frame_counts(self) }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)] #[doc(hidden)] pub fn keep_last_kept(&self) -> usize { super::keep_last_kept(self) }
    #[inline(always)] #[doc(hidden)] pub fn set_paint_keep_copies(&mut self, copies: bool) { super::set_paint_keep_copies(self, copies) }
    #[inline(always)] #[doc(hidden)] pub fn set_paint_keep_strict(&mut self, strict: bool) { super::set_paint_keep_strict(self, strict) }
    #[inline(always)] #[doc(hidden)] pub fn scale_settling(&self) -> bool { super::scale_settling(self) }
    #[inline(always)] #[doc(hidden)] pub fn prune_static_scales(&mut self, scene: &Scene) { super::prune_static_scales(self, scene) }
    #[inline(always)] #[doc(hidden)] pub fn record_static_scale_target(&mut self, id: NodeId, target: f32) { super::record_static_scale_target(self, id, target) }
    #[inline(always)] #[doc(hidden)] pub fn prune_caches(&mut self, has_cache: bool, scene: &Scene, resident_caches: &mut HashMap<u64, u64>) { super::prune_caches(self, has_cache, scene, resident_caches) }
    #[inline(always)] #[doc(hidden)] pub fn begin_frame(&mut self) { super::begin_frame(self) }
    #[inline] #[doc(hidden)] pub fn record_moved(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        if self.keep.as_slot().is_none() {
            return;
        }
        let mut iter = ids.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        if let Some(second) = iter.next() {
            let mut buf = [NodeId(0); 32];
            buf[0] = first;
            buf[1] = second;
            let mut len = 2;
            for id in iter {
                if len == buf.len() {
                    super::record_moved_slice(self, &buf);
                    len = 0;
                }
                buf[len] = id;
                len += 1;
            }
            super::record_moved_slice(self, &buf[..len]);
        } else {
            super::record_moved_one(self, first);
        }
    }
    #[inline(always)] #[doc(hidden)] pub fn note_cycle_other_deadline(&mut self) { super::note_cycle_other_deadline(self) }
    #[inline(always)] #[doc(hidden)] pub fn take_cycle_check_clock(&mut self) -> Option<f64> { super::take_cycle_check_clock(self) }
    #[inline(always)] #[doc(hidden)] pub fn take_cycle_check_t(&mut self) -> Option<f64> { super::take_cycle_check_t(self) }
    #[inline(always)] #[doc(hidden)] pub fn scratch_retained_bytes(&self) -> usize { super::scratch_retained_bytes(self) }
    #[inline(always)] #[doc(hidden)] pub fn release_hidden(&mut self) { super::release_hidden(self) }
    #[inline(always)] #[doc(hidden)] pub fn draw_text_flights(&mut self, flights: &mut Vec<TextFlight>, nodes: &[Node], tables: &types::NodeTables, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool { super::draw_text_flights(self, flights, nodes, tables, scene, text, images, instances, s, now, reduced, viewport) }
    #[inline(always)] #[doc(hidden)] pub fn has_presenter(&self) -> bool { super::has_presenter(self) }
    #[inline(always)] #[doc(hidden)] pub fn has_active_retained_layers(&self) -> bool { super::has_active_retained_layers(self) }
    #[inline(always)] #[doc(hidden)] pub fn is_snapshot(&self) -> bool { super::is_snapshot(self) }
    #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready(&self) -> bool { super::idle_paint_state_ready(self) }
    #[inline(always)] #[doc(hidden)] pub fn idle_paint_state_ready_ignoring_moved(&self) -> bool { super::idle_paint_state_ready_ignoring_moved(self) }
    #[inline(always)] #[doc(hidden)] pub fn material_flags_bits(&self) -> u8 { super::material_flags_bits(self) }
    #[inline(always)] #[doc(hidden)] pub fn keep_off_once(&self) -> bool { super::keep_off_once(self) }
    #[inline(always)] #[doc(hidden)] pub fn advance_keep_frame(&mut self) { super::advance_keep_frame(self) }
    #[inline(always)] #[doc(hidden)] pub fn record_idle_skip_hits(&mut self, node_count: usize) { super::record_idle_skip_hits(self, node_count) }
    #[inline(always)] #[doc(hidden)] pub fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool { super::note_unresolved_anchor(self, path, key) }
}
