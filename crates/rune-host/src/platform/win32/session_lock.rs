//! Locking the session (Win+L) wipes the secret Rune copied last, if the clipboard still holds it,
//! as `Tx::clear_secret_clipboard` does: a token copied and left there doesn't wait for its
//! countdown while the desk is empty. Each window asks for session notifications once, after its
//! first frame (`wtsapi32.dll` loads then, not with the process); the system posts
//! `WM_WTSSESSION_CHANGE` only when the session changes, so it costs nothing while idle.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use winit::platform::windows::{Win32WtsSessionHook, WindowExtWindows};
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

#[doc(hidden)] pub type Register = unsafe extern "system" fn(HWND, u32) -> i32;
#[doc(hidden)] pub type Unregister = unsafe extern "system" fn(HWND) -> i32;

static EXPORTS: OnceLock<Option<(Register, Unregister)>> = OnceLock::new();
static SESSION_INACTIVE: AtomicBool = AtomicBool::new(false);
static REVALIDATE_PENDING: AtomicBool = AtomicBool::new(false);
static REVALIDATE_WAKER: Mutex<Option<crate::Waker>> = Mutex::new(None);

/// Classification of a Win32 `WM_WTSSESSION_CHANGE` `wParam` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SessionChange {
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
    #[doc(hidden)] pub const fn should_revalidate_surface(self) -> bool {
        match self {
            Self::Attached | Self::Unlocked => true,
            Self::Detached | Self::Locked => false,
        }
    }
}

/// Pure classifier for Win32 `WM_WTSSESSION_CHANGE` `wParam` codes.
#[doc(hidden)] pub const fn classify_session_change(wparam: usize) -> Option<SessionChange> {
    match wparam {
        CONSOLE_CONNECT | REMOTE_CONNECT => Some(SessionChange::Attached),
        CONSOLE_DISCONNECT | REMOTE_DISCONNECT => Some(SessionChange::Detached),
        SESSION_LOCK => Some(SessionChange::Locked),
        SESSION_UNLOCK => Some(SessionChange::Unlocked),
        _ => None,
    }
}

/// Registers the event-loop waker that delivers `WakeEvent::SessionRevalidate` when
/// `WM_WTSSESSION_CHANGE` changes session activity (lock/unlock or console/RDP detach/attach).
/// Performs zero OS calls.
#[doc(hidden)] pub fn set_revalidate_waker(waker: crate::Waker) {
    *REVALIDATE_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

/// Whether the Windows session is currently locked or detached
/// (`WTS_SESSION_LOCK`, `WTS_CONSOLE_DISCONNECT`, or `WTS_REMOTE_DISCONNECT`).
pub(crate) fn is_session_inactive() -> bool {
    SESSION_INACTIVE.load(Ordering::Acquire)
}

/// Consumes a coalesced pending session-revalidation wake.
#[doc(hidden)] pub fn take_revalidate_pending() -> bool {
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
#[doc(hidden)] pub fn exports() -> Option<(Register, Unregister)> {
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
#[doc(hidden)] pub fn cached_exports() -> Option<(Register, Unregister)> {
    EXPORTS.get().copied().flatten()
}

/// How `install` went, for the startup spans (`startup.hook.session_lock`). Nothing acts on
/// it: a window whose registration failed goes on without the wipe, as before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Installed {
    Registered,
    /// `WTSRegisterSessionNotification` returned false; the subclass stays.
    RegisterFailed,
    SubclassFailed,
    /// `wtsapi32.dll` or its exports couldn't be loaded.
    NoExports,
    NoWindow,
}

impl Installed {
    #[doc(hidden)] pub const fn name(self) -> &'static str {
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
#[doc(hidden)] pub fn install(window: &winit::window::Window) -> Installed {
    let Some(hwnd) = super::hwnd(window) else {
        return Installed::NoWindow;
    };
    let Some((register, _)) = exports() else {
        return Installed::NoExports;
    };
    let hook = Win32WtsSessionHook {
        on_session_change,
        unregister: unregister_session_notification,
    };
    if !window.set_win32_wts_session_hook(Some(hook)) {
        return Installed::SubclassFailed;
    }
    // SAFETY: `hwnd` is a live window owned by this thread; `unregister` runs at `WM_NCDESTROY`.
    if unsafe { register(hwnd, THIS_SESSION) } != 0 {
        Installed::Registered
    } else {
        Installed::RegisterFailed
    }
}

fn on_session_change(_hwnd: isize, wparam: usize) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(change) = classify_session_change(wparam) {
            if change == SessionChange::Locked {
                crate::overlay::runtime_hooks::shell_presenters::clipboard_clear_secret_now();
            }
            #[cfg(feature = "windows-system-material")]
            if matches!(change, SessionChange::Attached | SessionChange::Detached) {
                crate::window::shell_hooks::system_material_windows_notify_wm_setting_change();
            }
            let inactive = matches!(change, SessionChange::Locked | SessionChange::Detached);
            let changed = SESSION_INACTIVE.swap(inactive, Ordering::AcqRel) != inactive;
            if changed || change.should_revalidate_surface() {
                notify_session_revalidate();
            }
        }
    }))
    .ok();
}

fn unregister_session_notification(hwnd: isize) {
    if let Some((_, unregister)) = EXPORTS.get().copied().flatten() {
        // SAFETY: the window is still alive during `WM_NCDESTROY`; `EXPORTS` is already cached
        // with zero loader or filesystem I/O.
        unsafe { unregister(hwnd as HWND); }
    }
}
