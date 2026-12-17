//! Exclusive-keyboard stall watchdog for Wayland layer-shell overlays.
//!
//! With `KeyboardInteractivity::Exclusive`, the compositor routes every key to the layer surface
//! until the surface releases interactivity or closes. If the overlay's event loop stalls while
//! holding exclusive keys, the rest of the desktop loses keyboard input.
//!
//! The watchdog pairs a pure state machine (`State` / `Event` / `Effect` / `step`) with a
//! background thread spawned lazily on the first exclusive hold (unless opted out via
//! `OverlayOptions::release_keys_on_stall`):
//! - `Disarmed`: parked on a condition variable until armed or stopped.
//! - `Monitoring { turn }`: blocks in `poll(2)` for `POLLIN` on the display connection's fd
//!   without reading from it (plus a wakeup signal fd for immediate disarm/stop). While the
//!   overlay is idle and no unread input arrives, neither the watchdog nor the event loop wakes.
//! - `Timing { turn }`: unread input arrived at heartbeat `turn`; waits `STALL_TIMEOUT` on the
//!   condition variable. If the loop turned, or the connection is no longer readable, or a secure
//!   (password) field currently holds keyboard focus, returns to `Monitoring` without releasing.
//!   Otherwise transitions to `Released`, runs the release callback under the watchdog mutex
//!   (ordered against `request_keys`, `release_keys`, and surface `Drop`), sets a lock-free
//!   `released_pending` flag, and wakes the loop once so resuming reconciles focus even on
//!   compositors that emit no `wl_keyboard.leave`.
//! - `Released`: disarmed until `LayerSurface::turn` acknowledges the release, `request_keys`
//!   re-arms, `release_keys` disarms, or the surface stops.
//! - `Stopped`: terminal; the watchdog thread exits and `Drop` joins it before any Wayland proxy
//!   is destroyed.

use std::time::Duration;

use crate::machine::Effects;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use std::sync::atomic::AtomicUsize;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, MutexGuard, WaitTimeoutResult};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::Waker;

/// Maximum time unread input may wait on the connection without an event-loop turn while holding
/// `KeyPolicy::Exclusive` before Rune releases exclusive keyboard interactivity back to the
/// compositor.
#[cfg_attr(
    not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
    allow(dead_code)
)]
#[doc(hidden)] pub const STALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Phase of the exclusive-keyboard stall watchdog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// Not monitoring: the surface does not currently hold exclusive keyboard interactivity.
    #[default]
    Disarmed,
    /// Armed and waiting for unread input on the display connection starting from heartbeat `turn`.
    Monitoring { turn: u64 },
    /// Unread input arrived at heartbeat `turn`; waiting `STALL_TIMEOUT` before releasing.
    Timing { turn: u64 },
    /// Full stall timeout elapsed with unread input, no progress, and no secure field focused: the
    /// watchdog released exclusive keyboard interactivity and disarmed, pending focus
    /// reconciliation on resume.
    Released,
    /// Surface closed, connection hung up, or dropping; the watchdog thread must exit.
    Stopped,
}

/// Input to the exclusive-keyboard watchdog state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    /// Exclusive keyboard interactivity is now held at heartbeat `turn`.
    Arm { turn: u64 },
    /// Exclusive keyboard interactivity was released or replaced by a non-exclusive mode.
    Disarm,
    /// The display connection became readable while monitoring, observing heartbeat `turn`.
    InputReadable { turn: u64 },
    /// The `STALL_TIMEOUT` wait ended (or was checked after waking) observing heartbeat `turn`,
    /// whether unread input is still waiting on the connection, and whether a secure field holds
    /// keyboard focus.
    WaitElapsed {
        turn: u64,
        timed_out: bool,
        input_readable: bool,
        secure_focus: bool,
    },
    /// `LayerSurface::turn` resumed and checked whether the watchdog had released keys.
    AcknowledgeRelease,
    /// The surface closed, the connection hung up, or the surface is dropping.
    Stop,
}

/// Action the watchdog driver performs for a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Wake the watchdog thread (both its condition variable and input wait) so it re-evaluates
    /// its state immediately.
    NotifyWatchdog,
    /// Release exclusive keyboard interactivity on the surface under the watchdog mutex, log once,
    /// then wake the loop outside the mutex so resume reconciles focus.
    ReleaseExclusive,
    /// Step keyboard focus to `Released`, stop key repeat, and reset compose on resume.
    SyncFocusReleased,
}

/// Advances `state` on `event` and returns the effects to perform in order.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Stopped, _) => Effects::none(),
        (_, Event::Stop) => {
            *state = State::Stopped;
            Effects::one(Effect::NotifyWatchdog)
        }
        (
            State::Disarmed | State::Monitoring { .. } | State::Timing { .. } | State::Released,
            Event::Arm { turn },
        ) => {
            *state = State::Monitoring { turn };
            Effects::one(Effect::NotifyWatchdog)
        }
        (State::Disarmed, Event::Disarm) => Effects::none(),
        (State::Monitoring { .. } | State::Timing { .. } | State::Released, Event::Disarm) => {
            *state = State::Disarmed;
            Effects::one(Effect::NotifyWatchdog)
        }
        (State::Released, Event::AcknowledgeRelease) => {
            *state = State::Disarmed;
            Effects::one(Effect::SyncFocusReleased)
        }
        (State::Disarmed | State::Monitoring { .. } | State::Timing { .. }, Event::AcknowledgeRelease) => {
            Effects::none()
        }
        (State::Monitoring { turn: started }, Event::InputReadable { turn }) => {
            if turn != started {
                *state = State::Monitoring { turn };
            } else {
                *state = State::Timing { turn };
            }
            Effects::none()
        }
        (State::Disarmed | State::Timing { .. } | State::Released, Event::InputReadable { .. }) => {
            Effects::none()
        }
        (
            State::Timing { turn: started },
            Event::WaitElapsed { turn, timed_out, input_readable, secure_focus },
        ) => {
            if turn != started {
                *state = State::Monitoring { turn };
                Effects::none()
            } else if !timed_out {
                Effects::none()
            } else if !input_readable || secure_focus {
                *state = State::Monitoring { turn };
                Effects::none()
            } else {
                *state = State::Released;
                Effects::one(Effect::ReleaseExclusive)
            }
        }
        (State::Disarmed | State::Monitoring { .. } | State::Released, Event::WaitElapsed { .. }) => {
            Effects::none()
        }
    }
}

/// Outcome of blocking until the display connection has unread input without reading from it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InputPoll {
    /// Unread bytes are waiting on the connection (`POLLIN`).
    Readable,
    /// Interrupted by a state-change signal (`Arm`/`Disarm`/`Stop`) or fallback timeout.
    Woken,
    /// Connection hung up, errored, or became invalid; stop monitoring.
    Closed,
}

/// Non-reading input-readiness wait source for [`KeyWatchdog`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub trait InputSource: Send + Sync + 'static {
    /// Drains any prior wakeup signal while the caller holds the watchdog state mutex so any
    /// subsequent `wake()` is guaranteed to wake the following `wait_readable()`.
    fn clear_wake(&self);
    /// Wakes a blocked `wait_readable()` immediately.
    fn wake(&self);
    /// Blocks until unread input is present (`Readable`), `wake()` fired (`Woken`), or the
    /// connection closed/errored (`Closed`).
    fn wait_readable(&self) -> InputPoll;
    /// Non-blocking check whether unread input is still waiting on the connection right now.
    fn is_readable_now(&self) -> bool;
}

/// Unix `poll(2)` input source watching a Wayland connection fd for `POLLIN` without reading it,
/// paired with a `StopSignal` so `arm`, `disarm`, and `Drop` wake `poll(2)` immediately with zero
/// idle wakeups.
#[cfg(unix)]
#[doc(hidden)] pub struct FdInputSource {
    #[doc(hidden)] pub fd: std::os::fd::RawFd,
    wake_signal: Option<crate::platform::wayland::pipe::unix::StopSignal>,
}

#[cfg(unix)]
impl FdInputSource {
    #[doc(hidden)] pub fn new(fd: std::os::fd::RawFd) -> Self {
        Self {
            fd,
            wake_signal: crate::platform::wayland::pipe::unix::StopSignal::new(),
        }
    }
}

#[cfg(unix)]
impl InputSource for FdInputSource {
    fn clear_wake(&self) {
        if let Some(signal) = &self.wake_signal {
            signal.drain();
        }
    }

    fn wake(&self) {
        if let Some(signal) = &self.wake_signal {
            signal.signal();
        }
    }

    #[allow(unsafe_code)]
    fn wait_readable(&self) -> InputPoll {
        loop {
            let mut pfds = [
                libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd {
                    fd: self.wake_signal.as_ref().map_or(-1, |signal| signal.poll_fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let (nfds, timeout): (libc::nfds_t, libc::c_int) =
                if self.wake_signal.is_some() { (2, -1) } else { (1, 250) };
            // SAFETY: `self.fd` belongs to the display connection and stays open until
            // `KeyWatchdog::drop` joins the watchdog thread; when `nfds == 2`, `wake_signal` is
            // owned by `self` for the thread's lifetime.
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) };
            if ret < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return InputPoll::Closed;
            }
            if ret == 0 {
                return InputPoll::Woken;
            }
            if nfds == 2 && pfds[1].revents != 0 {
                return InputPoll::Woken;
            }
            if pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return InputPoll::Closed;
            }
            if pfds[0].revents & libc::POLLIN != 0 {
                return InputPoll::Readable;
            }
            return InputPoll::Woken;
        }
    }

    #[allow(unsafe_code)]
    fn is_readable_now(&self) -> bool {
        loop {
            let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `self.fd` stays open until `KeyWatchdog::drop` joins the watchdog thread.
            let ret = unsafe { libc::poll(&mut pfd, 1, 0) };
            if ret < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            return ret > 0
                && (pfd.revents & libc::POLLIN != 0)
                && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct Shared {
    #[doc(hidden)] pub state: Mutex<State>,
    #[doc(hidden)] pub changed: Condvar,
    /// Monotonic event-loop turn counter incremented lock-free on every `LayerSurface::turn`.
    turns: AtomicU64,
    /// Lock-free mirror of whether keyboard focus is inside a secure (password) field. Checked
    /// under `state` before releasing exclusive keys so typed secrets are never handed to another
    /// client mid-word.
    #[doc(hidden)] pub secure_focus: AtomicBool,
    /// Lock-free mirror of `matches!(state, State::Released)` so healthy turns never lock `state`.
    /// Always updated under `state`.
    released_pending: AtomicBool,
    #[doc(hidden)] pub input: Arc<dyn InputSource>,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub poll_returns: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
impl Shared {
    #[doc(hidden)] pub fn new(input: Arc<dyn InputSource>, secure_focus: bool) -> Self {
        Self {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            turns: AtomicU64::new(0),
            secure_focus: AtomicBool::new(secure_focus),
            released_pending: AtomicBool::new(false),
            input,
            #[cfg(any(test, feature = "test-hooks"))]
            poll_returns: AtomicUsize::new(0),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        crate::sync::lock_unpoisoned(&self.state)
    }

    fn apply_locked(&self, state: &mut State, event: Event) -> Effects<Effect> {
        let effects = step(state, event);
        self.released_pending.store(matches!(*state, State::Released), Ordering::Release);
        effects
    }

    fn notify_watchdog(&self) {
        self.changed.notify_all();
        self.input.wake();
    }

    fn wait_while<'a>(
        &'a self,
        guard: MutexGuard<'a, State>,
        pred: impl FnMut(&mut State) -> bool,
    ) -> MutexGuard<'a, State> {
        self.changed.wait_while(guard, pred).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[doc(hidden)] pub fn wait_timeout_while<'a>(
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

/// Diagnostic payload collected while releasing exclusive keyboard access, logged and emitted
/// after the watchdog mutex is dropped so user diagnostic hooks never run under the watchdog lock.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct ReleaseDiagnostic {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub message: String,
}

/// Background thread driver for the exclusive-keyboard stall watchdog.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct KeyWatchdog {
    #[doc(hidden)] pub shared: Arc<Shared>,
    #[doc(hidden)] pub thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl KeyWatchdog {
    /// Spawns a watchdog thread monitoring `fd` via `poll(2)` without reading from it.
    #[cfg(unix)]
    #[doc(hidden)] pub fn spawn_fd(
        fd: std::os::fd::RawFd,
        stall: Duration,
        secure_focus: bool,
        wake: Waker,
        release: impl FnMut() -> Option<ReleaseDiagnostic> + Send + 'static,
    ) -> Option<Self> {
        Self::spawn_with_source(Arc::new(FdInputSource::new(fd)), stall, secure_focus, wake, release)
    }

    /// Spawns a watchdog thread that blocks on `input` until unread data arrives, waits `stall`,
    /// and invokes `release` under the watchdog mutex if the loop neither turned nor focused a
    /// secure field and input is still waiting. Any returned [`ReleaseDiagnostic`] is logged and
    /// emitted after dropping the watchdog mutex.
    #[doc(hidden)] pub fn spawn_with_source(
        input: Arc<dyn InputSource>,
        stall: Duration,
        secure_focus: bool,
        wake: Waker,
        mut release: impl FnMut() -> Option<ReleaseDiagnostic> + Send + 'static,
    ) -> Option<Self> {
        let shared = Arc::new(Shared::new(input, secure_focus));
        let bg = shared.clone();
        let thread = std::thread::Builder::new()
            .name("rune-layer-key-watchdog".into())
            .spawn(move || {
                let mut guard = bg.lock_state();
                loop {
                    guard = bg.wait_while(guard, |s| matches!(*s, State::Disarmed | State::Released));
                    match *guard {
                        State::Stopped => return,
                        State::Disarmed | State::Released => continue,
                        State::Monitoring { turn: started_turn } => {
                            let snapshot = State::Monitoring { turn: started_turn };
                            let current = bg.turns.load(Ordering::Acquire);
                            if current != started_turn {
                                let effects = bg.apply_locked(
                                    &mut guard,
                                    Event::InputReadable { turn: current },
                                );
                                debug_assert!(effects.is_empty());
                                continue;
                            }
                            bg.input.clear_wake();
                            drop(guard);

                            let poll = bg.input.wait_readable();
                            #[cfg(any(test, feature = "test-hooks"))]
                            bg.poll_returns.fetch_add(1, Ordering::Relaxed);

                            guard = bg.lock_state();
                            if *guard != snapshot {
                                continue;
                            }
                            match poll {
                                InputPoll::Readable => {
                                    let observed = bg.turns.load(Ordering::Acquire);
                                    let effects = bg.apply_locked(
                                        &mut guard,
                                        Event::InputReadable { turn: observed },
                                    );
                                    debug_assert!(effects.is_empty());
                                }
                                InputPoll::Woken => {}
                                InputPoll::Closed => {
                                    let _ = bg.apply_locked(&mut guard, Event::Stop);
                                    return;
                                }
                            }
                        }
                        State::Timing { turn: started_turn } => {
                            let snapshot = State::Timing { turn: started_turn };
                            let current = bg.turns.load(Ordering::Acquire);
                            if current != started_turn {
                                let effects = bg.apply_locked(
                                    &mut guard,
                                    Event::WaitElapsed {
                                        turn: current,
                                        timed_out: false,
                                        input_readable: false,
                                        secure_focus: false,
                                    },
                                );
                                debug_assert!(effects.is_empty());
                                continue;
                            }

                            let (next_guard, wait_res) =
                                bg.wait_timeout_while(guard, stall, |s| *s == snapshot);
                            guard = next_guard;
                            if *guard != snapshot {
                                continue;
                            }

                            let observed = bg.turns.load(Ordering::Acquire);
                            let timed_out = wait_res.timed_out();
                            let (input_readable, secure_focus) = if timed_out && observed == started_turn {
                                (
                                    bg.input.is_readable_now(),
                                    bg.secure_focus.load(Ordering::Acquire),
                                )
                            } else {
                                (false, false)
                            };
                            let effects = bg.apply_locked(
                                &mut guard,
                                Event::WaitElapsed {
                                    turn: observed,
                                    timed_out,
                                    input_readable,
                                    secure_focus,
                                },
                            );
                            let mut release_diag = None;
                            let mut wake_loop = false;
                            for effect in effects {
                                match effect {
                                    Effect::ReleaseExclusive => {
                                        // Run under the watchdog mutex so release is strictly ordered
                                        // against `request_keys`, `release_keys`, and surface `Drop`.
                                        release_diag = release();
                                        wake_loop = true;
                                    }
                                    Effect::NotifyWatchdog | Effect::SyncFocusReleased => {}
                                }
                            }
                            if wake_loop {
                                // Never invoke user diagnostic hooks or the event-loop waker while
                                // holding the watchdog mutex.
                                drop(guard);
                                if let Some(diag) = release_diag {
                                    eprintln!("rune: {}", diag.message);
                                    rune_core::diagnostic::emit(
                                        rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                                        rune_core::diagnostic::DiagnosticSeverity::Error,
                                        rune_core::diagnostic::DiagnosticCode::OverlayKeyboardWatchdogReleased,
                                        diag.window.as_deref(),
                                        &diag.message,
                                    );
                                }
                                wake();
                                guard = bg.lock_state();
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { shared, thread: Some(thread) })
    }

    /// Counts a heartbeat turn, then runs `send` and arms the watchdog under its mutex so an
    /// in-progress stall release always completes before a fresh exclusive-key request is queued.
    #[doc(hidden)] pub fn arm_with(&self, send: impl FnOnce()) {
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
            self.shared.notify_watchdog();
        }
    }

    /// Runs `send` and disarms the watchdog under its mutex so explicit key release or a switch
    /// away from exclusive interactivity never races an in-progress stall release.
    #[doc(hidden)] pub fn disarm_with(&self, send: impl FnOnce()) {
        let notify = {
            let mut state = self.shared.lock_state();
            send();
            self.shared
                .apply_locked(&mut state, Event::Disarm)
                .into_iter()
                .any(|effect| effect == Effect::NotifyWatchdog)
        };
        if notify {
            self.shared.notify_watchdog();
        }
    }

    /// Records one event-loop turn without locking.
    #[doc(hidden)] pub fn record_turn(&self) {
        self.shared.turns.fetch_add(1, Ordering::Release);
    }

    /// Publishes whether keyboard focus is inside a secure (password) field without locking.
    #[doc(hidden)] pub fn set_secure_focus(&self, secure: bool) {
        self.shared.secure_focus.store(secure, Ordering::Release);
    }

    /// Non-destructive check used by tests to observe that the state machine entered
    /// `State::Released`. Set under the watchdog mutex before `release()` runs and before the
    /// event-loop waker fires outside the mutex, so tests asserting a wakeup must poll both this
    /// flag and their wake counter.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_released_pending(&self) -> bool {
        self.shared.released_pending.load(Ordering::Acquire)
    }

    /// Number of times `InputSource::wait_readable` returned; used by tests to prove zero idle
    /// wakeups while no input arrives.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn poll_returns(&self) -> usize {
        self.shared.poll_returns.load(Ordering::Relaxed)
    }

    /// Returns `true` once after the watchdog released exclusive keys during a stall, so the
    /// resuming event loop can step keyboard focus even when the compositor sent no `leave`.
    #[doc(hidden)] pub fn take_released(&self) -> bool {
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
        self.shared.notify_watchdog();
        if let Some(handle) = self.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            handle.join().ok();
        }
    }
}
