/// Why the application was asked to quit or is quitting.
///
/// Read with [`quit_reason`] inside [`App::on_quit_request`](crate::App::on_quit_request),
/// [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason),
/// [`App::on_quit`](crate::App::on_quit), and [`App::on_close`](crate::App::on_close), or
/// received directly by [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QuitReason {
    /// Interactive user quit or app-initiated exit: ⌘Q, Dock Quit, the Quit menu item, closing
    /// the last main window, [`Tx::quit`](crate::Tx::quit),
    /// [`Tx::request_quit`](crate::Tx::request_quit),
    /// [`AppHandle::quit`](crate::AppHandle::quit),
    /// [`AppHandle::request_quit`](crate::AppHandle::request_quit),
    /// [`Tx::relaunch`](crate::Tx::relaunch),
    /// [`Tx::request_relaunch`](crate::Tx::request_relaunch),
    /// [`AppHandle::relaunch`](crate::AppHandle::relaunch), or
    /// [`AppHandle::request_relaunch`](crate::AppHandle::request_relaunch).
    User,
    /// An in-app software update is preparing to install and restart the application (for example
    /// via [`AppHandle::request_quit_then`](crate::AppHandle::request_quit_then) or
    /// [`Tx::request_quit_with_reason`](crate::Tx::request_quit_with_reason)).
    Update,
    /// The operating system is ending the login session, restarting, or shutting down (macOS
    /// logout, restart, or shutdown Apple Event; Windows `WM_QUERYENDSESSION` /
    /// `WM_ENDSESSION`).
    SessionEnd,
    /// The quit source could not be determined (for example an external termination event
    /// carrying an unrecognized quit reason, or a platform exit that supplies no reason).
    Unknown,
}

impl QuitReason {
    /// Returns `true` when the operating system is ending the session, restarting, or shutting down.
    pub const fn is_session_end(self) -> bool {
        matches!(self, Self::SessionEnd)
    }

    /// Returns `true` when the quit was initiated to install and apply an application update.
    pub const fn is_update(self) -> bool {
        matches!(self, Self::Update)
    }

    /// Combines an already-captured reason with a follow-up `Start` or duplicate quit request:
    /// priority is `SessionEnd > Update > User > Unknown`.
    #[doc(hidden)] pub const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (Self::SessionEnd, _) | (_, Self::SessionEnd) => Self::SessionEnd,
            (Self::Update, _) | (_, Self::Update) => Self::Update,
            (Self::User, _) | (_, Self::User) => Self::User,
            (Self::Unknown, Self::Unknown) => Self::Unknown,
        }
    }
}

/// What follows a quit's exit: nothing, or the app starting again (`Tx::relaunch`). A relaunch
/// asked during a quit outranks the plain exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)] pub enum After {
    Exit,
    Relaunch,
}

/// Consent-gated quit, relaunch, or cancellation asked from a handler or `poll` via [`Tx`](crate::Tx).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum QuitConsentTx {
    /// Ask live hosts' `App::on_quit_request` hooks before quitting or relaunching.
    Request { after: After, reason: QuitReason },
    /// Cancel a pending deferred quit or approved handoff (`Tx::cancel_quit`).
    Cancel,
}

impl QuitConsentTx {
    /// Folds a later handler's quit-consent request into this one: two `Request`s preserve the
    /// stronger `After` (`Relaunch > Exit`) and higher-priority [`QuitReason`]
    /// (`SessionEnd > Update > User > Unknown`); `Cancel` vs `Request` is last-call-wins.
    #[doc(hidden)] pub const fn merge(self, next: Self) -> Self {
        match (self, next) {
            (
                Self::Request { after: a1, reason: r1 },
                Self::Request { after: a2, reason: r2 },
            ) => {
                let after = match (a1, a2) {
                    (After::Relaunch, _) | (_, After::Relaunch) => After::Relaunch,
                    _ => After::Exit,
                };
                Self::Request { after, reason: r1.merge(r2) }
            }
            (_, other) => other,
        }
    }
}
