//! Compatibility shim re-exporting [`rune_runtime::runtime`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::runtime::*;
#[cfg(not(test))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web;
#[cfg(any(target_arch = "wasm32", feature = "headless", test))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_a11y;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_export;
#[cfg(any(test, target_arch = "wasm32"))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web_runtime;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::web_ext;

pub(crate) mod host_hooks_bootstrap;

/// `wasm32` facade around [`rune_runtime::Runtime`] ensuring [`crate::ensure_el_hooks`] (and thus
/// `host_hooks_bootstrap`, `rune_runtime_a11y::register_a11y_hooks`, and
/// `rune_runtime_a11y::register_web_hooks`) runs before any standalone `Runtime::new` /
/// `Runtime::with_*` call on targets without a pre-main native constructor.
///
/// Mirrors `#9164`'s `#[repr(transparent)]` `CpuPainter` wrapper in `crate::render::cpu_boot` so
/// `wasm32` has zero layout overhead and zero drift from `rune_runtime::Runtime`.
#[cfg(target_arch = "wasm32")]
mod wasm_runtime {
    use std::ops::{Deref, DerefMut};

    use rune_runtime::edit::KeyEvent;
    use rune_runtime::input::keymap::Keymap;
    use rune_runtime::runtime::{AppRef, AppRefMut, Cx, Env, RuntimeCore, RuntimeHooks};

    /// Retained UI runtime facade for `wasm32` delegating to [`rune_runtime::Runtime`].
    #[repr(transparent)]
    pub struct Runtime<S: 'static>(rune_runtime::Runtime<S>);

    #[allow(dead_code)]
    impl<S: 'static> Runtime<S> {
        #[allow(unsafe_code)]
        #[inline]
        fn from_inner_box(inner: Box<rune_runtime::Runtime<S>>) -> Box<Self> {
            // SAFETY: `Self` is `#[repr(transparent)]` over `rune_runtime::Runtime<S>`, so both
            // types share identical size, alignment, and ABI.
            unsafe { Box::from_raw(Box::into_raw(inner).cast::<Self>()) }
        }

        #[allow(unsafe_code)]
        #[inline(always)]
        pub(crate) fn from_inner_mut(inner: &mut rune_runtime::Runtime<S>) -> &mut Self {
            // SAFETY: `Self` is `#[repr(transparent)]` over `rune_runtime::Runtime<S>`, so both
            // types share identical size, alignment, and ABI, and the returned reference inherits
            // `inner`'s lifetime and exclusivity.
            unsafe { &mut *std::ptr::from_mut(inner).cast::<Self>() }
        }

        /// Creates a standalone runtime using Rune's default embedded fonts.
        #[inline]
        pub fn new(
            state: S,
            view: fn(&S, &mut Cx<S>) -> crate::El,
            viewport: (f32, f32),
            env: Env,
        ) -> Self {
            crate::ensure_el_hooks();
            Self(rune_runtime::Runtime::new(state, view, viewport, env))
        }

        /// Creates a standalone runtime with a caller-supplied [`TextSystem`](crate::text::TextSystem).
        #[inline]
        pub fn with_text(
            state: S,
            view: fn(&S, &mut Cx<S>) -> crate::El,
            viewport: (f32, f32),
            env: Env,
            text: crate::text::TextSystem,
        ) -> Self {
            crate::ensure_el_hooks();
            Self(rune_runtime::Runtime::with_text(state, view, viewport, env, text))
        }

        /// Creates a runtime owned by a host without arming standalone headless foreground capture.
        #[inline]
        #[doc(hidden)]
        pub fn with_text_hosted(
            state: S,
            view: fn(&S, &mut Cx<S>) -> crate::El,
            viewport: (f32, f32),
            env: Env,
            text: crate::text::TextSystem,
        ) -> Self {
            crate::ensure_el_hooks();
            Self(rune_runtime::Runtime::with_text_hosted(
                state, view, viewport, env, text,
            ))
        }

        /// Builds a boxed standalone runtime directly in its heap allocation.
        #[inline]
        #[doc(hidden)]
        pub fn boxed(
            state: Box<S>,
            view: fn(&S, &mut Cx<S>) -> crate::El,
            viewport: (f32, f32),
            env: Env,
            text: crate::text::TextSystem,
        ) -> Box<Self> {
            crate::ensure_el_hooks();
            Self::from_inner_box(rune_runtime::Runtime::boxed(
                state, view, viewport, env, text,
            ))
        }

        #[inline]
        #[doc(hidden)]
        pub fn from_core(
            core: RuntimeCore,
            state: S,
            view: fn(&S, &mut Cx<S>) -> crate::El,
        ) -> Self {
            crate::ensure_el_hooks();
            Self(rune_runtime::Runtime::from_core(core, state, view))
        }

        #[inline]
        #[allow(clippy::type_complexity)]
        #[doc(hidden)]
        pub fn from_parts(
            core: RuntimeCore,
            state: S,
            poll: Option<fn(&mut S, f64, &mut crate::el::Tx) -> bool>,
            on_key: Option<fn(&mut S, &KeyEvent, &mut crate::el::Tx) -> bool>,
            hooks: RuntimeHooks<S>,
        ) -> Self {
            crate::ensure_el_hooks();
            Self(rune_runtime::Runtime::from_parts(
                core, state, poll, on_key, hooks,
            ))
        }

        #[inline]
        #[allow(clippy::too_many_arguments, clippy::type_complexity)]
        #[doc(hidden)]
        pub fn boxed_from_parts(
            viewport: (f32, f32),
            env: Env,
            text: crate::text::TextSystem,
            state: Box<S>,
            poll: Option<fn(&mut S, f64, &mut crate::el::Tx) -> bool>,
            on_key: Option<fn(&mut S, &KeyEvent, &mut crate::el::Tx) -> bool>,
            hooks: RuntimeHooks<S>,
        ) -> Box<Self> {
            crate::ensure_el_hooks();
            Self::from_inner_box(rune_runtime::Runtime::boxed_from_parts(
                viewport, env, text, state, poll, on_key, hooks,
            ))
        }

        #[inline]
        #[allow(clippy::type_complexity)]
        #[doc(hidden)]
        pub fn into_parts(
            self,
        ) -> (
            RuntimeCore,
            S,
            Option<fn(&mut S, f64, &mut crate::el::Tx) -> bool>,
            Option<fn(&mut S, &KeyEvent, &mut crate::el::Tx) -> bool>,
            RuntimeHooks<S>,
        ) {
            self.0.into_parts()
        }

        /// Builder variant of [`set_keymap`](rune_runtime::Runtime::set_keymap).
        #[inline]
        pub fn with_keymap(self, keymap: Keymap) -> Self {
            Self(self.0.with_keymap(keymap))
        }

        /// Opts this runtime into or out of panicking on duplicate sibling keys.
        #[inline]
        pub fn strict_keys(self, strict: bool) -> Self {
            Self(self.0.strict_keys(strict))
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn core(&self) -> &RuntimeCore {
            self.0.core()
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn core_mut(&mut self) -> &mut RuntimeCore {
            self.0.core_mut()
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn split(&self) -> (&RuntimeCore, AppRef<'_, S>) {
            self.0.split()
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn split_mut(&mut self) -> (&mut RuntimeCore, AppRefMut<'_, S>) {
            self.0.split_mut()
        }

        #[inline(always)]
        #[doc(hidden)]
        pub fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            self.0.in_turn_scope(|inner| f(Self::from_inner_mut(inner)))
        }

        /// Drives an open headless secondary shared window keyed `key`.
        #[inline]
        pub fn with_window<R>(&mut self, key: &str, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
            self.0
                .with_window(key, |inner| f(Self::from_inner_mut(inner)))
        }
    }

    impl<S: 'static> Deref for Runtime<S> {
        type Target = rune_runtime::Runtime<S>;

        #[inline(always)]
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl<S: 'static> DerefMut for Runtime<S> {
        #[inline(always)]
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm_runtime::Runtime;

#[cfg(test)]
#[allow(unused_imports)]
use self::anchor::{
    anchor_ancestors, anchor_index, anchor_index_live, anchor_index_live_in, step_up,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::commit::flatten::*;
#[cfg(test)]
#[cfg(debug_assertions)]
#[allow(unused_imports)]
use self::commit::layout_diagnostics;
#[cfg(test)]
#[allow(unused_imports)]
use self::commit::text_layout::*;
#[cfg(test)]
#[allow(unused_imports)]
use self::commit::{Measured, Measurement, flatten};
#[cfg(test)]
#[allow(unused_imports)]
use self::commit::{prune, relayout, text_layout};
#[cfg(test)]
#[allow(unused_imports)]
use self::cx::COMMITS;
#[cfg(test)]
#[allow(unused_imports)]
use self::input::action::*;
#[cfg(test)]
#[allow(unused_imports)]
use self::input::pointer::CLICK_SLOP;
#[cfg(test)]
#[allow(unused_imports)]
use self::input::primary_selection;
#[cfg(test)]
#[allow(unused_imports)]
use self::input::{
    app_drag, app_ime, autoscroll, capture, drop as drop_dispatch, focus, focus_machine,
    gesture as gesture_dispatch, help, hit, hover, hover_delay, key_releases, modal_focus,
    modifier_keys, physical as physical_dispatch, popup as popup_dispatch, popup_fallback,
    press_repeat, press_run, titlebar, touch as touch_input,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::motion::live_check;
#[cfg(test)]
#[allow(unused_imports)]
use self::motion::props::*;
#[cfg(test)]
#[allow(unused_imports)]
use self::motion::reveal_phase::{Arrival, RevealChain, RevealEffect, RevealEvent, RevealPhase};
#[cfg(test)]
#[allow(unused_imports)]
use self::motion::tracks::{
    SCROLL_DECAY, any_virtual_extent_correction, mark_ancestors, scrolled_delta_f64,
    virtual_layout_origin_between_in, virtual_omitted_under_in,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::motion::{content_slide, flights, growth_runs, timer_wake, tracks};
#[cfg(test)]
#[allow(unused_imports)]
use self::node_index::NodeIndex;
#[cfg(test)]
#[allow(unused_imports)]
use self::paint::cache_layer::{
    ActiveCache, AnotherFrame, NodeCache, RasterPass, RasterPhase, ScaleSettle,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::paint::helpers::*;
#[cfg(test)]
#[allow(unused_imports)]
use self::paint::inh::{Inh, InhCold, ScaleMotion};
#[cfg(test)]
#[allow(unused_imports)]
use self::paint::soft_edges::{in_fade, inherit_fade};
#[cfg(test)]
#[allow(unused_imports)]
use self::paint::{
    border as border_paint, content as paint_content, exit_mask, keep as paint_keep, pixel_snap,
    raster_check, shadow as shadow_paint, slots as paint_slots, state as paint_state,
    tracks as paint_tracks,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::scroll::drawn::{PixelHold, SnapEvent, SnapPhase};
#[cfg(test)]
#[allow(unused_imports)]
use self::scroll::mode::ScrollMode;
#[cfg(test)]
#[allow(unused_imports)]
use self::scroll::{
    bottom as scroll_bottom, edge as scroll_edge, fling as scroll_fling, mode as scroll_mode,
    nudge as scroll_nudge, offset as scroll_offset, requests, sticky, touch as scroll_touch,
    trackpad as scroll_trackpad, watch as scroll_watch, wheel as scroll_wheel, x as scroll_x,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::selection::select_all;
#[cfg(test)]
#[allow(unused_imports)]
use self::selection::{caret, click as input_click, links, text_marks};
#[cfg(test)]
#[allow(unused_imports)]
use self::turn::{
    Turn, compose_turn, compose_turn_scaled, gpu_presence_scale, has_presented_3d,
    has_uniform_press_scale, is_3d_culled_or_singular, open_turned_layer, presented_press_scale_xy,
    presented_rotate_x, presented_rotate_y, resolve_own_turn, resolve_presence_scale_turn,
    screen_clip_of,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::types::{
    AxisScroll, GlideTo, NodeCold, RowLayout, RowMargin, ScrollState, Stack, WidthHold, XMotion,
};
#[cfg(test)]
#[allow(unused_imports)]
use self::virtual_list::{fill as virtual_fill, row_reorder};
#[cfg(test)]
#[allow(unused_imports)]
use crate::color::{Color, over, srgb_encode};
#[cfg(test)]
#[allow(unused_imports)]
use crate::edit::{EditOutcome, Ime, KeyEvent};
#[cfg(test)]
#[allow(unused_imports)]
use crate::el::{
    Align, Commit, Drag, El, GrowthSpec, InputSpec, MotionSource, Phase, PointerEvent, ScrollSpec,
    Shell, TextSpec, Tx, Visual,
};
#[cfg(test)]
#[allow(unused_imports)]
use crate::flight::{TextFlight, transformed};
#[cfg(test)]
#[allow(unused_imports)]
use crate::growth::GrowTrack;
#[cfg(test)]
#[allow(unused_imports)]
use crate::overlay::options::contains;
#[cfg(test)]
#[allow(unused_imports)]
use crate::render::KIND_EFFECT;
#[cfg(test)]
#[allow(unused_imports)]
use crate::render::{
    Instance, KIND_DASHED, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL,
    KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, NO_CLIP,
};
#[cfg(test)]
#[allow(unused_imports)]
use crate::shape::{LineCap, Op, Shape};
#[cfg(test)]
#[allow(unused_imports)]
use crate::text::Affinity;
#[cfg(test)]
#[allow(unused_imports)]
use crate::text::BrokenParagraph;
#[cfg(test)]
#[allow(unused_imports)]
use crate::text::Cursor;
#[cfg(test)]
#[allow(unused_imports)]
use crate::text::Deco;
#[cfg(test)]
#[allow(unused_imports)]
use crate::text::{GlyphQuad, PaintedDeco, TextFlow, TextLayout, TextSystem};
#[cfg(test)]
#[allow(unused_imports)]
use rune_layout::prelude::*;
#[cfg(test)]
#[allow(unused_imports)]
use rune_motion::{
    Anim, Corners, LayoutAnim, Mount, NodeId, NodeSpec, Phase as PresencePhase, Prop, PropClass,
    Rect as MRect, Scene, Spring, Transition, prop, snap::grid,
};
#[cfg(test)]
#[allow(unused_imports)]
use std::any::Any;
#[cfg(test)]
#[allow(unused_imports)]
use std::marker::PhantomData;
#[cfg(test)]
#[allow(unused_imports)]
use std::rc::Rc;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;

#[cfg(test)]
mod anchor_fit_tests;
#[cfg(test)]
mod anchored_grow_tests;
#[cfg(test)]
mod any_handlers_tests;
#[cfg(test)]
mod aspect_fit_tests;
#[cfg(test)]
mod aspect_ratio_tests;
#[cfg(test)]
mod clip_x_tests;
#[cfg(test)]
mod data_tests;
#[cfg(test)]
mod drop_feedback_tests;
#[cfg(test)]
mod drop_handles_tests;
#[cfg(test)]
mod drop_tests;
#[cfg(test)]
mod drop_text_tests;
#[cfg(test)]
mod elements_tests;
#[cfg(test)]
mod grid_tests;
#[cfg(test)]
mod grid_tracks_tests;
#[cfg(test)]
mod hidden_wake_tests;
#[cfg(test)]
mod key_capture_tests;
#[cfg(test)]
mod languages_tests;
#[cfg(test)]
mod layout_seed_tests;
#[cfg(test)]
mod line_clamp_tests;
#[cfg(test)]
mod live_check_tests;
#[cfg(test)]
mod live_only_tests;
#[cfg(test)]
mod on_key_tests;
#[cfg(test)]
mod panic_recovery_tests;
#[cfg(test)]
mod pixel_snap_tests;
#[cfg(test)]
mod poll_after_handlers_tests;
#[cfg(test)]
mod prefix_layout_tests;
#[cfg(test)]
#[cfg(feature = "media")]
mod recorder_tests;
#[cfg(test)]
mod select_all_tests;
#[cfg(test)]
mod selection_api_tests;
#[cfg(test)]
mod selection_enabled_tests;
#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timer_wake_tests;
#[cfg(test)]
mod trailing_space_tests;
#[cfg(test)]
mod truncate_fade_tests;
#[cfg(test)]
mod truncate_tests;
#[cfg(test)]
#[cfg(feature = "media")]
mod video_tests;
#[cfg(test)]
mod virtual_store_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod anchor {
    #[allow(unused_imports)]
    use super::key_index::KeyIndex;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::el::{Anchor, Side};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::anchor::*;
    #[path = "anchor_boundary_tests.rs"]
    mod boundary_tests;
    #[path = "anchor_index_tests.rs"]
    mod index_tests;
    #[path = "anchor_order_tests.rs"]
    mod order_tests;
    #[path = "anchor_placement_tests.rs"]
    mod placement_tests;
    #[path = "anchor_rect_tests.rs"]
    mod rect_tests;
    #[path = "anchor_zoom_motion_tests.rs"]
    mod zoom_motion_tests;
    #[path = "anchor_zoom_tests.rs"]
    mod zoom_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod fit {
        #[allow(unused_imports)]
        use super::{
            Anchor, CompactStyle, LayoutEngine, Measurement, Node, Side, anchor_bounds,
            anchor_bounds_zoomed, anchor_index, anchor_position, boundary_index,
            clean_viewport_bounds, inherited_zoom, length, rect_all_finite, sanitize_gap,
            sanitize_zoom, sticky, zoomed_gap, zoomed_rect,
        };
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::anchor::fit::*;
        #[path = "anchor/fit_tests.rs"]
        mod fit_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod layout {
        #[allow(unused_imports)]
        use super::{
            Align, Anchor, HashMap, LayoutEngine, MRect, Measurement, Node, NodeId, ScrollState,
            Side, anchor_bounds, anchor_bounds_zoomed, anchor_index, boundary_index,
            clean_viewport_bounds, in_subtree, inherited_zoom, rect_all_finite, sanitize_zoom,
            sticky, types, zoomed_gap, zoomed_rect,
        };
        #[allow(unused_imports)]
        use crate::el::{Flow, Pin};
        #[allow(unused_imports)]
        use crate::runtime::memo_reuse::ReusedSpan;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::anchor::layout::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod deferred {
            #[allow(unused_imports)]
            use super::{
                MRect, Measurement, Node, NodeId, anchor_bounds, anchor_bounds_zoomed,
                anchor_index, anchor_position, boundary_index, clean_viewport_bounds,
                clear_resolved_anchor, in_subtree, inherited_zoom, propagate_placed_subtree_with,
                rect_all_finite, sanitize_zoom, sticky, store_resolved_anchor, zoomed_gap,
                zoomed_rect,
            };
            #[allow(unused_imports)]
            use crate::runtime::memo_reuse::ReusedSpan;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::anchor::layout::deferred::*;
            #[path = "anchor/layout/deferred_tests.rs"]
            mod deferred_tests;
        }
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod api {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::api::elements;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::api::frame;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::api::motion;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::api::selection;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::api::*;

    #[doc(hidden)]
    #[path = "."]
    pub mod paint {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::paint::PaintBuffers;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::api::paint::*;
        #[path = "api/paint_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod commit {
    #[allow(unused_imports)]
    use self::fired::Fired;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::commit::*;
    #[path = "commit/eager_scroll_cull_edge_tests.rs"]
    mod eager_scroll_cull_edge_tests;
    #[path = "commit/eager_scroll_cull_tests.rs"]
    mod eager_scroll_cull_tests;
    #[path = "commit/live_unbind_tests.rs"]
    mod live_unbind_tests;
    #[path = "commit/prune_tests.rs"]
    mod prune_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod apply {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::apply::*;
        #[path = "commit/apply_fast_tests.rs"]
        mod fast_tests;
        #[path = "commit/apply_lazy_tests.rs"]
        mod lazy_tests;
        #[path = "commit/settle_overscan_tests.rs"]
        mod settle_overscan_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod exits {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply::exits::*;
            #[path = "commit/apply/exits_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod flying {
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply::flying::*;
            #[path = "commit/apply/flying_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod growth {
            #[allow(unused_imports)]
            use self::helpers::{apply_causal_pinned_deltas, merge_growth_order, rides_from_end};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply::growth::*;
            #[path = "commit/apply/growth_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod unkeyed {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::apply::unkeyed::*;
            #[cfg(debug_assertions)]
            #[allow(unused_imports)]
            use std::collections::BTreeSet;
            #[cfg(debug_assertions)]
            #[allow(unused_imports)]
            use std::sync::Mutex;
            #[path = "commit/apply/unkeyed_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod apply_scratch {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::apply_scratch::*;
        #[path = "commit/apply_scratch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod eager_scroll_cull {
        #[allow(unused_imports)]
        use self::cache::{
            CachedRows, RowSpan, collect_external_targets, ensure_row_text_shapes,
            resolve_list_rows, subtree_end_reused,
        };
        #[allow(unused_imports)]
        use self::eligibility::{
            PinContext, inset_all_auto, list_style_eligible, margin_non_neg_no_auto,
            node_has_transform_or_motion,
        };
        #[allow(unused_imports)]
        use self::materialize::solve_single_row_subtree;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::Flow;
        #[allow(unused_imports)]
        use rune_layout::{MIN_SCROLL_CULL_ROWS, ScrollCullTarget};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::eager_scroll_cull::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "commit/eager_scroll_cull/materialize_tests.rs"]
        mod materialize_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod flatten {
        #[allow(unused_imports)]
        use self::cold::{pack_cold_owned, pack_cold_ref};
        #[allow(unused_imports)]
        use self::node_prep::{
            inherit_hover_within, inherit_lang, resolve_path_and_id, take_foreground,
        };
        #[allow(unused_imports)]
        use self::source::{
            ChildEnv, ColdMeta, FlattenEl, Picture, ScrollXChild, StyleBuf, apply_scroll_x_child,
            merge_path_handlers, picture_key, picture_side,
        };
        #[allow(unused_imports)]
        use self::text_prep::{prepare_text, text_measure_key};
        #[allow(unused_imports)]
        use super::path::push_segment;
        #[allow(unused_imports)]
        use super::path::push_usize;
        #[allow(unused_imports)]
        use super::path::segment_matches_key;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::ElFlags;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::cold;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::demote_input;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::flatten_node;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::flatten_with_buf;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::iter;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::node_prep;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::source;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::text_prep;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::flatten::*;
        #[path = "commit/flatten_tests.rs"]
        mod flatten_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod plain_reuse {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::flatten::plain_reuse::*;
            #[path = "commit/flatten/plain_reuse_tests.rs"]
            mod plain_reuse_tests;
            #[path = "commit/flatten/plain_reuse_unkeyed_tests.rs"]
            mod plain_reuse_unkeyed_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod container {
                #[allow(unused_imports)]
                use super::super::iter::FlattenInput;
                #[allow(unused_imports)]
                use super::super::*;
                #[allow(unused_imports)]
                use super::{MAX_PLAIN_REUSE_CHILDREN, try_reuse_plain_same_slot};
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::flatten::plain_reuse::container::*;
                #[path = "commit/flatten/plain_reuse/container_tests.rs"]
                mod container_tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod live_size {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::live_size::*;
        #[path = "commit/live_size/reflow_edge_tests.rs"]
        mod live_text_reflow_edge_tests;
        #[path = "commit/live_text_reflow_tests.rs"]
        mod live_text_reflow_tests;
        #[path = "commit/live_size_review_tests.rs"]
        mod review_tests;
        #[path = "commit/live_size_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod indices {
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::live_size::indices::*;
            #[path = "commit/live_size/indices_tests.rs"]
            mod tests;
            #[path = "commit/live_size/text_reuse_tests.rs"]
            mod text_reuse_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod reflow {
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            use crate::el::{Anchor, Flow, Pin};
            #[allow(unused_imports)]
            use crate::runtime::anchor::{anchor_index_in, boundary_index_live};
            #[allow(unused_imports)]
            use crate::runtime::key_index::KeyIndex;
            #[allow(unused_imports)]
            use crate::runtime::types::InputIndices;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::live_size::reflow::*;
            #[path = "commit/live_size/reflow_rebuild_tests.rs"]
            mod reflow_rebuild_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod measure {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::ElFlags;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::measure::*;
        #[path = "commit/region_virtual_rows_tests.rs"]
        mod region_virtual_rows_tests;
        #[path = "commit/measure/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod virtuals {
            #[allow(unused_imports)]
            use self::scroll_ctx::{
                AxisScrollCtx, HintedIter, OwnedAxisScrollCtx, WindowedList, windowed_lists,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::measure::virtuals::*;
            #[path = "commit/measure/virtuals/axis_scrollport_tests.rs"]
            mod axis_scrollport_tests;
            #[path = "commit/measure/virtuals/grid_measure_tests.rs"]
            mod grid_measure_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod keeps {
                #[allow(unused_imports)]
                use crate::runtime::virtual_list::enclosing_growth as eg;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::measure::virtuals::keeps::*;
                #[path = "commit/measure/virtuals/keeps_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod resize_proportion {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::el::virtual_list::{SelectBudget, VirtualList, VirtualListUndo};
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::measure::virtuals::resize_proportion::*;
                #[path = "commit/measure/virtuals/resize_proportion_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod window {
                #[allow(unused_imports)]
                use super::scroll_ctx::{exact_need_for_virtual, warn_virtual_once};
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::measure::virtuals::window::*;
                #[path = "commit/measure/virtuals/window_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod memo_reuse {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::memo_reuse::*;
        #[path = "memo_reuse_live_text_tests.rs"]
        mod live_text_tests;
        #[path = "memo_reuse_scaling_tests.rs"]
        mod scaling_tests;
        #[path = "memo_reuse_tests.rs"]
        mod tests;
        #[path = "commit/wrap_glide_reuse_tests.rs"]
        mod wrap_glide_reuse_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod cache_commit {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::memo_reuse::cache_commit::*;
            #[path = "commit/memo_reuse/cache_commit_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod parked {
            #[allow(unused_imports)]
            use self::data::{NestedFlat, ParkedAt, ParkedFlatCore, ParkedLayoutSnap};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::memo_reuse::parked::*;
            #[allow(unused_imports)]
            use std::collections::VecDeque;
            #[path = "commit/memo_reuse/parked_row_tests.rs"]
            mod row_tests;
            #[path = "commit/memo_reuse/parked_tests.rs"]
            mod tests;
            #[path = "commit/memo_reuse/parked_warm_tests.rs"]
            mod warm_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod siblings {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::memo_reuse::siblings::*;
            #[path = "commit/memo_reuse/siblings_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod parked_virtuals {
        #[allow(unused_imports)]
        use crate::el::virtual_list::{VirtualList, VirtualParkEnv};
        #[allow(unused_imports)]
        use crate::runtime::HashMap;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::parked_virtuals::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "commit/parked_virtuals_tests.rs"]
        mod tests;
        #[cfg(not(target_arch = "wasm32"))]
        #[path = "commit/parked_virtuals_trim_tests.rs"]
        mod trim_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod portal {
        #[allow(unused_imports)]
        use super::path::{portal_prefix, push_portal_root, push_segment};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::portal::PortalFlags;
        #[allow(unused_imports)]
        use crate::el::portal::{overlay_target_gen, portal_gen, scan_portal_flags};
        #[allow(unused_imports)]
        use crate::el::{ElFlags, EscapeBand, Flow, OverlayTarget, PortalMeta, PortalSlot};
        #[allow(unused_imports)]
        use rune_motion::Spring;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::portal::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "commit/portal_lifecycle_tests.rs"]
        mod lifecycle_tests;
        #[path = "commit/portal_regression_tests.rs"]
        mod regression_tests;
        #[path = "commit/portal_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod prune {
        #[allow(unused_imports)]
        use self::flags::{
            F_ABOVE, F_BACKDROP_BOUNDARY, F_CACHE, F_DISABLED, F_DISSOLVE, F_DRAWN_LAYOUT,
            F_EXPLICIT_CURSOR, F_GROUP_MOTION, F_GROUP_SCALE, F_HOVER_ALONE, F_HOVER_CHANGE,
            F_HOVER_GROUP, F_HOVER_OR_PRESS, F_HOVER_SCALE, F_HOVER_SHARE, F_ICON_HELP, F_KEY_UP,
            F_LINK_HELP, F_LINK_HOVER, F_LIVE_PIXELS, F_LOOP, F_MOUNT, F_NON_PREORDER,
            F_PAINT_ORDER, F_PIXEL_ASPECT, F_POINTER_LOCK, F_POINTER_MOVE, F_RAISE,
            F_RETAINED_LAYER, F_SECURE, F_STICKY, F_TEXT_HELP, F_TEXT_HOVER_OFFSET, F_UNMOUNT,
            classify_node_flags, propagate_secure_flags,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::prune::*;
        #[path = "commit/incremental_lists_tests.rs"]
        mod incremental_lists_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod relayout {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::relayout::measure;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::relayout::*;
        #[path = "commit/relayout/paragraph_reuse_tests.rs"]
        mod paragraph_reuse_tests;
        #[path = "commit/relayout/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod remount {
        #[allow(unused_imports)]
        use self::emit::{ListPlan, Plan};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::remount::*;
        #[path = "commit/remount/boundary_fallback_tests.rs"]
        mod boundary_fallback_tests;
        #[path = "commit/remount/boundary_multi_tests.rs"]
        mod boundary_multi_tests;
        #[path = "commit/remount/boundary_overlay_tests.rs"]
        mod boundary_overlay_tests;
        #[path = "commit/remount/boundary_parity_tests.rs"]
        mod boundary_parity_tests;
        #[path = "commit/remount/boundary_scoping_tests.rs"]
        mod boundary_scoping_tests;
        #[path = "commit/remount/scratch_tests.rs"]
        mod scratch_tests;
        #[path = "commit/settle_unpinned_tests.rs"]
        mod settle_unpinned_tests;
        #[path = "commit/remount/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod boundary {
            #[allow(unused_imports)]
            use self::validation::{fixed_box_edges_ok, is_auto_or_fixed_lpa, is_fixed_lpa};
            #[allow(unused_imports)]
            use super::emit::{ListPlan, Plan};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::remount::boundary::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod reads {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::remount::boundary::reads::*;
                #[path = "commit/remount/boundary/reads_tests.rs"]
                mod tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod solve {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use super::{
                    EmitBoundary, RemountBoundaryBlocker, RemountBoundaryEnv,
                    validate_interior_subtree,
                };
                #[allow(unused_imports)]
                use crate::el::{Flow, Pin};
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::remount::boundary::solve::*;
                #[path = "commit/remount/boundary/solve_tests.rs"]
                mod solve_tests;
            }
            #[doc(hidden)]
            #[path = "."]
            pub mod validation {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                use crate::el::Pin;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::remount::boundary::validation::*;
                #[path = "commit/remount/boundary/validation_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod retained {
        #[allow(unused_imports)]
        use self::eligibility::{
            arr_close, el_splice_blocker, has_interior_scrollport, move_slice_preserving_inputs,
            node_has_external_layout_dep, node_subtree_spliceable, path_eq_or_under, rect_close,
            repair_child_keys,
        };
        #[allow(unused_imports)]
        use self::solve::{
            UntouchedScan, has_definite_size, is_independent_subtree_container,
            mark_plans_dirty_to_root,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::memo::retained::{RetainedBuilderFn, RetainedFallbackReason};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::retained::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "commit/retained/latch_tests.rs"]
        mod latch_tests;
        #[path = "commit/retained/scroll_splice_tests.rs"]
        mod scroll_splice_tests;
        #[path = "commit/retained/subtree_layout_tests.rs"]
        mod subtree_layout_tests;
        #[path = "commit/retained/virtual_splice_tests.rs"]
        mod virtual_splice_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod eligibility {
            #[allow(unused_imports)]
            use super::solve::UntouchedScan;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::ElFlags;
            #[allow(unused_imports)]
            use crate::memo::retained::{EnvStamp, RetainedFallbackReason};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::retained::eligibility::*;
            #[allow(unused_imports)]
            use std::ops::Range;
            #[path = "commit/retained/ime_splice_tests.rs"]
            mod ime_splice_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_layout {
        #[allow(unused_imports)]
        use self::elision::{cut_bounds, has_pill_overlap};
        #[allow(unused_imports)]
        use self::leaf_measure::placeholder_height;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::CeilTo;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::ChangedParagraphs;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::FIT_SLACK;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::ReleasedText;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::ReleasedTextMap;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::can_keep_carried_single_line_layout;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::can_keep_live_text_layout;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::can_keep_reused_text_layout;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::caret_index;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::clamped_height;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::content_width;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::custom_elision;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::edited;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::elide_custom_layout;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::line_alignment;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::needs_inline_placement;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::placeholder_indent;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::placeholder_measure_key;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::placeholder_options;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::placeholder_vgap;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::placeholder_wraps;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::plain_wrap;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::release_kept_layouts;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::release_non_paragraph_layout;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::seq_columns_height_changed;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::single_line_fits_without_elision;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::single_line_offset;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::single_line_scroll;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_extent;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_height;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_width_sensitive;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_x;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_x_flow;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::text_y;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::commit::text_layout::*;
        #[path = "commit/text_layout_reuse_tests.rs"]
        mod reuse_tests;
        #[path = "commit/text_layout_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod elision {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::elision::Elision;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::elision::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod bounded {
                #[allow(unused_imports)]
                use super::super::{FIT_SLACK, Rc, TextSpec, TextSystem};
                #[allow(unused_imports)]
                use super::{
                    Elision, cut_bounds, last_line_width, spec_elide_keys, spec_middle_options,
                };
                #[allow(unused_imports)]
                use crate::text::BrokenParagraph;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::commit::text_layout::elision::bounded::*;
                #[path = "commit/text_layout/elision/bounded_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod leaf_measure {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::commit::text_layout::leaf_measure::*;
            #[path = "commit/text_layout/leaf_measure_tests.rs"]
            mod tests;
        }
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod cx {
    #[allow(unused_imports)]
    use crate::{El, col, el, row, text};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::cx::*;
    #[path = "cx/display_features_tests.rs"]
    mod display_features_tests;
    #[path = "cx/edr_headroom_tests.rs"]
    mod edr_headroom_tests;
    #[path = "cx/network_status_tests.rs"]
    mod network_status_tests;
    #[path = "cx/provided_tests.rs"]
    mod provided_tests;
    #[path = "cx/shader_status_tests.rs"]
    mod shader_status_tests;
    #[path = "cx/viewport_tests.rs"]
    mod viewport_tests;
    #[path = "cx/window_size_tests.rs"]
    mod window_size_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod edr_headroom {
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::edr_headroom::*;
        #[path = "cx/edr_headroom_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keyboard_inset {
        #[allow(unused_imports)]
        use crate::el::KeyboardDismissMode;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::runtime::input::action::Action;
        #[allow(unused_imports)]
        use rune_motion::NodeId;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::keyboard_inset::*;
        #[path = "cx/keyboard_inset_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod network_status {
        #[allow(unused_imports)]
        use crate::runtime::{AppDriver, RuntimeCore};
        #[allow(unused_imports)]
        use crate::{NetworkStatus, PanicPhase};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::network_status::*;
        #[path = "cx/network_status_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shader_status {
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::shader_status::*;
        #[path = "cx/shader_status_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod viewport {
        #[allow(unused_imports)]
        use crate::Cx;
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::cx::viewport::*;
        #[path = "cx/viewport_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod edge_pump {
    #[allow(unused_imports)]
    use crate::machine::{Attempt, Effects, Seq};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::edge_pump::*;
    #[path = "edge_pump/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod elements {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::elements::MatchedHandover;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::elements::Pose;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::elements::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod inspect {
        #[cfg(feature = "media")]
        #[allow(unused_imports)]
        use super::super::HashMap;
        #[allow(unused_imports)]
        use super::super::{
            Color, HashSet, Node, P_FILL, P_HOVER, P_HOVER_C, P_PRESS, P_PRESS_C, RuntimeCore,
            group_paint_lit, over, paint, paint_tracks, premul, step_up, types,
        };
        #[allow(unused_imports)]
        use rune_layout::prelude::{CompactLength, CoreStyle, Display, FlexboxContainerStyle};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::inspect::*;
        #[path = "elements/inspect_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod occluders {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::occluders::Occluder;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::occluders::*;
        #[path = "elements/occluders_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod overflow {
        #[allow(unused_imports)]
        use super::super::{Node, RuntimeCore, is_elided_inline_child};
        #[allow(unused_imports)]
        use crate::text::TextFlow;
        #[allow(unused_imports)]
        use rune_layout::prelude::{CompactLength, Display, FlexDirection as TaffyFlexDirection};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::overflow::*;
        #[cfg(debug_assertions)]
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[path = "elements/overflow_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod role_query {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::a11y::{Action, ActionData, ActionRequest, Role, TreeId};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::role_query::RoleQueryError;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::role_query::*;
        #[path = "elements/role_query_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod text_hit {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::elements::text_hit::*;
        #[path = "elements/text_hit_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod font_families {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::font_families::*;
    #[path = "font_families_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod frame {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::frame::motion;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::frame::*;
    #[path = "frame/cold_outline_guard_tests.rs"]
    mod cold_outline_guard_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod hidden {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::hidden::*;
        #[path = "frame/app_wake_tests.rs"]
        mod app_wake_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod idle_paint {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::idle_paint::*;
        #[path = "frame/idle_paint_draw_tests.rs"]
        mod draw_tests;
        #[path = "frame/idle_paint_hover_tests.rs"]
        mod hover_tests;
        #[path = "frame/idle_paint_loop_tests.rs"]
        mod loop_tests;
        #[path = "frame/pixels_fast_tests.rs"]
        mod pixels_fast_tests;
        #[path = "frame/idle_paint_stamp_tests.rs"]
        mod stamp_tests;
        #[path = "frame/idle_paint_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod mount {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::mount::*;
        #[path = "frame/mount_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod wakes {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::frame::wakes::*;
        #[path = "frame/wakes_focus_tests.rs"]
        mod focus_tests;
        #[path = "frame/wakes_tests.rs"]
        mod tests;
        #[path = "frame/wall_wakes_tests.rs"]
        mod wall_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod hooks {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::hooks::grid;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::hooks::selection;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::hooks::*;
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[cfg(all(target_os = "windows", feature = "media"))]
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::sync::OnceLock;
    #[path = "hooks_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[cfg(feature = "hot")]
#[doc(hidden)]
#[path = "runtime"]
pub mod hot {
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::hot::patched_or_original;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::hot::*;
    #[allow(unused_imports)]
    use std::path::Path;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex, OnceLock};
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::time::Duration;
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod library {
        #[allow(unused_imports)]
        use super::Hub;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hot::library::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use std::fs;
        #[allow(unused_imports)]
        use std::io::{BufRead, BufReader, Write};
        #[allow(unused_imports)]
        use std::net::{SocketAddr, TcpStream};
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[allow(unused_imports)]
        use std::sync::{Mutex, OnceLock};
        #[allow(unused_imports)]
        use std::time::Duration;
        #[path = "hot/library_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod ws {
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::hot::ws::*;
        #[allow(unused_imports)]
        use std::collections::hash_map::RandomState;
        #[allow(unused_imports)]
        use std::hash::{BuildHasher, Hasher};
        #[allow(unused_imports)]
        use std::io::{self, BufRead, BufReader, Read, Write};
        #[allow(unused_imports)]
        use std::net::{SocketAddr, TcpStream};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[path = "hot/ws_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod input {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::input::api;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::input::*;
    #[path = "input/aria_disabled_pressable_tests.rs"]
    mod aria_disabled_pressable_tests;
    #[path = "input/input_cause_tests.rs"]
    mod input_cause_tests;
    #[path = "input/substitutions_tests.rs"]
    mod substitutions_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod action {
        #[cfg(debug_assertions)]
        #[allow(unused_imports)]
        use self::queue::{handler_name_for, stall_path};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::Action;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::PasteTarget;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::SecondaryRepost;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::WheelAction;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::WheelRepost;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::WheelRepostTarget;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::dispatch;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::host_callbacks;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::queue;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::action::*;
        #[path = "input/action_merge_tests.rs"]
        mod merge_tests;
        #[path = "input/action_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod app_drag {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use rune_el::app_drag::{
            AppDragId, AppDragWindowId, DragPayload, PayloadDragEndFn, PayloadDragOutcome,
            PayloadHoverFn,
        };
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_drag::dispatch;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_drag::pointer;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_drag::*;
        #[path = "input/app_drag/handoff_tests.rs"]
        mod handoff_tests;
        #[path = "input/app_drag/multi_type_tests.rs"]
        mod multi_type_tests;
        #[path = "input/app_drag_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod app_ime {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_ime::KeyboardEdit;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_ime::KeyboardTarget;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::app_ime::*;
        #[path = "input/app_ime_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod arena {
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::arena::*;
        #[path = "input/arena/dispatch_tests.rs"]
        mod dispatch_tests;
        #[path = "input/arena/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod autoscroll {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::PointerButton;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::runtime::scroll::snap as scroll_snap;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::autoscroll::*;
        #[path = "input/autoscroll_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod capture {
        #[allow(unused_imports)]
        use crate::PointerButton;
        #[allow(unused_imports)]
        use crate::el::Drag;
        #[allow(unused_imports)]
        use crate::runtime::types::TreeState;
        #[allow(unused_imports)]
        use rune_motion::NodeId;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::capture::*;
        #[path = "input/capture_hit_tests.rs"]
        mod hit_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod directional_focus {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::edit::Key;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::directional_focus::*;
        #[path = "input/directional_focus_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drop {
        #[allow(unused_imports)]
        use self::handles::DragPayload;
        #[allow(unused_imports)]
        use self::hold::{FileHold, HoldEffect, HoldEvent, step_hold};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::drag_out::{DragOperation, DragOperations};
        #[allow(unused_imports)]
        use crate::el::drop::{DropFileHandlesFn, DropFilesFn};
        #[allow(unused_imports)]
        use crate::el::{DropDescription, DropFeedback, DropHoverFn, FileDragId, PointerEvent};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::drop::hover;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::drop::*;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "input/drop/drop_tests.rs"]
        mod drop_tests;
        #[path = "input/drop_hold_tests.rs"]
        mod hold_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod edge_drag {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::SwipeEdge;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::edge_drag::*;
        #[path = "input/edge_drag_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod field_menu {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::labels::label;
        #[allow(unused_imports)]
        use crate::popup_menu::{PopupAnchor, Request};
        #[allow(unused_imports)]
        use crate::{Key, Label, Mods, PopupItem, PopupMenu};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::field_menu::*;
        #[path = "input/field_menu_disable_tests.rs"]
        mod disable_tests;
        #[path = "input/field_menu_selection_tests.rs"]
        mod selection_tests;
        #[path = "input/field_menu_spell_tests.rs"]
        mod spell_tests;
        #[path = "input/field_menu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod focus {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::edit::Key;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::focus::keys;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::focus::*;
        #[path = "input/focus/back_gesture_tests.rs"]
        mod back_gesture_tests;
        #[path = "input/focus/boundary_exit_tests.rs"]
        mod boundary_exit_tests;
        #[path = "input/focus_change_tests.rs"]
        mod change_tests;
        #[path = "input/focus/disabled_request_tests.rs"]
        mod disabled_request_tests;
        #[path = "input/focus/follows_tests.rs"]
        mod follows_tests;
        #[path = "input/focus/group_config_tests.rs"]
        mod group_config_tests;
        #[path = "input/focus/group_ring_tests.rs"]
        mod group_ring_tests;
        #[path = "input/focus_key_tests.rs"]
        mod key_tests;
        #[path = "input/focus/keyboard_only_tests.rs"]
        mod keyboard_only_tests;
        #[path = "input/focus/landmark_entry_tests.rs"]
        mod landmark_entry_tests;
        #[path = "input/focus/magic_tap_tests.rs"]
        mod magic_tap_tests;
        #[path = "input/focus/ring_tests.rs"]
        mod ring_tests;
        #[path = "input/focus/step_in_tests.rs"]
        mod step_in_tests;
        #[path = "input/focus/tab_always_tests.rs"]
        mod tab_always_tests;
        #[path = "input/focus_tab_view_tests.rs"]
        mod tab_view_tests;
        #[path = "input/focus_tests.rs"]
        mod tests;
        #[path = "input/focus_tracked_tests.rs"]
        mod tracked_tests;
        #[path = "input/focus/type_select_tests.rs"]
        mod type_select_tests;
        #[path = "input/focus/virtual_group_tests.rs"]
        mod virtual_group_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod sync {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::focus::sync::*;
            #[path = "input/focus/settle_focus_tests.rs"]
            mod settle_focus_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod gesture {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::input::canvas_input::CanvasInput;
        #[allow(unused_imports)]
        use crate::machine::Attempt;
        #[allow(unused_imports)]
        use crate::runtime::scroll_x::WheelOwner;
        #[allow(unused_imports)]
        use crate::{GesturePhase, MagnifyEvent, PointerButton, RotateEvent, WheelEvent};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::gesture::*;
        #[path = "input/disabled_gesture_tests.rs"]
        mod disabled_gesture_tests;
        #[path = "input/gesture_tests.rs"]
        mod gesture_tests;
        #[path = "input/modal_wheel_tests.rs"]
        mod modal_wheel_tests;
        #[path = "input/gesture_routing_tests.rs"]
        mod tests;
        #[path = "input/wheel_passes_below_tests.rs"]
        mod wheel_passes_below_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod wheel {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::input::canvas_input::WheelRoute;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::gesture::wheel::*;
            #[path = "input/gesture/wheel_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod help {
        #[allow(unused_imports)]
        use self::machine::*;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::help::*;
        #[path = "input/help_anchor_tests.rs"]
        mod anchor_tests;
        #[path = "input/help_keys_tests.rs"]
        mod key_tests;
        #[path = "input/help_tests.rs"]
        mod tests;
        #[path = "input/text_help_tests.rs"]
        mod text_help_tests;
        #[path = "input/help_wait_tests.rs"]
        mod wait_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod draw {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::help::draw::*;
            #[path = "input/help/draw_snapshot_tests.rs"]
            mod snapshot_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hit {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::hit::*;
        #[path = "input/hit/index_tests.rs"]
        mod index_tests;
        #[path = "input/hit/large_content_tests.rs"]
        mod large_content_tests;
        #[path = "input/hit/packed_tests.rs"]
        mod packed_tests;
        #[path = "input/hit/presented_cursor_tests.rs"]
        mod presented_cursor_tests;
        #[path = "input/hit/register_tests.rs"]
        mod register_tests;
        #[path = "input/hit_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hover {
        #[allow(unused_imports)]
        use self::hold::{Within, set_opt_path, sync_within_paths};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::hover::*;
        #[path = "hover_capture_tests.rs"]
        mod capture_tests;
        #[path = "hover_shared_capture_tests.rs"]
        mod shared_capture_tests;
        #[path = "hover_tests.rs"]
        mod tests;
        #[path = "input/hover/touch_hover_tests.rs"]
        mod touch_hover_tests;
        #[path = "hover_within_tests.rs"]
        mod within_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod interaction {
            #[allow(unused_imports)]
            use super::hold::{FlipKind, retain_active_track, track_active_id};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::hover::interaction::*;
            #[path = "input/hover/interaction_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod hover_delay {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::hover_delay::*;
        #[path = "input/hover_delay_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod key_releases {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::PhysicalKeyCode;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::key_releases::*;
        #[path = "input/space_release_tests.rs"]
        mod space_release_tests;
        #[path = "input/key_releases_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keymap {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::{KeymapSnapshot, KeymapTxOp};
        #[allow(unused_imports)]
        use crate::input::keymap::machine::{
            BufferedKey, ChordEffect, ChordEvent, ChordMachine, PendingScope,
        };
        #[allow(unused_imports)]
        use crate::input::keymap::{ActionScope, KeyContext, KeySequence, Keymap};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::keymap::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "input/keymap/focus_chain_tests.rs"]
        mod focus_chain_tests;
        #[path = "input/keymap_tests.rs"]
        mod tests;
        #[path = "input/keymap/window_fallback_tests.rs"]
        mod window_fallback_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keys {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::keys::scroll;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::keys::*;
        #[path = "input/key_layer_tests.rs"]
        mod key_layer_tests;
        #[path = "input/key_platform_tests.rs"]
        mod key_platform_tests;
        #[path = "input/key_preview_tests.rs"]
        mod key_preview_tests;
        #[path = "input/key_scroll_tests.rs"]
        mod key_scroll_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod long_press {
        #[allow(unused_imports)]
        use super::pointer::velocity::DragVelocity;
        #[allow(unused_imports)]
        use super::touch::{HoldEvent, TouchHoldPolicy};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::types::TreeState;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::long_press::*;
        #[path = "input/long_press_pointer_kinds_tests.rs"]
        mod pointer_kinds_tests;
        #[path = "input/long_press_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod modal_focus {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::modal_focus::*;
        #[path = "input/modal_scope_tests.rs"]
        mod scope_tests;
        #[path = "input/modal_focus_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod modifier_keys {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::motion::live_check::fold_retained;
        #[allow(unused_imports)]
        use crate::{Key, Modifier, Mods, PhysicalInput, PhysicalKeyCode as Code};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::modifier_keys::*;
        #[path = "input/modifier_keys_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod paste {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::paste::MAX_PENDING_PASTES;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::paste::PasteRequest;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::paste::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "input/paste_tests.rs"]
        mod paste_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod physical {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::motion::live_check::fold_retained;
        #[allow(unused_imports)]
        use crate::{PhysicalInput, PhysicalKeyCode};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::physical::Unhandled;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::physical::*;
        #[path = "input/modifier_batch_tests.rs"]
        mod modifier_batch_tests;
        #[path = "input/physical_activation_tests.rs"]
        mod physical_activation_tests;
        #[path = "input/physical_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::pointer::*;
        #[path = "input/pointer/click_slop_tests.rs"]
        mod click_slop_tests;
        #[path = "input/pointer/control_click_presses_tests.rs"]
        mod control_click_presses_tests;
        #[path = "input/pointer/event_time_tests.rs"]
        mod event_time_tests;
        #[path = "input/pointer/map_tests.rs"]
        mod map_tests;
        #[path = "input/pointer/modified_press_tests.rs"]
        mod modified_press_tests;
        #[path = "input/pointer/pressing_change_tests.rs"]
        mod pressing_change_tests;
        #[path = "input/pointer/telemetry_tests.rs"]
        mod telemetry_tests;
        #[path = "input/pointer/warmup_tests.rs"]
        mod warmup_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod claim {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use rune_motion::NodeId;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer::claim::*;
            #[path = "input/pointer/claims_drag_axis_handoff_tests.rs"]
            mod handoff_tests;
            #[path = "input/pointer/claims_drag_axis_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod drag {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer::drag::*;
            #[path = "input/pointer/cancel_touch_modal_tests.rs"]
            mod cancel_touch_modal_tests;
            #[path = "input/pointer/drag_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod press {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer::press::*;
            #[path = "input/pointer/press_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod velocity {
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            use crate::runtime::scroll_trackpad::VelocityTrack;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::pointer::velocity::*;
            #[path = "input/pointer/velocity_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pointer_lock {
        #[allow(unused_imports)]
        use crate::{PointerButton, PointerButtonEvent, PointerGrab, PointerMode};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::pointer_lock::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "input/pointer_mode_tests.rs"]
        mod mode_tests;
        #[path = "input/pointer_lock_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod popup_fallback {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::popup_menu::{PopupAnchor, PopupMenuRequest};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::popup_fallback::*;
        #[path = "input/popup_fallback_open_tests.rs"]
        mod open_tests;
        #[path = "input/popup_fallback_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod press_repeat {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::press_repeat::*;
        #[path = "input/press_repeat_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod press_run {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::press_run::*;
        #[path = "input/press_run_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod primary_selection {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::clipboard::tx::PrimaryProvider;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::primary_selection::*;
        #[allow(unused_imports)]
        use std::hash::BuildHasher;
        #[path = "input/primary_selection_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod secondary {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::secondary::*;
        #[path = "input/modal_secondary_repost_tests.rs"]
        mod modal_secondary_repost_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod titlebar {
        #[allow(unused_imports)]
        use super::*;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::DragHit;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::DragHitKind;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::WindowMenu;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::WindowMenuTrigger;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::drag_hit_at;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::titlebar::*;
        #[path = "input/titlebar_caption_motion_tests.rs"]
        mod caption_motion_tests;
        #[path = "input/titlebar_press_tests.rs"]
        mod press_tests;
        #[path = "input/titlebar_tests.rs"]
        mod tests;
        #[path = "input/titlebar_window_menu_tests.rs"]
        mod window_menu_tests;
        #[path = "input/titlebar_zoom_tests.rs"]
        mod zoom_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod touch {
        #[allow(unused_imports)]
        use self::hold::{HOST_HOLD_FALLBACK, compensated_hold_due, hold_duration};
        #[allow(unused_imports)]
        use self::hold::{LONG_PRESS, sanitize_long_press};
        #[allow(unused_imports)]
        use super::touch_machine::{Finger, PanOrigin};
        #[allow(unused_imports)]
        use super::touch_machine::{
            Mode, SlopResolution, TouchEffect, TouchInput, TouchState, TwoFingerTargets, step_touch,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::input::touch::*;
        #[path = "input/touch_catch_tests.rs"]
        mod catch_tests;
        #[path = "input/touch_controls_tests.rs"]
        mod controls_tests;
        #[path = "input/touch_drag_axis_tests.rs"]
        mod drag_axis_tests;
        #[path = "input/touch_fling_boost_tests.rs"]
        mod fling_boost_tests;
        #[path = "input/touch_hold_tests.rs"]
        mod hold_tests;
        #[path = "input/touch_modality_tests.rs"]
        mod modality_tests;
        #[path = "input/touch_multi_tests.rs"]
        mod multi_tests;
        #[path = "input/touch_payload_drag_tests.rs"]
        mod payload_drag_tests;
        #[path = "input/touch_pinch_tests.rs"]
        mod pinch_tests;
        #[path = "input/touch_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod press_delay {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::touch::press_delay::*;
            #[path = "input/touch/press_delay_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod raw {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::TouchEvent;
            #[allow(unused_imports)]
            use crate::el::PointerTelemetry;
            #[allow(unused_imports)]
            use crate::input::canvas_input::TouchFn;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::input::touch::raw::*;
            #[path = "input/touch/raw_tests.rs"]
            mod tests;
        }
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod layout_read {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::layout_read::*;
    #[cfg(all(feature = "text-edit", feature = "text-full"))]
    #[path = "layout_read/field_selection_cache_tests.rs"]
    mod field_selection_cache_tests;
    #[path = "layout_read/tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod reports {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::layout_read::reports::*;
        #[allow(unused_imports)]
        use std::hash::{Hash, Hasher};
        #[path = "layout_read/fast_paths_tests.rs"]
        mod fast_paths_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod motion {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::motion::*;
    #[path = "motion/completion_tests.rs"]
    mod completion_tests;
    #[path = "motion/rest_within_tests.rs"]
    mod rest_within_tests;
    #[path = "motion/shape_links_tests.rs"]
    mod shape_links_tests;
    #[path = "motion/tabular_live_text_tests.rs"]
    mod tabular_live_text_tests;
    #[path = "motion/transition_opacity_motion_tests.rs"]
    mod transition_opacity_motion_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod content_slide {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::content_slide::*;
        #[path = "motion/content_slide_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod flight_clip {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::paint::soft_edges::fade_extent;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::flight_clip::*;
        #[path = "motion/flight_clip_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod flights {
        #[allow(unused_imports)]
        use super::launches::{Airborne, LaunchEffect, LaunchPhase, Launched};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::flights::*;
        #[path = "motion/flights_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod fold_hold {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::fold_hold::*;
        #[path = "motion/fold_hold_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod growth_runs {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::growth::{FoldGlide, GrowTrack};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::growth_runs::*;
        #[path = "motion/growth_runs_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod landed {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::motion::MotionIntent;
        #[allow(unused_imports)]
        use rune_motion::Intent;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::landed::*;
        #[path = "motion/landed_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod live_latch {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::live_latch::*;
        #[allow(unused_imports)]
        use std::sync::atomic::Ordering;
        #[path = "motion/live_latch_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod latch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::live_latch::latch::*;
            #[path = "motion/live_latch/latch_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod reorder {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::reorder::*;
        #[path = "row_reorder_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod reveal_phase {
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::reveal_phase::*;
        #[path = "motion/reveal_phase_tests.rs"]
        mod unit_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod rewind {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::rewind::*;
        #[allow(unused_imports)]
        use std::mem::size_of;
        #[path = "motion/rewind_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod timer_wake {
        #[allow(unused_imports)]
        use self::deadlines::KeyedWakeDeadline;
        #[allow(unused_imports)]
        use self::wall::WallWakeState;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::timer_wake::PreparedUiConsume;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::timer_wake::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod wall {
            #[allow(unused_imports)]
            use crate::clock::{NS_PER_SEC, system_time_to_unix_ns, unix_ns_to_system_time};
            #[allow(unused_imports)]
            use crate::time::SystemTime;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::timer_wake::wall::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[path = "motion/timer_wake/wall_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod tracks {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::tracks::*;
        #[path = "motion/tracks_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod unseen_presence {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::Flow;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::unseen_presence::*;
        #[path = "motion/unseen_presence_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod node_lists {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::node_lists::*;
    #[path = "node_lists_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod paint {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::paint::*;
    #[path = "paint/grid_reshape_tests.rs"]
    mod grid_reshape_tests;
    #[path = "paint/rigid_snap_tests.rs"]
    mod rigid_snap_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod bands {
        #[allow(unused_imports)]
        use crate::render::{Instance, KIND_SHADOW, corner_extent};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::bands::*;
        #[path = "bands_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod blend {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::text::FontSmoothing;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::apron_key;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::glyph;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::icon_inst;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::icon_inst_filtered;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::premul;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::blend::*;
        #[path = "paint/blend_mode_tests.rs"]
        mod blend_mode_tests;
        #[path = "paint/color_matrix_tests.rs"]
        mod color_matrix_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod build {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::build::cold;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::build::*;
        #[path = "paint/build/frame_perf_tests.rs"]
        mod frame_perf_tests;
        #[path = "paint/build/outline_parity_tests.rs"]
        mod outline_parity_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod drag_preview {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::app_drag::{
                ActiveAppDragInfo, AppDragId, DEFAULT_DRAG_PREVIEW_OPACITY, PreviewBuildFn,
            };
            #[allow(unused_imports)]
            use crate::el::{El, el, text as el_text};
            #[allow(unused_imports)]
            use crate::runtime::commit::{flatten, inline, memo_reuse, relayout, text_layout};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::drag_preview::PreparedDragPreview;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::drag_preview::*;
            #[path = "paint/build/drag_preview_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod layers {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::paint::content::clip::{rounded_contains, trim_round_mask};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::layers::cold;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::layers::*;
            #[path = "paint/build/layers_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod primitives {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::primitives::cold;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::primitives::*;
            #[path = "paint/build/group_paint_tests.rs"]
            mod group_paint_tests;
            #[path = "paint/build/hover_radius_tests.rs"]
            mod hover_radius_tests;
            #[path = "paint/build/shadow_outside_tests.rs"]
            mod shadow_outside_tests;
            #[path = "paint/build/slant_tests.rs"]
            mod slant_tests;
            #[path = "paint/build/primitives_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod scaled {
            #[allow(unused_imports)]
            use super::subtree::{
                MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, SavedNodeScratch, WalkOrder,
                restore_node_scratch, save_node_scratch,
            };
            #[allow(unused_imports)]
            use super::*;
            #[cfg(not(feature = "media"))]
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::scaled::ScaledPaint;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::scaled::*;
            #[allow(unused_imports)]
            use std::fmt;
            #[path = "paint/build/scaled_rect_tests.rs"]
            mod rect_tests;
            #[path = "paint/build/scaled_screen_scale_tests.rs"]
            mod screen_scale_tests;
            #[path = "paint/build/scaled_tests.rs"]
            mod tests;
            #[path = "paint/build/scaled_w43_a_tests.rs"]
            mod w43_a_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod scroll_pose {
            #[allow(unused_imports)]
            use self::rigid::{
                SCROLL_PIXEL_SNAP_ENV, TEST_SCROLL_PIXEL_SNAP, parse_scroll_pixel_snap_override,
                scroll_pixel_snap_for,
            };
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::paint::inh::quantize_px_f64;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::scroll_pose::*;
            #[path = "paint/build/scroll_pose_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod rigid {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::build::scroll_pose::rigid::*;
                #[path = "paint/build/scroll_pose/rigid_atlas_tests.rs"]
                mod atlas_tests;
                #[path = "paint/build/scroll_pose/rigid_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod snapshot {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::snapshot::layers;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::snapshot::types;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::snapshot::*;
            #[path = "paint/build/snapshot/crop_and_run_tests.rs"]
            mod crop_and_run_tests;
            #[path = "paint/build/snapshot/custom_text_tests.rs"]
            mod custom_text_tests;
            #[path = "paint/build/snapshot/dot_cycle_tests.rs"]
            mod dot_cycle_tests;
            #[path = "paint/build/snapshot/fill_text_bytes_tests.rs"]
            mod fill_text_bytes_tests;
            #[path = "paint/build/snapshot/headless_step_tests.rs"]
            mod headless_step_tests;
            #[path = "paint/build/snapshot/metadata_tests.rs"]
            mod metadata_tests;
            #[path = "paint/build/snapshot/provenance_tests.rs"]
            mod provenance_tests;
            #[path = "paint/build/snapshot/rtl_ime_trailing_tests.rs"]
            mod rtl_ime_trailing_tests;
            #[path = "paint/build/snapshot/secure_auto_size_tests.rs"]
            mod secure_auto_size_tests;
            #[path = "paint/build/snapshot/secure_redaction_tests.rs"]
            mod secure_redaction_tests;
            #[path = "paint/build/snapshot/tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod subtree {
            #[allow(unused_imports)]
            use super::scaled::{IsolatedScaleMode, WalkScope};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::render::SubtreeCapture;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::build::subtree::*;
            #[path = "paint/build/subtree_color_filter_tests.rs"]
            mod color_filter_tests;
            #[path = "paint/build/subtree_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod cache_layer {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::cache_layer::*;
        #[allow(unused_imports)]
        use std::hash::{Hash, Hasher};
        #[path = "paint/cache_layer_scope_tests.rs"]
        mod scope_tests;
        #[path = "paint/cache_layer_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod content {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::content::shape;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::content::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod shape_patch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::content::shape_patch::*;
            #[path = "paint/content/shape_patch/dot_cycle_tests.rs"]
            mod dot_cycle_tests;
            #[cfg(not(target_arch = "wasm32"))]
            #[path = "paint/content/shape_patch/gpu_tests.rs"]
            mod gpu_tests;
            #[path = "paint/content/shape_patch/tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod text {
            #[allow(unused_imports)]
            use self::opening::Opening;
            #[allow(unused_imports)]
            use super::{icon::IconPaint, *};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::content::text::*;
            #[path = "paint/content/text/outline_glide_tests.rs"]
            mod outline_glide_tests;
            #[path = "paint/content/text/reveal_tests.rs"]
            mod reveal_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod field {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::content::text::field::*;
                #[path = "paint/content/text/field_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod inh {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::inh::*;
        #[path = "paint/screen_box_tests.rs"]
        mod screen_box_tests;
        #[path = "paint/screen_scale_tests.rs"]
        mod screen_scale_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod keep {
        #[cfg(debug_assertions)]
        #[allow(unused_imports)]
        use self::copy::should_panic_on_mismatch;
        #[allow(unused_imports)]
        use self::layout_shift::swap_twin;
        #[allow(unused_imports)]
        use self::reclip::headroom_for;
        #[allow(unused_imports)]
        use self::reclip::{LARGE_ALLOC_BYTES, headroom_1_125};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::keep::*;
        #[allow(unused_imports)]
        use std::hash::{Hash, Hasher};
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicU32, Ordering};
        #[path = "paint/keep_atlas_tests.rs"]
        mod atlas_tests;
        #[path = "paint/keep/layout_shift_tests.rs"]
        mod layout_shift_tests;
        #[path = "paint/keep/layout_shift_virtual_tests.rs"]
        mod layout_shift_virtual_tests;
        #[path = "paint/keep_modal_tests.rs"]
        mod modal_tests;
        #[path = "paint/keep_pixels_tests.rs"]
        mod pixels_tests;
        #[path = "paint/keep_raise_tests.rs"]
        mod raise_tests;
        #[path = "paint/keep_rebuilt_tests.rs"]
        mod rebuilt_tests;
        #[path = "paint/keep_scaled_tests.rs"]
        mod scaled_tests;
        #[path = "paint/keep/slack_text_tests.rs"]
        mod slack_text_tests;
        #[path = "paint/keep_tests.rs"]
        mod tests;
        #[path = "paint/keep_trim_tests.rs"]
        mod trim_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod copy {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::frame::stage::PaintKeepMissReason;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::copy::*;
            #[path = "paint/keep/copy_tests.rs"]
            mod copy_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod cycle {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::cycle::scroll;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::cycle::*;
            #[allow(unused_imports)]
            use std::convert::Infallible;
            #[path = "paint/cycle/caret_shape_tests.rs"]
            mod caret_shape_tests;
            #[path = "paint/cycle/dot_cycle_tests.rs"]
            mod dot_cycle_tests;
            #[path = "paint/cycle_fast_tests.rs"]
            mod fast_tests;
            #[path = "paint/cycle_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod quiet {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::keep::cycle::quiet::*;
                #[path = "paint/cycle_quiet_tests.rs"]
                mod quiet_tests;
                #[path = "paint/cycle/unchanged_leak_tests.rs"]
                mod unchanged_leak_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod layout_shift {
            #[allow(unused_imports)]
            use self::offscreen::{offscreen_node_rect_px, offscreen_still_hidden_xy};
            #[allow(unused_imports)]
            use self::outline::validate_outline_text_x;
            #[allow(unused_imports)]
            use self::slack_text::{SlackTextPatch, check_slack_text_leaf};
            #[allow(unused_imports)]
            use self::verify::shift_group_rect;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::frame::stage::PaintKeepMissReason;
            #[allow(unused_imports)]
            use crate::runtime::paint::build::pose;
            #[allow(unused_imports)]
            use crate::runtime::paint::retained::keep::prev_paint_slices;
            #[allow(unused_imports)]
            use crate::runtime::rect::intersect;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::layout_shift::*;
            #[path = "paint/keep/layout_shift/sticky_tests.rs"]
            mod sticky_tests;
            #[path = "paint/keep/layout_shift/xy_tests.rs"]
            mod xy_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod slack_text {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::keep::layout_shift::slack_text::*;
                #[path = "paint/keep/layout_shift/slack_text_bounds_tests.rs"]
                mod slack_text_bounds_tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod scan {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::scan::*;
            #[path = "paint/keep_scan_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod upload_prefix {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::keep::scan::upload_prefix::retained;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::keep::scan::upload_prefix::*;
                #[path = "paint/build/upload_prefix_layers_tests.rs"]
                mod upload_prefix_layers_tests;
                #[path = "paint/build/upload_prefix_tests.rs"]
                mod upload_prefix_tests;
                #[doc(hidden)]
                #[path = "."]
                pub mod certify {
                    #[allow(unused_imports)]
                    use super::*;
                    #[allow(unused_imports)]
                    pub use rune_runtime::runtime::paint::keep::scan::upload_prefix::certify::*;
                    #[path = "paint/build/upload_prefix/certify_tests.rs"]
                    mod tests;
                }
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod shift {
            #[allow(unused_imports)]
            use super::reclip::{near_coord, near_rect};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::rect::{inset_edge, union};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::shift::*;
            #[allow(unused_imports)]
            use std::hash::Hasher;
            #[path = "paint/shift/contain_tests.rs"]
            mod contain_tests;
            #[path = "paint/shift/fling_virtual_tests.rs"]
            mod fling_virtual_tests;
            #[path = "paint/shift_reach_tests.rs"]
            mod reach_tests;
            #[path = "paint/shift_relax_tests.rs"]
            mod relax_tests;
            #[path = "paint/shift/replay_tests.rs"]
            mod replay_tests;
            #[path = "paint/shift/rigid_tests.rs"]
            mod rigid_tests;
            #[path = "paint/shift/rounded_tests.rs"]
            mod rounded_tests;
            #[path = "paint/shift_shadow_tests.rs"]
            mod shadow_tests;
            #[path = "paint/shift/shape_tests.rs"]
            mod shape_tests;
            #[path = "paint/shift_snap_tests.rs"]
            mod snap_tests;
            #[path = "paint/shift_tests.rs"]
            mod tests;
            #[path = "paint/shift_unsnapped_tests.rs"]
            mod unsnapped_tests;
            #[path = "paint/shift_virtual_tests.rs"]
            mod virtual_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod slide {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::keep::slide::*;
            #[allow(unused_imports)]
            use std::ops::Range;
            #[path = "paint/slide_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod pixel_snap {
        #[allow(unused_imports)]
        use self::edges::snap_with;
        #[allow(unused_imports)]
        use self::edges::{snap_with_shift_cap, start};
        #[allow(unused_imports)]
        use self::layer::{
            IDENTITY, Layer, LayerPhase, LayerPose, LayerSnap, NO_LAYER, affine, far, reach,
            scale_map,
        };
        #[allow(unused_imports)]
        use crate::runtime::HashMap;
        #[allow(unused_imports)]
        use rune_motion::{NodeId, Presented, Rect};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::pixel_snap::*;
        #[path = "paint/pixel_snap_layer_tests.rs"]
        mod layer_tests;
        #[path = "paint/rigid_glide_tests.rs"]
        mod rigid_glide_tests;
        #[path = "paint/pixel_snap/rigid_target_tests.rs"]
        mod rigid_target_tests;
        #[path = "paint/pixel_snap/rigid_wheel_tests.rs"]
        mod rigid_wheel_tests;
        #[path = "paint/pixel_snap/thin_sticky_tests.rs"]
        mod thin_sticky_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod quads {
        #[allow(unused_imports)]
        use self::packed::{GLIDE_PHASE_SLOTS, StyleMap, fill_bufs, translation_delta};
        #[allow(unused_imports)]
        use self::packed::{
            MAX_EXTRA_STYLES, band_pen_metrics, valid_axis_delta_for_test, x_half_dist_for_test,
            y_half_dist_for_test,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::text::LayoutId;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::quads::GlyphQuad;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::quads::*;
        #[path = "paint/quads/admission_tests.rs"]
        mod admission_tests;
        #[path = "paint/quads_fractional_tests.rs"]
        mod fractional_tests;
        #[path = "paint/quads/glide_tests.rs"]
        mod glide_tests;
        #[path = "paint/quads/pool_tests.rs"]
        mod pool_tests;
        #[path = "paint/quads/probe_tests.rs"]
        mod probe_tests;
        #[path = "paint/quads_tests.rs"]
        mod tests;
        #[path = "paint/quads/window_tests.rs"]
        mod window_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod packed {
            #[allow(unused_imports)]
            use super::{CachedQuads, QuadMeta};
            #[allow(unused_imports)]
            use crate::render::{Instance, KIND_GLYPH};
            #[allow(unused_imports)]
            use crate::runtime::HashMap;
            #[allow(unused_imports)]
            use crate::runtime::paint::keep::cycle::CyclePaint;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::quads::packed::*;
            #[path = "paint/quads/packed_tests.rs"]
            mod emit_fast_path_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod retained {
        #[allow(unused_imports)]
        use super::content::clip::trim_round_mask;
        #[allow(unused_imports)]
        use crate::present::{
            CapturedLayer, LayerTraits, OpenRetainedCapture, PresentBridge, PresentRect,
            RetainedLayerContent, RetainedTargetBinding, TargetId, instances_bytes_eq,
        };
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::runtime::rect::intersect;
        #[allow(unused_imports)]
        use rune_paint::{Kind, NO_CLIP};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::retained::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[path = "paint/retained/auto_pose_tests.rs"]
        mod auto_pose_tests;
        #[path = "paint/retained/chrome_tests.rs"]
        mod chrome_tests;
        #[path = "paint/retained/coverage_tests.rs"]
        mod coverage_tests;
        #[path = "paint/retained/keep_tests.rs"]
        mod keep_tests;
        #[path = "paint/retained/pose_focus_hold_tests.rs"]
        mod pose_focus_hold_tests;
        #[path = "paint/retained/side_table_tests.rs"]
        mod side_table_tests;
        #[path = "paint/retained/sticky_pose_tests.rs"]
        mod sticky_pose_tests;
        #[path = "paint/retained/timeline_pose_tests.rs"]
        mod timeline_pose_tests;
        #[cfg(not(target_arch = "wasm32"))]
        #[path = "paint/retained/virtual_pose_gpu_tests.rs"]
        mod virtual_pose_gpu_tests;
        #[path = "paint/retained/virtual_pose_tests.rs"]
        mod virtual_pose_tests;
        #[path = "paint/retained/wheel_pose_tests.rs"]
        mod wheel_pose_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod fallback {
            #[allow(unused_imports)]
            use crate::present::{
                CapturedLayer, FallbackReason, LayerTraits, MAX_OVERLAY_OCCLUDERS,
                OpenRetainedCapture, PresentRect, intersect_instance_clip,
            };
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            use crate::runtime::paint::pixel_snap;
            #[allow(unused_imports)]
            use rune_paint::{Blend, ClipCurve, Instance, Kind, LayerSpec};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::retained::fallback::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod traits {
                #[allow(unused_imports)]
                use crate::present::LayerTraits;
                #[allow(unused_imports)]
                use crate::runtime::RuntimeCore;
                #[allow(unused_imports)]
                use crate::runtime::paint::retained::RetainedOpenArgs;
                #[allow(unused_imports)]
                use crate::runtime::paint::retained::virtual_window::{
                    has_blocking_viewport_root_observer, has_non_visible_rows_observer,
                };
                #[allow(unused_imports)]
                use rune_motion::NodeId;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::paint::retained::fallback::traits::*;
                #[path = "paint/retained/fallback/traits_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod wheel_pose {
            #[allow(unused_imports)]
            use crate::present::{
                ArmedPoseLayer, PoseRejectReason, PresentBridge, PropertyUpdate, RetainedLayerId,
            };
            #[allow(unused_imports)]
            use crate::runtime::scroll_mode::ScrollMode;
            #[allow(unused_imports)]
            use crate::runtime::scroll_nudge::Nudge;
            #[allow(unused_imports)]
            use crate::runtime::scroll_touch::TouchScroll;
            #[allow(unused_imports)]
            use crate::runtime::{AnimSource, RuntimeCore, XMotion, scroll_wheel};
            #[allow(unused_imports)]
            use rune_motion::{NodeId, Vec2};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::retained::wheel_pose::*;
            #[path = "paint/retained/wheel_pose/tests.rs"]
            mod tests;
            #[path = "paint/retained/wheel_pose/visible_slide_tests.rs"]
            mod visible_slide_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shadow {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::tracks as motion_tracks;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::shadow::*;
        #[path = "paint/shadow_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod shape {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::shape::*;
        #[path = "paint/shape_active_splice_isolation_tests.rs"]
        mod active_splice_isolation_tests;
        #[path = "paint/shape_active_splice_tests.rs"]
        mod active_splice_tests;
        #[path = "paint/shape/diagram_tests.rs"]
        mod diagram_tests;
        #[path = "paint/shape/fill_parity_tests.rs"]
        mod fill_parity_tests;
        #[path = "paint/shape_live_tests.rs"]
        mod live_tests;
        #[path = "paint/shape_rev_tests.rs"]
        mod rev_tests;
        #[path = "paint/shape/rotate_box_tests.rs"]
        mod rotate_box_tests;
        #[path = "paint/shape/stroke_tests.rs"]
        mod stroke_tests;
        #[path = "paint/shape_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod dashed {
            #[allow(unused_imports)]
            use super::stroke::with_paint_stroke_scratch;
            #[allow(unused_imports)]
            use crate::render::{Instance, KIND_SEGMENT};
            #[allow(unused_imports)]
            use crate::runtime::paint::pixel_snap;
            #[allow(unused_imports)]
            use crate::shape::{LineCap, StrokeStyle};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::shape::dashed::*;
            #[path = "paint/shape/dashed_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod gradient {
            #[allow(unused_imports)]
            use self::mesh::{emit_solid_mesh, push_linear, push_radial};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::shape::{Gradient, GradientKind};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::shape::gradient::*;
            #[allow(unused_imports)]
            use std::cell::{RefCell, RefMut};
            #[path = "paint/shape/gradient_parity_tests.rs"]
            mod parity_tests;
            #[path = "paint/shape/gradient_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod stroke {
            #[allow(unused_imports)]
            use crate::render::Instance;
            #[allow(unused_imports)]
            use crate::runtime::paint::pixel_snap;
            #[allow(unused_imports)]
            use crate::shape::{LineCap, LineJoin, StrokeStyle};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::shape::stroke::*;
            #[allow(unused_imports)]
            use std::cell::{RefCell, RefMut};
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[path = "paint/shape/stroke_fast_tests.rs"]
            mod fast_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod soft_edges {
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::soft_edges::*;
        #[path = "paint/soft_edges_layer_tests.rs"]
        mod layer_tests;
        #[path = "paint/soft_edges_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod state {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::state::*;
        #[path = "paint/state_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod layer_order {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::paint::state::layer_order::*;
            #[path = "paint/state/layer_order_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod tracks {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::paint::tracks::*;
        #[path = "live_colors_tests.rs"]
        mod live_colors_tests;
        #[path = "paint_tracks_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod panic_recovery {
    #[allow(unused_imports)]
    use super::{Action, AppDriver, CommitWhy, Env, RuntimeCore, selectable};
    #[allow(unused_imports)]
    use crate::color::{Color, oklch, oklcha};
    #[allow(unused_imports)]
    use crate::el::{El, Tx, TxHandler, col, el, row, text};
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::tok::TextStyle;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::panic_recovery::*;
    #[allow(unused_imports)]
    use std::any::Any;
    #[allow(unused_imports)]
    use std::fmt::{self, Write as _};
    #[allow(unused_imports)]
    use std::panic::{AssertUnwindSafe, catch_unwind};
    #[path = "panic_recovery/teardown_tests.rs"]
    mod teardown_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod pick {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::pick::*;
    #[path = "pick_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod rect {
    #[allow(unused_imports)]
    use crate::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::rect::*;
    #[path = "rect/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod rest {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::rest::*;
    #[path = "rest_cold_trim_tests.rs"]
    mod cold_trim_tests;
    #[cfg(not(target_arch = "wasm32"))]
    #[path = "rest_glyph_trim_tests.rs"]
    mod glyph_trim_tests;
    #[path = "rest/paragraph_trim_tests.rs"]
    mod paragraph_trim_tests;
    #[path = "rest_tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod companion {
        #[allow(unused_imports)]
        use super::super::commit_generation;
        #[allow(unused_imports)]
        use rune_core::fx::{FxHashMap, FxHashSet};
        #[allow(unused_imports)]
        use rune_core::rest_hooks::register_thread_trim_hook;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::rest::companion::*;
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[path = "rest/companion_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod scroll {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::scroll::anchor;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::scroll::*;
    #[path = "scroll/end_padding_tests.rs"]
    mod end_padding_tests;
    #[path = "scroll/overscroll_tests.rs"]
    mod overscroll_tests;
    #[path = "scroll/touch_bounce_tests.rs"]
    mod touch_bounce_tests;
    #[path = "scroll/touch_coast_tests.rs"]
    mod touch_coast_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod bottom {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::bottom::*;
        #[path = "scroll/tail_gap_tests.rs"]
        mod tail_gap_tests;
        #[path = "scroll/bottom_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drag_edge {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::DragAutoScroll;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        use crate::runtime::edge_pump;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::drag_edge::*;
        #[path = "scroll/drag_edge_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drawn {
        #[allow(unused_imports)]
        use self::reflow::{
            ReflowContext, add_phase_px, apply_reflow, match_pinned_reflow, scaled_ulp_tol_px,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::drawn::*;
        #[path = "scroll/snap_phase_glyph_tests.rs"]
        mod snap_phase_glyph_tests;
        #[path = "scroll/snap_phase_matrix_tests.rs"]
        mod snap_phase_matrix_tests;
        #[path = "scroll/snap_phase_tests.rs"]
        mod snap_phase_tests;
        #[path = "scroll/virtual_window_origin_tests.rs"]
        mod virtual_window_origin_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod edge {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::edge::reveal;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::edge::*;
        #[path = "scroll/edge/beside_tests.rs"]
        mod beside_tests;
        #[path = "scroll/edge_sticky_paint_tests.rs"]
        mod sticky_paint_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod fling {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::fling::*;
        #[path = "scroll/fling_decel_tests.rs"]
        mod decel_tests;
        #[path = "scroll/fling_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod mode {
        #[allow(unused_imports)]
        use self::writes::note as note_write;
        #[allow(unused_imports)]
        use super::scroll_wheel::WheelEase;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::mode::*;
        #[path = "scroll/mode_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod nudge {
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::nudge::*;
        #[path = "scroll/nudge_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod offset {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::offset::*;
        #[path = "scroll/offset_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod requests {
        #[allow(unused_imports)]
        use super::sticky::{Hold, Keep, Reveal};
        #[allow(unused_imports)]
        use super::{
            AppDriver, Commit, HashMap, NodeId, RuntimeCore, ScrollKeyAnchor, ScrollRequest,
            ScrollState, Tx, element_path, scroll_x,
        };
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::requests::*;
        #[path = "scroll/requests_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod reveal {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::virtual_list::VirtualList;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::reveal::*;
        #[path = "scroll/reveal_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod snap {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::{Flow, ScrollSnapAlign, ScrollSnapSpec, ScrollSnapStop, ScrollSnapType};
        #[allow(unused_imports)]
        use crate::runtime::scroll_touch::{TouchHold, TouchScroll};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::snap::*;
        #[path = "scroll/snap_covering_tests.rs"]
        mod covering_tests;
        #[path = "scroll/snap_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod sticky {
        #[allow(unused_imports)]
        use self::virtual_stack::{virtual_sticky_section, virtual_sticky_stack_inset};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::StickyEdge;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::sticky::*;
        #[path = "scroll/sticky_tests.rs"]
        mod tests;
        #[path = "scroll/sticky_virtual_tests.rs"]
        mod virtual_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod index {
            #[allow(unused_imports)]
            use super::super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::scroll::sticky::index::*;
            #[path = "scroll/sticky/index_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod stop {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::stop::*;
        #[path = "scroll/stop_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod touch {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::touch::*;
        #[path = "scroll/touch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod trackpad {
        #[allow(unused_imports)]
        use super::scroll_touch::{RUBBER_COEFF, RUBBER_DIM};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::trackpad::*;
        #[path = "scroll/trackpad_host_tests.rs"]
        mod host_tests;
        #[path = "scroll/trackpad_tests.rs"]
        mod tests;
        #[path = "scroll/trackpad_velocity_tests.rs"]
        mod velocity_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod watch {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::runtime::scroll_mode::{self, Event as ModeEvent};
        #[allow(unused_imports)]
        use rune_el::runtime::scroll_watch::SCROLL_WATCH_STATE;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::watch::scroll_watch_state;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::watch::*;
        #[path = "scroll/watch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod wheel {
        #[allow(unused_imports)]
        use rune_motion::{CubicBezier, Spring};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::wheel::*;
        #[path = "scroll/wheel_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod x {
        #[allow(unused_imports)]
        use self::lock::{
            GestureKind, MOMENTUM_GAP, PHASED_IDLE, WHEEL_IDLE, WheelPhase, WheelRun,
        };
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::machine::Attempt;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::x::SHIFT_TURNS_WHEEL;
        #[cfg(target_os = "windows")]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::x::invalidate_windows_wheel_spi_cache;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::x::wheel_delta;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::x::wheel_delta_routed;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::scroll::x::*;
        #[path = "scroll/x_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod selection {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::selection::*;
    #[path = "selection/caret_style_tests.rs"]
    mod caret_style_tests;
    #[path = "selection/conceal_tests.rs"]
    mod conceal_tests;
    #[path = "selection/hover_offset_tests.rs"]
    mod hover_offset_tests;
    #[path = "selection/overlap_tests.rs"]
    mod overlap_tests;
    #[path = "selection/replace_tests.rs"]
    mod replace_tests;
    #[path = "selection/selection_extend_tests.rs"]
    mod selection_extend_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod blink {
        #[allow(unused_imports)]
        use crate::NodeId;
        #[allow(unused_imports)]
        use crate::platform::caret_blink::CaretBlinkTiming;
        #[allow(unused_imports)]
        use rune_core::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::blink::*;
        #[allow(unused_imports)]
        use std::hash::{Hash, Hasher};
        #[path = "selection/blink_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod caret {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::caret::*;
        #[path = "selection/focus_caret_tests.rs"]
        mod focus_tests;
        #[path = "selection/caret/reflow_tests.rs"]
        mod reflow_tests;
        #[path = "selection/caret_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod click {
        #[allow(unused_imports)]
        use super::selectable::Unit;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::click::*;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[path = "selection/input_press_tests.rs"]
        mod input_press_tests;
        #[path = "input_click_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod drag {
        #[allow(unused_imports)]
        use super::click::{hit, unit_at};
        #[allow(unused_imports)]
        use super::selectable::Unit;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::drag::*;
        #[path = "selection/drag_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod field_lines {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::field_lines::*;
        #[path = "selection/deferred_line_tests.rs"]
        mod deferred_line_tests;
        #[path = "selection/input_caret_motion_tests.rs"]
        mod input_caret_motion_tests;
        #[path = "selection/input_visual_line_tests.rs"]
        mod input_visual_line_tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod highlight_reads {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::highlight_reads::types;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::highlight_reads::*;
        #[path = "selection/highlight_reads_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod host {
        #[allow(unused_imports)]
        use crate::runtime::RuntimeCore;
        #[allow(unused_imports)]
        use crate::runtime::selectable::{phase, virtual_selection};
        #[allow(unused_imports)]
        use crate::runtime::selection::touch_ui::HandleDrag;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::host::*;
        #[allow(unused_imports)]
        use std::cmp::Ordering;
        #[path = "selection/host/tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod image_menu {
        #[allow(unused_imports)]
        use super::link_menu::ImageMenuTarget;
        #[allow(unused_imports)]
        use super::link_menu::{ContextMenuTarget, build_context_menu};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::image_menu::*;
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(unused_imports)]
        use std::path::Path;
        #[allow(unused_imports)]
        use std::path::PathBuf;
        #[path = "selection/image_menu_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod file_name {
            #[allow(unused_imports)]
            use super::SaveSource;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::image_menu::file_name::*;
            #[path = "selection/image_menu/file_name_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod link_menu {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::el::{TextFlags, TextSpec};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::link_menu::*;
        #[path = "selection/link_menu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod links {
        #[allow(unused_imports)]
        use super::link_decos::{boxes, take_link_deco_visits, take_link_line_end_visits};
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::text::LinkPaint;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::links::count_span_box_queries;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::links::*;
        #[path = "selection/link_focus_tests.rs"]
        mod link_focus_tests;
        #[path = "selection/link_hover_tests.rs"]
        mod link_hover_tests;
        #[path = "selection/link_rect_tests.rs"]
        mod link_rect_tests;
        #[path = "selection/pill_hit_tests.rs"]
        mod pill_hit_tests;
        #[path = "selection/links_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod lookup {
        #[allow(unused_imports)]
        use super::selectable::Unit;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::lookup::*;
        #[path = "selection/lookup_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod menu {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::menu::*;
        #[path = "selection/menu_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod selectable {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::selectable::*;
        #[allow(unused_imports)]
        use std::ops::Range;
        #[path = "selection/selectable_tests.rs"]
        mod tests;
        #[path = "virtual_document_copy_tests.rs"]
        mod virtual_document_copy_tests;
        #[path = "virtual_selection_tests.rs"]
        mod virtual_selection_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod caret_browse {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::edit::CaretMove;
            #[allow(unused_imports)]
            use crate::runtime::selectable::phase;
            #[allow(unused_imports)]
            use crate::runtime::selectable::virtual_selection::EndRef;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::caret_browse::*;
            #[path = "selection/caret_browse/row_stops_tests.rs"]
            mod row_stops_tests;
            #[path = "selection/caret_browse/tests.rs"]
            mod tests;
            #[path = "selection/caret_browse/virtual_tests.rs"]
            mod virtual_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod copy_html {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::copy_html::*;
            #[allow(unused_imports)]
            use std::cmp::Reverse;
            #[allow(unused_imports)]
            use std::collections::{BTreeSet, BinaryHeap};
            #[allow(unused_imports)]
            use std::fmt::Write;
            #[path = "selection/readonly_input_group_tests.rs"]
            mod readonly_input_group_tests;
            #[path = "selection/copy_html_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod edge_scroll {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::runtime::edge_pump;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::edge_scroll::*;
            #[path = "selection/edge_scroll_tests.rs"]
            mod tests;
            #[path = "selection/edge_scroll_x_tests.rs"]
            mod x_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod freeze {
            #[allow(unused_imports)]
            use super::phase::Phase;
            #[allow(unused_imports)]
            use super::same_keyed_path;
            #[allow(unused_imports)]
            use super::virtual_selection::{EndRef, OffscreenText};
            #[allow(unused_imports)]
            use crate::cold::SharedBox;
            #[allow(unused_imports)]
            use crate::el::{El, ElFlags, TextSpec};
            #[allow(unused_imports)]
            use crate::runtime::types::LivePlaceholder;
            #[allow(unused_imports)]
            use crate::runtime::{Node, RuntimeCore};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashMap;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::freeze::*;
            #[allow(unused_imports)]
            use std::cell::Cell;
            #[path = "selection/freeze_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod selection_toolbar {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::selection_toolbar::*;
            #[path = "selection/group_drag_tests.rs"]
            mod group_drag_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod virtual_selection {
            #[allow(unused_imports)]
            use super::phase::{self, Far, Selection};
            #[allow(unused_imports)]
            use super::{SelectedText, kept, same_keyed_path, trim_uncopied};
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::selection::selectable::virtual_selection::*;
            #[allow(unused_imports)]
            use std::hash::{Hash, Hasher};
            #[allow(unused_imports)]
            use std::ops::Range;
            #[path = "virtual_list/dependency_tests.rs"]
            mod dependency_tests;
            #[path = "virtual_list/multi_selection_tests.rs"]
            mod multi_selection_tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod pins {
                #[allow(unused_imports)]
                use crate::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::selection::selectable::virtual_selection::pins::*;
                #[path = "virtual_list/pins_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod touch_ui {
        #[allow(unused_imports)]
        use super::selectable::virtual_selection::EndRef;
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::runtime::turn::Turn;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::touch_ui::drag;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::selection::touch_ui::*;
        #[path = "selection/touch_ui/cx_tx_tests.rs"]
        mod cx_tx_tests;
        #[path = "selection/touch_ui/drag_tests.rs"]
        mod drag_tests;
        #[path = "selection/touch_ui_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod shared_state {
    #[allow(unused_imports)]
    use super::api::TurnScope;
    #[allow(unused_imports)]
    use super::{AppDriver, AppRefMut, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::shared_state::*;
    #[allow(unused_imports)]
    use std::any::Any;
    #[allow(unused_imports)]
    use std::cell::{Cell, Ref, RefCell, RefMut};
    #[allow(unused_imports)]
    use std::num::NonZeroU64;
    #[allow(unused_imports)]
    use std::rc::{Rc, Weak};
    #[path = "shared_state/tests.rs"]
    mod tests;
    #[path = "shared_state/turn_scope_tests.rs"]
    mod turn_scope_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod text_fill {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::text_fill::*;
    #[path = "text_fill_editor_jump_tests.rs"]
    mod editor_jump_tests;
    #[path = "text_fill_evict_tests.rs"]
    mod evict_tests;
    #[path = "text_retire_tests.rs"]
    mod retire_tests;
    #[path = "text_fill_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod turn {
    #[allow(unused_imports)]
    use self::perspective::resolve_perspective_turn;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    use crate::el::Visual;
    #[allow(unused_imports)]
    use crate::render::{
        LayerTransform, affine_bounds, homography_bounds_f64, homography_jacobian_2x2,
        invert_affine_2x3, invert_homography_3x3, mul_homography_3x3, perspective_bounds,
        unturn_point_2x3, unturn_point_3x3,
    };
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::turn::*;
    #[path = "paint/build/affine_tests.rs"]
    mod affine_tests;
    #[path = "paint/build/perspective_3d_tests.rs"]
    mod perspective_3d_tests;
    #[path = "paint/build/perspective_tests.rs"]
    mod perspective_tests;
    #[path = "paint/build/presence_scale_tests.rs"]
    mod presence_scale_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod types {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::types::AnimSource;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::types::FrameStats;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::types::Node;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::types::TitlebarAction;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::types::*;
    #[path = "width_hold_tests.rs"]
    mod width_hold_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod flags {
        #[allow(unused_imports)]
        use super::RowLayout;
        #[allow(unused_imports)]
        use crate::OptionAsAlt;
        #[allow(unused_imports)]
        use crate::el::{Flow, Pin};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::flags::*;
        #[path = "types/flags_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod node_pack {
        #[allow(unused_imports)]
        use self::pool::{alloc_extra_box, recycle_extra_box};
        #[allow(unused_imports)]
        use crate::el::TextSpec;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::node_pack::*;
        #[allow(unused_imports)]
        use std::ops::Deref;
        #[path = "types/node_pack"]
        mod path_tests_wrap {
            #[allow(unused_imports)]
            use crate::*;
            #[allow(unused_imports)]
            use rune_el::runtime::node_pack::path::*;
            #[allow(unused_imports)]
            use std::rc::Rc;
            mod path_tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod tree_state {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::types::tree_state::*;
        #[path = "types/tree_state/arena_tests.rs"]
        mod arena_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod virtual_items {
    #[allow(unused_imports)]
    use self::fill::{Fill, FillEffect, FillEvent};
    #[allow(unused_imports)]
    use crate::El;
    #[allow(unused_imports)]
    use crate::el::ElFlags;
    #[allow(unused_imports)]
    use crate::runtime::commit::path::{decode_key_segment, node_path};
    #[allow(unused_imports)]
    use crate::runtime::{HashMap, HashSet, Node};
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::virtual_items::*;
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[path = "virtual_items/tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod fill {
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::virtual_items::fill::*;
        #[path = "virtual_items/fill_tests.rs"]
        mod fill_tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod virtual_list {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::virtual_list::*;
    #[path = "virtual_list/fill_resume_tests.rs"]
    mod fill_resume_tests;
    #[path = "virtual_list/live_tail_tests.rs"]
    mod live_tail_tests;
    #[path = "virtual_list/visible_jump_tests.rs"]
    mod visible_jump_tests;
    #[path = "virtual_list/visible_rows_tests.rs"]
    mod visible_rows_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod fill {
        #[allow(unused_imports)]
        use crate::machine::{Attempt, Effects, Seq};
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::virtual_list::fill::*;
        #[path = "virtual_list/fill_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod visible {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::visible::*;
    #[path = "visible_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod web {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::runtime::web::*;
    #[path = "web/test_fixtures.rs"]
    mod test_fixtures;
    #[doc(hidden)]
    #[path = "."]
    pub mod a11y {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::a11y::roles;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::a11y::*;
        #[allow(unused_imports)]
        use rune_json::Value;
        #[path = "web/a11y/automation_tests.rs"]
        mod automation_tests;
        #[path = "web/a11y/dpr_scroll_tests.rs"]
        mod dpr_scroll_tests;
        #[path = "web/a11y/field_labels_tests.rs"]
        mod field_labels_tests;
        #[path = "web/a11y/focus_tests.rs"]
        mod focus_tests;
        #[path = "web/a11y/lang_tests.rs"]
        mod lang_tests;
        #[path = "web/a11y/link_tests.rs"]
        mod link_tests;
        #[path = "web/a11y/mirror_tests.rs"]
        mod mirror_tests;
        #[path = "web/a11y/positioned_tests.rs"]
        mod positioned_tests;
        #[path = "web/a11y/role_none_tests.rs"]
        mod role_none_tests;
        #[path = "web/a11y/test_id_tests.rs"]
        mod test_id_tests;
        #[path = "web/a11y_tests.rs"]
        mod tests;
        #[path = "web/a11y/text_transform_tests.rs"]
        mod text_transform_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod patch {
            #[allow(unused_imports)]
            use super::A11yItem;
            #[allow(unused_imports)]
            use super::round1;
            #[allow(unused_imports)]
            use crate::runtime::HashMap;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::a11y::patch::*;
            #[allow(unused_imports)]
            use rune_json::{Value, json};
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[allow(unused_imports)]
            use std::rc::Rc;
            #[path = "web/a11y/patch_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod schedule {
            #[allow(unused_imports)]
            use crate::machine::{Attempt, Effects, Seq};
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::a11y::schedule::*;
            #[allow(unused_imports)]
            use std::time::Duration;
            #[path = "web/a11y/schedule_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod tree {
            #[allow(unused_imports)]
            use super::text::{
                Inline, inset_rect, join_inline, merge_flow, positioned_runs, text_runs,
            };
            #[allow(unused_imports)]
            use super::{
                A11yFont, A11yItem, align_name, clean_slice, family_name, patch, round1,
                text_transform_name,
            };
            #[allow(unused_imports)]
            use crate::a11y::roles;
            #[allow(unused_imports)]
            use crate::el::{Align, Flow, ScrollAxes};
            #[allow(unused_imports)]
            use crate::runtime::{RuntimeCore, text_height, text_y};
            #[allow(unused_imports)]
            use crate::text::Language;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::a11y::tree::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod cache {
                #[allow(unused_imports)]
                use self::buf::MirrorWalkStats;
                #[allow(unused_imports)]
                use self::buf::{
                    CachedWebNode, F_DYNAMIC, F_EVAL_MASK, F_FLOW_WORD, F_HAS_RELATION,
                    F_INLINE_CANDIDATE, F_MERGED_INTO_PREV, F_NON_CONTIG, F_SCROLLER,
                    F_SUBTREE_GONE, F_VIRTUAL, F_VIRTUAL_LIST, GlobalStamp, INH_IN_CONTROL,
                    INH_PAGE_SELECT, NONE, OpenRec, WebInh, covers_all_unchanged, opt_to_u32,
                    push_reused_span, sum_shifts, u32_to_opt,
                };
                #[allow(unused_imports)]
                use self::eval::{EvalEnv, stamp_buf_meta};
                #[allow(unused_imports)]
                use self::scroll::try_sync_scroll_only;
                #[allow(unused_imports)]
                use self::skip::{
                    SkipCtx, SkipVerdict, can_scan_unclaimed_gaps, find_preorder_end,
                    match_old_index, try_skip_sibling_run, try_skip_subtree,
                };
                #[allow(unused_imports)]
                use self::stage::{
                    StagedSink, close_web_node, commit_skipped_sibling_run, commit_skipped_subtree,
                    parents_match,
                };
                #[allow(unused_imports)]
                use super::super::sync::is_spatial_prop;
                #[allow(unused_imports)]
                use crate::present::PresentBridge;
                #[allow(unused_imports)]
                use crate::runtime::memo_reuse::A11yReusedSpan;
                #[allow(unused_imports)]
                use crate::runtime::{AnimSource, RuntimeCore};
                #[allow(unused_imports)]
                pub use rune_runtime_a11y::runtime::web::a11y::tree::cache::*;
                #[path = "web/a11y/tree/cache_skip_tests.rs"]
                mod skip_tests;
                #[path = "web/a11y/tree/cache_tests.rs"]
                mod tests;
            }
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod export {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::a11y::roles;
        #[allow(unused_imports)]
        use crate::runtime::web_a11y::anchor_id;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::export::*;
        #[allow(unused_imports)]
        use std::borrow::Cow;
        #[allow(unused_imports)]
        use std::fmt::Write;
        #[path = "web/export/tests.rs"]
        mod tests;
        #[path = "web/export/window_tests.rs"]
        mod window_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod page {
            #[allow(unused_imports)]
            use super::ExportNode;
            #[allow(unused_imports)]
            use rune_core::fx::{FxHashMap, FxHashSet};
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::export::page::*;
            #[allow(unused_imports)]
            use std::borrow::Cow;
            #[allow(unused_imports)]
            use std::fmt::Write;
            #[path = "web/export/page_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod snapshot {
            #[allow(unused_imports)]
            use super::{css, page_with_limit};
            #[allow(unused_imports)]
            use crate::runtime::RuntimeCore;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::runtime::web::export::snapshot::*;
            #[path = "web/export/snapshot_tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod page {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::page::*;
        #[path = "web/page_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod runtime {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::runtime::web::runtime::*;
        #[path = "web/ime_tests.rs"]
        mod ime_tests;
        #[path = "web/mobile_input_tests.rs"]
        mod mobile_input_tests;
        #[path = "web/runtime_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod window_requests {
    #[allow(unused_imports)]
    use self::presentation::FitHold;
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::window_requests::HostState;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::window_requests::*;
    #[path = "window_requests_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "runtime"]
pub mod zoom {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::zoom::*;
    #[path = "zoom_tests.rs"]
    mod tests;
}
