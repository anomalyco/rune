//! Declarative pointer lock and programmatic pointer mode transitions.

use crate::PointerMode;
use crate::machine::Effects;

/// Host grant policy for declarative pointer lock.
// All three host policies exist on every target so desktop tests exercise browser/iOS transitions.
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LockPolicy {
    /// Host does not support pointer lock (iOS, Android API < 26, native overlays, embedded):
    /// never captures.
    Unsupported,
    /// Desktop / headless host: declarative primary press transitions `Ready -> Locked` immediately;
    /// programmatic `PointerMode` is enabled once a window host confirms it.
    Immediate,
    /// Asynchronous host (web W3C Pointer Lock API, Android API 26+ `View.requestPointerCapture`):
    /// declarative primary press transitions `Ready -> Pending` and awaits `LockEvent::Granted`
    /// (`pointerlockchange` / `onPointerCaptureChange(true)`) or `LockEvent::PlatformReleased`
    /// (`pointerlockerror`, rejected promise, or `onPointerCaptureChange(false)`). Programmatic
    /// grab is unsupported on these hosts and stays `PointerMode::FREE`.
    Async,
}

impl LockPolicy {
    #[inline]
    #[doc(hidden)] pub const fn default_for_target() -> Self {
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
#[doc(hidden)] pub enum LockState {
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
#[doc(hidden)] pub enum LockEvent {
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
#[doc(hidden)] pub enum LockEffect {
    /// Grab the OS cursor (`CursorGrabMode::Locked`, fallback `Confined`, or web `requestPointerLock`).
    Grab,
    /// Release the OS cursor grab (`CursorGrabMode::None` or web `document.exitPointerLock`).
    Ungrab,
}

/// Pure state transition for declarative pointer lock under `policy`.
#[doc(hidden)] pub fn step_with(state: &mut LockState, policy: LockPolicy, event: LockEvent) -> Effects<LockEffect> {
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
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn step(state: &mut LockState, event: LockEvent) -> Effects<LockEffect> {
    step_with(state, LockPolicy::Immediate, event)
}

/// Phase of programmatic per-window pointer mode (`Tx::set_pointer_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ProgrammaticState {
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
    #[doc(hidden)] pub const fn requested(self) -> PointerMode {
        match self { Self::Free => PointerMode::FREE, Self::Suspended { requested } | Self::Active { requested, .. } => requested }
    }
    #[inline]
    #[doc(hidden)] pub const fn applied(self) -> PointerMode {
        match self { Self::Active { applied, .. } => applied, Self::Free | Self::Suspended { .. } => PointerMode::FREE }
    }
}

/// Inputs that advance [`ProgrammaticState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ProgrammaticEvent {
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
#[doc(hidden)] pub enum ProgrammaticEffect {
    /// Host should synchronize OS grab and cursor visibility against the updated desire.
    Sync,
}

/// Pure state transition for programmatic per-window pointer mode.
#[doc(hidden)] pub fn step_programmatic(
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
