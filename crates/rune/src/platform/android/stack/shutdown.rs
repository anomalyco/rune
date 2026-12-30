//! Final Android Activity teardown (`Activity.onDestroy()`, abandoned parked hosts, and host
//! replacement): runs synchronous `App::on_quit` across all live pages and `App::on_close` on
//! visible pages under a scoped `quitting() == true` context before releasing all pages.
//!
//! Asynchronous [`App::on_quit_cleanup`](crate::App::on_quit_cleanup) hooks are intentionally
//! skipped on Android `Activity.onDestroy()` so teardown never blocks the Android UI thread on a
//! background barrier (matching desktop `QuitReason::SessionEnd`, iOS, and web).

use crate::QuitReason;
use crate::quit::{ScopedQuit, with_scoped_quit};

use super::PageStack;

impl PageStack {
    /// Runs synchronous `App::on_quit` across all live pages (including hidden `keep_running`
    /// pages) and `App::on_close` top-to-bottom on visible pages under `quitting() == true` and
    /// `quit_reason() == Some(QuitReason::Unknown)`, then drops every page.
    ///
    /// Skips asynchronous `App::on_quit_cleanup` so Android's synchronous `Activity.onDestroy()`
    /// never blocks the UI thread. Idempotent once all slots have been cleared (for example when
    /// `Host::drop` runs after `take_bridge_for_shutdown`).
    pub(crate) fn shutdown(&mut self) {
        if self.slots.is_empty() && self.visible_stack.is_empty() {
            self.cancel_active_share();
            self.pending_saved_states.clear();
            self.handle_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        }
        with_scoped_quit(ScopedQuit::Quitting(QuitReason::Unknown), || {
            self.shutdown_scoped();
        });
    }

    fn shutdown_scoped(&mut self) {
        let env = self.env.clone();
        let wake = self.waker.clone();

        // 1. Run synchronous `App::on_quit` across all live pages in registration order (including
        //    hidden `keep_running` pages).
        for page in self.slots.iter_mut().flatten() {
            page.run_on_quit(env.clone(), &wake);
        }

        // 2. Close visible pages top-to-bottom (with `quitting() == true`), then cancel pending
        //    async requests on any remaining hidden `keep_running` pages.
        let visible = std::mem::take(&mut self.visible_stack);
        for &slot in visible.iter().rev() {
            if let Some(Some(page)) = self.slots.get_mut(slot) {
                page.cancel_frame_captures(crate::CaptureError::WindowClosed);
                page.cancel_file_dialogs();
                page.cancel_user_presence();
                page.cancel_payments();
                page.cancel_shares();
                page.cancel_auth_sessions();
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
                page.cancel_payments();
                page.cancel_shares();
                page.cancel_auth_sessions();
                page.mark_closed();
            }
        }
        self.cancel_active_share();
        #[cfg(target_os = "android")]
        {
            self.pending_pick_owner = None;
            self.pending_presence_owner = None;
            self.pending_payment_owner = None;
        }
        self.slots.clear();
        self.pending_saved_states.clear();
        self.handle_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(test)]
#[path = "quit_tests.rs"]
mod quit_tests;