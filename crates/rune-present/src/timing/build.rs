//! Pipeline compilation and offscreen layer-target allocation records carried through
//! [`super::stage::FrameObservation`].
//!
//! Zero GPU or windowing dependencies: pure data structures and bounded, session-tagged
//! cross-thread handoff shared between `rune`, `rune-render`, and `rune-perf-monitor` across
//! native and `wasm32` targets.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_core::time::Instant;

use crate::timing::stage::{WeakGate, any_gate_enabled};

/// Hard upper bound on queued off-UI-thread pipeline builds waiting to be drained by their
/// originating observed UI window. Prevents unbounded heap growth if a `FrameGate` stays enabled
/// while no UI window draws.
const MAX_PENDING_BACKGROUND_BUILDS: usize = 256;

static PENDING_BACKGROUND_COUNT: AtomicUsize = AtomicUsize::new(0);
static PENDING_BACKGROUND_BUILDS: Mutex<Vec<(ObserverSession, PipelineBuildEvent)>> =
    Mutex::new(Vec::new());
static OBSERVERS: Mutex<Vec<(u64, WeakGate)>> = Mutex::new(Vec::new());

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

pub(super) fn register_observer(observer_id: u64, gate: WeakGate) {
    let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    observers.retain(|(id, g)| *id != observer_id && g.is_alive());
    observers.push((observer_id, gate));
}

pub(super) fn unregister_observer(observer_id: u64) {
    {
        let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
        observers.retain(|(id, g)| *id != observer_id && g.is_alive());
    }
    if has_pending_background_pipeline_builds() {
        let mut queue = PENDING_BACKGROUND_BUILDS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        queue.retain(|(session, _)| session.observer_id != observer_id);
        PENDING_BACKGROUND_COUNT.store(queue.len(), Ordering::Release);
    }
}

fn snapshot_active_sessions() -> Vec<ObserverSession> {
    if !any_gate_enabled() {
        return Vec::new();
    }
    let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    observers.retain(|(id, gate)| match gate.state() {
        Some((enabled, epoch)) => {
            if enabled {
                out.push(ObserverSession {
                    observer_id: *id,
                    epoch,
                });
            }
            true
        }
        None => false,
    });
    out
}

/// Resolves the active [`ObserverSession`] for a background pipeline build.
///
/// - Fast path: returns `None` after a single relaxed atomic load when no `FrameGate` is enabled.
/// - When `preferred_observer_id` is `Some(id)`, matches strictly that observer (never stealing
///   another window's session).
/// - When `preferred_observer_id` is `None`, succeeds only when exactly one observer is currently
///   enabled; if multiple windows are recording simultaneously without an explicit origin, returns
///   `None` rather than misattributing the build.
pub fn active_observer_session(preferred_observer_id: Option<u64>) -> Option<ObserverSession> {
    if !any_gate_enabled() {
        return None;
    }
    let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    observers.retain(|(_, g)| g.is_alive());
    if let Some(id) = preferred_observer_id {
        return observers.iter().find_map(|(obs_id, gate)| {
            if *obs_id != id {
                return None;
            }
            let (enabled, epoch) = gate.state()?;
            enabled.then_some(ObserverSession {
                observer_id: id,
                epoch,
            })
        });
    }
    let mut sole: Option<ObserverSession> = None;
    for (id, gate) in observers.iter() {
        if let Some((true, epoch)) = gate.state() {
            if sole.is_some() {
                return None;
            }
            sole = Some(ObserverSession {
                observer_id: *id,
                epoch,
            });
        }
    }
    sole
}

/// Returns `true` strictly while `session`'s originating observer is still alive, enabled, and on
/// the exact same `FrameGate` toggle epoch (`epoch`).
pub fn is_observer_session_active(session: ObserverSession) -> bool {
    if !any_gate_enabled() {
        return false;
    }
    let mut observers = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    observers.retain(|(_, g)| g.is_alive());
    observers.iter().any(|(id, gate)| {
        *id == session.observer_id && gate.state() == Some((true, session.epoch))
    })
}

/// Returns `true` when at least one off-UI-thread [`PipelineBuildEvent`] is queued for delivery.
/// Costs a single acquire atomic load on the empty steady-state fast path.
#[inline(always)]
pub fn has_pending_background_pipeline_builds() -> bool {
    PENDING_BACKGROUND_COUNT.load(Ordering::Acquire) > 0
}

/// Queues a [`PipelineBuildEvent`] produced on a background thread (`EffectWarm`, element-shader
/// worker) for delivery to its originating [`ObserverSession`].
///
/// Drops the event immediately if `session` is no longer active (disabled, re-enabled on a newer
/// epoch, or dropped). Bounded to [`MAX_PENDING_BACKGROUND_BUILDS`].
pub fn push_background_pipeline_build(session: ObserverSession, event: PipelineBuildEvent) {
    if !is_observer_session_active(session) {
        return;
    }
    let mut queue = PENDING_BACKGROUND_BUILDS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if queue.len() >= MAX_PENDING_BACKGROUND_BUILDS {
        queue.remove(0);
    }
    queue.push((session, event));
    PENDING_BACKGROUND_COUNT.store(queue.len(), Ordering::Release);
}

/// Drains all queued off-UI-thread [`PipelineBuildEvent`]s belonging to `session` in FIFO order,
/// invoking `f` outside all locks.
///
/// Events owned by other still-active observers stay queued untouched; events from stale
/// (disabled, re-enabled, or dropped) sessions are pruned automatically.
pub fn drain_background_pipeline_builds_for(
    session: ObserverSession,
    mut f: impl FnMut(PipelineBuildEvent),
) {
    if !has_pending_background_pipeline_builds() {
        return;
    }
    let active = snapshot_active_sessions();
    let target_active = active.contains(&session);
    let drained = {
        let mut queue = PENDING_BACKGROUND_BUILDS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut kept = Vec::new();
        let mut out = Vec::new();
        for (ev_session, ev) in queue.drain(..) {
            if ev_session == session {
                if target_active {
                    out.push(ev);
                }
            } else if active.contains(&ev_session) {
                kept.push((ev_session, ev));
            }
        }
        *queue = kept;
        PENDING_BACKGROUND_COUNT.store(queue.len(), Ordering::Release);
        out
    };
    for ev in drained {
        f(ev);
    }
}

/// Drops any queued off-UI-thread [`PipelineBuildEvent`]s and releases their buffer. Called when
/// the last enabled [`super::stage::FrameGate`] turns off so stale events never leak into a later
/// recording session.
pub fn clear_background_pipeline_builds() {
    if !has_pending_background_pipeline_builds() {
        return;
    }
    let mut queue = PENDING_BACKGROUND_BUILDS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *queue = Vec::new();
    PENDING_BACKGROUND_COUNT.store(0, Ordering::Release);
}
