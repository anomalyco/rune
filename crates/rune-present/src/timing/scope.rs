//! Per-window thread-local stage scope stack and panic-safe observation delivery guards.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::timing::build::{
    FrameAcquireTiming, LayerTargetAllocEvent, ObserverSession, PipelineBuildEvent,
    PresentWorkerTiming, drain_background_events_for, drain_background_pipeline_builds_for,
    has_pending_background_events, has_pending_background_pipeline_builds, register_observer,
    unregister_observer,
};
use crate::timing::encoded::{CompletedPresentTime, FrameEncoded, FramePacingCode, SavedAttempt};
use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::gpu::{CompletedGpuTime, GpuMeta};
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
        register_observer(instance_id, reg.gate.downgrade());
        Self {
            instance_id,
            gate: reg.gate,
            hook: Rc::new(RefCell::new(Some(reg.hook))),
        }
    }

    #[inline]
    pub fn observer_id(&self) -> u64 {
        self.instance_id
    }

    #[inline]
    pub fn gate(&self) -> &FrameGate {
        &self.gate
    }

    fn deliver(&self, event: FrameObservation<'_>) {
        self.deliver_with(event, false);
    }

    fn deliver_with(&self, event: FrameObservation<'_>, allow_active_frame: bool) {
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
            cur.take_if(|s| {
                s.instance_id == self.instance_id
                    && (allow_active_frame || s.seq.is_none())
                    && s.obs_hook.is_some()
            })
        });
        if let Some(sink) = outer {
            ACTIVE.set(false);
            OBS_ACTIVE.set(false);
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

    /// Delivers `FrameObservation::GpuTime(completed)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gpu_time(&self, completed: CompletedGpuTime) {
        self.deliver_with(FrameObservation::GpuTime(completed), true);
    }

    /// Delivers `FrameObservation::GpuMeta(meta)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gpu_meta(&self, meta: &GpuMeta) {
        self.deliver_with(FrameObservation::GpuMeta(meta), true);
    }

    /// Delivers `FrameObservation::PresentedTime(completed)` outside any `RefCell` borrow,
    /// including when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_presented_time(&self, completed: CompletedPresentTime) {
        self.deliver_with(FrameObservation::PresentedTime(completed), true);
    }

    /// Delivers `FrameObservation::GateSkip(code)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_gate_skip(&self, code: FramePacingCode) {
        self.deliver_with(FrameObservation::GateSkip(code), true);
    }

    /// Delivers `FrameObservation::PipelineBuilt(event)` outside any `RefCell` borrow, including
    /// when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_pipeline_built(&self, event: &PipelineBuildEvent) {
        self.deliver_with(FrameObservation::PipelineBuilt(event), true);
    }

    /// Delivers `FrameObservation::LayerTargetAllocated(event)` outside any `RefCell` borrow,
    /// including when invoked while this window's own `FrameStageScope` is open.
    pub fn deliver_layer_target_allocated(&self, event: &LayerTargetAllocEvent) {
        self.deliver_with(FrameObservation::LayerTargetAllocated(event), true);
    }

    /// Delivers `FrameObservation::Acquire(event)` outside any `RefCell` borrow.
    pub fn deliver_frame_acquire(&self, event: &FrameAcquireTiming) {
        self.deliver_with(FrameObservation::Acquire(event), true);
    }

    /// Delivers `FrameObservation::PresentWorker(event)` outside any `RefCell` borrow.
    pub fn deliver_present_worker(&self, event: &PresentWorkerTiming) {
        self.deliver_with(FrameObservation::PresentWorker(event), true);
    }

    /// Drains any pending off-UI-thread `PipelineBuildEvent`s belonging to this observer's active
    /// `(observer_id, epoch)` session and delivers them when this window's gate is enabled.
    pub fn drain_background_pipeline_builds(&self) {
        let (enabled, epoch) = self.gate.state();
        if !enabled || !has_pending_background_pipeline_builds() {
            return;
        }
        let session = ObserverSession {
            observer_id: self.instance_id,
            epoch,
        };
        drain_background_pipeline_builds_for(session, |ev| {
            self.deliver_pipeline_built(&ev);
        });
    }
}

struct ActiveSink {
    instance_id: u64,
    obs_epoch: Option<u64>,
    stage_hook: Option<OnFrameStage>,
    obs_hook: Option<OnFrameObservation>,
    window: Option<Rc<str>>,
    seq: Option<u64>,
    interrupted: bool,
}

rune_core::tls::thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static OBS_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static SINK: RefCell<Option<ActiveSink>> = const { RefCell::new(None) };
}

struct RestoreSink(Option<ActiveSink>);

impl Drop for RestoreSink {
    fn drop(&mut self) {
        if let Some(sink) = self.0.take() {
            let has_obs = sink.obs_hook.is_some();
            SINK.with_borrow_mut(|slot| *slot = Some(sink));
            ACTIVE.set(true);
            OBS_ACTIVE.set(has_obs);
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

impl Drop for HostObservabilityInner {
    fn drop(&mut self) {
        if self.obs.is_some() {
            unregister_observer(self.instance_id);
        }
    }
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
    // Inline `StageScopeInner` avoids boxing unnested scopes; only nested `prev` is boxed.
    assert!(core::mem::size_of::<StageScopeGuard>() == 32);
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
        let stages_active = obs.on_frame_stage.is_some() || obs.on_frame_observation.is_some();
        if !stages_active && obs.on_window_key.is_none() && obs.on_window_focus.is_none() {
            return Self(None);
        }
        let instance_id = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        if stages_active {
            on_stages_active();
        }
        Self(Some(Box::new(HostObservabilityInner {
            instance_id,
            window: window.map(Rc::from),
            stages: obs.on_frame_stage.map(|reg| StageSlot {
                gate: reg.gate,
                hook: Rc::new(RefCell::new(Some(reg.hook))),
            }),
            obs: obs
                .on_frame_observation
                .map(|reg| ObservationSlot::with_instance(instance_id, reg)),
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

    /// Monotonic observer ID for this host when `on_frame_observation_when` is registered.
    #[inline]
    pub fn observer_id(&self) -> Option<u64> {
        self.0
            .as_deref()
            .filter(|inner| inner.obs.is_some())
            .map(|inner| inner.instance_id)
    }

    /// Samples gate(s) once at redraw entry, latches encoded demand into `reports`, opens the
    /// thread-local stage scope for `reports.next_seq()`, and enters `FrameStage::Redraw`.
    #[inline]
    pub fn enter_frame(
        &self,
        reports: &mut crate::timing::encoded::FrameReports,
    ) -> FrameStageScope {
        let want_stage = self.want_stage();
        let obs_state = self.obs_slot().map(|slot| slot.gate.state());
        let obs_epoch = obs_state.and_then(|(enabled, epoch)| enabled.then_some(epoch));
        let saved_attempt = reports.begin_attempt(obs_state);
        let scope = self.scope_stages_with(reports.next_seq(), want_stage, obs_epoch);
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
        let want_stage = self.want_stage();
        let obs_epoch = self.obs_slot().and_then(|slot| {
            let (enabled, epoch) = slot.gate.state();
            enabled.then_some(epoch)
        });
        self.scope_stages_with(seq, want_stage, obs_epoch)
    }

    #[inline]
    fn want_stage(&self) -> bool {
        let stages = self.0.as_deref().and_then(|inner| inner.stages.as_ref());
        stages.is_some_and(StageSlot::is_enabled)
    }

    #[inline]
    fn obs_slot(&self) -> Option<&ObservationSlot> {
        self.0.as_deref().and_then(|inner| inner.obs.as_ref())
    }

    #[inline]
    fn scope_stages_with(
        &self,
        seq: Option<u64>,
        want_stage: bool,
        obs_epoch: Option<u64>,
    ) -> StageScopeGuard {
        if !want_stage && obs_epoch.is_none() && !ACTIVE.get() {
            return StageScopeGuard(None);
        }
        self.scope_stages_slow(seq, want_stage, obs_epoch)
    }

    #[cold]
    #[inline(never)]
    fn scope_stages_slow(
        &self,
        seq: Option<u64>,
        want_stage: bool,
        obs_epoch: Option<u64>,
    ) -> StageScopeGuard {
        let want_obs = obs_epoch.is_some();
        let prev = SINK.with_borrow_mut(Option::take);
        ACTIVE.set(false);
        OBS_ACTIVE.set(false);
        let instance_id = self.0.as_deref().map_or(0, |inner| inner.instance_id);
        let stage_slot_ref = self.0.as_deref().and_then(|inner| inner.stages.as_ref());
        let stage_slot_ref = stage_slot_ref.map(|s| &s.hook);
        let obs_slot_ref = self.obs_slot().map(|s| &s.hook);
        match prev {
            Some(mut outer) if outer.instance_id == instance_id => {
                if outer.seq.is_none() && seq.is_some() {
                    let (stage_hook, stage_slot, return_stage_to_prev) =
                        borrow_or_lend(want_stage, &mut outer.stage_hook, stage_slot_ref);
                    let (obs_hook, obs_slot, return_obs_to_prev) =
                        borrow_or_lend(want_obs, &mut outer.obs_hook, obs_slot_ref);
                    self.install_if_any(stage_hook, obs_hook, obs_epoch, seq);
                    return StageScopeGuard(Some(StageScopeInner {
                        stage_slot,
                        obs_slot,
                        return_stage_to_prev,
                        return_obs_to_prev,
                        prev: Some(Box::new(outer)),
                    }));
                }
                StageScopeGuard::lend(None, None, Some(notify_interrupted(outer)))
            }
            prev => {
                let prev = prev.map(notify_interrupted);
                let (stage_hook, stage_slot) = take_slot(want_stage, stage_slot_ref);
                let (obs_hook, obs_slot) = take_slot(want_obs, obs_slot_ref);
                if !self.install_if_any(stage_hook, obs_hook, obs_epoch, seq) && prev.is_none() {
                    return StageScopeGuard(None);
                }
                StageScopeGuard::lend(stage_slot, obs_slot, prev)
            }
        }
    }

    fn install_if_any(
        &self,
        stage_hook: Option<OnFrameStage>,
        obs_hook: Option<OnFrameObservation>,
        obs_epoch: Option<u64>,
        seq: Option<u64>,
    ) -> bool {
        let any = stage_hook.is_some() || obs_hook.is_some();
        let Some(inner) = self.0.as_deref().filter(|_| any) else {
            return false;
        };
        let has_obs = obs_hook.is_some();
        SINK.with_borrow_mut(|cur| {
            *cur = Some(ActiveSink {
                instance_id: inner.instance_id,
                obs_epoch: obs_epoch.filter(|_| has_obs),
                stage_hook,
                obs_hook,
                window: inner.window.clone(),
                seq,
                interrupted: false,
            })
        });
        ACTIVE.set(true);
        OBS_ACTIVE.set(has_obs);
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
        if let Some(inner) = self.0.as_deref_mut()
            && let Some(hook) = inner.on_key.as_mut()
        {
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
    }

    #[inline]
    pub fn report_focus(&mut self, focused: bool) {
        if let Some(inner) = self.0.as_deref_mut()
            && let Some(hook) = inner.on_focus.as_mut()
        {
            let (at, window) = (rune_core::time::now(), inner.window.clone());
            hook(&WindowFocusEvent {
                at,
                window,
                focused,
            });
        }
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
    let outer = SINK.with_borrow_mut(Option::take);
    ACTIVE.set(false);
    OBS_ACTIVE.set(false);
    match outer {
        Some(outer) => StageScopeGuard::lend(None, None, Some(notify_interrupted(outer))),
        None => StageScopeGuard(None),
    }
}

type HookSlot<T> = Rc<RefCell<Option<T>>>;

fn take_slot<T>(want: bool, slot: Option<&HookSlot<T>>) -> (Option<T>, Option<HookSlot<T>>) {
    let Some(slot) = slot.filter(|_| want) else {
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
    if want && let Some(h) = outer.take() {
        return (Some(h), None, true);
    }
    let (h, ret) = take_slot(want, slot);
    (h, ret, false)
}

/// Delivers `FrameObservation::Interrupted` once to an outer redraw (`seq` set) being masked.
fn notify_interrupted(mut outer: ActiveSink) -> ActiveSink {
    let first = outer.seq.is_some() && !std::mem::replace(&mut outer.interrupted, true);
    if !first || outer.obs_hook.is_none() {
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
    prev: Option<Box<ActiveSink>>,
}

/// RAII guard restoring the thread-local stage hook and returning borrowed hooks even on panic.
#[must_use]
pub struct StageScopeGuard(Option<StageScopeInner>);

impl StageScopeGuard {
    /// Guard returning lent `stage_slot`/`obs_slot` hooks to their owners and restoring `prev`.
    fn lend(
        stage_slot: Option<HookSlot<OnFrameStage>>,
        obs_slot: Option<HookSlot<OnFrameObservation>>,
        prev: Option<ActiveSink>,
    ) -> Self {
        Self(Some(StageScopeInner {
            stage_slot,
            obs_slot,
            return_stage_to_prev: false,
            return_obs_to_prev: false,
            prev: prev.map(Box::new),
        }))
    }
}

struct RestoreScopeOnExit {
    inner: StageScopeInner,
    sink: Option<ActiveSink>,
}

impl Drop for RestoreScopeOnExit {
    fn drop(&mut self) {
        if let Some(mut sink) = self.sink.take() {
            if self.inner.return_stage_to_prev
                && let Some(prev) = self.inner.prev.as_mut()
            {
                prev.stage_hook = sink.stage_hook.take();
            } else if let Some(slot) = self.inner.stage_slot.take()
                && let Some(hook) = sink.stage_hook.take()
            {
                *slot.borrow_mut() = Some(hook);
            }
            if self.inner.return_obs_to_prev
                && let Some(prev) = self.inner.prev.as_mut()
            {
                prev.obs_hook = sink.obs_hook.take();
            } else if let Some(slot) = self.inner.obs_slot.take()
                && let Some(hook) = sink.obs_hook.take()
            {
                *slot.borrow_mut() = Some(hook);
            }
        }
        let prev = self.inner.prev.take().map(|prev| *prev);
        let has_prev = prev.is_some();
        let has_obs = prev.as_ref().is_some_and(|s| s.obs_hook.is_some());
        SINK.with_borrow_mut(|cur| *cur = prev);
        ACTIVE.set(has_prev);
        OBS_ACTIVE.set(has_obs);
    }
}

impl Drop for StageScopeGuard {
    fn drop(&mut self) {
        let Some(inner) = self.0.take() else {
            return;
        };
        let current = SINK.with_borrow_mut(Option::take);
        ACTIVE.set(false);
        OBS_ACTIVE.set(false);
        let mut restore = RestoreScopeOnExit {
            inner,
            sink: current,
        };
        if !std::thread::panicking()
            && has_pending_background_events()
            && let Some(sink) = restore.sink.as_mut()
            && sink.seq.is_some()
            && let Some(epoch) = sink.obs_epoch
            && let Some(obs) = sink.obs_hook.as_mut()
        {
            drain_background_events_for(sink.instance_id, epoch, |ev| obs(ev));
        }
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

/// Returns `true` strictly when a gated `FrameObservation` consumer is active on this thread
/// (and `false` when disabled or when only a standalone `on_frame_stage` hook is installed).
#[inline(always)]
pub fn obs_active() -> bool {
    OBS_ACTIVE.get()
}

/// Returns the active UI-thread observer's monotonic ID when an observation scope is open on this
/// thread, or `None` after one TLS `bool` load when inactive.
#[inline(always)]
pub fn current_observer_id() -> Option<u64> {
    if !OBS_ACTIVE.get() {
        return None;
    }
    SINK.with_borrow(|s| s.as_ref().map(|sink| sink.instance_id))
}

/// Returns the active UI-thread observer's `(observer_id, epoch)` session when an observation
/// scope is open on this thread, or `None` after one TLS `bool` load when inactive.
#[inline(always)]
pub fn current_observer_session() -> Option<ObserverSession> {
    if !OBS_ACTIVE.get() {
        return None;
    }
    SINK.with_borrow(|s| {
        s.as_ref().and_then(|sink| {
            sink.obs_epoch.map(|epoch| ObserverSession {
                observer_id: sink.instance_id,
                epoch,
            })
        })
    })
}

/// Emits `FrameObservation::PipelineBuilt` to the active UI-thread observation sink when one
/// is open on this thread. Costs one TLS `bool` load when inactive.
#[inline(always)]
pub fn emit_pipeline_built(event: PipelineBuildEvent) {
    if OBS_ACTIVE.get() {
        emit_pipeline_built_slow(event);
    }
}

#[cold]
#[inline(never)]
fn emit_pipeline_built_slow(mut event: PipelineBuildEvent) {
    let Some(sink) = SINK.with_borrow_mut(Option::take) else {
        return;
    };
    ACTIVE.set(false);
    OBS_ACTIVE.set(false);
    if event.seq.is_none() && !event.warm_thread {
        event.seq = sink.seq;
    }
    let mut restore = RestoreSink(Some(sink));
    if let Some(sink) = restore.0.as_mut()
        && let Some(obs) = sink.obs_hook.as_mut()
    {
        obs(FrameObservation::PipelineBuilt(&event));
    }
}

/// Emits `FrameObservation::LayerTargetAllocated` to the active UI-thread observation sink
/// when one is open on this thread. Costs one TLS `bool` load when inactive.
#[inline(always)]
pub fn emit_layer_target_allocated(event: LayerTargetAllocEvent) {
    if OBS_ACTIVE.get() {
        emit_layer_target_allocated_slow(event);
    }
}

#[cold]
#[inline(never)]
fn emit_layer_target_allocated_slow(mut event: LayerTargetAllocEvent) {
    let Some(sink) = SINK.with_borrow_mut(Option::take) else {
        return;
    };
    ACTIVE.set(false);
    OBS_ACTIVE.set(false);
    if event.seq.is_none() {
        event.seq = sink.seq;
    }
    let mut restore = RestoreSink(Some(sink));
    if let Some(sink) = restore.0.as_mut()
        && let Some(obs) = sink.obs_hook.as_mut()
    {
        obs(FrameObservation::LayerTargetAllocated(&event));
    }
}

#[inline(always)]
pub fn emit(stage: FrameStage, boundary: StageBoundary) {
    if ACTIVE.get() {
        emit_slow(stage, boundary);
    }
}

#[cold]
#[inline(never)]
fn emit_slow(stage: FrameStage, boundary: StageBoundary) {
    let Some(sink) = SINK.with_borrow_mut(Option::take) else {
        return;
    };
    ACTIVE.set(false);
    OBS_ACTIVE.set(false);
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
        Self(ACTIVE.get().then(|| {
            emit_slow(stage, StageBoundary::Begin);
            stage
        }))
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
        self.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::stage::StageRegistration;

    type StageLog = Rc<RefCell<Vec<(FrameStage, StageBoundary, Option<u64>)>>>;

    fn make_obs(name: &str) -> (HostObservability, StageLog) {
        let log: StageLog = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&log);
        let obs = HostObservability::new(
            WindowObservability {
                on_frame_stage: Some(StageRegistration {
                    gate: None,
                    hook: Box::new(move |ev| {
                        sink.borrow_mut().push((ev.stage(), ev.boundary(), ev.seq()));
                    }),
                }),
                ..Default::default()
            },
            Some(name),
        );
        (obs, log)
    }

    #[test]
    fn stage_scope_guard_unnested_and_nested_restore_hooks() {
        let (obs_a, log_a) = make_obs("a");
        let (obs_b, log_b) = make_obs("b");

        let idle = HostObservability::default().scope_stages(None);
        assert!(idle.0.is_none());
        assert!(!active());
        drop(idle);

        // Unnested scope keeps `prev == None` (no boxed `ActiveSink`) and returns its hook on drop.
        {
            let guard = obs_a.scope_stages(Some(1));
            assert!(active());
            assert!(guard.0.as_ref().is_some_and(|inner| inner.prev.is_none()));
            let _stage = StageGuard::enter(FrameStage::Redraw);
        }
        assert!(!active());

        // Same-window (`None` -> `Some(2)`) and cross-window nesting restore outer sinks in order.
        {
            let outer = obs_a.scope_stages(None);
            assert!(outer.0.as_ref().is_some_and(|inner| inner.prev.is_none()));
            {
                let inner = obs_a.scope_stages(Some(2));
                assert!(inner.0.as_ref().is_some_and(|i| i.prev.is_some()));
                {
                    let cross = obs_b.scope_stages(Some(3));
                    assert!(cross.0.as_ref().is_some_and(|i| i.prev.is_some()));
                    let _s = StageGuard::enter(FrameStage::A11y);
                }
                let _s = StageGuard::enter(FrameStage::Redraw);
            }
            let _s = StageGuard::enter(FrameStage::A11y);
        }
        assert!(!active());
        assert!(!obs_active());

        assert_eq!(
            *log_a.borrow(),
            vec![
                (FrameStage::Redraw, StageBoundary::Begin, Some(1)),
                (FrameStage::Redraw, StageBoundary::End, Some(1)),
                (FrameStage::Redraw, StageBoundary::Begin, Some(2)),
                (FrameStage::Redraw, StageBoundary::End, Some(2)),
                (FrameStage::A11y, StageBoundary::Begin, None),
                (FrameStage::A11y, StageBoundary::End, None),
            ],
        );
        assert_eq!(
            *log_b.borrow(),
            vec![
                (FrameStage::A11y, StageBoundary::Begin, Some(3)),
                (FrameStage::A11y, StageBoundary::End, Some(3)),
            ],
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn stage_scope_guard_restores_outer_and_hooks_on_panic_unwind() {
        let (obs_a, log_a) = make_obs("a");
        let (obs_b, log_b) = make_obs("b");

        {
            let _outer = obs_a.scope_stages(None);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _same = obs_a.scope_stages(Some(7));
                let _cross = obs_b.scope_stages(Some(8));
                let _stage = StageGuard::enter(FrameStage::A11y);
                panic!("unwind inner scope");
            }));
            assert!(res.is_err());
            assert!(active());
            let _after = StageGuard::enter(FrameStage::Redraw);
        }
        assert!(!active());

        // Both hosts' hooks were returned cleanly and remain usable after unwind.
        {
            let _reuse_b = obs_b.scope_stages(Some(9));
            let _stage = StageGuard::enter(FrameStage::Redraw);
        }
        assert!(!active());

        assert_eq!(
            *log_a.borrow(),
            vec![
                (FrameStage::Redraw, StageBoundary::Begin, None),
                (FrameStage::Redraw, StageBoundary::End, None),
            ],
        );
        assert_eq!(
            *log_b.borrow(),
            vec![
                (FrameStage::A11y, StageBoundary::Begin, Some(8)),
                (FrameStage::A11y, StageBoundary::End, Some(8)),
                (FrameStage::Redraw, StageBoundary::Begin, Some(9)),
                (FrameStage::Redraw, StageBoundary::End, Some(9)),
            ],
        );
    }
}
