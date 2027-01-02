//! Forwarding of app- and window-level [`Tx`] side-effect requests from shared-state popup
//! `RuntimeCore`s (`PopupHost::open_shared`) to their owning parent window's `Tx` (#14056).
//!
//! Capturing raw requests before the popup's own `RuntimeCore` latches or executes them preserves
//! callbacks (`open_url_then`, `open_paths_with_then`, `trash_paths`, file dialogs, `share`, auth,
//! user presence, payments), parent wakers, Wayland activation-token deferral, headless recording
//! (`take_url_requests`, `take_path_requests`, `take_shell_request`), and requests issued in the
//! same handler that closes the popup. `Shell::Close` intentionally stays on the popup so
//! `Tx::close_window` continues to dismiss only the popup.

use std::fmt;
use std::num::NonZeroU64;
use std::path::PathBuf;

use crate::el::{RemoteNotificationRequest, SharedWindowRequest, Shell, WindowTxRequest};
use crate::runtime::RuntimeCore;
use crate::runtime::frame::EndOfFrameRequests;
use crate::{AppHideRequest, Haptic, Tx};

/// App- and window-level [`Tx`] requests captured from one or more shared-state popups awaiting
/// replay onto the owning parent window's [`Tx`].
#[derive(Default)]
#[doc(hidden)]
pub struct SharedPopupRequests {
    shell: Option<Shell>,
    quit_consent: Option<crate::quit::QuitConsentTx>,
    open_urls: Vec<crate::open_url::Link>,
    open_paths: Vec<crate::open_path::PathRequest>,
    open_with_paths: Vec<crate::open_path::OpenWithCall>,
    trash_paths: Vec<crate::open_path::TrashCall>,
    quick_look_paths: Vec<PathBuf>,
    url_schemes: Vec<crate::open_url::scheme::Request>,
    remote_notifications: Option<RemoteNotificationRequest>,
    file_dialogs: Vec<rune_el::file_dialog::Call>,
    shares: Vec<rune_el::share::Call>,
    auth_sessions: Vec<rune_el::auth_session::Call>,
    user_presence: Vec<rune_el::user_presence::Call>,
    payments: Vec<rune_el::pay::Call>,
    shared_windows: Vec<SharedWindowRequest>,
    in_window: Vec<WindowTxRequest>,
    focus_window: Option<(NonZeroU64, String)>,
    app_hide: Option<(NonZeroU64, AppHideRequest)>,
    haptics: Vec<Haptic>,
}

impl fmt::Debug for SharedPopupRequests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedPopupRequests")
            .field("shell", &self.shell)
            .field("open_urls", &self.open_urls.len())
            .field("open_paths", &self.open_paths.len())
            .field("file_dialogs", &self.file_dialogs.len())
            .finish_non_exhaustive()
    }
}

#[inline]
fn merge_ordered<T>(dst: &mut Option<(NonZeroU64, T)>, next: Option<(NonZeroU64, T)>) {
    let Some((order, value)) = next else { return };
    if dst.as_ref().is_none_or(|(prev, _)| order >= *prev) {
        *dst = Some((order, value));
    }
}

#[inline]
fn merge_quit_consent(
    dst: &mut Option<crate::quit::QuitConsentTx>,
    next: Option<crate::quit::QuitConsentTx>,
) {
    if let Some(next) = next {
        *dst = Some(match *dst {
            Some(prev) => prev.merge(next),
            None => next,
        });
    }
}

impl SharedPopupRequests {
    /// Appends `other` after `self`, preserving call order and monotonic/precedence rules.
    pub fn extend(&mut self, other: Self) {
        self.shell = self.shell.max(other.shell);
        merge_quit_consent(&mut self.quit_consent, other.quit_consent);
        self.open_urls.extend(other.open_urls);
        self.open_paths.extend(other.open_paths);
        self.open_with_paths.extend(other.open_with_paths);
        self.trash_paths.extend(other.trash_paths);
        self.quick_look_paths.extend(other.quick_look_paths);
        self.url_schemes.extend(other.url_schemes);
        if other.remote_notifications.is_some() {
            self.remote_notifications = other.remote_notifications;
        }
        self.file_dialogs.extend(other.file_dialogs);
        self.shares.extend(other.shares);
        self.auth_sessions.extend(other.auth_sessions);
        self.user_presence.extend(other.user_presence);
        self.payments.extend(other.payments);
        self.shared_windows.extend(other.shared_windows);
        self.in_window.extend(other.in_window);
        merge_ordered(&mut self.focus_window, other.focus_window);
        merge_ordered(&mut self.app_hide, other.app_hide);
        self.haptics.extend(other.haptics);
    }

    /// Replays all captured requests onto the owning parent window's [`Tx`].
    pub fn push_into_tx(self, tx: &mut Tx) {
        let cold = tx.cold_mut();
        cold.shell = cold.shell.max(self.shell);
        merge_quit_consent(&mut cold.quit_consent, self.quit_consent);
        cold.open_urls.extend(self.open_urls);
        cold.open_paths.extend(self.open_paths);
        cold.open_with_paths.extend(self.open_with_paths);
        cold.trash_paths.extend(self.trash_paths);
        cold.quick_look_paths.extend(self.quick_look_paths);
        cold.url_schemes.extend(self.url_schemes);
        if self.remote_notifications.is_some() {
            cold.remote_notifications = self.remote_notifications;
        }
        cold.file_dialogs.extend(self.file_dialogs);
        cold.shares.extend(self.shares);
        cold.auth_sessions.extend(self.auth_sessions);
        cold.user_presence.extend(self.user_presence);
        cold.payments.extend(self.payments);
        cold.shared_windows.extend(self.shared_windows);
        cold.in_window.extend(self.in_window);
        merge_ordered(&mut cold.focus_window, self.focus_window);
        merge_ordered(&mut cold.app_hide, self.app_hide);
        cold.haptics.extend(self.haptics);
    }

    /// Rejects any queued `Tx::open_shared_window` handles when the parent window closes before
    /// the captured batch could be flushed.
    pub fn reject_on_parent_close(&self) {
        if !self.shared_windows.is_empty() {
            crate::runtime::host_hooks::reject_shared_window_requests(
                &self.shared_windows,
                "parent window is closed",
            );
        }
    }
}

impl RuntimeCore {
    /// Enables forwarding of app- and window-level [`Tx`] side-effect requests from this shared
    /// popup's `RuntimeCore` to its owning parent window, and mirrors the parent's
    /// `open_urls_natively` flag so synchronous platform checks (such as `Tx::quick_look_path`)
    /// match the parent window.
    #[doc(hidden)]
    pub fn enable_shared_popup_request_forwarding(&mut self, open_urls_natively: bool) {
        self.enable_shared_popup_focus();
        if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
            sp.forward_requests = true;
        }
        self.host.open_urls_natively = open_urls_natively;
    }

    /// Takes any app- and window-level [`Tx`] requests captured on this shared popup since the
    /// previous drain.
    #[inline]
    #[doc(hidden)]
    pub fn take_shared_popup_requests(&mut self) -> Option<Box<SharedPopupRequests>> {
        self.kbd.shared_popup.as_deref_mut()?.forwarded.take()
    }

    /// Moves forwardable app- and window-level requests out of `tx` before a shared popup's own
    /// `latch_after_picks_cold` consumes them. `Shell::Close` stays in `tx` to dismiss the popup.
    #[inline]
    pub(crate) fn capture_shared_popup_tx_requests(&mut self, tx: &mut Tx) {
        if !self.kbd.shared_popup.as_deref().is_some_and(|sp| sp.forward_requests) {
            return;
        }
        self.capture_shared_popup_tx_requests_cold(tx);
    }

    #[cold]
    #[inline(never)]
    fn capture_shared_popup_tx_requests_cold(&mut self, tx: &mut Tx) {
        let Some(cold) = tx.cold.as_deref_mut() else { return };
        let app_shell = matches!(cold.shell, Some(Shell::Quit | Shell::Relaunch));
        let any = app_shell
            || cold.quit_consent.is_some()
            || !cold.open_urls.is_empty()
            || !cold.open_paths.is_empty()
            || !cold.open_with_paths.is_empty()
            || !cold.trash_paths.is_empty()
            || !cold.quick_look_paths.is_empty()
            || !cold.url_schemes.is_empty()
            || cold.remote_notifications.is_some()
            || !cold.file_dialogs.is_empty()
            || !cold.shares.is_empty()
            || !cold.auth_sessions.is_empty()
            || !cold.user_presence.is_empty()
            || !cold.payments.is_empty()
            || !cold.shared_windows.is_empty()
            || !cold.in_window.is_empty()
            || cold.focus_window.is_some()
            || cold.app_hide.is_some()
            || !cold.haptics.is_empty();
        if !any {
            return;
        }
        let Some(sp) = self.kbd.shared_popup.as_deref_mut() else { return };
        let dst = sp.forwarded.get_or_insert_with(Default::default);
        if app_shell {
            dst.shell = dst.shell.max(cold.shell.take());
        }
        merge_quit_consent(&mut dst.quit_consent, cold.quit_consent.take());
        dst.open_urls.extend(std::mem::take(&mut cold.open_urls));
        dst.open_paths.extend(std::mem::take(&mut cold.open_paths));
        dst.open_with_paths.extend(std::mem::take(&mut cold.open_with_paths));
        dst.trash_paths.extend(std::mem::take(&mut cold.trash_paths));
        dst.quick_look_paths.extend(std::mem::take(&mut cold.quick_look_paths));
        dst.url_schemes.extend(std::mem::take(&mut cold.url_schemes));
        if let Some(req) = cold.remote_notifications.take() {
            dst.remote_notifications = Some(req);
        }
        dst.file_dialogs.extend(std::mem::take(&mut cold.file_dialogs));
        dst.shares.extend(std::mem::take(&mut cold.shares));
        dst.auth_sessions.extend(std::mem::take(&mut cold.auth_sessions));
        dst.user_presence.extend(std::mem::take(&mut cold.user_presence));
        dst.payments.extend(std::mem::take(&mut cold.payments));
        dst.shared_windows.extend(std::mem::take(&mut cold.shared_windows));
        dst.in_window.extend(std::mem::take(&mut cold.in_window));
        merge_ordered(&mut dst.focus_window, cold.focus_window.take());
        merge_ordered(&mut dst.app_hide, cold.app_hide.take());
        dst.haptics.extend(std::mem::take(&mut cold.haptics));
    }

    /// Moves forwardable end-of-frame requests out of `end_of_frame` before a shared popup's own
    /// `deliver_end_of_frame_requests_cold` runs them against the popup's `RuntimeCore`.
    #[inline]
    pub(crate) fn capture_shared_popup_end_of_frame(&mut self, end_of_frame: &mut EndOfFrameRequests) {
        if !self.kbd.shared_popup.as_deref().is_some_and(|sp| sp.forward_requests) {
            return;
        }
        let any = !end_of_frame.open_urls.is_empty()
            || !end_of_frame.open_paths.is_empty()
            || !end_of_frame.open_with_paths.is_empty()
            || !end_of_frame.trash_paths.is_empty()
            || !end_of_frame.quick_look_paths.is_empty()
            || !end_of_frame.haptics.is_empty();
        if !any {
            return;
        }
        let Some(sp) = self.kbd.shared_popup.as_deref_mut() else { return };
        let dst = sp.forwarded.get_or_insert_with(Default::default);
        dst.open_urls.extend(std::mem::take(&mut end_of_frame.open_urls));
        dst.open_paths.extend(std::mem::take(&mut end_of_frame.open_paths));
        dst.open_with_paths.extend(std::mem::take(&mut end_of_frame.open_with_paths));
        dst.trash_paths.extend(std::mem::take(&mut end_of_frame.trash_paths));
        dst.quick_look_paths.extend(std::mem::take(&mut end_of_frame.quick_look_paths));
        dst.haptics.extend(std::mem::take(&mut end_of_frame.haptics));
    }
}
