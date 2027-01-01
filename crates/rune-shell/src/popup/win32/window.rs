//! Native Win32 owned popup `HWND` creation, DWM chrome application, monitor/DPI queries, and
//! recycled-`HWND`-safe parent-window subclass lifetime management.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, POINT};
use rune_win32::Win32::Graphics::Dwm::{
    DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
};
use rune_win32::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
use winit::platform::windows::{add_hwnd_popup_parent_hook, remove_hwnd_popup_parent_hook};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_DROPSHADOW, CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOP, IDC_ARROW, IsIconic, IsWindow,
    IsWindowVisible, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WNDCLASSEXW,
    WS_EX_TOPMOST,
};

use crate::platform::win32::backdrop::DWMNCRP_DISABLED;

use super::geometry::{MonitorWorkArea, PhysicalRect};
use super::input::{ParentHook, ParentSubclassState, PopupWindowData, Win32EventInbox, popup_wnd_proc};
use super::machine::{PopupDwmChrome, PopupWindowChrome};

/// `DWMWA_WINDOW_CORNER_PREFERENCE` (`dwmapi.h`, Windows 11 Build 22000+).
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
/// `DWMWCP_ROUNDSMALL` (`dwmapi.h`, small 4px corner radius for popups/menus).
const DWMWCP_ROUNDSMALL: i32 = 3;

/// Read-only Win32 thread ownership check for a candidate parent `HWND`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn is_hwnd_on_current_thread(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `GetWindowThreadProcessId` and `GetCurrentThreadId` are read-only Win32 queries.
    unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) == GetCurrentThreadId() }
}

/// True when `hwnd` is a live, visible, non-minimized window capable of anchoring a popup.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn is_hwnd_available_parent(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `IsWindow`, `IsWindowVisible`, and `IsIconic` are read-only queries accepting any HWND.
    unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
}

/// True when `hwnd` is currently minimized (`IsIconic != 0`), where Win32 reports an off-screen
/// sentinel origin alongside `WM_SIZE(SIZE_MINIMIZED)`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn is_hwnd_iconic(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `IsIconic` is a read-only Win32 query accepting any HWND.
    unsafe { IsIconic(hwnd) != 0 }
}

/// True when `hwnd` carries `WS_EX_TOPMOST`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn is_hwnd_topmost(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `GetWindowLongPtrW` is a read-only query on a live HWND owned by this thread.
    unsafe { (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST) != 0 }
}

/// Queries `GetDpiForWindow(hwnd)` (returning `96` = 1.0x when unavailable).
#[allow(unsafe_code)]
#[doc(hidden)] pub fn query_window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    // SAFETY: `GetDpiForWindow` returns the window's DPI or `0` on failure.
    unsafe { GetDpiForWindow(hwnd) }
}

/// Queries the physical desktop pixel origin of `hwnd`'s client area `(0, 0)`.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn query_client_origin(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.is_null() {
        return None;
    }
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `pt` is a valid aligned local `POINT` out-parameter on a live UI-thread HWND.
    (unsafe { ClientToScreen(hwnd, &mut pt) } != 0).then_some((pt.x, pt.y))
}

/// Queries the usable monitor work area (`rcWork`, excluding taskbar and docked app bars) for
/// `probe_point`, falling back to `parent_hwnd`'s monitor.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn query_monitor_work_area(
    parent_hwnd: HWND,
    probe_point: (i32, i32),
) -> Option<MonitorWorkArea> {
    // SAFETY: `MonitorFromPoint`, `MonitorFromWindow`, and `GetMonitorInfoW` operate on plain
    // stack structs with `cbSize` set.
    unsafe {
        let mut hmon = MonitorFromPoint(
            POINT {
                x: probe_point.0,
                y: probe_point.1,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if hmon.is_null() && !parent_hwnd.is_null() {
            hmon = MonitorFromWindow(parent_hwnd, MONITOR_DEFAULTTONEAREST);
        }
        if hmon.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return None;
        }
        Some(MonitorWorkArea::new(
            info.rcWork.left,
            info.rcWork.top,
            info.rcWork.right,
            info.rcWork.bottom,
        ))
    }
}

#[allow(unsafe_code)]
fn ensure_popup_class(with_drop_shadow: bool) -> Option<*const u16> {
    static PLAIN: OnceLock<bool> = OnceLock::new();
    static SHADOW: OnceLock<bool> = OnceLock::new();
    let (slot, class_name, style) = if with_drop_shadow {
        (&SHADOW, rune_win32::core::w!("RunePopupSurfaceShadow"), CS_DBLCLKS | CS_DROPSHADOW)
    } else {
        (&PLAIN, rune_win32::core::w!("RunePopupSurface"), CS_DBLCLKS)
    };
    let registered = *slot.get_or_init(|| {
        // SAFETY: `WNDCLASSEXW` is zero-initialized with `cbSize` set and uses static
        // `popup_wnd_proc`; `GetModuleHandleW(null)` returns this process's `HINSTANCE`.
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.style = style;
            wc.lpfnWndProc = Some(popup_wnd_proc);
            wc.hInstance = hinstance;
            wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
            wc.lpszClassName = class_name;
            RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
        }
    });
    registered.then_some(class_name)
}

/// Creates a hidden, non-activating, owned Win32 `WS_POPUP` window at `rect` and applies its
/// OS-version-appropriate DWM chrome attributes.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn create_popup_hwnd(
    owner_hwnd: HWND,
    rect: PhysicalRect,
    chrome: PopupWindowChrome,
    data: Rc<PopupWindowData>,
) -> Option<HWND> {
    let class_ptr = ensure_popup_class(chrome.dwm == PopupDwmChrome::OpaqueWin10DropShadow)?;
    // SAFETY: creates a hidden owned `WS_POPUP` window on the current UI thread using our
    // registered class; `data` is attached to `GWLP_USERDATA` only after `CreateWindowExW` returns
    // a non-null `HWND` and is reclaimed exactly once in `WM_NCDESTROY`.
    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        CreateWindowExW(
            chrome.ex_style,
            class_ptr,
            std::ptr::null(),
            chrome.style,
            rect.x,
            rect.y,
            rect.width.max(1).min(i32::MAX as u32) as i32,
            rect.height.max(1).min(i32::MAX as u32) as i32,
            owner_hwnd,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return None;
    }

    let raw_data = Rc::into_raw(data);
    // SAFETY: `hwnd` is our freshly created live window on this thread; `WM_NCDESTROY` reclaims
    // this `Rc` exactly once.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_data as usize as isize);
    }

    apply_popup_dwm_chrome(hwnd, chrome);
    Some(hwnd)
}

#[allow(unsafe_code)]
fn apply_popup_dwm_chrome(hwnd: HWND, chrome: PopupWindowChrome) {
    // SAFETY: all `DwmSetWindowAttribute` calls pass 4-byte stack values matching documented DWM
    // attributes on a live UI-thread `HWND`. Errors on older OS builds are harmlessly ignored.
    unsafe {
        if chrome.disable_transitions {
            let disable: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const disable).cast(),
                size_of::<i32>() as u32,
            );
        }
        match chrome.dwm {
            PopupDwmChrome::TransparentDirectComposition => {
                let policy: i32 = DWMNCRP_DISABLED;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_NCRENDERING_POLICY as u32,
                    (&raw const policy).cast(),
                    size_of::<i32>() as u32,
                );
            }
            PopupDwmChrome::OpaqueWin11RoundSmall => {
                let corner: i32 = DWMWCP_ROUNDSMALL;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const corner).cast(),
                    size_of::<i32>() as u32,
                );
            }
            PopupDwmChrome::OpaqueWin10DropShadow => {}
        }
    }
}

/// Reveals a prepared popup `HWND` above its owner without activating or stealing focus.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn reveal_popup_hwnd(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `hwnd` is a live UI-thread popup window; `SW_SHOWNOACTIVATE` and `SWP_NOACTIVATE`
    // show and raise without stealing activation or keyboard focus.
    unsafe {
        if IsWindow(hwnd) != 0 {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(
                hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// Atomically moves and resizes a popup `HWND` without activating it.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn move_resize_popup_hwnd(hwnd: HWND, rect: PhysicalRect) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: live UI-thread popup window; `SWP_NOZORDER | SWP_NOACTIVATE` moves/resizes cleanly.
    unsafe {
        if IsWindow(hwnd) != 0 {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                rect.x,
                rect.y,
                rect.width.max(1).min(i32::MAX as u32) as i32,
                rect.height.max(1).min(i32::MAX as u32) as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// Hides a popup `HWND` immediately before GPU surface teardown.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn hide_popup_hwnd(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: live UI-thread popup window.
    unsafe {
        if IsWindow(hwnd) != 0 {
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Destroys a popup `HWND` strictly after its GPU surface has been torn down.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn destroy_popup_hwnd(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `hwnd` was created on this UI thread and its GPU surface has already been dropped.
    unsafe {
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
    }
}

/// RAII `RuneWndProc` popup parent hook guard installed on the bound parent `HWND` to observe
/// input serials, outside clicks, parent move/minimize/deactivate/close, and grabbed-popup keys.
#[doc(hidden)] pub struct ParentSubclassGuard {
    hwnd: HWND,
    token: u64,
    state: Rc<ParentSubclassState>,
}

impl ParentSubclassGuard {
    #[doc(hidden)] pub fn install(parent_hwnd: HWND, inbox: Rc<Win32EventInbox>) -> Option<Self> {
        if parent_hwnd.is_null() || !is_hwnd_on_current_thread(parent_hwnd) {
            return None;
        }
        let state = Rc::new(ParentSubclassState {
            installed: Cell::new(true),
            inbox,
        });
        let token = add_hwnd_popup_parent_hook(parent_hwnd as isize, Rc::new(ParentHook(Rc::clone(&state))))?;
        Some(Self {
            hwnd: parent_hwnd,
            token,
            state,
        })
    }

    #[doc(hidden)] pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn subclass_id(&self) -> usize {
        self.token as usize
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_installed(&self) -> bool {
        self.state.installed.get()
    }
}

impl Drop for ParentSubclassGuard {
    fn drop(&mut self) {
        if self.state.installed.replace(false) {
            let _ = remove_hwnd_popup_parent_hook(self.hwnd as isize, self.token);
        }
    }
}
