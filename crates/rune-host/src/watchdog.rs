//! Opt-in, zero-idle-burn native UI-thread stall watchdog (`App::stall_watchdog`).
//!
//! When disabled (the default, or `Duration::ZERO`), **no thread is spawned** and every UI-thread
//! entry point returns after a single relaxed atomic load.
//!
//! When enabled for a desktop event loop, [`StallWatchdog::start`] spawns one
//! `"rune-stall-watchdog"` thread observing the atomic `(seq, UiPhase)` slot in
//! `rune_runtime::runtime::watchdog`. While the UI thread is idle between frames (or after a stall
//! for the current turn has already been reported), the helper thread parks indefinitely on
//! [`Condvar::wait`] with zero polling wakeups, using a `SeqCst` Dekker handoff so an incoming
//! turn cannot miss a parking watchdog. Once an armed turn stays active past `threshold`, the
//! helper thread emits [`DiagnosticCode::UiStalled`] **once** while the UI thread is still stuck;
//! when that turn completes, the UI thread enqueues [`DiagnosticCode::UiResumed`] with the
//! captured turn duration and wakes the helper thread without blocking on callbacks, so the helper
//! thread emits both diagnostics strictly in order outside its mutex and resets per-window episode
//! deduplication afterward so later stalls continue to be delivered.

#![forbid(unsafe_code)]

use std::marker::PhantomData;

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::{JoinHandle, ThreadId};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rune_core::diagnostic::{
    DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, emit, reset_code_for_window,
};
#[cfg(not(target_arch = "wasm32"))]
use rune_core::sync::{Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use rune_runtime::runtime::watchdog::ArmOutcome;
use rune_runtime::runtime::watchdog::{self as rt_watchdog, PhaseGuard, UiPhase};

#[cfg(not(target_arch = "wasm32"))]
use crate::app::StallReport;

/// Callback registered via [`App::on_stall`](crate::App::on_stall), invoked on the watchdog thread
/// when a UI-thread turn exceeds [`App::stall_watchdog`](crate::App::stall_watchdog).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub type OnStall = Arc<dyn Fn(&StallReport) + Send + Sync + 'static>;

/// Maximum total time [`StallWatchdog::drop`] waits for the worker thread to exit before detaching
/// it (for example, when a diagnostic callback blocks waiting on the UI thread).
#[cfg(not(target_arch = "wasm32"))]
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

#[cfg(all(test, not(target_arch = "wasm32")))]
static SPAWN_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(target_arch = "wasm32"))]
enum PendingEvent {
    Stalled {
        seq: u64,
        phase: UiPhase,
        window: Option<String>,
        elapsed: Duration,
    },
    Resumed {
        phase: UiPhase,
        window: Option<String>,
        elapsed: Duration,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct EpisodeState {
    stalled_seq: Option<u64>,
    stalled_window: Option<String>,
    stalled_phase: UiPhase,
    stalled_start_ns: u64,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct WatchdogState {
    /// `true` once [`StallWatchdog`] begins shutting down.
    shutdown: bool,
    /// `true` once [`StallWatchdog::drop`] gives up waiting and detaches the worker thread.
    detached: bool,
    /// `true` once `run_loop` has left its loop (set by [`ExitSignal`], including on unwind).
    exited: bool,
    episode: EpisodeState,
    /// Ordered `UiStalled` -> `UiResumed` queue drained strictly by the watchdog thread outside
    /// `dispatch`. Holds at most two entries at a time (`[Stalled, Resumed]`).
    queue: VecDeque<PendingEvent>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Shared {
    gen_id: u64,
    threshold: Duration,
    ui_thread_id: ThreadId,
    on_stall: Option<OnStall>,
    sampler: Option<crate::watchdog_stack::SampleTarget>,
    /// Serializes shutdown/exit flags, active stall episode tracking, and the ordered diagnostic
    /// queue. Never held while invoking diagnostic callbacks.
    dispatch: Mutex<WatchdogState>,
    /// Wakes the watchdog thread when a turn arms, `UiResumed` is queued, or shutdown starts.
    cv: Condvar,
    /// Wakes [`StallWatchdog::drop`] immediately when the watchdog thread exits.
    exit_cv: Condvar,
    /// `true` while the watchdog is entering or blocked inside [`Condvar::wait`].
    sleeping: AtomicBool,
    /// Fast-path sequence mirror paired with `dispatch` via a `SeqCst` Dekker check so normal
    /// (non-stalled) turns never acquire `dispatch`.
    stalled_seq: AtomicU64,
    #[cfg(test)]
    park_wakes: AtomicUsize,
    #[cfg(test)]
    timeout_wakes: AtomicUsize,
    #[cfg(test)]
    sample_attempts: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
struct ExitSignal<'a>(&'a Shared);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ExitSignal<'_> {
    fn drop(&mut self) {
        let mut state = self.0.dispatch.lock();
        state.exited = true;
        self.0.exit_cv.notify_all();
    }
}

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    static LOCAL_WATCHDOG: RefCell<Option<(u64, Arc<Shared>)>> = const { RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
fn set_local_watchdog(gen_id: u64, shared: Arc<Shared>) {
    LOCAL_WATCHDOG.with_borrow_mut(|slot| *slot = Some((gen_id, shared)));
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_local_watchdog(gen_id: u64) {
    let _cleared = LOCAL_WATCHDOG
        .try_with(|slot| {
            let mut borrow = slot.borrow_mut();
            if borrow.as_ref().is_some_and(|(g, _)| *g == gen_id) {
                *borrow = None;
            }
        })
        .is_ok();
}

/// Running handle to the opt-in `"rune-stall-watchdog"` thread.
///
/// Dropping it detaches the watched UI thread, wakes the helper thread immediately, waits up to
/// 250 ms for it to exit and joins it when responsive, or detaches it cleanly if it
/// is still blocked inside a diagnostic callback.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
#[doc(hidden)]
pub struct StallWatchdog {
    gen_id: u64,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl StallWatchdog {
    /// Starts a watchdog watching the calling (UI) thread with `threshold`.
    ///
    /// Returns `None` without spawning a thread when `threshold` is zero, another watchdog is
    /// already active in this process, or OS thread creation fails.
    pub fn start(threshold: Duration) -> Option<Self> {
        Self::start_with_hook(threshold, None)
    }

    /// Starts a watchdog watching the calling (UI) thread with `threshold` and an optional
    /// [`App::on_stall`](crate::App::on_stall) stack-sampling callback.
    pub fn start_with_hook(threshold: Duration, on_stall: Option<OnStall>) -> Option<Self> {
        if threshold.is_zero() {
            return None;
        }
        let gen_id = rt_watchdog::attach_current_thread()?;
        let sampler = on_stall
            .as_ref()
            .and_then(|_| crate::watchdog_stack::SampleTarget::current());
        let shared = Arc::new(Shared {
            gen_id,
            threshold,
            ui_thread_id: std::thread::current().id(),
            on_stall,
            sampler,
            dispatch: Mutex::new(WatchdogState::default()),
            cv: Condvar::new(),
            exit_cv: Condvar::new(),
            sleeping: AtomicBool::new(false),
            stalled_seq: AtomicU64::new(0),
            #[cfg(test)]
            park_wakes: AtomicUsize::new(0),
            #[cfg(test)]
            timeout_wakes: AtomicUsize::new(0),
            #[cfg(test)]
            sample_attempts: AtomicUsize::new(0),
        });
        set_local_watchdog(gen_id, Arc::clone(&shared));
        let worker_shared = Arc::clone(&shared);
        let handle = match std::thread::Builder::new()
            .name("rune-stall-watchdog".into())
            .spawn(move || run_loop(worker_shared))
        {
            Ok(handle) => {
                #[cfg(test)]
                SPAWN_COUNT.fetch_add(1, Ordering::Relaxed);
                handle
            }
            Err(_) => {
                clear_local_watchdog(gen_id);
                rt_watchdog::detach_generation(gen_id);
                return None;
            }
        };
        Some(Self {
            gen_id,
            shared,
            handle: Some(handle),
        })
    }

    #[cfg(test)]
    pub(crate) fn is_sleeping(&self) -> bool {
        self.shared.sleeping.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn park_wakes(&self) -> usize {
        self.shared.park_wakes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn timeout_wakes(&self) -> usize {
        self.shared.timeout_wakes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn has_sampler(&self) -> bool {
        self.shared.sampler.is_some()
    }

    #[cfg(test)]
    pub(crate) fn sample_attempts(&self) -> usize {
        self.shared.sample_attempts.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn spawn_count() -> usize {
    SPAWN_COUNT.load(Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for StallWatchdog {
    fn drop(&mut self) {
        let shutdown_start = rune_core::time::now();
        let _detached = rt_watchdog::detach_generation_within(self.gen_id, SHUTDOWN_TIMEOUT);
        clear_local_watchdog(self.gen_id);
        let handle = self.handle.take();
        let same_thread = handle
            .as_ref()
            .is_some_and(|h| h.thread().id() == std::thread::current().id());
        let exited = {
            let mut state = self.shared.dispatch.lock();
            state.shutdown = true;
            self.shared.cv.notify_one();
            if same_thread {
                state.detached = true;
                false
            } else {
                while !state.exited {
                    let Some(remaining) = SHUTDOWN_TIMEOUT.checked_sub(shutdown_start.elapsed())
                    else {
                        break;
                    };
                    if remaining.is_zero() {
                        break;
                    }
                    let (guard, result) = self.shared.exit_cv.wait_timeout(state, remaining);
                    state = guard;
                    if result.timed_out() {
                        break;
                    }
                }
                if !state.exited {
                    state.detached = true;
                }
                state.exited
            }
        };
        if let Some(handle) = handle
            && exited
        {
            let _reaped = handle.join().is_ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_loop(shared: Arc<Shared>) {
    // Declared before `state` so `state` always unlocks before `ExitSignal::drop` runs.
    let _exit = ExitSignal(&shared);
    let mut last_stalled_seq: u64 = 0;
    let mut state = shared.dispatch.lock();
    loop {
        if state.detached {
            state.queue.clear();
            break;
        }
        if let Some(event) = state.queue.pop_front() {
            if state.shutdown && matches!(event, PendingEvent::Stalled { .. }) {
                state.queue.clear();
                break;
            }
            drop(state);
            emit_pending(&shared, event);
            state = shared.dispatch.lock();
            continue;
        }
        if state.shutdown {
            break;
        }
        let (seq, phase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
        if !rt_watchdog::is_generation_active(shared.gen_id) {
            state = shared.cv.wait(state);
            continue;
        }
        if phase == UiPhase::Idle || seq == last_stalled_seq {
            shared.sleeping.store(true, Ordering::SeqCst);
            let (rseq, rphase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
            if rt_watchdog::is_generation_active(shared.gen_id)
                && rphase != UiPhase::Idle
                && rseq != last_stalled_seq
            {
                shared.sleeping.store(false, Ordering::SeqCst);
                continue;
            }
            state = shared.cv.wait(state);
            shared.sleeping.store(false, Ordering::SeqCst);
            #[cfg(test)]
            shared.park_wakes.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let start_ns = rt_watchdog::read_start_ns();
        let (seq2, phase2) = rt_watchdog::unpack(rt_watchdog::read_packed_acquire());
        if start_ns == 0
            || phase2 == UiPhase::Idle
            || seq2 != seq
            || !rt_watchdog::is_generation_active(shared.gen_id)
        {
            continue;
        }
        let detected_ns = rt_watchdog::now_ns();
        let elapsed = Duration::from_nanos(detected_ns.saturating_sub(start_ns));
        if elapsed >= shared.threshold {
            last_stalled_seq =
                queue_stall(&shared, &mut state, seq, start_ns, detected_ns, last_stalled_seq);
            continue;
        }
        let remaining = shared.threshold - elapsed;
        let (guard, _) = shared.cv.wait_timeout(state, remaining);
        state = guard;
        #[cfg(test)]
        shared.timeout_wakes.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn queue_stall(
    shared: &Shared,
    state: &mut WatchdogState,
    seq: u64,
    start_ns: u64,
    detected_ns: u64,
    last_stalled_seq: u64,
) -> u64 {
    if seq == last_stalled_seq || state.shutdown || state.detached {
        return last_stalled_seq;
    }
    if state.episode.stalled_seq == Some(seq) {
        return seq;
    }
    // Dekker step 1: publish `stalled_seq` before confirming the UI thread is still on `seq`.
    shared.stalled_seq.store(seq, Ordering::SeqCst);
    let (cur_seq, phase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
    if phase == UiPhase::Idle
        || cur_seq != seq
        || !rt_watchdog::is_generation_active(shared.gen_id)
    {
        shared.stalled_seq.store(0, Ordering::SeqCst);
        return last_stalled_seq;
    }
    let window = rt_watchdog::snapshot_window();
    if !rt_watchdog::is_generation_active(shared.gen_id) {
        shared.stalled_seq.store(0, Ordering::SeqCst);
        return last_stalled_seq;
    }
    let elapsed = Duration::from_nanos(detected_ns.saturating_sub(start_ns));
    state.episode.stalled_seq = Some(seq);
    state.episode.stalled_window = window.clone();
    state.episode.stalled_phase = phase;
    state.episode.stalled_start_ns = start_ns;
    state.queue.push_back(PendingEvent::Stalled {
        seq,
        phase,
        window,
        elapsed,
    });
    seq
}

#[cfg(not(target_arch = "wasm32"))]
fn enqueue_resumed(shared: &Shared, seq: u64, resumed_ns: u64) {
    let mut state = shared.dispatch.lock();
    if state.detached || state.episode.stalled_seq != Some(seq) {
        return;
    }
    state.episode.stalled_seq = None;
    let window = state.episode.stalled_window.take();
    let phase = state.episode.stalled_phase;
    let start_ns = state.episode.stalled_start_ns;
    shared.stalled_seq.store(0, Ordering::SeqCst);
    let elapsed = Duration::from_nanos(resumed_ns.saturating_sub(start_ns));
    state.queue.push_back(PendingEvent::Resumed {
        phase,
        window,
        elapsed,
    });
    shared.cv.notify_one();
}

#[cfg(not(target_arch = "wasm32"))]
fn emit_pending(shared: &Shared, event: PendingEvent) {
    match event {
        PendingEvent::Stalled {
            seq,
            phase,
            window,
            elapsed,
        } => {
            let frames = match (&shared.on_stall, &shared.sampler) {
                (Some(_), Some(sampler)) => {
                    #[cfg(test)]
                    shared.sample_attempts.fetch_add(1, Ordering::Relaxed);
                    sampler.sample_frames(|| {
                        let (cur_seq, cur_phase) =
                            rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
                        cur_phase != UiPhase::Idle
                            && cur_seq == seq
                            && rt_watchdog::is_generation_active(shared.gen_id)
                    })
                }
                _ => Vec::new(),
            };
            let msg = format_stalled(
                shared.ui_thread_id,
                phase,
                window.as_deref(),
                elapsed,
                shared.threshold,
            );
            emit(
                DiagnosticSubsystem::Runtime,
                DiagnosticSeverity::Error,
                DiagnosticCode::UiStalled,
                window.as_deref(),
                msg,
            );
            if let Some(hook) = &shared.on_stall {
                let report = StallReport {
                    phase: phase.as_str(),
                    window,
                    elapsed,
                    threshold: shared.threshold,
                    thread_id: shared.ui_thread_id,
                    frames,
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(&report))).is_err()
                {
                    // Swallow user hook panics so the watchdog stays alive to emit `UiResumed`.
                }
            }
        }
        PendingEvent::Resumed {
            phase,
            window,
            elapsed,
        } => {
            let msg = format_resumed(shared.ui_thread_id, phase, window.as_deref(), elapsed);
            emit(
                DiagnosticSubsystem::Runtime,
                DiagnosticSeverity::Degraded,
                DiagnosticCode::UiResumed,
                window.as_deref(),
                msg,
            );
            reset_code_for_window(DiagnosticCode::UiStalled, window.as_deref());
            reset_code_for_window(DiagnosticCode::UiResumed, window.as_deref());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn format_stalled(
    thread_id: ThreadId,
    phase: UiPhase,
    window: Option<&str>,
    elapsed: Duration,
    threshold: Duration,
) -> String {
    let elapsed_ms = elapsed.as_millis();
    let threshold_ms = threshold.as_millis();
    match window {
        Some(win) => format!(
            "UI thread {thread_id:?} stalled in phase {} (window {win:?}) for {elapsed_ms} ms (threshold {threshold_ms} ms)",
            phase.as_str(),
        ),
        None => format!(
            "UI thread {thread_id:?} stalled in phase {} for {elapsed_ms} ms (threshold {threshold_ms} ms)",
            phase.as_str(),
        ),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn format_resumed(
    thread_id: ThreadId,
    phase: UiPhase,
    window: Option<&str>,
    elapsed: Duration,
) -> String {
    let elapsed_ms = elapsed.as_millis();
    match window {
        Some(win) => format!(
            "UI thread {thread_id:?} resumed after {elapsed_ms} ms stall in phase {} (window {win:?})",
            phase.as_str(),
        ),
        None => format!(
            "UI thread {thread_id:?} resumed after {elapsed_ms} ms stall in phase {}",
            phase.as_str(),
        ),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum TurnKind {
    Inactive,
    Nested { gen_id: u64 },
    Outer { gen_id: u64, seq: u64 },
}

/// RAII guard arming one UI-thread event-loop callback against [`StallWatchdog`].
#[must_use]
#[doc(hidden)]
pub struct TurnGuard {
    #[cfg(not(target_arch = "wasm32"))]
    kind: TurnKind,
    _not_send: PhantomData<*const ()>,
}

/// Arms the stall watchdog for the duration of an active UI-thread turn.
///
/// Costs a single relaxed atomic load when no watchdog is active.
#[inline(always)]
#[doc(hidden)]
pub fn enter_turn() -> TurnGuard {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let gen_id = rt_watchdog::active_gen();
        if gen_id == 0 {
            return TurnGuard {
                kind: TurnKind::Inactive,
                _not_send: PhantomData,
            };
        }
        enter_turn_slow(gen_id)
    }
    #[cfg(target_arch = "wasm32")]
    {
        TurnGuard {
            _not_send: PhantomData,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn enter_turn_slow(gen_id: u64) -> TurnGuard {
    let kind = match rt_watchdog::arm_turn(gen_id) {
        ArmOutcome::Unwatched => TurnKind::Inactive,
        ArmOutcome::Nested => TurnKind::Nested { gen_id },
        ArmOutcome::Armed(seq) => {
            notify_if_sleeping(gen_id);
            TurnKind::Outer { gen_id, seq }
        }
    };
    TurnGuard {
        kind,
        _not_send: PhantomData,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn notify_if_sleeping(gen_id: u64) {
    let wake_target = LOCAL_WATCHDOG
        .try_with(|slot| {
            let borrow = slot.borrow();
            match borrow.as_ref() {
                Some((g, shared)) if *g == gen_id && shared.sleeping.load(Ordering::SeqCst) => {
                    Some(Arc::clone(shared))
                }
                _ => None,
            }
        })
        .ok()
        .flatten();
    if let Some(shared) = wake_target {
        let _guard = shared.dispatch.lock();
        shared.cv.notify_one();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn disarm_turn_slow(gen_id: u64, seq: u64) {
    rt_watchdog::disarm_turn(gen_id, seq);
    let stalled_target = LOCAL_WATCHDOG
        .try_with(|slot| {
            let borrow = slot.borrow();
            match borrow.as_ref() {
                Some((g, shared))
                    if *g == gen_id && shared.stalled_seq.load(Ordering::SeqCst) == seq =>
                {
                    Some(Arc::clone(shared))
                }
                _ => None,
            }
        })
        .ok()
        .flatten();
    if let Some(shared) = stalled_target {
        enqueue_resumed(&shared, seq, rt_watchdog::now_ns());
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TurnGuard {
    #[inline(always)]
    fn drop(&mut self) {
        match self.kind {
            TurnKind::Inactive => {}
            TurnKind::Nested { gen_id } => rt_watchdog::leave_nested_turn(gen_id),
            TurnKind::Outer { gen_id, seq } => disarm_turn_slow(gen_id, seq),
        }
    }
}

/// RAII guard combining an active turn and a window key scope.
///
/// Field order ensures `_turn` disarms before `_window` restores the outer window key.
#[must_use]
#[doc(hidden)]
pub struct WindowTurnGuard {
    #[cfg(not(target_arch = "wasm32"))]
    _turn: TurnGuard,
    #[cfg(not(target_arch = "wasm32"))]
    _window: Option<rt_watchdog::WindowGuard>,
    _not_send: PhantomData<*const ()>,
}

/// Arms (or nests) a UI-thread turn and tags it with `key`.
#[inline(always)]
#[doc(hidden)]
pub fn enter_window(key: &str) -> WindowTurnGuard {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let gen_id = rt_watchdog::active_gen();
        if gen_id == 0 {
            return WindowTurnGuard {
                _turn: TurnGuard {
                    kind: TurnKind::Inactive,
                    _not_send: PhantomData,
                },
                _window: None,
                _not_send: PhantomData,
            };
        }
        enter_window_slow(gen_id, key)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = key;
        WindowTurnGuard {
            _not_send: PhantomData,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn enter_window_slow(gen_id: u64, key: &str) -> WindowTurnGuard {
    let _turn = enter_turn_slow(gen_id);
    let _window = Some(rt_watchdog::push_window(gen_id, key));
    WindowTurnGuard {
        _turn,
        _window,
        _not_send: PhantomData,
    }
}

/// Marks the active UI-thread turn as inside [`UiPhase::Present`].
#[inline(always)]
#[doc(hidden)]
pub fn enter_present() -> PhaseGuard {
    rt_watchdog::enter_phase(UiPhase::Present)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "watchdog_tests.rs"]
mod tests;
