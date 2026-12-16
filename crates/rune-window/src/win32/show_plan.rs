//! Explicit `ShowWindow` transition planning and `WH_CBT` non-activating maximize guard.

use std::cell::RefCell;
use std::ptr;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, HCBT_ACTIVATE, HCBT_SETFOCUS,
    HHOOK, SHOW_WINDOW_CMD, SW_MAXIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SetWindowLongW, SetWindowsHookExW, ShowWindow,
    UnhookWindowsHookEx, WH_CBT, WS_EX_NOACTIVATE,
};

use super::state::WindowFlags;

/// Planned maximize/restore `ShowWindow` transition inside `WindowFlags::apply_diff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaximizeAction {
    None,
    ShowMaximized,
    ShowMaximizedNoActivate,
    Restore,
    RestoreNoActivate,
}

/// Complete `ShowWindow` plan derived purely from `(old, new, diff)` [`WindowFlags`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApplyDiffShowPlan {
    pub(crate) show_before_z_order: Option<SHOW_WINDOW_CMD>,
    pub(crate) maximize: MaximizeAction,
    pub(crate) hide: bool,
}

/// Plans `ShowWindow` operations for `WindowFlags::apply_diff` without ever unhiding hidden
/// windows or stealing foreground focus on inactive shows.
pub(crate) fn plan_apply_diff_show(
    old: WindowFlags,
    new: WindowFlags,
    diff: WindowFlags,
) -> ApplyDiffShowPlan {
    let activate = old.contains(WindowFlags::MARKER_ACTIVATE);
    let old_visible = old.contains(WindowFlags::VISIBLE);
    let new_visible = new.contains(WindowFlags::VISIBLE);

    if !new_visible {
        return ApplyDiffShowPlan {
            show_before_z_order: None,
            maximize: MaximizeAction::None,
            hide: old_visible,
        };
    }

    let showing = !old_visible;
    let new_maximized = new.contains(WindowFlags::MAXIMIZED);
    let new_minimized = new.contains(WindowFlags::MINIMIZED);
    let max_changed = diff.contains(WindowFlags::MAXIMIZED);
    let min_changed = diff.contains(WindowFlags::MINIMIZED);

    let maximize = if new_minimized && !min_changed {
        MaximizeAction::None
    } else if new_maximized && (showing || max_changed) {
        if activate {
            MaximizeAction::ShowMaximized
        } else {
            MaximizeAction::ShowMaximizedNoActivate
        }
    } else if !new_maximized && max_changed {
        if activate { MaximizeAction::Restore } else { MaximizeAction::RestoreNoActivate }
    } else {
        MaximizeAction::None
    };

    let show_before_z_order =
        if showing && maximize == MaximizeAction::None && !(new_minimized && min_changed) {
            if new_minimized {
                Some(if activate { SW_SHOWMINIMIZED } else { SW_SHOWMINNOACTIVE })
            } else if activate {
                Some(SW_SHOW)
            } else {
                Some(SW_SHOWNOACTIVATE)
            }
        } else {
            None
        };

    ApplyDiffShowPlan { show_before_z_order, maximize, hide: false }
}

thread_local! {
    static NO_ACTIVATE_CBT_TARGETS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn cbt_no_activate_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && (code == HCBT_ACTIVATE as i32 || code == HCBT_SETFOCUS as i32) {
        let raw_hwnd = wparam as isize;
        let veto = NO_ACTIVATE_CBT_TARGETS.with(|targets| match targets.try_borrow() {
            Ok(list) => list.contains(&raw_hwnd),
            Err(_) => false,
        });
        if veto {
            return 1;
        }
    }
    // SAFETY: forwards unhandled CBT hook notifications to the next hook in the chain.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

/// Scoped RAII guard installing a thread-local `WH_CBT` hook (`HCBT_ACTIVATE`/`HCBT_SETFOCUS`
/// veto) and temporary `WS_EX_NOACTIVATE` style during a non-activating maximize.
pub(crate) struct NoActivateShowGuard {
    window: HWND,
    added_no_activate: bool,
    hook: Option<HHOOK>,
}

impl NoActivateShowGuard {
    pub(crate) unsafe fn enter(window: HWND) -> Self {
        // SAFETY: reads/writes extended window style on the UI thread owning `window`.
        let prev_ex = unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32;
        let added_no_activate = (prev_ex & WS_EX_NOACTIVATE) == 0;
        if added_no_activate {
            // SAFETY: sets temporary `WS_EX_NOACTIVATE` preserving all other extended bits.
            unsafe {
                SetWindowLongW(window, GWL_EXSTYLE, (prev_ex | WS_EX_NOACTIVATE) as i32);
            }
        }
        NO_ACTIVATE_CBT_TARGETS.with(|targets| targets.borrow_mut().push(window as isize));
        // SAFETY: installs a thread-scoped `WH_CBT` hook for the current UI thread.
        let raw_hook = unsafe {
            SetWindowsHookExW(WH_CBT, Some(cbt_no_activate_hook), ptr::null_mut(), GetCurrentThreadId())
        };
        let hook = (!raw_hook.is_null()).then_some(raw_hook);
        Self { window, added_no_activate, hook }
    }
}

impl Drop for NoActivateShowGuard {
    fn drop(&mut self) {
        if let Some(hook) = self.hook.take() {
            // SAFETY: removes the hook installed in `enter`.
            crate::win32::ignore(unsafe { UnhookWindowsHookEx(hook) });
        }
        let raw = self.window as isize;
        NO_ACTIVATE_CBT_TARGETS.with(|targets| {
            let mut list = targets.borrow_mut();
            if let Some(pos) = list.iter().rposition(|&h| h == raw) {
                list.remove(pos);
            }
        });
        if self.added_no_activate {
            // SAFETY: clears only the temporary `WS_EX_NOACTIVATE` bit added in `enter`.
            unsafe {
                let cur_ex = GetWindowLongW(self.window, GWL_EXSTYLE) as u32;
                SetWindowLongW(self.window, GWL_EXSTYLE, (cur_ex & !WS_EX_NOACTIVATE) as i32);
            }
        }
    }
}

/// Shows or maximizes `window` without transferring foreground/active focus unless already active.
pub(crate) unsafe fn show_window_maximized_no_activate(window: HWND) {
    // SAFETY: queries current foreground and active windows.
    if unsafe { GetForegroundWindow() == window && GetActiveWindow() == window } {
        // SAFETY: `window` is already active; maximize directly.
        crate::win32::ignore(unsafe { ShowWindow(window, SW_SHOWMAXIMIZED) });
        return;
    }
    // SAFETY: caller ensures `window` is owned by the current UI thread.
    let _guard = unsafe { NoActivateShowGuard::enter(window) };
    // SAFETY: guarded by `NoActivateShowGuard` against focus stealing.
    crate::win32::ignore(unsafe { ShowWindow(window, SW_SHOWMAXIMIZED) });
}

/// Applies the maximize/restore portion of an [`ApplyDiffShowPlan`].
pub(crate) unsafe fn execute_maximize_action(window: HWND, action: MaximizeAction) {
    // SAFETY: `window` is a valid HWND owned by the calling UI thread.
    unsafe {
        match action {
            MaximizeAction::None => {}
            MaximizeAction::ShowMaximized => crate::win32::ignore(ShowWindow(window, SW_MAXIMIZE)),
            MaximizeAction::ShowMaximizedNoActivate => show_window_maximized_no_activate(window),
            MaximizeAction::Restore => crate::win32::ignore(ShowWindow(window, SW_RESTORE)),
            MaximizeAction::RestoreNoActivate => crate::win32::ignore(ShowWindow(window, SW_SHOWNOACTIVATE)),
        }
    }
}

#[cfg(test)]
#[inline]
pub(crate) fn dummy_null_hwnd() -> HWND {
    ptr::null_mut()
}