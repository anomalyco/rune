//! Quit-consent handoff and passive install-on-quit teardown for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

use crate::hooks::{HandoffKind, ProfileLease};
use crate::machine::{Attempt, Event, State};

use super::UpdaterService;
use super::worker::{InstallOrigin, QuitRequesterWithOrigin};

impl UpdaterService {
    /// Pending quit-consent attempt awaiting host decision when no [`super::QuitRequester`] was
    /// injected.
    pub fn pending_quit_consent(&self) -> Option<Attempt> {
        self.pending_quit_attempt
    }

    /// Whether the currently pending quit-consent attempt was triggered manually or automatically,
    /// or `None` when no quit consent is awaiting a decision.
    pub fn pending_quit_consent_origin(&self) -> Option<InstallOrigin> {
        self.pending_quit_attempt
            .map(|_| self.current_install_origin())
    }

    /// Installs or replaces the quit-consent callback with one that also receives
    /// [`InstallOrigin`], without changing [`Self::start`]'s signature.
    pub fn set_quit_requester_with_origin(&mut self, requester: Option<QuitRequesterWithOrigin>) {
        self.quit_requester = requester;
    }

    pub(super) fn current_install_origin(&self) -> InstallOrigin {
        match &self.state {
            State::Installing { info, .. }
                if !info.installs.is_empty()
                    && info.installs.iter().all(|w| self.own.contains(w)) =>
            {
                InstallOrigin::Automatic
            }
            _ => InstallOrigin::Manual,
        }
    }

    /// Delivers [`Event::QuitApproved`] for an awaiting quit-consent attempt.
    pub fn approve_quit(&mut self, attempt: Attempt) {
        self.dispatch(Event::QuitApproved(attempt));
    }

    /// Delivers [`Event::QuitCancelled`] for an awaiting quit-consent attempt.
    pub fn cancel_quit(&mut self, attempt: Attempt) {
        self.dispatch(Event::QuitCancelled(attempt));
    }

    /// Delivers [`Event::QuitDeferred`] for an awaiting quit-consent attempt.
    pub fn defer_quit(&mut self, attempt: Attempt) {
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
