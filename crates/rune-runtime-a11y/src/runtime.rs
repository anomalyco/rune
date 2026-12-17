//! Runtime facade inside `rune-runtime-a11y` re-exporting `rune_runtime::runtime` and mounting
//! the extracted `web` module (browser DOM accessibility mirror, static HTML/CSS exporter, and
//! browser input bridge).

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::runtime::*;

#[allow(unused_imports)]
use std::any::Any;
#[allow(unused_imports)]
use std::marker::PhantomData;
#[allow(unused_imports)]
use std::rc::Rc;
#[allow(unused_imports)]
use std::sync::Arc;

#[allow(unused_imports)]
use rune_layout::prelude::*;
#[allow(unused_imports)]
use rune_motion::{
    Anim, Corners, LayoutAnim, Mount, NodeId, NodeSpec, Phase as PresencePhase, Prop, PropClass,
    Rect as MRect, Scene, Spring, Transition, prop, snap::grid,
};

#[allow(unused_imports)]
use self::anchor::{
    anchor_ancestors, anchor_index, anchor_index_live, anchor_index_live_in, step_up,
};
#[allow(unused_imports)]
use self::commit::flatten::*;
#[allow(unused_imports)]
use self::commit::text_layout::*;
#[allow(unused_imports)]
use self::commit::{Measured, Measurement, flatten, text_layout};
#[allow(unused_imports)]
use self::cx::COMMITS;
#[allow(unused_imports)]
use self::input::action::*;
#[allow(unused_imports)]
use self::input::pointer::CLICK_SLOP;
#[allow(unused_imports)]
use self::input::{
    app_drag, app_ime, autoscroll, capture, drop as drop_dispatch, focus, focus_machine,
    gesture as gesture_dispatch, help, hit, hover, hover_delay, key_releases, modal_focus,
    modifier_keys, physical as physical_dispatch, popup as popup_dispatch, popup_fallback,
    press_repeat, press_run, titlebar, touch as touch_input,
};
#[allow(unused_imports)]
use self::motion::props::*;
#[allow(unused_imports)]
use self::motion::reveal_phase::{Arrival, RevealChain, RevealEffect, RevealEvent, RevealPhase};
#[allow(unused_imports)]
use self::motion::tracks::{
    SCROLL_DECAY, any_virtual_extent_correction, mark_ancestors, scrolled_delta_f64,
    virtual_layout_origin_between_in, virtual_omitted_under_in,
};
#[allow(unused_imports)]
use self::motion::{content_slide, flights, growth_runs, timer_wake, tracks};
#[allow(unused_imports)]
use self::paint::helpers::*;
#[allow(unused_imports)]
use self::paint::inh::{Inh, InhCold, ScaleMotion};
#[allow(unused_imports)]
use self::paint::soft_edges::{in_fade, inherit_fade};
#[allow(unused_imports)]
use self::paint::{
    border as border_paint, content as paint_content, exit_mask, keep as paint_keep, pixel_snap,
    shadow as shadow_paint, slots as paint_slots, state as paint_state, tracks as paint_tracks,
};
#[allow(unused_imports)]
use self::scroll::drawn::{PixelHold, SnapEvent, SnapPhase};
#[allow(unused_imports)]
use self::scroll::mode::ScrollMode;
#[allow(unused_imports)]
use self::scroll::{
    bottom as scroll_bottom, edge as scroll_edge, fling as scroll_fling, mode as scroll_mode,
    nudge as scroll_nudge, offset as scroll_offset, requests, sticky, touch as scroll_touch,
    trackpad as scroll_trackpad, watch as scroll_watch, wheel as scroll_wheel, x as scroll_x,
};
#[allow(unused_imports)]
use self::selection::{caret, click as input_click, links, text_marks};
#[allow(unused_imports)]
use self::turn::{
    Turn, compose_turn, compose_turn_scaled, gpu_presence_scale, has_presented_3d,
    has_uniform_press_scale, is_3d_culled_or_singular, open_turned_layer, presented_press_scale_xy,
    presented_rotate_x, presented_rotate_y, resolve_own_turn, resolve_presence_scale_turn,
    screen_clip_of,
};
#[allow(unused_imports)]
use self::types::{
    AxisScroll, GlideTo, NodeCold, RowLayout, RowMargin, ScrollState, Stack, WidthHold, XMotion,
};
#[allow(unused_imports)]
use crate::color::{Color, over, srgb_encode};
#[allow(unused_imports)]
use crate::edit::{EditOutcome, Ime, KeyEvent};
#[allow(unused_imports)]
use crate::el::{
    Align, Commit, Drag, El, GrowthSpec, InputSpec, MotionSource, Phase, PointerEvent, ScrollSpec,
    Shell, TextSpec, Tx, Visual,
};
#[allow(unused_imports)]
use crate::flight::{TextFlight, transformed};
#[allow(unused_imports)]
use crate::growth::GrowTrack;
#[allow(unused_imports)]
use crate::overlay::options::contains;
#[allow(unused_imports)]
use crate::render::{
    Instance, KIND_DASHED, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL,
    KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, NO_CLIP,
};
#[allow(unused_imports)]
use crate::shape::{LineCap, Op, Shape};
#[allow(unused_imports)]
use crate::text::{
    Affinity, BrokenParagraph, GlyphQuad, PaintedDeco, TextFlow, TextLayout, TextSystem,
};

#[cfg(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
))]
#[doc(hidden)]
pub mod web;
#[cfg(not(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
)))]
#[path = "runtime/web_stub.rs"]
#[doc(hidden)]
pub mod web;

#[cfg(any(
    target_arch = "wasm32",
    feature = "headless",
    any(test, feature = "test-helpers")
))]
#[doc(hidden)]
pub use web::a11y as web_a11y;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)]
pub use web::runtime as web_runtime;
#[doc(hidden)]
pub use web::{export as web_export, page as web_page};
