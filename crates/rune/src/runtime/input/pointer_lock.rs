//! Unified pointer lock and programmatic pointer mode state machine (`El::pointer_lock` and
//! `Tx::set_pointer_mode`) for desktop windows and web browsers.
//!
//! Both declarative `El::pointer_lock` (`LockState`) and programmatic per-window `PointerMode`
//! (`ProgrammaticState`) live inside `PointerLock` (owned by `PointerState`) so one state
//! machine owns `set_cursor_grab` and cursor hiding (`Cursor::Hidden`) without fighting over
//! the OS cursor:
//! - **Declarative `El::pointer_lock`**: press-triggered, desktop + web (`LockPolicy::Immediate`
//!   / `LockPolicy::Async`), consumes Escape, drops on focus loss without re-acquiring, routes
//!   relative motion to `Action::PointerLockMotion`.
//! - **Programmatic `PointerMode`** (`Tx::set_pointer_mode`): desktop windows
//!   (`LockPolicy::Immediate`), supports `None` / `Confined` / `Locked` + `hidden`, passes
//!   Escape through to the app, releases on focus loss and automatically re-acquires on focus
//!   return, reports platform-applied mode back (`Cx::pointer_mode`, `Tx::pointer_mode`), and
//!   buffers raw motion + mouse button events while taken. Headless runtimes never report a
//!   platform grant, so applied mode stays `PointerMode::FREE`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::{PointerButton, PointerButtonEvent, PointerGrab, PointerMode};

mod dispatch;
mod transitions;

pub(crate) use transitions::*;

/// Unified effective pointer grab and active programmatic mode handed to desktop window hosts.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PointerDesire {
    /// Effective OS cursor grab (`Locked` > `Confined` > `None`), coordinating `El::pointer_lock`
    /// and programmatic `PointerMode`.
    pub grab: PointerGrab,
    /// Active programmatic mode expecting platform confirmation, or `None` when free, unfocused,
    /// or unsupported.
    pub programmatic: Option<PointerMode>,
}

/// Buffered raw relative motion (summed logical points) and mouse button events collected while
/// programmatic pointer mode is active (`Tx::take_raw_pointer_motion`,
/// `Tx::take_raw_pointer_buttons`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RawPointerInput {
    pub(crate) motion: [f32; 2],
    pub(crate) buttons: Vec<PointerButtonEvent>,
}

impl RawPointerInput {
    #[inline] pub(crate) fn is_empty(&self) -> bool { self.motion == [0.0, 0.0] && self.buttons.is_empty() }
    #[inline] pub(crate) fn take_motion(&mut self) -> [f32; 2] { std::mem::take(&mut self.motion) }
    #[inline] pub(crate) fn take_buttons(&mut self) -> Vec<PointerButtonEvent> { std::mem::take(&mut self.buttons) }
}

/// Unified declarative pointer-lock and programmatic pointer-mode state owned by `PointerState`.
#[derive(Debug)]
pub(in crate::runtime) struct PointerLock {
    state: LockState,
    owed: Option<LockEffect>,
    policy: LockPolicy,
    programmatic: ProgrammaticState,
    focused: bool,
    raw: Option<Rc<RefCell<RawPointerInput>>>,
}

impl PointerLock {
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            state: LockState::Off,
            owed: None,
            policy: LockPolicy::default_for_target(),
            programmatic: ProgrammaticState::Free,
            focused: false,
            raw: None,
        }
    }

    #[inline]
    pub(in crate::runtime) fn supported(&self) -> bool {
        self.policy != LockPolicy::Unsupported
    }

    #[inline]
    pub(in crate::runtime) fn supports_programmatic(&self) -> bool {
        self.policy == LockPolicy::Immediate
    }

    /// Sets the host grant policy (`Immediate` on desktop, `Async` on web, `Unsupported` on
    /// iOS/Android/overlays/embed). Returns whether visible state (`is_locked()` or `applied_mode()`)
    /// changed.
    #[inline]
    pub(in crate::runtime) fn set_policy(&mut self, policy: LockPolicy) -> bool {
        let mut flipped = false;
        if policy == LockPolicy::Unsupported {
            flipped |= self.step(LockEvent::Asked(false));
        }
        self.policy = policy;
        if !self.supports_programmatic() {
            let before = self.applied_mode();
            let _ = step_programmatic(&mut self.programmatic, ProgrammaticEvent::Unsupported);
            flipped |= self.applied_mode() != before;
        }
        flipped
    }

    #[cfg(test)] #[inline] pub(crate) fn state(&self) -> LockState { self.state }
    #[cfg(test)] #[inline] pub(crate) fn programmatic_state(&self) -> ProgrammaticState { self.programmatic }
    #[inline] pub(in crate::runtime) fn is_locked(&self) -> bool { self.state == LockState::Locked }
    #[inline] pub(in crate::runtime) fn is_pending(&self) -> bool { self.state == LockState::Pending }
    #[inline] pub(in crate::runtime) fn is_off(&self) -> bool { self.state == LockState::Off }
    #[inline] pub(in crate::runtime) fn requested_mode(&self) -> PointerMode { self.programmatic.requested() }
    #[inline] pub(in crate::runtime) fn applied_mode(&self) -> PointerMode { self.programmatic.applied() }
    #[inline] pub(in crate::runtime) fn is_programmatic_taken(&self) -> bool { self.applied_mode().is_taken() }

    /// Whether programmatic `Locked` mode is actively holding a grab (including an X11 fallback
    /// to `Confined` when `Locked` was requested), so mouse buttons and cursor moves divert from
    /// elements.
    #[inline]
    pub(in crate::runtime) fn diverts_pointer_input(&self) -> bool {
        self.applied_mode().grab != PointerGrab::None
            && self.requested_mode().grab == PointerGrab::Locked
    }

    #[inline]
    pub(in crate::runtime) fn hides_cursor(&self) -> bool {
        self.is_locked() || self.applied_mode().hidden
    }

    #[inline]
    pub(in crate::runtime) fn wants_raw_motion(&self) -> bool {
        self.is_locked() || self.is_programmatic_taken()
    }

    /// Advances the declarative state machine and coalesces/cancels owed host effects.
    /// Returns `true` when `is_locked()` flipped.
    pub(in crate::runtime) fn step(&mut self, event: LockEvent) -> bool {
        let before = self.is_locked();
        if matches!(event, LockEvent::PlatformReleased) && self.owed == Some(LockEffect::Grab) {
            self.owed = None;
        }
        for effect in step_with(&mut self.state, self.policy, event) {
            self.owed = match (self.owed, effect) {
                (Some(LockEffect::Grab), LockEffect::Ungrab)
                | (Some(LockEffect::Ungrab), LockEffect::Grab) => None,
                (_, effect) => Some(effect),
            };
        }
        self.is_locked() != before
    }

    /// Takes any pending declarative grab or release effect owed to the web host.
    #[inline]
    pub(in crate::runtime) fn take_effect(&mut self) -> Option<LockEffect> {
        self.owed.take()
    }

    /// Updates the programmatic pointer mode request. Idempotent when unchanged.
    /// Returns `true` when `applied_mode()` changed immediately (for example returning to `FREE`).
    pub(in crate::runtime) fn set_programmatic(&mut self, mode: PointerMode) -> bool {
        let before = self.applied_mode();
        let supported = self.supports_programmatic();
        let focused = self.focused;
        let _ = step_programmatic(
            &mut self.programmatic,
            ProgrammaticEvent::Set { mode, focused, supported },
        );
        self.applied_mode() != before
    }

    /// Updates window focus for programmatic pointer mode.
    /// Returns `true` when `applied_mode()` changed (for example dropping to `FREE` on blur).
    pub(in crate::runtime) fn set_window_focused(&mut self, focused: bool) -> bool {
        if self.focused == focused {
            return false;
        }
        self.focused = focused;
        let before = self.applied_mode();
        let supported = self.supports_programmatic();
        let _ = step_programmatic(
            &mut self.programmatic,
            ProgrammaticEvent::Focus { focused, supported },
        );
        self.applied_mode() != before
    }

    /// Records the OS-confirmed programmatic pointer mode reported by the desktop window host.
    /// Returns `true` when `applied_mode()` changed.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn report_applied(&mut self, applied: PointerMode) -> bool {
        let before = self.applied_mode();
        let _ = step_programmatic(&mut self.programmatic, ProgrammaticEvent::Applied(applied));
        self.applied_mode() != before
    }

    /// Unified effective grab and active programmatic mode for desktop hosts.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn desire(&self, focused: bool) -> PointerDesire {
        if !focused || self.policy == LockPolicy::Unsupported {
            return PointerDesire { grab: PointerGrab::None, programmatic: None };
        }
        let programmatic = match self.programmatic {
            ProgrammaticState::Active { requested, .. } if self.supports_programmatic() => {
                Some(requested)
            }
            _ => None,
        };
        let grab = if self.is_locked() || self.is_pending() {
            PointerGrab::Locked
        } else if let Some(req) = programmatic {
            req.grab
        } else {
            PointerGrab::None
        };
        PointerDesire { grab, programmatic }
    }

    #[inline]
    fn raw_cell(&mut self) -> &Rc<RefCell<RawPointerInput>> {
        self.raw.get_or_insert_with(|| Rc::new(RefCell::new(RawPointerInput::default())))
    }

    #[inline]
    pub(in crate::runtime) fn push_raw_motion(&mut self, dx: f32, dy: f32) {
        let mut raw = self.raw_cell().borrow_mut();
        raw.motion[0] += dx;
        raw.motion[1] += dy;
    }

    #[inline]
    pub(in crate::runtime) fn push_raw_button(&mut self, button: PointerButton, pressed: bool) {
        self.raw_cell().borrow_mut().buttons.push(PointerButtonEvent::new(button, pressed));
    }

    /// Shares the raw input buffer with `Tx` only when non-empty (zero cost for apps that don't
    /// use programmatic pointer mode).
    #[inline]
    pub(in crate::runtime) fn share_raw_if_nonempty(&self) -> Option<Rc<RefCell<RawPointerInput>>> {
        let raw = self.raw.as_ref()?;
        (!raw.borrow().is_empty()).then(|| Rc::clone(raw))
    }

    #[inline]
    pub(in crate::runtime) fn take_raw_motion(&mut self) -> [f32; 2] {
        self.raw.as_ref().map_or([0.0, 0.0], |raw| raw.borrow_mut().take_motion())
    }

    #[inline]
    pub(in crate::runtime) fn take_raw_buttons(&mut self) -> Vec<PointerButtonEvent> {
        self.raw.as_ref().map_or_else(Vec::new, |raw| raw.borrow_mut().take_buttons())
    }
}

#[cfg(test)]
#[path = "pointer_lock_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pointer_mode_tests.rs"]
mod mode_tests;
