//! Explicit `ShowWindow` transition planning and `WH_CBT` non-activating maximize guard.

use std::cell::RefCell;
use std::ptr;

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetParent, GetWindowLongW,
    HCBT_ACTIVATE, HCBT_SETFOCUS, HHOOK, IsIconic, IsWindow, IsWindowVisible, SHOW_WINDOW_CMD,
    SW_MAXIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE,
    SW_SHOWNOACTIVATE, SetWindowLongW, SetWindowPlacement, SetWindowsHookExW, ShowWindow,
    UnhookWindowsHookEx, WH_CBT, WINDOWPLACEMENT, WS_CHILD, WS_EX_NOACTIVATE,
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
    let activate = old.contains(WindowFlags::MARKER_ACTIVATE)
        && !new.contains(WindowFlags::NO_ACTIVATE);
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

/// Applies `SetWindowPlacement(window, placement)` without transferring foreground/active focus
/// unless `window` is already the active foreground window.
pub(crate) unsafe fn set_window_placement_no_activate(
    window: HWND,
    placement: &WINDOWPLACEMENT,
) {
    // SAFETY: queries current foreground and active windows.
    if unsafe { GetForegroundWindow() == window && GetActiveWindow() == window } {
        // SAFETY: `window` is already active; apply placement directly.
        crate::win32::ignore(unsafe { SetWindowPlacement(window, placement) });
        return;
    }
    // SAFETY: caller ensures `window` is owned by the current UI thread.
    let _guard = unsafe { NoActivateShowGuard::enter(window) };
    // SAFETY: guarded by `NoActivateShowGuard` against focus stealing.
    crate::win32::ignore(unsafe { SetWindowPlacement(window, placement) });
}

/// Applies the maximize/restore portion of an [`ApplyDiffShowPlan`]. When `showing` is `true`
/// (transitioning from hidden to visible), runs one-shot `STARTUPINFOW` first-show recovery so
/// hidden-to-maximized shows cannot stay minimized or hidden.
pub(crate) unsafe fn execute_maximize_action(
    window: HWND,
    new: WindowFlags,
    action: MaximizeAction,
    showing: bool,
) {
    // SAFETY: `window` is a valid HWND owned by the calling UI thread.
    unsafe {
        let (retry_cmd, activate) = match action {
            MaximizeAction::None => return,
            MaximizeAction::ShowMaximized => {
                crate::win32::ignore(ShowWindow(window, SW_MAXIMIZE));
                (SW_SHOWMAXIMIZED, true)
            }
            MaximizeAction::ShowMaximizedNoActivate => {
                show_window_maximized_no_activate(window);
                (SW_SHOWMAXIMIZED, false)
            }
            MaximizeAction::Restore => {
                crate::win32::ignore(ShowWindow(window, SW_RESTORE));
                (SW_RESTORE, true)
            }
            MaximizeAction::RestoreNoActivate => {
                crate::win32::ignore(ShowWindow(window, SW_SHOWNOACTIVATE));
                (SW_SHOWNOACTIVATE, false)
            }
        };
        if showing {
            recover_post_show(window, new, retry_cmd, activate);
        }
    }
}

/// One-shot post-`ShowWindow` recovery when Windows overrides the process's first `ShowWindow`
/// call with `STARTUPINFOW.wShowWindow` (`SW_SHOWMINNOACTIVE`, `SW_MINIMIZE`, `SW_SHOWMINIMIZED`,
/// or `SW_HIDE`), leaving a requested visible, unminimized window iconic or hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PostShowRecovery {
    None,
    Restore,
    RestoreNoActivate,
    ShowMaximized,
    ShowMaximizedNoActivate,
    RetryShow,
}

/// Decides whether a `ShowWindow` call for `new` flags requires a single corrective call based on
/// the live Win32 `IsIconic` and `IsWindowVisible` state.
#[inline]
pub(crate) fn plan_post_show_recovery(
    new: WindowFlags,
    iconic: bool,
    visible: bool,
    activate: bool,
) -> PostShowRecovery {
    if !new.contains(WindowFlags::VISIBLE) || new.contains(WindowFlags::MINIMIZED) {
        return PostShowRecovery::None;
    }
    if new.contains(WindowFlags::MAXIMIZED) {
        if iconic || !visible {
            return if activate {
                PostShowRecovery::ShowMaximized
            } else {
                PostShowRecovery::ShowMaximizedNoActivate
            };
        }
        return PostShowRecovery::None;
    }
    if iconic {
        if activate {
            PostShowRecovery::Restore
        } else {
            PostShowRecovery::RestoreNoActivate
        }
    } else if !visible {
        PostShowRecovery::RetryShow
    } else {
        PostShowRecovery::None
    }
}

/// Revalidates `IsWindow` (in case synchronous messages destroyed `window`) and skips `WS_CHILD`
/// windows whose parent/ancestor chain is hidden, then applies one-shot `STARTUPINFOW` recovery
/// without ever looping.
unsafe fn recover_post_show(
    window: HWND,
    new: WindowFlags,
    retry_cmd: SHOW_WINDOW_CMD,
    activate: bool,
) {
    if !new.contains(WindowFlags::VISIBLE) || new.contains(WindowFlags::MINIMIZED) {
        return;
    }
    // SAFETY: `window` is owned by the calling UI thread; `IsWindow` confirms it survived any
    // synchronous messages dispatched by the initial `ShowWindow`.
    unsafe {
        if IsWindow(window) == 0 {
            return;
        }
        if (GetWindowLongW(window, GWL_STYLE) as u32 & WS_CHILD) != 0 {
            let parent = GetParent(window);
            if !parent.is_null() && IsWindowVisible(parent) == 0 {
                return;
            }
        }
        match plan_post_show_recovery(
            new,
            IsIconic(window) != 0,
            IsWindowVisible(window) != 0,
            activate,
        ) {
            PostShowRecovery::None => {}
            PostShowRecovery::Restore => {
                crate::win32::ignore(ShowWindow(window, SW_RESTORE));
            }
            PostShowRecovery::RestoreNoActivate => {
                let _guard = NoActivateShowGuard::enter(window);
                crate::win32::ignore(ShowWindow(window, SW_RESTORE));
            }
            PostShowRecovery::ShowMaximized => {
                crate::win32::ignore(ShowWindow(window, SW_SHOWMAXIMIZED));
            }
            PostShowRecovery::ShowMaximizedNoActivate => {
                show_window_maximized_no_activate(window);
            }
            PostShowRecovery::RetryShow => {
                crate::win32::ignore(ShowWindow(window, retry_cmd));
            }
        }
    }
}

/// Calls `ShowWindow(window, cmd)` and, when `new` requests a visible, unminimized window,
/// recovers once if the process's first `ShowWindow` was overridden by `STARTUPINFOW.wShowWindow`.
/// Restores or maximizes under [`NoActivateShowGuard`] when `!activate` and never loops.
pub(crate) unsafe fn show_window_with_startup_recovery(
    window: HWND,
    new: WindowFlags,
    cmd: SHOW_WINDOW_CMD,
    activate: bool,
) {
    // SAFETY: `window` is a valid HWND owned by the calling UI thread.
    unsafe {
        crate::win32::ignore(ShowWindow(window, cmd));
        recover_post_show(window, new, cmd, activate);
    }
}

#[cfg(test)]
#[inline]
pub(crate) fn dummy_null_hwnd() -> HWND {
    ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::{PostShowRecovery, plan_post_show_recovery};
    use crate::win32::state::WindowFlags;

    #[test]
    fn post_show_recovery_handles_startupinfo_minimize_and_hide() {
        let vis = WindowFlags::VISIBLE;
        let vis_min = WindowFlags::VISIBLE | WindowFlags::MINIMIZED;
        let hidden = WindowFlags::empty();

        assert_eq!(plan_post_show_recovery(vis, true, true, false), PostShowRecovery::RestoreNoActivate);
        assert_eq!(plan_post_show_recovery(vis, true, false, false), PostShowRecovery::RestoreNoActivate);
        assert_eq!(plan_post_show_recovery(vis, true, true, true), PostShowRecovery::Restore);
        assert_eq!(plan_post_show_recovery(vis, true, false, true), PostShowRecovery::Restore);
        assert_eq!(plan_post_show_recovery(vis, false, false, false), PostShowRecovery::RetryShow);
        assert_eq!(plan_post_show_recovery(vis, false, false, true), PostShowRecovery::RetryShow);
        assert_eq!(plan_post_show_recovery(vis, false, true, false), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(vis, false, true, true), PostShowRecovery::None);

        // Maximized shows recover via SW_SHOWMAXIMIZED (preserving non-activation) instead of unmaximizing.
        let vis_max = WindowFlags::VISIBLE | WindowFlags::MAXIMIZED;
        let vis_max_min = vis_max | WindowFlags::MINIMIZED;
        assert_eq!(plan_post_show_recovery(vis_max, true, true, false), PostShowRecovery::ShowMaximizedNoActivate);
        assert_eq!(plan_post_show_recovery(vis_max, true, false, false), PostShowRecovery::ShowMaximizedNoActivate);
        assert_eq!(plan_post_show_recovery(vis_max, true, true, true), PostShowRecovery::ShowMaximized);
        assert_eq!(plan_post_show_recovery(vis_max, false, false, false), PostShowRecovery::ShowMaximizedNoActivate);
        assert_eq!(plan_post_show_recovery(vis_max, false, false, true), PostShowRecovery::ShowMaximized);
        assert_eq!(plan_post_show_recovery(vis_max, false, true, false), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(vis_max, false, true, true), PostShowRecovery::None);

        // Explicit minimized or hidden requests never trigger recovery.
        assert_eq!(plan_post_show_recovery(vis_min, true, true, false), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(vis_min, false, false, true), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(vis_max_min, true, true, true), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(hidden, true, false, true), PostShowRecovery::None);
        assert_eq!(plan_post_show_recovery(hidden, false, false, false), PostShowRecovery::None);
    }
}
