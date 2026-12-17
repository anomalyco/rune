//! Explicit cross-platform state machines for window idle inhibition (`keep_awake`).
//!
//! `State` tracks one window's desired keep-awake setting alongside whether the window is
//! currently shown on screen, guaranteeing that:
//! - no platform hold is acquired while the window is hidden or unopened;
//! - repeated enables or disables are idempotent;
//! - hiding, closing, releasing, or dropping an inhibiting window releases the hold exactly once;
//! - a soft platform acquisition failure settles cleanly without spurious releases or retry spam.
//!
//! `RefCountState` tracks shared process- or thread-scoped holds (Windows
//! `SetThreadExecutionState` and Linux X11 `org.freedesktop.ScreenSaver`) so multiple windows
//! keep the hold engaged until the last inhibiting window disables, hides, closes, or drops.

use crate::machine::Effects;

/// Lifecycle state of one window's idle-inhibit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// Window is not shown (unopened, hidden, closed, or detached from its native surface).
    /// No platform hold is active; `requested` is remembered for the next show.
    Hidden { requested: bool },
    /// Window is shown, and no platform hold is active (either `requested` is false, or
    /// acquiring the platform hold failed softly).
    ShownIdle { requested: bool },
    /// Window is shown and holds an active platform idle-inhibit guard.
    Inhibiting,
}

impl Default for State {
    fn default() -> Self {
        Self::Hidden { requested: false }
    }
}

impl State {
    /// Initial state for a window built with `App::keep_awake(requested)`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn new(requested: bool) -> Self {
        Self::Hidden { requested }
    }

    /// Whether keep-awake is currently requested for this window.
    #[cfg_attr(not(any(target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn requested(self) -> bool {
        match self {
            Self::Hidden { requested } | Self::ShownIdle { requested } => requested,
            Self::Inhibiting => true,
        }
    }

    /// Whether a platform idle-inhibit hold is currently active.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn is_inhibiting(self) -> bool {
        matches!(self, Self::Inhibiting)
    }

    /// Whether the state machine considers the window currently shown.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn is_shown(self) -> bool {
        matches!(self, Self::ShownIdle { .. } | Self::Inhibiting)
    }
}

/// Inputs driving [`step`] for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum Event {
    /// Caller updated `keep_awake` via `Tx::set_keep_awake` or `WindowHandle::set_keep_awake`.
    SetRequested(bool),
    /// Window became shown with a live native surface.
    Shown,
    /// Window hid, closed, or is about to drop/replace its native surface.
    Hidden,
    /// Platform acquisition failed softly after [`Effect::Acquire`]; no hold is active.
    AcquireFailed,
    /// Window host is dropping permanently.
    Drop,
}

/// Side effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum Effect {
    /// Acquire a platform idle-inhibit hold for this window.
    Acquire,
    /// Release the currently held platform idle-inhibit guard for this window.
    Release,
}

/// Advances `state` on `event` and returns the platform effect to carry out, if any.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Hidden { .. }, Event::SetRequested(requested)) => {
            *state = State::Hidden { requested };
            Effects::none()
        }
        (State::Hidden { requested: true }, Event::Shown) => {
            *state = State::Inhibiting;
            Effects::one(Effect::Acquire)
        }
        (State::Hidden { requested: false }, Event::Shown) => {
            *state = State::ShownIdle { requested: false };
            Effects::none()
        }
        (State::Hidden { .. }, Event::Hidden | Event::AcquireFailed) => Effects::none(),
        (State::Hidden { .. }, Event::Drop) => {
            *state = State::Hidden { requested: false };
            Effects::none()
        }

        (State::ShownIdle { requested: false }, Event::SetRequested(true)) => {
            *state = State::Inhibiting;
            Effects::one(Effect::Acquire)
        }
        (State::ShownIdle { requested: true }, Event::SetRequested(true)) => Effects::none(),
        (State::ShownIdle { .. }, Event::SetRequested(false)) => {
            *state = State::ShownIdle { requested: false };
            Effects::none()
        }
        (State::ShownIdle { .. }, Event::Shown | Event::AcquireFailed) => Effects::none(),
        (State::ShownIdle { requested }, Event::Hidden) => {
            *state = State::Hidden { requested };
            Effects::none()
        }
        (State::ShownIdle { .. }, Event::Drop) => {
            *state = State::Hidden { requested: false };
            Effects::none()
        }

        (State::Inhibiting, Event::SetRequested(true) | Event::Shown) => Effects::none(),
        (State::Inhibiting, Event::SetRequested(false)) => {
            *state = State::ShownIdle { requested: false };
            Effects::one(Effect::Release)
        }
        (State::Inhibiting, Event::Hidden) => {
            *state = State::Hidden { requested: true };
            Effects::one(Effect::Release)
        }
        (State::Inhibiting, Event::AcquireFailed) => {
            *state = State::ShownIdle { requested: true };
            Effects::none()
        }
        (State::Inhibiting, Event::Drop) => {
            *state = State::Hidden { requested: false };
            Effects::one(Effect::Release)
        }
    }
}

/// Shared reference-counting state machine for single-scope keep-awake APIs
/// (Linux D-Bus `org.freedesktop.ScreenSaver`, `systemd-logind`, `org.freedesktop.portal.Inhibit`,
/// and iOS `UIApplication.idleTimerDisabled`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum RefCountState {
    /// No caller currently holds an active request.
    #[default]
    Idle,
    /// `count >= 1` callers currently hold an active request.
    Active { count: usize },
}

impl RefCountState {
    /// Current number of active holds.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn count(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Active { count } => count,
        }
    }
}

/// Inputs driving [`step_refcount`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum RefCountEvent {
    /// One caller acquired a hold.
    Acquire,
    /// One caller released a previously acquired hold.
    Release,
    /// The OS call triggered by [`RefCountEffect::Engage`] failed; roll back the increment.
    AcquireFailed,
}

/// OS-level transition emitted by [`step_refcount`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum RefCountEffect {
    /// Transitioned `0 -> 1`: engage the shared OS hold.
    Engage,
    /// Transitioned `1 -> 0`: disengage the shared OS hold.
    Disengage,
}

/// Advances `state` on `event` and returns the shared OS transition to perform, if any.
#[cfg_attr(not(any(all(target_os = "linux", feature = "dbus"), target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn step_refcount(
    state: &mut RefCountState,
    event: RefCountEvent,
) -> Effects<RefCountEffect> {
    match (*state, event) {
        (RefCountState::Idle, RefCountEvent::Acquire) => {
            *state = RefCountState::Active { count: 1 };
            Effects::one(RefCountEffect::Engage)
        }
        (RefCountState::Active { count }, RefCountEvent::Acquire) => {
            *state = RefCountState::Active { count: count.saturating_add(1) };
            Effects::none()
        }
        (RefCountState::Idle, RefCountEvent::Release | RefCountEvent::AcquireFailed) => {
            Effects::none()
        }
        (RefCountState::Active { count }, RefCountEvent::Release) => {
            if count <= 1 {
                *state = RefCountState::Idle;
                Effects::one(RefCountEffect::Disengage)
            } else {
                *state = RefCountState::Active { count: count - 1 };
                Effects::none()
            }
        }
        (RefCountState::Active { count }, RefCountEvent::AcquireFailed) => {
            if count <= 1 {
                *state = RefCountState::Idle;
            } else {
                *state = RefCountState::Active { count: count - 1 };
            }
            Effects::none()
        }
    }
}

/// Combined inhibition level derived from overlapping `System` and `Display` reference counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum EffectiveLevel {
    /// No holds active; display and system may sleep normally.
    #[default]
    None,
    /// At least one `System` hold and zero `Display` holds; keep the system awake while allowing
    /// the display to dim, turn off, and lock normally.
    System,
    /// At least one `Display` hold (with zero or more concurrent `System` holds); keep both the
    /// display and system awake.
    Display,
}

/// Independent reference counts for concurrent [`super::KeepAwakeScope::System`] and
/// [`super::KeepAwakeScope::Display`] holds sharing one OS state (such as Windows
/// `SetThreadExecutionState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct DualRefCountState {
    system: usize,
    display: usize,
}

impl DualRefCountState {
    /// Creates an idle dual reference count state with zero active holds.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn new() -> Self {
        Self { system: 0, display: 0 }
    }

    /// Combined [`EffectiveLevel`] implied by the current `(system, display)` counts.
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn level(self) -> EffectiveLevel {
        if self.display > 0 {
            EffectiveLevel::Display
        } else if self.system > 0 {
            EffectiveLevel::System
        } else {
            EffectiveLevel::None
        }
    }

    /// Active `System` hold count.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn system_count(self) -> usize {
        self.system
    }

    /// Active `Display` hold count.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn display_count(self) -> usize {
        self.display
    }

    /// Returns `true` when neither `System` nor `Display` holds are active.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn is_idle(self) -> bool {
        self.system == 0 && self.display == 0
    }
}

/// Inputs driving [`step_dual_refcount`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum DualRefCountEvent {
    /// One caller acquired a hold for the given scope.
    Acquire(super::KeepAwakeScope),
    /// One caller released a previously acquired hold for the given scope.
    Release(super::KeepAwakeScope),
    /// The OS transition triggered by [`DualRefCountEffect::SetLevel`] failed during `Acquire`;
    /// roll back that increment without emitting another OS transition.
    AcquireFailed(super::KeepAwakeScope),
}

/// OS-level transition emitted by [`step_dual_refcount`] whenever [`EffectiveLevel`] changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub enum DualRefCountEffect {
    /// Apply the updated combined inhibition level to the OS backend.
    SetLevel(EffectiveLevel),
}

/// Advances `state` on `event` and emits [`DualRefCountEffect::SetLevel`] only when the combined
/// [`EffectiveLevel`] changes (for example downgrading `Display -> System` in one transition when
/// the last display hold releases while a system hold remains).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn step_dual_refcount(
    state: &mut DualRefCountState,
    event: DualRefCountEvent,
) -> Effects<DualRefCountEffect> {
    let before = state.level();
    match event {
        DualRefCountEvent::Acquire(super::KeepAwakeScope::System) => {
            state.system = state.system.saturating_add(1);
        }
        DualRefCountEvent::Acquire(super::KeepAwakeScope::Display) => {
            state.display = state.display.saturating_add(1);
        }
        DualRefCountEvent::Release(super::KeepAwakeScope::System) => {
            if state.system == 0 {
                return Effects::none();
            }
            state.system -= 1;
        }
        DualRefCountEvent::Release(super::KeepAwakeScope::Display) => {
            if state.display == 0 {
                return Effects::none();
            }
            state.display -= 1;
        }
        DualRefCountEvent::AcquireFailed(super::KeepAwakeScope::System) => {
            state.system = state.system.saturating_sub(1);
            return Effects::none();
        }
        DualRefCountEvent::AcquireFailed(super::KeepAwakeScope::Display) => {
            state.display = state.display.saturating_sub(1);
            return Effects::none();
        }
    }
    let after = state.level();
    if after != before {
        Effects::one(DualRefCountEffect::SetLevel(after))
    } else {
        Effects::none()
    }
}
