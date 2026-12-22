//! Explicit state machine and single owner for background GPU warm-up threads.
//!
//! Keeps launch speed untouched (zero new work or waits on the normal path) while giving exit
//! paths (`orderly_exit()`, startup/display errors) one owner that can cancel in-flight GPU
//! warm-up, skip follow-up callbacks (`prepare`, `frame`, `done`, linger waits), and wait with
//! a hard bound for every tracked worker thread to exit before process destructors run.

use std::time::Duration;

use rune_core::machine::Effects;

use crate::time::Instant;

/// Last-resort maximum time exit waits for in-flight GPU warm-up threads before ending the
/// process without running destructors under a wedged driver call. Generous enough that
/// ordinary slow cold Vulkan/shader/software startup under parallel load drains cleanly and
/// returns from `App::run()` / `App::try_run()`, while matching `relaunch::WAIT` and
/// `open_url::instance::HANDED_WAIT` (both 10 s) so a hung driver does not linger holding
/// locks past a relaunch wait.
#[doc(hidden)] pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Clock source for warm-up deadlines and bounded shutdown waits (injected in tests).
#[doc(hidden)] pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

#[cfg(any(test, feature = "test-hooks"))]
impl<C: Clock + ?Sized> Clock for std::sync::Arc<C> {
    fn now(&self) -> Instant {
        (**self).now()
    }
}

/// Real monotonic process clock.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        crate::time::now()
    }
}

/// Result of [`WarmSlot::shutdown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ShutdownOutcome {
    /// Every warm-up worker exited before the bound; safe to drop windows and run normal exit.
    Drained,
    /// At least one worker stayed blocked inside a driver call past the bound; the caller must
    /// end the process without running destructors underneath it.
    TimedOut { remaining: usize },
}

/// Outcome of a background GPU warm-up build (`make`).
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub enum BuildOutcome<T> {
    /// A GPU device and warm renderer were built and are ready to park.
    Ready(T),
    /// A `hardware_only` probe found only software adapters and stopped before `request_device`.
    NoHardwareAdapter,
    /// No qualifying GPU adapter was available (missing drivers or zero matching adapters).
    NoAdapter,
    /// Build failed or was cancelled.
    Failed,
}

/// Completion class recorded for the most recent warm-up build in [`WarmSlot`].
#[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BuildFinish {
    Ready,
    NoHardwareAdapter,
    NoAdapter,
    Failed,
}

/// Outcome reported to `warm_then_checked`'s `done` callback.
#[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WarmOutcome {
    /// A warmed device waited in the slot and `frame` completed.
    Ready,
    /// A `hardware_only` build rejected software-only adapters before `request_device` and
    /// shader compilation, leaving the slot clean for other windows or explicit software work.
    NoHardwareAdapter,
    /// No qualifying GPU adapter was available (missing drivers or zero matching adapters).
    NoAdapter,
    /// No device could be built (transient failure, cancellation, or lost device).
    Failed,
}

/// Explicit lifecycle state of GPU warm-up ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// No warm-up running and no device parked. `draining` counts previously spawned workers
    /// that are unwinding to exit (0 at rest).
    NotStarted { draining: usize },
    /// A warm-up build (`make`) or offscreen warm-frame (`frame`) is in flight.
    /// `linger` is measured once the payload finishes and enters [`Self::Parked`], so a slow build
    /// never expires before completion. `discarded` records an explicit [`Event::Discard`] while
    /// running so the finished payload is dropped instead of parked.
    Running { linger: Duration, discarded: bool, workers: usize },
    /// A ready device is parked in the slot until `until`.
    Parked { until: Instant, workers: usize },
    /// Exit cancelled warm-up while `workers > 0` threads are still finishing; once
    /// `Shutdown` starts the bounded wait, `deadline` is `Some(at)`.
    Cancelled { deadline: Option<Instant>, workers: usize },
    /// Shutdown finished (`timed_out_workers == 0` when drained; `> 0` when the bound expired).
    Done { timed_out_workers: usize },
}

impl Default for State {
    fn default() -> Self {
        Self::NotStarted { draining: 0 }
    }
}

impl State {
    /// Number of tracked worker threads currently alive.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn live_workers(self) -> usize {
        match self {
            Self::NotStarted { draining } => draining,
            Self::Running { workers, .. }
            | Self::Parked { workers, .. }
            | Self::Cancelled { workers, .. } => workers,
            Self::Done { timed_out_workers } => timed_out_workers,
        }
    }

    /// Whether exit has cancelled or shut down warm-up.
    #[doc(hidden)] pub const fn is_stopped(self) -> bool {
        matches!(self, Self::Cancelled { .. } | Self::Done { .. })
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// Start warming a GPU (parking for `linger` once built), or extend the linger window if
    /// already running (`linger.max`) or parked (`until.max(now + linger)`).
    Start { linger: Duration, now: Instant },
    /// Attach an auxiliary tracked worker (`rune-gpu-window` or live-device `prepare`) unless
    /// warm-up is cancelled or done.
    AttachWorker,
    /// Park a finished overlay device until `until` with a linger watcher thread.
    Park { until: Instant },
    /// The warm-up build finished (`ok` = device/renderer produced). Parks until `now + linger`
    /// when `ok` and not discarded.
    BuildFinished { ok: bool, now: Instant },
    /// `warm_then` claims the parked device to draw its offscreen warm frame, keeping `linger` for
    /// re-parking once [`Self::FinishWarmFrame`] completes.
    BeginWarmFrame { linger: Duration },
    /// `warm_then` finished its offscreen warm frame (`ok` = device still usable). Re-parks until
    /// `now + linger` when `ok` and not discarded.
    FinishWarmFrame { ok: bool, now: Instant },
    /// A surface claims the parked device (`take`).
    Take,
    /// Non-blocking discard (during launch, policy change, or headless): drops parked work or
    /// marks an in-flight build so its payload is dropped on completion without blocking.
    Discard,
    /// Non-blocking early cancellation as soon as `Windows::exiting` begins, before the event
    /// loop returns and `Shutdown` starts the bounded wait.
    Cancel,
    /// Exit-time cancellation with a bounded wait until `deadline`.
    Shutdown { deadline: Instant },
    /// A tracked worker thread exited (or failed to spawn).
    WorkerExited,
    /// Clock check for parked linger expiry or shutdown wait bound.
    Tick { now: Instant },
    /// Re-opens a cleanly drained slot (`Done { timed_out_workers: 0 }`) for a fresh run.
    Reopen,
}

/// Actions returned by [`step`] for the owner to carry out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Spawn the warm-up or linger worker thread (worker count already incremented).
    SpawnWorker,
    /// Auxiliary worker attachment accepted (worker count already incremented).
    WorkerAttached,
    /// Store the caller's payload in the slot.
    StorePayload,
    /// Take the parked payload out of the slot.
    TakePayload,
    /// Drop any parked payload (outside the lock) or drop the caller's local payload.
    DropPayload,
    /// Invoke `warm_then`'s `done` callback (skipped on cancellation).
    NotifyDone,
    /// Wake all condvar waiters.
    NotifyWaiters,
}

/// Pure state transition for the GPU warm-up owner.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut fx = Effects::none();
    match (*state, event) {
        (State::NotStarted { draining }, Event::Start { linger, .. }) => {
            *state = State::Running { linger, discarded: false, workers: draining + 1 };
            fx.push(Effect::SpawnWorker);
        }
        (State::Running { linger: cur, discarded: false, workers }, Event::Start { linger, .. }) => {
            *state = State::Running { linger: cur.max(linger), discarded: false, workers };
        }
        (State::Running { discarded: true, .. }, Event::Start { .. }) => {}
        (State::Parked { until: cur, workers }, Event::Start { linger, now }) => {
            *state = State::Parked { until: cur.max(now + linger), workers };
        }
        (State::Cancelled { .. } | State::Done { .. }, Event::Start { .. }) => {}

        (State::NotStarted { draining }, Event::AttachWorker) => {
            *state = State::NotStarted { draining: draining + 1 };
            fx.push(Effect::WorkerAttached);
        }
        (State::Running { linger, discarded, workers }, Event::AttachWorker) => {
            *state = State::Running { linger, discarded, workers: workers + 1 };
            fx.push(Effect::WorkerAttached);
        }
        (State::Parked { until, workers }, Event::AttachWorker) => {
            *state = State::Parked { until, workers: workers + 1 };
            fx.push(Effect::WorkerAttached);
        }
        (State::Cancelled { .. } | State::Done { .. }, Event::AttachWorker) => {}

        (State::NotStarted { draining }, Event::Park { until }) => {
            *state = State::Parked { until, workers: draining + 1 };
            fx.push(Effect::StorePayload);
            fx.push(Effect::SpawnWorker);
            fx.push(Effect::NotifyWaiters);
        }
        (
            State::Running { .. }
            | State::Parked { .. }
            | State::Cancelled { .. }
            | State::Done { .. },
            Event::Park { .. },
        ) => {
            fx.push(Effect::DropPayload);
        }

        (State::Running { linger, discarded: false, workers }, Event::BuildFinished { ok: true, now }) => {
            *state = State::Parked { until: now + linger, workers };
            fx.push(Effect::StorePayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { workers, .. }, Event::BuildFinished { .. }) => {
            *state = State::NotStarted { draining: workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (_, Event::BuildFinished { .. }) => {
            fx.push(Effect::DropPayload);
        }

        (State::Parked { workers, .. }, Event::BeginWarmFrame { linger }) => {
            *state = State::Running { linger, discarded: false, workers };
            fx.push(Effect::TakePayload);
            fx.push(Effect::NotifyWaiters);
        }
        (_, Event::BeginWarmFrame { .. }) => {}

        (State::Running { linger, discarded: false, workers }, Event::FinishWarmFrame { ok: true, now }) => {
            *state = State::Parked { until: now + linger, workers };
            fx.push(Effect::StorePayload);
            fx.push(Effect::NotifyWaiters);
            fx.push(Effect::NotifyDone);
        }
        (State::Running { workers, .. }, Event::FinishWarmFrame { .. }) => {
            *state = State::NotStarted { draining: workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
            fx.push(Effect::NotifyDone);
        }
        (_, Event::FinishWarmFrame { .. }) => {
            fx.push(Effect::DropPayload);
        }

        (State::Parked { workers, .. }, Event::Take) => {
            *state = State::NotStarted { draining: workers };
            fx.push(Effect::TakePayload);
            fx.push(Effect::NotifyWaiters);
        }
        (_, Event::Take) => {}

        (State::Parked { workers, .. }, Event::Discard) => {
            *state = State::NotStarted { draining: workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { linger, workers, .. }, Event::Discard) => {
            *state = State::Running { linger, discarded: true, workers };
            fx.push(Effect::NotifyWaiters);
        }
        (State::NotStarted { .. } | State::Cancelled { .. } | State::Done { .. }, Event::Discard) => {}

        (State::NotStarted { draining: 0 }, Event::Cancel) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::NotifyWaiters);
        }
        (State::NotStarted { draining }, Event::Cancel) => {
            *state = State::Cancelled { deadline: None, workers: draining };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { workers: 0, .. }, Event::Cancel) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { workers, .. }, Event::Cancel) => {
            *state = State::Cancelled { deadline: None, workers };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Parked { workers: 0, .. }, Event::Cancel) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Parked { workers, .. }, Event::Cancel) => {
            *state = State::Cancelled { deadline: None, workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Cancelled { .. } | State::Done { .. }, Event::Cancel) => {}

        (State::NotStarted { draining: 0 }, Event::Shutdown { .. }) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::NotifyWaiters);
        }
        (State::NotStarted { draining }, Event::Shutdown { deadline }) => {
            *state = State::Cancelled { deadline: Some(deadline), workers: draining };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { workers: 0, .. }, Event::Shutdown { .. }) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Running { workers, .. }, Event::Shutdown { deadline }) => {
            *state = State::Cancelled { deadline: Some(deadline), workers };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Parked { workers: 0, .. }, Event::Shutdown { .. }) => {
            *state = State::Done { timed_out_workers: 0 };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Parked { workers, .. }, Event::Shutdown { deadline }) => {
            *state = State::Cancelled { deadline: Some(deadline), workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Cancelled { deadline: cur, workers }, Event::Shutdown { deadline }) => {
            let bound = cur.map_or(deadline, |existing| existing.min(deadline));
            *state = State::Cancelled { deadline: Some(bound), workers };
            fx.push(Effect::NotifyWaiters);
        }
        (State::Done { .. }, Event::Shutdown { .. }) => {}

        (State::NotStarted { draining }, Event::WorkerExited) => {
            *state = State::NotStarted { draining: draining.saturating_sub(1) };
        }
        (State::Running { linger, discarded, workers }, Event::WorkerExited) => {
            let remaining = workers.saturating_sub(1);
            if remaining == 0 {
                *state = State::NotStarted { draining: 0 };
                fx.push(Effect::NotifyWaiters);
            } else {
                *state = State::Running { linger, discarded, workers: remaining };
            }
        }
        (State::Parked { until, workers }, Event::WorkerExited) => {
            *state = State::Parked { until, workers: workers.saturating_sub(1) };
        }
        (State::Cancelled { deadline, workers }, Event::WorkerExited) => {
            let remaining = workers.saturating_sub(1);
            if remaining == 0 {
                *state = State::Done { timed_out_workers: 0 };
                fx.push(Effect::NotifyWaiters);
            } else {
                *state = State::Cancelled { deadline, workers: remaining };
            }
        }
        (State::Done { timed_out_workers }, Event::WorkerExited) => {
            *state = State::Done { timed_out_workers: timed_out_workers.saturating_sub(1) };
        }

        (State::Parked { until, workers }, Event::Tick { now }) if now >= until => {
            *state = State::NotStarted { draining: workers };
            fx.push(Effect::DropPayload);
            fx.push(Effect::NotifyWaiters);
        }
        (State::Cancelled { deadline: Some(deadline), workers }, Event::Tick { now }) if now >= deadline => {
            *state = State::Done { timed_out_workers: workers };
            fx.push(Effect::NotifyWaiters);
        }
        (_, Event::Tick { .. }) => {}

        (State::Done { timed_out_workers: 0 }, Event::Reopen) => {
            *state = State::NotStarted { draining: 0 };
        }
        (_, Event::Reopen) => {}
    }
    fx
}

mod slot;
#[allow(unused_imports)]
#[doc(hidden)] pub use slot::{SlotHandle, WarmSlot};
