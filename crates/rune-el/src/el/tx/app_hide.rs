//! Whole-app hide and unhide requests (`[NSApp hide:nil]` / `[NSApp unhide:nil]` on macOS).

#![forbid(unsafe_code)]

use crate::Tx;

/// Whole-app visibility request queued by [`Tx::hide_app`], [`Tx::unhide_app`],
/// `AppHandle::hide_app`, or `AppHandle::unhide_app`. When multiple requests arrive before a
/// drain, the latest request wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppHideRequest {
    /// Hide the entire application (on macOS, `[NSApp hide:nil]`, matching Command-H).
    Hide,
    /// Unhide the entire application (on macOS, `[NSApp unhide:nil]`).
    Unhide,
}

impl Tx {
    /// Hide the entire application after this handler (on macOS, `[NSApp hide:nil]`, matching
    /// Command-H: every window is ordered out, the app resigns active status, and clicking its
    /// Dock icon or calling [`Self::unhide_app`] shows it again).
    ///
    /// Collapses with [`Self::unhide_app`], `AppHandle::hide_app`, and `AppHandle::unhide_app`
    /// (last call wins). Ignored if a quit completes in the same turn. Clean no-op on non-macOS
    /// platforms and `wasm32`; in headless runs, latched for `Runtime::take_app_hide_request`.
    pub fn hide_app(&mut self) {
        self.cold_mut().app_hide = Some((crate::app::window_request_order(), AppHideRequest::Hide));
    }

    /// Unhide the entire application after this handler (on macOS, `[NSApp unhide:nil]`) when it
    /// is hidden, restoring its windows and activating it.
    ///
    /// Collapses with [`Self::hide_app`], `AppHandle::hide_app`, and `AppHandle::unhide_app`
    /// (last call wins). Clean no-op on non-macOS platforms and `wasm32`; in headless runs,
    /// latched for `Runtime::take_app_hide_request`.
    pub fn unhide_app(&mut self) {
        self.cold_mut().app_hide =
            Some((crate::app::window_request_order(), AppHideRequest::Unhide));
    }
}
