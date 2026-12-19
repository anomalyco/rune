//! Pure Win32 host-focus state machine (`NativeFocus`, `HostFocus`, `FocusEvent`, `FocusEffect`)
//! shared by `a11y_host::windows` and its headless unit tests.

#![forbid(unsafe_code)]

use rune_win32::Win32::UI::WindowsAndMessaging::{
    WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_KILLFOCUS, WM_SETFOCUS,
};

use crate::machine::Effects;

/// A live reading of Win32's foreground window and owner-thread keyboard focus for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct NativeFocus {
    /// `GetForegroundWindow() == hwnd`.
    #[doc(hidden)] pub foreground: bool,
    /// `GetFocus() == hwnd`.
    #[doc(hidden)] pub thread_focus: bool,
}

impl NativeFocus {
    #[doc(hidden)]
    pub const fn from_handles(hwnd: isize, foreground: isize, focus: isize) -> Self {
        Self {
            foreground: hwnd != 0 && foreground == hwnd,
            thread_focus: hwnd != 0 && focus == hwnd,
        }
    }

    #[inline]
    pub(super) const fn is_focused(self) -> bool {
        self.foreground && self.thread_focus
    }
}

/// Whether UI Automation sees this window as holding keyboard focus.
///
/// On Windows, keyboard focus belongs to a window only when it is both the desktop's foreground
/// window (`GetForegroundWindow`) and its owner thread's keyboard-focus window (`GetFocus`). A
/// window opened behind another process can retain thread focus without owning the foreground,
/// and later gain the foreground through `WM_ACTIVATEAPP` without another `WM_SETFOCUS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum HostFocus {
    Unfocused,
    Focused,
}

impl HostFocus {
    #[doc(hidden)]
    pub const fn from_native(native: NativeFocus) -> Self {
        if native.is_focused() {
            Self::Focused
        } else {
            Self::Unfocused
        }
    }

    #[inline]
    pub(super) const fn from_bool(focused: bool) -> Self {
        if focused {
            Self::Focused
        } else {
            Self::Unfocused
        }
    }

    #[inline]
    pub(super) const fn is_focused(self) -> bool {
        matches!(self, Self::Focused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FocusEvent {
    /// `WM_SETFOCUS`: this window gained keyboard focus on its owner thread's input queue.
    SetFocus(NativeFocus),
    /// `WM_KILLFOCUS`: this window is losing keyboard focus.
    KillFocus,
    /// `WM_ACTIVATEAPP` (`wparam != 0`): this process is gaining foreground activation.
    ActivateApp(NativeFocus),
    /// `WM_ACTIVATEAPP` (`wparam == 0`): another process is taking foreground activation.
    DeactivateApp,
    /// `WM_ACTIVATE` (`WA_ACTIVE` / `WA_CLICKACTIVE`, not minimized): this window is activating.
    Activate(NativeFocus),
    /// `WM_ACTIVATE` (`WA_INACTIVE` or minimized): this window is deactivating.
    Deactivate,
    /// Reconcile against live Win32 state (before a tree update, or after a nested message could
    /// not lock the adapter).
    Reconcile(NativeFocus),
}

impl FocusEvent {
    #[inline]
    pub(super) const fn is_focused(self) -> bool {
        match self {
            Self::KillFocus | Self::DeactivateApp | Self::Deactivate => false,
            Self::SetFocus(native)
            | Self::ActivateApp(native)
            | Self::Activate(native)
            | Self::Reconcile(native) => native.is_focused(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FocusEffect {
    /// Tell `rune_a11y::windows::Adapter` the window's new host-focus state and raise any queued
    /// UIA focus-changed events after releasing the adapter lock.
    UpdateAdapter(bool),
}

#[doc(hidden)]
pub fn step(state: &mut HostFocus, event: FocusEvent) -> Effects<FocusEffect> {
    let next = HostFocus::from_bool(event.is_focused());
    if *state == next {
        return Effects::none();
    }
    *state = next;
    Effects::one(FocusEffect::UpdateAdapter(next.is_focused()))
}

#[doc(hidden)]
pub fn focus_event_for_message(
    message: u32,
    wparam: usize,
    sample: impl FnOnce() -> NativeFocus,
) -> Option<FocusEvent> {
    match message {
        WM_SETFOCUS => Some(FocusEvent::SetFocus(sample())),
        WM_KILLFOCUS => Some(FocusEvent::KillFocus),
        WM_ACTIVATEAPP => Some(if wparam != 0 {
            FocusEvent::ActivateApp(sample())
        } else {
            FocusEvent::DeactivateApp
        }),
        WM_ACTIVATE => {
            let active = (wparam & 0xFFFF) as u32 != WA_INACTIVE && ((wparam >> 16) & 0xFFFF) == 0;
            Some(if active {
                FocusEvent::Activate(sample())
            } else {
                FocusEvent::Deactivate
            })
        }
        _ => None,
    }
}