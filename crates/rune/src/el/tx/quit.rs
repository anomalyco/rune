//! `Tx`'s application quit, relaunch, and consent-gated quit requests:
//! unconditional [`Tx::quit`] / [`Tx::relaunch`], consent-gated [`Tx::request_quit`] /
//! [`Tx::request_quit_with_reason`] / [`Tx::request_relaunch`] /
//! [`Tx::request_relaunch_with_reason`], and [`Tx::cancel_quit`].

#![forbid(unsafe_code)]

use crate::{QuitReason, Tx};

use super::Shell;

/// Consent-gated quit, relaunch, or cancellation asked from a handler or `poll` via [`Tx`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitConsentTx {
    /// Ask live hosts' `App::on_quit_request` hooks before quitting or relaunching.
    Request { after: crate::quit::After, reason: QuitReason },
    /// Cancel a pending deferred quit or approved handoff (`Tx::cancel_quit`).
    Cancel,
}

impl QuitConsentTx {
    /// Folds a later handler's quit-consent request into this one: two `Request`s preserve the
    /// stronger `After` (`Relaunch > Exit`) and higher-priority [`QuitReason`]
    /// (`SessionEnd > Update > User > Unknown`); `Cancel` vs `Request` is last-call-wins.
    pub(crate) const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (
                Self::Request { after: a1, reason: r1 },
                Self::Request { after: a2, reason: r2 },
            ) => {
                let after = match (a1, a2) {
                    (crate::quit::After::Relaunch, _) | (_, crate::quit::After::Relaunch) => {
                        crate::quit::After::Relaunch
                    }
                    _ => crate::quit::After::Exit,
                };
                Self::Request { after, reason: r1.merge(r2) }
            }
            (_, other) => other,
        }
    }
}

impl Tx {
    /// Quit the app after this handler, whether or not it keeps running without a window. Every
    /// open window's `App::on_quit` runs as it ends; no `on_close` does.
    ///
    /// Bypasses `App::on_quit_request` when idle. If a prior consent-gated `request_relaunch` was
    /// deferred, calling `Tx::quit()` upgrades the exit into a relaunch; if a prior
    /// [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then) handoff was deferred
    /// by another dirty window, calling `Tx::quit()` after saving resumes consent checking across
    /// remaining windows before firing the handoff decision callback.
    pub fn quit(&mut self) {
        let cold = self.cold_mut();
        cold.shell = cold.shell.max(Some(Shell::Quit));
    }

    /// Quit the app as [`Tx::quit`] does, then start it again, with the same arguments, once
    /// this process has exited, as Electron's `app.relaunch()` and `app.quit()` do: a menu's
    /// Restart, or an update put in place. A system shutdown or logoff that ends the app first
    /// doesn't start it again.
    pub fn relaunch(&mut self) {
        self.cold_mut().shell = Some(Shell::Relaunch);
    }

    /// Request an application quit routed through every live window's
    /// [`App::on_quit_request`](crate::App::on_quit_request) hook with [`QuitReason::User`].
    ///
    /// If no window registers `on_quit_request`, or all hooks return [`QuitResponse::Quit`](crate::QuitResponse::Quit)
    /// / [`QuitResponse::Allow`](crate::QuitResponse::Allow), the app quits cleanly (preserving
    /// any pending deferred `relaunch` or `request_quit_then` handoff). If any window returns
    /// [`QuitResponse::Defer`](crate::QuitResponse::Defer), the app stays open so its
    /// confirmation dialog can run.
    pub fn request_quit(&mut self) {
        self.request_quit_with_reason(QuitReason::User);
    }

    /// Like [`Tx::request_quit`], passing an explicit [`QuitReason`] (for example
    /// [`QuitReason::Update`]) to [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason)
    /// and [`rune::quit_reason`](crate::quit_reason).
    pub fn request_quit_with_reason(&mut self, reason: QuitReason) {
        let next = QuitConsentTx::Request { after: crate::quit::After::Exit, reason };
        let cold = self.cold_mut();
        cold.quit_consent = Some(match cold.quit_consent {
            Some(prev) => prev.merge(next),
            None => next,
        });
    }

    /// Request an application quit followed by a relaunch, routed through every live window's
    /// [`App::on_quit_request`](crate::App::on_quit_request) hook with [`QuitReason::User`].
    ///
    /// If a dirty window defers and later calls [`Tx::request_quit`] or [`Tx::quit`], the pending
    /// relaunch intent is preserved so the app relaunches once all windows allow.
    pub fn request_relaunch(&mut self) {
        self.request_relaunch_with_reason(QuitReason::User);
    }

    /// Like [`Tx::request_relaunch`], passing an explicit [`QuitReason`] (for example
    /// [`QuitReason::Update`]).
    pub fn request_relaunch_with_reason(&mut self, reason: QuitReason) {
        let next = QuitConsentTx::Request { after: crate::quit::After::Relaunch, reason };
        let cold = self.cold_mut();
        cold.quit_consent = Some(match cold.quit_consent {
            Some(prev) => prev.merge(next),
            None => next,
        });
    }

    /// Cancels a pending deferred quit/relaunch/update-handoff request (for example when the user
    /// clicks "Cancel" in an unsaved-changes confirmation dialog), returning quit consent to idle
    /// and invoking any pending [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then)
    /// callback with `false`.
    pub fn cancel_quit(&mut self) {
        self.cold_mut().quit_consent = Some(QuitConsentTx::Cancel);
    }
}