//! Hidden top-level tool window receiving Windows system clock (`WM_TIMECHANGE`), time-zone
//! (`WM_SETTINGCHANGE`), and resume (`WM_POWERBROADCAST` / `PBT_APMRESUMEAUTOMATIC`)
//! notifications on the UI thread, even when no visible Rune window is open.

#![allow(unsafe_code)]

use std::cell::Cell;

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, TRUE, WPARAM};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    RegisterClassW, SetWindowLongPtrW, WNDCLASSW, WS_EX_TOOLWINDOW,
};

use super::{
    ClockEmit, WIN_WM_POWERBROADCAST, WIN_WM_SETTINGCHANGE, WIN_WM_TIMECHANGE,
    map_win_clock_message,
};

/// Two fixed UTC timestamps (2026-01-15 and 2026-07-15) used to fingerprint both the standard and
/// daylight-saving UTC offsets reported by the OS time zone.
const TZ_SAMPLE_WINTER_MS: i64 = 1_768_435_200_000;
const TZ_SAMPLE_SUMMER_MS: i64 = 1_784_073_600_000;

fn current_tz_fingerprint() -> (i32, i32) {
    (
        crate::time::LocalTime::at(TZ_SAMPLE_WINTER_MS).offset,
        crate::time::LocalTime::at(TZ_SAMPLE_SUMMER_MS).offset,
    )
}

#[doc(hidden)] pub struct WatcherState {
    tz_fingerprint: Cell<(i32, i32)>,
    emit: ClockEmit,
    read_tz: fn() -> (i32, i32),
}

/// Top-level hidden tool window listening for `WM_TIMECHANGE`, `WM_SETTINGCHANGE`, and
/// `WM_POWERBROADCAST` on the UI thread. Destroyed cleanly on `Drop`.
#[doc(hidden)] pub struct Win32ClockWatch {
    hwnd: HWND,
    state: *mut WatcherState,
}

impl Win32ClockWatch {
    #[doc(hidden)] pub fn new(emit: ClockEmit) -> Option<Self> {
        Self::new_with_probe(emit, current_tz_fingerprint)
    }

    #[doc(hidden)] pub fn new_with_probe(emit: ClockEmit, read_tz: fn() -> (i32, i32)) -> Option<Self> {
        let class: Vec<u16> = "RuneClockWatch\0".encode_utf16().collect();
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
            tz_fingerprint: Cell::new(read_tz()),
            emit,
            read_tz,
        }));
        // SAFETY: `hwnd` is a live window owned by this thread and `state` stays valid until
        // `Drop` clears `GWLP_USERDATA` and destroys `hwnd`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
        }
        Some(Self { hwnd, state })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Win32ClockWatch {
    fn drop(&mut self) {
        // SAFETY: clearing `GWLP_USERDATA` before `DestroyWindow` ensures `procedure` never
        // dereferences `self.state` during teardown; `self.state` came from `Box::into_raw`.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe fn setting_area_from_lparam(lparam: LPARAM) -> Option<String> {
    let ptr = lparam as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut units = Vec::new();
    for idx in 0..64 {
        // SAFETY: `WM_SETTINGCHANGE` delivers a NUL-terminated UTF-16 policy area string in
        // `lParam` when non-null; scanning is bounded to 64 code units.
        let ch = unsafe { *ptr.add(idx) };
        if ch == 0 {
            break;
        }
        units.push(ch);
    }
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` is either 0 or the live `*mut WatcherState` installed by
    // `Win32ClockWatch::new_with_probe` on this thread.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
    if !ptr.is_null() {
        // SAFETY: non-null `GWLP_USERDATA` points to the live `WatcherState` owned by this window.
        let state = unsafe { &*ptr };
        match message {
            WIN_WM_TIMECHANGE | WIN_WM_SETTINGCHANGE | WIN_WM_POWERBROADCAST => {
                let area = if message == WIN_WM_SETTINGCHANGE {
                    // SAFETY: `lparam` is the Win32 `WM_SETTINGCHANGE` UTF-16 area pointer.
                    unsafe { setting_area_from_lparam(lparam) }
                } else {
                    None
                };
                let tz_changed = if message == WIN_WM_TIMECHANGE || message == WIN_WM_SETTINGCHANGE
                {
                    let next = (state.read_tz)();
                    let changed = next != state.tz_fingerprint.get();
                    if changed {
                        state.tz_fingerprint.set(next);
                    }
                    changed
                } else {
                    false
                };
                if let Some(kind) =
                    map_win_clock_message(message, wparam, area.as_deref(), tz_changed)
                {
                    (state.emit)(kind);
                }
                if message == WIN_WM_POWERBROADCAST {
                    return TRUE as LRESULT;
                }
            }
            _ => {}
        }
    }
    // SAFETY: parameters are forwarded unmodified to Windows' default window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}