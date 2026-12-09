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

use super::*;
use crate::machine::Effects;
use crate::{PointerButton, PointerButtonEvent, PointerGrab, PointerMode};

/// Host grant policy for declarative pointer lock.
// All three host policies exist on every target so desktop tests exercise browser/iOS transitions.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockPolicy {
    /// Host does not support pointer lock (iOS, Android, native overlays, embedded): never captures.
    Unsupported,
    /// Desktop / headless host: declarative primary press transitions `Ready -> Locked` immediately;
    /// programmatic `PointerMode` is enabled once a window host confirms it.
    Immediate,
    /// Browser host (W3C Pointer Lock API): declarative primary press transitions `Ready -> Pending`
    /// and awaits `LockEvent::Granted` (`pointerlockchange`) or `LockEvent::PlatformReleased`
    /// (`pointerlockerror` / rejected promise). Programmatic grab without a user gesture is
    /// unsupported by browsers and stays `PointerMode::FREE`.
    Async,
}

impl LockPolicy {
    #[inline]
    pub(crate) const fn default_for_target() -> Self {
        #[cfg(target_os = "ios")]
        { Self::Unsupported }
        #[cfg(target_arch = "wasm32")]
        { Self::Async }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios")))]
        { Self::Immediate }
    }
}

/// Phase of declarative pointer lock in a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LockState {
    /// No eligible drawn element currently asks for pointer lock.
    #[default]
    Off,
    /// An eligible drawn element asks for pointer lock; a primary press on it captures.
    Ready,
    /// Browser host requested pointer lock inside a user gesture; awaiting `pointerlockchange`
    /// (`Granted`) or refusal (`PlatformReleased`). `pointer_locked()` stays `false` until granted.
    Pending,
    /// Pointer lock is active; raw relative motion routes to the asking element.
    Locked,
}

/// Inputs that advance [`LockState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockEvent {
    /// Whether an eligible drawn element asks for pointer lock.
    Asked(bool),
    /// A primary mouse press landed on the asking element.
    Pressed,
    /// The platform asynchronously confirmed a pending lock (`pointerlockchange` -> canvas).
    Granted,
    /// Escape, focus loss, or pointer cancellation released the lock from Rune's side.
    Released,
    /// The platform itself exited or refused the lock (`pointerlockchange` -> null,
    /// `pointerlockerror`, or rejected `requestPointerLock` promise): no `Ungrab` is owed.
    PlatformReleased,
}

/// Cursor-grab transition owed to the web host (and mirrored for declarative lock tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockEffect {
    /// Grab the OS cursor (`CursorGrabMode::Locked`, fallback `Confined`, or web `requestPointerLock`).
    Grab,
    /// Release the OS cursor grab (`CursorGrabMode::None` or web `document.exitPointerLock`).
    Ungrab,
}

/// Pure state transition for declarative pointer lock under `policy`.
pub(crate) fn step_with(state: &mut LockState, policy: LockPolicy, event: LockEvent) -> Effects<LockEffect> {
    if policy == LockPolicy::Unsupported {
        let was_active = matches!(*state, LockState::Pending | LockState::Locked);
        *state = LockState::Off;
        return if was_active { Effects::one(LockEffect::Ungrab) } else { Effects::none() };
    }
    match (*state, event) {
        (LockState::Off, LockEvent::Asked(true)) => {
            *state = LockState::Ready;
            Effects::none()
        }
        (LockState::Ready, LockEvent::Asked(false)) => {
            *state = LockState::Off;
            Effects::none()
        }
        (LockState::Ready, LockEvent::Pressed) => {
            *state = match policy {
                LockPolicy::Immediate => LockState::Locked,
                LockPolicy::Async => LockState::Pending,
                LockPolicy::Unsupported => unreachable!(),
            };
            Effects::one(LockEffect::Grab)
        }
        (LockState::Pending, LockEvent::Granted) => {
            *state = LockState::Locked;
            Effects::none()
        }
        (LockState::Pending, LockEvent::Asked(false)) => {
            *state = LockState::Off;
            Effects::one(LockEffect::Ungrab)
        }
        (LockState::Pending, LockEvent::Released) => {
            *state = LockState::Ready;
            Effects::one(LockEffect::Ungrab)
        }
        (LockState::Pending, LockEvent::PlatformReleased) => {
            *state = LockState::Ready;
            Effects::none()
        }
        (LockState::Locked, LockEvent::Asked(false)) => {
            *state = LockState::Off;
            Effects::one(LockEffect::Ungrab)
        }
        (LockState::Locked, LockEvent::Released) => {
            *state = LockState::Ready;
            Effects::one(LockEffect::Ungrab)
        }
        (LockState::Locked, LockEvent::PlatformReleased) => {
            *state = LockState::Ready;
            Effects::none()
        }
        (LockState::Off | LockState::Ready, LockEvent::Granted) => Effects::one(LockEffect::Ungrab),
        _ => Effects::none(),
    }
}

/// Pure state transition for desktop (`LockPolicy::Immediate`).
#[cfg(test)]
pub(crate) fn step(state: &mut LockState, event: LockEvent) -> Effects<LockEffect> {
    step_with(state, LockPolicy::Immediate, event)
}

/// Phase of programmatic per-window pointer mode (`Tx::set_pointer_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProgrammaticState {
    /// App asks for a free, visible pointer (`PointerMode::FREE`).
    #[default]
    Free,
    /// App asks for a non-free mode (`requested.is_taken()`), suspended while unfocused;
    /// automatically re-acquires when focus returns.
    Suspended { requested: PointerMode },
    /// App asks for a non-free mode while the window is focused; `applied` is the mode last
    /// confirmed by the desktop host (`PointerMode::FREE` until confirmed, so headless runtimes
    /// always report `PointerMode::FREE`).
    Active { requested: PointerMode, applied: PointerMode },
}

impl ProgrammaticState {
    #[inline]
    pub(crate) const fn requested(self) -> PointerMode {
        match self { Self::Free => PointerMode::FREE, Self::Suspended { requested } | Self::Active { requested, .. } => requested }
    }
    #[inline]
    pub(crate) const fn applied(self) -> PointerMode {
        match self { Self::Active { applied, .. } => applied, Self::Free | Self::Suspended { .. } => PointerMode::FREE }
    }
}

/// Inputs that advance [`ProgrammaticState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgrammaticEvent {
    /// App called `Tx::set_pointer_mode(mode)`.
    Set { mode: PointerMode, focused: bool, supported: bool },
    /// Window focus changed (`WindowEvent::Focused`, hide, close, or GPU loss).
    Focus { focused: bool, supported: bool },
    /// Desktop window host applied the mode and reported what the OS actually granted.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Applied(PointerMode),
    /// Host does not support programmatic pointer mode (web, iOS, Android, overlays, embedded).
    Unsupported,
}

/// Side effect owed by [`step_programmatic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgrammaticEffect {
    /// Host should synchronize OS grab and cursor visibility against the updated desire.
    Sync,
}

/// Pure state transition for programmatic per-window pointer mode.
pub(crate) fn step_programmatic(
    state: &mut ProgrammaticState,
    event: ProgrammaticEvent,
) -> Effects<ProgrammaticEffect> {
    match event {
        ProgrammaticEvent::Unsupported => {
            let was_active = matches!(*state, ProgrammaticState::Active { .. });
            *state = ProgrammaticState::Free;
            if was_active { Effects::one(ProgrammaticEffect::Sync) } else { Effects::none() }
        }
        ProgrammaticEvent::Set { mode, focused, supported } => {
            if !supported {
                *state = ProgrammaticState::Free;
                return Effects::none();
            }
            if !mode.is_taken() {
                let was_active = matches!(*state, ProgrammaticState::Active { .. });
                *state = ProgrammaticState::Free;
                return if was_active { Effects::one(ProgrammaticEffect::Sync) } else { Effects::none() };
            }
            match (*state, focused) {
                (ProgrammaticState::Free, false) => {
                    *state = ProgrammaticState::Suspended { requested: mode };
                    Effects::none()
                }
                (ProgrammaticState::Free, true) => {
                    *state = ProgrammaticState::Active { requested: mode, applied: PointerMode::FREE };
                    Effects::one(ProgrammaticEffect::Sync)
                }
                (ProgrammaticState::Suspended { requested }, false) if requested == mode => {
                    Effects::none()
                }
                (ProgrammaticState::Suspended { .. }, false) => {
                    *state = ProgrammaticState::Suspended { requested: mode };
                    Effects::none()
                }
                (ProgrammaticState::Suspended { .. }, true) => {
                    *state = ProgrammaticState::Active { requested: mode, applied: PointerMode::FREE };
                    Effects::one(ProgrammaticEffect::Sync)
                }
                (ProgrammaticState::Active { requested, .. }, true) if requested == mode => {
                    Effects::none()
                }
                (ProgrammaticState::Active { applied, .. }, true) => {
                    *state = ProgrammaticState::Active { requested: mode, applied };
                    Effects::one(ProgrammaticEffect::Sync)
                }
                (ProgrammaticState::Active { .. }, false) => {
                    *state = ProgrammaticState::Suspended { requested: mode };
                    Effects::one(ProgrammaticEffect::Sync)
                }
            }
        }
        ProgrammaticEvent::Focus { focused, supported } => {
            if !supported {
                let was_active = matches!(*state, ProgrammaticState::Active { .. });
                *state = ProgrammaticState::Free;
                return if was_active { Effects::one(ProgrammaticEffect::Sync) } else { Effects::none() };
            }
            match (*state, focused) {
                (ProgrammaticState::Suspended { requested }, true) => {
                    *state = ProgrammaticState::Active { requested, applied: PointerMode::FREE };
                    Effects::one(ProgrammaticEffect::Sync)
                }
                (ProgrammaticState::Active { requested, .. }, false) => {
                    *state = ProgrammaticState::Suspended { requested };
                    Effects::one(ProgrammaticEffect::Sync)
                }
                _ => Effects::none(),
            }
        }
        ProgrammaticEvent::Applied(applied) => {
            if let ProgrammaticState::Active { requested, .. } = *state {
                *state = ProgrammaticState::Active { requested, applied };
            }
            Effects::none()
        }
    }
}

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

impl RuntimeCore {
    /// Whether an element currently holds declarative pointer lock (`El::pointer_lock`).
    #[inline]
    pub fn pointer_locked(&self) -> bool {
        self.pointer.pointer_lock.is_locked()
    }

    /// Platform-applied programmatic pointer mode (`Tx::set_pointer_mode`). Always
    /// `PointerMode::FREE` when unfocused, unsupported (web, iOS, Android, overlays), or in a
    /// headless `Runtime`.
    #[inline]
    pub fn pointer_mode(&self) -> PointerMode {
        self.pointer.pointer_lock.applied_mode()
    }

    /// Programmatic pointer mode last requested via `Tx::set_pointer_mode`.
    #[inline]
    pub(crate) fn requested_pointer_mode(&self) -> PointerMode {
        self.pointer.pointer_lock.requested_mode()
    }

    /// Updates the requested programmatic pointer mode (idempotent when unchanged).
    pub(crate) fn set_pointer_mode(&mut self, mode: PointerMode) {
        if self.pointer.pointer_lock.set_programmatic(mode) {
            self.commit.dirty = true;
        }
    }

    /// Updates window focus for programmatic pointer mode (releases on blur, re-arms on return).
    pub(crate) fn sync_pointer_focus(&mut self, focused: bool) {
        if self.pointer.pointer_lock.set_window_focused(focused) {
            self.commit.dirty = true;
        }
    }

    /// Reports the OS-applied programmatic pointer mode back from the desktop window host.
    /// Marks the view dirty when the applied mode changed and clears any active element press/hover
    /// when entering programmatic `Locked` input diversion.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn report_applied_pointer_mode(&mut self, applied: PointerMode) {
        let diverted_before = self.diverts_pointer_input();
        if self.pointer.pointer_lock.report_applied(applied) {
            self.commit.dirty = true;
        }
        if !diverted_before && self.diverts_pointer_input() {
            self.cancel_drag();
            self.drop_press();
            self.pointer.clear_secondary();
            self.pointer.clear_tint();
            self.pointer.clear_buttons_down();
            self.pointer.hovered = None;
            self.pointer.hover_hit = None;
            self.pointer.clear_hover_cache();
            self.refresh_hover_within();
            self.refresh_link_hover(false);
        }
    }

    /// Whether the cursor should be hidden by either `El::pointer_lock` or programmatic
    /// `PointerMode`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn hides_cursor(&self) -> bool {
        self.pointer.pointer_lock.hides_cursor()
    }

    /// Whether this window wants raw `DeviceEvent::MouseMotion` deltas (either `El::pointer_lock`
    /// or programmatic grabbed/hidden mode).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn wants_raw_pointer_motion(&self) -> bool {
        self.pointer.pointer_lock.wants_raw_motion()
    }

    /// Whether programmatic `Locked` mode is diverting mouse buttons and cursor position from
    /// elements.
    #[inline]
    pub(crate) fn diverts_pointer_input(&self) -> bool {
        self.pointer.pointer_lock.diverts_pointer_input()
    }

    /// Whether cursor coordinates are frozen (either `El::pointer_lock` or programmatic `Locked`).
    #[inline]
    pub(in crate::runtime) fn pointer_position_locked(&self) -> bool {
        self.pointer_locked() || self.diverts_pointer_input()
    }

    /// Records a mouse button event into the raw pointer button stream while programmatic mode is
    /// taken. Returns `true` when the button event must be diverted from elements (programmatic
    /// `Locked` mode).
    pub(crate) fn record_raw_pointer_button(&mut self, button: PointerButton, pressed: bool) -> bool {
        if !self.pointer.pointer_lock.is_programmatic_taken() {
            return false;
        }
        self.pointer.pointer_lock.push_raw_button(button, pressed);
        self.pointer.pointer_lock.diverts_pointer_input()
    }

    /// Shares the raw pointer buffer with `Tx` when non-empty (zero cost when empty).
    #[inline]
    pub(in crate::runtime) fn share_raw_pointer(&self) -> Option<Rc<RefCell<RawPointerInput>>> {
        self.pointer.pointer_lock.share_raw_if_nonempty()
    }

    /// Drains the summed raw mouse motion in logical points recorded while programmatic pointer
    /// mode was taken.
    #[inline]
    pub fn take_raw_pointer_motion(&mut self) -> [f32; 2] {
        self.pointer.pointer_lock.take_raw_motion()
    }

    /// Drains all raw mouse button down/up events recorded while programmatic pointer mode was
    /// taken, in arrival order.
    #[inline]
    pub fn take_raw_pointer_buttons(&mut self) -> Vec<PointerButtonEvent> {
        self.pointer.pointer_lock.take_raw_buttons()
    }

    /// Sets the host's pointer-lock grant policy (`Immediate`, `Async`, or `Unsupported`).
    #[inline]
    pub(crate) fn set_pointer_lock_policy(&mut self, policy: LockPolicy) {
        if self.pointer.pointer_lock.set_policy(policy) {
            self.commit.dirty = true;
        }
    }

    /// Marks whether the current host supports pointer lock capture (disabled on iOS, Android,
    /// embedded hosts, and native overlays).
    #[inline]
    pub(crate) fn set_pointer_lock_supported(&mut self, supported: bool) {
        let policy = if supported {
            LockPolicy::default_for_target()
        } else {
            LockPolicy::Unsupported
        };
        self.set_pointer_lock_policy(policy);
    }

    /// Returns the frozen press point while pointer position is locked, or `(x, y)` otherwise.
    #[inline]
    pub(in crate::runtime) fn locked_point(&self, x: f32, y: f32) -> (f32, f32) {
        if self.pointer_position_locked() {
            self.pointer.pos.unwrap_or((x, y))
        } else {
            (x, y)
        }
    }

    /// The topmost drawn, allowed, non-exiting, non-disabled element with `El::pointer_lock`
    /// in this frame's hit list.
    pub(in crate::runtime) fn pointer_lock_target(&self) -> Option<usize> {
        if !self.pointer.pointer_lock.supported() || !self.tree.has_pointer_lock {
            return None;
        }
        self.hit.find_hit(|id, r| {
            if r[2] <= r[0] || r[3] <= r[1] {
                return None;
            }
            let i = *self.tree.node_index.get(&id)?;
            (!self.subtree_exiting(i)
                && self.allowed(i)
                && !self.node_disabled(i)
                && self.tree.nodes[i].handlers.get().is_some_and(|h| h.pointer_lock.is_some()))
            .then_some(i)
        })
    }

    /// Steps the declarative pointer-lock state machine and invalidates the view when
    /// `pointer_locked()` flips, so `Cx::pointer_locked()` updates.
    pub(in crate::runtime) fn step_pointer_lock(&mut self, event: LockEvent) -> bool {
        let flipped = self.pointer.pointer_lock.step(event);
        if flipped {
            self.commit.dirty = true;
        }
        flipped
    }

    /// Synchronises declarative pointer lock with whether an eligible element currently asks for it.
    /// Returns `true` when `pointer_locked()` flipped.
    pub(in crate::runtime) fn sync_pointer_lock(&mut self) -> bool {
        if !self.tree.has_pointer_lock && self.pointer.pointer_lock.is_off() {
            return false;
        }
        let asked = self.pointer_lock_target().is_some();
        self.step_pointer_lock(LockEvent::Asked(asked))
    }

    /// Captures declarative pointer lock (or requests an async browser grab) when a primary mouse
    /// press lands directly on the asking element.
    pub(in crate::runtime) fn try_capture_pointer_lock(
        &mut self,
        target: usize,
        x: f32,
        y: f32,
        touch: bool,
    ) {
        if touch
            || self.pointer_locked()
            || self.pointer.pointer_lock.is_pending()
            || !self.pointer.pointer_lock.supported()
        {
            return;
        }
        let Some(lock_i) = self.pointer_lock_target() else { return };
        if target == lock_i && self.top_hit(x, y).is_none_or(|top| self.node_holds(lock_i, top)) {
            self.step_pointer_lock(LockEvent::Pressed);
        }
    }

    /// Releases an active or pending declarative pointer lock (Escape, window focus loss, or
    /// pointer cancellation). Returns `true` when the declarative lock was active (`Locked`) and
    /// released. Programmatic `PointerMode` is not released by Escape.
    pub(in crate::runtime) fn release_pointer_lock(&mut self) -> bool {
        self.step_pointer_lock(LockEvent::Released)
    }

    /// Called by an async host (web `pointerlockchange` -> canvas) when the browser grants
    /// pointer lock. Returns `true` when `pointer_locked()` flipped to `true`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn pointer_lock_granted(&mut self) -> bool {
        self.sync_pointer_lock();
        self.step_pointer_lock(LockEvent::Granted)
    }

    /// Called by an async host (web `pointerlockchange` -> null, `pointerlockerror`, or rejected
    /// promise) when the browser exits or refuses pointer lock. Returns `true` when
    /// `pointer_locked()` flipped to `false`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn pointer_lock_lost(&mut self) -> bool {
        self.step_pointer_lock(LockEvent::PlatformReleased)
    }

    /// Takes any declarative grab/ungrab effect owed to the web host, syncing against the latest
    /// tree first.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn take_pointer_lock_effect(&mut self) -> Option<LockEffect> {
        self.sync_pointer_lock();
        self.pointer.pointer_lock.take_effect()
    }

    /// Unified effective grab and active programmatic mode for desktop hosts, syncing declarative
    /// lock against the latest tree and draining any redundant declarative effect.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn pointer_grab_desire(&mut self, focused: bool) -> PointerDesire {
        self.sync_pointer_lock();
        let _ = self.pointer.pointer_lock.take_effect();
        self.pointer.pointer_lock.desire(focused)
    }

    /// Delivers a relative mouse-motion delta `(dx, dy)` in logical points while declarative
    /// pointer lock or programmatic pointer mode (grabbed or hidden) is active. Dropped when
    /// neither is active or when the delta is zero or non-finite.
    pub fn pointer_motion(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        if self.pointer.pointer_lock.is_programmatic_taken() {
            self.pointer.pointer_lock.push_raw_motion(dx, dy);
        }
        if !self.pointer_locked() {
            return;
        }
        let Some(i) = self.pointer_lock_target() else { return };
        let path = &self.tree.nodes[i].path;
        if let Some(Action::PointerLockMotion(queued_path, delta)) = self.frame.queue.last_mut()
            && queued_path == path
        {
            delta[0] += dx;
            delta[1] += dy;
            return;
        }
        self.frame.queue.push(Action::PointerLockMotion(path.to_string(), [dx, dy]));
    }
}

#[cfg(test)]
#[path = "pointer_lock_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pointer_mode_tests.rs"]
mod mode_tests;
