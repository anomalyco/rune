//! Window-activation classification for mouse presses ([`crate::Tx::press_activation`]).
//!
//! Combines the window's own focus reports (`WindowEvent::Focused`) with the platform's word
//! when the host supplies one (Windows `WM_MOUSEACTIVATE` and macOS `acceptsFirstMouse:`).

use crate::PressActivation;

pub(crate) use rune_core::input_scope::press_activation::{PlatformActivation, current};
#[allow(unused_imports)]
pub(crate) use rune_core::input_scope::press_activation::Scope;
#[cfg_attr(
    all(not(test), any(target_arch = "wasm32", target_os = "ios", target_os = "android")),
    allow(unused_imports)
)]
pub(crate) use rune_core::input_scope::press_activation::scope;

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
