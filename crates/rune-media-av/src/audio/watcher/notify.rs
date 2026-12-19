//! Coalescing off-thread waker dispatcher for native audio device watcher backends.
//!
//! Ensures arbitrary application wakers never execute while holding an OS audio callback lock
//! (such as PulseAudio's `pa_threaded_mainloop` lock), and that closing or dropping the dispatcher
//! never blocks on a synchronous `join()` that could deadlock against caller-held locks or
//! re-entrant drops from inside the waker itself.

use super::WatcherShared;
use crate::lock::lock;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

#[derive(Default)]
struct NotifyState {
    pending_gen: Option<u64>,
    closed: bool,
    teardown: Option<Box<dyn FnOnce() + Send>>,
}

/// Coalescing dispatcher owning a single detached notifier thread.
///
/// Callbacks enqueue wakes via [`notify`](Self::notify) under a short-lived leaf mutex. The
/// notifier thread invokes [`WatcherShared::wake`] with no locks held, suppressing further wakes
/// once [`close`](Self::close) or [`close_with`](Self::close_with) runs.
pub(super) struct WakeDispatcher {
    inner: Arc<(Mutex<NotifyState>, Condvar)>,
    shared: Arc<WatcherShared>,
}

impl WakeDispatcher {
    /// Spawns a dedicated detached notifier thread bound to `shared`.
    pub(super) fn spawn(shared: Arc<WatcherShared>) -> Result<Self, std::io::Error> {
        let inner = Arc::new((Mutex::new(NotifyState::default()), Condvar::new()));
        let thread_inner = Arc::clone(&inner);
        let thread_shared = Arc::clone(&shared);
        let _handle = thread::Builder::new()
            .name("rune-audio-notify".into())
            .spawn(move || run_notifier(&thread_inner, &thread_shared))?;
        Ok(Self { inner, shared })
    }

    /// Records `gen_id` as pending (coalescing any older unread generation) and wakes the notifier
    /// thread. No-op after shutdown.
    pub(super) fn notify(&self, gen_id: u64) {
        let (mu, cv) = &*self.inner;
        let mut state = lock(mu);
        if state.closed {
            return;
        }
        state.pending_gen = Some(gen_id);
        cv.notify_one();
    }

    /// Marks the dispatcher closed, clears the shared waker slot, and wakes the notifier thread to
    /// exit without blocking on `join()`.
    pub(super) fn close(&self) {
        self.shared.close();
        let (mu, cv) = &*self.inner;
        let mut state = lock(mu);
        state.closed = true;
        state.pending_gen = None;
        cv.notify_all();
    }

    /// Marks the dispatcher closed, clears the shared waker slot, and schedules `on_close` to run
    /// on the notifier thread immediately before it exits, without blocking on `join()`.
    ///
    /// Returns `Some(on_close)` only if the dispatcher was already closed before this call.
    pub(super) fn close_with(
        &self,
        on_close: Box<dyn FnOnce() + Send>,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        self.shared.close();
        let (mu, cv) = &*self.inner;
        let mut state = lock(mu);
        if state.closed {
            return Some(on_close);
        }
        state.closed = true;
        state.pending_gen = None;
        state.teardown = Some(on_close);
        cv.notify_all();
        None
    }
}

impl Drop for WakeDispatcher {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_notifier(inner: &(Mutex<NotifyState>, Condvar), shared: &WatcherShared) {
    let (mu, cv) = inner;
    let teardown = loop {
        let step = {
            let mut state = mu.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if state.closed {
                    break Err(state.teardown.take());
                }
                if let Some(gen_id) = state.pending_gen.take() {
                    break Ok(gen_id);
                }
                state = cv.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        match step {
            Ok(gen_id) => {
                let _ok = catch_unwind(AssertUnwindSafe(|| {
                    shared.wake(gen_id);
                }))
                .is_ok();
            }
            Err(on_close) => break on_close,
        }
    };
    if let Some(on_close) = teardown {
        let _ok = catch_unwind(AssertUnwindSafe(move || on_close())).is_ok();
    }
}
