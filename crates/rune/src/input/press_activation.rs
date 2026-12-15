//! Window-activation classification for mouse presses ([`crate::Tx::press_activation`]).
//!
//! Combines the window's own focus reports (`WindowEvent::Focused`) with the platform's word
//! when the host supplies one (Windows `WM_MOUSEACTIVATE` and macOS `acceptsFirstMouse:`).

use std::cell::Cell;

use crate::PressActivation;

/// What the host platform knows about whether the mouse-down currently being dispatched brought
/// its window to the front.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", target_os = "macos", test)), allow(dead_code))]
pub(crate) enum PlatformActivation {
    /// The platform cannot tell whether a press immediately after focus caused that focus
    /// (X11, Wayland, web, headless).
    #[default]
    Unknown,
    /// The platform explicitly reports this press did not activate the window (Windows without
    /// `WM_MOUSEACTIVATE`, macOS without `acceptsFirstMouse:`).
    Ordinary,
    /// The platform explicitly reports this press activated the window (Windows `WM_MOUSEACTIVATE`,
    /// macOS `acceptsFirstMouse:`).
    Activating,
}

/// Per-window focus/press state for classifying [`PressActivation`].
///
/// A window starts [`Self::Unfocused`] until it reports focus (`WindowEvent::Focused(true)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowFocusActivation {
    /// The window has not reported focus, or has lost focus.
    #[default]
    Unfocused,
    /// The window gained focus and has not yet handled a mouse press since.
    JustFocused,
    /// The window is focused and has already handled at least one mouse press since gaining focus.
    Focused,
}

impl WindowFocusActivation {
    /// Updates window focus state from a host `WindowEvent::Focused(focused)` transition.
    #[inline]
    pub(crate) fn on_focus(&mut self, focused: bool) {
        *self = match (*self, focused) {
            (_, false) => Self::Unfocused,
            (Self::Unfocused, true) => Self::JustFocused,
            (Self::JustFocused, true) => Self::JustFocused,
            (Self::Focused, true) => Self::Focused,
        };
    }

    /// Classifies a mouse press arriving with `platform`'s word and advances state.
    #[inline]
    pub(crate) fn on_mouse_press(&mut self, platform: PlatformActivation) -> PressActivation {
        match *self {
            Self::Unfocused => PressActivation::Activating,
            Self::JustFocused => {
                *self = Self::Focused;
                match platform {
                    PlatformActivation::Activating => PressActivation::Activating,
                    PlatformActivation::Ordinary => PressActivation::Ordinary,
                    PlatformActivation::Unknown => PressActivation::Unknown,
                }
            }
            Self::Focused => match platform {
                PlatformActivation::Activating => PressActivation::Activating,
                PlatformActivation::Ordinary | PlatformActivation::Unknown => PressActivation::Ordinary,
            },
        }
    }
}

thread_local! {
    static CURRENT: Cell<PlatformActivation> = const { Cell::new(PlatformActivation::Unknown) };
}

/// The platform's activation verdict for the mouse-down currently being dispatched on this thread.
#[inline]
pub(crate) fn current() -> PlatformActivation {
    CURRENT.with(Cell::get)
}

/// Holds a [`PlatformActivation`] verdict until dropped, then restores the previous one.
#[must_use]
#[cfg_attr(all(target_arch = "wasm32", not(test)), allow(dead_code))]
pub(crate) struct Scope(PlatformActivation);

/// Dispatches with `activation` as the platform's verdict for mouse presses on this thread.
#[cfg_attr(all(target_arch = "wasm32", not(test)), allow(dead_code))]
#[inline]
pub(crate) fn scope(activation: PlatformActivation) -> Scope {
    Scope(CURRENT.with(|c| c.replace(activation)))
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.0));
    }
}

/// Queries the host platform for whether the mouse-down event currently being dispatched on
/// `window` brought that window to the front.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn for_window(window: &winit::window::Window) -> PlatformActivation {
    #[cfg(target_os = "windows")]
    {
        match crate::platform::win32::press_point::current_activated(window) {
            Some(true) => PlatformActivation::Activating,
            Some(false) => PlatformActivation::Ordinary,
            None => PlatformActivation::Unknown,
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        if winit::platform::macos::current_event_is_first_mouse() {
            PlatformActivation::Activating
        } else {
            PlatformActivation::Ordinary
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = window;
        PlatformActivation::Unknown
    }
}

#[cfg(test)]
#[path = "press_activation_tests.rs"]
mod tests;
