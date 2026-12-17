//! Lazy `OnceLock` function-pointer dispatch tables decoupling `runtime::{frame, api, hooks}` from
//! concrete paint implementations ahead of extracting `rune-runtime-paint`.
//!
//! While the paint modules still reside in `rune-runtime`, each slot invokes any registered
//! `OnceLock<fn()>` bootstrap first and falls back to the in-crate concrete paint functions on
//! first use so existing `rune` and `rune-runtime` callers keep identical behavior. Optional
//! subsystems (retained presentation, vector/shape, video/media, icon, custom shader, selectable
//! text paint, and native-view paint) keep independent lazy `OnceLock` slots so unused subsystems
//! remain eligible for Thin LTO dead-stripping. Callers that populate a primary hook table (such as
//! `VECTOR_HOOK`, `VIDEO_HOOK`, `ICON_HOOK`, `SHADER_HOOK`, or `SELECTION_HOOK`) read and publish
//! these companion paint slots before publishing the primary gate.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_motion::{NodeId, Scene};

use crate::color::Color;
use crate::flight::TextFlight;
use crate::present::{ArmedPoseLayer, PosePlan, PoseRejectReason, PoseTelemetry, PresentBridge};
use crate::render::{Instance, UploadPrefixProof};
#[cfg(any(feature = "media", test, feature = "test-helpers"))]
use crate::runtime::HashMap;
use crate::runtime::paint as paint_mod;
use crate::runtime::paint::state::PaintState;
use crate::runtime::{AppDriver, Node, RuntimeCore, SnapshotFrame, ViewDriver, types};
use crate::text::TextSystem;

#[cold]
#[inline(never)]
fn load_slot_cold<T>(
    slot: &'static OnceLock<T>,
    bootstrap: &'static OnceLock<fn()>,
    default: fn() -> T,
) -> &'static T {
    if let Some(boot) = bootstrap.get() {
        boot();
        if let Some(hooks) = slot.get() {
            return hooks;
        }
    }
    slot.get_or_init(default)
}

#[inline(always)]
fn load_slot<T>(
    slot: &'static OnceLock<T>,
    bootstrap: &'static OnceLock<fn()>,
    default: fn() -> T,
) -> &'static T {
    if let Some(hooks) = slot.get() {
        return hooks;
    }
    load_slot_cold(slot, bootstrap, default)
}

/// Core paint, snapshot, quiet-loop, text-fill, drag-preview, and upload-prefix dispatch table.
#[doc(hidden)]
pub struct PaintHooks {
    #[doc(hidden)]
    pub raster_check_on: fn() -> bool,
    #[doc(hidden)]
    pub build: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub frame_snapshot: fn(&mut RuntimeCore, &mut dyn AppDriver, f64) -> SnapshotFrame,
    #[doc(hidden)]
    pub step_headless: fn(&mut RuntimeCore, &mut dyn AppDriver, f64) -> bool,
    #[doc(hidden)]
    pub headless_shown_pixels_current: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_dirty_headless_shape: fn(&RuntimeCore, bool) -> bool,
    #[doc(hidden)]
    pub shape_painted_rev: fn(&RuntimeCore, NodeId, u32) -> Option<u64>,
    #[doc(hidden)]
    pub has_dirty_active_shape: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_dirty_passive_shape: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_dirty_shape_for_mode: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub quiet_scene_and_moved_clean: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_hard_caret_slot: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_running_painted_loop: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub quiet_moved_clean: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub has_dynamic_or_unowned_element_shader: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub quiet_loop_slots_eligible: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub try_patch_quiet_loops: fn(&mut RuntimeCore, bool) -> Option<bool>,
    #[doc(hidden)]
    pub sync_quiet_idle_upload_prefix: fn(&mut RuntimeCore, &[u32], (u64, usize)),
    #[doc(hidden)]
    pub upload_prefix_proof: fn(&RuntimeCore, bool) -> Option<UploadPrefixProof>,
    #[doc(hidden)]
    pub cycle_paint: fn(&RuntimeCore) -> (u64, Vec<u32>),
    #[doc(hidden)]
    pub paint_count: fn(&RuntimeCore) -> u64,
    #[doc(hidden)]
    pub paint_cycle_tick: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub loop_step: fn(&mut RuntimeCore, f64) -> Result<Vec<u32>, &'static str>,
    #[doc(hidden)]
    pub loop_step_checked: fn(&mut RuntimeCore, f64) -> Result<Vec<u32>, &'static str>,
    #[doc(hidden)]
    pub loop_check_on: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub loop_checked: fn(&mut RuntimeCore) -> Option<(usize, f32)>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub paints:
        fn(&RuntimeCore) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint>,
    #[doc(hidden)]
    pub app_drag_window_pointer: fn(&RuntimeCore) -> Option<(f32, f32)>,
    #[doc(hidden)]
    pub app_drag_view_dirty: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub sync_app_drag_preview: fn(&mut RuntimeCore, &dyn ViewDriver, bool),
    #[doc(hidden)]
    pub check_resting_raster: fn(&mut RuntimeCore),
    #[doc(hidden)]
    pub fill_text: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub step_retired_text: fn(&mut RuntimeCore, bool) -> bool,
    #[doc(hidden)]
    pub sync_scroll_observers_before_build: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        bool,
        bool,
        &mut u16,
        &mut Option<f64>,
        &mut bool,
    ) -> bool,
    #[doc(hidden)]
    pub idle_paint_state_ready: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub idle_paint_state_ready_ignoring_moved: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub material_flags_bits: fn(&PaintState) -> u8,
    #[doc(hidden)]
    pub keep_off_once: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub advance_keep_frame: fn(&mut PaintState),
    #[doc(hidden)]
    pub record_idle_skip_hits: fn(&mut PaintState, usize),
    #[doc(hidden)]
    pub is_snapshot: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub draw_text_flights: fn(
        &mut PaintState,
        &mut Vec<TextFlight>,
        &[Node],
        &types::NodeTables,
        &Scene,
        &mut TextSystem,
        &mut crate::pixels::ImageAtlas,
        &mut Vec<Instance>,
        f32,
        f64,
        bool,
        (f32, f32),
    ) -> bool,
}

static PAINT_HOOK: OnceLock<PaintHooks> = OnceLock::new();
static PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn default_paint_hooks() -> PaintHooks {
    PaintHooks {
        raster_check_on: paint_mod::raster_check::on,
        build: RuntimeCore::build,
        frame_snapshot: RuntimeCore::frame_snapshot,
        step_headless: RuntimeCore::step_headless,
        headless_shown_pixels_current: RuntimeCore::headless_shown_pixels_current,
        has_dirty_headless_shape: RuntimeCore::has_dirty_headless_shape,
        shape_painted_rev: RuntimeCore::shape_painted_rev,
        has_dirty_active_shape: RuntimeCore::has_dirty_active_shape,
        has_dirty_passive_shape: RuntimeCore::has_dirty_passive_shape,
        has_dirty_shape_for_mode: RuntimeCore::has_dirty_shape_for_mode,
        quiet_scene_and_moved_clean: RuntimeCore::quiet_scene_and_moved_clean,
        has_hard_caret_slot: RuntimeCore::has_hard_caret_slot,
        has_running_painted_loop: RuntimeCore::has_running_painted_loop,
        quiet_moved_clean: RuntimeCore::quiet_moved_clean,
        has_dynamic_or_unowned_element_shader: RuntimeCore::has_dynamic_or_unowned_element_shader,
        quiet_loop_slots_eligible: RuntimeCore::quiet_loop_slots_eligible,
        try_patch_quiet_loops: RuntimeCore::try_patch_quiet_loops,
        sync_quiet_idle_upload_prefix: RuntimeCore::sync_quiet_idle_upload_prefix,
        upload_prefix_proof: RuntimeCore::upload_prefix_proof,
        cycle_paint: RuntimeCore::cycle_paint,
        paint_count: RuntimeCore::paint_count,
        paint_cycle_tick: RuntimeCore::paint_cycle_tick,
        loop_step: RuntimeCore::loop_step,
        loop_step_checked: RuntimeCore::loop_step_checked,
        loop_check_on: RuntimeCore::loop_check_on,
        loop_checked: RuntimeCore::loop_checked,
        #[cfg(any(test, feature = "test-helpers"))]
        paints: RuntimeCore::paints,
        app_drag_window_pointer: RuntimeCore::app_drag_window_pointer,
        app_drag_view_dirty: RuntimeCore::app_drag_view_dirty,
        sync_app_drag_preview: RuntimeCore::sync_app_drag_preview,
        check_resting_raster: RuntimeCore::check_resting_raster,
        fill_text: RuntimeCore::fill_text,
        step_retired_text: RuntimeCore::step_retired_text,
        sync_scroll_observers_before_build: RuntimeCore::sync_scroll_observers_before_build,
        idle_paint_state_ready: PaintState::idle_paint_state_ready,
        idle_paint_state_ready_ignoring_moved: PaintState::idle_paint_state_ready_ignoring_moved,
        material_flags_bits: PaintState::material_flags_bits,
        keep_off_once: PaintState::keep_off_once,
        advance_keep_frame: PaintState::advance_keep_frame,
        record_idle_skip_hits: PaintState::record_idle_skip_hits,
        is_snapshot: PaintState::is_snapshot,
        draw_text_flights: PaintState::draw_text_flights,
    }
}

/// Registers the lazy bootstrap callback for [`PaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_bootstrap(boot: fn()) {
    PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`PaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register(hooks: PaintHooks) -> &'static PaintHooks {
    PAINT_HOOK.get_or_init(|| hooks)
}

#[inline(always)]
fn table() -> &'static PaintHooks {
    load_slot(&PAINT_HOOK, &PAINT_BOOTSTRAP, default_paint_hooks)
}

/// Lazy dispatch table for retained-layer presentation and GPU pose-only scroll entrypoints.
#[doc(hidden)]
pub struct RetainedPresentHooks {
    #[doc(hidden)]
    pub has_presenter: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub has_active_retained_layers: fn(&PaintState) -> bool,
    #[doc(hidden)]
    pub present_clock_s: fn(&RuntimeCore) -> f64,
    #[doc(hidden)]
    pub ensure_present_bridge: fn(&mut RuntimeCore, bool) -> &mut PresentBridge,
    #[doc(hidden)]
    pub retained_scroll_observers_settled: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub can_pose_only_frame: fn(&RuntimeCore) -> Result<(), PoseRejectReason>,
    #[doc(hidden)]
    pub step_retained_pose_only:
        fn(&mut RuntimeCore, [u32; 2], u64, u64) -> Result<PosePlan, PoseRejectReason>,
    #[doc(hidden)]
    pub step_retained_present_after_motion: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub sync_retained_present_for_upload: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub verify_armed_virtual_window_live_for_slide:
        fn(&RuntimeCore, &ArmedPoseLayer, Option<(f64, f64)>) -> Result<(), PoseRejectReason>,
    #[doc(hidden)]
    pub viewport_allows_pose_only_scroll: fn(&RuntimeCore, NodeId) -> bool,
    #[doc(hidden)]
    pub present_pose_telemetry: fn(&RuntimeCore) -> PoseTelemetry,
}

static RETAINED_PRESENT_HOOK: OnceLock<RetainedPresentHooks> = OnceLock::new();
static RETAINED_PRESENT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn default_retained_present_hooks() -> RetainedPresentHooks {
    RetainedPresentHooks {
        has_presenter: PaintState::has_presenter,
        has_active_retained_layers: PaintState::has_active_retained_layers,
        present_clock_s: RuntimeCore::present_clock_s,
        ensure_present_bridge: RuntimeCore::ensure_present_bridge,
        retained_scroll_observers_settled: RuntimeCore::retained_scroll_observers_settled,
        can_pose_only_frame: RuntimeCore::can_pose_only_frame,
        step_retained_pose_only: RuntimeCore::step_retained_pose_only,
        step_retained_present_after_motion: RuntimeCore::step_retained_present_after_motion,
        sync_retained_present_for_upload: RuntimeCore::sync_retained_present_for_upload,
        verify_armed_virtual_window_live_for_slide:
            RuntimeCore::verify_armed_virtual_window_live_for_slide,
        viewport_allows_pose_only_scroll: RuntimeCore::viewport_allows_pose_only_scroll,
        present_pose_telemetry: RuntimeCore::present_pose_telemetry,
    }
}

/// Registers the lazy bootstrap callback for [`RetainedPresentHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_retained_present_bootstrap(boot: fn()) {
    RETAINED_PRESENT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`RetainedPresentHooks`]; the first registration wins.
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
        default_retained_present_hooks,
    )
}

/// Paint-side callbacks populating [`super::VectorHooks`] on first vector/shape use.
#[doc(hidden)]
pub struct VectorPaintHooks {
    #[doc(hidden)]
    pub push_shape: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        [f32; 2],
        [f32; 2],
        f32,
        f32,
        paint_mod::shape::RectSnap,
        Option<(f32, [f32; 2])>,
        f32,
        bool,
        [f32; 4],
        [f32; 4],
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint_mod::shape::ShapeEmitFlags,
    #[doc(hidden)]
    pub push_rotated_box: fn(
        &mut Vec<Instance>,
        [f32; 4],
        [f32; 4],
        [f32; 4],
        [f32; 4],
        f32,
        f32,
        (f32, [f32; 2]),
        [f32; 4],
        [f32; 4],
    ),
    #[doc(hidden)]
    pub emit_shape_instances: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        &paint_mod::content::shape_patch::ShapeEmitArgs,
        f32,
        bool,
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint_mod::shape::ShapeEmitFlags,
    #[doc(hidden)]
    pub begin_stroke_frame: fn(),
    #[doc(hidden)]
    pub end_stroke_frame: fn(),
    #[doc(hidden)]
    pub clear_stroke_cache: fn(),
    #[doc(hidden)]
    pub trim_stroke_cache: fn(),
    #[doc(hidden)]
    pub try_splice_active_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub try_splice_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub try_splice_passive_frame: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)]
    pub plan_loop_shape_splices:
        fn(
            &mut RuntimeCore,
        ) -> Result<paint_mod::content::shape_patch::LoopShapePlan, &'static str>,
    #[doc(hidden)]
    pub predict_loop_shape_splices:
        fn(&mut RuntimeCore, paint_mod::content::shape_patch::LoopShapePlan, &mut [Instance]),
    #[doc(hidden)]
    pub apply_loop_shape_splices:
        fn(&mut RuntimeCore, paint_mod::content::shape_patch::LoopShapePlan),
}

static VECTOR_PAINT_HOOK: OnceLock<VectorPaintHooks> = OnceLock::new();
static VECTOR_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn default_vector_paint_hooks() -> VectorPaintHooks {
    VectorPaintHooks {
        push_shape: paint_mod::shape::push_shape,
        push_rotated_box: paint_mod::shape::push_rotated_box,
        emit_shape_instances: paint_mod::content::shape_patch::emit_shape_instances,
        begin_stroke_frame: paint_mod::shape::begin_stroke_frame,
        end_stroke_frame: paint_mod::shape::end_stroke_frame,
        clear_stroke_cache: paint_mod::shape::clear_stroke_cache,
        trim_stroke_cache: paint_mod::shape::trim_stroke_cache,
        try_splice_active_shapes: RuntimeCore::try_splice_active_shapes_impl,
        try_splice_dirty_versioned_shapes: RuntimeCore::try_splice_dirty_versioned_shapes_impl,
        try_splice_passive_frame: RuntimeCore::try_splice_passive_frame_impl,
        plan_loop_shape_splices: RuntimeCore::plan_loop_shape_splices_impl,
        predict_loop_shape_splices: RuntimeCore::predict_loop_shape_splices_impl,
        apply_loop_shape_splices: RuntimeCore::apply_loop_shape_splices_impl,
    }
}

/// Registers the lazy bootstrap callback for [`VectorPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_vector_bootstrap(boot: fn()) {
    VECTOR_PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`VectorPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_vector_paint(hooks: VectorPaintHooks) -> &'static VectorPaintHooks {
    VECTOR_PAINT_HOOK.get_or_init(|| hooks)
}

#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn vector_paint() -> &'static VectorPaintHooks {
    load_slot(
        &VECTOR_PAINT_HOOK,
        &VECTOR_PAINT_BOOTSTRAP,
        default_vector_paint_hooks,
    )
}

/// Paint-side callbacks populating [`super::VideoHooks`] on first video/native-surface use.
#[cfg(feature = "media")]
#[doc(hidden)]
pub struct VideoPaintHooks {
    #[doc(hidden)]
    pub paint_surface: fn(
        paint_mod::content::video::SurfacePaintCtx<'_>,
        &rune_core::hosted_surface::HostedSurface,
        paint_mod::content::video::SurfaceLeafArgs,
        crate::native_surface::Clock,
        &mut u64,
    ),
    #[doc(hidden)]
    pub snapshot_surface: fn(
        &mut RuntimeCore,
        usize,
        (f32, f32, f64),
        Option<&str>,
        crate::native_surface::Clock,
        &mut u64,
    ),
    #[doc(hidden)]
    pub fold_unpulled: fn(u64, &rune_core::hosted_surface::HostedSurface) -> u64,
    #[doc(hidden)]
    pub has_pull_video: fn(&[crate::native_surface::SurfaceDraw]) -> bool,
    #[doc(hidden)]
    pub inspect_videos: fn(&[types::Node]) -> HashMap<String, crate::native_surface::Snapshot>,
}

#[cfg(feature = "media")]
static VIDEO_PAINT_HOOK: OnceLock<VideoPaintHooks> = OnceLock::new();
#[cfg(feature = "media")]
static VIDEO_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[cfg(feature = "media")]
fn default_video_paint_hooks() -> VideoPaintHooks {
    VideoPaintHooks {
        paint_surface: paint_mod::content::video::paint_surface_leaf,
        snapshot_surface: paint_mod::content::video::snapshot_surface_leaf,
        fold_unpulled: paint_mod::content::video::fold_unpulled,
        has_pull_video: paint_mod::content::video::has_pull_video,
        inspect_videos: paint_mod::content::video::inspect_videos,
    }
}

/// Registers the lazy bootstrap callback for [`VideoPaintHooks`]; the first registration wins.
#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_video_bootstrap(boot: fn()) {
    VIDEO_PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`VideoPaintHooks`]; the first registration wins.
#[cfg(feature = "media")]
#[doc(hidden)]
pub fn register_video_paint(hooks: VideoPaintHooks) -> &'static VideoPaintHooks {
    VIDEO_PAINT_HOOK.get_or_init(|| hooks)
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn video_paint() -> &'static VideoPaintHooks {
    load_slot(
        &VIDEO_PAINT_HOOK,
        &VIDEO_PAINT_BOOTSTRAP,
        default_video_paint_hooks,
    )
}

/// Paint-side callbacks populating [`super::icon::IconHooks`] on first icon use.
#[doc(hidden)]
pub struct IconPaintHooks {
    #[doc(hidden)]
    pub paint_leaf_icon: fn(
        &mut RuntimeCore,
        usize,
        &paint_mod::content::LeafBox,
        &crate::text::IconSource,
        f32,
        Color,
    ),
    #[doc(hidden)]
    pub paint_inline_icon: fn(
        paint_mod::content::icon::IconPaint<'_>,
        &'static crate::text::Icon,
        u32,
        f32,
        [f32; 2],
        Color,
        crate::AnimRate,
        crate::AnimPlayback,
        u64,
    ),
    #[doc(hidden)]
    pub icon_slots_ready: fn(&RuntimeCore) -> bool,
    #[doc(hidden)]
    pub predict_icon_slots: fn(&mut RuntimeCore, f64, &mut [Instance]),
    #[doc(hidden)]
    pub sample_icon_slots: fn(&mut RuntimeCore, &mut Vec<u32>) -> Option<f64>,
    #[doc(hidden)]
    pub node_has_live_animated_icon:
        fn(&mut TextSystem, &Scene, &PaintState, f64, &types::Node) -> bool,
}

static ICON_PAINT_HOOK: OnceLock<IconPaintHooks> = OnceLock::new();
static ICON_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn paint_inline_icon_impl(
    mut target: paint_mod::content::icon::IconPaint<'_>,
    icon: &'static crate::text::Icon,
    px: u32,
    drawn: f32,
    at: [f32; 2],
    fg: Color,
    rate: crate::AnimRate,
    playback: crate::AnimPlayback,
    scope_id: u64,
) {
    target.inline(icon, px, drawn, at, fg, rate, playback, scope_id);
}

fn default_icon_paint_hooks() -> IconPaintHooks {
    IconPaintHooks {
        paint_leaf_icon: RuntimeCore::paint_leaf_icon,
        paint_inline_icon: paint_inline_icon_impl,
        icon_slots_ready: RuntimeCore::icon_slots_ready_impl,
        predict_icon_slots: RuntimeCore::predict_icon_slots_impl,
        sample_icon_slots: RuntimeCore::sample_icon_slots_impl,
        node_has_live_animated_icon: RuntimeCore::node_has_live_animated_icon_impl,
    }
}

/// Registers the lazy bootstrap callback for [`IconPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_icon_bootstrap(boot: fn()) {
    ICON_PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`IconPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_icon_paint(hooks: IconPaintHooks) -> &'static IconPaintHooks {
    ICON_PAINT_HOOK.get_or_init(|| hooks)
}

#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn icon_paint() -> &'static IconPaintHooks {
    load_slot(
        &ICON_PAINT_HOOK,
        &ICON_PAINT_BOOTSTRAP,
        default_icon_paint_hooks,
    )
}

/// Paint-side callback populating [`super::shader::ShaderHooks`] on first shader use.
#[doc(hidden)]
pub struct ShaderPaintHooks {
    #[doc(hidden)]
    pub emit_layer: fn(
        &mut RuntimeCore,
        &crate::el::ElementShader,
        paint_mod::content::shader::ShaderLayerArgs,
        &mut Instance,
    ),
}

static SHADER_PAINT_HOOK: OnceLock<ShaderPaintHooks> = OnceLock::new();
static SHADER_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn default_shader_paint_hooks() -> ShaderPaintHooks {
    ShaderPaintHooks {
        emit_layer: paint_mod::content::shader::emit_element_shader_layer,
    }
}

/// Registers the lazy bootstrap callback for [`ShaderPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_shader_bootstrap(boot: fn()) {
    SHADER_PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`ShaderPaintHooks`]; the first registration wins.
#[doc(hidden)]
pub fn register_shader_paint(hooks: ShaderPaintHooks) -> &'static ShaderPaintHooks {
    SHADER_PAINT_HOOK.get_or_init(|| hooks)
}

#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn shader_paint() -> &'static ShaderPaintHooks {
    load_slot(
        &SHADER_PAINT_HOOK,
        &SHADER_PAINT_BOOTSTRAP,
        default_shader_paint_hooks,
    )
}

/// Paint-side callback populating [`super::selection::SelectionHooks`] on first selection use.
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub struct SelectionPaintHooks {
    #[doc(hidden)]
    pub paint_selectable_text: fn(
        &mut RuntimeCore,
        &mut paint_mod::content::TextLeaf,
        &[(usize, usize, usize)],
        &[(usize, usize, usize)],
    ),
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_PAINT_HOOK: OnceLock<SelectionPaintHooks> = OnceLock::new();
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
static SELECTION_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
fn default_selection_paint_hooks() -> SelectionPaintHooks {
    SelectionPaintHooks {
        paint_selectable_text: RuntimeCore::paint_selectable_text_impl,
    }
}

/// Registers the lazy bootstrap callback for [`SelectionPaintHooks`]; the first registration wins.
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn register_selection_bootstrap(boot: fn()) {
    SELECTION_PAINT_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`SelectionPaintHooks`]; the first registration wins.
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn register_selection_paint(hooks: SelectionPaintHooks) -> &'static SelectionPaintHooks {
    SELECTION_PAINT_HOOK.get_or_init(|| hooks)
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn selection_paint() -> &'static SelectionPaintHooks {
    load_slot(
        &SELECTION_PAINT_HOOK,
        &SELECTION_PAINT_BOOTSTRAP,
        default_selection_paint_hooks,
    )
}

/// Registration and test-probe callbacks for `paint::native_view`.
#[doc(hidden)]
pub struct NativeViewPaintControl {
    #[doc(hidden)]
    pub register: fn(),
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub is_registered: fn() -> bool,
}

static NATIVE_VIEW_CONTROL: OnceLock<NativeViewPaintControl> = OnceLock::new();
static NATIVE_VIEW_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

fn default_native_view_control() -> NativeViewPaintControl {
    NativeViewPaintControl {
        register: paint_mod::native_view::register_native_view_paint,
        #[cfg(any(test, feature = "test-helpers"))]
        is_registered: paint_mod::native_view::native_view_paint_hook_registered,
    }
}

/// Registers the lazy bootstrap callback for [`NativeViewPaintControl`]; the first registration wins.
#[doc(hidden)]
pub fn register_native_view_bootstrap(boot: fn()) {
    NATIVE_VIEW_BOOTSTRAP.get_or_init(|| boot);
}

/// Registers [`NativeViewPaintControl`]; the first registration wins.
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
        default_native_view_control,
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
// Core `PaintHooks` forwarders
// ---------------------------------------------------------------------------

#[inline]
#[doc(hidden)]
pub fn raster_check_on() -> bool {
    (table().raster_check_on)()
}

#[inline]
#[doc(hidden)]
pub fn build(rt: &mut RuntimeCore) -> bool {
    (table().build)(rt)
}

#[inline]
#[doc(hidden)]
pub fn frame_snapshot(rt: &mut RuntimeCore, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame {
    (table().frame_snapshot)(rt, app, dt)
}

#[inline]
#[doc(hidden)]
pub fn step_headless(rt: &mut RuntimeCore, app: &mut dyn AppDriver, dt: f64) -> bool {
    (table().step_headless)(rt, app, dt)
}

#[inline]
#[doc(hidden)]
pub fn headless_shown_pixels_current(rt: &RuntimeCore) -> bool {
    (table().headless_shown_pixels_current)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_dirty_headless_shape(rt: &RuntimeCore, active_only: bool) -> bool {
    (table().has_dirty_headless_shape)(rt, active_only)
}

#[inline]
#[doc(hidden)]
pub fn shape_painted_rev(rt: &RuntimeCore, node_id: NodeId, node_epoch: u32) -> Option<u64> {
    (table().shape_painted_rev)(rt, node_id, node_epoch)
}

#[inline]
#[doc(hidden)]
pub fn has_dirty_active_shape(rt: &RuntimeCore) -> bool {
    (table().has_dirty_active_shape)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_dirty_passive_shape(rt: &RuntimeCore) -> bool {
    (table().has_dirty_passive_shape)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_dirty_shape_for_mode(rt: &RuntimeCore) -> bool {
    (table().has_dirty_shape_for_mode)(rt)
}

#[inline]
#[doc(hidden)]
pub fn quiet_scene_and_moved_clean(rt: &RuntimeCore) -> bool {
    (table().quiet_scene_and_moved_clean)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_hard_caret_slot(rt: &RuntimeCore) -> bool {
    (table().has_hard_caret_slot)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_running_painted_loop(rt: &RuntimeCore) -> bool {
    (table().has_running_painted_loop)(rt)
}

#[inline]
#[doc(hidden)]
pub fn quiet_moved_clean(rt: &RuntimeCore) -> bool {
    (table().quiet_moved_clean)(rt)
}

#[inline]
#[doc(hidden)]
pub fn has_dynamic_or_unowned_element_shader(rt: &RuntimeCore) -> bool {
    (table().has_dynamic_or_unowned_element_shader)(rt)
}

#[inline]
#[doc(hidden)]
pub fn quiet_loop_slots_eligible(rt: &RuntimeCore) -> bool {
    (table().quiet_loop_slots_eligible)(rt)
}

#[inline]
#[doc(hidden)]
pub fn try_patch_quiet_loops(rt: &mut RuntimeCore, has_dirty_shapes: bool) -> Option<bool> {
    (table().try_patch_quiet_loops)(rt, has_dirty_shapes)
}

#[inline]
#[doc(hidden)]
pub fn sync_quiet_idle_upload_prefix(rt: &mut RuntimeCore, patched: &[u32], pre: (u64, usize)) {
    (table().sync_quiet_idle_upload_prefix)(rt, patched, pre);
}

#[inline]
#[doc(hidden)]
pub fn upload_prefix_proof(rt: &RuntimeCore, looped: bool) -> Option<UploadPrefixProof> {
    (table().upload_prefix_proof)(rt, looped)
}

#[inline]
#[doc(hidden)]
pub fn cycle_paint(rt: &RuntimeCore) -> (u64, Vec<u32>) {
    (table().cycle_paint)(rt)
}

#[inline]
#[doc(hidden)]
pub fn paint_count(rt: &RuntimeCore) -> u64 {
    (table().paint_count)(rt)
}

#[inline]
#[doc(hidden)]
pub fn paint_cycle_tick(rt: &mut RuntimeCore) -> bool {
    (table().paint_cycle_tick)(rt)
}

#[inline]
#[doc(hidden)]
pub fn loop_step(rt: &mut RuntimeCore, dt: f64) -> Result<Vec<u32>, &'static str> {
    (table().loop_step)(rt, dt)
}

#[inline]
#[doc(hidden)]
pub fn loop_step_checked(rt: &mut RuntimeCore, dt: f64) -> Result<Vec<u32>, &'static str> {
    (table().loop_step_checked)(rt, dt)
}

#[inline]
#[doc(hidden)]
pub fn loop_check_on(rt: &RuntimeCore) -> bool {
    (table().loop_check_on)(rt)
}

#[inline]
#[doc(hidden)]
pub fn loop_checked(rt: &mut RuntimeCore) -> Option<(usize, f32)> {
    (table().loop_checked)(rt)
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)]
pub fn paints(
    rt: &RuntimeCore,
) -> HashMap<(String, bool), rune_el::runtime_pods::motion_gate::Paint> {
    (table().paints)(rt)
}

#[inline]
#[doc(hidden)]
pub fn app_drag_window_pointer(rt: &RuntimeCore) -> Option<(f32, f32)> {
    (table().app_drag_window_pointer)(rt)
}

#[inline]
#[doc(hidden)]
pub fn app_drag_view_dirty(rt: &RuntimeCore) -> bool {
    (table().app_drag_view_dirty)(rt)
}

#[inline]
#[doc(hidden)]
pub fn sync_app_drag_preview(rt: &mut RuntimeCore, app: &dyn ViewDriver, committed: bool) {
    (table().sync_app_drag_preview)(rt, app, committed);
}

#[inline]
#[doc(hidden)]
pub fn check_resting_raster(rt: &mut RuntimeCore) {
    (table().check_resting_raster)(rt);
}

#[inline]
#[doc(hidden)]
pub fn fill_text(rt: &mut RuntimeCore) -> bool {
    (table().fill_text)(rt)
}

#[inline]
#[doc(hidden)]
pub fn step_retired_text(rt: &mut RuntimeCore, quiet_skip: bool) -> bool {
    (table().step_retired_text)(rt, quiet_skip)
}

#[inline]
#[doc(hidden)]
pub fn sync_scroll_observers_before_build(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    completions_queued: bool,
    observer_snaps: bool,
    sources: &mut u16,
    waits: &mut Option<f64>,
    animating: &mut bool,
) -> bool {
    (table().sync_scroll_observers_before_build)(
        rt,
        app,
        completions_queued,
        observer_snaps,
        sources,
        waits,
        animating,
    )
}

#[inline]
#[doc(hidden)]
pub fn idle_paint_state_ready(ps: &PaintState) -> bool {
    (table().idle_paint_state_ready)(ps)
}

#[inline]
#[doc(hidden)]
pub fn idle_paint_state_ready_ignoring_moved(ps: &PaintState) -> bool {
    (table().idle_paint_state_ready_ignoring_moved)(ps)
}

#[inline]
#[doc(hidden)]
pub fn material_flags_bits(ps: &PaintState) -> u8 {
    (table().material_flags_bits)(ps)
}

#[inline]
#[doc(hidden)]
pub fn keep_off_once(ps: &PaintState) -> bool {
    (table().keep_off_once)(ps)
}

#[inline]
#[doc(hidden)]
pub fn advance_keep_frame(ps: &mut PaintState) {
    (table().advance_keep_frame)(ps);
}

#[inline]
#[doc(hidden)]
pub fn record_idle_skip_hits(ps: &mut PaintState, node_count: usize) {
    (table().record_idle_skip_hits)(ps, node_count);
}

#[inline]
#[doc(hidden)]
pub fn is_snapshot(ps: &PaintState) -> bool {
    (table().is_snapshot)(ps)
}

#[inline]
#[doc(hidden)]
pub fn draw_text_flights(
    ps: &mut PaintState,
    flights: &mut Vec<TextFlight>,
    nodes: &[Node],
    tables: &types::NodeTables,
    scene: &Scene,
    text: &mut TextSystem,
    images: &mut crate::pixels::ImageAtlas,
    instances: &mut Vec<Instance>,
    s: f32,
    now: f64,
    reduced: bool,
    viewport: (f32, f32),
) -> bool {
    (table().draw_text_flights)(
        ps, flights, nodes, tables, scene, text, images, instances, s, now, reduced, viewport,
    )
}

// ---------------------------------------------------------------------------
// Lazy `RetainedPresentHooks` forwarders
// ---------------------------------------------------------------------------

#[inline]
#[doc(hidden)]
pub fn has_presenter(ps: &PaintState) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return false;
    }
    (retained_present().has_presenter)(ps)
}

#[inline]
#[doc(hidden)]
pub fn has_active_retained_layers(ps: &PaintState) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return false;
    }
    (retained_present().has_active_retained_layers)(ps)
}

#[inline]
#[doc(hidden)]
pub fn present_clock_s(rt: &RuntimeCore) -> f64 {
    if !rune_core::render_used::retained_layer_used() {
        return rt.clock;
    }
    (retained_present().present_clock_s)(rt)
}

#[inline]
#[doc(hidden)]
pub fn ensure_present_bridge(rt: &mut RuntimeCore, prefer_threaded: bool) -> &mut PresentBridge {
    (retained_present().ensure_present_bridge)(rt, prefer_threaded)
}

#[inline]
#[doc(hidden)]
pub fn retained_scroll_observers_settled(rt: &RuntimeCore) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return true;
    }
    (retained_present().retained_scroll_observers_settled)(rt)
}

#[inline]
#[doc(hidden)]
pub fn can_pose_only_frame(rt: &RuntimeCore) -> Result<(), PoseRejectReason> {
    if !rune_core::render_used::retained_layer_used() {
        return Err(PoseRejectReason::NoArmedLayer);
    }
    (retained_present().can_pose_only_frame)(rt)
}

#[inline]
#[doc(hidden)]
pub fn step_retained_pose_only(
    rt: &mut RuntimeCore,
    target_size_px: [u32; 2],
    atlas_epoch: u64,
    binding_epoch: u64,
) -> Result<PosePlan, PoseRejectReason> {
    if !rune_core::render_used::retained_layer_used() {
        return Err(PoseRejectReason::NoArmedLayer);
    }
    (retained_present().step_retained_pose_only)(rt, target_size_px, atlas_epoch, binding_epoch)
}

#[inline]
#[doc(hidden)]
pub fn step_retained_present_after_motion(rt: &mut RuntimeCore) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return false;
    }
    (retained_present().step_retained_present_after_motion)(rt)
}

#[inline]
#[doc(hidden)]
pub fn sync_retained_present_for_upload(rt: &mut RuntimeCore) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return false;
    }
    (retained_present().sync_retained_present_for_upload)(rt)
}

#[inline]
#[doc(hidden)]
pub fn verify_armed_virtual_window_live_for_slide(
    rt: &RuntimeCore,
    armed: &ArmedPoseLayer,
    candidate_scroll: Option<(f64, f64)>,
) -> Result<(), PoseRejectReason> {
    if !rune_core::render_used::retained_layer_used() {
        return Err(PoseRejectReason::NoArmedLayer);
    }
    (retained_present().verify_armed_virtual_window_live_for_slide)(rt, armed, candidate_scroll)
}

#[inline]
#[doc(hidden)]
pub fn viewport_allows_pose_only_scroll(rt: &RuntimeCore, viewport_id: NodeId) -> bool {
    if !rune_core::render_used::retained_layer_used() {
        return false;
    }
    (retained_present().viewport_allows_pose_only_scroll)(rt, viewport_id)
}

#[inline]
#[doc(hidden)]
pub fn present_pose_telemetry(rt: &RuntimeCore) -> PoseTelemetry {
    if !rune_core::render_used::retained_layer_used() {
        return PoseTelemetry::default();
    }
    (retained_present().present_pose_telemetry)(rt)
}
