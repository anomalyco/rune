//! Per-window input and frame-stage observability hooks: `App::on_frame_stage`,
//! `App::on_frame_stage_when`, `App::on_frame_observation_when`, `App::on_window_key`, and
//! `App::on_window_focus`.
//!
//! Unset hooks cost a single `Option` or thread-local `bool` check. Disabled top-level scopes
//! check one relaxed atomic and one thread-local `bool` without clocks, TLS writes, or heap
//! traffic.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use crate::timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, PipelineBuildEvent, PresentWorkerTiming,
    clear_background_pipeline_builds, clear_background_present_workers,
};
use crate::timing::encoded::{CompletedPresentTime, FrameEncoded, FramePacingCode, PresentMarginTiming};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::gpu::{CompletedGpuTime, GpuMeta};
use crate::timing::touch::{TouchEncodedTiming, TouchPresentTiming};
use rune_core::PointerButton;
use rune_core::time::Instant;

pub use super::scope::{
    FrameStageScope, HostObservability, ObservationSlot, StageGuard, StageScopeGuard, active,
    current_observer_id, current_observer_session, current_stage_breadcrumb, emit,
    emit_layer_target_allocated, emit_pipeline_built, enable_stage_breadcrumb, mask_outer_scope,
    obs_active,
};

static ACTIVE_GATES: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn dec_active_gates() {
    if ACTIVE_GATES.fetch_sub(1, Ordering::AcqRel) == 1 {
        clear_background_pipeline_builds();
        clear_background_present_workers();
    }
}

/// Returns `true` when at least one [`FrameGate`] in this process is currently enabled.
/// Costs a single relaxed atomic load and is safe to call from background worker threads
/// (such as `EffectWarm`).
#[inline(always)]
pub fn any_gate_enabled() -> bool {
    ACTIVE_GATES.load(Ordering::Relaxed) > 0
}

/// `App::on_frame_stage` / `App::on_frame_stage_when`'s hook.
pub type OnFrameStage = Box<dyn FnMut(&FrameStageEvent)>;

/// `App::on_frame_observation_when`'s combined stage + encoded hook.
pub type OnFrameObservation = Box<dyn FnMut(FrameObservation<'_>)>;

/// `App::on_window_key`'s hook.
pub type OnWindowKey = Box<dyn FnMut(&WindowKeyEvent)>;

/// `App::on_window_focus`'s hook.
pub type OnWindowFocus = Box<dyn FnMut(&WindowFocusEvent)>;

/// `App::on_window_pointer`'s hook.
pub type OnWindowPointer = Box<dyn FnMut(&WindowPointerEvent)>;

/// Cloneable UI-thread pointer observability callback used across `CoreConfig` and `RuntimeCore`.
#[doc(hidden)] pub type SharedWindowPointer = Rc<RefCell<dyn FnMut(&WindowPointerEvent) + 'static>>;

/// Thread-safe toggle controlling whether gated frame observability callbacks collect events.
///
/// Sampled once at redraw entry (and separately at out-of-frame scopes), so toggling mid-frame
/// never splits a `Begin`/`End` pair or leaves an active attempt unbalanced.
#[derive(Debug)]
struct GateState(AtomicU64);

impl Drop for GateState {
    fn drop(&mut self) {
        if (*self.0.get_mut() & 1) != 0 {
            dec_active_gates();
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct WeakGate(Weak<GateState>);

impl WeakGate {
    /// Upgrades to a strong `FrameGate` without dropping it inside the caller's lock guard.
    /// Callers must bind and drop the returned handle strictly outside any mutex so
    /// `GateState::drop` cannot run while holding a lock.
    #[inline]
    pub(super) fn upgrade(&self) -> Option<FrameGate> {
        Some(FrameGate {
            state: self.0.upgrade()?,
        })
    }

    #[inline]
    pub(super) fn is_alive(&self) -> bool {
        self.0.strong_count() > 0
    }
}

#[derive(Clone, Debug)]
pub struct FrameGate {
    /// Bit 0 stores `enabled`; bits 1..64 store a monotonic toggle epoch for pause/resume detection.
    state: Arc<GateState>,
}

impl FrameGate {
    /// Creates a new gate with initial state `enabled`.
    pub fn new(enabled: bool) -> Self {
        if enabled {
            ACTIVE_GATES.fetch_add(1, Ordering::AcqRel);
        }
        Self {
            state: Arc::new(GateState(AtomicU64::new(u64::from(enabled)))),
        }
    }

    /// Sets whether gated callbacks should collect events starting at the next scope/frame entry.
    pub fn set_enabled(&self, enabled: bool) {
        if enabled {
            if (self.state.0.load(Ordering::Relaxed) & 1) != 0 {
                return;
            }
            // Increment ACTIVE_GATES before flipping bit 0 to 1 so a concurrent disable can never
            // observe 1 -> 0 before our +1 is visible.
            ACTIVE_GATES.fetch_add(1, Ordering::AcqRel);
            let mut cur = self.state.0.load(Ordering::Relaxed);
            loop {
                if (cur & 1) != 0 {
                    dec_active_gates();
                    return;
                }
                let next = ((cur >> 1).wrapping_add(1) << 1) | 1;
                match self
                    .state
                    .0
                    .compare_exchange_weak(cur, next, Ordering::Release, Ordering::Relaxed)
                {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
        } else {
            let mut cur = self.state.0.load(Ordering::Relaxed);
            loop {
                if (cur & 1) == 0 {
                    return;
                }
                let next = (cur >> 1).wrapping_add(1) << 1;
                match self.state.0.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        dec_active_gates();
                        return;
                    }
                    Err(actual) => cur = actual,
                }
            }
        }
    }

    /// Returns whether this gate is currently enabled.
    #[inline]
    pub fn enabled(&self) -> bool {
        (self.state.0.load(Ordering::Relaxed) & 1) != 0
    }

    /// Returns `(enabled, epoch)` in one relaxed atomic load.
    #[inline]
    pub fn state(&self) -> (bool, u64) {
        let raw = self.state.0.load(Ordering::Relaxed);
        ((raw & 1) != 0, raw >> 1)
    }

    /// Returns `(enabled, epoch)` with acquire ordering so the caller observes all prior
    /// transitions published by [`Self::set_enabled`].
    #[inline]
    pub(super) fn state_acquire(&self) -> (bool, u64) {
        let raw = self.state.0.load(Ordering::Acquire);
        ((raw & 1) != 0, raw >> 1)
    }

    #[inline]
    pub(super) fn downgrade(&self) -> WeakGate {
        WeakGate(Arc::downgrade(&self.state))
    }
}

/// One frame lifecycle observation delivered to `on_frame_observation_when`.
#[non_exhaustive]
#[derive(Debug)]
pub enum FrameObservation<'a> {
    /// A CPU wall-time stage boundary inside (or outside, with `seq == None`) a frame.
    Stage(&'a FrameStageEvent),
    /// Cumulative per-window fast-path and blocker counters sampled after redraw completion and
    /// immediately before the corresponding [`Self::Encoded`] report.
    FastPaths(&'a FrameFastPaths),
    /// A finished frame report (`Drawn`, `Unchanged`, or `Skipped`).
    Encoded(&'a FrameEncoded),
    /// An asynchronously completed GPU render-pass timestamp sample correlated to `seq`.
    GpuTime(CompletedGpuTime),
    /// Hardware GPU adapter, driver, and swapchain metadata for this window.
    GpuMeta(&'a GpuMeta),
    /// An asynchronously completed display scanout/present timing sample correlated to `seq`.
    PresentedTime(CompletedPresentTime),
    /// Asynchronously completed presentation margin and earliest-to-actual delay from
    /// `VK_GOOGLE_display_timing` (currently Android Vulkan), correlated to `seq`.
    PresentMargin(&'a PresentMarginTiming),
    /// A pacing gate-skip classification emitted when a frame tick was skipped before drawing.
    GateSkip(FramePacingCode),
    /// A GPU render pipeline compilation recorded on a pipeline-cache miss, element-shader build,
    /// or background `EffectWarm` compile.
    PipelineBuilt(&'a PipelineBuildEvent),
    /// An offscreen layer-target texture allocation or spare-pool reuse during layer preparation.
    LayerTargetAllocated(&'a LayerTargetAllocEvent),
    /// UI-thread breakdown of one surface-acquisition wait, separating prior off-thread
    /// `PresentWorker` wait from swapchain-image wait.
    Acquire(&'a FrameAcquireTiming),
    /// Asynchronously completed off-thread `PresentWorker` submit and present-call timings tagged
    /// with the originating frame's `seq`.
    PresentWorker(&'a PresentWorkerTiming),
    /// Encode-time touch-latency attribution for a touch-driven `Drawn`, `Unchanged`, or
    /// `Skipped` frame, delivered immediately before the matching [`Self::Encoded`] report.
    TouchEncoded(&'a TouchEncodedTiming),
    /// Presentation-time touch-latency resolution for a touch-driven `Drawn` frame, correlated to
    /// [`Self::TouchEncoded`] and [`Self::Encoded`] via `seq`.
    TouchPresented(&'a TouchPresentTiming),
    /// Another host entered a nested scope while this window's redraw scope was open,
    /// invalidating exclusive stage and UI-thread allocation attribution for the outer attempt.
    Interrupted,
}

/// Whether a [`FrameStageEvent`] marks entering or leaving its stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StageBoundary {
    /// Entering the stage.
    Begin,
    /// Leaving the stage.
    End,
}

/// One CPU wall-time stage of a window frame, nested runtime pass, or text subsystem boundary,
/// as `App::on_frame_stage` reports it.
///
/// Stages nest naturally in real time (for example `Text` inside `Layout` inside `Commit`
/// inside `Runtime`, `SystemFontFallback` inside `Text`, and `GlyphAtlas` inside `Paint` or
/// `Encode`), so callers building flat totals must not double-count nested stages.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStage {
    /// One redraw attempt on the UI thread, from entry until the frame finishes (drawn,
    /// unchanged, missed, or skipped). Always closes before
    /// `App::on_frame_encoded` runs for the same frame.
    Redraw,
    /// Display-link pacing query (`DisplayLink::next_frame` on macOS).
    DisplayLink,
    /// Swap-chain or drawable acquisition.
    Acquire,
    /// Stepping the runtime (queued input, `poll`, commits, layout, and paint) for the frame.
    Runtime,
    /// Nested runtime phase: running the app's `view` function.
    View,
    /// Nested runtime phase: committing a rebuilt tree (inclusive of nested `View`/`Layout`/`Text`).
    Commit,
    /// Nested runtime phase: layout computation (inclusive of nested `Text` measurement).
    Layout,
    /// Nested runtime phase: text shaping and line breaking.
    Text,
    /// Glyph rasterization on atlas cache misses, dirty atlas row uploads, and atlas mask fills.
    GlyphAtlas,
    /// Nested runtime phase: painting the committed tree into draw instances.
    Paint,
    /// Nested runtime phase: applying committed layout, scroll, focus, and motion state.
    Apply,
    /// Uploading GPU frame resources (images, native surfaces, instances) before encoding.
    Upload,
    /// Encoding GPU draw commands (or painting on CPU-first windows).
    Encode,
    /// Submitting encoded commands to the GPU queue.
    ///
    /// On offloaded Android Vulkan frames, this UI-thread stage covers pre-submit preparation and
    /// enqueuing the job onto `PresentWorker` (ending at
    /// [`FrameEncoded::at()`](crate::timing::encoded::FrameEncoded::at)); the worker-thread submit
    /// and present spans (`[completed_at - duration, completed_at]`) are reported separately by
    /// [`PresentWorkerTiming::submit`] and [`PresentWorkerTiming::present`].
    Submit,
    /// Presenting the rendered frame (`queue.present`, CPU blit, or resize-sync commit).
    Present,
    /// Text setup and warming: `TextSystem` initialization, family switches, and idle
    /// `Tx::prepare_text`.
    TextWarm,
    /// On-demand system font fallback lookup (`load_fallbacks`, missing-slot fallback, or
    /// `system_mono`).
    SystemFontFallback,
    /// Queued input and action dispatch (`run_action_queue`) inside `Runtime`.
    Input,
    /// Motion, spring, scroll, text-fill, and post-paint layout-report stepping (`step_motion`)
    /// inside `Runtime`.
    Motion,
    /// Accessibility tree diffing and platform adapter dispatch (`Host::a11y_turn`).
    A11y,
    /// Polling application timers, async tasks, and host state before commit/layout.
    Poll,
    /// Computing partial-damage rectangles and surface retention state.
    Damage,
    /// Occlusion and visibility culling pass before painting/encoding.
    Occlude,
    /// Layer tree partitioning, pooling, and retained-layer composition.
    Layers,
}

impl FrameStage {
    const ALL_BREADCRUMBS: [(&'static str, Self); 24] = [
        ("redraw", Self::Redraw),
        ("display_link", Self::DisplayLink),
        ("acquire", Self::Acquire),
        ("runtime", Self::Runtime),
        ("view", Self::View),
        ("commit", Self::Commit),
        ("layout", Self::Layout),
        ("text", Self::Text),
        ("glyph_atlas", Self::GlyphAtlas),
        ("paint", Self::Paint),
        ("apply", Self::Apply),
        ("upload", Self::Upload),
        ("encode", Self::Encode),
        ("submit", Self::Submit),
        ("present", Self::Present),
        ("text_warm", Self::TextWarm),
        ("system_font_fallback", Self::SystemFontFallback),
        ("input", Self::Input),
        ("motion", Self::Motion),
        ("a11y", Self::A11y),
        ("poll", Self::Poll),
        ("damage", Self::Damage),
        ("occlude", Self::Occlude),
        ("layers", Self::Layers),
    ];

    /// Compact index used by the opt-in async-signal-safe crash-capture breadcrumb.
    #[doc(hidden)]
    #[inline]
    pub const fn to_breadcrumb(self) -> u8 {
        match self {
            Self::Redraw => 0,
            Self::DisplayLink => 1,
            Self::Acquire => 2,
            Self::Runtime => 3,
            Self::View => 4,
            Self::Commit => 5,
            Self::Layout => 6,
            Self::Text => 7,
            Self::GlyphAtlas => 8,
            Self::Paint => 9,
            Self::Apply => 10,
            Self::Upload => 11,
            Self::Encode => 12,
            Self::Submit => 13,
            Self::Present => 14,
            Self::TextWarm => 15,
            Self::SystemFontFallback => 16,
            Self::Input => 17,
            Self::Motion => 18,
            Self::A11y => 19,
            Self::Poll => 20,
            Self::Damage => 21,
            Self::Occlude => 22,
            Self::Layers => 23,
        }
    }

    /// Decodes a breadcrumb index produced by [`Self::to_breadcrumb`].
    #[doc(hidden)]
    #[inline]
    pub const fn from_breadcrumb(raw: u8) -> Option<Self> {
        let idx = raw as usize;
        if idx < Self::ALL_BREADCRUMBS.len() {
            Some(Self::ALL_BREADCRUMBS[idx].1)
        } else {
            None
        }
    }

    /// Short lowercase identifier for crash reports and diagnostics.
    #[doc(hidden)]
    #[inline]
    pub const fn breadcrumb_name(self) -> &'static str {
        Self::ALL_BREADCRUMBS[self.to_breadcrumb() as usize].0
    }

    /// Parses a stage name produced by [`Self::breadcrumb_name`].
    #[doc(hidden)]
    pub fn from_breadcrumb_name(name: &str) -> Option<Self> {
        Self::ALL_BREADCRUMBS
            .iter()
            .find_map(|&(label, stage)| (label == name).then_some(stage))
    }
}

/// One stage boundary event delivered to `App::on_frame_stage`
/// and `WindowSpec::on_frame_stage`.
#[derive(Clone, Debug)]
pub struct FrameStageEvent {
    pub(super) at: Instant,
    pub(super) stage: FrameStage,
    pub(super) boundary: StageBoundary,
    pub(super) window: Option<Rc<str>>,
    pub(super) seq: Option<u64>,
}

impl FrameStageEvent {
    /// CPU wall-clock timestamp when this boundary was reached.
    pub fn at(&self) -> Instant {
        self.at
    }

    /// Which stage entered or exited.
    pub fn stage(&self) -> FrameStage {
        self.stage
    }

    /// Whether this event marks entering ([`StageBoundary::Begin`]) or leaving
    /// ([`StageBoundary::End`]) the stage.
    pub fn boundary(&self) -> StageBoundary {
        self.boundary
    }

    /// The window's key (`WindowSpec::new`, `App::window_key`, or `WebIsland::new`; defaults to
    /// `"main"` for `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// Per-window frame sequence number matching [`FrameEncoded::seq`](crate::timing::encoded::FrameEncoded::seq)
    /// and [`FramePresented::seq`](crate::timing::presented::FramePresented::seq) for work inside a frame, or
    /// `None` for out-of-frame work (startup text setup, idle `Tx::prepare_text` warming, or
    /// event-turn fallback outside a redraw).
    pub fn seq(&self) -> Option<u64> {
        self.seq
    }
}

/// Metadata for a native key event received by a window before Rune routes it, as
/// `App::on_window_key` reports it.
///
/// Intentionally omits key codes, characters, and typed text so latency telemetry never
/// captures user input content.
#[derive(Clone, Debug)]
pub struct WindowKeyEvent {
    pub(super) at: Instant,
    pub(super) input_time: Option<Instant>,
    pub(super) window: Option<Rc<str>>,
    pub(super) pressed: bool,
    pub(super) repeat: bool,
    pub(super) has_focus: bool,
}

impl WindowKeyEvent {
    /// CPU wall-clock timestamp when the window host received the native key event on the UI thread.
    pub fn at(&self) -> Instant {
        self.at
    }

    /// Platform event timestamp when available (on macOS, the `NSEvent` timestamp; otherwise
    /// the host receipt time), matching `Tx::input_time`. Subtracting `input_time` from
    /// [`at`](Self::at) isolates OS/winit delivery delay before Rune received the key.
    pub fn input_time(&self) -> Option<Instant> {
        self.input_time
    }

    /// The window's key (`WindowSpec::new` or `App::window_key`; defaults to `"main"` for
    /// `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// `true` for a key press, `false` for a key release.
    pub fn pressed(&self) -> bool {
        self.pressed
    }

    /// `true` when the platform marked this key event as an auto-repeat.
    pub fn repeat(&self) -> bool {
        self.repeat
    }

    /// `true` when a focusable control in this window had keyboard focus before routing.
    pub fn has_focus(&self) -> bool {
        self.has_focus
    }
}

/// A native window focus change, as `App::on_window_focus`
/// reports it.
#[derive(Clone, Debug)]
pub struct WindowFocusEvent {
    pub(super) at: Instant,
    pub(super) window: Option<Rc<str>>,
    pub(super) focused: bool,
}

impl WindowFocusEvent {
    /// CPU wall-clock timestamp when the window host received the native focus change.
    pub fn at(&self) -> Instant {
        self.at
    }

    /// The window's key (`WindowSpec::new` or `App::window_key`; defaults to `"main"` for
    /// `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// `true` when the window gained focus, `false` when it lost focus.
    pub fn focused(&self) -> bool {
        self.focused
    }
}
/// Kind of dispatched pointer or scroll interaction reported by [`WindowPointerEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WindowPointerKind {
    /// Pointer press began for any mouse button (including touch contact start).
    Down,
    /// Pointer press released (including touch contact end or cancellation).
    Up,
    /// Synthesized click or tap activation on release.
    Click,
    /// Pointer moved within the window.
    Move,
    /// Wheel, trackpad, or touch-scroll interaction.
    Scroll,
}

/// How Rune handled a dispatched pointer or scroll interaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PointerHandled {
    /// No handler or built-in interaction consumed the event (for example, a dead click on static content).
    #[default]
    None,
    /// A built-in interaction handled the event (focusing a control or text input, scrolling,
    /// text selection, modal/menu dismissal, drag-to-scroll, or autoscroll).
    BuiltIn,
    /// An explicit element or app handler handled the event (`on_press`, `on_drag`, `on_wheel`,
    /// `on_pointer_move_local`, `on_touch`, inline link, `GestureArena`, and so on).
    Handler,
}

impl PointerHandled {
    /// Returns `true` when either a built-in interaction or an explicit handler consumed the event.
    #[inline]
    pub const fn is_handled(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Metadata for a post-dispatch pointer or scroll interaction reported by `App::on_window_pointer`
/// (and matching `WindowSpec`, `SharedWindowSpec`, `WebIsland`, and `OverlaySpec` hooks).
///
/// Enforces a strict `&'static str`-only privacy boundary: exposes only static [`Self::role`] and
/// compile-time [`Self::trace_name`] labels, omitting dynamic element keys, text, and input
/// content so telemetry never captures user data.
#[derive(Clone, Debug)]
pub struct WindowPointerEvent {
    at: Instant,
    input_time: Option<Instant>,
    window: Option<Rc<str>>,
    kind: WindowPointerKind,
    button: Option<PointerButton>,
    pos: [f32; 2],
    node_id: Option<u64>,
    role: &'static str,
    trace_name: Option<&'static str>,
    disabled: bool,
    handled: PointerHandled,
}

impl WindowPointerEvent {
    /// Internal constructor used by `rune-runtime` to emit post-dispatch pointer events.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn new(
        at: Instant,
        input_time: Option<Instant>,
        window: Option<Rc<str>>,
        kind: WindowPointerKind,
        button: Option<PointerButton>,
        pos: [f32; 2],
        node_id: Option<u64>,
        role: &'static str,
        trace_name: Option<&'static str>,
        disabled: bool,
        handled: PointerHandled,
    ) -> Self {
        Self {
            at,
            input_time,
            window,
            kind,
            button,
            pos,
            node_id,
            role,
            trace_name,
            disabled,
            handled,
        }
    }

    /// CPU wall-clock timestamp when Rune finished dispatching this pointer event on the UI thread.
    #[inline]
    pub fn at(&self) -> Instant {
        self.at
    }

    /// Platform event timestamp when available (matching `Tx::input_time`), for input-to-present
    /// latency alongside `App::on_frame_encoded` and `App::on_frame_presented`.
    #[inline]
    pub fn input_time(&self) -> Option<Instant> {
        self.input_time
    }

    /// The window, island, or overlay key (`App::window_key`, `WindowSpec::new`, `WebIsland::new`,
    /// or `OverlaySpec::new`).
    #[inline]
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// Which phase or interaction kind occurred.
    #[inline]
    pub fn kind(&self) -> WindowPointerKind {
        self.kind
    }

    /// Mouse button associated with a [`WindowPointerKind::Down`], [`WindowPointerKind::Up`], or
    /// [`WindowPointerKind::Click`] event, or `None` for touch, move, and scroll events.
    #[inline]
    pub fn button(&self) -> Option<PointerButton> {
        self.button
    }

    /// Pointer coordinates `[x, y]` in logical window points.
    #[inline]
    pub fn pos(&self) -> [f32; 2] {
        self.pos
    }

    /// Stable internal `u64` identifier of the hit-tested (or captured) node, if any.
    #[inline]
    pub fn node_id(&self) -> Option<u64> {
        self.node_id
    }

    /// Static role name of the target node (`""` when no node was hit).
    #[inline]
    pub fn role(&self) -> &'static str {
        self.role
    }

    /// Optional compile-time `El::trace_name` label of the target node.
    #[inline]
    pub fn trace_name(&self) -> Option<&'static str> {
        self.trace_name
    }

    /// Whether the target node (or an ancestor) is disabled.
    #[inline]
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    /// Whether an explicit handler, a built-in interaction, or neither handled this interaction.
    #[inline]
    pub fn handled(&self) -> PointerHandled {
        self.handled
    }

    /// Convenience shorthand for `self.handled().is_handled()`.
    #[inline]
    pub fn is_handled(&self) -> bool {
        self.handled.is_handled()
    }
}

pub struct StageRegistration {
    pub gate: Option<FrameGate>,
    pub hook: OnFrameStage,
}

pub struct ObservationRegistration {
    pub gate: FrameGate,
    pub hook: OnFrameObservation,
}

#[derive(Default)]
pub struct WindowObservability {
    pub on_frame_stage: Option<StageRegistration>,
    pub on_frame_observation: Option<ObservationRegistration>,
    pub on_window_key: Option<OnWindowKey>,
    pub on_window_focus: Option<OnWindowFocus>,
}

impl WindowObservability {
    pub fn take(&mut self) -> Self {
        Self {
            on_frame_stage: self.on_frame_stage.take(),
            on_frame_observation: self.on_frame_observation.take(),
            on_window_key: self.on_window_key.take(),
            on_window_focus: self.on_window_focus.take(),
        }
    }
}
