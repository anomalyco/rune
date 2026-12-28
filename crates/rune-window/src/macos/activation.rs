//! macOS launch-time application and window activation helpers.

#![allow(unsafe_code)]

use rune_objc::app_kit::{NSApplication, NSWindow};
use rune_objc::{BOOL, from_objc_bool, msg_send};

use super::MainThreadMarker;
use super::app::RuneApplicationDelegate;
use super::window_delegate::RuneWindowDelegate;

/// What `applicationDidFinishLaunching:` should do about foreground activation after initial
/// events (`NewEvents(Init)` and `Resumed`) have been dispatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchActivationAction {
    /// Do not activate (launch activation disabled, panicking, or exiting).
    Skip,
    /// At least one visible window is already on screen; activate now.
    ActivateNow,
    /// No visible window exists yet; wait for the first visible activating window so
    /// `WindowServer` does not deny a zero-window `SetFrontProcessWithInfo` request.
    DeferUntilWindow,
}

/// Decides whether to activate immediately, defer until the first visible window, or skip.
#[inline]
pub(crate) const fn decide_launch_activation(
    activate_on_launch: bool,
    panicking: bool,
    exiting: bool,
    has_visible_window: bool,
) -> LaunchActivationAction {
    if !activate_on_launch || panicking || exiting {
        LaunchActivationAction::Skip
    } else if has_visible_window {
        LaunchActivationAction::ActivateNow
    } else {
        LaunchActivationAction::DeferUntilWindow
    }
}

/// Whether a window in `NSApplication.windows` should be ordered key-and-front during launch
/// activation.
#[inline]
pub(crate) fn should_activate_window_on_launch(
    visible: bool,
    already_key: bool,
    can_become_key: bool,
    wants_initial_activation: bool,
) -> bool {
    visible && !already_key && can_become_key && wants_initial_activation
}

/// Returns `true` if `app` currently owns at least one visible `NSWindow`.
pub(crate) fn has_visible_window(app: &NSApplication) -> bool {
    app.windows().to_vec().into_iter().any(|obj| {
        // SAFETY: Every element of `NSApplication.windows` is an `NSWindow`.
        let window = unsafe { obj.cast::<NSWindow>() };
        window.is_visible()
    })
}

/// Orders eligible visible windows key-and-front and activates `app` for launch.
pub(crate) fn activate_on_launch(app: &NSApplication) {
    window_activation_hack(app);
    activate_app_for_launch(app);
}

/// Orders `window` key-and-front, completing any deferred launch activation once it is visible.
pub(crate) fn order_front_for_launch(window: &NSWindow, mtm: MainThreadMarker) {
    window.make_key_and_order_front(None);
    if window.is_visible()
        && let Some(delegate) = RuneApplicationDelegate::get(mtm)
        && delegate.take_pending_launch_activation()
    {
        // SAFETY: `mtm` proves main-thread execution.
        let app = unsafe { NSApplication::shared_application() };
        activate_app_for_launch(&app);
    }
}

/// Activates `app` for an explicit window-focus request, consuming a deferred launch activation
/// if the app has not yet activated since finishing launch.
pub(crate) fn activate_for_focus(app: &NSApplication, mtm: MainThreadMarker) {
    if let Some(delegate) = RuneApplicationDelegate::get(mtm)
        && delegate.take_pending_launch_activation()
    {
        activate_app_for_launch(app);
    } else {
        app.activate();
    }
}

fn activate_app_for_launch(app: &NSApplication) {
    if app.is_active() {
        return;
    }
    // Try macOS 14+ cooperative activation first, then fall back to
    // `activateIgnoringOtherApps:YES` while still inactive. Direct `posix_spawn` launches (such as
    // `rune-update` relaunches, where the previous process exits and another app becomes frontmost
    // before the replacement starts) have no Launch Services activation context, so
    // `-[NSApplication activate]` alone stays inactive even after a pre-exit yield.
    app.activate();
    if !app.is_active() {
        app.activate_ignoring_other_apps(true);
    }
}

fn window_activation_hack(app: &NSApplication) {
    for obj in app.windows().to_vec() {
        // SAFETY: Every element of `NSApplication.windows` is an `NSWindow`.
        let window = unsafe { obj.cast::<NSWindow>() };
        let visible = window.is_visible();
        let already_key = visible && window.is_key_window();
        let can_become_key = if visible && !already_key {
            // SAFETY: `window` is a live `NSWindow`; `canBecomeKeyWindow` returns `BOOL`.
            let ok: BOOL = unsafe { msg_send![&*window, canBecomeKeyWindow] };
            from_objc_bool(ok)
        } else {
            false
        };
        if !can_become_key {
            continue;
        }
        let wants_initial_activation = window.delegate().is_none_or(|delegate| {
            RuneWindowDelegate::downcast_ref(&delegate)
                .is_none_or(RuneWindowDelegate::wants_initial_activation)
        });
        if should_activate_window_on_launch(
            visible,
            already_key,
            can_become_key,
            wants_initial_activation,
        ) {
            window.make_key_and_order_front(None);
        }
    }
}
