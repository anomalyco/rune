//! Hidden top-level tool window receiving Windows power broadcasts (`WM_POWERBROADCAST`:
//! `PBT_APMSUSPEND`, `PBT_APMRESUMEAUTOMATIC`, `PBT_APMRESUMESUSPEND`) and session lock/unlock
//! notifications (`WM_WTSSESSION_CHANGE` via `WTSRegisterSessionNotification`), even when the
//! app has no visible window open.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::CStr;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, TRUE, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    RegisterClassW, SetWindowLongPtrW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW,
};

use super::{PowerEmit, WinWakeState, map_win_session_change, step_win_power};

/// `NOTIFY_FOR_THIS_SESSION`.
const NOTIFY_FOR_THIS_SESSION: u32 = 0;

type WtsRegister = unsafe extern "system" fn(HWND, u32) -> i32;
type WtsUnregister = unsafe extern "system" fn(HWND) -> i32;
type IsSystemResumeAutomaticFn = unsafe extern "system" fn() -> i32;

struct WatcherState {
    wake_state: Cell<WinWakeState>,
    emit: PowerEmit,
    is_resume_automatic: fn() -> bool,
}

/// Top-level hidden tool window listening for `WM_POWERBROADCAST` and `WM_WTSSESSION_CHANGE`
/// on the UI thread.
pub(super) struct Win32PowerWatch {
    hwnd: HWND,
    state: *mut WatcherState,
    wts_registered: bool,
}

impl Win32PowerWatch {
    pub(super) fn new(emit: PowerEmit) -> Option<Self> {
        Self::new_with_probe(emit, query_is_system_resume_automatic)
    }

    pub(super) fn new_with_probe(
        emit: PowerEmit,
        is_resume_automatic: fn() -> bool,
    ) -> Option<Self> {
        let class: Vec<u16> = "RunePowerWatch\0".encode_utf16().collect();
        // SAFETY: `class` is NUL-terminated and outlives both calls; the hidden tool window lives
        // on the UI thread and is destroyed in `Drop` before `state` is freed.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let state = Box::into_raw(Box::new(WatcherState {
            wake_state: Cell::new(WinWakeState::default()),
            emit,
            is_resume_automatic,
        }));
        // SAFETY: `hwnd` is a live window owned by this thread and `state` stays valid until
        // `Drop` clears `GWLP_USERDATA` and destroys `hwnd`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        }
        let wts_registered = wts_proc::<WtsRegister>(c"WTSRegisterSessionNotification")
            // SAFETY: registering session lock/unlock notifications on our live top-level window.
            .is_some_and(|register| unsafe { register(hwnd, NOTIFY_FOR_THIS_SESSION) != 0 });
        Some(Self { hwnd, state, wts_registered })
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Win32PowerWatch {
    fn drop(&mut self) {
        if self.wts_registered
            && let Some(unregister) = wts_proc::<WtsUnregister>(c"WTSUnRegisterSessionNotification")
        {
            // SAFETY: `self.hwnd` is still alive and was registered in `new_with_probe`.
            unsafe {
                unregister(self.hwnd);
            }
        }
        // SAFETY: clearing `GWLP_USERDATA` before `DestroyWindow` ensures `procedure` never
        // dereferences `self.state` during teardown; `self.state` came from `Box::into_raw`.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state));
        }
    }
}

fn query_is_system_resume_automatic() -> bool {
    // SAFETY: `kernel32.dll` is always loaded in Win32 processes; `IsSystemResumeAutomatic`
    // takes no parameters and returns `BOOL` (non-zero when the current resume is automatic).
    unsafe {
        let module = GetModuleHandleW(windows_sys::core::w!("kernel32.dll"));
        if module.is_null() {
            return true;
        }
        let Some(f) = GetProcAddress(module, c"IsSystemResumeAutomatic".as_ptr().cast()) else {
            return true;
        };
        let query: IsSystemResumeAutomaticFn = std::mem::transmute_copy(&f);
        query() != 0
    }
}

fn wts_proc<F: Copy>(name: &CStr) -> Option<F> {
    // SAFETY: loads `wtsapi32.dll` from System32 and resolves a documented NUL-terminated export
    // whose ABI matches `F`.
    unsafe {
        let module = LoadLibraryExW(
            windows_sys::core::w!("wtsapi32.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return None;
        }
        let f = GetProcAddress(module, name.as_ptr().cast())?;
        Some(std::mem::transmute_copy(&f))
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` is either 0 or the live `*mut WatcherState` installed by
    // `Win32PowerWatch::new_with_probe` on this thread.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
    if !ptr.is_null() {
        let state = unsafe { &*ptr };
        match message {
            WM_POWERBROADCAST => {
                let mut wake_state = state.wake_state.get();
                let event = step_win_power(&mut wake_state, wparam, state.is_resume_automatic);
                state.wake_state.set(wake_state);
                if let Some(event) = event {
                    (state.emit)(event);
                }
                return TRUE as LRESULT;
            }
            WM_WTSSESSION_CHANGE => {
                if let Some(event) = map_win_session_change(wparam) {
                    (state.emit)(event);
                }
            }
            _ => {}
        }
    }
    // SAFETY: parameters are forwarded unmodified to Windows' default window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
