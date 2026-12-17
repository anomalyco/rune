//! Win32 native window configuration for ordinary windows (`WindowsWindowOptions` and
//! portable `exclude_from_capture`): extended styles (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`),
//! capture exclusion (`SetWindowDisplayAffinity`), and taskbar tab removal via COM
//! `ITaskbarList::DeleteTab` / `AddTab` without `WS_EX_TOOLWINDOW`.

#![allow(unsafe_code)]

#[cfg(any(test, feature = "test-hooks"))]
use std::sync::OnceLock;

use rune_core::com::{ComPtr, co_create};
use rune_win32::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    CoUninitialize,
};

use super::win_com::shell::{CLSID_TASKBAR_LIST, ITaskbarList};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
#[cfg(any(test, feature = "test-hooks"))]
use rune_win32::Win32::UI::WindowsAndMessaging::{RegisterWindowMessageW, WM_NCDESTROY};
use winit::platform::windows::{WindowExtWindows, set_hwnd_skip_taskbar_reapply};

/// Computes the updated `GWL_EXSTYLE` mask for `no_activate` and `tool_window`.
///
/// Setting `tool_window` adds `WS_EX_TOOLWINDOW` and clears `WS_EX_APPWINDOW` so the window
/// stays off the taskbar and Alt-Tab list. Unset flags leave existing bits untouched.
#[doc(hidden)] pub fn apply_ex_style(current: u32, no_activate: bool, tool_window: bool) -> u32 {
    let mut next = current;
    if no_activate {
        next |= WS_EX_NOACTIVATE;
    }
    if tool_window {
        next = (next | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
    }
    next
}

/// Applies `WS_EX_NOACTIVATE` / `WS_EX_TOOLWINDOW` to `hwnd` when requested. Does nothing
/// when neither flag is enabled so ordinary windows incur zero Win32 calls.
#[doc(hidden)] pub fn apply_hwnd_styles(hwnd: HWND, no_activate: bool, tool_window: bool) {
    if !no_activate && !tool_window {
        return;
    }
    // SAFETY: `hwnd` is a live top-level window owned by this thread; `GWL_EXSTYLE` updates
    // extended styles and `SetWindowPos` flushes cached frame data without moving, sizing,
    // reordering, or activating the window.
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let next = apply_ex_style(current, no_activate, tool_window);
        if next != current {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// Re-applies configured `GWL_EXSTYLE` flags and `skip_taskbar` (`ITaskbarList::DeleteTab`) to
/// `window` after winit calls that rewrite styles (such as `set_window_level`,
/// `set_cursor_hittest`, maximize, or fullscreen).
#[doc(hidden)] pub fn apply_window_styles(
    window: &winit::window::Window,
    options: &crate::WindowsWindowOptions,
) {
    if !options.no_activate && !options.tool_window && !options.skip_taskbar {
        return;
    }
    if options.no_activate {
        window.set_no_activate(true);
    }
    if options.tool_window {
        window.set_tool_window(true);
    }
    if let Some(hwnd) = super::hwnd(window) {
        apply_hwnd_styles(hwnd, options.no_activate, options.tool_window);
        if options.skip_taskbar {
            let _ = apply_hwnd_skip_taskbar(hwnd, true);
        }
    }
}

/// Result of initializing COM on the current thread for a short-lived `ITaskbarList` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ComInitOutcome {
    /// `CoInitializeEx` returned `S_OK` or `S_FALSE`; caller must balance with `CoUninitialize`.
    InitializedNeedsUninit,
    /// `CoInitializeEx` returned `RPC_E_CHANGED_MODE`; COM is already initialized on this thread
    /// in another concurrency model, so caller must not call `CoUninitialize`.
    AlreadyInitializedOtherMode,
    /// `CoInitializeEx` failed; COM is unavailable and caller must not call `CoUninitialize`.
    Failed,
}

/// Classifies a `CoInitializeEx` `HRESULT` according to COM's `CoUninitialize` balancing contract.
#[doc(hidden)] pub fn classify_com_init(hr: i32) -> ComInitOutcome {
    if hr >= 0 {
        ComInitOutcome::InitializedNeedsUninit
    } else if hr == RPC_E_CHANGED_MODE {
        ComInitOutcome::AlreadyInitializedOtherMode
    } else {
        ComInitOutcome::Failed
    }
}

/// Narrow COM seam for `set_hwnd_skip_taskbar` so init, `HrInit`, `DeleteTab` / `AddTab`,
/// COM pointer release ordering, and `CoUninitialize` balancing are verifiable in unit tests.
#[doc(hidden)] pub trait TaskbarListSeam {
    type List;
    fn com_init(&mut self) -> ComInitOutcome;
    fn create_list(&mut self) -> Option<Self::List>;
    fn hr_init(&mut self, list: &Self::List) -> bool;
    fn delete_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool;
    fn add_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool;
    fn drop_list(&mut self, list: Self::List);
    fn com_uninit(&mut self);
}

struct RealTaskbarListSeam;

impl TaskbarListSeam for RealTaskbarListSeam {
    type List = ComPtr<ITaskbarList>;

    fn com_init(&mut self) -> ComInitOutcome {
        // SAFETY: initializes COM STA on this thread (or detects an existing apartment) with
        // `COINIT_DISABLE_OLE1DDE` so no legacy DDE window is created.
        let hr = unsafe {
            CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
        };
        classify_com_init(hr)
    }

    fn create_list(&mut self) -> Option<Self::List> {
        // SAFETY: COM was initialized (or already active) on this thread; `TaskbarList` is an
        // in-process shell COM class implementing `ITaskbarList`.
        unsafe { co_create(&CLSID_TASKBAR_LIST, CLSCTX_INPROC_SERVER).ok() }
    }

    fn hr_init(&mut self, list: &Self::List) -> bool {
        // SAFETY: `list` is a live `ITaskbarList` COM pointer on this thread; `HrInit` is
        // required by the `ITaskbarList` contract before `DeleteTab` or `AddTab`.
        unsafe { (list.vtbl().HrInit)(list.as_raw()).is_ok() }
    }

    fn delete_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool {
        // SAFETY: `list` was initialized with `HrInit` and `hwnd` is a non-null top-level window.
        unsafe { (list.vtbl().DeleteTab)(list.as_raw(), hwnd).is_ok() }
    }

    fn add_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool {
        // SAFETY: `list` was initialized with `HrInit` and `hwnd` is a non-null top-level window.
        unsafe { (list.vtbl().AddTab)(list.as_raw(), hwnd).is_ok() }
    }

    fn drop_list(&mut self, list: Self::List) {
        drop(list);
    }

    fn com_uninit(&mut self) {
        // SAFETY: balances a matching `S_OK` / `S_FALSE` `CoInitializeEx` on this thread after
        // `ITaskbarList` has already been released.
        unsafe { CoUninitialize() };
    }
}

/// Runs `ITaskbarList::HrInit` + `DeleteTab` (`skip = true`) or `AddTab` (`skip = false`) through
/// `seam`, always releasing the COM object before calling `CoUninitialize`.
#[doc(hidden)] pub fn apply_taskbar_list_with<S: TaskbarListSeam>(
    hwnd: HWND,
    skip: bool,
    seam: &mut S,
) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let needs_uninit = match seam.com_init() {
        ComInitOutcome::InitializedNeedsUninit => true,
        ComInitOutcome::AlreadyInitializedOtherMode => false,
        ComInitOutcome::Failed => return false,
    };
    let ok = if let Some(list) = seam.create_list() {
        let applied = if seam.hr_init(&list) {
            if skip {
                seam.delete_tab(&list, hwnd)
            } else {
                seam.add_tab(&list, hwnd)
            }
        } else {
            false
        };
        // Release the `ITaskbarList` COM pointer before `CoUninitialize`.
        seam.drop_list(list);
        applied
    } else {
        false
    };
    if needs_uninit {
        seam.com_uninit();
    }
    ok
}

/// Calls COM `ITaskbarList::HrInit` + `DeleteTab(hwnd)` (`skip = true`) or `AddTab(hwnd)`
/// (`skip = false`) without altering `GWL_EXSTYLE` / `WS_EX_TOOLWINDOW`. Returns whether the
/// shell call succeeded.
#[doc(hidden)] pub fn set_hwnd_skip_taskbar(hwnd: HWND, skip: bool) -> bool {
    apply_taskbar_list_with(hwnd, skip, &mut RealTaskbarListSeam)
}

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SubclassAction {
    PassThrough,
    RemoveOnDestroy,
    ReapplyAfterDefault,
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn classify_skip_taskbar_message(
    msg: u32,
    taskbar_created: u32,
    taskbar_button_created: u32,
) -> SubclassAction {
    if msg == WM_NCDESTROY {
        SubclassAction::RemoveOnDestroy
    } else if msg != 0 && (msg == taskbar_created || msg == taskbar_button_created) {
        SubclassAction::ReapplyAfterDefault
    } else {
        SubclassAction::PassThrough
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn taskbar_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    // SAFETY: `w!` produces a static NUL-terminated UTF-16 string.
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(rune_win32::core::w!("TaskbarCreated")) })
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn taskbar_button_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    // SAFETY: `w!` produces a static NUL-terminated UTF-16 string.
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(rune_win32::core::w!("TaskbarButtonCreated")) })
}

/// Applies `skip_taskbar` to `hwnd` via COM `ITaskbarList::DeleteTab` (`true`) or `AddTab`
/// (`false`) without touching `GWL_EXSTYLE` / `WS_EX_TOOLWINDOW`, and updates `RuneWndProc`'s
/// `TaskbarCreated` / `TaskbarButtonCreated` re-apply flag.
#[doc(hidden)] pub fn apply_hwnd_skip_taskbar(hwnd: HWND, skip: bool) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let _ = set_hwnd_skip_taskbar_reapply(hwnd as isize, skip);
    set_hwnd_skip_taskbar(hwnd, skip)
}

/// Re-applies `ITaskbarList::DeleteTab` after `window` becomes visible (first show or re-show
/// after hide), without touching `GWL_EXSTYLE` / `WS_EX_TOOLWINDOW`. Does nothing when
/// `options.skip_taskbar` is `false`.
#[doc(hidden)] pub fn apply_window_skip_taskbar(
    window: &winit::window::Window,
    options: &crate::WindowsWindowOptions,
) {
    if !options.skip_taskbar {
        return;
    }
    if let Some(hwnd) = super::hwnd(window) {
        let _ = apply_hwnd_skip_taskbar(hwnd, true);
    }
}

/// Sets or clears capture exclusion (`WDA_EXCLUDEFROMCAPTURE` / `WDA_NONE`) on `hwnd`.
/// Returns whether `SetWindowDisplayAffinity` succeeded.
#[doc(hidden)] pub fn set_hwnd_exclude_from_capture(hwnd: HWND, exclude: bool) -> bool {
    let affinity = if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    // SAFETY: `hwnd` is a live top-level window owned by this thread and `affinity` is a valid
    // `WDA_*` constant.
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) != 0 }
}

/// Sets or clears capture exclusion on `window`. Returns whether `SetWindowDisplayAffinity`
/// succeeded.
#[doc(hidden)] pub fn set_exclude_from_capture(window: &winit::window::Window, exclude: bool) -> bool {
    super::hwnd(window).is_some_and(|hwnd| set_hwnd_exclude_from_capture(hwnd, exclude))
}

/// Applies `WindowsWindowOptions` and portable `exclude_from_capture` to a freshly created
/// `hwnd` before it is shown.
#[doc(hidden)] pub fn configure_hwnd(
    hwnd: HWND,
    options: &crate::WindowsWindowOptions,
    exclude_from_capture: Option<bool>,
) {
    apply_hwnd_styles(hwnd, options.no_activate, options.tool_window);
    if let Some(exclude) = options.effective_exclude_from_capture(exclude_from_capture) {
        let _ = set_hwnd_exclude_from_capture(hwnd, exclude);
    }
    if options.skip_taskbar {
        let _ = apply_hwnd_skip_taskbar(hwnd, true);
    }
}

/// Applies `WindowsWindowOptions` and portable `exclude_from_capture` to `window` while it is
/// still hidden, before its first frame or reveal.
#[doc(hidden)] pub fn configure_window(
    window: &winit::window::Window,
    options: &crate::WindowsWindowOptions,
    exclude_from_capture: Option<bool>,
) {
    let effective_exclude = options.effective_exclude_from_capture(exclude_from_capture);
    if !options.no_activate
        && !options.tool_window
        && !options.skip_taskbar
        && effective_exclude.is_none()
    {
        return;
    }
    if options.no_activate {
        window.set_no_activate(true);
    }
    if options.tool_window {
        window.set_tool_window(true);
    }
    if let Some(hwnd) = super::hwnd(window) {
        configure_hwnd(hwnd, options, exclude_from_capture);
    }
}
