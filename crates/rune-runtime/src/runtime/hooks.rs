//! Lazy `OnceLock` function-pointer registration hooks for optional heavy subsystems (vector/shape
//! tessellation & splicing, video/native-surface media playback, and custom `ElementShader`
//! compilation/dispatch).
//!
//! Element constructors (`El::shape`, `ShapeBuilder`, `GridRow::shape`, `El::native_surface`,
//! `El::video`, `Runtime::surfaces` / `surfaces_mut`, `ElementShader::new`, `El::shader`, shader
//! status/prewarm APIs) register their subsystem's hook table once on first use. `RuntimeCore`,
//! paint, commit, and host frame steps dispatch exclusively through these slots instead of
//! referencing the concrete modules directly. When an application never constructs one of these
//! subsystems, LLVM LTO proves the slot is always `None` and dead-strips the hooked paths
//! automatically with zero feature-flag friction.

use std::rc::Rc;
#[cfg(all(target_os = "windows", feature = "media"))]
use std::sync::Arc;
use std::sync::OnceLock;

use super::*;

#[doc(hidden)] pub mod edit;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod icon;
#[doc(hidden)] pub mod selection;
#[doc(hidden)] pub mod shader;
#[doc(hidden)] pub mod shell;
#[doc(hidden)] pub mod virtuals;

#[doc(hidden)] pub use super::input::app_drag::global as app_drag_global;

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use edit::spell_refresh_user_replacements;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use edit::edit;
#[cfg_attr(not(any(feature = "a11y-tree", any(test, feature = "test-helpers"))), allow(unused_imports))]
#[doc(hidden)] pub use edit::{
    a11y_edit_replace, a11y_edit_select, a11y_edit_set_value, a11y_field_display_misspelled,
    a11y_field_display_misspelled_in_bands, a11y_field_display_selection, a11y_field_select_bytes,
    a11y_field_selection, a11y_focused_input_hash, a11y_hash_input_line_cache,
    a11y_hash_input_node_print, a11y_hash_input_text, a11y_input_drawn_len, a11y_input_drawn_text,
    a11y_input_focus_hash, a11y_input_props, a11y_long_field_build_lines_box,
    a11y_long_field_lines_box_print, a11y_split_lines_for_spelling,
    a11y_split_lines_for_spelling_with, a11y_uses_long_field, register_edit, spell_revision,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use edit::key_commands_from_macos_selectors;
#[doc(hidden)] pub use edit::{
    input_prep_flags, placeholder_measure_key, prepare_secure_input_text, single_line_scroll,
    spell_misspelled_at, spell_pause_state_sig, spell_pause_tick, spell_pause_waiting_for,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use grid::grid;
#[cfg_attr(not(any(feature = "a11y-tree", any(test, feature = "test-helpers"))), allow(unused_imports))]
#[doc(hidden)] pub use grid::{a11y_grid_rows, a11y_grid_sub_print, a11y_hash_grid_node};
#[doc(hidden)] pub use grid::paint_grid;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use icon::icon;
#[doc(hidden)] pub use icon::{
    draw_tip_icon, node_has_live_animated_icon, paint_inline_icon, paint_leaf_icon,
};
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use icon::{icon_kind, icon_kind_source};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use icon::{icon_slots_ready, predict_icon_slots, sample_icon_slots};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use paint::native_view::native_view_paint_hook_registered;
#[doc(hidden)] pub use paint::native_view::register_native_view_paint;
#[doc(hidden)] pub use selection::{register_selection, selection_registered};
#[doc(hidden)] pub use shader::register_shader;
#[doc(hidden)] pub use shader::emit_element_shader_layer;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use shader::shader;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use selection::selection;
#[doc(hidden)] pub use selection::{apply_frozen_in_flatten, apply_frozen_offscreen};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use shell::share_forget_native;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use shell::share_show_in_window;
#[cfg(any(not(target_arch = "wasm32"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use shell::user_presence_registered;
#[doc(hidden)] pub use shell::share_registered;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use virtuals::virtuals;
#[doc(hidden)] pub use virtuals::virtual_frame_begins;

/// Safe, lock-free one-way registration slot backed by [`OnceLock`] (zero `unsafe`).
#[doc(hidden)] pub struct HookSlot<T> {
    inner: OnceLock<T>,
}

impl<T> HookSlot<T> {
    /// Creates an empty, unregistered hook slot.
    #[doc(hidden)] pub const fn new() -> Self {
        Self { inner: OnceLock::new() }
    }

    /// Reads the registered hook table, or `None` if never registered.
    #[inline(always)]
    #[doc(hidden)] pub fn get(&self) -> Option<&T> {
        self.inner.get()
    }

    /// Registers `hooks` once; concurrent or duplicate registrations are no-ops.
    #[inline]
    #[doc(hidden)] pub fn register(&self, hooks: T) {
        self.inner.set(hooks).ok();
    }
}

/// Dispatch table for vector/Lottie/shape tessellation, stroke caching, and versioned shape
/// splicing (`El::shape`, `El::shape_with*`, `El::live_shape`, `canvas*`, `lottie*`,
/// `GridRow::shape`).
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct VectorHooks {
    #[doc(hidden)] pub push_shape: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        [f32; 2],
        [f32; 2],
        f32,
        f32,
        paint::shape::RectSnap,
        Option<(f32, [f32; 2])>,
        f32,
        bool,
        [f32; 4],
        [f32; 4],
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint::shape::ShapeEmitFlags,
    #[doc(hidden)] pub push_rotated_box: fn(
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
    #[doc(hidden)] pub emit_shape_instances: fn(
        &mut Vec<Instance>,
        &crate::Shape,
        &paint::content::shape_patch::ShapeEmitArgs,
        f32,
        bool,
        Option<&mut crate::text::outline::OutlineStore>,
    ) -> paint::shape::ShapeEmitFlags,
    #[doc(hidden)] pub begin_stroke_frame: fn(),
    #[doc(hidden)] pub end_stroke_frame: fn(),
    #[doc(hidden)] pub clear_stroke_cache: fn(),
    #[doc(hidden)] pub trim_stroke_cache: fn(),
    #[doc(hidden)] pub try_splice_active_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_passive_frame: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub plan_loop_shape_splices:
        fn(&mut RuntimeCore) -> Result<paint::content::shape_patch::LoopShapePlan, &'static str>,
    #[doc(hidden)] pub predict_loop_shape_splices:
        fn(&mut RuntimeCore, paint::content::shape_patch::LoopShapePlan, &mut [Instance]),
    #[doc(hidden)] pub apply_loop_shape_splices:
        fn(&mut RuntimeCore, paint::content::shape_patch::LoopShapePlan),
    #[doc(hidden)] pub mount_shape_link:
        fn(&crate::el::ShapeBuilder) -> Option<Rc<crate::el::ShapeBuilder>>,
}

static VECTOR_HOOK: HookSlot<VectorHooks> = HookSlot::new();

#[cold]
#[inline(never)]
fn register_vector_cold() {
    VECTOR_HOOK.register(VectorHooks {
        push_shape: paint::shape::push_shape,
        push_rotated_box: paint::shape::push_rotated_box,
        emit_shape_instances: paint::content::shape_patch::emit_shape_instances,
        begin_stroke_frame: paint::shape::begin_stroke_frame,
        end_stroke_frame: paint::shape::end_stroke_frame,
        clear_stroke_cache: paint::shape::clear_stroke_cache,
        trim_stroke_cache: paint::shape::trim_stroke_cache,
        try_splice_active_shapes: RuntimeCore::try_splice_active_shapes_impl,
        try_splice_dirty_versioned_shapes: RuntimeCore::try_splice_dirty_versioned_shapes_impl,
        try_splice_passive_frame: RuntimeCore::try_splice_passive_frame_impl,
        plan_loop_shape_splices: RuntimeCore::plan_loop_shape_splices_impl,
        predict_loop_shape_splices: RuntimeCore::predict_loop_shape_splices_impl,
        apply_loop_shape_splices: RuntimeCore::apply_loop_shape_splices_impl,
        mount_shape_link: crate::el::ShapeBuilder::mount_link,
    });
}

/// Returns the registered vector/shape hooks, or `None` if no vector/shape element has been
/// constructed in this process.
#[inline(always)]
#[doc(hidden)] pub fn vector() -> Option<&'static VectorHooks> {
    if let Some(h) = VECTOR_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VECTOR.load(std::sync::atomic::Ordering::Relaxed) {
        register_vector_cold();
        return VECTOR_HOOK.get();
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn push_shape(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    origin: [f32; 2],
    k: [f32; 2],
    k_px: f32,
    stroke_k_px: f32,
    rect_snap: paint::shape::RectSnap,
    direct_turn: Option<(f32, [f32; 2])>,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> paint::shape::ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(false, "push_shape dispatched without vector hook registered");
        return paint::shape::ShapeEmitFlags::default();
    };
    (h.push_shape)(
        out,
        shape,
        origin,
        k,
        k_px,
        stroke_k_px,
        rect_snap,
        direct_turn,
        opacity,
        srgb,
        clip,
        fade,
        outlines,
    )
}

/// Emits directly rotated plain-box geometry through [`VectorHooks`] once the vector subsystem is
/// active.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn push_rotated_box(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    bw: f32,
    opacity: f32,
    direct_turn: (f32, [f32; 2]),
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let Some(h) = vector() else {
        debug_assert!(false, "push_rotated_box dispatched without vector hook registered");
        return;
    };
    (h.push_rotated_box)(out, rect, radii, fill, border, bw, opacity, direct_turn, clip, fade);
}

#[inline]
#[doc(hidden)] pub fn emit_shape_instances(
    out: &mut Vec<Instance>,
    shape: &crate::Shape,
    args: &paint::content::shape_patch::ShapeEmitArgs,
    s: f32,
    srgb: bool,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> paint::shape::ShapeEmitFlags {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "emit_shape_instances dispatched without vector hook registered"
        );
        return paint::shape::ShapeEmitFlags::default();
    };
    (h.emit_shape_instances)(out, shape, args, s, srgb, outlines)
}

#[inline]
#[doc(hidden)] pub fn begin_stroke_frame() {
    if let Some(h) = vector() {
        (h.begin_stroke_frame)();
    }
}

#[inline]
#[doc(hidden)] pub fn end_stroke_frame() {
    if let Some(h) = vector() {
        (h.end_stroke_frame)();
    }
}

#[inline]
#[doc(hidden)] pub fn clear_stroke_cache() {
    if let Some(h) = vector() {
        (h.clear_stroke_cache)();
    }
}

#[inline]
#[doc(hidden)] pub fn trim_stroke_cache() {
    if let Some(h) = vector() {
        (h.trim_stroke_cache)();
    }
}

#[inline]
#[doc(hidden)] pub fn mount_shape_link(
    builder: &crate::el::ShapeBuilder,
) -> Option<Rc<crate::el::ShapeBuilder>> {
    let Some(h) = vector() else {
        debug_assert!(
            false,
            "ShapeBuilder::mount_link dispatched without vector hook registered"
        );
        return None;
    };
    (h.mount_shape_link)(builder)
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn try_splice_active_shapes(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_active_shapes)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn try_splice_dirty_versioned_shapes(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_dirty_versioned_shapes)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn try_splice_passive_frame(&mut self) -> bool {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return false;
        };
        (h.try_splice_passive_frame)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn plan_loop_shape_splices(
        &mut self,
    ) -> Result<paint::content::shape_patch::LoopShapePlan, &'static str> {
        let Some(h) = vector() else {
            debug_assert!(
                !self.tree.has_versioned_shapes(),
                "versioned shape mounted without vector hook registered"
            );
            return Err("versioned shape changed");
        };
        (h.plan_loop_shape_splices)(self)
    }

    #[inline]
    #[doc(hidden)] pub fn predict_loop_shape_splices(
        &mut self,
        plan: paint::content::shape_patch::LoopShapePlan,
        predicted: &mut [Instance],
    ) {
        let Some(h) = vector() else {
            debug_assert!(
                false,
                "predict_loop_shape_splices dispatched without vector hook registered"
            );
            return;
        };
        (h.predict_loop_shape_splices)(self, plan, predicted);
    }

    #[inline]
    #[doc(hidden)] pub fn apply_loop_shape_splices(
        &mut self,
        plan: paint::content::shape_patch::LoopShapePlan,
    ) {
        let Some(h) = vector() else {
            debug_assert!(
                false,
                "apply_loop_shape_splices dispatched without vector hook registered"
            );
            return;
        };
        (h.apply_loop_shape_splices)(self, plan);
    }
}

/// Dispatch table for `El::video` / `El::native_surface` media frame pulling, inspection, and
/// Windows DirectComposition video layers.
#[cfg(feature = "media")]
#[doc(hidden)] pub struct VideoHooks {
    #[doc(hidden)] pub paint_surface: fn(
        paint::content::video::SurfacePaintCtx<'_>,
        &rune_core::hosted_surface::HostedSurface,
        paint::content::video::SurfaceLeafArgs,
        crate::video::Clock,
        &mut u64,
    ),
    #[doc(hidden)] pub snapshot_surface: fn(
        &mut RuntimeCore,
        usize,
        (f32, f32, f64),
        Option<&str>,
        crate::video::Clock,
        &mut u64,
    ),
    #[doc(hidden)] pub fold_unpulled: fn(u64, &rune_core::hosted_surface::HostedSurface) -> u64,
    #[doc(hidden)] pub has_pull_video: fn(&[crate::native_surface::SurfaceDraw]) -> bool,
    #[doc(hidden)] pub inspect_videos:
        fn(&[types::Node]) -> HashMap<String, crate::video::Snapshot>,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub video_layer:
        fn(&Arc<crate::video::Shared>, Option<(u32, u32)>) -> crate::video::LayerStatus,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub video_layer_showing: fn(&Arc<crate::video::Shared>, (u32, u32)) -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub video_unlayer: fn(&Arc<crate::video::Shared>, &crate::NativeSurface),
}

#[cfg(feature = "media")]
static VIDEO_HOOK: HookSlot<VideoHooks> = HookSlot::new();

/// Registers the video/native-surface subsystem hooks on first `El::native_surface`, `El::video`,
/// or `Runtime::surfaces` / `Runtime::surfaces_mut` use.
#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn register_video() {
    if VIDEO_HOOK.get().is_some() {
        return;
    }
    register_video_cold();
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
fn register_video_cold() {
    crate::el::used::mark_video();
    VIDEO_HOOK.register(VideoHooks {
        paint_surface: paint::content::video::paint_surface_leaf,
        snapshot_surface: paint::content::video::snapshot_surface_leaf,
        fold_unpulled: paint::content::video::fold_unpulled,
        has_pull_video: paint::content::video::has_pull_video,
        inspect_videos: paint::content::video::inspect_videos,
        #[cfg(target_os = "windows")]
        video_layer: crate::video::layer,
        #[cfg(target_os = "windows")]
        video_layer_showing: crate::video::layer_showing,
        #[cfg(target_os = "windows")]
        video_unlayer: crate::video::unlayer,
    });
}

/// Returns the registered video/native-surface hooks, or `None` if no video/surface element or
/// `Runtime::surfaces` API has been used in this process.
#[cfg(feature = "media")]
#[inline(always)]
#[doc(hidden)] pub fn video() -> Option<&'static VideoHooks> {
    if let Some(h) = VIDEO_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_VIDEO.load(std::sync::atomic::Ordering::Relaxed) {
        register_video_cold();
        return VIDEO_HOOK.get();
    }
    None
}

/// Enables live `crate::video` playback for a windowed shell (`window/host/init.rs` or
/// `platform/web.rs`) without registering `VIDEO_HOOK`.
///
/// `crate::video::enable_playback()` flips the live-playback atomic and invokes the backend's
/// `enable()` only through an internal `OnceLock` populated on first `Player` creation, so
/// `Player`-free builds keep LTO dead-stripping while apps that create a `Player` before
/// rendering any `El::video` surface never deadlock waiting on `VIDEO_HOOK`.
#[cfg(feature = "media")]
#[cfg_attr(all(target_arch = "wasm32", not(feature = "web-video")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn enable_video_playback() {
    crate::video::enable_playback();
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn paint_surface_leaf(
    ctx: paint::content::video::SurfacePaintCtx<'_>,
    surface: &rune_core::hosted_surface::HostedSurface,
    args: paint::content::video::SurfaceLeafArgs,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "NativeSurface leaf painted without video hook registered"
        );
        return;
    };
    (h.paint_surface)(ctx, surface, args, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn snapshot_surface_leaf(
    rt: &mut RuntimeCore,
    i: usize,
    dims: (f32, f32, f64),
    key: Option<&str>,
    video_clock: crate::video::Clock,
    video_signature: &mut u64,
) {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "NativeSurface snapshot painted without video hook registered"
        );
        return;
    };
    (h.snapshot_surface)(rt, i, dims, key, video_clock, video_signature);
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn fold_unpulled_video(
    signature: u64,
    surface: &rune_core::hosted_surface::HostedSurface,
) -> u64 {
    let Some(h) = video() else {
        debug_assert!(
            false,
            "unpulled NativeSurface folded without video hook registered"
        );
        return signature;
    };
    (h.fold_unpulled)(signature, surface)
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn has_pull_video(surfaces: &[crate::native_surface::SurfaceDraw]) -> bool {
    let Some(h) = video() else {
        debug_assert!(
            surfaces.is_empty(),
            "SurfaceDraw present without video hook registered"
        );
        return false;
    };
    (h.has_pull_video)(surfaces)
}

#[cfg(feature = "media")]
#[inline]
#[doc(hidden)] pub fn inspect_videos(
    nodes: &[types::Node],
) -> HashMap<String, crate::video::Snapshot> {
    let Some(h) = video() else {
        return HashMap::default();
    };
    (h.inspect_videos)(nodes)
}
