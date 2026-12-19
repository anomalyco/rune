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
//! when that turn completes, the UI thread emits [`DiagnosticCode::UiResumed`] and resets
//! per-window episode deduplication for both codes so later stalls continue to be delivered.

#![forbid(unsafe_code)]

use std::marker::PhantomData;

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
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

#[cfg(all(test, not(target_arch = "wasm32")))]
static SPAWN_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct EpisodeState {
    stalled_seq: Option<u64>,
    stalled_window: Option<String>,
    stalled_phase: UiPhase,
    stalled_start_ns: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct Shared {
    threshold: Duration,
    ui_thread_id: ThreadId,
    /// `true` once [`StallWatchdog`] begins shutting down.
    shutdown: Mutex<bool>,
    cv: Condvar,
    /// `true` while the watchdog is entering or blocked inside [`Condvar::wait`].
    sleeping: AtomicBool,
    /// Fast-path sequence mirror paired with `dispatch` via a `SeqCst` Dekker check so normal
    /// (non-stalled) turns never acquire `dispatch`.
    stalled_seq: AtomicU64,
    /// Serializes `UiStalled` and `UiResumed` transitions and emissions so `UiResumed` can never
    /// race ahead of `UiStalled` or fire without a matching `UiStalled`.
    dispatch: Mutex<EpisodeState>,
    #[cfg(test)]
    park_wakes: AtomicUsize,
    #[cfg(test)]
    timeout_wakes: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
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
/// Dropping it detaches the watched UI thread, wakes the helper thread immediately, and joins it
/// cleanly before returning.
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
        if threshold.is_zero() {
            return None;
        }
        let gen_id = rt_watchdog::attach_current_thread()?;
        let shared = Arc::new(Shared {
            threshold,
            ui_thread_id: std::thread::current().id(),
            shutdown: Mutex::new(false),
            cv: Condvar::new(),
            sleeping: AtomicBool::new(false),
            stalled_seq: AtomicU64::new(0),
            dispatch: Mutex::new(EpisodeState::default()),
            #[cfg(test)]
            park_wakes: AtomicUsize::new(0),
            #[cfg(test)]
            timeout_wakes: AtomicUsize::new(0),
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
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn spawn_count() -> usize {
    SPAWN_COUNT.load(Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for StallWatchdog {
    fn drop(&mut self) {
        rt_watchdog::detach_generation(self.gen_id);
        clear_local_watchdog(self.gen_id);
        {
            let mut shutdown = self.shared.shutdown.lock();
            *shutdown = true;
            self.shared.cv.notify_one();
        }
        if let Some(handle) = self.handle.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _reaped = handle.join().is_ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_loop(shared: Arc<Shared>) {
    let mut last_stalled_seq: u64 = 0;
    let mut shutdown = shared.shutdown.lock();
    while !*shutdown {
        let (seq, phase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
        if phase == UiPhase::Idle || seq == last_stalled_seq {
            shared.sleeping.store(true, Ordering::SeqCst);
            let (rseq, rphase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
            if rphase != UiPhase::Idle && rseq != last_stalled_seq {
                shared.sleeping.store(false, Ordering::SeqCst);
                continue;
            }
            shutdown = shared.cv.wait(shutdown);
            shared.sleeping.store(false, Ordering::SeqCst);
            #[cfg(test)]
            shared.park_wakes.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let start_ns = rt_watchdog::read_start_ns();
        let (seq2, phase2) = rt_watchdog::unpack(rt_watchdog::read_packed_acquire());
        if start_ns == 0 || phase2 == UiPhase::Idle || seq2 != seq {
            continue;
        }
        let elapsed = Duration::from_nanos(rt_watchdog::now_ns().saturating_sub(start_ns));
        if elapsed >= shared.threshold {
            drop(shutdown);
            last_stalled_seq = try_emit_stall(&shared, seq, start_ns, last_stalled_seq);
            shutdown = shared.shutdown.lock();
            continue;
        }
        let remaining = shared.threshold - elapsed;
        let (guard, _) = shared.cv.wait_timeout(shutdown, remaining);
        shutdown = guard;
        #[cfg(test)]
        shared.timeout_wakes.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn try_emit_stall(shared: &Shared, seq: u64, start_ns: u64, last_stalled_seq: u64) -> u64 {
    if seq == last_stalled_seq {
        return last_stalled_seq;
    }
    let mut ep = shared.dispatch.lock();
    // Dekker step 1: publish `stalled_seq` before confirming the UI thread is still on `seq`.
    shared.stalled_seq.store(seq, Ordering::SeqCst);
    let (cur_seq, phase) = rt_watchdog::unpack(rt_watchdog::read_packed_seqcst());
    if phase == UiPhase::Idle || cur_seq != seq {
        shared.stalled_seq.store(0, Ordering::SeqCst);
        return last_stalled_seq;
    }
    if ep.stalled_seq == Some(seq) {
        return seq;
    }
    let window = rt_watchdog::snapshot_window();
    let elapsed = Duration::from_nanos(rt_watchdog::now_ns().saturating_sub(start_ns));
    ep.stalled_seq = Some(seq);
    ep.stalled_window = window.clone();
    ep.stalled_phase = phase;
    ep.stalled_start_ns = start_ns;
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
    seq
}

#[cfg(not(target_arch = "wasm32"))]
fn emit_resumed(shared: &Shared, seq: u64) {
    let mut ep = shared.dispatch.lock();
    if ep.stalled_seq != Some(seq) {
        return;
    }
    ep.stalled_seq = None;
    let window = ep.stalled_window.take();
    let phase = ep.stalled_phase;
    let start_ns = ep.stalled_start_ns;
    shared.stalled_seq.store(0, Ordering::SeqCst);
    let elapsed = Duration::from_nanos(rt_watchdog::now_ns().saturating_sub(start_ns));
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
    Nested,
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
        ArmOutcome::Nested => TurnKind::Nested,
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
        let _guard = shared.shutdown.lock();
        shared.cv.notify_one();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn disarm_turn_slow(gen_id: u64, seq: u64) {
    rt_watchdog::disarm_turn();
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
        emit_resumed(&shared, seq);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for TurnGuard {
    #[inline(always)]
    fn drop(&mut self) {
        match self.kind {
            TurnKind::Inactive => {}
            TurnKind::Nested => rt_watchdog::leave_nested_turn(),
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
