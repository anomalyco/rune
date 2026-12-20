//! Lazy `OnceLock` function-pointer dispatch tables decoupling `runtime::{frame, api, commit,
//! input, motion, scroll, hooks}` from concrete paint implementations implemented in
//! `crates/rune-runtime-paint`.
//!
//! Each slot invokes any registered `OnceLock<fn()>` bootstrap first (retrying
//! [`crate::runtime::host_hooks::ensure_el_hooks`] on the cold path when no bootstrap is installed
//! yet, e.g. on `wasm32` where no pre-main constructor runs) and never poisons the `OnceLock` on a
//! miss. Unregistered lookups (for example inside standalone `rune-runtime` unit tests) return
//! non-poisoning references to `&DEFAULT_*` without writing to the `OnceLock`. Optional subsystems (retained presentation, vector/shape, video/media, icon,
//! selectable text paint, native-view paint, and erased paint-slot operations) keep independent
//! lazy `OnceLock` slots so unused subsystems remain eligible for Thin LTO dead-stripping.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use rune_motion::{NodeId, Scene};

use crate::app_drag::AppDragSourceSpec;
use crate::color::Color;
use crate::el::{Shadow, SubtreeCaptureOptions};
use crate::flight::TextFlight;
use crate::render::{Instance, SubtreeCapture, UploadPrefixProof};
use crate::runtime::HashMap;
use crate::runtime::input::action::Action;
use crate::runtime::input::help::draw::TipRow;
use crate::runtime::paint::inh::InhCold;
use crate::runtime::paint::state::{Caster, PaintState, PreparedDragPreview};
use crate::runtime::paint::{FrameSnapshot, ScaledPaint, SnapshotFrame};
use crate::runtime::{AppDriver, Node, RuntimeCore, ViewDriver, types};
use crate::text::TextSystem;

mod runtime;
mod slot_ops;
mod subtables;

#[doc(hidden)]
pub use slot_ops::{
    DEFAULT_PAINT_SLOT_HOOKS, IdleFastSnapshot, PaintSlotHooks, begin_frame_telemetry,
    bump_paint_and_invalidate_upload_prefix, can_reuse_keep_same_frame, carry_painted_rev_epoch,
    clear_idle_stamp, clear_last_idle_quiet_skip_and_has_stamp, clear_same_id_topo,
    clear_text_and_gradient_quads, finish_frame_telemetry, frame_quiet, had_any_surface,
    has_node_caches, headless_geom_only, idle_fast_base_eligible, idle_fast_snapshot, idle_stamp,
    image_resume_pending, invalidate_idle, invalidate_idle_and_can_reuse_keep_same_frame,
    invalidate_keep_and_idle, invalidate_resident_cache_idle, invalidate_upload_prefix,
    keep_built_srgb_blend, keep_rec_has_instances, keep_retained_bytes, keep_subtree_end_for_gen, last_frame_exec_path,
    last_frame_paint_passes, note_atlas_miss_glyphs, note_same_id_topo,
    on_animated_images_paused_changed, on_identity_nodes_gen, paint_keep_stats,
    record_pixels_build_skip, record_quiet_idle_skip, record_quiet_loop_skip,
    record_shape_splice_skip, record_tooltip_overlay_skip, refresh_keep_images_and_clear_hold,
    register_slot_ops, register_slot_ops_bootstrap, set_frame_candidates, set_idle_stamp,
    set_keep_off_once, set_last_build_landed_entrance, settle_rigid, snap_rigid, snap_rigid_x,
    snap_rigid_y,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use slot_ops::{idle_skip_counts, keep_track_reasons};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use subtables::native_view_paint_hook_registered;
#[doc(hidden)]
pub use subtables::{
    DEFAULT_ICON_PAINT_HOOKS, DEFAULT_NATIVE_VIEW_CONTROL, DEFAULT_RETAINED_PRESENT_HOOKS,
    DEFAULT_VECTOR_PAINT_HOOKS, IconPaintHooks, NativeViewPaintControl, RetainedPresentHooks,
    VectorPaintHooks, can_pose_only_frame, ensure_present_bridge,
    finish_retained_pose_wheel_burst, has_active_retained_layers, has_presenter, icon_paint,
    invalidate_pose_for_programmatic_scroll, lazy_pose_arm_viewport, note_wheel_rejected_for_pose,
    present_clock_s, present_event_time_s, present_pose_telemetry, register_icon_bootstrap,
    register_icon_paint, register_native_view_bootstrap, register_native_view_control,
    register_native_view_paint, register_retained_present, register_retained_present_bootstrap,
    register_vector_bootstrap, register_vector_paint,
    request_lazy_pose_arm_for_passthrough_wheel, request_lazy_pose_arm_for_touch_coast,
    retained_scroll_observers_settled, route_programmatic_scroll_to_retained_pose,
    route_touch_scroll_to_retained_pose, route_wheel_notch_to_retained_pose,
    route_wheel_to_retained_pose, step_retained_pose_only, step_retained_present_after_motion,
    sync_captured_drawn_rects_latest, sync_presented_scroll_chrome_for_input,
    sync_retained_present_for_upload, vector_paint, verify_armed_virtual_window_live_for_slide,
    armed_pose_idle_unchanged, can_pose_only_frame_ignoring_poll, can_pre_poll_for_pose,
    clear_retained_pose_chrome_watch, dirty_images_safe_for_pose_only, has_busy_retained_layers,
    has_continuous_pose_blocker, has_pending_present_confirmations,
    has_uncomposited_retained_frame, invalidate_armed_pose_from_host,
    last_composited_present_frame_id, pre_poll_for_pose, prepare_pose_arm_staging,
    reconcile_retired_pose_frame,
    record_pose_gate_rejection, retained_present_animating, retained_present_wake_deadline,
    retire_and_reconcile_failed_pose, step_retained_pose_only_with_driver,
    viewport_allows_pose_only_scroll, wants_pending_pose_arm,
};
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub use subtables::{
    DEFAULT_SELECTION_PAINT_HOOKS, SelectionPaintHooks, register_selection_bootstrap,
    register_selection_paint, selection_paint,
};
#[cfg(feature = "media")]
#[doc(hidden)]
pub use subtables::{
    DEFAULT_VIDEO_PAINT_HOOKS, VideoPaintHooks, register_video_bootstrap, register_video_paint,
    video_paint,
};

#[cold]
#[inline(never)]
pub(super) fn load_slot_cold<T: 'static>(
    slot: &'static OnceLock<T>,
    bootstrap: &'static OnceLock<fn()>,
    default: &'static T,
) -> &'static T {
    if bootstrap.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(hooks) = slot.get() {
        return hooks;
    }
    if let Some(boot) = bootstrap.get() {
        boot();
    }
    slot.get().unwrap_or(default)
}

#[inline(always)]
pub(super) fn load_slot<T: 'static>(
    slot: &'static OnceLock<T>,
    bootstrap: &'static OnceLock<fn()>,
    default: &'static T,
) -> &'static T {
    if let Some(hooks) = slot.get() {
        return hooks;
    }
    load_slot_cold(slot, bootstrap, default)
}

fn default_frame_snapshot(rt: &mut RuntimeCore, _app: &mut dyn AppDriver, _dt: f64) -> SnapshotFrame {
    SnapshotFrame {
        animating: false,
        snapshot: FrameSnapshot {
            viewport: [rt.viewport.0, rt.viewport.1],
            device_scale: rt.env.scale,
            clear_color: Color::TRANSPARENT,
            srgb_blend: rt.paint.srgb_blend,
            commands: Vec::new(),
            diagnostics: Vec::new(),
        },
    }
}

/// Core paint, snapshot, quiet-loop, text-fill, drag-preview, and upload-prefix dispatch table.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct PaintHooks {
    #[doc(hidden)] pub raster_check_on: fn() -> bool,
    #[doc(hidden)] pub build: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub sticky_pinned_base_y: fn(&RuntimeCore, usize) -> (f32, f64, f32, Option<InhCold>),
    #[doc(hidden)] pub frame_snapshot: fn(&mut RuntimeCore, &mut dyn AppDriver, f64) -> SnapshotFrame,
    #[doc(hidden)] pub snapshot_tooltip: fn(&mut RuntimeCore, [f32; 4], [f32; 4], f32, Color, Option<(f32, Color)>, f32, f32, bool, bool, bool) -> [f32; 4],
    #[doc(hidden)] pub snapshot_tooltip_rows: fn(&mut RuntimeCore, &[TipRow], [f32; 4], [f32; 2], f32, f32, f32, f32, &crate::HelpLook),
    #[doc(hidden)] pub step_headless: fn(&mut RuntimeCore, &mut dyn AppDriver, f64) -> bool,
    #[doc(hidden)] pub headless_shown_pixels_current: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_dirty_headless_shape: fn(&RuntimeCore, bool) -> bool,
    #[doc(hidden)] pub shape_painted_rev: fn(&RuntimeCore, NodeId, u32) -> Option<u64>,
    #[doc(hidden)] pub has_dirty_active_shape: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_dirty_passive_shape: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_dirty_shape_for_mode: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub quiet_scene_and_moved_clean: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_hard_caret_slot: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_running_painted_loop: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub quiet_moved_clean: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_dynamic_or_unowned_element_shader: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub quiet_loop_slots_eligible: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub try_patch_quiet_loops: fn(&mut RuntimeCore, bool) -> Option<bool>,
    #[doc(hidden)] pub try_patch_direct_live_fills: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub sync_quiet_idle_upload_prefix: fn(&mut RuntimeCore, &[u32], (u64, usize)),
    #[doc(hidden)] pub upload_prefix_proof: fn(&RuntimeCore, bool) -> Option<UploadPrefixProof>,
    #[doc(hidden)] pub cycle_paint: fn(&RuntimeCore) -> (u64, Vec<u32>),
    #[doc(hidden)] pub paint_count: fn(&RuntimeCore) -> u64,
    #[doc(hidden)] pub paint_cycle_tick: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub loop_step: fn(&mut RuntimeCore, f64) -> Result<Vec<u32>, &'static str>,
    #[doc(hidden)] pub loop_step_checked: fn(&mut RuntimeCore, f64) -> Result<Vec<u32>, &'static str>,
    #[doc(hidden)] pub loop_check_on: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub loop_checked: fn(&mut RuntimeCore) -> Option<(usize, f32)>,
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)] pub paints: fn(&RuntimeCore) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint>,
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    #[doc(hidden)] pub rich_scroll_samples: fn(&RuntimeCore) -> Vec<rune_el::runtime_pods::motion_gate::ScrollSample>,
    #[doc(hidden)] pub app_drag_window_pointer: fn(&RuntimeCore) -> Option<(f32, f32)>,
    #[doc(hidden)] pub app_drag_view_dirty: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub init_app_drag_preview: fn(&mut RuntimeCore, usize, (f32, f32), &AppDragSourceSpec) -> ([f32; 2], [f32; 2], Rc<RefCell<Option<PreparedDragPreview>>>),
    #[doc(hidden)] pub sync_app_drag_preview: fn(&mut RuntimeCore, &dyn ViewDriver, bool),
    #[doc(hidden)] pub paint_at_scale: fn(&mut RuntimeCore, f32) -> Result<ScaledPaint, String>,
    #[doc(hidden)] pub paint_at_scale_into: fn(&mut RuntimeCore, f32, &mut ScaledPaint) -> Result<(), String>,
    #[doc(hidden)] pub paint_rect_at_scale: fn(&mut RuntimeCore, [f32; 4], f32) -> Result<ScaledPaint, String>,
    #[doc(hidden)] pub paint_rect_at_scale_into: fn(&mut RuntimeCore, [f32; 4], f32, &mut ScaledPaint) -> Result<(), String>,
    #[doc(hidden)] pub paint_subtree_at_scale: fn(&mut RuntimeCore, &str, f32) -> Result<ScaledPaint, String>,
    #[doc(hidden)] pub prepare_subtree_capture: fn(&mut RuntimeCore, &str) -> Result<SubtreeCapture, String>,
    #[doc(hidden)] pub prepare_subtree_capture_with: fn(&mut RuntimeCore, &str, SubtreeCaptureOptions) -> Result<SubtreeCapture, String>,
    #[doc(hidden)] pub check_resting_raster: fn(&mut RuntimeCore),
    #[doc(hidden)] pub evict_offscreen_text: fn(&mut RuntimeCore, f32, Duration) -> bool,
    #[doc(hidden)] pub fill_text: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub fill_text_near: fn(&mut RuntimeCore),
    #[doc(hidden)] pub fill_text_near_for: fn(&mut RuntimeCore, &Action),
    #[doc(hidden)] pub fill_text_near_node: fn(&mut RuntimeCore, usize),
    #[doc(hidden)] pub step_retired_text: fn(&mut RuntimeCore, bool) -> bool,
    #[doc(hidden)] pub sync_scroll_observers_before_build: fn(&mut RuntimeCore, &mut dyn AppDriver, bool, bool, &mut u16, &mut Option<f64>, &mut bool) -> bool,
    #[doc(hidden)] pub push_shadow: fn(&mut Vec<Instance>, &Shadow, Color, &Caster),
    #[doc(hidden)] pub rest: fn(&mut PaintState, usize, usize, [usize; 5], usize, usize, bool, &types::TreeState),
    #[doc(hidden)] pub clear_isolated_caches: fn(&mut PaintState),
    #[doc(hidden)] pub keep_check_mismatches: fn(&PaintState) -> usize,
    #[doc(hidden)] pub reset_keep_frame_counts: fn(&mut PaintState),
    #[doc(hidden)] pub keep_frame_counts: fn(&PaintState) -> (u32, u32),
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub keep_last_kept: fn(&PaintState) -> usize,
    #[doc(hidden)] pub set_paint_keep_copies: fn(&mut PaintState, bool),
    #[doc(hidden)] pub set_paint_keep_strict: fn(&mut PaintState, bool),
    #[doc(hidden)] pub scale_settling: fn(&PaintState) -> bool,
    #[doc(hidden)] pub prune_static_scales: fn(&mut PaintState, &Scene),
    #[doc(hidden)] pub record_static_scale_target: fn(&mut PaintState, NodeId, f32),
    #[doc(hidden)] pub prune_caches: fn(&mut PaintState, bool, &Scene, &mut HashMap<u64, u64>),
    #[doc(hidden)] pub begin_frame: fn(&mut PaintState),
    #[doc(hidden)] pub record_moved_one: fn(&mut PaintState, NodeId),
    #[doc(hidden)] pub record_moved_slice: fn(&mut PaintState, &[NodeId]),
    #[doc(hidden)] pub note_cycle_other_deadline: fn(&mut PaintState),
    #[doc(hidden)] pub take_cycle_check_clock: fn(&mut PaintState) -> Option<f64>,
    #[doc(hidden)] pub take_cycle_check_t: fn(&mut PaintState) -> Option<f64>,
    #[doc(hidden)] pub scratch_retained_bytes: fn(&PaintState) -> usize,
    #[doc(hidden)] pub release_hidden: fn(&mut PaintState),
    #[doc(hidden)] pub idle_paint_state_ready: fn(&PaintState) -> bool,
    #[doc(hidden)] pub idle_paint_state_ready_ignoring_moved: fn(&PaintState) -> bool,
    #[doc(hidden)] pub material_flags_bits: fn(&PaintState) -> u8,
    #[doc(hidden)] pub keep_off_once: fn(&PaintState) -> bool,
    #[doc(hidden)] pub advance_keep_frame: fn(&mut PaintState),
    #[doc(hidden)] pub record_idle_skip_hits: fn(&mut PaintState, usize),
    #[doc(hidden)] pub note_unresolved_anchor: fn(&mut PaintState, &str, &str) -> bool,
    #[doc(hidden)] pub is_snapshot: fn(&PaintState) -> bool,
    #[doc(hidden)] pub draw_text_flights: fn(&mut PaintState, &mut Vec<TextFlight>, &[Node], types::NodeGeom<'_>, &Scene, &mut TextSystem, &mut crate::pixels::ImageAtlas, &mut Vec<Instance>, f32, f64, bool, (f32, f32)) -> bool,
    #[doc(hidden)] pub has_dirty_versioned_shape: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub repaint_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub note_upload_prefix_submitted: fn(&mut RuntimeCore, u64, Option<UploadPrefixProof>, usize),
    #[doc(hidden)] pub restore_unchanged_upload_prefix: fn(&mut RuntimeCore),
    #[doc(hidden)] pub upload_baseline_paint: fn(&RuntimeCore, bool) -> u64,
    #[doc(hidden)] pub instances_digest_key: fn(&RuntimeCore) -> (u64, u64, u64, usize),
    #[doc(hidden)] pub loop_step_into: fn(&mut RuntimeCore, f64, &mut Vec<u32>) -> Result<(), &'static str>,
    #[doc(hidden)] pub needs_gpu_element_label: fn(&RuntimeCore, crate::render::cpu_boot::NeedsGpu, Option<usize>) -> Option<String>,
}

/// No-op baseline [`PaintHooks`] used for feature-unification-safe struct-update construction
/// (`..DEFAULT_PAINT_HOOKS`) and unregistered `rune-runtime` lookups.
#[doc(hidden)]
pub const DEFAULT_PAINT_HOOKS: PaintHooks = PaintHooks {
    raster_check_on: || false,
    build: |_| false,
    sticky_pinned_base_y: |_, _| (0.0, 0.0, 0.0, None),
    frame_snapshot: default_frame_snapshot,
    snapshot_tooltip: |_, _, bounds_pt, _, _, _, _, _, _, _, _| bounds_pt,
    snapshot_tooltip_rows: |_, _, _, _, _, _, _, _, _| {},
    step_headless: |_, _, _| false,
    headless_shown_pixels_current: |_| true,
    has_dirty_headless_shape: |_, _| false,
    shape_painted_rev: |_, _, _| None,
    has_dirty_active_shape: |_| false,
    has_dirty_passive_shape: |_| false,
    has_dirty_shape_for_mode: |_| false,
    quiet_scene_and_moved_clean: |_| false,
    has_hard_caret_slot: |_| false,
    has_running_painted_loop: |_| false,
    quiet_moved_clean: |_| false,
    has_dynamic_or_unowned_element_shader: |_| false,
    quiet_loop_slots_eligible: |_| false,
    try_patch_quiet_loops: |_, _| None,
    try_patch_direct_live_fills: |_| false,
    sync_quiet_idle_upload_prefix: |_, _, _| {},
    upload_prefix_proof: |_, _| None,
    cycle_paint: |_| (0, Vec::new()),
    paint_count: |_| 0,
    paint_cycle_tick: |_| false,
    loop_step: |_, _| Err("paint hooks not registered"),
    loop_step_checked: |_, _| Err("paint hooks not registered"),
    loop_check_on: |_| false,
    loop_checked: |_| None,
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    paints: |_| HashMap::default(),
    #[cfg(any(
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        any(test, feature = "test-helpers")
    ))]
    rich_scroll_samples: |_| Vec::new(),
    app_drag_window_pointer: |_| None,
    app_drag_view_dirty: |_| false,
    init_app_drag_preview: |_, _, _, _| ([0.0; 2], [0.0; 2], Rc::new(RefCell::new(None))),
    sync_app_drag_preview: |_, _, _| {},
    paint_at_scale: |_, _| Err(String::from("paint hooks not registered")),
    paint_at_scale_into: |_, _, _| Err(String::from("paint hooks not registered")),
    paint_rect_at_scale: |_, _, _| Err(String::from("paint hooks not registered")),
    paint_rect_at_scale_into: |_, _, _, _| Err(String::from("paint hooks not registered")),
    paint_subtree_at_scale: |_, _, _| Err(String::from("paint hooks not registered")),
    prepare_subtree_capture: |_, _| Err(String::from("paint hooks not registered")),
    prepare_subtree_capture_with: |_, _, _| Err(String::from("paint hooks not registered")),
    check_resting_raster: |_| {},
    evict_offscreen_text: |_, _, _| false,
    fill_text: |_| false,
    fill_text_near: |_| {},
    fill_text_near_for: |_, _| {},
    fill_text_near_node: |_, _| {},
    step_retired_text: |_, _| false,
    sync_scroll_observers_before_build: |_, _, _, _, _, _, _| false,
    push_shadow: |_, _, _, _| {},
    rest: |_, _, _, _, _, _, _, _| {},
    clear_isolated_caches: |_| {},
    keep_check_mismatches: |_| 0,
    reset_keep_frame_counts: |_| {},
    keep_frame_counts: |_| (0, 0),
    #[cfg(any(test, feature = "test-helpers"))]
    keep_last_kept: |_| 0,
    set_paint_keep_copies: |_, _| {},
    set_paint_keep_strict: |_, _| {},
    scale_settling: |_| false,
    prune_static_scales: |_, _| {},
    record_static_scale_target: |_, _, _| {},
    prune_caches: |_, has_cache, scene, resident_caches| {
        if !has_cache {
            resident_caches.clear();
        } else {
            resident_caches.retain(|id, _| scene.contains(NodeId(*id)));
        }
    },
    begin_frame: |ps| {
        ps.drawn_rect_wrote = false;
    },
    record_moved_one: |_, _| {},
    record_moved_slice: |_, _| {},
    note_cycle_other_deadline: |_| {},
    take_cycle_check_clock: |_| None,
    take_cycle_check_t: |_| None,
    scratch_retained_bytes: |_| 0,
    release_hidden: |_| {},
    idle_paint_state_ready: |_| false,
    idle_paint_state_ready_ignoring_moved: |_| false,
    material_flags_bits: |_| 0,
    keep_off_once: |_| false,
    advance_keep_frame: |_| {},
    record_idle_skip_hits: |_, _| {},
    note_unresolved_anchor: |_, _, _| false,
    is_snapshot: |_| false,
    draw_text_flights: |_, _, _, _, _, _, _, _, _, _, _, _| false,
    has_dirty_versioned_shape: |_| false,
    repaint_dirty_versioned_shapes: |_| false,
    note_upload_prefix_submitted: |_, _, _, _| {},
    restore_unchanged_upload_prefix: |_| {},
    upload_baseline_paint: |_, _| 0,
    instances_digest_key: |_| (0, 0, 0, 0),
    loop_step_into: |_, _, _| Err("paint hooks not registered"),
    needs_gpu_element_label: |_, _, _| None,
};

static PAINT_HOOK: OnceLock<PaintHooks> = OnceLock::new();
static PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy bootstrap callback for [`PaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_bootstrap(boot: fn()) {
    PAINT_BOOTSTRAP.set(boot).ok();
}

/// Registers [`PaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register(hooks: PaintHooks) -> &'static PaintHooks {
    PAINT_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
fn table() -> &'static PaintHooks {
    load_slot(&PAINT_HOOK, &PAINT_BOOTSTRAP, &DEFAULT_PAINT_HOOKS)
}

// ---------------------------------------------------------------------------
// Core `PaintHooks` forwarders
// ---------------------------------------------------------------------------

#[inline] #[doc(hidden)] pub fn raster_check_on() -> bool { (table().raster_check_on)() }
#[inline] #[doc(hidden)] pub fn build(rt: &mut RuntimeCore) -> bool { (table().build)(rt) }
#[inline] #[doc(hidden)] pub fn sticky_pinned_base_y(rt: &RuntimeCore, v: usize) -> (f32, f64, f32, Option<InhCold>) { (table().sticky_pinned_base_y)(rt, v) }
#[inline] #[doc(hidden)] pub fn frame_snapshot(rt: &mut RuntimeCore, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame { (table().frame_snapshot)(rt, app, dt) }
#[allow(clippy::too_many_arguments)]
#[inline] #[doc(hidden)] pub fn snapshot_tooltip(rt: &mut RuntimeCore, r_px: [f32; 4], bounds_pt: [f32; 4], radius_pt: f32, fill: Color, ring: Option<(f32, Color)>, alpha: f32, s: f32, has_shadow: bool, has_arrow: bool, has_content: bool) -> [f32; 4] { (table().snapshot_tooltip)(rt, r_px, bounds_pt, radius_pt, fill, ring, alpha, s, has_shadow, has_arrow, has_content) }
#[allow(clippy::too_many_arguments)]
#[inline] #[doc(hidden)] pub fn snapshot_tooltip_rows(rt: &mut RuntimeCore, rows: &[TipRow], full: [f32; 4], pivot: [f32; 2], wrap: f32, k: f32, alpha: f32, s: f32, look: &crate::HelpLook) { (table().snapshot_tooltip_rows)(rt, rows, full, pivot, wrap, k, alpha, s, look) }
#[inline] #[doc(hidden)] pub fn step_headless(rt: &mut RuntimeCore, app: &mut dyn AppDriver, dt: f64) -> bool { (table().step_headless)(rt, app, dt) }
#[inline] #[doc(hidden)] pub fn headless_shown_pixels_current(rt: &RuntimeCore) -> bool { (table().headless_shown_pixels_current)(rt) }
#[inline] #[doc(hidden)] pub fn has_dirty_headless_shape(rt: &RuntimeCore, active_only: bool) -> bool { (table().has_dirty_headless_shape)(rt, active_only) }
#[inline] #[doc(hidden)] pub fn shape_painted_rev(rt: &RuntimeCore, node_id: NodeId, node_epoch: u32) -> Option<u64> { (table().shape_painted_rev)(rt, node_id, node_epoch) }
#[inline] #[doc(hidden)] pub fn has_dirty_active_shape(rt: &RuntimeCore) -> bool { (table().has_dirty_active_shape)(rt) }
#[inline] #[doc(hidden)] pub fn has_dirty_passive_shape(rt: &RuntimeCore) -> bool { (table().has_dirty_passive_shape)(rt) }
#[inline] #[doc(hidden)] pub fn has_dirty_shape_for_mode(rt: &RuntimeCore) -> bool { (table().has_dirty_shape_for_mode)(rt) }
#[inline] #[doc(hidden)] pub fn quiet_scene_and_moved_clean(rt: &RuntimeCore) -> bool { (table().quiet_scene_and_moved_clean)(rt) }
#[inline] #[doc(hidden)] pub fn has_hard_caret_slot(rt: &RuntimeCore) -> bool { (table().has_hard_caret_slot)(rt) }
#[inline] #[doc(hidden)] pub fn has_running_painted_loop(rt: &RuntimeCore) -> bool { (table().has_running_painted_loop)(rt) }
#[inline] #[doc(hidden)] pub fn quiet_moved_clean(rt: &RuntimeCore) -> bool { (table().quiet_moved_clean)(rt) }
#[inline] #[doc(hidden)] pub fn has_dynamic_or_unowned_element_shader(rt: &RuntimeCore) -> bool { (table().has_dynamic_or_unowned_element_shader)(rt) }
#[inline] #[doc(hidden)] pub fn quiet_loop_slots_eligible(rt: &RuntimeCore) -> bool { (table().quiet_loop_slots_eligible)(rt) }
#[inline] #[doc(hidden)] pub fn try_patch_quiet_loops(rt: &mut RuntimeCore, has_dirty_shapes: bool) -> Option<bool> { (table().try_patch_quiet_loops)(rt, has_dirty_shapes) }
#[inline] #[doc(hidden)] pub fn try_patch_direct_live_fills(rt: &mut RuntimeCore) -> bool { (table().try_patch_direct_live_fills)(rt) }
#[inline] #[doc(hidden)] pub fn sync_quiet_idle_upload_prefix(rt: &mut RuntimeCore, patched: &[u32], pre: (u64, usize)) { (table().sync_quiet_idle_upload_prefix)(rt, patched, pre) }
#[inline] #[doc(hidden)] pub fn upload_prefix_proof(rt: &RuntimeCore, looped: bool) -> Option<UploadPrefixProof> { (table().upload_prefix_proof)(rt, looped) }
#[inline] #[doc(hidden)] pub fn cycle_paint(rt: &RuntimeCore) -> (u64, Vec<u32>) { (table().cycle_paint)(rt) }
#[inline] #[doc(hidden)] pub fn paint_count(rt: &RuntimeCore) -> u64 { (table().paint_count)(rt) }
#[inline] #[doc(hidden)] pub fn paint_cycle_tick(rt: &mut RuntimeCore) -> bool { (table().paint_cycle_tick)(rt) }
#[inline] #[doc(hidden)] pub fn loop_step(rt: &mut RuntimeCore, dt: f64) -> Result<Vec<u32>, &'static str> { (table().loop_step)(rt, dt) }
#[inline] #[doc(hidden)] pub fn loop_step_checked(rt: &mut RuntimeCore, dt: f64) -> Result<Vec<u32>, &'static str> { (table().loop_step_checked)(rt, dt) }
#[inline] #[doc(hidden)] pub fn loop_check_on(rt: &RuntimeCore) -> bool { (table().loop_check_on)(rt) }
#[inline] #[doc(hidden)] pub fn loop_checked(rt: &mut RuntimeCore) -> Option<(usize, f32)> { (table().loop_checked)(rt) }
#[cfg(any(
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    any(test, feature = "test-helpers")
))]
#[inline] #[doc(hidden)] pub fn paints(rt: &RuntimeCore) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint> { (table().paints)(rt) }
#[cfg(any(
    feature = "devtools",
    all(debug_assertions, feature = "json"),
    any(test, feature = "test-helpers")
))]
#[inline] #[doc(hidden)] pub fn rich_scroll_samples(rt: &RuntimeCore) -> Vec<rune_el::runtime_pods::motion_gate::ScrollSample> { (table().rich_scroll_samples)(rt) }
#[inline] #[doc(hidden)] pub fn app_drag_window_pointer(rt: &RuntimeCore) -> Option<(f32, f32)> { (table().app_drag_window_pointer)(rt) }
#[inline] #[doc(hidden)] pub fn app_drag_view_dirty(rt: &RuntimeCore) -> bool { (table().app_drag_view_dirty)(rt) }
#[allow(clippy::type_complexity)]
#[inline] #[doc(hidden)] pub fn init_app_drag_preview(rt: &mut RuntimeCore, node_idx: usize, origin: (f32, f32), spec: &AppDragSourceSpec) -> ([f32; 2], [f32; 2], Rc<RefCell<Option<PreparedDragPreview>>>) { (table().init_app_drag_preview)(rt, node_idx, origin, spec) }
#[inline] #[doc(hidden)] pub fn sync_app_drag_preview(rt: &mut RuntimeCore, app: &dyn ViewDriver, committed: bool) { (table().sync_app_drag_preview)(rt, app, committed) }
#[inline] #[doc(hidden)] pub fn paint_at_scale(rt: &mut RuntimeCore, scale: f32) -> Result<ScaledPaint, String> { (table().paint_at_scale)(rt, scale) }
#[inline] #[doc(hidden)] pub fn paint_at_scale_into(rt: &mut RuntimeCore, scale: f32, out: &mut ScaledPaint) -> Result<(), String> { (table().paint_at_scale_into)(rt, scale, out) }
#[inline] #[doc(hidden)] pub fn paint_rect_at_scale(rt: &mut RuntimeCore, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> { (table().paint_rect_at_scale)(rt, rect, scale) }
#[inline] #[doc(hidden)] pub fn paint_rect_at_scale_into(rt: &mut RuntimeCore, rect: [f32; 4], scale: f32, out: &mut ScaledPaint) -> Result<(), String> { (table().paint_rect_at_scale_into)(rt, rect, scale, out) }
#[inline] #[doc(hidden)] pub fn paint_subtree_at_scale(rt: &mut RuntimeCore, key: &str, scale: f32) -> Result<ScaledPaint, String> { (table().paint_subtree_at_scale)(rt, key, scale) }
#[inline] #[doc(hidden)] pub fn prepare_subtree_capture(rt: &mut RuntimeCore, key: &str) -> Result<SubtreeCapture, String> { (table().prepare_subtree_capture)(rt, key) }
#[inline] #[doc(hidden)] pub fn prepare_subtree_capture_with(rt: &mut RuntimeCore, key: &str, options: SubtreeCaptureOptions) -> Result<SubtreeCapture, String> { (table().prepare_subtree_capture_with)(rt, key, options) }
#[inline] #[doc(hidden)] pub fn check_resting_raster(rt: &mut RuntimeCore) { (table().check_resting_raster)(rt) }
#[inline] #[doc(hidden)] pub fn evict_offscreen_text(rt: &mut RuntimeCore, viewports: f32, budget: Duration) -> bool { (table().evict_offscreen_text)(rt, viewports, budget) }
#[inline] #[doc(hidden)] pub fn fill_text(rt: &mut RuntimeCore) -> bool { (table().fill_text)(rt) }
#[inline] #[doc(hidden)] pub fn fill_text_near(rt: &mut RuntimeCore) { (table().fill_text_near)(rt) }
#[inline] #[doc(hidden)] pub fn fill_text_near_for(rt: &mut RuntimeCore, action: &Action) { (table().fill_text_near_for)(rt, action) }
#[inline] #[doc(hidden)] pub fn fill_text_near_node(rt: &mut RuntimeCore, target: usize) { (table().fill_text_near_node)(rt, target) }
#[inline] #[doc(hidden)] pub fn step_retired_text(rt: &mut RuntimeCore, quiet_skip: bool) -> bool { (table().step_retired_text)(rt, quiet_skip) }
#[allow(clippy::too_many_arguments)]
#[inline] #[doc(hidden)] pub fn sync_scroll_observers_before_build(rt: &mut RuntimeCore, app: &mut dyn AppDriver, completions_queued: bool, observer_snaps: bool, sources: &mut u16, waits: &mut Option<f64>, animating: &mut bool) -> bool { (table().sync_scroll_observers_before_build)(rt, app, completions_queued, observer_snaps, sources, waits, animating) }
#[inline] #[doc(hidden)] pub fn push_shadow(out: &mut Vec<Instance>, sh: &Shadow, color: Color, cast: &Caster) { (table().push_shadow)(out, sh, color, cast) }
#[allow(clippy::too_many_arguments)]
fn scaled_paint_heap_bytes(sp: &ScaledPaint) -> usize {
    #[inline(always)]
    fn vb<T>(v: &Vec<T>) -> usize {
        v.capacity().saturating_mul(std::mem::size_of::<T>())
    }
    #[cfg(feature = "media")]
    let surf = vb(&sp.surfaces);
    #[cfg(not(feature = "media"))]
    let surf = 0;
    std::mem::size_of::<ScaledPaint>()
        .saturating_add(vb(&sp.instances))
        .saturating_add(vb(&sp.marks))
        .saturating_add(surf)
        .saturating_add(vb(&sp.element_shaders))
        .saturating_add(vb(&sp.layer_masks))
        .saturating_add(vb(&sp.layer_motion_blurs))
        .saturating_add(vb(&sp.layer_scroll_fade_blurs))
        .saturating_add(vb(&sp.layer_drop_shadows))
        .saturating_add(vb(&sp.backdrop_filters))
        .saturating_add(vb(&sp.effect_backdrops))
}
#[inline] #[doc(hidden)] pub fn rest(ps: &mut PaintState, live_nodes: usize, live_inst: usize, live_hits: [usize; 5], live_marks: usize, live_sticky_frames: usize, idle_rest: bool, tree: &types::TreeState) {
    if idle_rest || ps.isolated_scaled_paint.as_deref().is_some_and(|sp| sp.instances.capacity() > 64) {
        ps.isolated_scaled_paint = None;
    }
    (table().rest)(ps, live_nodes, live_inst, live_hits, live_marks, live_sticky_frames, idle_rest, tree)
}
#[inline] #[doc(hidden)] pub fn clear_isolated_caches(ps: &mut PaintState) {
    ps.isolated_scaled_paint = None;
    (table().clear_isolated_caches)(ps)
}
#[inline] #[doc(hidden)] pub fn keep_check_mismatches(ps: &PaintState) -> usize { if ps.keep.as_slot().is_none() { return 0; } (table().keep_check_mismatches)(ps) }
#[inline] #[doc(hidden)] pub fn reset_keep_frame_counts(ps: &mut PaintState) { if ps.keep.as_slot().is_some() { (table().reset_keep_frame_counts)(ps); } }
#[inline] #[doc(hidden)] pub fn keep_frame_counts(ps: &PaintState) -> (u32, u32) { if ps.keep.as_slot().is_none() { return (0, 0); } (table().keep_frame_counts)(ps) }
#[cfg(any(test, feature = "test-helpers"))]
#[inline] #[doc(hidden)] pub fn keep_last_kept(ps: &PaintState) -> usize { if ps.keep.as_slot().is_none() { return 0; } (table().keep_last_kept)(ps) }
#[inline] #[doc(hidden)] pub fn set_paint_keep_copies(ps: &mut PaintState, copies: bool) { (table().set_paint_keep_copies)(ps, copies) }
#[inline] #[doc(hidden)] pub fn set_paint_keep_strict(ps: &mut PaintState, strict: bool) { (table().set_paint_keep_strict)(ps, strict) }
#[inline] #[doc(hidden)] pub fn scale_settling(ps: &PaintState) -> bool { ps.scale_frame.is_some() || (ps.pixel_snap.as_slot().is_some() && (table().scale_settling)(ps)) }
#[inline] #[doc(hidden)] pub fn prune_static_scales(ps: &mut PaintState, scene: &Scene) { if ps.static_scales.as_slot().is_some() { (table().prune_static_scales)(ps, scene); } }
#[inline] #[doc(hidden)] pub fn record_static_scale_target(ps: &mut PaintState, id: NodeId, target: f32) { (table().record_static_scale_target)(ps, id, target) }
#[inline] #[doc(hidden)] pub fn prune_caches(ps: &mut PaintState, has_cache: bool, scene: &Scene, resident_caches: &mut HashMap<u64, u64>) { (table().prune_caches)(ps, has_cache, scene, resident_caches) }
#[inline] #[doc(hidden)] pub fn begin_frame(ps: &mut PaintState) { (table().begin_frame)(ps) }
#[inline] #[doc(hidden)] pub fn record_moved_one(ps: &mut PaintState, id: NodeId) { if ps.keep.as_slot().is_some() { (table().record_moved_one)(ps, id); } }
#[inline] #[doc(hidden)] pub fn record_moved_slice(ps: &mut PaintState, ids: &[NodeId]) { if !ids.is_empty() && ps.keep.as_slot().is_some() { (table().record_moved_slice)(ps, ids); } }
#[inline] #[doc(hidden)] pub fn note_cycle_other_deadline(ps: &mut PaintState) { if ps.keep.as_slot().is_some() { (table().note_cycle_other_deadline)(ps); } }
#[inline] #[doc(hidden)] pub fn take_cycle_check_clock(ps: &mut PaintState) -> Option<f64> { if ps.keep.as_slot().is_none() { return None; } (table().take_cycle_check_clock)(ps) }
#[inline] #[doc(hidden)] pub fn take_cycle_check_t(ps: &mut PaintState) -> Option<f64> { if ps.keep.as_slot().is_none() { return None; } (table().take_cycle_check_t)(ps) }
#[inline] #[doc(hidden)] pub fn scratch_retained_bytes(ps: &PaintState) -> usize {
    (table().scratch_retained_bytes)(ps)
        .saturating_add(ps.isolated_scaled_paint.as_deref().map_or(0, scaled_paint_heap_bytes))
}
#[inline] #[doc(hidden)] pub fn release_hidden(ps: &mut PaintState) {
    ps.isolated_scaled_paint = None;
    (table().release_hidden)(ps)
}
#[inline] #[doc(hidden)] pub fn idle_paint_state_ready(ps: &PaintState) -> bool { (table().idle_paint_state_ready)(ps) }
#[inline] #[doc(hidden)] pub fn idle_paint_state_ready_ignoring_moved(ps: &PaintState) -> bool { (table().idle_paint_state_ready_ignoring_moved)(ps) }
#[inline] #[doc(hidden)] pub fn material_flags_bits(ps: &PaintState) -> u8 { (table().material_flags_bits)(ps) }
#[inline] #[doc(hidden)] pub fn keep_off_once(ps: &PaintState) -> bool { ps.keep.as_slot().is_some() && (table().keep_off_once)(ps) }
#[inline] #[doc(hidden)] pub fn advance_keep_frame(ps: &mut PaintState) { (table().advance_keep_frame)(ps) }
#[inline] #[doc(hidden)] pub fn record_idle_skip_hits(ps: &mut PaintState, node_count: usize) { (table().record_idle_skip_hits)(ps, node_count) }
#[inline] #[doc(hidden)] pub fn note_unresolved_anchor(ps: &mut PaintState, path: &str, key: &str) -> bool { (table().note_unresolved_anchor)(ps, path, key) }
#[inline] #[doc(hidden)] pub fn is_snapshot(ps: &PaintState) -> bool { ps.fast.as_slot().is_some() && (table().is_snapshot)(ps) }
#[allow(clippy::too_many_arguments)]
#[inline] #[doc(hidden)] pub fn draw_text_flights(ps: &mut PaintState, flights: &mut Vec<TextFlight>, nodes: &[Node], geom: types::NodeGeom<'_>, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool { (table().draw_text_flights)(ps, flights, nodes, geom, scene, text, images, instances, s, now, reduced, viewport) }
#[inline] #[doc(hidden)] pub fn has_dirty_versioned_shape(rt: &RuntimeCore) -> bool { (table().has_dirty_versioned_shape)(rt) }
#[inline] #[doc(hidden)] pub fn repaint_dirty_versioned_shapes(rt: &mut RuntimeCore) -> bool { (table().repaint_dirty_versioned_shapes)(rt) }
#[inline] #[doc(hidden)] pub fn note_upload_prefix_submitted(rt: &mut RuntimeCore, paint: u64, proof: Option<UploadPrefixProof>, len: usize) { (table().note_upload_prefix_submitted)(rt, paint, proof, len) }
#[inline] #[doc(hidden)] pub fn restore_unchanged_upload_prefix(rt: &mut RuntimeCore) { (table().restore_unchanged_upload_prefix)(rt) }
#[inline] #[doc(hidden)] pub fn upload_baseline_paint(rt: &RuntimeCore, looped: bool) -> u64 { (table().upload_baseline_paint)(rt, looped) }
#[inline] #[doc(hidden)] pub fn instances_digest_key(rt: &RuntimeCore) -> (u64, u64, u64, usize) { (table().instances_digest_key)(rt) }
#[inline] #[doc(hidden)] pub fn loop_step_into(rt: &mut RuntimeCore, dt: f64, out: &mut Vec<u32>) -> Result<(), &'static str> { (table().loop_step_into)(rt, dt, out) }
#[inline] #[doc(hidden)] pub fn needs_gpu_element_label(rt: &RuntimeCore, why: crate::render::cpu_boot::NeedsGpu, instance_index: Option<usize>) -> Option<String> { (table().needs_gpu_element_label)(rt, why, instance_index) }
