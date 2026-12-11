//! Locking the session (Win+L) wipes the secret Rune copied last, if the clipboard still holds it,
//! as `Tx::clear_secret_clipboard` does: a token copied and left there doesn't wait for its
//! countdown while the desk is empty. Each window asks for session notifications once, after its
//! first frame (`wtsapi32.dll` loads then, not with the process); the system posts
//! `WM_WTSSESSION_CHANGE` only when the session changes, so it costs nothing while idle.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_WTSSESSION_CHANGE};

const SUBCLASS: usize = 0x5255_4e4c;
/// `WTS_CONSOLE_CONNECT`.
const CONSOLE_CONNECT: usize = 0x1;
/// `WTS_CONSOLE_DISCONNECT`.
const CONSOLE_DISCONNECT: usize = 0x2;
/// `WTS_REMOTE_CONNECT`.
const REMOTE_CONNECT: usize = 0x3;
/// `WTS_REMOTE_DISCONNECT`.
const REMOTE_DISCONNECT: usize = 0x4;
/// `WTS_SESSION_LOCK`.
const SESSION_LOCK: usize = 0x7;
/// `WTS_SESSION_UNLOCK`.
const SESSION_UNLOCK: usize = 0x8;
/// `NOTIFY_FOR_THIS_SESSION`.
const THIS_SESSION: u32 = 0;

pub(crate) type Register = unsafe extern "system" fn(HWND, u32) -> i32;
pub(crate) type Unregister = unsafe extern "system" fn(HWND) -> i32;

static EXPORTS: OnceLock<Option<(Register, Unregister)>> = OnceLock::new();
static REVALIDATE_PENDING: AtomicBool = AtomicBool::new(false);
static REVALIDATE_WAKER: Mutex<Option<crate::Waker>> = Mutex::new(None);

/// Classification of a Win32 `WM_WTSSESSION_CHANGE` `wParam` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionChange {
    /// Console or RDP session attached (`WTS_CONSOLE_CONNECT` / `WTS_REMOTE_CONNECT`).
    Attached,
    /// Console or RDP session detached (`WTS_CONSOLE_DISCONNECT` / `WTS_REMOTE_DISCONNECT`).
    Detached,
    /// Interactive desktop locked (`WTS_SESSION_LOCK`).
    Locked,
    /// Interactive desktop unlocked (`WTS_SESSION_UNLOCK`).
    Unlocked,
}

impl SessionChange {
    /// Whether this transition should trigger surface/DirectComposition revalidation on live
    /// windows (without unconditionally recreating healthy devices).
    pub(crate) const fn should_revalidate_surface(self) -> bool {
        match self {
            Self::Attached | Self::Unlocked => true,
            Self::Detached | Self::Locked => false,
        }
    }
}

/// Pure classifier for Win32 `WM_WTSSESSION_CHANGE` `wParam` codes.
pub(crate) const fn classify_session_change(wparam: usize) -> Option<SessionChange> {
    match wparam {
        CONSOLE_CONNECT | REMOTE_CONNECT => Some(SessionChange::Attached),
        CONSOLE_DISCONNECT | REMOTE_DISCONNECT => Some(SessionChange::Detached),
        SESSION_LOCK => Some(SessionChange::Locked),
        SESSION_UNLOCK => Some(SessionChange::Unlocked),
        _ => None,
    }
}

/// Registers the event-loop waker that delivers `WakeEvent::SessionRevalidate` when
/// `WM_WTSSESSION_CHANGE` signals a console/RDP attach or desktop unlock. Performs zero OS calls.
pub(crate) fn set_revalidate_waker(waker: crate::Waker) {
    *REVALIDATE_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

/// Consumes a coalesced pending session-revalidation wake.
pub(crate) fn take_revalidate_pending() -> bool {
    REVALIDATE_PENDING.swap(false, Ordering::AcqRel)
}

fn notify_session_revalidate() {
    if REVALIDATE_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let waker = REVALIDATE_WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(wake) = waker {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).is_err() {
            REVALIDATE_PENDING.store(false, Ordering::Release);
        }
    } else {
        REVALIDATE_PENDING.store(false, Ordering::Release);
    }
}

/// Loads `wtsapi32.dll` from System32 once via the process-wide cache and caches both
/// session-notification exports.
pub(crate) fn exports() -> Option<(Register, Unregister)> {
    *EXPORTS.get_or_init(|| {
        // SAFETY: `wtsapi32.dll` stays loaded in the process-wide cache and both exports are
        // resolved with their documented `extern "system"` signatures.
        unsafe {
            let module = super::load_system_dll("wtsapi32.dll");
            if module.is_null() {
                return None;
            }
            let reg = GetProcAddress(module, c"WTSRegisterSessionNotification".as_ptr().cast())?;
            let unreg = GetProcAddress(module, c"WTSUnRegisterSessionNotification".as_ptr().cast())?;
            Some((std::mem::transmute_copy(&reg), std::mem::transmute_copy(&unreg)))
        }
    })
}

/// Returns already-cached session-notification exports without touching the DLL loader.
pub(crate) fn cached_exports() -> Option<(Register, Unregister)> {
    EXPORTS.get().copied().flatten()
}

/// How `install` went, for the startup spans (`startup.hook.session_lock`). Nothing acts on
/// it: a window whose registration failed goes on without the wipe, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Installed {
    Registered,
    /// `WTSRegisterSessionNotification` returned false; the subclass stays.
    RegisterFailed,
    SubclassFailed,
    /// `wtsapi32.dll` or its exports couldn't be loaded.
    NoExports,
    NoWindow,
}

impl Installed {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Registered => "installed",
            Self::RegisterFailed => "register_failed",
            Self::SubclassFailed => "subclass_failed",
            Self::NoExports => "no_exports",
            Self::NoWindow => "no_window",
        }
    }
}

/// Asks for `window`'s session notifications. Call it once, after the first frame.
pub(crate) fn install(window: &winit::window::Window) -> Installed {
    let Some(hwnd) = super::hwnd(window) else {
        return Installed::NoWindow;
    };
    let Some((register, _)) = exports() else {
        return Installed::NoExports;
    };
    // SAFETY: the subclass keeps no pointer and goes at WM_NCDESTROY; registering for a live
    // window this thread owns.
    unsafe {
        if SetWindowSubclass(hwnd, Some(procedure), SUBCLASS, 0) == 0 {
            return Installed::SubclassFailed;
        }
        if register(hwnd, THIS_SESSION) != 0 {
            Installed::Registered
        } else {
            Installed::RegisterFailed
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: usize, l: isize, _: usize, _: usize) -> isize {
    if msg == WM_WTSSESSION_CHANGE {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(change) = classify_session_change(w) {
                if change == SessionChange::Locked {
                    crate::clipboard::clear_secret_now();
                }
                #[cfg(feature = "windows-system-material")]
                if matches!(change, SessionChange::Attached | SessionChange::Detached) {
                    crate::system_material::windows::notify_wm_setting_change();
                }
                if change.should_revalidate_surface() {
                    notify_session_revalidate();
                }
            }
        }))
        .ok();
    }
    if msg == WM_NCDESTROY {
        if let Some((_, unregister)) = EXPORTS.get().copied().flatten() {
            // SAFETY: the window is still alive during WM_NCDESTROY; `EXPORTS` is already cached
            // with zero loader or filesystem I/O.
            unsafe { unregister(hwnd); }
        }
        // SAFETY: removes this subclass from the window it was set on.
        unsafe { RemoveWindowSubclass(hwnd, Some(procedure), SUBCLASS) };
    }
    // SAFETY: passes every message on.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}
