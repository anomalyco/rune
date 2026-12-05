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

use crate::frame::encoded::FrameEncoded;
use crate::time::Instant;

pub(crate) type OnFrameStage = Box<dyn FnMut(&FrameStageEvent)>;
pub(crate) type OnFrameObservation = Box<dyn FnMut(FrameObservation<'_>)>;
pub(crate) type OnWindowKey = Box<dyn FnMut(&WindowKeyEvent)>;
pub(crate) type OnWindowFocus = Box<dyn FnMut(&WindowFocusEvent)>;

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
    pub fn new(enabled: bool) -> Self {
        Self { state: Arc::new(AtomicU64::new(u64::from(enabled))) }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut cur = self.state.load(Ordering::Relaxed);
        loop {
            if ((cur & 1) != 0) == enabled {
                return;
            }
            let next = ((cur >> 1).wrapping_add(1) << 1) | u64::from(enabled);
            match self.state.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        (self.state.load(Ordering::Relaxed) & 1) != 0
    }

    /// Returns `(enabled, epoch)` in one relaxed atomic load.
    #[inline]
    pub(crate) fn state(&self) -> (bool, u64) {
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
    Begin,
    End,
}

/// One CPU wall-time stage of a window frame, nested runtime pass, or text subsystem boundary.
///
/// Stages nest naturally in real time (e.g. `Text` inside `Layout` inside `Commit` inside
/// `Runtime`, `SystemFontFallback` inside `Text`, `GlyphAtlas` inside `Paint` or `Encode`).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStage {
    /// One redraw attempt on the UI thread; always closes before `on_frame_encoded`.
    Redraw,
    /// Display-link pacing query (`DisplayLink::next_frame` on macOS).
    DisplayLink,
    /// Swap-chain or drawable acquisition.
    Acquire,
    /// Stepping the runtime (queued input, `poll`, commits, layout, and paint).
    Runtime,
    /// Running the app's `view` function.
    View,
    /// Committing a rebuilt tree (inclusive of nested `View`/`Layout`/`Text`).
    Commit,
    /// Layout computation (inclusive of nested `Text` measurement).
    Layout,
    /// Text shaping and line breaking.
    Text,
    /// Glyph rasterization on atlas cache misses, dirty atlas row uploads, and atlas mask fills.
    GlyphAtlas,
    /// Painting the committed tree into draw instances.
    Paint,
    /// Applying committed layout, scroll, focus, and motion state.
    Apply,
    /// Uploading GPU frame resources before encoding.
    Upload,
    /// Encoding GPU draw commands (or painting on CPU-first windows).
    Encode,
    /// Submitting encoded commands to the GPU queue.
    Submit,
    /// Presenting the rendered frame (`queue.present`, CPU blit, or resize-sync commit).
    Present,
    /// Text setup and warming (`TextSystem` init, family switches, idle `Tx::prepare_text`).
    TextWarm,
    /// On-demand system font fallback lookup.
    SystemFontFallback,
}

/// One stage boundary event delivered to `on_frame_stage` / `on_frame_stage_when`.
#[derive(Clone, Debug)]
pub struct FrameStageEvent {
    at: Instant,
    stage: FrameStage,
    boundary: StageBoundary,
    window: Option<Rc<str>>,
    seq: Option<u64>,
}

impl FrameStageEvent {
    pub fn at(&self) -> Instant { self.at }
    pub fn stage(&self) -> FrameStage { self.stage }
    pub fn boundary(&self) -> StageBoundary { self.boundary }
    pub fn window(&self) -> Option<&str> { self.window.as_deref() }
    pub fn seq(&self) -> Option<u64> { self.seq }
}

/// Metadata for a native key event received by a window before Rune routes it.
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
    pub fn at(&self) -> Instant { self.at }
    pub fn input_time(&self) -> Option<Instant> { self.input_time }
    pub fn window(&self) -> Option<&str> { self.window.as_deref() }
    pub fn pressed(&self) -> bool { self.pressed }
    pub fn repeat(&self) -> bool { self.repeat }
    pub fn has_focus(&self) -> bool { self.has_focus }
}

/// A native window focus change, as `App::on_window_focus` reports it.
#[derive(Clone, Debug)]
pub struct WindowFocusEvent {
    at: Instant,
    window: Option<Rc<str>>,
    focused: bool,
}

impl WindowFocusEvent {
    pub fn at(&self) -> Instant { self.at }
    pub fn window(&self) -> Option<&str> { self.window.as_deref() }
    pub fn focused(&self) -> bool { self.focused }
}

pub(crate) struct StageRegistration {
    pub(crate) gate: Option<FrameGate>,
    pub(crate) hook: OnFrameStage,
}

pub(crate) struct ObservationRegistration {
    pub(crate) gate: FrameGate,
    pub(crate) hook: OnFrameObservation,
}

#[derive(Default)]
pub(crate) struct WindowObservability {
    pub(crate) on_frame_stage: Option<StageRegistration>,
    pub(crate) on_frame_observation: Option<ObservationRegistration>,
    pub(crate) on_window_key: Option<OnWindowKey>,
    pub(crate) on_window_focus: Option<OnWindowFocus>,
}

impl WindowObservability {
    pub(crate) fn take(&mut self) -> Self {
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
pub(crate) struct ObservationSlot {
    instance_id: u64,
    gate: FrameGate,
    hook: Rc<RefCell<Option<OnFrameObservation>>>,
}

impl ObservationSlot {
    pub(crate) fn new(reg: ObservationRegistration) -> Self {
        Self::with_instance(NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed), reg)
    }

    fn with_instance(instance_id: u64, reg: ObservationRegistration) -> Self {
        Self { instance_id, gate: reg.gate, hook: Rc::new(RefCell::new(Some(reg.hook))) }
    }

    #[inline]
    pub(crate) fn gate(&self) -> &FrameGate {
        &self.gate
    }

    /// Delivers `FrameObservation::Encoded(frame)` outside any `RefCell` borrow, restoring the
    /// callback even on panic. Also handles synchronous redraws nested inside a same-window
    /// `seq == None` scope where the closure is temporarily held in TLS `SINK`.
    pub(crate) fn deliver_encoded(&self, frame: &FrameEncoded) {
        let hook = self.hook.borrow_mut().take();
        if let Some(hook) = hook {
            struct Restore<'a>(&'a RefCell<Option<OnFrameObservation>>, Option<OnFrameObservation>);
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
        // Fallback for synchronous redraws nested inside this window's own `seq == None` turn:
        // the outer `ActiveSink` in TLS `SINK` currently holds our `obs_hook`.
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
pub(crate) struct HostObservability {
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
    pub(crate) fn new(obs: WindowObservability, window: Option<&str>) -> Self {
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        let win: Option<Rc<str>> = window.map(Rc::from);
        if obs.on_frame_stage.is_some() || obs.on_frame_observation.is_some() {
            crate::frame::profile::install_text_hook();
        }
        let stages = obs.on_frame_stage.map(|reg| StageSlot {
            gate: reg.gate,
            hook: Rc::new(RefCell::new(Some(reg.hook))),
        });
        let obs_slot = obs.on_frame_observation.map(|reg| ObservationSlot::with_instance(instance_id, reg));
        let on_key = obs.on_window_key.map(|hook| (hook, win.clone()));
        let on_focus = obs.on_window_focus.map(|hook| (hook, win.clone()));
        Self { instance_id, window: win, stages, obs: obs_slot, on_key, on_focus }
    }

    pub(crate) fn wants_stages(&self) -> bool {
        self.stages.is_some() || self.obs.is_some()
    }

    pub(crate) fn observation_slot(&self) -> Option<ObservationSlot> {
        self.obs.clone()
    }

    /// Samples gate(s) once at redraw entry, latches encoded demand into `reports`, opens the
    /// thread-local stage scope for `reports.next_seq()`, and enters `FrameStage::Redraw`.
    #[inline]
    pub(crate) fn enter_frame(&self, reports: &mut crate::frame::encoded::FrameReports) -> FrameStageScope {
        let want_stage = self.stages.as_ref().is_some_and(StageSlot::is_enabled);
        let obs_state = self.obs.as_ref().map(|slot| slot.gate.state());
        let want_obs = obs_state.is_some_and(|(enabled, _)| enabled);
        reports.begin_attempt(obs_state);
        let scope = self.scope_stages_with(reports.next_seq(), want_stage, want_obs);
        let redraw = StageGuard::enter(FrameStage::Redraw);
        FrameStageScope { redraw, scope: Some(scope) }
    }

    /// Activates enabled stage/observation hooks on the current thread for `seq`.
    /// Masks any active outer sink when disabled so inner windows never leak events.
    #[inline]
    pub(crate) fn scope_stages(&self, seq: Option<u64>) -> StageScopeGuard {
        let want_stage = self.stages.as_ref().is_some_and(StageSlot::is_enabled);
        let want_obs = self.obs.as_ref().is_some_and(|slot| slot.gate.enabled());
        self.scope_stages_with(seq, want_stage, want_obs)
    }

    #[inline]
    fn scope_stages_with(&self, seq: Option<u64>, want_stage: bool, want_obs: bool) -> StageScopeGuard {
        if !want_stage && !want_obs && !ACTIVE.get() {
            return StageScopeGuard(None);
        }
        self.scope_stages_slow(seq, want_stage, want_obs)
    }

    #[cold]
    #[inline(never)]
    fn scope_stages_slow(&self, seq: Option<u64>, want_stage: bool, want_obs: bool) -> StageScopeGuard {
        let prev = SINK.with_borrow_mut(Option::take);
        ACTIVE.set(false);

        match prev {
            Some(mut outer) if outer.instance_id == self.instance_id => {
                if outer.seq.is_none() && seq.is_some() {
                    let (stage_hook, stage_slot, return_stage_to_prev) =
                        borrow_or_lend(want_stage, &mut outer.stage_hook, self.stages.as_ref().map(|s| &s.hook));
                    let (obs_hook, obs_slot, return_obs_to_prev) =
                        borrow_or_lend(want_obs, &mut outer.obs_hook, self.obs.as_ref().map(|s| &s.hook));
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
                let (stage_hook, stage_slot) = take_slot(want_stage, self.stages.as_ref().map(|s| &s.hook));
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
                let (stage_hook, stage_slot) = take_slot(want_stage, self.stages.as_ref().map(|s| &s.hook));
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
    pub(crate) fn report_key(
        &mut self,
        pressed: bool,
        repeat: bool,
        has_focus: bool,
        input_time: Option<Instant>,
    ) {
        let Some((hook, window)) = &mut self.on_key else { return };
        let event = WindowKeyEvent {
            at: crate::time::now(),
            input_time,
            window: window.clone(),
            pressed,
            repeat,
            has_focus,
        };
        hook(&event);
    }

    #[inline]
    pub(crate) fn report_focus(&mut self, focused: bool) {
        let Some((hook, window)) = &mut self.on_focus else { return };
        let event = WindowFocusEvent { at: crate::time::now(), window: window.clone(), focused };
        hook(&event);
    }
}

fn take_slot<T>(want: bool, slot: Option<&Rc<RefCell<Option<T>>>>) -> (Option<T>, Option<Rc<RefCell<Option<T>>>>) {
    if !want {
        return (None, None);
    }
    let Some(slot) = slot else { return (None, None) };
    let hook = slot.borrow_mut().take();
    let ret = hook.is_some().then(|| slot.clone());
    (hook, ret)
}

fn borrow_or_lend<T>(
    want: bool,
    outer: &mut Option<T>,
    slot: Option<&Rc<RefCell<Option<T>>>>,
) -> (Option<T>, Option<Rc<RefCell<Option<T>>>>, bool) {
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
    guard.0.take().unwrap_or_else(|| unreachable!("RestoreSink always holds outer"))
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
pub(crate) struct StageScopeGuard(Option<StageScopeInner>);

impl Drop for StageScopeGuard {
    fn drop(&mut self) {
        let Some(mut inner) = self.0.take() else { return };
        let current = SINK.with_borrow_mut(Option::take);
        if let Some(mut sink) = current {
            if inner.return_stage_to_prev && let Some(prev) = inner.prev.as_mut() {
                prev.stage_hook = sink.stage_hook.take();
            } else if let Some(slot) = inner.stage_slot.take() && let Some(hook) = sink.stage_hook.take() {
                *slot.borrow_mut() = Some(hook);
            }
            if inner.return_obs_to_prev && let Some(prev) = inner.prev.as_mut() {
                prev.obs_hook = sink.obs_hook.take();
            } else if let Some(slot) = inner.obs_slot.take() && let Some(hook) = sink.obs_hook.take() {
                *slot.borrow_mut() = Some(hook);
            }
        }
        let has_prev = inner.prev.is_some();
        SINK.with_borrow_mut(|cur| *cur = inner.prev);
        ACTIVE.set(has_prev);
    }
}

/// Combined per-frame RAII guard owning `FrameStage::Redraw` and the host's [`StageScopeGuard`].
///
/// Field declaration order ensures `redraw` closes (`Redraw::End`) before `scope` drops.
#[derive(Default)]
pub(crate) struct FrameStageScope {
    redraw: StageGuard,
    scope: Option<StageScopeGuard>,
}

impl FrameStageScope {
    #[inline]
    pub(crate) fn end(&mut self) {
        self.redraw.end();
        self.scope.take();
    }
}

#[inline(always)]
pub(crate) fn active() -> bool { ACTIVE.get() }

#[inline(always)]
pub(crate) fn emit(stage: FrameStage, boundary: StageBoundary) {
    if !ACTIVE.get() {
        return;
    }
    emit_slow(stage, boundary);
}

#[inline(always)]
pub(crate) fn emit_phase(phase: crate::frame::profile::Phase, boundary: StageBoundary) {
    if !ACTIVE.get() {
        return;
    }
    let stage = match phase {
        crate::frame::profile::Phase::View => FrameStage::View,
        crate::frame::profile::Phase::Commit => FrameStage::Commit,
        crate::frame::profile::Phase::Layout => FrameStage::Layout,
        crate::frame::profile::Phase::Text => FrameStage::Text,
        crate::frame::profile::Phase::Paint => FrameStage::Paint,
        crate::frame::profile::Phase::Apply => FrameStage::Apply,
    };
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
        at: crate::time::now(),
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
pub(crate) struct StageGuard(Option<FrameStage>);

impl StageGuard {
    #[inline(always)]
    pub(crate) fn enter(stage: FrameStage) -> Self {
        if !ACTIVE.get() {
            return Self(None);
        }
        emit_slow(stage, StageBoundary::Begin);
        Self(Some(stage))
    }

    #[inline(always)]
    pub(crate) fn end(&mut self) {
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

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;