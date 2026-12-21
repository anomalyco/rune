//! Compatibility shim re-exporting [`rune_runtime::runtime`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::runtime::*;
#[cfg(not(all(test, target_arch = "wasm32")))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::paint;
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::paint_probe;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::runtime::text_fill;
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_paint::paint_ext;
#[cfg(test)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime_paint::paint_ext::*;
#[cfg(not(all(test, target_arch = "wasm32")))]
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_runtime_a11y::runtime::web;
#[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", test))]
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

// Retained in `rune --lib` because these files depend on `platform::embed_frame`,
// `module_path!().strip_prefix("rune::")`, or (on `wasm32`) `platform::web_math`; desktop
// `platform::web_math` runtime tests live in `crates/rune/tests/platform_web_math.rs`, and all
// remaining runtime unit tests are mounted by `crates/rune/tests/runtime_*.rs`.
#[cfg(all(test, target_arch = "wasm32"))]
mod hidden_wake_tests;
#[cfg(all(test, target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "runtime"]
pub mod input {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::input::api;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::input::*;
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
        #[path = "input/touch_tests.rs"]
        mod tests;
    }
}
#[cfg(all(test, target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "runtime"]
pub mod paint {
    #[allow(unused_imports)]
    pub use rune_runtime_paint::runtime::paint::*;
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
        pub use rune_runtime_paint::runtime::paint::retained::*;
        #[allow(unused_imports)]
        use std::sync::Arc;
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
            pub use rune_runtime_paint::runtime::paint::retained::wheel_pose::*;
            #[path = "paint/retained/wheel_pose/tests.rs"]
            mod tests;
        }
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
        #[path = "selection/readonly_drag_tests.rs"]
        mod readonly_tests;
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
        #[path = "selection/touch_ui_tests.rs"]
        mod tests;
    }
}
#[cfg(all(test, target_arch = "wasm32"))]
#[doc(hidden)]
#[path = "runtime"]
pub mod web {
    #[allow(unused_imports)]
    use super::*;
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::runtime::web::*;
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
        #[path = "web/a11y/test_id_tests.rs"]
        mod test_id_tests;
    }
}
