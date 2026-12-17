//! Transitional in-crate concrete paint hook tables used while `runtime/paint/**`,
//! `runtime/paint_probe.rs`, and `runtime/text_fill.rs` still reside inside `crates/rune-runtime`.
//!
//! Every entry references the moving extension trait via explicit UFCS (never inherent
//! `RuntimeCore::*` or `PaintState::*`, which dispatch through `super::runtime`) and constructs
//! each table using `..DEFAULT_*` FRU syntax. When `crates/rune-runtime-paint` is extracted, this
//! module moves into `rune-runtime-paint::register_paint_hooks` and `hooks/paint` switches its
//! cold fallback pointers to `&DEFAULT_*_REF`.

#![forbid(unsafe_code)]

use rune_motion::NodeId;

use crate::runtime::RuntimeCore;
#[cfg(feature = "text-edit")]
use crate::runtime::hooks::edit::{DEFAULT_EDIT_PAINT_HOOKS, EditPaintHooks};
use crate::runtime::hooks::grid::{DEFAULT_GRID_PAINT_HOOKS, GridPaintHooks};
use crate::runtime::paint as paint_mod;
use crate::runtime::paint::PaintSlotExt as _;
use crate::runtime::paint::state::PaintState;

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use super::subtables::{DEFAULT_SELECTION_PAINT_HOOKS, SelectionPaintHooks};
#[cfg(feature = "media")]
use super::subtables::{DEFAULT_VIDEO_PAINT_HOOKS, VideoPaintHooks};
use super::subtables::{
    DEFAULT_ICON_PAINT_HOOKS, DEFAULT_NATIVE_VIEW_CONTROL, DEFAULT_RETAINED_PRESENT_HOOKS,
    DEFAULT_VECTOR_PAINT_HOOKS, IconPaintHooks, NativeViewPaintControl, RetainedPresentHooks,
    VectorPaintHooks,
};
use super::{DEFAULT_PAINT_HOOKS, PaintHooks};

fn record_moved_one(ps: &mut PaintState, id: NodeId) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.moved.push(id);
    }
}

fn record_moved_slice(ps: &mut PaintState, ids: &[NodeId]) {
    if let Some(keep) = ps.keep.get_mut() {
        keep.moved.extend_from_slice(ids);
    }
}

#[allow(clippy::needless_update)]
static IN_CRATE_PAINT_HOOKS: PaintHooks = PaintHooks {
    raster_check_on: paint_mod::raster_check::on,
    build: <RuntimeCore as paint_mod::build::PaintBuildCoreExt>::build,
    sticky_pinned_base_y: <RuntimeCore as paint_mod::build::cold::sticky::PaintBuildColdStickyCoreExt>::sticky_pinned_base_y,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    frame_snapshot: <RuntimeCore as paint_mod::build::snapshot::PaintBuildSnapshotCoreExt>::frame_snapshot,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    frame_snapshot: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::frame_snapshot,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    snapshot_tooltip: <RuntimeCore as paint_mod::build::snapshot::PaintBuildSnapshotCoreExt>::snapshot_tooltip,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    snapshot_tooltip: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::snapshot_tooltip,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    snapshot_tooltip_rows: <RuntimeCore as paint_mod::build::snapshot::text::deco::PaintBuildSnapshotTextDecoCoreExt>::snapshot_tooltip_rows,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    snapshot_tooltip_rows: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::snapshot_tooltip_rows,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    step_headless: <RuntimeCore as paint_mod::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::step_headless,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    step_headless: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::step_headless,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    headless_shown_pixels_current: <RuntimeCore as paint_mod::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::headless_shown_pixels_current,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    headless_shown_pixels_current: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::headless_shown_pixels_current,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    has_dirty_headless_shape: <RuntimeCore as paint_mod::build::snapshot::headless_step::PaintBuildSnapshotHeadlessStepCoreExt>::has_dirty_headless_shape,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    has_dirty_headless_shape: <RuntimeCore as paint_mod::build::snapshot::stub::PaintBuildSnapshotStubCoreExt>::has_dirty_headless_shape,
    shape_painted_rev: <RuntimeCore as paint_mod::content::shape::PaintContentShapeCoreExt>::shape_painted_rev,
    has_dirty_active_shape: <RuntimeCore as paint_mod::content::shape::PaintContentShapeCoreExt>::has_dirty_active_shape,
    has_dirty_passive_shape: <RuntimeCore as paint_mod::content::shape::PaintContentShapeCoreExt>::has_dirty_passive_shape,
    has_dirty_shape_for_mode: <RuntimeCore as paint_mod::content::shape::PaintContentShapeCoreExt>::has_dirty_shape_for_mode,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    quiet_scene_and_moved_clean: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_scene_and_moved_clean,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    quiet_scene_and_moved_clean: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_scene_and_moved_clean,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    has_hard_caret_slot: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_hard_caret_slot,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    has_hard_caret_slot: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_hard_caret_slot,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    has_running_painted_loop: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_running_painted_loop,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    has_running_painted_loop: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_running_painted_loop,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    quiet_moved_clean: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_moved_clean,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    quiet_moved_clean: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_moved_clean,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    has_dynamic_or_unowned_element_shader: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::has_dynamic_or_unowned_element_shader,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    has_dynamic_or_unowned_element_shader: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::has_dynamic_or_unowned_element_shader,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    quiet_loop_slots_eligible: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::quiet_loop_slots_eligible,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    quiet_loop_slots_eligible: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::quiet_loop_slots_eligible,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    try_patch_quiet_loops: <RuntimeCore as paint_mod::keep::cycle::quiet::PaintCycleQuietCoreExt>::try_patch_quiet_loops,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    try_patch_quiet_loops: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::try_patch_quiet_loops,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    sync_quiet_idle_upload_prefix: <RuntimeCore as paint_mod::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::sync_quiet_idle_upload_prefix,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    sync_quiet_idle_upload_prefix: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::sync_quiet_idle_upload_prefix,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    upload_prefix_proof: <RuntimeCore as paint_mod::keep::scan::upload_prefix::PaintBuildUploadPrefixCoreExt>::upload_prefix_proof,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    upload_prefix_proof: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::upload_prefix_proof,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    cycle_paint: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::cycle_paint,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    cycle_paint: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::cycle_paint,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    paint_count: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::paint_count,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    paint_count: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::paint_count,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    paint_cycle_tick: <RuntimeCore as paint_mod::keep::cycle::step::tick::PaintCycleStepTickCoreExt>::paint_cycle_tick,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    paint_cycle_tick: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::paint_cycle_tick,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    loop_step: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::loop_step,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    loop_step: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_step,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    loop_step_checked: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::loop_step_checked,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    loop_step_checked: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_step_checked,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    loop_check_on: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::loop_check_on,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    loop_check_on: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_check_on,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    loop_checked: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::loop_checked,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    loop_checked: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::loop_checked,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    paints: <RuntimeCore as crate::runtime::paint_probe::PaintProbeCoreExt>::paints,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    rich_scroll_samples: <RuntimeCore as crate::runtime::paint_probe::PaintProbeCoreExt>::rich_scroll_samples,
    app_drag_window_pointer: <RuntimeCore as paint_mod::build::drag_preview::PaintBuildDragPreviewCoreExt>::app_drag_window_pointer,
    app_drag_view_dirty: <RuntimeCore as paint_mod::build::drag_preview::PaintBuildDragPreviewCoreExt>::app_drag_view_dirty,
    init_app_drag_preview: <RuntimeCore as paint_mod::build::drag_preview::PaintBuildDragPreviewCoreExt>::init_app_drag_preview,
    sync_app_drag_preview: <RuntimeCore as paint_mod::build::drag_preview::PaintBuildDragPreviewCoreExt>::sync_app_drag_preview,
    paint_at_scale: <RuntimeCore as paint_mod::build::scaled::PaintBuildScaledCoreExt>::paint_at_scale,
    paint_rect_at_scale: <RuntimeCore as paint_mod::build::scaled::PaintBuildScaledCoreExt>::paint_rect_at_scale,
    paint_subtree_at_scale: <RuntimeCore as paint_mod::build::scaled::PaintBuildScaledCoreExt>::paint_subtree_at_scale,
    prepare_subtree_capture: <RuntimeCore as paint_mod::build::subtree::PaintBuildSubtreeCoreExt>::prepare_subtree_capture,
    check_resting_raster: <RuntimeCore as paint_mod::raster_check::PaintRasterCheckCoreExt>::check_resting_raster,
    evict_offscreen_text: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::evict_offscreen_text,
    fill_text: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text,
    fill_text_near: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near,
    fill_text_near_for: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near_for,
    fill_text_near_node: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::fill_text_near_node,
    step_retired_text: <RuntimeCore as crate::runtime::text_fill::PaintTextFillCoreExt>::step_retired_text,
    sync_scroll_observers_before_build: <RuntimeCore as paint_mod::retained::wheel_pose::blockers::PaintRetainedWheelPoseBlockersCoreExt>::sync_scroll_observers_before_build,
    push_shadow: paint_mod::shadow::push_shadow,
    rest: <PaintState as paint_mod::caches::PaintStateCachesExt>::rest,
    clear_isolated_caches: <PaintState as paint_mod::caches::PaintStateCachesExt>::clear_isolated_caches,
    keep_check_mismatches: <PaintState as paint_mod::caches::PaintStateCachesExt>::keep_check_mismatches,
    reset_keep_frame_counts: <PaintState as paint_mod::caches::PaintStateCachesExt>::reset_keep_frame_counts,
    keep_frame_counts: <PaintState as paint_mod::caches::PaintStateCachesExt>::keep_frame_counts,
    #[cfg(any(test, feature = "test-helpers"))]
    keep_last_kept: <PaintState as paint_mod::caches::PaintStateCachesExt>::keep_last_kept,
    set_paint_keep_copies: <PaintState as paint_mod::caches::PaintStateCachesExt>::set_paint_keep_copies,
    set_paint_keep_strict: <PaintState as paint_mod::caches::PaintStateCachesExt>::set_paint_keep_strict,
    scale_settling: <PaintState as paint_mod::caches::PaintStateCachesExt>::scale_settling,
    prune_static_scales: <PaintState as paint_mod::caches::PaintStateCachesExt>::prune_static_scales,
    record_static_scale_target: <PaintState as paint_mod::caches::PaintStateCachesExt>::record_static_scale_target,
    prune_caches: <PaintState as paint_mod::caches::PaintStateCachesExt>::prune_caches,
    begin_frame: <PaintState as paint_mod::caches::PaintStateCachesExt>::begin_frame,
    record_moved_one,
    record_moved_slice,
    note_cycle_other_deadline: <PaintState as paint_mod::caches::PaintStateCachesExt>::note_cycle_other_deadline,
    take_cycle_check_clock: <PaintState as paint_mod::caches::PaintStateCachesExt>::take_cycle_check_clock,
    take_cycle_check_t: <PaintState as paint_mod::caches::PaintStateCachesExt>::take_cycle_check_t,
    scratch_retained_bytes: <PaintState as paint_mod::paint_ext::PaintStateReclipRestExt>::scratch_retained_bytes,
    release_hidden: <PaintState as paint_mod::paint_ext::PaintStateReclipRestExt>::release_hidden,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    idle_paint_state_ready: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::idle_paint_state_ready,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    idle_paint_state_ready: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::idle_paint_state_ready,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    idle_paint_state_ready_ignoring_moved: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::idle_paint_state_ready_ignoring_moved,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    idle_paint_state_ready_ignoring_moved: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::idle_paint_state_ready_ignoring_moved,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    material_flags_bits: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::material_flags_bits,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    material_flags_bits: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::material_flags_bits,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    keep_off_once: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::keep_off_once,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    keep_off_once: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::keep_off_once,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    advance_keep_frame: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::advance_keep_frame,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    advance_keep_frame: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::advance_keep_frame,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    record_idle_skip_hits: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::record_idle_skip_hits,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    record_idle_skip_hits: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::record_idle_skip_hits,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    note_unresolved_anchor: <PaintState as paint_mod::keep::scan::PaintStateKeepScanExt>::note_unresolved_anchor,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    note_unresolved_anchor: <PaintState as paint_mod::keep::runtime::PaintStateKeepStubRuntimeExt>::note_unresolved_anchor,
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
    is_snapshot: <PaintState as paint_mod::build::snapshot::PaintStateBuildSnapshotExt>::is_snapshot,
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))))]
    is_snapshot: <PaintState as paint_mod::build::snapshot::stub::PaintStateBuildSnapshotStubExt>::is_snapshot,
    draw_text_flights: <PaintState as paint_mod::text_flights::PaintStateTextFlightsExt>::draw_text_flights,
    ..DEFAULT_PAINT_HOOKS
};

#[allow(clippy::needless_update)]
static IN_CRATE_RETAINED_PRESENT_HOOKS: RetainedPresentHooks = RetainedPresentHooks {
    has_presenter: <PaintState as paint_mod::retained::latch::PaintStateRetainedLatchExt>::has_presenter,
    has_active_retained_layers: <PaintState as paint_mod::retained::latch::PaintStateRetainedLatchExt>::has_active_retained_layers,
    present_clock_s: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::present_clock_s,
    present_event_time_s: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::present_event_time_s,
    ensure_present_bridge: <RuntimeCore as paint_mod::retained::PaintRetainedCoreExt>::ensure_present_bridge,
    retained_scroll_observers_settled: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::retained_scroll_observers_settled,
    can_pose_only_frame: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::can_pose_only_frame,
    step_retained_pose_only: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::step_retained_pose_only,
    step_retained_present_after_motion: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::step_retained_present_after_motion,
    sync_retained_present_for_upload: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::sync_retained_present_for_upload,
    verify_armed_virtual_window_live_for_slide: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::verify_armed_virtual_window_live_for_slide,
    viewport_allows_pose_only_scroll: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::viewport_allows_pose_only_scroll,
    present_pose_telemetry: <RuntimeCore as paint_mod::retained::pose::PaintRetainedPoseCoreExt>::present_pose_telemetry,
    sync_captured_drawn_rects_latest: <RuntimeCore as paint_mod::retained::drawn_rects::PaintRetainedDrawnRectsCoreExt>::sync_captured_drawn_rects_latest,
    finish_retained_pose_wheel_burst: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::finish_retained_pose_wheel_burst,
    note_wheel_rejected_for_pose: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::note_wheel_rejected_for_pose,
    request_lazy_pose_arm_for_passthrough_wheel: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::request_lazy_pose_arm_for_passthrough_wheel,
    request_lazy_pose_arm_for_touch_coast: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::request_lazy_pose_arm_for_touch_coast,
    route_programmatic_scroll_to_retained_pose: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::route_programmatic_scroll_to_retained_pose,
    route_touch_scroll_to_retained_pose: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::route_touch_scroll_to_retained_pose,
    route_wheel_notch_to_retained_pose: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::route_wheel_notch_to_retained_pose,
    route_wheel_to_retained_pose: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::route_wheel_to_retained_pose,
    sync_presented_scroll_chrome_for_input: <RuntimeCore as paint_mod::retained::latch::PaintRetainedLatchCoreExt>::sync_presented_scroll_chrome_for_input,
    lazy_pose_arm_viewport: <RuntimeCore as paint_mod::retained::passthrough::PaintRetainedPassthroughCoreExt>::lazy_pose_arm_viewport,
    invalidate_pose_for_programmatic_scroll: <RuntimeCore as paint_mod::retained::pose::PaintRetainedPoseCoreExt>::invalidate_pose_for_programmatic_scroll,
    ..DEFAULT_RETAINED_PRESENT_HOOKS
};

#[allow(clippy::needless_update)]
static IN_CRATE_VECTOR_PAINT_HOOKS: VectorPaintHooks = VectorPaintHooks {
    clear_stroke_cache: paint_mod::shape::clear_stroke_cache,
    trim_stroke_cache: paint_mod::shape::trim_stroke_cache,
    try_splice_active_shapes: <RuntimeCore as paint_mod::content::shape::PaintContentShapeCoreExt>::try_splice_active_shapes_impl,
    try_splice_dirty_versioned_shapes: <RuntimeCore as paint_mod::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt>::try_splice_dirty_versioned_shapes_impl,
    try_splice_passive_frame: <RuntimeCore as paint_mod::content::shape_patch::splice::PaintContentShapePatchSpliceCoreExt>::try_splice_passive_frame_impl,
    ..DEFAULT_VECTOR_PAINT_HOOKS
};

#[cfg(feature = "media")]
#[allow(clippy::needless_update)]
static IN_CRATE_VIDEO_PAINT_HOOKS: VideoPaintHooks = VideoPaintHooks {
    has_pull_video: paint_mod::content::video::has_pull_video,
    inspect_videos: paint_mod::content::video::inspect_videos,
    ..DEFAULT_VIDEO_PAINT_HOOKS
};

#[allow(clippy::needless_update)]
static IN_CRATE_ICON_PAINT_HOOKS: IconPaintHooks = IconPaintHooks {
    paint_leaf_icon: <RuntimeCore as paint_mod::content::icon::PaintContentIconCoreExt>::paint_leaf_icon,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    icon_slots_ready: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::icon_slots_ready_impl,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    icon_slots_ready: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::icon_slots_ready_impl,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    predict_icon_slots: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::predict_icon_slots_impl,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    predict_icon_slots: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::predict_icon_slots_impl,
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    sample_icon_slots: <RuntimeCore as paint_mod::keep::cycle::step::PaintCycleStepCoreExt>::sample_icon_slots_impl,
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    sample_icon_slots: <RuntimeCore as paint_mod::keep::runtime::PaintKeepStubRuntimeCoreExt>::sample_icon_slots_impl,
    node_has_live_animated_icon: <RuntimeCore as paint_mod::cache_layer::PaintCacheLayerCoreExt>::node_has_live_animated_icon_impl,
    ..DEFAULT_ICON_PAINT_HOOKS
};

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[allow(clippy::needless_update)]
static IN_CRATE_SELECTION_PAINT_HOOKS: SelectionPaintHooks = SelectionPaintHooks {
    paint_selectable_text: <RuntimeCore as paint_mod::content::text::field::PaintContentTextFieldCoreExt>::paint_selectable_text_impl,
    ..DEFAULT_SELECTION_PAINT_HOOKS
};

#[allow(clippy::needless_update)]
static IN_CRATE_NATIVE_VIEW_CONTROL: NativeViewPaintControl = NativeViewPaintControl {
    register: paint_mod::native_view::register_native_view_paint,
    #[cfg(any(test, feature = "test-helpers"))]
    is_registered: paint_mod::native_view::native_view_paint_hook_registered,
    ..DEFAULT_NATIVE_VIEW_CONTROL
};

#[cfg(feature = "text-edit")]
#[allow(clippy::needless_update)]
static IN_CRATE_EDIT_PAINT_HOOKS: EditPaintHooks = EditPaintHooks {
    paint_text_field: <RuntimeCore as paint_mod::content::text::field::PaintContentTextFieldCoreExt>::paint_text_field_impl,
    ..DEFAULT_EDIT_PAINT_HOOKS
};

#[allow(clippy::needless_update)]
static IN_CRATE_GRID_PAINT_HOOKS: GridPaintHooks = GridPaintHooks {
    paint_grid: <PaintState as paint_mod::grid::PaintStateGridExt>::paint_grid,
    ..DEFAULT_GRID_PAINT_HOOKS
};

#[inline(always)] pub(super) fn in_crate_paint_hooks() -> &'static PaintHooks { &IN_CRATE_PAINT_HOOKS }
#[inline(always)] pub(super) fn in_crate_retained_present_hooks() -> &'static RetainedPresentHooks { &IN_CRATE_RETAINED_PRESENT_HOOKS }
#[inline(always)] pub(super) fn in_crate_vector_paint_hooks() -> &'static VectorPaintHooks { &IN_CRATE_VECTOR_PAINT_HOOKS }
#[cfg(feature = "media")]
#[inline(always)] pub(super) fn in_crate_video_paint_hooks() -> &'static VideoPaintHooks { &IN_CRATE_VIDEO_PAINT_HOOKS }
#[inline(always)] pub(super) fn in_crate_icon_paint_hooks() -> &'static IconPaintHooks { &IN_CRATE_ICON_PAINT_HOOKS }
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[inline(always)] pub(super) fn in_crate_selection_paint_hooks() -> &'static SelectionPaintHooks { &IN_CRATE_SELECTION_PAINT_HOOKS }
#[inline(always)] pub(super) fn in_crate_native_view_control() -> &'static NativeViewPaintControl { &IN_CRATE_NATIVE_VIEW_CONTROL }
#[cfg(feature = "text-edit")]
#[inline(always)] pub(in crate::runtime::hooks) fn in_crate_edit_paint() -> &'static EditPaintHooks { &IN_CRATE_EDIT_PAINT_HOOKS }
#[inline(always)] pub(in crate::runtime::hooks) fn in_crate_grid_paint() -> &'static GridPaintHooks { &IN_CRATE_GRID_PAINT_HOOKS }
