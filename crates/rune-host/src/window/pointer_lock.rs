//! Desktop window seam for unified pointer lock (`El::pointer_lock`) and programmatic pointer
//! mode (`Tx::set_pointer_mode`): cursor grab mode negotiation, cursor hiding while focused, and
//! per-platform raw motion scaling.
//!
//! Platform grab modes (matching winit 0.30):
//! - **Windows**: `CursorGrabMode::Locked` (1x1 cursor clip) and `CursorGrabMode::Confined`
//!   (client-rect clip); `DeviceEvent::MouseMotion` carries raw device counts divided by
//!   `scale_factor()`.
//! - **macOS**: `CursorGrabMode::Locked` (`CGAssociateMouseAndMouseCursorPosition(false)`);
//!   `Confined` is unsupported (`NotSupported`, reported as `PointerGrab::None`);
//!   `DeviceEvent::MouseMotion` already reports logical points.
//! - **Wayland**: `CursorGrabMode::Locked` and `CursorGrabMode::Confined` via
//!   `zwp_pointer_constraints_v1`; `DeviceEvent::MouseMotion` (`zwp_relative_pointer_v1`)
//!   reports logical units.
//! - **X11**: `CursorGrabMode::Locked` returns `NotSupported`, so it falls back to
//!   `CursorGrabMode::Confined` (`xcb_grab_pointer`) and reports `PointerGrab::Confined`;
//!   XInput2 `RawMotion` device counts are divided by `scale_factor()`.
//! - **Web**: `El::pointer_lock` is handled asynchronously in `platform/web` via the browser
//!   Pointer Lock API; programmatic `Tx::set_pointer_mode` stays `PointerMode::FREE`.
//! - **Android (API 26+)**: `El::pointer_lock` is handled asynchronously in `platform/android` via
//!   `View.requestPointerCapture()`; programmatic `Tx::set_pointer_mode` stays `PointerMode::FREE`.
//! - **iOS, Android API < 26 & native overlays**: pointer lock and grab are disabled
//!   (`LockPolicy::Unsupported`).

use winit::window::CursorGrabMode;

use crate::el::Cursor;
#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::LockEffect;
use crate::runtime::RuntimeCore;
use crate::window::surface::Win;
use crate::{PointerGrab, PointerMode};

/// Outcome of applying a [`LockEffect`] through a window cursor-grab seam.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum GrabOutcome {
    /// Applied `CursorGrabMode::Locked`.
    Locked,
    /// `Locked` was refused; fell back to `CursorGrabMode::Confined`.
    Confined,
    /// Released the grab (`CursorGrabMode::None`).
    Released,
}

/// Applies a declarative [`LockEffect`] through `set_grab`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn apply_grab_with<E>(
    effect: LockEffect,
    set_grab: impl FnMut(CursorGrabMode) -> Result<(), E>,
) -> Result<GrabOutcome, (E, E)> {
    let target = match effect {
        LockEffect::Grab => PointerGrab::Locked,
        LockEffect::Ungrab => PointerGrab::None,
    };
    apply_grab_mode_with(target, set_grab).map(|actual| match (effect, actual) {
        (LockEffect::Ungrab, _) => GrabOutcome::Released,
        (LockEffect::Grab, PointerGrab::Locked) => GrabOutcome::Locked,
        (LockEffect::Grab, PointerGrab::Confined) => GrabOutcome::Confined,
        (LockEffect::Grab, PointerGrab::None) => GrabOutcome::Released,
    })
}

/// Applies a [`PointerGrab`] target through `set_grab`:
/// - `PointerGrab::Locked`: tries `CursorGrabMode::Locked` first, falling back to
///   `CursorGrabMode::Confined`; returns `Err((locked_err, confined_err))` when both fail.
/// - `PointerGrab::Confined`: tries `CursorGrabMode::Confined` only (never upgrades to `Locked`),
///   returning `Ok(PointerGrab::None)` if unsupported (such as macOS).
/// - `PointerGrab::None`: calls `CursorGrabMode::None`, ignoring errors.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn apply_grab_mode_with<E>(
    target: PointerGrab,
    mut set_grab: impl FnMut(CursorGrabMode) -> Result<(), E>,
) -> Result<PointerGrab, (E, E)> {
    match target {
        PointerGrab::Locked => match set_grab(CursorGrabMode::Locked) {
            Ok(()) => Ok(PointerGrab::Locked),
            Err(locked_err) => match set_grab(CursorGrabMode::Confined) {
                Ok(()) => Ok(PointerGrab::Confined),
                Err(confined_err) => Err((locked_err, confined_err)),
            },
        },
        PointerGrab::Confined => match set_grab(CursorGrabMode::Confined) {
            Ok(()) => Ok(PointerGrab::Confined),
            Err(_) => Ok(PointerGrab::None),
        },
        PointerGrab::None => {
            // Releasing a grab the OS already dropped (for example on focus loss) is benign.
            set_grab(CursorGrabMode::None).ok();
            Ok(PointerGrab::None)
        }
    }
}

/// Per-window OS grab state cached on `Win` so repeated frames with an unchanged pointer mode
/// issue zero `set_cursor_grab` calls, while a recreated window starts cleanly ungrabbed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowPointerGrab {
    #[doc(hidden)] pub target: PointerGrab,
    #[doc(hidden)] pub actual: PointerGrab,
}

impl WindowPointerGrab {
    /// Synchronises `rt`'s unified pointer grab/mode state with the window's `set_grab` seam.
    /// Returns `Some((locked_err, confined_err))` when `PointerGrab::Locked` failed both `Locked`
    /// and `Confined` on a transition.
    #[doc(hidden)] pub fn sync_with<E>(
        &mut self,
        rt: &mut RuntimeCore,
        focused: bool,
        set_grab: impl FnMut(CursorGrabMode) -> Result<(), E>,
    ) -> Option<(E, E)> {
        rt.sync_pointer_focus(focused);
        let desire = rt.pointer_grab_desire(focused);
        let mut locked_failure = None;
        if desire.grab != self.target {
            match apply_grab_mode_with(desire.grab, set_grab) {
                Ok(actual) => {
                    self.target = desire.grab;
                    self.actual = actual;
                }
                Err(errs) => {
                    self.target = desire.grab;
                    self.actual = PointerGrab::None;
                    locked_failure = Some(errs);
                }
            }
        }
        if let Some(req) = desire.programmatic {
            let grab = match req.grab {
                PointerGrab::None => PointerGrab::None,
                PointerGrab::Confined | PointerGrab::Locked => self.actual,
            };
            rt.report_applied_pointer_mode(PointerMode { grab, hidden: req.hidden });
        } else {
            rt.report_applied_pointer_mode(PointerMode::FREE);
        }
        locked_failure
    }
}

/// Platform unit convention for `winit::event::DeviceEvent::MouseMotion`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MotionPlatform {
    /// macOS (`NSEvent` delta) and Wayland (`zwp_relative_pointer_v1`): already logical points.
    LogicalPoints,
    /// Windows (`WM_INPUT`) and X11 (XInput2 `RawMotion`): device counts divided by `scale_factor`.
    DeviceCounts,
}

impl MotionPlatform {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn for_host(wayland: bool) -> Self {
        if cfg!(target_os = "macos") || wayland {
            Self::LogicalPoints
        } else {
            Self::DeviceCounts
        }
    }
}

/// Scales raw `DeviceEvent::MouseMotion` `(dx, dy)` into Rune points (`[f32; 2]`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn scale_motion(
    dx: f64,
    dy: f64,
    scale_factor: f64,
    platform: MotionPlatform,
) -> [f32; 2] {
    let div = match platform {
        MotionPlatform::LogicalPoints => 1.0,
        MotionPlatform::DeviceCounts => scale_factor.max(f64::EPSILON),
    };
    [(dx / div) as f32, (dy / div) as f32]
}

/// Resolves the window cursor while accounting for pointer lock / hidden pointer mode and window
/// focus: forces `Cursor::Hidden` whenever `hide_cursor && focused`; otherwise `Cursor::Hidden`
/// falls back to `Cursor::Default` when unfocused.
#[inline]
#[doc(hidden)] pub fn resolve_cursor(cursor: Cursor, hide_cursor: bool, focused: bool) -> Cursor {
    if hide_cursor && focused {
        return Cursor::Hidden;
    }
    match cursor {
        Cursor::Hidden if !focused => Cursor::Default,
        other => other,
    }
}

impl Win {
    /// Applies any pending pointer-lock or programmatic pointer-mode grab transition owed by `rt`
    /// to the native window and reports the OS-applied programmatic mode back into `rt`.
    #[doc(hidden)] pub fn apply_pointer_lock_core(&mut self, rt: &mut RuntimeCore, focused: bool) {
        let window = &self.window;
        if let Some((locked_err, confined_err)) =
            self.pointer_grab.sync_with(rt, focused, |mode| window.set_cursor_grab(mode))
        {
            eprintln!(
                "rune: pointer lock grab failed (Locked: {locked_err}; Confined: {confined_err})"
            );
        }
    }
}
