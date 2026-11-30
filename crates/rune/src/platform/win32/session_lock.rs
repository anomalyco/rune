//! Locking the session (Win+L) wipes the secret Rune copied last, if the clipboard still holds it,
//! as `Tx::clear_secret_clipboard` does: a token copied and left there doesn't wait for its
//! countdown while the desk is empty. Each window asks for session notifications once, after its
//! first frame (`wtsapi32.dll` loads then, not with the process); the system posts
//! `WM_WTSSESSION_CHANGE` only when the session changes, so it costs nothing while idle.

#![allow(unsafe_code)]

use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{FreeLibrary, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_WTSSESSION_CHANGE};

const SUBCLASS: usize = 0x5255_4e4c;
/// `WTS_SESSION_LOCK`.
const SESSION_LOCK: usize = 0x7;
/// `NOTIFY_FOR_THIS_SESSION`.
const THIS_SESSION: u32 = 0;

type Register = unsafe extern "system" fn(HWND, u32) -> i32;
type Unregister = unsafe extern "system" fn(HWND) -> i32;

static EXPORTS: OnceLock<Option<(Register, Unregister)>> = OnceLock::new();

/// Loads `wtsapi32.dll` from System32 once and caches both session-notification exports.
fn exports() -> Option<(Register, Unregister)> {
    *EXPORTS.get_or_init(|| {
        // SAFETY: loads `wtsapi32.dll` from System32 once for the process and resolves both
        // documented exports with their exact `extern "system"` signatures.
        unsafe {
            let module = LoadLibraryExW(
                windows_sys::core::w!("wtsapi32.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            let reg = GetProcAddress(module, c"WTSRegisterSessionNotification".as_ptr().cast());
            let unreg = GetProcAddress(module, c"WTSUnRegisterSessionNotification".as_ptr().cast());
            match (reg, unreg) {
                (Some(reg), Some(unreg)) => {
                    Some((std::mem::transmute_copy(&reg), std::mem::transmute_copy(&unreg)))
                }
                _ => {
                    FreeLibrary(module);
                    None
                }
            }
        }
    })
}

/// Asks for `window`'s session notifications. Call it once, after the first frame.
pub(crate) fn install(window: &winit::window::Window) {
    let Some(hwnd) = super::hwnd(window) else { return };
    let Some((register, _)) = exports() else { return };
    // SAFETY: the subclass keeps no pointer and goes at WM_NCDESTROY; registering for a live
    // window this thread owns.
    unsafe {
        if SetWindowSubclass(hwnd, Some(procedure), SUBCLASS, 0) == 0 { return; }
        register(hwnd, THIS_SESSION);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: usize, l: isize, _: usize, _: usize) -> isize {
    if msg == WM_WTSSESSION_CHANGE {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if w == SESSION_LOCK {
                crate::clipboard::clear_secret_now();
            }
            #[cfg(feature = "windows-system-material")]
            if matches!(w, 0x1..=0x4) {
                crate::system_material::windows::notify_wm_setting_change();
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
