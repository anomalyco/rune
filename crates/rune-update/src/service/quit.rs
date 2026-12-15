//! Quit-consent handoff and passive install-on-quit teardown for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

use crate::hooks::{HandoffKind, ProfileLease};
use crate::machine::{Attempt, Event};

use super::UpdaterService;

impl UpdaterService {
    /// Pending quit-consent attempt awaiting host decision when no [`super::QuitRequester`] was
    /// injected.
    pub fn pending_quit_consent(&self) -> Option<Attempt> {
        self.pending_quit_attempt
    }

    /// Delivers [`Event::QuitApproved`] for an awaiting quit-consent attempt.
    pub fn approve_quit(&mut self, attempt: Attempt) {
        if self.pending_quit_attempt == Some(attempt) {
            self.pending_quit_attempt = None;
        }
        self.dispatch(Event::QuitApproved(attempt));
    }

    /// Delivers [`Event::QuitCancelled`] for an awaiting quit-consent attempt.
    pub fn cancel_quit(&mut self, attempt: Attempt) {
        if self.pending_quit_attempt == Some(attempt) {
            self.pending_quit_attempt = None;
        }
        self.dispatch(Event::QuitCancelled(attempt));
    }

    /// Delivers [`Event::QuitDeferred`] for an awaiting quit-consent attempt.
    pub fn defer_quit(&mut self, attempt: Attempt) {
        if self.pending_quit_attempt == Some(attempt) {
            self.pending_quit_attempt = None;
        }
        self.dispatch(Event::QuitDeferred(attempt));
    }

    /// Called when the host application is quitting. Only launches passive install-on-quit when
    /// no relaunch handoff is active and a verified staged bundle sits idle in `Ready`.
    ///
    /// Latches `installs_on_quit()` to `true` across subsequent teardown calls, invokes
    /// [`crate::hooks::UpdateHooks::on_before_handoff`] synchronously on the caller thread, and
    /// runs `platform.install_on_quit()` on a dedicated background thread (`"rune-update-ioq"`)
    /// joined via [`Self::finish_quit`] or [`Self::take_quit_handle`].
    pub fn quitting(&mut self) -> bool {
        self.stopped.store(true, Ordering::Release);
        let mut started_ioq = false;
        if !self.install_on_quit_active
            && self.installs_on_quit()
            && self.hooks.holds_profile() != ProfileLease::NotHeld
            && let Some(platform) = self.platform.get().cloned()
        {
            self.install_on_quit_active = true;
            started_ioq = true;
            self.hooks.on_before_handoff(HandoffKind::InstallOnQuit);
            let platform_bg = platform.clone();
            match std::thread::Builder::new()
                .name("rune-update-ioq".to_owned())
                .spawn(move || platform_bg.install_on_quit())
            {
                Ok(handle) => self.quit_handle = Some(handle),
                Err(err) => {
                    self.hooks.on_log(
                        true,
                        &format!("failed to spawn install-on-quit thread ({err}); running inline"),
                    );
                    platform.install_on_quit();
                }
            }
        }
        self.dispatch(Event::Disposed);
        started_ioq
    }

    /// Joins the background `"rune-update-ioq"` install-on-quit worker thread, if running.
    pub fn finish_quit(&mut self) {
        if let Some(handle) = self.quit_handle.take() {
            handle.join().ok();
        }
    }

    /// Detaches and returns the background `"rune-update-ioq"` thread handle, if running.
    pub fn take_quit_handle(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.quit_handle.take()
    }
}
