//! Independent lazy `OnceLock` paint sub-tables for retained presentation and optional element
//! subsystems (vector/shape, video/media, icon, selectable text, and native-view control).
//!
//! Paint-only callbacks whose signatures name types moving into `crates/rune-runtime-paint` live
//! in `runtime::paint::hooks` rather than here. Companion sub-tables should be registered strictly
//! before the primary subsystem hook gate so any reader observing the gate sees populated handlers.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_motion::{NodeId, Scene, Vec2};

use crate::color::Color;
use crate::present::{
    ArmedPoseLayer, FrameId, PosePlan, PoseRejectReason, PoseTelemetry, PresentBridge, PresentRect,
};
use crate::render::Instance;
#[cfg(feature = "media")]
use crate::runtime::HashMap;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use crate::runtime::paint::state::TextLeaf;
use crate::runtime::paint::state::{LeafBox, PaintState};
use crate::runtime::{AppDriver, RuntimeCore, types};
use crate::text::TextSystem;

use super::load_slot;

fn default_ensure_present_bridge(rt: &mut RuntimeCore, prefer_threaded: bool) -> &mut PresentBridge {
    rune_core::render_used::mark_retained_layer();
    let vp = PresentRect::new(0.0, 0.0, rt.viewport.0, rt.viewport.1);
    let scale = rt.env.scale;
    let virtual_clock = rt.wall_start.is_none();
    let wall_start = rt.wall_start;
    rt.paint
        .present
        .get_or_insert_with(|| {
            let epoch = wall_start.unwrap_or_else(crate::time::now);
            Box::new(PresentBridge::new_latched(
                vp,
                scale,
                virtual_clock,
                prefer_threaded,
                epoch,
            ))
        })
        .as_mut()
}

/// Lazy dispatch table for retained-layer presentation and GPU pose-only scroll entrypoints.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct RetainedPresentHooks {
    #[doc(hidden)] pub has_presenter: fn(&PaintState) -> bool,
    #[doc(hidden)] pub has_active_retained_layers: fn(&PaintState) -> bool,
    #[doc(hidden)] pub present_clock_s: fn(&RuntimeCore) -> f64,
    #[doc(hidden)] pub present_event_time_s: fn(&RuntimeCore) -> f64,
    #[doc(hidden)] pub ensure_present_bridge: fn(&mut RuntimeCore, bool) -> &mut PresentBridge,
    #[doc(hidden)] pub retained_scroll_observers_settled: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub can_pose_only_frame: fn(&RuntimeCore) -> Result<(), PoseRejectReason>,
    #[doc(hidden)] pub step_retained_pose_only: fn(&mut RuntimeCore, [u32; 2], u64, u64) -> Result<PosePlan, PoseRejectReason>,
    #[doc(hidden)] pub step_retained_present_after_motion: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub sync_retained_present_for_upload: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub verify_armed_virtual_window_live_for_slide: fn(&RuntimeCore, &ArmedPoseLayer, Option<(f64, f64)>) -> Result<(), PoseRejectReason>,
    #[doc(hidden)] pub viewport_allows_pose_only_scroll: fn(&RuntimeCore, NodeId) -> bool,
    #[doc(hidden)] pub present_pose_telemetry: fn(&RuntimeCore) -> PoseTelemetry,
    #[doc(hidden)] pub sync_captured_drawn_rects_latest: fn(&RuntimeCore),
    #[doc(hidden)] pub finish_retained_pose_wheel_burst: fn(&mut RuntimeCore),
    #[doc(hidden)] pub note_wheel_rejected_for_pose: fn(&mut RuntimeCore, PoseRejectReason),
    #[doc(hidden)] pub request_lazy_pose_arm_for_passthrough_wheel: fn(&mut RuntimeCore, NodeId),
    #[doc(hidden)] pub request_lazy_pose_arm_for_touch_coast: fn(&mut RuntimeCore, NodeId),
    #[doc(hidden)] pub route_programmatic_scroll_to_retained_pose: fn(&mut RuntimeCore, NodeId, Vec2, bool, bool) -> bool,
    #[doc(hidden)] pub route_touch_scroll_to_retained_pose: fn(&mut RuntimeCore, NodeId, Option<(f64, f64)>) -> bool,
    #[doc(hidden)] pub route_wheel_notch_to_retained_pose: fn(&mut RuntimeCore, NodeId, f64, bool) -> bool,
    #[doc(hidden)] pub route_wheel_to_retained_pose: fn(&mut RuntimeCore, NodeId, Vec2, Vec2, bool) -> bool,
    #[doc(hidden)] pub sync_presented_scroll_chrome_for_input: fn(&mut RuntimeCore),
    #[doc(hidden)] pub lazy_pose_arm_viewport: fn(&RuntimeCore) -> Option<NodeId>,
    #[doc(hidden)] pub invalidate_pose_for_programmatic_scroll: fn(&mut RuntimeCore),
    #[doc(hidden)] pub wants_pending_pose_arm: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub armed_pose_idle_unchanged: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub can_pose_only_frame_ignoring_poll: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub can_pre_poll_for_pose: fn(&RuntimeCore, bool) -> bool,
    #[doc(hidden)] pub clear_retained_pose_chrome_watch: fn(&mut RuntimeCore),
    #[doc(hidden)] pub dirty_images_safe_for_pose_only: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub invalidate_armed_pose_from_host: fn(&mut RuntimeCore, PoseRejectReason),
    #[doc(hidden)] pub pre_poll_for_pose: fn(&mut RuntimeCore, &mut dyn AppDriver) -> bool,
    #[doc(hidden)] pub reconcile_retired_pose_frame: fn(&mut RuntimeCore),
    #[doc(hidden)] pub record_pose_gate_rejection: fn(&mut RuntimeCore, bool, bool, Result<(), PoseRejectReason>, bool, bool),
    #[doc(hidden)] pub retire_and_reconcile_failed_pose: fn(&mut RuntimeCore, FrameId, PoseRejectReason),
    #[doc(hidden)] pub step_retained_pose_only_with_driver: fn(&mut RuntimeCore, &mut dyn AppDriver, [u32; 2], u64, u64) -> Result<PosePlan, PoseRejectReason>,
    #[doc(hidden)] pub has_busy_retained_layers: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_pending_present_confirmations: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub has_uncomposited_retained_frame: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub last_composited_present_frame_id: fn(&RuntimeCore) -> Option<FrameId>,
    #[doc(hidden)] pub retained_present_animating: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub retained_present_wake_deadline: fn(&RuntimeCore) -> Option<crate::time::Instant>,
    #[doc(hidden)] pub has_continuous_pose_blocker: fn(&RuntimeCore) -> bool,
}

#[doc(hidden)]
pub const DEFAULT_RETAINED_PRESENT_HOOKS: RetainedPresentHooks = RetainedPresentHooks {
    has_presenter: |_| false,
    has_active_retained_layers: |_| false,
    present_clock_s: |rt| rt.clock,
    present_event_time_s: |rt| rt.clock,
    ensure_present_bridge: default_ensure_present_bridge,
    retained_scroll_observers_settled: |_| true,
    can_pose_only_frame: |_| Err(PoseRejectReason::NoArmedLayer),
    step_retained_pose_only: |_, _, _, _| Err(PoseRejectReason::NoArmedLayer),
    step_retained_present_after_motion: |_| false,
    sync_retained_present_for_upload: |_| false,
    verify_armed_virtual_window_live_for_slide: |_, _, _| Err(PoseRejectReason::NoArmedLayer),
    viewport_allows_pose_only_scroll: |_, _| false,
    present_pose_telemetry: |_| PoseTelemetry::default(),
    sync_captured_drawn_rects_latest: |_| {},
    finish_retained_pose_wheel_burst: |_| {},
    note_wheel_rejected_for_pose: |_, _| {},
    request_lazy_pose_arm_for_passthrough_wheel: |_, _| {},
    request_lazy_pose_arm_for_touch_coast: |_, _| {},
    route_programmatic_scroll_to_retained_pose: |_, _, _, _, _| false,
    route_touch_scroll_to_retained_pose: |_, _, _| false,
    route_wheel_notch_to_retained_pose: |_, _, _, _| false,
    route_wheel_to_retained_pose: |_, _, _, _, _| false,
    sync_presented_scroll_chrome_for_input: |_| {},
    lazy_pose_arm_viewport: |_| None,
    invalidate_pose_for_programmatic_scroll: |_| {},
    wants_pending_pose_arm: |_| false,
    armed_pose_idle_unchanged: |_| false,
    can_pose_only_frame_ignoring_poll: |_| false,
    can_pre_poll_for_pose: |_, _| false,
    clear_retained_pose_chrome_watch: |_| {},
    dirty_images_safe_for_pose_only: |_| false,
    invalidate_armed_pose_from_host: |_, _| {},
    pre_poll_for_pose: |_, _| true,
    reconcile_retired_pose_frame: |_| {},
    record_pose_gate_rejection: |_, _, _, _, _, _| {},
    retire_and_reconcile_failed_pose: |_, _, _| {},
    step_retained_pose_only_with_driver: |_, _, _, _, _| Err(PoseRejectReason::NoArmedLayer),
    has_busy_retained_layers: |_| false,
    has_pending_present_confirmations: |_| false,
    has_uncomposited_retained_frame: |_| false,
    last_composited_present_frame_id: |_| None,
    retained_present_animating: |_| false,
    retained_present_wake_deadline: |_| None,
    has_continuous_pose_blocker: |_| true,
};

static RETAINED_PRESENT_HOOK: OnceLock<RetainedPresentHooks> = OnceLock::new();
static RETAINED_PRESENT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)]
pub fn register_retained_present_bootstrap(boot: fn()) {
    RETAINED_PRESENT_BOOTSTRAP.set(boot).ok();
}

#[doc(hidden)]
pub fn register_retained_present(hooks: RetainedPresentHooks) -> &'static RetainedPresentHooks {
    RETAINED_PRESENT_HOOK.get_or_init(|| hooks)
}

#[cold]
#[inline(never)]
fn retained_present() -> &'static RetainedPresentHooks {
    load_slot(
        &RETAINED_PRESENT_HOOK,
        &RETAINED_PRESENT_BOOTSTRAP,
        &DEFAULT_RETAINED_PRESENT_HOOKS,
    )
}

/// Core-facing paint callbacks populating [`super::super::VectorHooks`] on first vector/shape use.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct VectorPaintHooks {
    #[doc(hidden)] pub clear_stroke_cache: fn(),
    #[doc(hidden)] pub trim_stroke_cache: fn(),
    #[doc(hidden)] pub try_splice_active_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_passive_frame: fn(&mut RuntimeCore) -> bool,
}

#[doc(hidden)]
pub const DEFAULT_VECTOR_PAINT_HOOKS: VectorPaintHooks = VectorPaintHooks {
    clear_stroke_cache: || {},
    trim_stroke_cache: || {},
    try_splice_active_shapes: |_| false,
    try_splice_dirty_versioned_shapes: |_| false,
    try_splice_passive_frame: |_| false,
};

static VECTOR_PAINT_HOOK: OnceLock<VectorPaintHooks> = OnceLock::new();
static VECTOR_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)]
pub fn register_vector_bootstrap(boot: fn()) {
    VECTOR_PAINT_BOOTSTRAP.set(boot).ok();
}

#[doc(hidden)]
pub fn register_vector_paint(hooks: VectorPaintHooks) -> &'static VectorPaintHooks {
    VECTOR_PAINT_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
#[doc(hidden)]
pub fn vector_paint() -> &'static VectorPaintHooks {
    load_slot(
        &VECTOR_PAINT_HOOK,
        &VECTOR_PAINT_BOOTSTRAP,
        &DEFAULT_VECTOR_PAINT_HOOKS,
    )
}

/// Core-facing paint callbacks populating [`super::super::VideoHooks`] on first media use.
#[cfg(feature = "media")]
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct VideoPaintHooks {
    #[doc(hidden)] pub has_pull_video: fn(&[crate::native_surface::SurfaceDraw]) -> bool,
    #[doc(hidden)] pub inspect_videos: fn(&[types::Node]) -> HashMap<String, crate::native_surface::Snapshot>,
}

#[cfg(feature = "media")]
#[doc(hidden)]
pub const DEFAULT_VIDEO_PAINT_HOOKS: VideoPaintHooks = VideoPaintHooks {
    has_pull_video: |_| false,
    inspect_videos: |_| HashMap::default(),
};

#[cfg(feature = "media")]
static VIDEO_PAINT_HOOK: OnceLock<VideoPaintHooks> = OnceLock::new();
#[cfg(feature = "media")]
static VIDEO_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_video_bootstrap(boot: fn()) {
    VIDEO_PAINT_BOOTSTRAP.set(boot).ok();
}

#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_video_paint(hooks: VideoPaintHooks) -> &'static VideoPaintHooks {
    VIDEO_PAINT_HOOK.get_or_init(|| hooks)
}

#[cfg(feature = "media")]
#[inline(always)]
#[doc(hidden)]
pub fn video_paint() -> &'static VideoPaintHooks {
    load_slot(
        &VIDEO_PAINT_HOOK,
        &VIDEO_PAINT_BOOTSTRAP,
        &DEFAULT_VIDEO_PAINT_HOOKS,
    )
}

/// Core-facing paint callbacks populating [`super::super::icon::IconHooks`] on first icon use.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct IconPaintHooks {
    #[doc(hidden)] pub paint_leaf_icon: fn(&mut RuntimeCore, usize, &LeafBox, &crate::text::IconSource, f32, Color),
    #[doc(hidden)] pub icon_slots_ready: fn(&RuntimeCore) -> bool,
    #[doc(hidden)] pub predict_icon_slots: fn(&mut RuntimeCore, f64, &mut [Instance]),
    #[doc(hidden)] pub sample_icon_slots: fn(&mut RuntimeCore, &mut Vec<u32>) -> Option<f64>,
    #[doc(hidden)] pub node_has_live_animated_icon: fn(&mut TextSystem, &Scene, &PaintState, f64, &types::Node) -> bool,
}

#[doc(hidden)]
pub const DEFAULT_ICON_PAINT_HOOKS: IconPaintHooks = IconPaintHooks {
    paint_leaf_icon: |_, _, _, _, _, _| {},
    icon_slots_ready: |_| true,
    predict_icon_slots: |_, _, _| {},
    sample_icon_slots: |_, _| None,
    node_has_live_animated_icon: |_, _, _, _, _| false,
};

static ICON_PAINT_HOOK: OnceLock<IconPaintHooks> = OnceLock::new();
static ICON_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)]
pub fn register_icon_bootstrap(boot: fn()) {
    ICON_PAINT_BOOTSTRAP.set(boot).ok();
}

#[doc(hidden)]
pub fn register_icon_paint(hooks: IconPaintHooks) -> &'static IconPaintHooks {
    ICON_PAINT_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
#[doc(hidden)]
pub fn icon_paint() -> &'static IconPaintHooks {
    load_slot(
        &ICON_PAINT_HOOK,
        &ICON_PAINT_BOOTSTRAP,
        &DEFAULT_ICON_PAINT_HOOKS,
    )
}

/// Paint-side callback populating [`super::super::selection::SelectionHooks`] on first use.
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct SelectionPaintHooks {
    #[doc(hidden)] pub paint_selectable_text: fn(&mut RuntimeCore, &mut TextLeaf, &[(usize, usize, usize)], &[(usize, usize, usize)]),
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub const DEFAULT_SELECTION_PAINT_HOOKS: SelectionPaintHooks = SelectionPaintHooks {
    paint_selectable_text: |_, _, _, _| {},
};

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_PAINT_HOOK: OnceLock<SelectionPaintHooks> = OnceLock::new();
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn register_selection_bootstrap(boot: fn()) {
    SELECTION_PAINT_BOOTSTRAP.set(boot).ok();
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn register_selection_paint(hooks: SelectionPaintHooks) -> &'static SelectionPaintHooks {
    SELECTION_PAINT_HOOK.get_or_init(|| hooks)
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[inline(always)]
#[doc(hidden)]
pub fn selection_paint() -> &'static SelectionPaintHooks {
    load_slot(
        &SELECTION_PAINT_HOOK,
        &SELECTION_PAINT_BOOTSTRAP,
        &DEFAULT_SELECTION_PAINT_HOOKS,
    )
}

/// Registration and test-probe callbacks for `paint::native_view`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct NativeViewPaintControl {
    #[doc(hidden)] pub register: fn(),
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub is_registered: fn() -> bool,
}

#[doc(hidden)]
pub const DEFAULT_NATIVE_VIEW_CONTROL: NativeViewPaintControl = NativeViewPaintControl {
    register: || {},
    #[cfg(any(test, feature = "test-helpers"))]
    is_registered: || false,
};

static NATIVE_VIEW_CONTROL: OnceLock<NativeViewPaintControl> = OnceLock::new();
static NATIVE_VIEW_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[doc(hidden)]
pub fn register_native_view_bootstrap(boot: fn()) {
    NATIVE_VIEW_BOOTSTRAP.set(boot).ok();
}

#[doc(hidden)]
pub fn register_native_view_control(
    control: NativeViewPaintControl,
) -> &'static NativeViewPaintControl {
    NATIVE_VIEW_CONTROL.get_or_init(|| control)
}

#[cold]
#[inline(never)]
fn native_view_control() -> &'static NativeViewPaintControl {
    load_slot(
        &NATIVE_VIEW_CONTROL,
        &NATIVE_VIEW_BOOTSTRAP,
        &DEFAULT_NATIVE_VIEW_CONTROL,
    )
}

/// Registers the `El::native_view` paint hook table lazily on first `NativeView` construction.
#[inline]
#[doc(hidden)]
pub fn register_native_view_paint() {
    (native_view_control().register)();
}

/// Returns whether the `El::native_view` paint hook table has been registered.
#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn native_view_paint_hook_registered() -> bool {
    (native_view_control().is_registered)()
}

// ---------------------------------------------------------------------------
// Lazy `RetainedPresentHooks` forwarders
// ---------------------------------------------------------------------------

#[inline] #[doc(hidden)] pub fn has_presenter(ps: &PaintState) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().has_presenter)(ps) }
#[inline] #[doc(hidden)] pub fn has_active_retained_layers(ps: &PaintState) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().has_active_retained_layers)(ps) }
#[inline] #[doc(hidden)] pub fn present_clock_s(rt: &RuntimeCore) -> f64 { if !rune_core::render_used::retained_layer_used() { return rt.clock; } (retained_present().present_clock_s)(rt) }
#[inline] #[doc(hidden)] pub fn present_event_time_s(rt: &RuntimeCore) -> f64 { if !rune_core::render_used::retained_layer_used() { return rt.clock; } (retained_present().present_event_time_s)(rt) }
#[inline] #[doc(hidden)] pub fn ensure_present_bridge(rt: &mut RuntimeCore, prefer_threaded: bool) -> &mut PresentBridge { (retained_present().ensure_present_bridge)(rt, prefer_threaded) }
#[inline] #[doc(hidden)] pub fn retained_scroll_observers_settled(rt: &RuntimeCore) -> bool { if !rune_core::render_used::retained_layer_used() { return true; } (retained_present().retained_scroll_observers_settled)(rt) }
#[inline] #[doc(hidden)] pub fn can_pose_only_frame(rt: &RuntimeCore) -> Result<(), PoseRejectReason> { if !rune_core::render_used::retained_layer_used() { return Err(PoseRejectReason::NoArmedLayer); } (retained_present().can_pose_only_frame)(rt) }
#[inline] #[doc(hidden)] pub fn step_retained_pose_only(rt: &mut RuntimeCore, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { if !rune_core::render_used::retained_layer_used() { return Err(PoseRejectReason::NoArmedLayer); } (retained_present().step_retained_pose_only)(rt, target_size_px, atlas_epoch, binding_epoch) }
#[inline] #[doc(hidden)] pub fn step_retained_present_after_motion(rt: &mut RuntimeCore) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().step_retained_present_after_motion)(rt) }
#[inline] #[doc(hidden)] pub fn sync_retained_present_for_upload(rt: &mut RuntimeCore) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().sync_retained_present_for_upload)(rt) }
#[inline] #[doc(hidden)] pub fn verify_armed_virtual_window_live_for_slide(rt: &RuntimeCore, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>) -> Result<(), PoseRejectReason> { if !rune_core::render_used::retained_layer_used() { return Err(PoseRejectReason::NoArmedLayer); } (retained_present().verify_armed_virtual_window_live_for_slide)(rt, armed, candidate_scroll) }
#[inline] #[doc(hidden)] pub fn viewport_allows_pose_only_scroll(rt: &RuntimeCore, viewport_id: NodeId) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().viewport_allows_pose_only_scroll)(rt, viewport_id) }
#[inline] #[doc(hidden)] pub fn present_pose_telemetry(rt: &RuntimeCore) -> PoseTelemetry { if !rune_core::render_used::retained_layer_used() { return PoseTelemetry::default(); } (retained_present().present_pose_telemetry)(rt) }
#[inline] #[doc(hidden)] pub fn sync_captured_drawn_rects_latest(rt: &RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().sync_captured_drawn_rects_latest)(rt); } }
#[inline] #[doc(hidden)] pub fn finish_retained_pose_wheel_burst(rt: &mut RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().finish_retained_pose_wheel_burst)(rt); } }
#[inline] #[doc(hidden)] pub fn note_wheel_rejected_for_pose(rt: &mut RuntimeCore, reason: PoseRejectReason) { if rune_core::render_used::retained_layer_used() { (retained_present().note_wheel_rejected_for_pose)(rt, reason); } }
#[inline] #[doc(hidden)] pub fn request_lazy_pose_arm_for_passthrough_wheel(rt: &mut RuntimeCore, viewport_id: NodeId) { if rune_core::render_used::retained_layer_used() { (retained_present().request_lazy_pose_arm_for_passthrough_wheel)(rt, viewport_id); } }
#[inline] #[doc(hidden)] pub fn request_lazy_pose_arm_for_touch_coast(rt: &mut RuntimeCore, viewport_id: NodeId) { if rune_core::render_used::retained_layer_used() { (retained_present().request_lazy_pose_arm_for_touch_coast)(rt, viewport_id); } }
#[inline] #[doc(hidden)] pub fn route_programmatic_scroll_to_retained_pose(rt: &mut RuntimeCore, viewport_id: NodeId, new_offset: Vec2, moved: bool, no_structural_mutation: bool) -> bool { (retained_present().route_programmatic_scroll_to_retained_pose)(rt, viewport_id, new_offset, moved, no_structural_mutation) }
#[inline] #[doc(hidden)] pub fn route_touch_scroll_to_retained_pose(rt: &mut RuntimeCore, viewport_id: NodeId, before_offset: Option<(f64, f64)>) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().route_touch_scroll_to_retained_pose)(rt, viewport_id, before_offset) }
#[inline] #[doc(hidden)] pub fn route_wheel_notch_to_retained_pose(rt: &mut RuntimeCore, viewport_id: NodeId, aim_y: f64, moved: bool) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().route_wheel_notch_to_retained_pose)(rt, viewport_id, aim_y, moved) }
#[inline] #[doc(hidden)] pub fn route_wheel_to_retained_pose(rt: &mut RuntimeCore, viewport_id: NodeId, new_offset: Vec2, residual_delta: Vec2, moved: bool) -> bool { if !rune_core::render_used::retained_layer_used() { return false; } (retained_present().route_wheel_to_retained_pose)(rt, viewport_id, new_offset, residual_delta, moved) }
#[inline] #[doc(hidden)] pub fn sync_presented_scroll_chrome_for_input(rt: &mut RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().sync_presented_scroll_chrome_for_input)(rt); } }
#[inline] #[doc(hidden)] pub fn lazy_pose_arm_viewport(rt: &RuntimeCore) -> Option<NodeId> { if !rune_core::render_used::retained_layer_used() { return None; } (retained_present().lazy_pose_arm_viewport)(rt) }
#[inline] #[doc(hidden)] pub fn invalidate_pose_for_programmatic_scroll(rt: &mut RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().invalidate_pose_for_programmatic_scroll)(rt); } }
#[inline] #[doc(hidden)] pub fn wants_pending_pose_arm(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().wants_pending_pose_arm)(rt) }
#[inline] #[doc(hidden)] pub fn armed_pose_idle_unchanged(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().armed_pose_idle_unchanged)(rt) }
#[inline] #[doc(hidden)] pub fn can_pose_only_frame_ignoring_poll(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().can_pose_only_frame_ignoring_poll)(rt) }
#[inline] #[doc(hidden)] pub fn can_pre_poll_for_pose(rt: &RuntimeCore, app_wake_pending: bool) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().can_pre_poll_for_pose)(rt, app_wake_pending) }
#[inline] #[doc(hidden)] pub fn clear_retained_pose_chrome_watch(rt: &mut RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().clear_retained_pose_chrome_watch)(rt); } }
#[inline] #[doc(hidden)] pub fn dirty_images_safe_for_pose_only(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().dirty_images_safe_for_pose_only)(rt) }
#[inline] #[doc(hidden)] pub fn invalidate_armed_pose_from_host(rt: &mut RuntimeCore, reason: PoseRejectReason) { if rune_core::render_used::retained_layer_used() { (retained_present().invalidate_armed_pose_from_host)(rt, reason); } }
#[inline] #[doc(hidden)] pub fn pre_poll_for_pose(rt: &mut RuntimeCore, app: &mut dyn AppDriver) -> bool { if !rune_core::render_used::retained_layer_used() { return true; } (retained_present().pre_poll_for_pose)(rt, app) }
#[inline] #[doc(hidden)] pub fn reconcile_retired_pose_frame(rt: &mut RuntimeCore) { if rune_core::render_used::retained_layer_used() { (retained_present().reconcile_retired_pose_frame)(rt); } }
#[allow(clippy::too_many_arguments)]
#[inline] #[doc(hidden)] pub fn record_pose_gate_rejection(rt: &mut RuntimeCore, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool) { if rune_core::render_used::retained_layer_used() { (retained_present().record_pose_gate_rejection)(rt, wheel_only, other_input, runtime_pose, resize_or_moving, comp_or_srgb); } }
#[inline] #[doc(hidden)] pub fn retire_and_reconcile_failed_pose(rt: &mut RuntimeCore, encoded_frame_id: FrameId, reason: PoseRejectReason) { if rune_core::render_used::retained_layer_used() { (retained_present().retire_and_reconcile_failed_pose)(rt, encoded_frame_id, reason); } }
#[inline] #[doc(hidden)] pub fn step_retained_pose_only_with_driver(rt: &mut RuntimeCore, app: &mut dyn AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason> { if !rune_core::render_used::retained_layer_used() { return Err(PoseRejectReason::NoArmedLayer); } (retained_present().step_retained_pose_only_with_driver)(rt, app, target_size_px, atlas_epoch, binding_epoch) }
#[inline] #[doc(hidden)] pub fn has_busy_retained_layers(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().has_busy_retained_layers)(rt) }
#[inline] #[doc(hidden)] pub fn has_pending_present_confirmations(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().has_pending_present_confirmations)(rt) }
#[inline] #[doc(hidden)] pub fn has_uncomposited_retained_frame(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().has_uncomposited_retained_frame)(rt) }
#[inline] #[doc(hidden)] pub fn last_composited_present_frame_id(rt: &RuntimeCore) -> Option<FrameId> { if !rune_core::render_used::retained_layer_used() { return None; } (retained_present().last_composited_present_frame_id)(rt) }
#[inline] #[doc(hidden)] pub fn retained_present_animating(rt: &RuntimeCore) -> bool { rune_core::render_used::retained_layer_used() && (retained_present().retained_present_animating)(rt) }
#[inline] #[doc(hidden)] pub fn retained_present_wake_deadline(rt: &RuntimeCore) -> Option<crate::time::Instant> { if !rune_core::render_used::retained_layer_used() { return None; } (retained_present().retained_present_wake_deadline)(rt) }
#[inline] #[doc(hidden)] pub fn has_continuous_pose_blocker(rt: &RuntimeCore) -> bool { !rune_core::render_used::retained_layer_used() || (retained_present().has_continuous_pose_blocker)(rt) }
