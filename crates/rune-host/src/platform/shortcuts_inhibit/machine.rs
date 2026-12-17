//! Explicit `rune::machine` state machine for per-window system shortcut inhibition.
//!
//! Tracks `Requested × Focused × Visible × Minimized` so that:
//! - default (`requested == false`) never acquires any OS grab, hook, event tap, or inhibitor;
//! - an OS hold is active only while `requested && focused && visible && !minimized`;
//! - blur, hide, minimize, close, drop, or `set_inhibit_shortcuts(false)` releases immediately;
//! - soft platform failures (`PermissionRequired`, `Unsupported`) settle without retry spam
//!   until the next genuine re-entry (for example blur -> grant permission -> refocus).

use crate::machine::Effects;

use super::ShortcutsInhibitStatus;

/// Whether a platform shortcut-inhibit guard is currently held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HoldPhase {
    #[default]
    Released,
    Held,
}

/// Lifecycle state for one window's system shortcut inhibition request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct State {
    requested: bool,
    focused: bool,
    visible: bool,
    minimized: bool,
    phase: HoldPhase,
    status: ShortcutsInhibitStatus,
}

impl Default for State {
    fn default() -> Self {
        Self::new(false)
    }
}

impl State {
    /// Initial state for a window built with `App::inhibit_shortcuts(requested)`.
    #[doc(hidden)] pub const fn new(requested: bool) -> Self {
        Self {
            requested,
            focused: false,
            visible: false,
            minimized: false,
            phase: HoldPhase::Released,
            status: ShortcutsInhibitStatus::Inactive,
        }
    }

    /// Whether the caller currently opts in to inhibiting system shortcuts for this window.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn requested(self) -> bool {
        self.requested
    }

    /// Whether the window is currently eligible to hold an active platform inhibitor.
    #[doc(hidden)] pub const fn should_hold(self) -> bool {
        self.requested && self.focused && self.visible && !self.minimized
    }

    /// Whether a platform inhibitor/grab/hook/tap guard is currently held.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn is_held(self) -> bool {
        matches!(self.phase, HoldPhase::Held)
    }

    /// Current status reported to views via `Cx::shortcuts_inhibit_status`.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub const fn status(self) -> ShortcutsInhibitStatus {
        self.status
    }
}

/// Inputs driving [`step`] for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub enum Event {
    /// Caller updated `inhibit_shortcuts` (`Tx::set_inhibit_shortcuts` or
    /// `WindowHandle::set_inhibit_shortcuts`).
    SetRequested(bool),
    /// Window gained or lost keyboard focus.
    SetFocused(bool),
    /// Window became visible with a live native surface (`true`) or hid/detached (`false`).
    SetVisible(bool),
    /// Window became minimized (`true`) or unminimized (`false`).
    SetMinimized(bool),
    /// Window closed or is tearing down/recreating its native surface.
    Close,
    /// Window host is dropping permanently.
    Drop,
    /// Immediate outcome of carrying out [`Effect::Acquire`].
    ///
    /// `held: true` keeps the platform guard live (for example a Wayland inhibitor created
    /// while waiting on compositor `active`, or an immediately active X11/Win32/macOS hold).
    /// `held: false` settles back to `HoldPhase::Released` with `status` (`PermissionRequired`
    /// or `Unsupported`).
    AcquireOutcome {
        held: bool,
        status: ShortcutsInhibitStatus,
    },
    /// Asynchronous status reported by a held platform backend (for example Wayland
    /// `zwp_keyboard_shortcuts_inhibitor_v1::active` / `inactive` events).
    PlatformStatus(ShortcutsInhibitStatus),
}

/// Platform side effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub enum Effect {
    /// Acquire the platform shortcut inhibitor, grab, hook, or event tap.
    Acquire,
    /// Immediately release any held platform shortcut inhibitor, grab, hook, or event tap.
    Release,
}

/// Advances `state` on `event` and returns the platform effect to perform, if any.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::SetRequested(requested) => {
            let was = state.should_hold();
            state.requested = requested;
            reconcile(state, was)
        }
        Event::SetFocused(focused) => {
            let was = state.should_hold();
            state.focused = focused;
            reconcile(state, was)
        }
        Event::SetVisible(visible) => {
            let was = state.should_hold();
            state.visible = visible;
            reconcile(state, was)
        }
        Event::SetMinimized(minimized) => {
            let was = state.should_hold();
            state.minimized = minimized;
            reconcile(state, was)
        }
        Event::Close => {
            state.focused = false;
            state.visible = false;
            state.status = ShortcutsInhibitStatus::Inactive;
            if state.phase == HoldPhase::Held {
                state.phase = HoldPhase::Released;
                Effects::one(Effect::Release)
            } else {
                Effects::none()
            }
        }
        Event::Drop => {
            state.requested = false;
            state.focused = false;
            state.visible = false;
            state.minimized = false;
            state.status = ShortcutsInhibitStatus::Inactive;
            if state.phase == HoldPhase::Held {
                state.phase = HoldPhase::Released;
                Effects::one(Effect::Release)
            } else {
                Effects::none()
            }
        }
        Event::AcquireOutcome { held, status } => {
            if state.phase == HoldPhase::Held {
                if held {
                    state.status = status;
                } else {
                    state.phase = HoldPhase::Released;
                    state.status = status;
                }
            }
            Effects::none()
        }
        Event::PlatformStatus(status) => {
            if state.phase != HoldPhase::Held {
                return Effects::none();
            }
            state.status = status;
            if matches!(
                status,
                ShortcutsInhibitStatus::PermissionRequired | ShortcutsInhibitStatus::Unsupported
            ) {
                state.phase = HoldPhase::Released;
                Effects::one(Effect::Release)
            } else {
                Effects::none()
            }
        }
    }
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
fn reconcile(state: &mut State, was_should_hold: bool) -> Effects<Effect> {
    let now = state.should_hold();
    if !now {
        state.status = ShortcutsInhibitStatus::Inactive;
        if state.phase == HoldPhase::Held {
            state.phase = HoldPhase::Released;
            return Effects::one(Effect::Release);
        }
        return Effects::none();
    }
    if !was_should_hold && state.phase == HoldPhase::Released {
        state.phase = HoldPhase::Held;
        return Effects::one(Effect::Acquire);
    }
    Effects::none()
}