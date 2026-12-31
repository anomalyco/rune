//! Pure `AllowEvents` disposition for synchronous X11 popup pointer grabs.

use super::X11GrabState;

/// Follow-up `AllowEvents` action required after dispatching an X11 `ButtonPress` or
/// `ButtonRelease` event so a `GrabMode::SYNC` pointer grab never stays frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum X11PointerAllow {
    /// No popup pointer grab is active; no `AllowEvents` request is needed.
    None,
    /// Keep the grab active and thaw the pointer until the next button press or release
    /// (`AllowEvents(SyncPointer)`).
    SyncPointer,
    /// Release the grab and replay the frozen outside `ButtonPress` to the window underneath
    /// (`AllowEvents(ReplayPointer)` followed by `UngrabPointer` and `UngrabKeyboard`).
    ReplayAndUngrab,
}

/// Chooses the `AllowEvents` disposition after receiving an X11 `ButtonPress` or `ButtonRelease`.
///
/// Every button event while `grab` is [`X11GrabState::Grabbed`] must either replay-and-ungrab or
/// re-arm `SyncPointer` (including wheel buttons, releases, captured drags, and undecoded button
/// codes) so the X server can never leave the pointer frozen.
#[doc(hidden)] pub const fn decide_x11_pointer_allow(
    grab: X11GrabState,
    is_outside_press: bool,
    all_grabbed_dismiss_on_outside_click: bool,
) -> X11PointerAllow {
    if !matches!(grab, X11GrabState::Grabbed { .. }) {
        return X11PointerAllow::None;
    }
    if is_outside_press && all_grabbed_dismiss_on_outside_click {
        X11PointerAllow::ReplayAndUngrab
    } else {
        X11PointerAllow::SyncPointer
    }
}
