//! Final Android Activity teardown (`Activity.onDestroy()`, abandoned parked hosts, and host
//! replacement): runs `App::on_quit`, bounded `App::on_quit_cleanup`, and visible `App::on_close`
//! hooks under a scoped `quitting() == true` context before releasing all pages.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::QuitReason;
use crate::quit::cleanup::CleanupBarrier;
use crate::quit::{ScopedQuit, with_scoped_quit};

use super::PageStack;

/// Maximum wall-clock time Android final destruction (`Activity.onDestroy()`) waits for
/// registered [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) tokens before closing the
/// shared barrier and finishing teardown. Keeps synchronous UI-thread teardown well below
/// Android's ANR threshold even when a cross-platform app configures a longer desktop timeout.
pub(crate) const ANDROID_QUIT_CLEANUP_MAX_WAIT: Duration = Duration::from_secs(2);

/// Outcome of waiting for Android `on_quit_cleanup` tokens during final Activity destruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum AndroidQuitCleanupOutcome {
    /// No live page had an `on_quit_cleanup` hook registered.
    NoHooks,
    /// Every registered `on_quit_cleanup` token finished or dropped within the wait budget.
    Completed,
    /// The bounded wait budget expired before every token completed; the barrier was closed so
    /// late worker completions remain harmless no-ops.
    TimedOut,
}

impl PageStack {
    /// Runs `App::on_quit`, bounded `App::on_quit_cleanup` (capped at
    /// [`ANDROID_QUIT_CLEANUP_MAX_WAIT`]), and `App::on_close` (top-to-bottom on visible pages)
    /// under `quitting() == true` and `quit_reason() == Some(QuitReason::Unknown)`, then drops
    /// every page.
    ///
    /// Idempotent: calling `shutdown` a second time (for example from `Host::drop` after
    /// `take_bridge_for_shutdown`) is a no-op once all slots have been cleared.
    pub(crate) fn shutdown(&mut self) {
        let _ = self.shutdown_with_cleanup_cap(ANDROID_QUIT_CLEANUP_MAX_WAIT);
    }

    pub(crate) fn shutdown_with_cleanup_cap(
        &mut self,
        cleanup_cap: Duration,
    ) -> AndroidQuitCleanupOutcome {
        if self.slots.is_empty() && self.visible_stack.is_empty() {
            self.pending_saved_states.clear();
            self.handle_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return AndroidQuitCleanupOutcome::NoHooks;
        }
        with_scoped_quit(ScopedQuit::Quitting(QuitReason::Unknown), || {
            self.shutdown_scoped(cleanup_cap)
        })
    }

    fn shutdown_scoped(&mut self, cleanup_cap: Duration) -> AndroidQuitCleanupOutcome {
        let env = self.env.clone();
        let wake = self.waker.clone();

        // 1. Collect cleanup hooks & maximum registered timeout across all live pages (including
        //    hidden `keep_running` pages) before hooks run.
        let mut cleanup_slots = Vec::new();
        let mut max_timeout = Duration::ZERO;
        for (slot, page_opt) in self.slots.iter().enumerate() {
            if let Some(page) = page_opt.as_deref()
                && let Some(timeout) = page.quit_cleanup_timeout()
            {
                cleanup_slots.push(slot);
                max_timeout = max_timeout.max(timeout);
            }
        }

        // 2. Run synchronous `App::on_quit` across all live pages in registration order.
        for page in self.slots.iter_mut().flatten() {
            page.run_on_quit(env.clone(), &wake);
        }

        // 3. Run bounded `App::on_quit_cleanup` across all registered live pages sharing one
        //    `CleanupBarrier` and one ANR-safe wait ceiling.
        let outcome = if cleanup_slots.is_empty() {
            AndroidQuitCleanupOutcome::NoHooks
        } else {
            let signal = Arc::new((Mutex::new(false), Condvar::new()));
            let wake_signal = Arc::clone(&signal);
            let barrier = CleanupBarrier::new(
                cleanup_slots.len(),
                Some(Arc::new(move || {
                    let (done, cvar) = &*wake_signal;
                    *done.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cvar.notify_all();
                })),
            );
            let tokens = barrier.tokens(cleanup_slots.len());
            for (slot, token) in cleanup_slots.into_iter().zip(tokens) {
                if let Some(Some(page)) = self.slots.get_mut(slot) {
                    page.run_on_quit_cleanup(token, env.clone(), &wake);
                }
            }
            let wait_budget = max_timeout.min(cleanup_cap);
            let completed = if barrier.remaining() == 0 {
                true
            } else if wait_budget.is_zero() {
                false
            } else {
                let deadline = Instant::now() + wait_budget;
                let (done, cvar) = &*signal;
                let mut guard = done.lock().unwrap_or_else(|e| e.into_inner());
                while !*guard && barrier.remaining() > 0 {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    let (next_guard, wait_res) = cvar
                        .wait_timeout(guard, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                    if wait_res.timed_out() {
                        break;
                    }
                }
                *guard || barrier.remaining() == 0
            };
            barrier.close();
            if completed {
                AndroidQuitCleanupOutcome::Completed
            } else {
                AndroidQuitCleanupOutcome::TimedOut
            }
        };

        // 4. Close visible pages top-to-bottom (with `quitting() == true`), then cancel any
        //    pending async requests on remaining hidden `keep_running` pages.
        let visible = std::mem::take(&mut self.visible_stack);
        for &slot in visible.iter().rev() {
            if let Some(Some(page)) = self.slots.get_mut(slot) {
                page.cancel_frame_captures(crate::CaptureError::WindowClosed);
                page.cancel_file_dialogs();
                page.cancel_user_presence();
                page.run_on_close(env.clone(), &wake);
                page.mark_closed();
            }
        }
        for (slot, page_opt) in self.slots.iter_mut().enumerate() {
            if !visible.contains(&slot)
                && let Some(page) = page_opt.as_mut()
            {
                page.cancel_frame_captures(crate::CaptureError::WindowClosed);
                page.cancel_file_dialogs();
                page.cancel_user_presence();
                page.mark_closed();
            }
        }
        #[cfg(target_os = "android")]
        {
            self.pending_pick_owner = None;
            self.pending_presence_owner = None;
        }
        self.slots.clear();
        self.pending_saved_states.clear();
        self.handle_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
        outcome
    }
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod quit_tests;