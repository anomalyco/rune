//! Win32 native window configuration for ordinary windows (`WindowsWindowOptions` and
//! portable `exclude_from_capture`): extended styles (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`),
//! capture exclusion (`SetWindowDisplayAffinity`), and taskbar tab removal via COM
//! `ITaskbarList::DeleteTab` / `AddTab` without `WS_EX_TOOLWINDOW`.

#![allow(unsafe_code)]

use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND as ComHwnd, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, RegisterWindowMessageW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_NCDESTROY, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

const SKIP_TASKBAR_SUBCLASS: usize = 0x5255_4e53; // "RUNS"

/// Computes the updated `GWL_EXSTYLE` mask for `no_activate` and `tool_window`.
///
/// Setting `tool_window` adds `WS_EX_TOOLWINDOW` and clears `WS_EX_APPWINDOW` so the window
/// stays off the taskbar and Alt-Tab list. Unset flags leave existing bits untouched.
pub(crate) fn apply_ex_style(current: u32, no_activate: bool, tool_window: bool) -> u32 {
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
pub(crate) fn apply_hwnd_styles(hwnd: HWND, no_activate: bool, tool_window: bool) {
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
pub(crate) fn apply_window_styles(
    window: &winit::window::Window,
    options: &crate::WindowsWindowOptions,
) {
    if !options.no_activate && !options.tool_window && !options.skip_taskbar {
        return;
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
pub(crate) enum ComInitOutcome {
    /// `CoInitializeEx` returned `S_OK` or `S_FALSE`; caller must balance with `CoUninitialize`.
    InitializedNeedsUninit,
    /// `CoInitializeEx` returned `RPC_E_CHANGED_MODE`; COM is already initialized on this thread
    /// in another concurrency model, so caller must not call `CoUninitialize`.
    AlreadyInitializedOtherMode,
    /// `CoInitializeEx` failed; COM is unavailable and caller must not call `CoUninitialize`.
    Failed,
}

/// Classifies a `CoInitializeEx` `HRESULT` according to COM's `CoUninitialize` balancing contract.
pub(crate) fn classify_com_init(hr: windows::core::HRESULT) -> ComInitOutcome {
    if hr.is_ok() {
        ComInitOutcome::InitializedNeedsUninit
    } else if hr == RPC_E_CHANGED_MODE {
        ComInitOutcome::AlreadyInitializedOtherMode
    } else {
        ComInitOutcome::Failed
    }
}

/// Narrow COM seam for `set_hwnd_skip_taskbar` so init, `HrInit`, `DeleteTab` / `AddTab`,
/// COM pointer release ordering, and `CoUninitialize` balancing are verifiable in unit tests.
pub(crate) trait TaskbarListSeam {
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
    type List = ITaskbarList;

    fn com_init(&mut self) -> ComInitOutcome {
        // SAFETY: initializes COM STA on this thread (or detects an existing apartment) with
        // `COINIT_DISABLE_OLE1DDE` so no legacy DDE window is created.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        classify_com_init(hr)
    }

    fn create_list(&mut self) -> Option<Self::List> {
        // SAFETY: COM was initialized (or already active) on this thread; `TaskbarList` is an
        // in-process shell COM class implementing `ITaskbarList`.
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok() }
    }

    fn hr_init(&mut self, list: &Self::List) -> bool {
        // SAFETY: `list` is a live `ITaskbarList` COM pointer on this thread; `HrInit` is
        // required by the `ITaskbarList` contract before `DeleteTab` or `AddTab`.
        unsafe { list.HrInit().is_ok() }
    }

    fn delete_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool {
        // SAFETY: `list` was initialized with `HrInit` and `hwnd` is a non-null top-level window.
        unsafe { list.DeleteTab(ComHwnd(hwnd)).is_ok() }
    }

    fn add_tab(&mut self, list: &Self::List, hwnd: HWND) -> bool {
        // SAFETY: `list` was initialized with `HrInit` and `hwnd` is a non-null top-level window.
        unsafe { list.AddTab(ComHwnd(hwnd)).is_ok() }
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
pub(crate) fn apply_taskbar_list_with<S: TaskbarListSeam>(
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
pub(crate) fn set_hwnd_skip_taskbar(hwnd: HWND, skip: bool) -> bool {
    apply_taskbar_list_with(hwnd, skip, &mut RealTaskbarListSeam)
}

/// Action taken by the `skip_taskbar` window subclass for an incoming Win32 message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubclassAction {
    /// Forward unchanged.
    PassThrough,
    /// Remove the subclass on `WM_NCDESTROY`, then forward.
    RemoveOnDestroy,
    /// Forward first (so winit's `WndProc` runs before us), then re-apply `DeleteTab(hwnd)`.
    ReapplyAfterDefault,
}

/// Classifies a Win32 message for the `skip_taskbar` subclass.
pub(crate) fn classify_skip_taskbar_message(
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

pub(crate) fn taskbar_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| {
        let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

pub(crate) fn taskbar_button_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| {
        let name: Vec<u16> = "TaskbarButtonCreated\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

unsafe extern "system" fn skip_taskbar_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _: usize,
    _: usize,
) -> isize {
    match classify_skip_taskbar_message(msg, taskbar_created_msg(), taskbar_button_created_msg()) {
        SubclassAction::RemoveOnDestroy => {
            // SAFETY: removes this subclass from `hwnd` before it finishes destroying.
            unsafe { RemoveWindowSubclass(hwnd, Some(skip_taskbar_subclass), SKIP_TASKBAR_SUBCLASS) };
            // SAFETY: forwards `WM_NCDESTROY` down the subclass chain.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
        SubclassAction::ReapplyAfterDefault => {
            // Forward first so winit's own `TaskbarCreated` handler runs before us; our
            // `DeleteTab` runs last and always wins.
            // SAFETY: forwards the message down the subclass chain.
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = set_hwnd_skip_taskbar(hwnd, true);
            }))
            .ok();
            result
        }
        SubclassAction::PassThrough => {
            // SAFETY: forwards every other message unchanged.
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
    }
}

/// Applies `skip_taskbar` to `hwnd` via COM `ITaskbarList::DeleteTab` (`true`) or `AddTab`
/// (`false`) without touching `GWL_EXSTYLE` / `WS_EX_TOOLWINDOW`, and installs (`true`) or
/// removes (`false`) the `TaskbarCreated` / `TaskbarButtonCreated` re-apply subclass.
pub(crate) fn apply_hwnd_skip_taskbar(hwnd: HWND, skip: bool) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `hwnd` is a live top-level window owned by this thread; the subclass holds no
    // heap pointer and removes itself on `WM_NCDESTROY` (or when `skip` is cleared).
    unsafe {
        if skip {
            SetWindowSubclass(hwnd, Some(skip_taskbar_subclass), SKIP_TASKBAR_SUBCLASS, 1);
        } else {
            RemoveWindowSubclass(hwnd, Some(skip_taskbar_subclass), SKIP_TASKBAR_SUBCLASS);
        }
    }
    set_hwnd_skip_taskbar(hwnd, skip)
}

/// Re-applies `ITaskbarList::DeleteTab` after `window` becomes visible (first show or re-show
/// after hide), without touching `GWL_EXSTYLE` / `WS_EX_TOOLWINDOW`. Does nothing when
/// `options.skip_taskbar` is `false`.
pub(crate) fn apply_window_skip_taskbar(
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
pub(crate) fn set_hwnd_exclude_from_capture(hwnd: HWND, exclude: bool) -> bool {
    let affinity = if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    // SAFETY: `hwnd` is a live top-level window owned by this thread and `affinity` is a valid
    // `WDA_*` constant.
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) != 0 }
}

/// Sets or clears capture exclusion on `window`. Returns whether `SetWindowDisplayAffinity`
/// succeeded.
pub(crate) fn set_exclude_from_capture(window: &winit::window::Window, exclude: bool) -> bool {
    super::hwnd(window).is_some_and(|hwnd| set_hwnd_exclude_from_capture(hwnd, exclude))
}

/// Applies `WindowsWindowOptions` and portable `exclude_from_capture` to a freshly created
/// `hwnd` before it is shown.
pub(crate) fn configure_hwnd(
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
pub(crate) fn configure_window(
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
    if let Some(hwnd) = super::hwnd(window) {
        configure_hwnd(hwnd, options, exclude_from_capture);
    }
}

#[cfg(test)]
#[path = "window_options_tests.rs"]
mod tests;