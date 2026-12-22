//! Independent lazy `OnceLock` paint sub-tables for optional element
//! subsystems (vector/shape, video/media, icon, selectable text, and native-view control).
//!
//! Paint-only callbacks whose signatures name types moving into `crates/rune-runtime-paint` live
//! in `runtime::paint::hooks` rather than here. Companion sub-tables should be registered strictly
//! before the primary subsystem hook gate so any reader observing the gate sees populated handlers.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_motion::Scene;

use crate::color::Color;
use crate::render::Instance;
#[cfg(feature = "media")]
use crate::runtime::HashMap;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use crate::runtime::paint::state::TextLeaf;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use crate::runtime::selectable::SortedSelectionRanges;
use crate::runtime::paint::state::{LeafBox, PaintState};
use crate::runtime::{RuntimeCore, types};
use crate::text::TextSystem;

use super::load_slot;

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
    #[doc(hidden)] pub paint_selectable_text_sorted: fn(&mut RuntimeCore, &mut TextLeaf, SortedSelectionRanges<'_>, &[(usize, usize, usize)]),
}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub const DEFAULT_SELECTION_PAINT_HOOKS: SelectionPaintHooks = SelectionPaintHooks {
    paint_selectable_text: |_, _, _, _| {},
    paint_selectable_text_sorted: |_, _, _, _| {},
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
