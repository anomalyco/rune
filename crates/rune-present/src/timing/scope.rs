//! Per-window thread-local stage scope stack and panic-safe observation delivery guards.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::timing::encoded::{FrameEncoded, SavedAttempt};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::stage::{
    FrameGate, FrameObservation, FrameStage, FrameStageEvent, ObservationRegistration,
    OnFrameObservation, OnFrameStage, OnWindowFocus, OnWindowKey, StageBoundary, WindowFocusEvent,
    WindowKeyEvent, WindowObservability,
};
use rune_core::time::Instant;

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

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

    pub(super) fn with_instance(instance_id: u64, reg: ObservationRegistration) -> Self {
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

    fn deliver(&self, event: FrameObservation<'_>) {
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
                hook(event);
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
                hook(event);
            }
        }
    }

    /// Delivers `FrameObservation::FastPaths(snapshot)` outside any `RefCell` borrow, restoring
    /// the callback even on panic.
    pub fn deliver_fast_paths(&self, snapshot: &FrameFastPaths) {
        self.deliver(FrameObservation::FastPaths(snapshot));
    }

    /// Delivers `FrameObservation::Encoded(frame)` outside any `RefCell` borrow, restoring the
    /// callback even on panic. Handles synchronous redraws nested inside a same-window
    /// `seq == None` scope where the closure is temporarily held in TLS `SINK`.
    pub fn deliver_encoded(&self, frame: &FrameEncoded) {
        self.deliver(FrameObservation::Encoded(frame));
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

struct HostObservabilityInner {
    instance_id: u64,
    window: Option<Rc<str>>,
    stages: Option<StageSlot>,
    obs: Option<ObservationSlot>,
    on_key: Option<OnWindowKey>,
    on_focus: Option<OnWindowFocus>,
}

/// Live per-window observability hooks owned by a window host.
///
/// Cold hooks live behind `Option<Box<_>>` so ordinary windows without observability hooks pay
/// only an 8-byte null-niche pointer and zero atomic ID fetches.
#[derive(Default)]
pub struct HostObservability(Option<Box<HostObservabilityInner>>);

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(core::mem::size_of::<HostObservability>() == 8);
    assert!(core::mem::size_of::<StageScopeGuard>() == 8);
};

impl HostObservability {
    pub fn new(obs: WindowObservability, window: Option<&str>) -> Self {
        Self::new_with_hook(obs, window, || {})
    }

    pub fn new_with_hook(
        obs: WindowObservability,
        window: Option<&str>,
        on_stages_active: impl FnOnce(),
    ) -> Self {
        if obs.on_frame_stage.is_none()
            && obs.on_frame_observation.is_none()
            && obs.on_window_key.is_none()
            && obs.on_window_focus.is_none()
        {
            return Self(None);
        }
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
        Self(Some(Box::new(HostObservabilityInner {
            instance_id,
            window: win,
            stages,
            obs: obs_slot,
            on_key: obs.on_window_key,
            on_focus: obs.on_window_focus,
        })))
    }

    pub fn wants_stages(&self) -> bool {
        self.0
            .as_deref()
            .is_some_and(|inner| inner.stages.is_some() || inner.obs.is_some())
    }

    pub fn observation_slot(&self) -> Option<ObservationSlot> {
        self.0.as_deref().and_then(|inner| inner.obs.clone())
    }

    /// Samples gate(s) once at redraw entry, latches encoded demand into `reports`, opens the
    /// thread-local stage scope for `reports.next_seq()`, and enters `FrameStage::Redraw`.
    #[inline]
    pub fn enter_frame(
        &self,
        reports: &mut crate::timing::encoded::FrameReports,
    ) -> FrameStageScope {
        let (want_stage, obs_state) = match self.0.as_deref() {
            Some(inner) => (
                inner.stages.as_ref().is_some_and(StageSlot::is_enabled),
                inner.obs.as_ref().map(|slot| slot.gate.state()),
            ),
            None => (false, None),
        };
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
        let (want_stage, want_obs) = match self.0.as_deref() {
            Some(inner) => (
                inner.stages.as_ref().is_some_and(StageSlot::is_enabled),
                inner.obs.as_ref().is_some_and(|slot| slot.gate.enabled()),
            ),
            None => (false, false),
        };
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
        let instance_id = self.0.as_deref().map_or(0, |inner| inner.instance_id);
        let stage_slot_ref = self
            .0
            .as_deref()
            .and_then(|inner| inner.stages.as_ref().map(|s| &s.hook));
        let obs_slot_ref = self
            .0
            .as_deref()
            .and_then(|inner| inner.obs.as_ref().map(|s| &s.hook));
        match prev {
            Some(mut outer) if outer.instance_id == instance_id => {
                if outer.seq.is_none() && seq.is_some() {
                    let (stage_hook, stage_slot, return_stage_to_prev) =
                        borrow_or_lend(want_stage, &mut outer.stage_hook, stage_slot_ref);
                    let (obs_hook, obs_slot, return_obs_to_prev) =
                        borrow_or_lend(want_obs, &mut outer.obs_hook, obs_slot_ref);
                    self.install_if_any(stage_hook, obs_hook, seq);
                    return StageScopeGuard(Some(Box::new(StageScopeInner {
                        stage_slot,
                        obs_slot,
                        return_stage_to_prev,
                        return_obs_to_prev,
                        prev: Some(outer),
                    })));
                }
                if outer.seq.is_some() && !outer.interrupted {
                    outer = notify_interrupted(outer);
                }
                StageScopeGuard(Some(Box::new(StageScopeInner::suspend(outer))))
            }
            Some(mut outer) => {
                if outer.seq.is_some() && !outer.interrupted {
                    outer = notify_interrupted(outer);
                }
                let (stage_hook, stage_slot) = take_slot(want_stage, stage_slot_ref);
                let (obs_hook, obs_slot) = take_slot(want_obs, obs_slot_ref);
                self.install_if_any(stage_hook, obs_hook, seq);
                StageScopeGuard(Some(Box::new(StageScopeInner {
                    stage_slot,
                    obs_slot,
                    return_stage_to_prev: false,
                    return_obs_to_prev: false,
                    prev: Some(outer),
                })))
            }
            None => {
                let (stage_hook, stage_slot) = take_slot(want_stage, stage_slot_ref);
                let (obs_hook, obs_slot) = take_slot(want_obs, obs_slot_ref);
                if !self.install_if_any(stage_hook, obs_hook, seq) {
                    return StageScopeGuard(None);
                }
                StageScopeGuard(Some(Box::new(StageScopeInner {
                    stage_slot,
                    obs_slot,
                    return_stage_to_prev: false,
                    return_obs_to_prev: false,
                    prev: None,
                })))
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
        let Some(inner) = self.0.as_deref() else {
            return false;
        };
        SINK.with_borrow_mut(|cur| {
            *cur = Some(ActiveSink {
                instance_id: inner.instance_id,
                stage_hook,
                obs_hook,
                window: inner.window.clone(),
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
        let Some(inner) = self.0.as_deref_mut() else {
            return;
        };
        let Some(hook) = inner.on_key.as_mut() else {
            return;
        };
        let event = WindowKeyEvent {
            at: rune_core::time::now(),
            input_time,
            window: inner.window.clone(),
            pressed,
            repeat,
            has_focus,
        };
        hook(&event);
    }

    #[inline]
    pub fn report_focus(&mut self, focused: bool) {
        let Some(inner) = self.0.as_deref_mut() else {
            return;
        };
        let Some(hook) = inner.on_focus.as_mut() else {
            return;
        };
        let event = WindowFocusEvent {
            at: rune_core::time::now(),
            window: inner.window.clone(),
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
    StageScopeGuard(Some(Box::new(StageScopeInner::suspend(outer))))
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
pub struct StageScopeGuard(Option<Box<StageScopeInner>>);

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
        let prev = inner.prev.take();
        let has_prev = prev.is_some();
        SINK.with_borrow_mut(|cur| *cur = prev);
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
