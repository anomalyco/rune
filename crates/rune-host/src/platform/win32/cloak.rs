//! Keeps a window off screen until its frame lands. Windows shows a window before anything
//! presents into it, and DWM fills that empty client area white for a frame or more (Hex #850).
//! Full-screen toggles also change `WS_CAPTION`/`WS_THICKFRAME` while DWM composes asynchronously;
//! cloaking with `DWMWA_TRANSITIONS_FORCEDISABLED` until the resized frame finishes prevents DWM
//! from composing the classic non-client border, a transition ghost, or a stale-size swap chain.
//! Cloaked, DWM composes the window and it takes paints and presents, but nothing of it reaches
//! the screen.
//!
//! A window that should take the focus doesn't take it as it shows: activating it starts the
//! thread's text services (TSF), about 7,500 µs on the UI thread, and that would come before the
//! frame. It shows without activating and activates as the cloak lifts, once its frame is up.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::time::Instant;

use rune_win32::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
};
use winit::platform::windows::WindowExtWindows;

/// Whether DWM keeps the window off screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CloakState {
    /// On screen (or hidden the ordinary way).
    #[default]
    Lifted,
    /// Cloaked until its frame lands, or `until` at the latest; `activate` when it takes the
    /// focus as it comes on screen; `suppress_transitions` when `DWMWA_TRANSITIONS_FORCEDISABLED`
    /// is held across the transition and restored after `DwmFlush` on uncloak; `sync_fullscreen`
    /// when `ITaskbarList2::MarkFullscreenWindow` must be re-applied after uncloaking.
    Held { until: Instant, activate: bool, suppress_transitions: bool, sync_fullscreen: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CloakEvent {
    /// Cloak until `until` at the latest, activating on lift if asked, optionally disabling DWM
    /// transition animations until after the uncloaked frame is flushed, and optionally
    /// re-syncing Explorer's fullscreen taskbar state after uncloaking.
    Hold { until: Instant, activate: bool, suppress_transitions: bool, sync_fullscreen: bool },
    /// Making the GPU took part of the wait: give up at `until` instead.
    Extend { until: Instant },
    /// Its frame landed.
    Lift,
    /// It hid: off without taking the focus.
    Hidden,
    /// The loop turned at `now`.
    Tick { now: Instant },
}

/// What a cloak transition asks DWM for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CloakEffect {
    None,
    /// Cloak the window, disabling DWM transitions first when `suppress_transitions` is true.
    Cloak { suppress_transitions: bool },
    /// Already cloaked: disable DWM transitions until the cloak lifts.
    SuppressTransitions,
    /// Uncloak, flush and restore DWM transitions when `restore_transitions` is true, activate
    /// the window when asked, and re-sync the fullscreen taskbar mark when `sync_fullscreen` is
    /// true.
    Uncloak { activate: bool, restore_transitions: bool, sync_fullscreen: bool },
}

impl CloakState {
    #[doc(hidden)] pub fn step(self, event: CloakEvent) -> (CloakState, CloakEffect) {
        match (self, event) {
            (CloakState::Lifted, CloakEvent::Hold { until, activate, suppress_transitions, sync_fullscreen }) => (
                CloakState::Held { until, activate, suppress_transitions, sync_fullscreen },
                CloakEffect::Cloak { suppress_transitions },
            ),
            (
                CloakState::Held { activate: was, suppress_transitions: was_sup, sync_fullscreen: was_sync, .. },
                CloakEvent::Hold { until, activate, suppress_transitions, sync_fullscreen },
            ) => (
                CloakState::Held {
                    until,
                    activate: was || activate,
                    suppress_transitions: was_sup || suppress_transitions,
                    sync_fullscreen: was_sync || sync_fullscreen,
                },
                if !was_sup && suppress_transitions {
                    CloakEffect::SuppressTransitions
                } else {
                    CloakEffect::None
                },
            ),
            (CloakState::Held { activate, suppress_transitions, sync_fullscreen, .. }, CloakEvent::Extend { until }) => (
                CloakState::Held { until, activate, suppress_transitions, sync_fullscreen },
                CloakEffect::None,
            ),
            (CloakState::Held { activate, suppress_transitions, sync_fullscreen, .. }, CloakEvent::Lift) => (
                CloakState::Lifted,
                CloakEffect::Uncloak { activate, restore_transitions: suppress_transitions, sync_fullscreen },
            ),
            (CloakState::Held { suppress_transitions, .. }, CloakEvent::Hidden) => (
                CloakState::Lifted,
                CloakEffect::Uncloak { activate: false, restore_transitions: suppress_transitions, sync_fullscreen: false },
            ),
            (CloakState::Held { until, activate, suppress_transitions, sync_fullscreen }, CloakEvent::Tick { now })
                if until <= now =>
            {
                (
                    CloakState::Lifted,
                    CloakEffect::Uncloak { activate, restore_transitions: suppress_transitions, sync_fullscreen },
                )
            }
            (state, _) => (state, CloakEffect::None),
        }
    }
}

/// Narrow Win32/DWM seam for [`Cloak`] so transition ordering and rollback can be verified in
/// unit tests without creating native windows.
#[doc(hidden)] pub trait CloakSeam {
    fn set_cloaked(&mut self, cloaked: bool) -> bool;
    fn set_transitions_disabled(&mut self, disabled: bool);
    fn dwm_flush(&mut self);
    fn activate(&mut self);
    fn sync_fullscreen(&mut self);
}

struct RealCloakSeam<'a> {
    #[doc(hidden)] pub window: &'a winit::window::Window,
}

struct KeepCloakedSeam<'a, S> {
    #[doc(hidden)] pub inner: &'a mut S,
}

impl<S: CloakSeam> CloakSeam for KeepCloakedSeam<'_, S> {
    fn set_cloaked(&mut self, cloaked: bool) -> bool {
        if !cloaked {
            return true;
        }
        self.inner.set_cloaked(true)
    }
    fn set_transitions_disabled(&mut self, disabled: bool) {
        self.inner.set_transitions_disabled(disabled);
    }
    fn dwm_flush(&mut self) {
        self.inner.dwm_flush();
    }
    fn activate(&mut self) {}
    fn sync_fullscreen(&mut self) {}
}

impl CloakSeam for RealCloakSeam<'_> {
    fn set_cloaked(&mut self, cloaked: bool) -> bool { set_cloaked(self.window, cloaked) }
    fn set_transitions_disabled(&mut self, disabled: bool) { set_transitions_disabled(self.window, disabled); }
    fn dwm_flush(&mut self) {
        // SAFETY: `DwmFlush` takes no arguments and waits for DWM to compose the current frame.
        unsafe { let _ = DwmFlush(); }
    }
    fn activate(&mut self) { activate(self.window); }
    fn sync_fullscreen(&mut self) { let _ = sync_fullscreen_taskbar(self.window); }
}

/// A window's cloak.
#[derive(Default)]
#[doc(hidden)] pub struct Cloak {
    #[doc(hidden)] pub state: Cell<CloakState>,
}

impl Cloak {
    /// Cloaks the window until `lift`, or `until` at the latest; with `activate` it takes
    /// the focus as the cloak lifts.
    #[doc(hidden)] pub fn hold(&self, window: &winit::window::Window, until: Instant, activate: bool) {
        self.apply(window, CloakEvent::Hold { until, activate, suppress_transitions: false, sync_fullscreen: false });
    }

    /// Cloaks the window with DWM transitions disabled until `lift` (or `until` at the latest),
    /// flushing DWM before re-enabling transitions so style/size switches never flash a ghost or
    /// classic frame.
    #[doc(hidden)] pub fn hold_without_transitions(&self, window: &winit::window::Window, until: Instant, activate: bool) {
        self.apply(window, CloakEvent::Hold { until, activate, suppress_transitions: true, sync_fullscreen: false });
    }

    /// Cloaks a window across a fullscreen show or transition, re-syncing
    /// `ITaskbarList2::MarkFullscreenWindow` once the cloak lifts and DWM flushes.
    #[doc(hidden)] pub fn hold_fullscreen(&self, window: &winit::window::Window, until: Instant, activate: bool) {
        self.apply(window, CloakEvent::Hold { until, activate, suppress_transitions: true, sync_fullscreen: true });
    }

    /// Cloaks an already-visible window across an in-place fullscreen frame/size transition
    /// without stealing or re-running focus activation, re-syncing the taskbar once uncloaked.
    #[doc(hidden)] pub fn hold_transition(&self, window: &winit::window::Window, until: Instant) {
        self.hold_fullscreen(window, until, false);
    }

    #[doc(hidden)] pub fn held(&self) -> bool { self.state.get() != CloakState::Lifted }

    /// Whether a presented frame of `surface` physical pixels matches the window's current
    /// `window_inner` size (respecting `drawable_size`'s zero/texture-limit guard), so lifting a
    /// transition cloak never exposes a stale pre-resize swap chain.
    #[doc(hidden)] pub fn size_matches(surface: (u32, u32), window_inner: (u32, u32), max_dim: u32) -> bool {
        if window_inner.0 == 0 || window_inner.1 == 0 || window_inner.0 > max_dim || window_inner.1 > max_dim {
            return true;
        }
        surface == window_inner
    }

    /// Moves a held cloak's deadline, as when making the GPU took part of it.
    #[doc(hidden)] pub fn extend(&self, until: Instant) {
        self.state.set(self.state.get().step(CloakEvent::Extend { until }).0);
    }

    /// When the cloak gives up on a frame.
    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match self.state.get() {
            CloakState::Held { until, .. } => Some(until),
            CloakState::Lifted => None,
        }
    }

    /// Uncloaks: its frame landed. When `concealed` is true, transitions to `Lifted` (and
    /// restores any suppressed DWM transitions) without clearing `DWMWA_CLOAK` or activating.
    #[doc(hidden)] pub fn lift(&self, window: &winit::window::Window, concealed: bool) {
        self.apply_with_concealed(CloakEvent::Lift, concealed, &mut RealCloakSeam { window });
    }

    /// Uncloaks a window that hid, without activating it.
    #[doc(hidden)] pub fn hidden(&self, window: &winit::window::Window) { self.apply(window, CloakEvent::Hidden); }

    /// Uncloaks once `now` is past the deadline. When `concealed` is true, transitions to
    /// `Lifted` without clearing `DWMWA_CLOAK` or activating.
    #[doc(hidden)] pub fn lift_if_due(&self, window: &winit::window::Window, now: Instant, concealed: bool) {
        self.apply_with_concealed(CloakEvent::Tick { now }, concealed, &mut RealCloakSeam { window });
    }

    fn apply(&self, window: &winit::window::Window, event: CloakEvent) {
        self.apply_with(event, &mut RealCloakSeam { window });
    }

    #[doc(hidden)] pub fn apply_with_concealed(&self, event: CloakEvent, concealed: bool, seam: &mut impl CloakSeam) {
        if concealed {
            self.apply_with(event, &mut KeepCloakedSeam { inner: seam });
        } else {
            self.apply_with(event, seam);
        }
    }

    #[doc(hidden)] pub fn apply_with(&self, event: CloakEvent, seam: &mut impl CloakSeam) {
        let (next, effect) = self.state.get().step(event);
        match effect {
            CloakEffect::None => self.state.set(next),
            // A window DWM won't cloak shows as it is: nothing is held, transitions are restored,
            // and it activates now if requested.
            CloakEffect::Cloak { suppress_transitions } => {
                if suppress_transitions { seam.set_transitions_disabled(true); }
                if seam.set_cloaked(true) {
                    self.state.set(next);
                } else {
                    self.state.set(CloakState::Lifted);
                    if suppress_transitions { seam.set_transitions_disabled(false); }
                    if matches!(next, CloakState::Held { activate: true, .. }) { seam.activate(); }
                }
            }
            CloakEffect::SuppressTransitions => {
                self.state.set(next);
                seam.set_transitions_disabled(true);
            }
            CloakEffect::Uncloak { activate: then, restore_transitions, sync_fullscreen } => {
                self.state.set(next);
                seam.set_cloaked(false);
                if restore_transitions {
                    seam.dwm_flush();
                    seam.set_transitions_disabled(false);
                }
                crate::marks::mark("window.uncloaked");
                if then { seam.activate(); }
                if sync_fullscreen { seam.sync_fullscreen(); }
            }
        }
    }
}

#[doc(hidden)] pub fn set_cloaked(window: &winit::window::Window, cloaked: bool) -> bool {
    let Some(hwnd) = super::hwnd(window) else { return false };
    let value = i32::from(cloaked);
    // SAFETY: DWMWA_CLOAK reads one BOOL from `value` for a window this thread owns.
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK as u32, (&raw const value).cast(), 4) >= 0 }
}

/// Re-syncs `ITaskbarList2::MarkFullscreenWindow` for `window` after uncloaking.
#[doc(hidden)] pub fn sync_fullscreen_taskbar(window: &winit::window::Window) -> bool {
    window.win32_hwnd().is_some_and(winit::platform::windows::sync_hwnd_fullscreen_taskbar)
}

/// Applies `DWMWA_CLOAK` for `WindowHandle::set_concealed`, flushing DWM and re-syncing
/// Explorer's fullscreen taskbar mark whenever unconcealing so both entering and exiting
/// fullscreen while concealed propagate cleanly on reveal.
#[doc(hidden)] pub fn set_concealed_cloaked(window: &winit::window::Window, cloaked: bool) -> bool {
    set_concealed_cloaked_with(cloaked, &mut RealCloakSeam { window })
}

/// Seam-driven implementation of [`set_concealed_cloaked`] for unit tests without native windows.
#[doc(hidden)] pub fn set_concealed_cloaked_with(cloaked: bool, seam: &mut impl CloakSeam) -> bool {
    if !seam.set_cloaked(cloaked) { return false; }
    if !cloaked {
        seam.dwm_flush();
        seam.sync_fullscreen();
    }
    true
}

#[doc(hidden)] pub fn set_transitions_disabled(window: &winit::window::Window, disabled: bool) {
    let Some(hwnd) = super::hwnd(window) else { return };
    let value = i32::from(disabled);
    // SAFETY: DWMWA_TRANSITIONS_FORCEDISABLED reads one BOOL from `value` for a live window.
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED as u32, (&raw const value).cast(), 4) };
}

/// Brings the window to the foreground and gives it the focus, as a show that activates would,
/// when this process may take the foreground (a launch by the user). Otherwise it stays where a
/// show without the foreground puts it, below the foreground window: a `SetForegroundWindow` that
/// Windows refuses also holds the window under the foreground window from then on, so another
/// process's `HWND_TOPMOST` (PowerToys' Always On Top) succeeds and changes nothing.
/// `AllowSetForegroundWindow` for this process fails exactly when this process can't take it.
/// The launch's first window doesn't take the foreground when whoever started the process asked
/// for a show without activation (`STARTUPINFO`'s `SW_SHOWNOACTIVATE`, `SW_SHOWNA`, a minimized
/// show), as Windows applies that to a first `ShowWindow`: a script or a test that starts the app
/// in the background keeps the user's window in front.
#[doc(hidden)] pub fn activate(window: &winit::window::Window) {
    let Some(hwnd) = super::hwnd(window) else { return };
    if launch_asks_no_activation() || !take_foreground(hwnd) { return; }
    crate::marks::mark("window.activated");
}

/// Brings `hwnd` to the foreground and gives it the focus when this process may take the
/// foreground, and otherwise leaves it where it is (see `activate`). False when it may not.
#[doc(hidden)] pub fn take_foreground(hwnd: rune_win32::Win32::Foundation::HWND) -> bool {
    // SAFETY: plain calls on this process's id and a window this thread owns.
    unsafe {
        if rune_win32::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(rune_win32::Win32::System::Threading::GetCurrentProcessId()) == 0 { return false; }
        rune_win32::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
    }
    true
}

/// Whether this is the launch's first activation and the launch asked for none (see `activate`).
fn launch_asks_no_activation() -> bool {
    use rune_win32::Win32::System::Threading::{GetStartupInfoW, STARTF_USESHOWWINDOW, STARTUPINFOW};
    use rune_win32::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE};
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if !FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) { return false; }
    // SAFETY: GetStartupInfoW fills the struct whose size it's given.
    let info = unsafe {
        let mut info: STARTUPINFOW = std::mem::zeroed();
        info.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        GetStartupInfoW(&mut info);
        info
    };
    info.dwFlags & STARTF_USESHOWWINDOW != 0 && [SW_SHOWNOACTIVATE, SW_SHOWNA, SW_SHOWMINNOACTIVE, SW_MINIMIZE].contains(&i32::from(info.wShowWindow))
}
