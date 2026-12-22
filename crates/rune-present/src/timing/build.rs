//! Pipeline compilation, offscreen layer-target allocation, and acquire/present-worker timing
//! records carried through [`super::stage::FrameObservation`].
//!
//! Zero GPU or windowing dependencies: pure data structures and bounded, session-tagged
//! cross-thread handoff shared between `rune`, `rune-render`, and `rune-perf-monitor` across
//! native and `wasm32` targets.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use rune_core::SmallBuf;
use rune_core::time::Instant;

use crate::timing::stage::{FrameGate, FrameObservation, WeakGate, any_gate_enabled};

/// Hard upper bound on queued off-UI-thread pipeline builds waiting to be drained by their
/// originating observed UI window. Prevents unbounded heap growth if a `FrameGate` stays enabled
/// while no UI window draws.
const MAX_PENDING_BACKGROUND_BUILDS: usize = 256;

/// Inline stack capacity for snapshotted observer states during a background-event drain.
/// Covers up to 8 simultaneously observed windows without allocating; larger counts spill to the
/// heap via [`SmallBuf`].
const INLINE_OBSERVERS: usize = 8;

/// Inline stack capacity for events extracted in a single per-session drain.
/// Covers typical steady-state frames without allocating; larger bursts spill to the heap via
/// [`SmallBuf`].
const INLINE_DRAIN: usize = 8;

// Lock policy: both `OBSERVERS` and `PENDING_BACKGROUND_*.items` are strictly leaf locks — never
// nest them, hold both queue mutexes, invoke user callbacks, or drop an upgraded `FrameGate`
// (`Arc<GateState>`, whose `Drop` calls `dec_active_gates` -> `clear_background_*`) while holding
// either mutex. `clear` and `purge_observer` always lock `items` unconditionally and bump
// `invalidation_gen` so `push` retries if an invalidation completed between its off-lock lookup
// and acquiring `items`.
static PENDING_BACKGROUND_BUILDS: BackgroundQueue<PipelineBuildEvent> = BackgroundQueue::new();
static PENDING_BACKGROUND_PRESENT_WORKERS: BackgroundQueue<PresentWorkerTiming> =
    BackgroundQueue::new();
static OBSERVER_REGISTER_GEN: AtomicU64 = AtomicU64::new(0);
static OBSERVERS: Mutex<Vec<(u64, u64, WeakGate)>> = Mutex::new(Vec::new());

/// Identifies the exact recording session `(observer_id, epoch)` that initiated a pipeline build.
///
/// Pairing the window's monotonic `observer_id` with the `FrameGate`'s toggle `epoch` prevents
/// both cross-window stealing and stale off-UI builds from leaking across a disable/re-enable
/// cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObserverSession {
    /// Monotonic `HostObservability` / `ObservationSlot` instance identifier.
    pub observer_id: u64,
    /// Monotonic `FrameGate` toggle epoch latched when the build started.
    pub epoch: u64,
}

/// One GPU render pipeline compilation recorded on a `DevicePipelineCache` miss, custom
/// element-shader build, or background `EffectWarm` compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineBuildEvent {
    /// Stable static pipeline key or label identifying what was compiled (for example `"uber"`,
    /// `"element shader"`, or `"layer gaussian"`).
    pub key: &'static str,
    /// Monotonic timestamp captured immediately when pipeline compilation finished on the
    /// compiling thread, preserving accurate timeline placement even when background-thread events
    /// are delivered later on the UI thread.
    pub completed_at: Instant,
    /// Wall-clock duration spent creating the pipeline on the compiling thread.
    pub duration: Duration,
    /// `true` when compiled off the UI thread (for example on `EffectWarm` or the custom
    /// element-shader background worker); `false` when compiled synchronously on the UI thread.
    pub warm_thread: bool,
    /// `true` when built from precompiled shader bytecode (`.dxbc` / `.metallib`) or a genuinely
    /// non-empty loaded pipeline cache blob rather than compiling WGSL from scratch.
    pub precompiled: bool,
    /// Active per-window frame sequence number when compiled inside a UI-thread frame, or `None`
    /// for out-of-frame and background-thread compiles.
    pub seq: Option<u64>,
}

/// One offscreen layer-target texture allocation or spare-pool reuse recorded during layer
/// preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerTargetAllocEvent {
    /// Allocated or reused texture dimensions `(width, height)` in physical pixels.
    pub size: (u32, u32),
    /// Stable static texture format label (for example `"Bgra8UnormSrgb"` or `"Rgba16Float"`).
    pub format: &'static str,
    /// Backing GPU texture size in bytes (`width * height * bytes_per_pixel`).
    pub bytes: u64,
    /// `true` when satisfied by reusing an existing texture from the spare pool; `false` when a
    /// fresh GPU texture was allocated on a pool miss.
    pub reused_pool: bool,
    /// Active per-window frame sequence number when recorded inside a frame, or `None` outside a
    /// frame scope.
    pub seq: Option<u64>,
}

/// One contiguous monotonic wall-clock span anchored by its completion instant, matching
/// [`PipelineBuildEvent::completed_at`] and [`PipelineBuildEvent::duration`].
///
/// Storing the completion instant alongside duration lets consumers place concurrent spans on
/// separate timeline tracks without treating overlapping work as additive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObservationSpan {
    /// Monotonic instant captured when the measured wait or work finished.
    pub completed_at: Instant,
    /// Wall-clock duration of the measured wait or work.
    pub duration: Duration,
}

/// UI-thread breakdown of one surface-acquisition wait, separating time spent waiting on a prior
/// off-thread `PresentWorker` job from time spent waiting on swapchain image acquisition.
///
/// Both sub-spans fall within the frame's `Acquire` work (or a pre-acquire reblend drain when
/// `image_wait` is `None`), so consumers must not add them on top of
/// [`super::stage::FrameStage::Acquire`]. Unmeasured or unexecuted waits stay `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameAcquireTiming {
    /// Per-window frame sequence number matching [`super::encoded::FrameEncoded::seq`] of the
    /// waiting frame.
    pub seq: u64,
    /// Sequence number of the prior off-thread frame waited on when `prev_worker_wait` is `Some`
    /// and that job originated from the same active observer session (same window and gate epoch).
    /// `None` when no prior worker job was waited on, when the prior job was unobserved, or when
    /// it belonged to a different page or session sharing the swapchain.
    pub waited_on_seq: Option<u64>,
    /// Time spent blocking on the previous off-thread `PresentWorker` job before acquiring, or
    /// `None` when no off-thread job was in flight.
    pub prev_worker_wait: Option<ObservationSpan>,
    /// Time spent acquiring a swapchain image (including any single outdated-surface reconfigure
    /// retry), or `None` when acquisition did not run (for example when the GPU was lost, the
    /// surface was missing or occluded, or only a pre-acquire reblend drained the worker).
    pub image_wait: Option<ObservationSpan>,
}

/// Asynchronously completed off-thread `PresentWorker` submit and present-call timings, tagged
/// with the originating frame's sequence number and scoped to its active [`ObserverSession`].
///
/// On offloaded Android Vulkan frames, UI-thread [`super::stage::FrameStage::Submit`] covers only
/// pre-submit preparation and worker enqueue (ending at [`super::encoded::FrameEncoded::at`]),
/// while [`Self::submit`] and [`Self::present`] report the worker-thread spans
/// (`[completed_at - duration, completed_at]`). Because this work runs off the UI thread and may
/// overlap the next frame's UI work or [`FrameAcquireTiming::prev_worker_wait`], consumers should
/// render these spans on a separate track rather than summing them into UI-thread stage totals.
/// Unmeasured phases stay `None`.
///
/// Correlate [`FrameObservation::Encoded`], [`FrameObservation::PresentWorker`],
/// [`FrameObservation::PresentedTime`], and [`FrameObservation::TouchPresented`] by `seq` to
/// reconstruct the full pipeline for frame `N`:
///
/// ```text
/// UI thread     : [Runtime][Upload][Encode][Submit (enqueue)]*
///                                                            ^ Encoded (at(), seq = N)
/// PresentWorker :                                            [submit][present]
///                                                                   ^        ^
///                                             PresentWorker (seq = N)        |
///                                               submit -------------+        +-- present
///                                               span = [completed_at - duration, completed_at]
/// GPU / display :                                                   [GPU -> compose -> scanout]
///                                                                                             ^
///                                                      PresentedTime / TouchPresented (seq = N)
/// ```
///
/// Because the worker job is enqueued before `at()` is stamped, `PresentWorker` submission can
/// begin or finish concurrently before `at()`. On steady-state Android frames, [`super::stage::FrameStage::Acquire`] (including any wait on
/// the prior worker job) runs between `Runtime` and `Upload` and is excluded from
/// [`super::encoded::FrameEncoded::encode_ms`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PresentWorkerTiming {
    /// Per-window frame sequence number matching [`super::encoded::FrameEncoded::seq`] of the
    /// frame that was submitted and presented on the worker thread.
    pub seq: u64,
    /// Worker-thread time spent finishing the command encoder and submitting it to the queue
    /// (`encoder.finish()` + `queue.submit()`), or `None` when unmeasured.
    pub submit: Option<ObservationSpan>,
    /// Worker-thread time spent inside the present call (`queue.present()`), or `None` when
    /// unmeasured. Measures the CPU present call rather than display scanout time.
    pub present: Option<ObservationSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueuedEvent<T> {
    session: ObserverSession,
    reg_id: u64,
    event: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObserverState {
    observer_id: u64,
    reg_id: u64,
    epoch: u64,
    enabled: bool,
}

enum ObserverSnapshot {
    NoneEnabled,
    Live {
        states: SmallBuf<ObserverState, INLINE_OBSERVERS>,
        register_gen: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionVerdict {
    Active,
    Stale,
    NewerThanSnapshot,
}

fn classify_session(
    states: &SmallBuf<ObserverState, INLINE_OBSERVERS>,
    session: ObserverSession,
    reg_id: u64,
) -> SessionVerdict {
    let Some(state) = states.iter().find(|s| s.observer_id == session.observer_id) else {
        return SessionVerdict::Stale;
    };
    // Superseded registration for the same `observer_id` (since `take_for` already verified
    // `OBSERVER_REGISTER_GEN == snapshot.register_gen`, `reg_id` cannot be newer).
    if reg_id != state.reg_id {
        return SessionVerdict::Stale;
    }
    if session.epoch > state.epoch {
        return SessionVerdict::NewerThanSnapshot;
    }
    if state.enabled && session.epoch == state.epoch {
        SessionVerdict::Active
    } else {
        SessionVerdict::Stale
    }
}

pub(super) fn register_observer(observer_id: u64, gate: WeakGate) {
    let (reg_id, replaced) = {
        let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut had_existing = false;
        observers.retain(|(id, _, g)| {
            if *id == observer_id { had_existing = true; false } else { g.is_alive() }
        });
        let reg_id = OBSERVER_REGISTER_GEN.load(Ordering::Relaxed).wrapping_add(1);
        observers.push((observer_id, reg_id, gate));
        OBSERVER_REGISTER_GEN.store(reg_id, Ordering::Release);
        (reg_id, had_existing)
    };
    if replaced {
        PENDING_BACKGROUND_BUILDS.purge_observer(observer_id, Some(reg_id));
        PENDING_BACKGROUND_PRESENT_WORKERS.purge_observer(observer_id, Some(reg_id));
    }
}

pub(super) fn unregister_observer(observer_id: u64) {
    {
        let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
        observers.retain(|(id, _, g)| *id != observer_id && g.is_alive());
    }
    PENDING_BACKGROUND_BUILDS.purge_observer(observer_id, None);
    PENDING_BACKGROUND_PRESENT_WORKERS.purge_observer(observer_id, None);
}

fn upgrade_observer_gate(observer_id: u64) -> Option<(u64, FrameGate)> {
    // Declared before locking `OBSERVERS` so `OBSERVERS` always drops before `FrameGate`.
    let mut found = None;
    let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    observers.retain(|(id, reg_id, gate)| {
        if *id == observer_id && found.is_none() {
            found = gate.upgrade().map(|strong| (*reg_id, strong));
            found.is_some()
        } else {
            gate.is_alive()
        }
    });
    drop(observers);
    found
}

fn snapshot_observer_states() -> ObserverSnapshot {
    if !any_gate_enabled() {
        return ObserverSnapshot::NoneEnabled;
    }
    // Declared before locking `OBSERVERS` so any final `Arc<GateState>` drop runs outside locks.
    let mut upgraded: SmallBuf<(u64, u64, FrameGate), INLINE_OBSERVERS> = SmallBuf::new();
    let register_gen = {
        let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
        let reg_gen = OBSERVER_REGISTER_GEN.load(Ordering::Relaxed);
        observers.retain(|(id, reg_id, gate)| {
            if let Some(strong) = gate.upgrade() { upgraded.push((*id, *reg_id, strong)); true }
            else { false }
        });
        reg_gen
    };
    let mut states = SmallBuf::new();
    for (observer_id, reg_id, gate) in upgraded {
        let (enabled, epoch) = gate.state_acquire();
        states.push(ObserverState { observer_id, reg_id, epoch, enabled });
    }
    ObserverSnapshot::Live { states, register_gen }
}

/// Resolves the active [`ObserverSession`] for a background pipeline build.
///
/// - Untagged builds (`None` or `Some(0)`) always return `None` and are dropped rather than
///   risking misattribution to an unrelated active observer.
/// - Fast path: returns `None` after a single relaxed atomic load when no `FrameGate` is enabled.
/// - Matches strictly `observer_id` (never stealing another window's session).
pub fn active_observer_session(preferred_observer_id: Option<u64>) -> Option<ObserverSession> {
    let id = preferred_observer_id.filter(|&id| id != 0)?;
    if !any_gate_enabled() {
        return None;
    }
    let (_, gate) = upgrade_observer_gate(id)?;
    let (enabled, epoch) = gate.state_acquire();
    enabled.then_some(ObserverSession {
        observer_id: id,
        epoch,
    })
}

/// Returns `true` strictly while `session`'s originating observer is still alive, enabled, and on
/// the exact same `FrameGate` toggle epoch (`epoch`).
pub fn is_observer_session_active(session: ObserverSession) -> bool {
    if !any_gate_enabled() {
        return false;
    }
    let Some((_, gate)) = upgrade_observer_gate(session.observer_id) else {
        return false;
    };
    gate.state_acquire() == (true, session.epoch)
}

struct BackgroundQueue<T> {
    count: AtomicUsize,
    /// Monotonic counter incremented under `items` on every `clear` and `purge_observer` call
    /// (even when empty) and on `NoneEnabled` prunes so `push` can validate `session` outside
    /// `items` and retry if an invalidation raced before `items` was locked.
    invalidation_gen: AtomicU64,
    items: Mutex<VecDeque<QueuedEvent<T>>>,
}

impl<T> BackgroundQueue<T> {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            invalidation_gen: AtomicU64::new(0),
            items: Mutex::new(VecDeque::new()),
        }
    }

    #[inline(always)]
    fn has_queued(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    /// Removes queued entries for `observer_id` strictly older than `min_keep_reg_id`, or all
    /// entries for `observer_id` when `min_keep_reg_id` is `None`.
    fn purge_observer(&self, observer_id: u64, min_keep_reg_id: Option<u64>) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_empty() {
            guard.retain(|entry| {
                entry.session.observer_id != observer_id
                    || min_keep_reg_id.is_some_and(|min_reg| entry.reg_id >= min_reg)
            });
            self.count.store(guard.len(), Ordering::Release);
        }
        self.invalidation_gen.fetch_add(1, Ordering::Release);
    }

    fn push(&self, session: ObserverSession, mut event: T) {
        if !any_gate_enabled() { return; }
        let mut initial_reg_id = None;
        loop {
            let inv_gen = self.invalidation_gen.load(Ordering::Acquire);
            // Bound before locking `items` so `items` always drops strictly before `gate`
            // (`Arc<GateState>`), preventing `GateState::drop` -> `clear_background_*` while held.
            let Some((reg_id, gate)) = upgrade_observer_gate(session.observer_id) else { return; };
            if reg_id != *initial_reg_id.get_or_insert(reg_id)
                || gate.state_acquire() != (true, session.epoch)
            {
                return;
            }
            let retry_event = {
                let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
                let entry = QueuedEvent { session, reg_id, event };
                Self::try_push_locked(&mut guard, &self.count, &self.invalidation_gen, inv_gen, &gate, entry)
            };
            drop(gate);
            let Some(pending) = retry_event else { return; };
            event = pending;
            if !any_gate_enabled() { return; }
        }
    }

    fn try_push_locked(
        guard: &mut VecDeque<QueuedEvent<T>>,
        count: &AtomicUsize,
        invalidation_gen: &AtomicU64,
        expected_inv_gen: u64,
        gate: &FrameGate,
        entry: QueuedEvent<T>,
    ) -> Option<T> {
        if gate.state_acquire() != (true, entry.session.epoch) {
            return None;
        }
        if invalidation_gen.load(Ordering::Acquire) != expected_inv_gen {
            return Some(entry.event);
        }
        Self::push_locked(guard, count, entry);
        None
    }

    fn push_locked(guard: &mut VecDeque<QueuedEvent<T>>, count: &AtomicUsize, entry: QueuedEvent<T>) {
        if guard.len() >= MAX_PENDING_BACKGROUND_BUILDS {
            guard.pop_front();
        }
        guard.push_back(entry);
        count.store(guard.len(), Ordering::Release);
    }

    #[inline(never)]
    fn take_for(&self, session: ObserverSession) -> SmallBuf<T, INLINE_DRAIN> {
        loop {
            let snapshot = snapshot_observer_states();
            let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_empty() {
                return SmallBuf::new();
            }
            match snapshot {
                ObserverSnapshot::NoneEnabled => {
                    if any_gate_enabled() {
                        drop(guard);
                        continue;
                    }
                    *guard = VecDeque::new();
                    self.count.store(0, Ordering::Release);
                    self.invalidation_gen.fetch_add(1, Ordering::Release);
                    return SmallBuf::new();
                }
                ObserverSnapshot::Live {
                    states,
                    register_gen,
                } => {
                    if OBSERVER_REGISTER_GEN.load(Ordering::Acquire) != register_gen
                        || guard.iter().any(|entry| {
                            classify_session(&states, entry.session, entry.reg_id)
                                == SessionVerdict::NewerThanSnapshot
                        })
                    {
                        drop(guard);
                        continue;
                    }
                    return Self::partition_locked(&mut guard, &self.count, &states, session);
                }
            }
        }
    }

    fn partition_locked(
        guard: &mut VecDeque<QueuedEvent<T>>,
        count: &AtomicUsize,
        states: &SmallBuf<ObserverState, INLINE_OBSERVERS>,
        session: ObserverSession,
    ) -> SmallBuf<T, INLINE_DRAIN> {
        let target_reg_id = states
            .iter()
            .find(|s| s.observer_id == session.observer_id && s.enabled && s.epoch == session.epoch)
            .map(|s| s.reg_id);
        let mut out = SmallBuf::new();
        let len = guard.len();
        for _ in 0..len {
            let Some(entry) = guard.pop_front() else {
                break;
            };
            if entry.session == session {
                if target_reg_id == Some(entry.reg_id) {
                    out.push(entry.event);
                }
            } else if classify_session(states, entry.session, entry.reg_id)
                == SessionVerdict::Active
            {
                guard.push_back(entry);
            }
        }
        count.store(guard.len(), Ordering::Release);
        out
    }

    fn clear(&self) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.is_empty() || guard.capacity() > 0 {
            *guard = VecDeque::new();
            self.count.store(0, Ordering::Release);
        }
        self.invalidation_gen.fetch_add(1, Ordering::Release);
    }
}

fn drain_queued<T>(queue: &BackgroundQueue<T>, session: ObserverSession, mut f: impl FnMut(T)) {
    if !queue.has_queued() {
        return;
    }
    let drained = queue.take_for(session);
    for ev in drained {
        f(ev);
    }
}

/// Returns `true` when at least one off-UI-thread [`PipelineBuildEvent`] is queued for delivery.
/// Costs a single acquire atomic load on the empty steady-state fast path.
#[inline(always)]
pub fn has_pending_background_pipeline_builds() -> bool {
    PENDING_BACKGROUND_BUILDS.has_queued()
}

/// Queues a [`PipelineBuildEvent`] produced on a background thread (`EffectWarm`, element-shader
/// worker) for delivery to its originating [`ObserverSession`].
///
/// Drops the event immediately if `session` is no longer active (disabled, re-enabled on a newer
/// epoch, or dropped). Bounded to [`MAX_PENDING_BACKGROUND_BUILDS`].
pub fn push_background_pipeline_build(session: ObserverSession, event: PipelineBuildEvent) {
    PENDING_BACKGROUND_BUILDS.push(session, event);
}

/// Drains all queued off-UI-thread [`PipelineBuildEvent`]s belonging to `session` in FIFO order,
/// invoking `f` outside all locks.
///
/// Events owned by other still-active observers stay queued untouched; events from stale
/// (disabled, re-enabled, or dropped) sessions are pruned automatically.
pub fn drain_background_pipeline_builds_for(
    session: ObserverSession,
    f: impl FnMut(PipelineBuildEvent),
) {
    drain_queued(&PENDING_BACKGROUND_BUILDS, session, f);
}

/// Drops any queued off-UI-thread [`PipelineBuildEvent`]s and releases their buffer. Called when
/// the last enabled [`super::stage::FrameGate`] turns off so stale events never leak into a later
/// recording session.
pub fn clear_background_pipeline_builds() {
    PENDING_BACKGROUND_BUILDS.clear();
}

/// Returns `true` when at least one off-UI-thread [`PresentWorkerTiming`] is queued for delivery.
/// Costs a single acquire atomic load on the empty steady-state fast path.
#[inline(always)]
pub fn has_pending_background_present_workers() -> bool {
    PENDING_BACKGROUND_PRESENT_WORKERS.has_queued()
}

/// Queues a [`PresentWorkerTiming`] produced on an off-UI-thread `PresentWorker` for delivery to
/// its originating [`ObserverSession`].
///
/// Drops the event immediately if `session` is no longer active (disabled, re-enabled on a newer
/// epoch, or dropped). Bounded to [`MAX_PENDING_BACKGROUND_BUILDS`] independently of pipeline
/// build events.
pub fn push_background_present_worker(session: ObserverSession, event: PresentWorkerTiming) {
    PENDING_BACKGROUND_PRESENT_WORKERS.push(session, event);
}

/// Drains all queued off-UI-thread [`PresentWorkerTiming`]s belonging to `session` in FIFO order,
/// invoking `f` outside all locks.
pub fn drain_background_present_workers_for(
    session: ObserverSession,
    f: impl FnMut(PresentWorkerTiming),
) {
    drain_queued(&PENDING_BACKGROUND_PRESENT_WORKERS, session, f);
}

/// Drops any queued off-UI-thread [`PresentWorkerTiming`]s and releases their buffer.
pub fn clear_background_present_workers() {
    PENDING_BACKGROUND_PRESENT_WORKERS.clear();
}

#[inline(always)]
pub(super) fn has_pending_background_events() -> bool {
    has_pending_background_pipeline_builds() || has_pending_background_present_workers()
}

pub(super) fn drain_background_events_for(
    observer_id: u64,
    epoch: u64,
    mut f: impl FnMut(FrameObservation<'_>),
) {
    let session = ObserverSession { observer_id, epoch };
    drain_background_pipeline_builds_for(session, |ev| f(FrameObservation::PipelineBuilt(&ev)));
    drain_background_present_workers_for(session, |ev| f(FrameObservation::PresentWorker(&ev)));
}

#[cfg(test)]
#[path = "build_fast_tests.rs"]
mod build_fast_tests;
