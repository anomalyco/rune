//! Per-window input and frame-stage observability hooks: `App::on_frame_stage`,
//! `App::on_frame_stage_when`, `App::on_frame_observation_when`, `App::on_window_key`, and
//! `App::on_window_focus`.
//!
//! Unset hooks cost a single `Option` or thread-local `bool` check. Disabled top-level scopes
//! check one relaxed atomic and one thread-local `bool` without clocks, TLS writes, or heap
//! traffic.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::timing::encoded::{FrameEncoded, SavedAttempt};
use rune_core::time::Instant;

/// `App::on_frame_stage` / `App::on_frame_stage_when`'s hook.
pub type OnFrameStage = Box<dyn FnMut(&FrameStageEvent)>;

/// `App::on_frame_observation_when`'s combined stage + encoded hook.
pub type OnFrameObservation = Box<dyn FnMut(FrameObservation<'_>)>;

/// `App::on_window_key`'s hook.
pub type OnWindowKey = Box<dyn FnMut(&WindowKeyEvent)>;

/// `App::on_window_focus`'s hook.
pub type OnWindowFocus = Box<dyn FnMut(&WindowFocusEvent)>;

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Thread-safe toggle controlling whether gated frame observability callbacks collect events.
///
/// Sampled once at redraw entry (and separately at out-of-frame scopes), so toggling mid-frame
/// never splits a `Begin`/`End` pair or leaves an active attempt unbalanced.
#[derive(Clone, Debug)]
pub struct FrameGate {
    /// Bit 0 stores `enabled`; bits 1..64 store a monotonic toggle epoch for pause/resume detection.
    state: Arc<AtomicU64>,
}

impl FrameGate {
    /// Creates a new gate with initial state `enabled`.
    pub fn new(enabled: bool) -> Self {
        Self {
            state: Arc::new(AtomicU64::new(u64::from(enabled))),
        }
    }

    /// Sets whether gated callbacks should collect events starting at the next scope/frame entry.
    pub fn set_enabled(&self, enabled: bool) {
        let mut cur = self.state.load(Ordering::Relaxed);
        loop {
            if ((cur & 1) != 0) == enabled {
                return;
            }
            let next = ((cur >> 1).wrapping_add(1) << 1) | u64::from(enabled);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Returns whether this gate is currently enabled.
    #[inline]
    pub fn enabled(&self) -> bool {
        (self.state.load(Ordering::Relaxed) & 1) != 0
    }

    /// Returns `(enabled, epoch)` in one relaxed atomic load.
    #[inline]
    pub fn state(&self) -> (bool, u64) {
        let raw = self.state.load(Ordering::Relaxed);
        ((raw & 1) != 0, raw >> 1)
    }
}

/// One frame lifecycle observation delivered to `on_frame_observation_when`.
#[non_exhaustive]
#[derive(Debug)]
pub enum FrameObservation<'a> {
    /// A CPU wall-time stage boundary inside (or outside, with `seq == None`) a frame.
    Stage(&'a FrameStageEvent),
    /// A finished frame report (`Drawn`, `Unchanged`, or `Skipped`).
    Encoded(&'a FrameEncoded),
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
    Submit,
    /// Presenting the rendered frame (`queue.present`, CPU blit, or resize-sync commit).
    Present,
    /// Text setup and warming: `TextSystem` initialization, family switches, and idle
    /// `Tx::prepare_text`.
    TextWarm,
    /// On-demand system font fallback lookup (`load_fallbacks`, missing-slot fallback, or
    /// `system_mono`).
    SystemFontFallback,
}

/// One stage boundary event delivered to `App::on_frame_stage`
/// and `WindowSpec::on_frame_stage`.
#[derive(Clone, Debug)]
pub struct FrameStageEvent {
    at: Instant,
    stage: FrameStage,
    boundary: StageBoundary,
    window: Option<Rc<str>>,
    seq: Option<u64>,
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

    /// The window's key (`WindowSpec::new`; `"main"` for `App::run`).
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
    at: Instant,
    input_time: Option<Instant>,
    window: Option<Rc<str>>,
    pressed: bool,
    repeat: bool,
    has_focus: bool,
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

    /// The window's key (`WindowSpec::new`; `"main"` for `App::run`).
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
    at: Instant,
    window: Option<Rc<str>>,
    focused: bool,
}

impl WindowFocusEvent {
    /// CPU wall-clock timestamp when the window host received the native focus change.
    pub fn at(&self) -> Instant {
        self.at
    }

    /// The window's key (`WindowSpec::new`; `"main"` for `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// `true` when the window gained focus, `false` when it lost focus.
    pub fn focused(&self) -> bool {
        self.focused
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

struct StageSlot {
    gate: Option<FrameGate>,
    hook: Rc<RefCell<Option<OnFrameStage>>>,
}

impl StageSlot {
    #[inline]
    fn is_enabled(&self) -> bool {
        self.gate.as_ref().is_none_or(FrameGate::enabled)
    }
}

/// Shared handle to a window's gated `on_frame_observation_when` callback.
#[derive(Clone)]
pub struct ObservationSlot {
    instance_id: u64,
    gate: FrameGate,
    hook: Rc<RefCell<Option<OnFrameObservation>>>,
}

impl ObservationSlot {
    pub fn new(reg: ObservationRegistration) -> Self {
        Self::with_instance(NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed), reg)
    }

    fn with_instance(instance_id: u64, reg: ObservationRegistration) -> Self {
        Self {
            instance_id,
            gate: reg.gate,
            hook: Rc::new(RefCell::new(Some(reg.hook))),
        }
    }

    #[inline]
    pub fn gate(&self) -> &FrameGate {
        &self.gate
    }

    /// Delivers `FrameObservation::Encoded(frame)` outside any `RefCell` borrow, restoring the
    /// callback even on panic. Handles synchronous redraws nested inside a same-window
    /// `seq == None` scope where the closure is temporarily held in TLS `SINK`.
    pub fn deliver_encoded(&self, frame: &FrameEncoded) {
        let hook = self.hook.borrow_mut().take();
        if let Some(hook) = hook {
            struct Restore<'a>(
                &'a RefCell<Option<OnFrameObservation>>,
                Option<OnFrameObservation>,
            );
            impl Drop for Restore<'_> {
                fn drop(&mut self) {
                    if let Some(hook) = self.1.take() {
                        *self.0.borrow_mut() = Some(hook);
                    }
                }
            }
            let mut restore = Restore(&self.hook, Some(hook));
            if let Some(hook) = restore.1.as_mut() {
                hook(FrameObservation::Encoded(frame));
            }
            return;
        }
        let outer = SINK.with_borrow_mut(|cur| {
            let matches = cur.as_ref().is_some_and(|s| {
                s.instance_id == self.instance_id && s.seq.is_none() && s.obs_hook.is_some()
            });
            if matches { cur.take() } else { None }
        });
        if let Some(sink) = outer {
            ACTIVE.set(false);
            let mut restore = RestoreSink(Some(sink));
            if let Some(sink) = restore.0.as_mut()
                && let Some(hook) = sink.obs_hook.as_mut()
            {
                hook(FrameObservation::Encoded(frame));
            }
        }
    }
}

struct ActiveSink {
    instance_id: u64,
    stage_hook: Option<OnFrameStage>,
    obs_hook: Option<OnFrameObservation>,
    window: Option<Rc<str>>,
    seq: Option<u64>,
    interrupted: bool,
}

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static SINK: RefCell<Option<ActiveSink>> = const { RefCell::new(None) };
}

struct RestoreSink(Option<ActiveSink>);

impl Drop for RestoreSink {
    fn drop(&mut self) {
        if let Some(sink) = self.0.take() {
            SINK.with_borrow_mut(|slot| *slot = Some(sink));
            ACTIVE.set(true);
        }
    }
}

/// Live per-window observability hooks owned by a window host.
pub struct HostObservability {
    instance_id: u64,
    window: Option<Rc<str>>,
    stages: Option<StageSlot>,
    obs: Option<ObservationSlot>,
    on_key: Option<(OnWindowKey, Option<Rc<str>>)>,
    on_focus: Option<(OnWindowFocus, Option<Rc<str>>)>,
}

impl Default for HostObservability {
    fn default() -> Self {
        Self {
            instance_id: NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            window: None,
            stages: None,
            obs: None,
            on_key: None,
            on_focus: None,
        }
    }
}

impl HostObservability {
    pub fn new(obs: WindowObservability, window: Option<&str>) -> Self {
        Self::new_with_hook(obs, window, || {})
    }

    pub fn new_with_hook(
        obs: WindowObservability,
        window: Option<&str>,
        on_stages_active: impl FnOnce(),
    ) -> Self {
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        let win: Option<Rc<str>> = window.map(Rc::from);
        if obs.on_frame_stage.is_some() || obs.on_frame_observation.is_some() {
            on_stages_active();
        }
        let stages = obs.on_frame_stage.map(|reg| StageSlot {
            gate: reg.gate,
            hook: Rc::new(RefCell::new(Some(reg.hook))),
        });
        let obs_slot = obs
            .on_frame_observation
            .map(|reg| ObservationSlot::with_instance(instance_id, reg));
        let on_key = obs.on_window_key.map(|hook| (hook, win.clone()));
        let on_focus = obs.on_window_focus.map(|hook| (hook, win.clone()));
        Self {
            instance_id,
            window: win,
            stages,
            obs: obs_slot,
            on_key,
            on_focus,
        }
    }

    pub fn wants_stages(&self) -> bool {
        self.stages.is_some() || self.obs.is_some()
    }

    pub fn observation_slot(&self) -> Option<ObservationSlot> {
        self.obs.clone()
    }

    /// Samples gate(s) once at redraw entry, latches encoded demand into `reports`, opens the
    /// thread-local stage scope for `reports.next_seq()`, and enters `FrameStage::Redraw`.
    #[inline]
    pub fn enter_frame(
        &self,
        reports: &mut crate::timing::encoded::FrameReports,
    ) -> FrameStageScope {
        let want_stage = self.stages.as_ref().is_some_and(StageSlot::is_enabled);
        let obs_state = self.obs.as_ref().map(|slot| slot.gate.state());
        let want_obs = obs_state.is_some_and(|(enabled, _)| enabled);
        let saved_attempt = reports.begin_attempt(obs_state);
        let scope = self.scope_stages_with(reports.next_seq(), want_stage, want_obs);
        let redraw = StageGuard::enter(FrameStage::Redraw);
        FrameStageScope {
            redraw,
            scope: Some(scope),
            saved_attempt,
        }
    }

    /// Activates enabled stage/observation hooks on the current thread for `seq`.
    /// Masks any active outer sink when disabled so inner windows never leak events.
    #[inline]
    pub fn scope_stages(&self, seq: Option<u64>) -> StageScopeGuard {
        let want_stage = self.stages.as_ref().is_some_and(StageSlot::is_enabled);
        let want_obs = self.obs.as_ref().is_some_and(|slot| slot.gate.enabled());
        self.scope_stages_with(seq, want_stage, want_obs)
    }

    #[inline]
    fn scope_stages_with(
        &self,
        seq: Option<u64>,
        want_stage: bool,
        want_obs: bool,
    ) -> StageScopeGuard {
        if !want_stage && !want_obs && !ACTIVE.get() {
            return StageScopeGuard(None);
        }
        self.scope_stages_slow(seq, want_stage, want_obs)
    }

    #[cold]
    #[inline(never)]
    fn scope_stages_slow(
        &self,
        seq: Option<u64>,
        want_stage: bool,
        want_obs: bool,
    ) -> StageScopeGuard {
        let prev = SINK.with_borrow_mut(Option::take);
        ACTIVE.set(false);
        match prev {
            Some(mut outer) if outer.instance_id == self.instance_id => {
                if outer.seq.is_none() && seq.is_some() {
                    let (stage_hook, stage_slot, return_stage_to_prev) = borrow_or_lend(
                        want_stage,
                        &mut outer.stage_hook,
                        self.stages.as_ref().map(|s| &s.hook),
                    );
                    let (obs_hook, obs_slot, return_obs_to_prev) = borrow_or_lend(
                        want_obs,
                        &mut outer.obs_hook,
                        self.obs.as_ref().map(|s| &s.hook),
                    );
                    self.install_if_any(stage_hook, obs_hook, seq);
                    return StageScopeGuard(Some(StageScopeInner {
                        stage_slot,
                        obs_slot,
                        return_stage_to_prev,
                        return_obs_to_prev,
                        prev: Some(outer),
                    }));
                }
                if outer.seq.is_some() && !outer.interrupted {
                    outer = notify_interrupted(outer);
                }
                StageScopeGuard(Some(StageScopeInner::suspend(outer)))
            }
            Some(mut outer) => {
                if outer.seq.is_some() && !outer.interrupted {
                    outer = notify_interrupted(outer);
                }
                let (stage_hook, stage_slot) =
                    take_slot(want_stage, self.stages.as_ref().map(|s| &s.hook));
                let (obs_hook, obs_slot) = take_slot(want_obs, self.obs.as_ref().map(|s| &s.hook));
                self.install_if_any(stage_hook, obs_hook, seq);
                StageScopeGuard(Some(StageScopeInner {
                    stage_slot,
                    obs_slot,
                    return_stage_to_prev: false,
                    return_obs_to_prev: false,
                    prev: Some(outer),
                }))
            }
            None => {
                let (stage_hook, stage_slot) =
                    take_slot(want_stage, self.stages.as_ref().map(|s| &s.hook));
                let (obs_hook, obs_slot) = take_slot(want_obs, self.obs.as_ref().map(|s| &s.hook));
                if !self.install_if_any(stage_hook, obs_hook, seq) {
                    return StageScopeGuard(None);
                }
                StageScopeGuard(Some(StageScopeInner {
                    stage_slot,
                    obs_slot,
                    return_stage_to_prev: false,
                    return_obs_to_prev: false,
                    prev: None,
                }))
            }
        }
    }

    fn install_if_any(
        &self,
        stage_hook: Option<OnFrameStage>,
        obs_hook: Option<OnFrameObservation>,
        seq: Option<u64>,
    ) -> bool {
        if stage_hook.is_none() && obs_hook.is_none() {
            return false;
        }
        SINK.with_borrow_mut(|cur| {
            *cur = Some(ActiveSink {
                instance_id: self.instance_id,
                stage_hook,
                obs_hook,
                window: self.window.clone(),
                seq,
                interrupted: false,
            });
        });
        ACTIVE.set(true);
        true
    }

    #[inline]
    pub fn report_key(
        &mut self,
        pressed: bool,
        repeat: bool,
        has_focus: bool,
        input_time: Option<Instant>,
    ) {
        let Some((hook, window)) = &mut self.on_key else {
            return;
        };
        let event = WindowKeyEvent {
            at: rune_core::time::now(),
            input_time,
            window: window.clone(),
            pressed,
            repeat,
            has_focus,
        };
        hook(&event);
    }

    #[inline]
    pub fn report_focus(&mut self, focused: bool) {
        let Some((hook, window)) = &mut self.on_focus else {
            return;
        };
        let event = WindowFocusEvent {
            at: rune_core::time::now(),
            window: window.clone(),
            focused,
        };
        hook(&event);
    }
}

/// Temporarily masks any active outer thread-local stage sink (notifying `Interrupted` once if
/// an outer redraw was open) so secondary runtimes such as overlays, keycaps, or embedded layers
/// never leak stages into an outer window. Costs one TLS `bool` load when inactive.
#[inline]
pub fn mask_outer_scope() -> StageScopeGuard {
    if !ACTIVE.get() {
        return StageScopeGuard(None);
    }
    mask_outer_scope_slow()
}

#[cold]
#[inline(never)]
fn mask_outer_scope_slow() -> StageScopeGuard {
    let Some(mut outer) = SINK.with_borrow_mut(Option::take) else {
        ACTIVE.set(false);
        return StageScopeGuard(None);
    };
    ACTIVE.set(false);
    if outer.seq.is_some() && !outer.interrupted {
        outer = notify_interrupted(outer);
    }
    StageScopeGuard(Some(StageScopeInner::suspend(outer)))
}

type HookSlot<T> = Rc<RefCell<Option<T>>>;

fn take_slot<T>(want: bool, slot: Option<&HookSlot<T>>) -> (Option<T>, Option<HookSlot<T>>) {
    if !want {
        return (None, None);
    }
    let Some(slot) = slot else {
        return (None, None);
    };
    let hook = slot.borrow_mut().take();
    let ret = hook.is_some().then(|| slot.clone());
    (hook, ret)
}

fn borrow_or_lend<T>(
    want: bool,
    outer: &mut Option<T>,
    slot: Option<&HookSlot<T>>,
) -> (Option<T>, Option<HookSlot<T>>, bool) {
    if !want {
        return (None, None, false);
    }
    if let Some(h) = outer.take() {
        return (Some(h), None, true);
    }
    let (h, ret) = take_slot(true, slot);
    (h, ret, false)
}

fn notify_interrupted(mut outer: ActiveSink) -> ActiveSink {
    outer.interrupted = true;
    if outer.obs_hook.is_none() {
        return outer;
    }
    let mut guard = RestoreSink(Some(outer));
    if let Some(sink) = guard.0.as_mut()
        && let Some(obs) = sink.obs_hook.as_mut()
    {
        obs(FrameObservation::Interrupted);
    }
    guard
        .0
        .take()
        .unwrap_or_else(|| unreachable!("RestoreSink always holds outer"))
}

struct StageScopeInner {
    stage_slot: Option<Rc<RefCell<Option<OnFrameStage>>>>,
    obs_slot: Option<Rc<RefCell<Option<OnFrameObservation>>>>,
    return_stage_to_prev: bool,
    return_obs_to_prev: bool,
    prev: Option<ActiveSink>,
}

impl StageScopeInner {
    fn suspend(outer: ActiveSink) -> Self {
        Self {
            stage_slot: None,
            obs_slot: None,
            return_stage_to_prev: false,
            return_obs_to_prev: false,
            prev: Some(outer),
        }
    }
}

/// RAII guard restoring the thread-local stage hook and returning borrowed hooks even on panic.
#[must_use]
pub struct StageScopeGuard(Option<StageScopeInner>);

impl Drop for StageScopeGuard {
    fn drop(&mut self) {
        let Some(mut inner) = self.0.take() else {
            return;
        };
        let current = SINK.with_borrow_mut(Option::take);
        if let Some(mut sink) = current {
            if inner.return_stage_to_prev
                && let Some(prev) = inner.prev.as_mut()
            {
                prev.stage_hook = sink.stage_hook.take();
            } else if let Some(slot) = inner.stage_slot.take()
                && let Some(hook) = sink.stage_hook.take()
            {
                *slot.borrow_mut() = Some(hook);
            }
            if inner.return_obs_to_prev
                && let Some(prev) = inner.prev.as_mut()
            {
                prev.obs_hook = sink.obs_hook.take();
            } else if let Some(slot) = inner.obs_slot.take()
                && let Some(hook) = sink.obs_hook.take()
            {
                *slot.borrow_mut() = Some(hook);
            }
        }
        let has_prev = inner.prev.is_some();
        SINK.with_borrow_mut(|cur| *cur = inner.prev);
        ACTIVE.set(has_prev);
    }
}

/// Combined per-frame RAII guard owning `FrameStage::Redraw` and the host's [`StageScopeGuard`].
/// Field declaration order ensures `redraw` closes (`Redraw::End`) before `scope` drops.
#[derive(Default)]
pub struct FrameStageScope {
    redraw: StageGuard,
    scope: Option<StageScopeGuard>,
    saved_attempt: SavedAttempt,
}

impl FrameStageScope {
    #[inline]
    pub fn end(&mut self) {
        self.redraw.end();
        self.scope.take();
    }

    #[inline]
    pub fn saved_attempt(&self) -> SavedAttempt {
        self.saved_attempt
    }
}

#[inline(always)]
pub fn active() -> bool {
    ACTIVE.get()
}

#[inline(always)]
pub fn emit(stage: FrameStage, boundary: StageBoundary) {
    if !ACTIVE.get() {
        return;
    }
    emit_slow(stage, boundary);
}

#[cold]
#[inline(never)]
fn emit_slow(stage: FrameStage, boundary: StageBoundary) {
    let Some(sink) = SINK.with_borrow_mut(Option::take) else {
        return;
    };
    ACTIVE.set(false);
    let event = FrameStageEvent {
        at: rune_core::time::now(),
        stage,
        boundary,
        window: sink.window.clone(),
        seq: sink.seq,
    };
    let mut restore = RestoreSink(Some(sink));
    if let Some(sink) = restore.0.as_mut() {
        if let Some(hook) = sink.stage_hook.as_mut() {
            hook(&event);
        }
        if let Some(obs) = sink.obs_hook.as_mut() {
            obs(FrameObservation::Stage(&event));
        }
    }
}

/// RAII stage boundary guard emitting `Begin` on creation and `End` on `end()` or drop.
#[derive(Default)]
pub struct StageGuard(Option<FrameStage>);

impl StageGuard {
    #[inline(always)]
    pub fn enter(stage: FrameStage) -> Self {
        if !ACTIVE.get() {
            return Self(None);
        }
        emit_slow(stage, StageBoundary::Begin);
        Self(Some(stage))
    }

    #[inline(always)]
    pub fn end(&mut self) {
        if let Some(stage) = self.0.take() {
            emit_slow(stage, StageBoundary::End);
        }
    }
}

impl Drop for StageGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(stage) = self.0.take() {
            emit_slow(stage, StageBoundary::End);
        }
    }
}
