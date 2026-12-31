//! Native Win32 (`rune-win32`) windowing and event-loop backend for Rune.

#![allow(unsafe_code)]

pub(crate) mod cursor;
pub(crate) mod dark_mode;
pub(crate) mod dll;
pub(crate) mod dpi;
pub(crate) mod event_loop;
pub(crate) mod fullscreen;
pub(crate) mod hooks;
pub(crate) mod icon;
pub(crate) mod ime;
pub(crate) mod keyboard;
pub(crate) mod monitor;
pub(crate) mod os_drag;
pub(crate) mod pointer;
pub(crate) mod raw_input;
pub(crate) mod runner;
pub(crate) mod show_plan;
pub(crate) mod standalone;
pub(crate) mod state;
pub(crate) mod window;
pub(crate) mod wndproc;

#[cfg(test)]
mod atomics_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod dpi_nccalcsize_tests;
#[cfg(test)]
mod foreground_tests;
#[cfg(test)]
mod fullscreen_tests;
#[cfg(test)]
mod hooks_tests;
#[cfg(test)]
mod raw_input_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wndproc_tests;

use std::ffi::{OsStr, OsString};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_win32::Win32::Foundation::{HMODULE, HWND, POINT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::ClientToScreen;
use rune_win32::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, VK_F4};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetClientRect, GetClipCursor, GetCursorPos, GetSystemMetrics, GetWindowPlacement,
    GetWindowRect, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, IsIconic,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_MAXIMIZE,
    ShowCursor, WINDOW_LONG_PTR_INDEX, WINDOWPLACEMENT,
};
use rune_win32::core::PCWSTR;

use crate::cursor::CursorIcon;
use crate::event::DeviceId;
use crate::window::WindowId;

/// Default device identifier emitted for non-raw Win32 pointer/keyboard events.
pub(crate) const DEVICE_ID: DeviceId = DeviceId::dummy();

/// Explicitly discards an OS call return value (`BOOL`, `HRESULT`, `LRESULT`, or `Result`)
/// when failure is intentionally non-fatal.
#[inline]
pub(crate) fn ignore<T>(_: T) {}

/// Send/Sync wrapper for passing a live Win32 `HWND` into UI-thread closures.
#[derive(Clone, Copy)]
pub(crate) struct SendHwnd(pub(crate) HWND);

// SAFETY: `HWND` is an OS kernel handle; mutations on it are dispatched onto the UI thread.
unsafe impl Send for SendHwnd {}
// SAFETY: `HWND` is an OS kernel handle; mutations on it are dispatched onto the UI thread.
unsafe impl Sync for SendHwnd {}

impl SendHwnd {
    #[inline]
    pub(crate) fn raw(self) -> HWND {
        self.0
    }
}

#[inline]
pub(crate) fn hwnd_to_window_id(hwnd: HWND) -> WindowId {
    WindowId(hwnd as usize as u64)
}

#[inline]
pub(crate) const fn loword(x: u32) -> u16 {
    (x & 0xffff) as u16
}

#[inline]
pub(crate) const fn hiword(x: u32) -> u16 {
    ((x >> 16) & 0xffff) as u16
}

#[inline]
pub(crate) const fn primarylangid(lgid: u16) -> u16 {
    lgid & 0x3ff
}

#[inline]
pub(crate) const fn get_xbutton_wparam(x: u32) -> u16 {
    hiword(x)
}

#[inline]
pub(crate) const fn get_x_lparam(x: u32) -> i16 {
    loword(x) as i16
}

#[inline]
pub(crate) const fn get_y_lparam(x: u32) -> i16 {
    hiword(x) as i16
}

/// Encodes an OS string into a NUL-terminated UTF-16 buffer for Win32 `*W` calls.
pub(crate) fn encode_wide(string: impl AsRef<OsStr>) -> Vec<u16> {
    string.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Decodes a NUL-terminated UTF-16 buffer into an [`OsString`].
pub(crate) fn decode_wide(wide: &[u16]) -> OsString {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    OsString::from_wide(&wide[..end])
}

/// Returns the `HMODULE` of the binary image containing `rune-window`.
pub(crate) fn get_instance_handle() -> HMODULE {
    let mut module: HMODULE = ptr::null_mut();
    let addr = (get_instance_handle as *const ()).cast::<u16>();
    // SAFETY: `FROM_ADDRESS | UNCHANGED_REFCOUNT` resolves this module without refcounting it.
    crate::win32::ignore(unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr,
            &mut module,
        )
    });
    module
}

#[inline]
pub(crate) unsafe fn get_window_long(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> isize {
    #[cfg(target_pointer_width = "64")]
    {
        // SAFETY: caller ensures `hwnd` and `index` are valid for `GetWindowLongPtrW`.
        unsafe { rune_win32::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, index) }
    }
    #[cfg(target_pointer_width = "32")]
    {
        // SAFETY: caller ensures `hwnd` and `index` are valid for `GetWindowLongW`.
        unsafe { rune_win32::Win32::UI::WindowsAndMessaging::GetWindowLongW(hwnd, index) as isize }
    }
}

#[inline]
pub(crate) unsafe fn set_window_long(
    hwnd: HWND,
    index: WINDOW_LONG_PTR_INDEX,
    new_long: isize,
) -> isize {
    #[cfg(target_pointer_width = "64")]
    {
        // SAFETY: caller ensures `hwnd`, `index`, and `new_long` are valid for `SetWindowLongPtrW`.
        unsafe { rune_win32::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, index, new_long) }
    }
    #[cfg(target_pointer_width = "32")]
    {
        // SAFETY: caller ensures `hwnd`, `index`, and `new_long` are valid for `SetWindowLongW`.
        unsafe {
            rune_win32::Win32::UI::WindowsAndMessaging::SetWindowLongW(hwnd, index, new_long as i32)
                as isize
        }
    }
}

/// Inner client vs outer frame rectangle query helper.
pub(crate) enum WindowArea {
    Outer,
    Inner,
}

impl WindowArea {
    pub(crate) fn get_rect(self, hwnd: HWND) -> io::Result<RECT> {
        let mut rect = RECT::default();
        match self {
            Self::Outer => {
                // SAFETY: `rect` is a valid writable stack local.
                if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Self::Inner => {
                // SAFETY: `rect` is a valid writable stack local.
                if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut tl = POINT { x: rect.left, y: rect.top };
                let mut br = POINT { x: rect.right, y: rect.bottom };
                // SAFETY: converts client coordinates to screen coordinates for `hwnd`.
                unsafe {
                    if ClientToScreen(hwnd, &mut tl) == 0
                        || ClientToScreen(hwnd, &mut br) == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                rect.left = tl.x;
                rect.top = tl.y;
                rect.right = br.x;
                rect.bottom = br.y;
            }
        }
        Ok(rect)
    }
}

#[inline]
pub(crate) fn is_focused(window: HWND) -> bool {
    // SAFETY: `GetActiveWindow` takes no arguments.
    window == unsafe { GetActiveWindow() }
}

#[inline]
pub(crate) fn is_minimized(window: HWND) -> bool {
    // SAFETY: `IsIconic` safely queries minimized state for `window`.
    unsafe { IsIconic(window) != 0 }
}

#[inline]
pub(crate) fn is_maximized(window: HWND) -> bool {
    let mut placement = WINDOWPLACEMENT {
        length: mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement.length` is initialized to `size_of::<WINDOWPLACEMENT>()`.
    let ok = unsafe { GetWindowPlacement(window, &mut placement) != 0 };
    ok && placement.showCmd == SW_MAXIMIZE as u32
}

pub(crate) fn get_cursor_position() -> io::Result<POINT> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid writable stack local.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pt)
}

pub(crate) fn get_cursor_clip() -> io::Result<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid writable stack local.
    if unsafe { GetClipCursor(&mut rect) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rect)
}

pub(crate) fn set_cursor_clip(rect: Option<RECT>) -> io::Result<()> {
    let ptr = rect.as_ref().map_or(ptr::null(), |r| r as *const RECT);
    // SAFETY: `ClipCursor` copies the provided `RECT` or removes clipping when null.
    if unsafe { ClipCursor(ptr) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub(crate) fn get_desktop_rect() -> RECT {
    // SAFETY: standard virtual desktop metric queries.
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

pub(crate) fn set_cursor_hidden(hidden: bool) {
    static HIDDEN: AtomicBool = AtomicBool::new(false);
    if HIDDEN.swap(hidden, Ordering::AcqRel) == hidden {
        return;
    }
    if hidden {
        // SAFETY: decrements Win32 cursor display counter until hidden (`< 0`).
        while unsafe { ShowCursor(0) } >= 0 {}
    } else {
        // SAFETY: increments Win32 cursor display counter until visible (`>= 0`).
        while unsafe { ShowCursor(1) } < 0 {}
    }
}

/// Maps a [`CursorIcon`] to its Win32 `IDC_*` system cursor resource identifier.
pub(crate) fn to_windows_cursor(cursor: CursorIcon) -> PCWSTR {
    match cursor {
        CursorIcon::Default => IDC_ARROW,
        CursorIcon::Pointer => IDC_HAND,
        CursorIcon::Crosshair => IDC_CROSS,
        CursorIcon::Text | CursorIcon::VerticalText => IDC_IBEAM,
        CursorIcon::NotAllowed | CursorIcon::NoDrop => IDC_NO,
        CursorIcon::Grab | CursorIcon::Grabbing | CursorIcon::Move | CursorIcon::AllScroll => {
            IDC_SIZEALL
        }
        CursorIcon::EResize
        | CursorIcon::WResize
        | CursorIcon::EwResize
        | CursorIcon::ColResize => IDC_SIZEWE,
        CursorIcon::NResize
        | CursorIcon::SResize
        | CursorIcon::NsResize
        | CursorIcon::RowResize => IDC_SIZENS,
        CursorIcon::NeResize | CursorIcon::SwResize | CursorIcon::NeswResize => IDC_SIZENESW,
        CursorIcon::NwResize | CursorIcon::SeResize | CursorIcon::NwseResize => IDC_SIZENWSE,
        CursorIcon::Wait => IDC_WAIT,
        CursorIcon::Progress => IDC_APPSTARTING,
        CursorIcon::Help => IDC_HELP,
        _ => IDC_ARROW,
    }
}

/// Returns whether `WM_SYSKEYDOWN` should be forwarded to `DefWindowProcW`.
///
/// Rune dispatches `Alt+F4` (`WM_SYSKEYDOWN` + `VK_F4`) as `WindowEvent::KeyboardInput` so
/// focused elements get first refusal (`KeyFallback::Close`), while preserving `Alt+Space`,
/// `F10`, and bare `Alt` menu activation in `DefWindowProcW`.
#[inline]
pub(crate) fn should_def_window_proc_syskeydown(wparam: WPARAM) -> bool {
    (wparam as u16) != VK_F4
}