//! Host-neutral pointer input events for injecting external pointer streams (for example from a
//! low-level mouse hook or another thread) through Rune's native hit-testing, hover, press, drag,
//! and wheel pipeline.

use crate::{GesturePhase, Mods, PointerButton};

const NO_MODS: Mods = Mods { shift: false, cmd: false, alt: false, ctrl: false, logo: false };

/// Scroll delta for [`PointerInput::Wheel`].
///
/// ```
/// use rune::WheelDelta;
///
/// let wheel = WheelDelta::Lines { dx: 0.0, dy: -1.0 };
/// let trackpad = WheelDelta::Points { dx: 0.0, dy: -24.0 };
/// assert_ne!(wheel, trackpad);
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelDelta {
    /// Discrete or fractional scroll lines (mouse wheel notches). Rune scales lines into window
    /// points using the host platform's line step and turns vertical scroll horizontal under Shift.
    Lines { dx: f32, dy: f32 },
    /// Smooth scroll delta already in logical window points (precision touchpad or pixel scroll).
    Points { dx: f32, dy: f32 },
}

impl WheelDelta {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn is_finite(self) -> bool {
        match self {
            Self::Lines { dx, dy } | Self::Points { dx, dy } => dx.is_finite() && dy.is_finite(),
        }
    }
}

/// One host-neutral pointer event to inject into an overlay via
/// [`OverlayHandle::send_pointer`](crate::OverlayHandle::send_pointer).
///
/// All coordinates `(x, y)` are in overlay-local logical points from the overlay's top-left
/// corner (matching the values returned by
/// [`OverlayHandle::screen_to_local`](crate::OverlayHandle::screen_to_local)). Non-finite
/// coordinates or wheel deltas are ignored at entry.
///
/// ```
/// use rune::{PointerButton, PointerInput};
///
/// let move_ev = PointerInput::move_to(24.0, 12.0);
/// let down_ev = PointerInput::down(24.0, 12.0, PointerButton::Primary);
/// let up_ev = PointerInput::up(24.0, 12.0, PointerButton::Primary);
/// let wheel_ev = PointerInput::wheel_lines(24.0, 12.0, 0.0, -1.0);
/// assert_ne!(move_ev, down_ev);
/// assert_ne!(up_ev, wheel_ev);
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerInput {
    /// Move the pointer to overlay-local logical points `(x, y)`.
    Move { x: f32, y: f32 },
    /// Press `button` at overlay-local logical points `(x, y)` with `mods` held.
    Down { x: f32, y: f32, button: PointerButton, mods: Mods },
    /// Release `button` at overlay-local logical points `(x, y)` with `mods` held.
    Up { x: f32, y: f32, button: PointerButton, mods: Mods },
    /// Scroll at overlay-local logical points `(x, y)`.
    Wheel { x: f32, y: f32, delta: WheelDelta, mods: Mods, phase: GesturePhase },
    /// The pointer left the overlay.
    Leave,
    /// Cancel any active pointer capture or drag without delivering a click or drop.
    Cancel,
}

impl PointerInput {
    /// Moves the pointer to overlay-local logical points `(x, y)`.
    #[inline]
    pub const fn move_to(x: f32, y: f32) -> Self {
        Self::Move { x, y }
    }

    /// Presses `button` at overlay-local logical points `(x, y)` with no modifiers held.
    #[inline]
    pub const fn down(x: f32, y: f32, button: PointerButton) -> Self {
        Self::Down { x, y, button, mods: NO_MODS }
    }

    /// Releases `button` at overlay-local logical points `(x, y)` with no modifiers held.
    #[inline]
    pub const fn up(x: f32, y: f32, button: PointerButton) -> Self {
        Self::Up { x, y, button, mods: NO_MODS }
    }

    /// Scrolls by `(dx, dy)` lines at overlay-local logical points `(x, y)` with no modifiers.
    #[inline]
    pub const fn wheel_lines(x: f32, y: f32, dx: f32, dy: f32) -> Self {
        Self::Wheel {
            x,
            y,
            delta: WheelDelta::Lines { dx, dy },
            mods: NO_MODS,
            phase: GesturePhase::Moved,
        }
    }

    /// Scrolls by `(dx, dy)` logical points at overlay-local logical points `(x, y)` with no
    /// modifiers.
    #[inline]
    pub const fn wheel_points(x: f32, y: f32, dx: f32, dy: f32) -> Self {
        Self::Wheel {
            x,
            y,
            delta: WheelDelta::Points { dx, dy },
            mods: NO_MODS,
            phase: GesturePhase::Moved,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn is_finite(self) -> bool {
        match self {
            Self::Move { x, y } | Self::Down { x, y, .. } | Self::Up { x, y, .. } => {
                x.is_finite() && y.is_finite()
            }
            Self::Wheel { x, y, delta, .. } => x.is_finite() && y.is_finite() && delta.is_finite(),
            Self::Leave | Self::Cancel => true,
        }
    }
}

/// How a window constrains the OS pointer ([`PointerMode`], [`Tx::set_pointer_mode`](crate::Tx::set_pointer_mode)).
///
/// ```
/// use rune::{PointerGrab, PointerMode};
///
/// assert_eq!(PointerGrab::default(), PointerGrab::None);
/// let mode = PointerMode::confined().with_hidden(true);
/// assert_eq!(mode, PointerMode { grab: PointerGrab::Confined, hidden: true });
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerGrab {
    /// The pointer moves freely across the screen.
    #[default]
    None,
    /// The pointer stays inside the window's client area while keeping normal element hit-testing
    /// and handlers alongside raw motion/button streams (for example edge scrolling with a visible
    /// HUD). Unsupported on macOS (reports [`PointerGrab::None`]).
    Confined,
    /// The pointer is locked for relative mouse-look; cursor motion arrives as raw logical-point
    /// deltas ([`Tx::take_raw_pointer_motion`](crate::Tx::take_raw_pointer_motion)) and mouse
    /// button presses are diverted from elements into
    /// [`Tx::take_raw_pointer_buttons`](crate::Tx::take_raw_pointer_buttons). Where the platform
    /// cannot lock (such as X11), Rune falls back to confining the pointer and reports
    /// [`PointerGrab::Confined`] via [`Cx::pointer_mode`](crate::Cx::pointer_mode) and
    /// [`Tx::pointer_mode`](crate::Tx::pointer_mode).
    Locked,
}

/// Per-window programmatic pointer grab and cursor visibility mode
/// ([`Tx::set_pointer_mode`](crate::Tx::set_pointer_mode),
/// [`Cx::pointer_mode`](crate::Cx::pointer_mode), [`Tx::pointer_mode`](crate::Tx::pointer_mode)).
///
/// Defaults to [`PointerGrab::None`] and `hidden: false` (a free, visible pointer).
///
/// ```
/// use rune::{PointerGrab, PointerMode};
///
/// assert_eq!(PointerMode::default(), PointerMode::FREE);
/// assert_eq!(PointerMode::locked(), PointerMode { grab: PointerGrab::Locked, hidden: true });
/// assert_eq!(PointerMode::confined(), PointerMode { grab: PointerGrab::Confined, hidden: false });
/// assert_eq!(PointerMode::hidden(), PointerMode { grab: PointerGrab::None, hidden: true });
/// assert!(PointerMode::hidden().is_taken());
/// assert!(!PointerMode::FREE.is_taken());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PointerMode {
    /// How the window constrains the OS pointer.
    pub grab: PointerGrab,
    /// Whether the window hides the OS cursor while focused (using Rune's per-window transparent
    /// cursor rather than process-wide `ShowCursor`).
    pub hidden: bool,
}

impl PointerMode {
    /// Free, visible pointer (`PointerGrab::None`, `hidden: false`).
    pub const FREE: Self = Self { grab: PointerGrab::None, hidden: false };

    /// Creates a `PointerMode` with `grab` and `hidden`.
    #[inline]
    pub const fn new(grab: PointerGrab, hidden: bool) -> Self {
        Self { grab, hidden }
    }

    /// Free, visible pointer (`PointerGrab::None`, `hidden: false`).
    #[inline]
    pub const fn free() -> Self {
        Self::FREE
    }

    /// Free pointer with a hidden cursor (`PointerGrab::None`, `hidden: true`).
    #[inline]
    pub const fn hidden() -> Self {
        Self { grab: PointerGrab::None, hidden: true }
    }

    /// Confined pointer with a visible cursor (`PointerGrab::Confined`, `hidden: false`).
    #[inline]
    pub const fn confined() -> Self {
        Self { grab: PointerGrab::Confined, hidden: false }
    }

    /// Locked pointer with a hidden cursor (`PointerGrab::Locked`, `hidden: true`).
    #[inline]
    pub const fn locked() -> Self {
        Self { grab: PointerGrab::Locked, hidden: true }
    }

    /// Returns a copy with `grab` set.
    #[inline]
    pub const fn with_grab(mut self, grab: PointerGrab) -> Self {
        self.grab = grab;
        self
    }

    /// Returns a copy with `hidden` set.
    #[inline]
    pub const fn with_hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    /// Whether the pointer is grabbed or hidden (not free).
    #[inline]
    pub const fn is_taken(self) -> bool {
        !matches!(self.grab, PointerGrab::None) || self.hidden
    }

    /// Compact 3-bit encoding for memo cache keys (`0..=5`).
    #[inline]
    #[doc(hidden)] pub const fn to_u8(self) -> u8 {
        let grab = match self.grab {
            PointerGrab::None => 0,
            PointerGrab::Confined => 1,
            PointerGrab::Locked => 2,
        };
        grab | ((self.hidden as u8) << 2)
    }
}

/// A mouse button press or release recorded while programmatic pointer mode is active
/// ([`Tx::take_raw_pointer_buttons`](crate::Tx::take_raw_pointer_buttons),
/// [`Runtime::take_raw_pointer_buttons`](crate::Runtime::take_raw_pointer_buttons)).
///
/// ```
/// use rune::{PointerButton, PointerButtonEvent};
///
/// let down = PointerButtonEvent::down(PointerButton::Primary);
/// let up = PointerButtonEvent::up(PointerButton::Primary);
/// assert!(down.pressed);
/// assert!(!up.pressed);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PointerButtonEvent {
    /// Which mouse button changed state.
    pub button: PointerButton,
    /// `true` on press (down), `false` on release (up).
    pub pressed: bool,
}

impl PointerButtonEvent {
    /// Creates a button event with explicit press/release state.
    #[inline]
    pub const fn new(button: PointerButton, pressed: bool) -> Self {
        Self { button, pressed }
    }

    /// Creates a button-down event (`pressed: true`).
    #[inline]
    pub const fn down(button: PointerButton) -> Self {
        Self { button, pressed: true }
    }

    /// Creates a button-up event (`pressed: false`).
    #[inline]
    pub const fn up(button: PointerButton) -> Self {
        Self { button, pressed: false }
    }
}
