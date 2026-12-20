//! Win32 popup `HWND` lifecycle and monitor-geometry helpers for [`super::HelpTooltip`].

use std::sync::OnceLock;

use rune_win32::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use rune_win32::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    MonitorFromWindow,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HTTRANSPARENT, MA_NOACTIVATE, RegisterClassExW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSEXW, WS_POPUP,
};

use super::{PopupBounds, TOOLTIP_EX_STYLE};

#[allow(unsafe_code)]
unsafe extern "system" fn tooltip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        // SAFETY: forwards unhandled messages for this thread's tooltip popup to Win32.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[allow(unsafe_code)]
fn ensure_tooltip_class() -> Option<*const u16> {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let class_name = rune_win32::core::w!("RuneHelpTooltip");
    let ok = *REGISTERED.get_or_init(|| {
        // SAFETY: `WNDCLASSEXW` is zero-initialized with `cbSize` set and uses static
        // `tooltip_wnd_proc`; `GetModuleHandleW(null)` returns this process's module handle.
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(tooltip_wnd_proc);
            wc.hInstance = hinstance;
            wc.lpszClassName = class_name;
            RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
        }
    });
    ok.then_some(class_name)
}

#[allow(unsafe_code)]
pub(super) fn create_tooltip_hwnd(owner: HWND) -> HWND {
    let Some(class_name) = ensure_tooltip_class() else {
        return std::ptr::null_mut();
    };
    // SAFETY: creates a hidden, non-activating owned `WS_POPUP` layered window on the current UI
    // thread using the registered class above; passing `owner` with `WS_POPUP` sets `GW_OWNER`.
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        CreateWindowExW(
            TOOLTIP_EX_STYLE,
            class_name,
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    }
}

#[allow(unsafe_code)]
pub(super) fn client_to_screen_origin(owner: HWND) -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `owner` is a live window on this thread and `pt` is a valid local out-parameter.
    unsafe { (ClientToScreen(owner, &mut pt) != 0).then_some((pt.x, pt.y)) }
}

#[allow(unsafe_code)]
pub(super) fn monitor_work_area_for(
    owner: HWND,
    client_screen: (i32, i32),
    bounds: PopupBounds,
) -> Option<[i32; 4]> {
    let left = client_screen.0.saturating_add(bounds.client_origin.0);
    let top = client_screen.1.saturating_add(bounds.client_origin.1);
    let rect = RECT {
        left,
        top,
        right: left.saturating_add(bounds.size.0.min(i32::MAX as u32) as i32),
        bottom: top.saturating_add(bounds.size.1.min(i32::MAX as u32) as i32),
    };
    // SAFETY: read-only monitor queries with a valid local `RECT` / live `HWND` and initialized
    // `MONITORINFO::cbSize`.
    unsafe {
        let mut monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        }
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some([
            info.rcWork.left,
            info.rcWork.top,
            info.rcWork.right,
            info.rcWork.bottom,
        ])
    }
}

#[allow(unsafe_code)]
pub(super) fn move_popup_hwnd(hwnd: HWND, dst: (i32, i32)) -> bool {
    // SAFETY: `hwnd` is a live popup owned by this thread; flags move without resizing, activating,
    // or altering z-order.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            dst.0,
            dst.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

#[allow(unsafe_code)]
pub(super) fn show_popup_no_activate(hwnd: HWND) {
    // SAFETY: `hwnd` is a live popup owned by this thread; `SW_SHOWNOACTIVATE` never steals focus.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

#[allow(unsafe_code)]
pub(super) fn hide_popup_hwnd(hwnd: HWND) {
    // SAFETY: `hwnd` is a live popup owned by this thread.
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }
}
