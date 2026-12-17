//! Windows idle-inhibit backend using `SetThreadExecutionState` on a dedicated process-wide
//! worker thread.
//!
//! `SetThreadExecutionState` has thread affinity (each thread holds its own continuous mask).
//! Routing all window display holds and standalone [`KeepAwakeGuard`](super::KeepAwakeGuard)
//! leases through one lazily spawned worker thread backed by
//! [`DualRefCountState`](super::machine::DualRefCountState) gives:
//! - Independent `System` and `Display` reference counts across every thread in the process.
//! - `System`-only holds (`ES_CONTINUOUS | ES_SYSTEM_REQUIRED`) without asserting
//!   `ES_DISPLAY_REQUIRED`, so monitors dim, sleep, and lock normally.
//! - Atomic downgrade from `Display` (`ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED`)
//!   to `System` (`ES_CONTINUOUS | ES_SYSTEM_REQUIRED`) when the last display hold releases while
//!   a system hold remains active.
//! - Bounded retry on release/downgrade and automatic kernel cleanup on process exit.

use super::machine::EffectiveLevel;

/// Win32 `ES_SYSTEM_REQUIRED` (`0x0000_0001`).
#[doc(hidden)] pub const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
/// Win32 `ES_DISPLAY_REQUIRED` (`0x0000_0002`).
#[doc(hidden)] pub const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
/// Win32 `ES_CONTINUOUS` (`0x8000_0000`).
#[doc(hidden)] pub const ES_CONTINUOUS: u32 = 0x8000_0000;

/// Returns the `EXECUTION_STATE` flags passed to `SetThreadExecutionState` for `level`.
///
/// [`EffectiveLevel::System`] intentionally omits `ES_DISPLAY_REQUIRED` so the display may dim,
/// turn off, and lock normally while idle system sleep is prevented.
#[doc(hidden)] pub const fn execution_state_for_level(level: EffectiveLevel) -> u32 {
    match level {
        EffectiveLevel::None => ES_CONTINUOUS,
        EffectiveLevel::System => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
        EffectiveLevel::Display => ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
    }
}

/// Returns the `EXECUTION_STATE` flags passed to `SetThreadExecutionState` for a boolean window
/// display `keep_awake` toggle.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn execution_state_flags(keep_awake: bool) -> u32 {
    if keep_awake {
        execution_state_for_level(EffectiveLevel::Display)
    } else {
        execution_state_for_level(EffectiveLevel::None)
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod imp {
    use std::sync::{Mutex, OnceLock, mpsc};

    use rune_win32::Win32::System::Power::{
        ES_CONTINUOUS as WIN_ES_CONTINUOUS,
        ES_DISPLAY_REQUIRED as WIN_ES_DISPLAY_REQUIRED,
        ES_SYSTEM_REQUIRED as WIN_ES_SYSTEM_REQUIRED,
        SetThreadExecutionState,
    };

    use super::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, execution_state_for_level,
    };
    use crate::platform::idle_inhibit::KeepAwakeScope;
    use crate::platform::idle_inhibit::machine::{
        DualRefCountEffect, DualRefCountEvent, DualRefCountState, EffectiveLevel,
        step_dual_refcount,
    };

    const _: () = {
        assert!(ES_CONTINUOUS == WIN_ES_CONTINUOUS);
        assert!(ES_DISPLAY_REQUIRED == WIN_ES_DISPLAY_REQUIRED);
        assert!(ES_SYSTEM_REQUIRED == WIN_ES_SYSTEM_REQUIRED);
    };

    const RELEASE_RETRIES: u8 = 2;

    struct WorkerReq {
        flags: u32,
        retries: u8,
        reply: mpsc::SyncSender<bool>,
    }

    struct SharedWorker {
        state: Mutex<DualRefCountState>,
        tx: OnceLock<Option<mpsc::Sender<WorkerReq>>>,
    }

    static WORKER: SharedWorker = SharedWorker {
        state: Mutex::new(DualRefCountState::new()),
        tx: OnceLock::new(),
    };

    fn sender() -> Option<&'static mpsc::Sender<WorkerReq>> {
        WORKER
            .tx
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<WorkerReq>();
                let spawned = std::thread::Builder::new()
                    .name("rune-keep-awake".into())
                    .spawn(move || run_worker(rx));
                spawned.ok().map(|_| tx)
            })
            .as_ref()
    }

    fn run_worker(rx: mpsc::Receiver<WorkerReq>) {
        while let Ok(req) = rx.recv() {
            let mut ok = false;
            for attempt in 0..=req.retries {
                if attempt > 0 {
                    std::thread::yield_now();
                }
                // SAFETY: `SetThreadExecutionState` is a thread-local Win32 power API with no
                // pointer parameters; calling it solely on this dedicated worker thread preserves
                // thread affinity regardless of which thread acquires or drops a `Win32Guard`.
                if unsafe { SetThreadExecutionState(req.flags) } != 0 {
                    ok = true;
                    break;
                }
            }
            req.reply.send(ok).ok();
        }
        // SAFETY: `SetThreadExecutionState(ES_CONTINUOUS)` clears this worker thread's continuous
        // display/system sleep requirement if the channel closes before process exit.
        let _prev = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }

    fn apply_level(level: EffectiveLevel, retries: u8) -> Result<(), &'static str> {
        let Some(tx) = sender() else {
            return Err("could not start Windows keep-awake worker thread");
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let req = WorkerReq {
            flags: execution_state_for_level(level),
            retries,
            reply: reply_tx,
        };
        tx.send(req).map_err(|_| "Windows keep-awake worker thread stopped")?;
        match reply_rx.recv() {
            Ok(true) => Ok(()),
            Ok(false) => Err("SetThreadExecutionState failed"),
            Err(_) => Err("Windows keep-awake worker thread exited"),
        }
    }

    /// Thread-safe RAII hold contributing one reference to the shared Windows
    /// `SetThreadExecutionState` worker for its [`KeepAwakeScope`].
    #[doc(hidden)] pub struct Win32Guard {
        scope: KeepAwakeScope,
        active: bool,
    }

    impl Win32Guard {
        /// Acquires a display-awake hold for window-scoped [`super::super::IdleInhibit`].
        #[doc(hidden)] pub fn acquire() -> Result<Self, &'static str> {
            Self::acquire_scope(KeepAwakeScope::Display)
        }

        /// Acquires a hold for `scope` (`System` or `Display`).
        #[doc(hidden)] pub fn acquire_scope(scope: KeepAwakeScope) -> Result<Self, &'static str> {
            // Hold `WORKER.state` across the microsecond worker round-trip so concurrent
            // acquires and releases never reorder `SetThreadExecutionState` transitions.
            let mut state = crate::sync::lock_unpoisoned(&WORKER.state);
            let mut next_level = None;
            for effect in step_dual_refcount(&mut state, DualRefCountEvent::Acquire(scope)) {
                let DualRefCountEffect::SetLevel(level) = effect;
                next_level = Some(level);
            }
            if let Some(level) = next_level
                && let Err(err) = apply_level(level, 0)
            {
                let _effects =
                    step_dual_refcount(&mut state, DualRefCountEvent::AcquireFailed(scope));
                return Err(err);
            }
            Ok(Self { scope, active: true })
        }

        /// Releases this guard's reference immediately (idempotent).
        #[doc(hidden)] pub fn release(&mut self) {
            if !std::mem::take(&mut self.active) {
                return;
            }
            let mut state = crate::sync::lock_unpoisoned(&WORKER.state);
            let mut next_level = None;
            for effect in step_dual_refcount(&mut state, DualRefCountEvent::Release(self.scope)) {
                let DualRefCountEffect::SetLevel(level) = effect;
                next_level = Some(level);
            }
            if let Some(level) = next_level {
                // Best-effort retry on release/downgrade; during process teardown the OS clears
                // the worker thread's execution state automatically.
                apply_level(level, RELEASE_RETRIES).ok();
            }
        }
    }

    impl Drop for Win32Guard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_counts() -> (usize, usize) {
        let state = crate::sync::lock_unpoisoned(&WORKER.state);
        (state.system_count(), state.display_count())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn thread_refcount() -> usize {
        active_counts().1
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use imp::Win32Guard;
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[doc(hidden)] pub use imp::{active_counts, thread_refcount};
