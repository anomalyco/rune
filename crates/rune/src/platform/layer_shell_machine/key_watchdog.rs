//! Exclusive-keyboard stall watchdog for Wayland layer-shell overlays.
//!
//! With `KeyboardInteractivity::Exclusive`, the compositor routes every key to the layer surface
//! until the surface releases interactivity or closes. If the overlay's event loop stalls while
//! holding exclusive keys, the rest of the desktop loses keyboard input.
//!
//! The watchdog pairs a pure state machine (`State` / `Event` / `Effect` / `step`) with a
//! background thread spawned lazily on the first exclusive hold:
//! - `Disarmed`: parked on a condition variable until armed or stopped.
//! - `Monitoring { turn }`: waits half of `STALL_TIMEOUT`. If the event-loop heartbeat advanced,
//!   refreshes `turn` and keeps monitoring; otherwise transitions to `Probing { turn }` and wakes
//!   the loop so an idle-but-healthy loop turns once and keeps the keys.
//! - `Probing { turn }`: waits the remaining half of `STALL_TIMEOUT`. If the loop turned, returns
//!   to `Monitoring`; otherwise transitions to `Released`, runs the release callback under the
//!   watchdog mutex (ordered against `request_keys`, `release_keys`, and surface `Drop`), sets a
//!   lock-free `released_pending` flag, and wakes the loop once so resuming reconciles focus even
//!   on compositors that emit no `wl_keyboard.leave`.
//! - `Released`: disarmed until `LayerSurface::turn` acknowledges the release, `request_keys`
//!   re-arms, `release_keys` disarms, or the surface stops.
//! - `Stopped`: terminal; the watchdog thread exits and `Drop` joins it before any Wayland proxy
//!   is destroyed.

use std::time::Duration;

use crate::machine::Effects;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, MutexGuard, WaitTimeoutResult};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::Waker;

/// Maximum time an overlay's event loop may stop turning while holding `KeyPolicy::Exclusive`
/// before Rune releases exclusive keyboard interactivity back to the compositor.
#[cfg_attr(
    not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
    allow(dead_code)
)]
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Phase of the exclusive-keyboard stall watchdog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Not monitoring: the surface does not currently hold exclusive keyboard interactivity.
    #[default]
    Disarmed,
    /// Monitoring an exclusive hold starting from heartbeat `turn` (first half-interval).
    Monitoring { turn: u64 },
    /// First half-interval elapsed with no heartbeat progress; the loop was woken to probe
    /// liveness while waiting the second half-interval.
    Probing { turn: u64 },
    /// Full stall timeout elapsed with no progress: the watchdog released exclusive keyboard
    /// interactivity and disarmed, pending focus reconciliation on resume.
    Released,
    /// Surface closed or dropping; the watchdog thread must exit.
    Stopped,
}

/// Input to the exclusive-keyboard watchdog state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Exclusive keyboard interactivity is now held at heartbeat `turn`.
    Arm { turn: u64 },
    /// Exclusive keyboard interactivity was released or replaced by a non-exclusive mode.
    Disarm,
    /// A half-interval wait ended (or was checked after waking) observing heartbeat `turn`.
    WaitElapsed { turn: u64, timed_out: bool },
    /// `LayerSurface::turn` resumed and checked whether the watchdog had released keys.
    AcknowledgeRelease,
    /// The surface closed or is dropping.
    Stop,
}

/// Action the watchdog driver performs for a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Notify the watchdog condition variable so its thread re-evaluates its wait.
    NotifyWatchdog,
    /// Wake the overlay event loop outside the watchdog mutex to probe liveness.
    ProbeLoop,
    /// Release exclusive keyboard interactivity on the surface under the watchdog mutex, log once,
    /// then wake the loop outside the mutex so resume reconciles focus.
    ReleaseExclusive,
    /// Step keyboard focus to `Released`, stop key repeat, and reset compose on resume.
    SyncFocusReleased,
}

/// Advances `state` on `event` and returns the effects to perform in order.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Stopped, _) => Effects::none(),
        (_, Event::Stop) => {
            *state = State::Stopped;
            Effects::one(Effect::NotifyWatchdog)
        }
        (
            State::Disarmed | State::Monitoring { .. } | State::Probing { .. } | State::Released,
            Event::Arm { turn },
        ) => {
            *state = State::Monitoring { turn };
            Effects::one(Effect::NotifyWatchdog)
        }
        (State::Disarmed, Event::Disarm) => Effects::none(),
        (State::Monitoring { .. } | State::Probing { .. } | State::Released, Event::Disarm) => {
            *state = State::Disarmed;
            Effects::one(Effect::NotifyWatchdog)
        }
        (State::Released, Event::AcknowledgeRelease) => {
            *state = State::Disarmed;
            Effects::one(Effect::SyncFocusReleased)
        }
        (State::Disarmed | State::Monitoring { .. } | State::Probing { .. }, Event::AcknowledgeRelease) => {
            Effects::none()
        }
        (State::Monitoring { turn: started }, Event::WaitElapsed { turn, timed_out }) => {
            if turn != started {
                *state = State::Monitoring { turn };
                Effects::none()
            } else if timed_out {
                *state = State::Probing { turn };
                Effects::one(Effect::ProbeLoop)
            } else {
                Effects::none()
            }
        }
        (State::Probing { turn: started }, Event::WaitElapsed { turn, timed_out }) => {
            if turn != started {
                *state = State::Monitoring { turn };
                Effects::none()
            } else if timed_out {
                *state = State::Released;
                Effects::one(Effect::ReleaseExclusive)
            } else {
                Effects::none()
            }
        }
        (State::Disarmed | State::Released, Event::WaitElapsed { .. }) => Effects::none(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Monotonic event-loop turn counter incremented lock-free on every `LayerSurface::turn`.
    turns: AtomicU64,
    /// Lock-free mirror of `matches!(state, State::Released)` so healthy turns never lock `state`.
    /// Always updated under `state`.
    released_pending: AtomicBool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Shared {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        crate::sync::lock_unpoisoned(&self.state)
    }

    fn apply_locked(&self, state: &mut State, event: Event) -> Effects<Effect> {
        let effects = step(state, event);
        self.released_pending.store(matches!(*state, State::Released), Ordering::Release);
        effects
    }

    fn wait_while<'a>(
        &'a self,
        guard: MutexGuard<'a, State>,
        pred: impl FnMut(&mut State) -> bool,
    ) -> MutexGuard<'a, State> {
        self.changed.wait_while(guard, pred).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait_timeout_while<'a>(
        &'a self,
        guard: MutexGuard<'a, State>,
        dur: Duration,
        pred: impl FnMut(&mut State) -> bool,
    ) -> (MutexGuard<'a, State>, WaitTimeoutResult) {
        self.changed
            .wait_timeout_while(guard, dur, pred)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Background thread driver for the exclusive-keyboard stall watchdog.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct KeyWatchdog {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl KeyWatchdog {
    /// Spawns a watchdog thread that wakes the event loop after `stall / 2` without a turn and
    /// invokes `release` under the watchdog mutex after `stall` without a turn, then disarms.
    pub(crate) fn spawn(
        stall: Duration,
        wake: Waker,
        mut release: impl FnMut() + Send + 'static,
    ) -> Option<Self> {
        let shared = Arc::new(Shared::default());
        let bg = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rune-layer-key-watchdog".into())
            .spawn(move || {
                let first_half = stall / 2;
                let second_half = stall.saturating_sub(first_half);
                let mut guard = bg.lock_state();
                loop {
                    guard = bg.wait_while(guard, |s| matches!(*s, State::Disarmed | State::Released));
                    let (snapshot, started_turn, wait_dur) = match *guard {
                        State::Stopped => return,
                        State::Monitoring { turn } => (State::Monitoring { turn }, turn, first_half),
                        State::Probing { turn } => (State::Probing { turn }, turn, second_half),
                        State::Disarmed | State::Released => continue,
                    };

                    let current = bg.turns.load(Ordering::Acquire);
                    if current != started_turn {
                        let effects = bg.apply_locked(
                            &mut guard,
                            Event::WaitElapsed { turn: current, timed_out: false },
                        );
                        debug_assert!(effects.is_empty());
                        continue;
                    }

                    let (next_guard, wait_res) = bg.wait_timeout_while(guard, wait_dur, |s| *s == snapshot);
                    guard = next_guard;
                    if *guard != snapshot {
                        continue;
                    }

                    let observed = bg.turns.load(Ordering::Acquire);
                    let effects = bg.apply_locked(
                        &mut guard,
                        Event::WaitElapsed { turn: observed, timed_out: wait_res.timed_out() },
                    );
                    let mut wake_loop = false;
                    for effect in effects {
                        match effect {
                            Effect::ProbeLoop => {
                                wake_loop = true;
                            }
                            Effect::ReleaseExclusive => {
                                // Run under the watchdog mutex so release is strictly ordered
                                // against `request_keys`, `release_keys`, and surface `Drop`.
                                release();
                                wake_loop = true;
                            }
                            Effect::NotifyWatchdog | Effect::SyncFocusReleased => {}
                        }
                    }
                    if wake_loop {
                        // Never invoke the event-loop waker while holding the watchdog mutex.
                        drop(guard);
                        wake();
                        guard = bg.lock_state();
                    }
                }
            })
            .ok()?;
        Some(Self { shared, thread: Some(thread) })
    }

    /// Counts a heartbeat turn, then runs `send` and arms the watchdog under its mutex so an
    /// in-progress stall release always completes before a fresh exclusive-key request is queued.
    pub(crate) fn arm_with(&self, send: impl FnOnce()) {
        let turn = self.shared.turns.fetch_add(1, Ordering::Release).wrapping_add(1);
        let notify = {
            let mut state = self.shared.lock_state();
            send();
            self.shared
                .apply_locked(&mut state, Event::Arm { turn })
                .into_iter()
                .any(|effect| effect == Effect::NotifyWatchdog)
        };
        if notify {
            self.shared.changed.notify_all();
        }
    }

    /// Runs `send` and disarms the watchdog under its mutex so explicit key release or a switch
    /// away from exclusive interactivity never races an in-progress stall release.
    pub(crate) fn disarm_with(&self, send: impl FnOnce()) {
        let notify = {
            let mut state = self.shared.lock_state();
            send();
            self.shared
                .apply_locked(&mut state, Event::Disarm)
                .into_iter()
                .any(|effect| effect == Effect::NotifyWatchdog)
        };
        if notify {
            self.shared.changed.notify_all();
        }
    }

    /// Records one event-loop turn without locking.
    pub(crate) fn record_turn(&self) {
        self.shared.turns.fetch_add(1, Ordering::Release);
    }

    /// Non-destructive check used by tests to wait until a stall release has completed.
    #[cfg(test)]
    pub(crate) fn is_released_pending(&self) -> bool {
        self.shared.released_pending.load(Ordering::Acquire)
    }

    /// Returns `true` once after the watchdog released exclusive keys during a stall, so the
    /// resuming event loop can step keyboard focus even when the compositor sent no `leave`.
    pub(crate) fn take_released(&self) -> bool {
        if !self.shared.released_pending.load(Ordering::Acquire) {
            return false;
        }
        let mut state = self.shared.lock_state();
        self.shared
            .apply_locked(&mut state, Event::AcknowledgeRelease)
            .into_iter()
            .any(|effect| effect == Effect::SyncFocusReleased)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for KeyWatchdog {
    /// Waits for any release in progress, signals the thread to stop, and joins it before any
    /// Wayland proxies on the owning surface are destroyed.
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock_state();
            drop(self.shared.apply_locked(&mut state, Event::Stop));
        }
        self.shared.changed.notify_all();
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }
}

#[cfg(test)]
#[path = "key_watchdog_tests.rs"]
mod tests;
