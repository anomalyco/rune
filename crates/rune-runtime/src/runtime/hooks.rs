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
use std::sync::OnceLock;

use super::*;

#[doc(hidden)] pub mod edit;
#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod icon;
#[doc(hidden)] pub mod paint;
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
    a11y_edit_op, a11y_edit_replace, a11y_edit_select, a11y_edit_set_value, a11y_field_display_misspelled,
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
    draw_tip_icon, node_has_live_animated_icon, paint_leaf_icon,
};
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use icon::{icon_kind, icon_kind_source};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use icon::{icon_slots_ready, predict_icon_slots, sample_icon_slots};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use self::paint::native_view_paint_hook_registered;
#[doc(hidden)] pub use self::paint::register_native_view_paint;
#[doc(hidden)] pub use selection::{register_selection, selection_registered};
#[doc(hidden)] pub use shader::register_shader;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use shader::shader;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use selection::selection;
#[doc(hidden)] pub use selection::{apply_frozen_in_flatten, apply_frozen_offscreen};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use shell::{auth_session_forget_native, share_forget_native};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use shell::{auth_session_show_in_window, share_show_in_window};
#[cfg(any(not(target_arch = "wasm32"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use shell::{payment_registered, user_presence_registered};
#[doc(hidden)] pub use shell::{auth_session_registered, share_registered};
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

/// Dispatch table for core-facing vector/shape stroke-cache cleanup, passive/active shape
/// splicing, and live shape-builder link mounting (`El::shape`, `ShapeBuilder`, `GridRow::shape`).
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct VectorHooks {
    #[doc(hidden)] pub clear_stroke_cache: fn(),
    #[doc(hidden)] pub trim_stroke_cache: fn(),
    #[doc(hidden)] pub try_splice_active_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_dirty_versioned_shapes: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub try_splice_passive_frame: fn(&mut RuntimeCore) -> bool,
    #[doc(hidden)] pub mount_shape_link:
        fn(&crate::el::ShapeBuilder) -> Option<Rc<crate::el::ShapeBuilder>>,
}

static VECTOR_HOOK: HookSlot<VectorHooks> = HookSlot::new();

fn clear_stroke_cache_dispatch() {
    (self::paint::vector_paint().clear_stroke_cache)();
}

fn trim_stroke_cache_dispatch() {
    (self::paint::vector_paint().trim_stroke_cache)();
}

fn try_splice_active_shapes_dispatch(rt: &mut RuntimeCore) -> bool {
    (self::paint::vector_paint().try_splice_active_shapes)(rt)
}

fn try_splice_dirty_versioned_shapes_dispatch(rt: &mut RuntimeCore) -> bool {
    (self::paint::vector_paint().try_splice_dirty_versioned_shapes)(rt)
}

fn try_splice_passive_frame_dispatch(rt: &mut RuntimeCore) -> bool {
    (self::paint::vector_paint().try_splice_passive_frame)(rt)
}

#[cold]
#[inline(never)]
fn register_vector_cold() {
    // Warm the companion table before publishing `VECTOR_HOOK` when its bootstrap is already
    // installed; dispatch through wrappers so late registration replaces fallback pointers.
    let _ = self::paint::vector_paint();
    VECTOR_HOOK.register(VectorHooks {
        clear_stroke_cache: clear_stroke_cache_dispatch,
        trim_stroke_cache: trim_stroke_cache_dispatch,
        try_splice_active_shapes: try_splice_active_shapes_dispatch,
        try_splice_dirty_versioned_shapes: try_splice_dirty_versioned_shapes_dispatch,
        try_splice_passive_frame: try_splice_passive_frame_dispatch,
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

}

/// Dispatch table for core-facing `El::video` / `El::native_surface` inspection.
#[cfg(feature = "media")]
#[doc(hidden)] pub struct VideoHooks {
    #[doc(hidden)] pub has_pull_video: fn(&[crate::native_surface::SurfaceDraw]) -> bool,
    #[doc(hidden)] pub inspect_videos:
        fn(&[types::Node]) -> HashMap<String, crate::native_surface::Snapshot>,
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
fn has_pull_video_dispatch(surfaces: &[crate::native_surface::SurfaceDraw]) -> bool {
    (self::paint::video_paint().has_pull_video)(surfaces)
}

#[cfg(feature = "media")]
fn inspect_videos_dispatch(
    nodes: &[types::Node],
) -> HashMap<String, crate::native_surface::Snapshot> {
    (self::paint::video_paint().inspect_videos)(nodes)
}

#[cfg(feature = "media")]
#[cold]
#[inline(never)]
fn register_video_cold() {
    // Warm the companion table before publishing `VIDEO_HOOK` when its bootstrap is already
    // installed; dispatch through wrappers so late registration replaces fallback pointers.
    let _ = self::paint::video_paint();
    crate::el::used::mark_video();
    VIDEO_HOOK.register(VideoHooks {
        has_pull_video: has_pull_video_dispatch,
        inspect_videos: inspect_videos_dispatch,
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
) -> HashMap<String, crate::native_surface::Snapshot> {
    let Some(h) = video() else {
        return HashMap::default();
    };
    (h.inspect_videos)(nodes)
}
