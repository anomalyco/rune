//! Native Win32 owned popup `HWND` creation, DWM chrome application, monitor/DPI queries, and
//! recycled-`HWND`-safe parent-window subclass lifetime management.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, POINT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
use windows_sys::Win32::UI::Shell::{RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_DROPSHADOW, CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GWLP_USERDATA,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOP, IDC_ARROW, IsIconic, IsWindow,
    IsWindowVisible, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WNDCLASSEXW,
    WS_EX_TOPMOST,
};

use crate::platform::win32::backdrop::DWMNCRP_DISABLED;

use super::geometry::{MonitorWorkArea, PhysicalRect};
use super::input::{
    ParentSubclassState, PopupWindowData, Win32EventInbox, parent_subclass_proc, popup_wnd_proc,
};
use super::machine::{PopupDwmChrome, PopupWindowChrome};

/// `DWMWA_WINDOW_CORNER_PREFERENCE` (`dwmapi.h`, Windows 11 Build 22000+).
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
/// `DWMWCP_ROUNDSMALL` (`dwmapi.h`, small 4px corner radius for popups/menus).
const DWMWCP_ROUNDSMALL: i32 = 3;

/// Monotonic per-guard subclass ID allocator so multiple `PopupHost` instances on the same parent
/// `HWND` never collide on `SetWindowSubclass` / `RemoveWindowSubclass`.
static NEXT_SUBCLASS_ID: AtomicUsize = AtomicUsize::new(0x524E_5050);

/// Read-only Win32 thread ownership check for a candidate parent `HWND`.
#[allow(unsafe_code)]
pub(super) fn is_hwnd_on_current_thread(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `GetWindowThreadProcessId` and `GetCurrentThreadId` are read-only Win32 queries.
    unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) == GetCurrentThreadId() }
}

/// True when `hwnd` is a live, visible, non-minimized window capable of anchoring a popup.
#[allow(unsafe_code)]
pub(super) fn is_hwnd_available_parent(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `IsWindow`, `IsWindowVisible`, and `IsIconic` are read-only queries accepting any HWND.
    unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
}

/// True when `hwnd` carries `WS_EX_TOPMOST`.
#[allow(unsafe_code)]
pub(super) fn is_hwnd_topmost(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `GetWindowLongPtrW` is a read-only query on a live HWND owned by this thread.
    unsafe { (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST) != 0 }
}

/// Queries `GetDpiForWindow(hwnd)` (returning `96` = 1.0x when unavailable).
#[allow(unsafe_code)]
pub(super) fn query_window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    // SAFETY: `GetDpiForWindow` returns the window's DPI or `0` on failure.
    unsafe { GetDpiForWindow(hwnd) }
}

/// Queries the physical desktop pixel origin of `hwnd`'s client area `(0, 0)`.
#[allow(unsafe_code)]
pub(super) fn query_client_origin(hwnd: HWND) -> Option<(i32, i32)> {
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
pub(super) fn query_monitor_work_area(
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

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[allow(unsafe_code)]
fn ensure_popup_class(with_drop_shadow: bool) -> Option<*const u16> {
    static PLAIN: OnceLock<Option<Vec<u16>>> = OnceLock::new();
    static SHADOW: OnceLock<Option<Vec<u16>>> = OnceLock::new();
    let slot = if with_drop_shadow { &SHADOW } else { &PLAIN };
    let name = if with_drop_shadow {
        "RunePopupSurfaceShadow"
    } else {
        "RunePopupSurface"
    };
    let style = if with_drop_shadow {
        CS_DBLCLKS | CS_DROPSHADOW
    } else {
        CS_DBLCLKS
    };
    slot.get_or_init(|| {
        let wide = wide_null(name);
        // SAFETY: `WNDCLASSEXW` is zero-initialized with `cbSize` set and uses static
        // `popup_wnd_proc`; `GetModuleHandleW(null)` returns this process's `HINSTANCE`.
        let ok = unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.style = style;
            wc.lpfnWndProc = Some(popup_wnd_proc);
            wc.hInstance = hinstance;
            wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
            wc.lpszClassName = wide.as_ptr();
            RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
        };
        ok.then_some(wide)
    })
    .as_ref()
    .map(|v| v.as_ptr())
}

/// Creates a hidden, non-activating, owned Win32 `WS_POPUP` window at `rect` and applies its
/// OS-version-appropriate DWM chrome attributes.
#[allow(unsafe_code)]
pub(super) fn create_popup_hwnd(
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
pub(super) fn reveal_popup_hwnd(hwnd: HWND) {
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
pub(super) fn move_resize_popup_hwnd(hwnd: HWND, rect: PhysicalRect) {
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
pub(super) fn hide_popup_hwnd(hwnd: HWND) {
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
pub(super) fn destroy_popup_hwnd(hwnd: HWND) {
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

/// RAII subclass installed on the bound parent `HWND` to observe input serials, outside clicks,
/// parent move/minimize/deactivate/close, and keyboard navigation for grabbed popups.
///
/// Each install allocates a unique `subclass_id` and tracks `state.installed` (cleared on
/// `WM_NCDESTROY`) so multiple `PopupHost` instances on one `HWND` never collide and `Drop` can
/// never detach a recycled `HWND`'s subclass or double-free the subclass `Rc`.
pub(super) struct ParentSubclassGuard {
    hwnd: HWND,
    subclass_id: usize,
    state: Rc<ParentSubclassState>,
    raw_ptr: *const ParentSubclassState,
}

impl ParentSubclassGuard {
    #[allow(unsafe_code)]
    pub(super) fn install(parent_hwnd: HWND, inbox: Rc<Win32EventInbox>) -> Option<Self> {
        if parent_hwnd.is_null() || !is_hwnd_on_current_thread(parent_hwnd) {
            return None;
        }
        let subclass_id = NEXT_SUBCLASS_ID.fetch_add(1, Ordering::Relaxed);
        let state = Rc::new(ParentSubclassState {
            installed: Cell::new(false),
            inbox,
        });
        let raw_ptr = Rc::into_raw(Rc::clone(&state));
        // SAFETY: `raw_ptr` is reclaimed exactly once, either by `Drop` or by `WM_NCDESTROY`,
        // gated on `state.installed` so a destroyed/recycled `HWND` is never detached twice.
        let ok = unsafe {
            SetWindowSubclass(
                parent_hwnd,
                Some(parent_subclass_proc),
                subclass_id,
                raw_ptr as usize,
            )
        };
        if ok == 0 {
            // SAFETY: subclass installation failed, so reclaim the `Rc` created above.
            unsafe {
                drop(Rc::from_raw(raw_ptr));
            }
            return None;
        }
        state.installed.set(true);
        Some(Self {
            hwnd: parent_hwnd,
            subclass_id,
            state,
            raw_ptr,
        })
    }

    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    #[cfg(test)]
    pub(super) fn subclass_id(&self) -> usize {
        self.subclass_id
    }

    #[cfg(test)]
    pub(super) fn is_installed(&self) -> bool {
        self.state.installed.get()
    }
}

impl Drop for ParentSubclassGuard {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.state.installed.replace(false) {
            return;
        }
        // SAFETY: `state.installed` was still `true`, proving `WM_NCDESTROY` has not run for this
        // `HWND` (ruling out a recycled handle). Removing the subclass reclaims the exact `Rc`
        // handed to `SetWindowSubclass`.
        unsafe {
            if IsWindow(self.hwnd) != 0
                && RemoveWindowSubclass(self.hwnd, Some(parent_subclass_proc), self.subclass_id)
                    != 0
            {
                drop(Rc::from_raw(self.raw_ptr));
            }
        }
    }
}
