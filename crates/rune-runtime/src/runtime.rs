//! The retained tree: view → keyed nodes → Taffy layout at the target state → `rune-motion` Scene.
//! Animation samples tracks at frame time; it never re-runs view functions.
//!
//! Beside Scene's tracks the runtime owns four render-side behaviours that never touch app code:
//! scroll viewports (offset, momentum, follow-the-end), growth stacks (row heights on a capped
//! spring, positions derived), streaming word reveals, and text-field carets. Each frame:
//! queued input → (commit if state changed) → Scene → growth → scroll → reveals → build.

use std::any::Any;
// The runtime's maps hash node ids and paths every commit; SipHash's DoS resistance buys nothing here.
#[doc(hidden)] pub use rune_core::{HashMap, HashSet};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use crate::text::BrokenParagraph;
#[cfg(any(test, feature = "test-helpers"))]
use crate::text::Cursor;
use crate::text::Affinity;
use rune_motion::{
    Anim, Corners, LayoutAnim, Mount, NodeId, NodeSpec, Phase as PresencePhase, Prop, PropClass, Rect as MRect, Scene,
    Spring, Transition, prop, snap::grid,
};
use rune_layout::prelude::*;

use crate::color::{Color, over, srgb_encode};
use crate::edit::{EditOutcome, Ime, KeyEvent};
use crate::el::{Align, Commit, Drag, El, GrowthSpec, InputSpec, MotionSource, Phase, PointerEvent, ScrollSpec, Shell, TextSpec, Tx, Visual};
use crate::growth::GrowTrack;
// Half-open, like overlays, NSPointInRect and PtInRect: a shared edge belongs to one side.
use crate::overlay::options::contains;
use crate::flight::{TextFlight, transformed};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::render::KIND_EFFECT;
use crate::render::{Instance, KIND_DASHED, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, NO_CLIP};
use crate::shape::{LineCap, Op, Shape};
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use crate::text::Deco;
use crate::text::{PaintedDeco, GlyphQuad, TextFlow, TextLayout, TextSystem};
use event_log::log_event;

#[inline(always)]
#[doc(hidden)] pub fn handler_state<S: 'static>(state: &mut S) -> &mut dyn Any {
    state
}

/// Calls an app's runtime callback (`poll`, `on_key`, `on_focus`, `on_mods`,
/// `on_visibility`, `on_ime`, `on_field_menu`). With `rune/hot` it goes through subsecond's jump table,
/// so a patched body runs instead of the pointer captured at startup, and a panicking patch
/// falls back to that pointer.
macro_rules! app_call {
    ($f:expr, $($arg:expr),* $(,)?) => {{
        #[cfg(feature = "hot")]
        let called = crate::runtime::hot::patched_or_original!("callback", $f, $($arg),*);
        #[cfg(not(feature = "hot"))]
        let called = ($f)($($arg),*);
        called
    }};
}

#[inline(always)]
#[doc(hidden)] pub fn handler_state_ref<S: 'static>(state: &S) -> &dyn Any {
    state
}

#[doc(hidden)] pub mod driver;
#[doc(hidden)] pub use driver::{AppDriver, AppRef, AppRefMut, PointerMap, RuntimeHooks, ViewDriver};

#[doc(hidden)] pub mod anchor;
#[doc(hidden)] pub mod api;
pub use api::PaintBuffers;
#[doc(hidden)] pub mod commit;
#[doc(hidden)] pub mod core_prefix;
use core_prefix::runtime_core_fields;
#[doc(hidden)] pub mod cx;
#[doc(hidden)] pub use cx::PrimaryPointer;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use cx::viewport::ViewportMetrics;
#[doc(hidden)] pub mod drag_out_host;
#[doc(hidden)] pub mod edge_pump;
#[doc(hidden)] pub mod elements;
#[doc(hidden)] pub mod event_log;
#[doc(hidden)] pub mod font_families;
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod hooks;
#[cfg(feature = "hot")]
#[doc(hidden)] pub mod hot;
#[doc(hidden)] pub mod init;
#[doc(hidden)] pub mod input;
pub use input::arena as gesture_arena;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::app_ime::{KeyboardEdit, KeyboardTarget};
#[cfg(any(target_os = "ios", target_os = "windows", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::field_menu::EditAction;
pub use input::LargeContentItem;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use input::paste::MAX_PENDING_PASTES;
pub use input::paste::PasteRequest;
pub use input::system_context_menu::SystemContextMenuTarget;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::PointerTarget;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)] pub use input::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::WarmupStage;
#[doc(hidden)] pub mod interaction;
#[doc(hidden)] pub mod key_index;
#[doc(hidden)] pub mod layout_read;
#[doc(hidden)] pub mod layout_seed;
pub use crate::input::key_diagnostics::DuplicateKey;
pub use layout_seed::LayoutSeed;
#[doc(hidden)] pub mod motion;
#[doc(hidden)] pub mod node_index;
#[doc(hidden)] pub mod node_lists;
use node_index::NodeIndex;
#[doc(hidden)] pub mod paint;
#[doc(hidden)] pub use paint::build::drag_preview::PreparedDragPreview;
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(unused_imports))]
#[doc(hidden)] pub use paint::HostDotCycleDraw;
pub use paint::ScaledPaint;
pub use paint::{CaretKind, FrameSnapshot, PaintCluster, PaintCommand, PaintTextRun, RoundedBox, SnapshotFrame, UnsupportedPaint};
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod paint_probe;
#[doc(hidden)] pub mod panic_recovery;
#[doc(hidden)] pub mod pick;
#[doc(hidden)] pub mod playground;
#[doc(hidden)] pub mod rect;
#[doc(hidden)] pub mod rest;
#[doc(hidden)] pub use rest::hash_usable_cap;
pub use rest::{
    is_live_commit, register_thread_rest_hook, register_thread_trim_hook,
    runtime_commit_generation, runtime_slot, runtime_slot_with_trim,
};
#[doc(hidden)] pub mod scroll;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod selection;
#[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
#[path = "runtime/selection/stub/mod.rs"]
#[doc(hidden)] pub mod selection;
#[doc(hidden)] pub mod semantic;
#[doc(hidden)] pub mod shared_state;
#[doc(hidden)] pub use shared_state::SharedState;
#[doc(hidden)] pub mod subtree_capture;
#[doc(hidden)] pub mod system_settings;
#[doc(hidden)] pub mod text_fill;
#[doc(hidden)] pub mod tooling_hooks;
#[doc(hidden)] pub mod turn;
#[doc(hidden)] pub mod types;
#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod virtual_items;
#[cfg(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))))]
use virtual_list::items_stub as virtual_items;
#[cfg(any(feature = "virtual-list", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod virtual_list;
#[cfg(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))))]
#[path = "runtime/virtual_list/stub.rs"]
#[doc(hidden)] pub mod virtual_list;
#[doc(hidden)] pub mod visible;
#[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod web;
#[cfg(not(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers"))))]
#[path = "runtime/web_stub.rs"]
#[doc(hidden)] pub mod web;
#[doc(hidden)] pub mod window_requests;
#[doc(hidden)] pub mod zoom;

#[doc(hidden)] pub use commit::inline::is_elided_inline_child;
#[doc(hidden)] pub use commit::memo_reuse;
#[doc(hidden)] pub use commit::path as element_path;
#[doc(hidden)] pub use commit::text_layout::{Elision, caret_index, text_width};
#[doc(hidden)] pub use commit::why::CommitWhy;
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
use commit::layout_diagnostics;
#[cfg(any(test, feature = "test-helpers"))]
use commit::{prune, relayout, text_layout};
use commit::{Measured, Measurement, flatten};
use commit::flatten::*;
use commit::text_layout::*;

#[doc(hidden)] pub use input::action;
#[doc(hidden)] pub use input::field_menu;
pub use input::help_look::HelpLook;
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(unused_imports))]
#[doc(hidden)] pub use input::physical::Unhandled;
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::pointer_lock::LockEffect;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use input::pointer_lock::LockPolicy;
#[doc(hidden)] pub use input::titlebar::WindowMenu;
#[cfg(any(not(target_arch = "wasm32"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use input::titlebar::WindowMenuTrigger;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use input::titlebar::{DragHit, DragHitKind, drag_hit_at};
pub use input::touch::TouchPhase;
#[cfg_attr(not(target_arch = "wasm32"), allow(unused_imports))]
#[doc(hidden)] pub use input::touch::{TouchHoldCommand, TouchHoldPolicy};
#[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
use input::primary_selection;
use input::{
    app_drag, app_ime, autoscroll, capture, drop as drop_dispatch, focus, focus_machine,
    gesture as gesture_dispatch, help, hit, hover, hover_delay, key_releases, modal_focus,
    modifier_keys, physical as physical_dispatch, popup as popup_dispatch, popup_fallback, press_repeat, press_run,
    titlebar, touch as touch_input,
};
use input::action::*;
use input::pointer::CLICK_SLOP;

#[doc(hidden)] pub use motion::live_check::{fold_live, fold_local};
#[doc(hidden)] pub use motion::timer_wake::PreparedUiConsume;
pub use motion::motion_elements::MotionElement;
#[cfg(any(test, feature = "test-helpers"))]
use motion::live_check;
use motion::{content_slide, flights, growth_runs, timer_wake, tracks};
use motion::props::*;
use motion::reveal_phase::{Arrival, RevealChain, RevealEffect, RevealEvent, RevealPhase};
use motion::tracks::{SCROLL_DECAY, any_virtual_extent_correction, mark_ancestors, scrolled_delta_f64, virtual_layout_origin_between_in, virtual_omitted_under_in};

#[doc(hidden)] pub use paint::blend::{apron_key, glyph, icon_inst, icon_inst_filtered, premul};
use paint::{
    border as border_paint, content as paint_content, exit_mask, keep as paint_keep, pixel_snap,
    raster_check, shadow as shadow_paint, slots as paint_slots, state as paint_state,
    tracks as paint_tracks,
};
use paint::cache_layer::{ActiveCache, AnotherFrame, NodeCache, RasterPass, RasterPhase, ScaleSettle};
use paint::helpers::*;
use paint::soft_edges::{in_fade, inherit_fade};

#[doc(hidden)] pub use scroll::offset::{ScrollKeyAnchor, ScrollRequest};
pub use scroll::wheel::WheelCurve;
#[doc(hidden)] pub use scroll::reveal::ScrollReveal;
#[doc(hidden)]
pub use commit::path::{child_path, path_segment};
#[doc(hidden)]
pub use scroll::watch::scroll_watch_state;
#[cfg(any(not(target_os = "windows"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use scroll::x::LINE_POINTS;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use scroll::trackpad::NATIVE_DEFAULT as NATIVE_TRACKPAD_MOMENTUM;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use scroll::x::wheel_delta;
#[doc(hidden)] pub use scroll::x::SHIFT_TURNS_WHEEL;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use scroll::x::wheel_delta_routed;
use scroll::{
    bottom as scroll_bottom, edge as scroll_edge, fling as scroll_fling, mode as scroll_mode,
    nudge as scroll_nudge,
    offset as scroll_offset, requests, sticky, touch as scroll_touch,
    trackpad as scroll_trackpad, watch as scroll_watch,
    wheel as scroll_wheel, x as scroll_x,
};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use scroll_x::invalidate_windows_wheel_spi_cache;
use scroll::drawn::{PixelHold, SnapEvent, SnapPhase};
use scroll::mode::ScrollMode;

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use selection::links::count_span_box_queries;
#[cfg_attr(not(any(feature = "a11y-tree", any(test, feature = "test-helpers"))), allow(unused_imports))]
#[doc(hidden)] pub use selection::links::origin as text_origin;
#[doc(hidden)] pub use selection::selectable;
pub use selection::selectable::{
    SelectedText, SelectionChange, TextSelection, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
};
pub use selection::selectable::virtual_selection::incremental_copy::{
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyJob, SelectionCopyProgress,
    SelectionCopyResult, SelectionCopyStep,
};
pub use selection::host::{
    VirtualEdgeScrollStatus, VirtualEndpointGeometry, VirtualEndpointState, VirtualRangeGeometry,
    VirtualSelectionAffinity, VirtualSelectionEndpoint, VirtualSelectionHit, VirtualSelectionQuery,
    VirtualSelectionRange, VirtualSelectionRect,
};
pub use selection::touch_ui::{
    TouchHandleAnchor, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot,
};
pub use selection::field_lines::TextLine;
pub use selection::highlight_reads::{HighlightAnchor, HighlightLayout, HighlightLayoutBatch, HighlightLayoutQuery};
pub use selection::image_menu::ImageMenu;
pub use selection::text_marks::TextMark;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use selection::select_all;
use selection::{caret, click as input_click, links, text_marks};

use virtual_list::{fill as virtual_fill, row_reorder};

#[cfg(any(target_arch = "wasm32", feature = "headless", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use web::a11y as web_a11y;
#[doc(hidden)] pub use web::{export as web_export, page as web_page};
pub use web::export::{
    DEFAULT_STATIC_HTML_MAX_BYTES, StaticHtmlError, StaticHtmlOptions, StaticHtmlSnapshot,
};
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub use web::runtime as web_runtime;

#[doc(hidden)] pub use anchor::anchor_position;
use anchor::{anchor_ancestors, anchor_index, anchor_index_live, anchor_index_live_in, step_up};
pub use cx::{Cx, Env, Waker, commit_generation};
pub use cx::display_features::{DISPLAY_FEATURES_ENV, DisplayFeature, DisplayFeatureKind, DisplayFeatureOcclusion, DisplayFeatureOrientation, DisplayFeatureState};
pub use cx::edr_headroom::EdrHeadroom;
pub use cx::keyboard_inset::KeyboardCurve;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use cx::keyboard_inset::sanitize_duration as sanitize_keyboard_anim_duration;
pub use cx::provided::{Provided, provided};
#[doc(hidden)] pub use cx::provided::with_provided;
use cx::COMMITS;
pub use frame::scene_setup::{SceneClock, scene_clock, scene_focus, scene_hover};
pub use input::focus::access_keys::{focus_target_key_matches, keyboard_cues_visible};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use frame::scene_setup::push_scene_window_any;
#[doc(hidden)] pub use frame::scene_setup::{SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows};
pub use elements::{ClickError, ElementInfo, FlexAlign, FlexInfo, FlexJustify, FrameDamage, MatchedHandover, Occluder, OverflowKind, OverflowWarning, Pose, PresentedDamage, ResolvedTextStyle, RoleQueryError, TextHit};
pub use panic_recovery::{PanicPhase, PanicReport};
pub use pick::{Pick, Picked};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use layout_read::{anchor_read_key, split_scoped_key, window_read_key};
#[doc(hidden)] pub use rect::intersect;
use turn::{Turn, compose_turn, compose_turn_scaled, gpu_presence_scale, has_presented_3d, has_uniform_press_scale, is_3d_culled_or_singular, open_turned_layer, presented_press_scale_xy, presented_rotate_x, presented_rotate_y, resolve_own_turn, resolve_presence_scale_turn, screen_clip_of};
#[doc(hidden)] pub use types::{AnimSource, Node};
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use types::NodeKey;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use commit::memo_reuse::same_visual;
pub use types::{FrameStats, TitlebarAction};
use paint::inh::{Inh, InhCold, ScaleMotion};
use types::{AxisScroll, GlideTo, NodeCold, RowLayout, RowMargin, ScrollState, Stack, WidthHold, XMotion};
#[doc(hidden)] pub use window_requests::HostState;


/// Zero-sized alignment barrier terminating `RuntimeCore` and the identical `#[repr(C)]`
/// prefix of `Runtime<S>`, ensuring `Runtime<S>::state` always sits at or past
/// `size_of::<RuntimeCore>()`.
#[repr(align(16))]
#[doc(hidden)] pub struct CoreEnd;

// Field order is load-bearing under `#[repr(C)]`: the leading `Env`/clock scalars, `tree`,
// `instances`/`marks`, `hit`, `paint`, `motion`, `scroll`, `scene`, `frame` and `commit` are read
// per node or per frame during paint, commit and idle walks, so they are kept together and first
// ahead of colder input, text and host state.
runtime_core_fields! {
    /// View environment (`pub(crate)` so scale, zoom, dirty flags, and retained scene pixel scale
    /// stay synchronized; read via [`Runtime::env`], update via [`Runtime::set_system_dark`] /
    /// [`Runtime::set_viewport`] / [`Cx::zoom`]).
    #[doc(hidden)] pub env: Env,
    /// Viewport in view points: the window's viewport divided by zoom (`pub(crate)` so relayout,
    /// zoom, flight cancellation, and retained scene pixel scale stay synchronized; read via
    /// [`Runtime::viewport`], update via [`Runtime::set_viewport`]).
    #[doc(hidden)] pub viewport: (f32, f32),
    /// Animation time (seconds, scaled by the time scale).
    pub t: f64,
    /// Seconds since the first frame, unscaled (virtual when headless).
    pub clock: f64,
    pub ime_area: Option<[f32; 4]>,
    /// Effective animation clock scale from the last commit (`pub(crate)` so clamping and `NaN`
    /// normalization remain view-controlled via [`Cx::time_scale`]; read via [`Runtime::time_scale`]).
    #[doc(hidden)] pub time_scale: f32,
    /// Effective reduced-motion flag from the last commit (`pub(crate)` so the retained animation
    /// scene stays synchronized; read via [`Runtime::reduced_motion`], configure via
    /// [`Runtime::set_system_reduced_motion`] or [`Cx::reduced_motion`]).
    #[doc(hidden)] pub reduced_motion: bool,
    pub track_marks: bool,
    pub animating: bool,
    /// This frame's commit landed every track (`Tx::settle`): a deliberate cut.
    pub settled: bool,
    /// Transparent native surfaces/headless exports clear to transparent black (`pub(crate)` to keep
    /// clear-color state encapsulated; read via [`Runtime::transparent`] — copy before borrowing
    /// `&mut rt.state` — and update via [`Runtime::set_transparent`]).
    #[doc(hidden)] pub transparent: bool,

    /// Retained node tree, id/key lookup tables and per-commit capability flags.
    #[doc(hidden)] pub tree: types::TreeState,
    /// Seconds until the next frame while only [`Cycle`](crate::el::Cycle)s move on screen
    /// (the shell sleeps until then instead of drawing every display frame).
    pub ambient: Option<f32>,
    pub instances: Vec<Instance>,
    /// Per instance, the `El::mark` of its nearest marked node (0 for none). Filled only while
    /// `track_marks` is set (a compositor is attached).
    pub marks: Vec<u32>,

    /// Per-frame hit-test lists built in paint order.
    #[doc(hidden)] pub hit: hit::HitState,
    /// Two presses closer than this (seconds) are a double press: the system setting on macOS,
    /// Windows and Linux (XDG Settings portal `org.gnome.desktop.peripherals.mouse`
    /// `double-click`, falling back to GSettings or `kdeglobals` `DoubleClickInterval`), 0.5
    /// elsewhere and headless.
    pub double_click_interval: f64,

    /// Paint scratch buffers, reuse record, layer caches, text quads and paint outputs.
    #[doc(hidden)] pub paint: paint_state::PaintState,
    /// Render-side growth stacks, reveals, flights, loops and rewind capture.
    #[doc(hidden)] pub motion: tracks::MotionState,
    /// Scroll viewports, wheel axis locking, scroll requests and sticky headers.
    #[doc(hidden)] pub scroll: requests::ScrollTables,
    /// Retained animation scene (`pub(crate)` engine internal; inspect active motion via
    /// [`Runtime::motion_elements`]).
    #[doc(hidden)] pub scene: Scene,
    /// Action queue, pending `Tx`, wake deadlines, live latch, tracing and hot reload.
    #[doc(hidden)] pub frame: timer_wake::FrameState,
    /// View commit, Taffy layout, memo cache, virtual lists and layout callback state.
    #[doc(hidden)] pub commit: commit::CommitState,
    /// Pointer position, capture, hover/tooltip tracking, touch, autoscroll and file/OS drags.
    #[doc(hidden)] pub pointer: capture::PointerState,
    /// Keyboard focus, modal focus/scope, type-select, held keys and modifier tracking.
    #[doc(hidden)] pub kbd: focus_machine::KeyboardState,

    #[cfg(feature = "media")]
    pub surfaces: Vec<crate::native_surface::SurfaceDraw>,
    #[cfg(not(feature = "media"))]
    #[doc(hidden)] pub surfaces: Vec<crate::render::PaintSurfaceDraw>,
    /// RGBA images elements show (`El::pixels`), uploaded by the renderer.
    pub images: crate::pixels::ImageAtlas,
    pub text: TextSystem,

    /// Selectable text, links, field click/scroll, caret, IME, spellcheck and clipboard state.
    #[doc(hidden)] pub edit: caret::TextInputState,
    /// Window/host settings, zoom, titlebar, window requests, popups, dialogs, a11y and web page.
    #[doc(hidden)] pub host: window_requests::HostState,

    /// Text the focused field asked to copy (the shell writes it to the clipboard).
    pub copy_request: Option<crate::ClipboardWrite>,
    /// A handler or `update` asked to close the window or quit (the shell takes it).
    pub shell_request: Option<Shell>,
    /// Consent-gated quit, relaunch, or cancellation asked via `Tx::request_quit*` / `Tx::cancel_quit`.
    #[doc(hidden)] pub quit_consent: Option<crate::quit::QuitConsentTx>,
    /// Windowed runs read the clock from the wall instead of summing frame steps (`pub(crate)`
    /// engine internal; inspect elapsed time via [`Runtime::clock`]).
    #[doc(hidden)] pub wall_start: Option<crate::time::Instant>,
    /// Input markers for traces and headless tests, at most `event_log::CAP` of them unread.
    pub events: Vec<String>,
    /// Counters for perf gates.
    pub stats: FrameStats,
    /// How long (seconds) the pointer rests on an `El::help` element before its tooltip shows:
    /// the system's hover time on Windows, 0.5 elsewhere and headless. macOS windows use
    /// AppKit's own tooltips, unless the view sets its own look (`Cx::help_look`), whose delay
    /// may replace this one.
    pub help_delay: f64,
}

// Moving a non-Copy field out fails with E0509 if `RuntimeCore` or `Runtime<S>` ever implements `Drop`.
const _: () = {
    fn check<S: 'static>(core: RuntimeCore, rt: Runtime<S>) -> (Vec<Node>, Vec<Node>) {
        (core.tree.nodes, rt.tree.nodes)
    }
    let _ = check::<()>;
};

impl<S: 'static> Runtime<S> {
    /// Creates a standalone runtime using Rune's default embedded fonts.
    ///
    /// Blends in sRGB-encoded space by default (`srgb_blend() == true`), matching `App` windows
    /// and [`crate::render::OFFSCREEN_FORMAT`]. Call [`Self::set_srgb_blend`] with `false` to
    /// blend in linear light.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// assert!(rt.srgb_blend());
    /// rt.frame(0.0);
    /// ```
    pub fn new(state: S, view: fn(&S, &mut Cx<S>) -> El, viewport: (f32, f32), env: Env) -> Self {
        host_hooks::ensure_el_hooks();
        let mut text = TextSystem::default();
        // Standalone runtimes are headless/deterministic like `App::headless_runtime`, so
        // `FontSmoothing::On` does not query macOS `AppleFontSmoothing` (avoiding the
        // `CFPreferences` / `CFBundleGetMainBundle` executable-directory scan in test binaries).
        text.set_respect_user_font_smoothing(false);
        Self::with_text(state, view, viewport, env, text)
    }

    /// Creates a standalone runtime with a caller-supplied [`TextSystem`].
    ///
    /// Blends in sRGB-encoded space by default (`srgb_blend() == true`), matching `App` windows
    /// and [`crate::render::OFFSCREEN_FORMAT`]. Call [`Self::set_srgb_blend`] with `false` to
    /// blend in linear light.
    pub fn with_text(state: S, view: fn(&S, &mut Cx<S>) -> El, viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        host_hooks::ensure_el_hooks();
        rune_render::layers::register_layer_effects();
        let mut rt = Self::from_core(RuntimeCore::new(viewport, env, text), state, view);
        rt.core_mut().host.foreground_lease.arm();
        rt
    }

    /// Creates a runtime owned by a native window, overlay, popup, or web host without arming
    /// standalone headless foreground capture.
    #[doc(hidden)] pub fn with_text_hosted(state: S, view: fn(&S, &mut Cx<S>) -> El, viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        Self::from_core(RuntimeCore::new(viewport, env, text), state, view)
    }

    /// [`Self::with_text`] from a boxed state into a boxed runtime (as `from_core`, through
    /// [`Self::boxed_from_parts`]), which callers then move as a pointer
    /// (`tooling::runtime_for_configured`).
    #[doc(hidden)] pub fn boxed(state: Box<S>, view: fn(&S, &mut Cx<S>) -> El, viewport: (f32, f32), env: Env, text: TextSystem) -> Box<Self> {
        Self::boxed_from_parts(viewport, env, text, state, None, None, RuntimeHooks::new(view))
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        assert_prefix_layout::<S>();
        // SAFETY: `Runtime<S>` and `RuntimeCore` are `#[repr(C)]` with an identical field prefix
        // ending at zero-sized `_core_end: CoreEnd`, and neither implements custom `Drop` (guarded
        // at compile time above). `assert_prefix_layout::<S>()` proves `size_of::<CoreEnd>() == 0`,
        // identical `_core_end` offsets equal to `size_of::<RuntimeCore>()`, and
        // `align_of::<Runtime<S>>() >= align_of::<RuntimeCore>()`.
        unsafe { &*std::ptr::from_ref(self).cast::<RuntimeCore>() }
    }

    /// Mutable view of the shared non-generic prefix.
    ///
    /// Mutate fields through the returned reference only; never replace the whole value
    /// (`std::mem::swap`, `std::mem::replace`, `*core = ...`), which would pair this
    /// `Runtime<S>`'s tail fields with another runtime's core.
    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn core_mut(&mut self) -> &mut RuntimeCore {
        assert_prefix_layout::<S>();
        // SAFETY: `Runtime<S>` and `RuntimeCore` are `#[repr(C)]` with an identical field prefix
        // ending at zero-sized `_core_end: CoreEnd`, and neither implements custom `Drop` (guarded
        // at compile time above). `assert_prefix_layout::<S>()` proves `size_of::<CoreEnd>() == 0`,
        // identical `_core_end` offsets equal to `size_of::<RuntimeCore>()`, and
        // `align_of::<Runtime<S>>() >= align_of::<RuntimeCore>()`.
        unsafe { &mut *std::ptr::from_mut(self).cast::<RuntimeCore>() }
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn split(&self) -> (&RuntimeCore, AppRef<'_, S>) {
        assert_prefix_layout::<S>();
        let ptr = std::ptr::from_ref(self);
        // SAFETY: `Runtime<S>` and `RuntimeCore` share an identical `#[repr(C)]` prefix ending at
        // zero-sized `_core_end: CoreEnd`, and neither implements custom `Drop`. `assert_prefix_layout::<S>()`
        // proves `state` and `hooks` sit at offsets `>= size_of::<RuntimeCore>()`, so shared
        // references to the prefix (preserving any interior `UnsafeCell` bytes at identical offsets)
        // and the trailing fields may coexist.
        unsafe {
            let core = &*ptr.cast::<RuntimeCore>();
            let app = AppRef {
                state: &(*ptr).state,
                hooks: &(*ptr).hooks,
            };
            (core, app)
        }
    }

    /// Disjoint mutable borrow of the shared prefix and the `S`-dependent tail.
    ///
    /// As with [`Self::core_mut`], mutate fields on the returned `&mut RuntimeCore` rather than
    /// replacing the whole value.
    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn split_mut(&mut self) -> (&mut RuntimeCore, AppRefMut<'_, S>) {
        assert_prefix_layout::<S>();
        let ptr = std::ptr::from_mut(self);
        // SAFETY: `Runtime<S>` and `RuntimeCore` share an identical `#[repr(C)]` prefix ending
        // at zero-sized `_core_end: CoreEnd`, and neither implements custom `Drop`.
        // `assert_prefix_layout::<S>()` proves at compile time that `size_of::<CoreEnd>() == 0`,
        // `size_of::<RuntimeCore>() == offset_of!(RuntimeCore, _core_end)`,
        // `align_of::<Runtime<S>>() >= align_of::<RuntimeCore>()`, and every tail field (`state`,
        // `poll`, `on_key`, `hooks`) sits at an offset `>= size_of::<RuntimeCore>()`. Every
        // projection below derives from `ptr` and covers strictly disjoint byte ranges:
        // `[0..size_of::<RuntimeCore>())` for `core` and distinct tail fields at offsets
        // `>= size_of::<RuntimeCore>()` for `app`.
        unsafe {
            let poll = *std::ptr::addr_of!((*ptr).poll);
            let on_key = *std::ptr::addr_of!((*ptr).on_key);
            let state = &mut *std::ptr::addr_of_mut!((*ptr).state);
            let hooks = &mut *std::ptr::addr_of_mut!((*ptr).hooks);
            let core = &mut *ptr.cast::<RuntimeCore>();
            (core, AppRefMut { state, poll, on_key, hooks, state_mutated: None })
        }
    }
}



#[cfg(any(not(any(target_os = "ios", target_os = "android")), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use scroll::x::WheelScrollDelta;

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
#[path = "runtime/selection/rects.rs"]
#[allow(dead_code, unused_imports)]
#[doc(hidden)] pub mod selection_rects_host;
#[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
#[doc(hidden)] pub use selection::rects_stub as selection_rects_host;

#[doc(hidden)] pub mod host_hooks;
