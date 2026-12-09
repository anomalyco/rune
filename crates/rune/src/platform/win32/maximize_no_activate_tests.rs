//! Regression tests for `anomalyco/rune#5053`: vendored `winit`'s Windows
//! `WindowFlags::apply_diff` must never run activating `ShowWindow(SW_MAXIMIZE / SW_RESTORE)` on
//! hidden windows or inactive shows, while keeping normal active visible maximize intact.

fn read_repo_lf(rel: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    let Ok(text) = std::fs::read_to_string(&path) else {
        panic!("failed to read {}", path.display());
    };
    text.replace("\r\n", "\n")
}

#[test]
fn vendored_winit_apply_diff_guards_hidden_and_inactive_maximize_and_patch_parity() {
    let window_state = read_repo_lf("vendor/winit/src/platform_impl/windows/window_state.rs");
    let patch = read_repo_lf("vendor/winit.patch");

    // The buggy unconditional maximize/restore branch must be gone from `window_state.rs`
    // and recorded as removed in `vendor/winit.patch`.
    let old_bug = "if diff.contains(WindowFlags::MAXIMIZED) || new.contains(WindowFlags::MAXIMIZED) {";
    assert!(
        !window_state.contains(old_bug),
        "vendor/winit window_state.rs must not run unconditional ShowWindow(SW_MAXIMIZE/SW_RESTORE)",
    );
    assert!(
        patch.contains(&format!("-        {old_bug}")),
        "vendor/winit.patch must record removal of the unconditional maximize branch",
    );

    let required = [
        "fn plan_apply_diff_show(",
        "MaximizeAction::ShowMaximizedNoActivate",
        "MaximizeAction::RestoreNoActivate",
        "unsafe fn show_window_maximized_no_activate(window: HWND)",
        "struct NoActivateShowGuard",
        "HCBT_ACTIVATE",
        "HCBT_SETFOCUS",
        "WS_EX_NOACTIVATE",
        "WPF_RESTORETOMAXIMIZED",
        "placement.showCmd = SW_HIDE as u32;",
        "SetWindowPlacement(window, &placement);",
        "ShowWindow(window, SW_SHOWNOACTIVATE);",
        "apply_diff_plan_never_shows_or_activates_hidden_or_inactive_maximized_windows",
    ];
    for needle in required {
        assert!(
            window_state.contains(needle),
            "vendor/winit window_state.rs must contain `{needle}` for #5053",
        );
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves #5053",
        );
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod live_hwnd_tests {
    use std::cell::{Cell, RefCell};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GWL_STYLE,
        GetForegroundWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect, HCBT_ACTIVATE,
        HCBT_SETFOCUS, HHOOK, IsWindowVisible, IsZoomed, SW_HIDE, SW_MAXIMIZE, SW_SHOW,
        SW_SHOWMAXIMIZED, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowLongW, SetWindowPlacement, SetWindowPos,
        SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx, WA_INACTIVE, WH_CBT, WINDOWPLACEMENT,
        WM_ACTIVATE, WM_NCDESTROY, WM_SETFOCUS, WM_SHOWWINDOW, WPF_RESTORETOMAXIMIZED,
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW,
    };

    const PROBE_SUBCLASS_ID: usize = 0x5255_4e51;
    const NORMAL_RECT: [i32; 4] = [60, 70, 320, 220];

    #[derive(Default)]
    struct Probe {
        show_window_events: Cell<usize>,
        activate_events: Cell<usize>,
        setfocus_events: Cell<usize>,
    }

    unsafe extern "system" fn probe_subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            // SAFETY: removes this test subclass on destroy and forwards `WM_NCDESTROY`.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(probe_subclass), id);
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
        }
        // SAFETY: `data` points to `ObservedHwnd::probe` (`Box<Probe>`), which stays live until
        // after `RemoveWindowSubclass` runs in `ObservedHwnd::drop`.
        let probe = unsafe { &*(data as *const Probe) };
        match msg {
            WM_SHOWWINDOW => probe.show_window_events.set(probe.show_window_events.get() + 1),
            WM_ACTIVATE if (wparam & 0xffff) != WA_INACTIVE as usize => {
                probe.activate_events.set(probe.activate_events.get() + 1);
            }
            WM_SETFOCUS => probe.setfocus_events.set(probe.setfocus_events.get() + 1),
            _ => {}
        }
        // SAFETY: forwards every message unchanged down the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    struct ObservedHwnd {
        hwnd: HWND,
        probe: Box<Probe>,
    }

    impl ObservedHwnd {
        fn new(ex_style: u32, style: u32) -> Self {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            // SAFETY: creates a top-level test window owned by this thread; destroyed in `Drop`.
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    class.as_ptr(),
                    std::ptr::null(),
                    style,
                    NORMAL_RECT[0],
                    NORMAL_RECT[1],
                    NORMAL_RECT[2],
                    NORMAL_RECT[3],
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            let probe = Box::new(Probe::default());
            let data = (&*probe as *const Probe) as usize;
            // SAFETY: `hwnd` is a live window owned by this thread and `probe` outlives the
            // subclass because `Drop` removes the subclass before `probe` drops.
            assert_ne!(
                unsafe { SetWindowSubclass(hwnd, Some(probe_subclass), PROBE_SUBCLASS_ID, data) },
                0,
                "SetWindowSubclass failed",
            );
            Self { hwnd, probe }
        }

        fn reset_counts(&self) {
            self.probe.show_window_events.set(0);
            self.probe.activate_events.set(0);
            self.probe.setfocus_events.set(0);
        }

        fn window_rect(&self) -> [i32; 4] {
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: read-only query on a live window owned by this thread.
            assert_ne!(unsafe { GetWindowRect(self.hwnd, &mut r) }, 0, "GetWindowRect failed");
            [r.left, r.top, r.right - r.left, r.bottom - r.top]
        }

        fn work_area_size(&self) -> (i32, i32) {
            // SAFETY: read-only monitor query for a live window on this thread.
            unsafe {
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                assert!(!mon.is_null(), "MonitorFromWindow failed");
                let mut info: MONITORINFO = std::mem::zeroed();
                info.cbSize = size_of::<MONITORINFO>() as u32;
                assert_ne!(GetMonitorInfoW(mon, &mut info), 0, "GetMonitorInfoW failed");
                (info.rcWork.right - info.rcWork.left, info.rcWork.bottom - info.rcWork.top)
            }
        }

        fn ex_style(&self) -> u32 {
            // SAFETY: read-only style query on a live window owned by this thread.
            unsafe { GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 }
        }
    }

    impl Drop for ObservedHwnd {
        fn drop(&mut self) {
            // SAFETY: unhooks the test subclass and destroys the window owned by this thread.
            unsafe {
                RemoveWindowSubclass(self.hwnd, Some(probe_subclass), PROBE_SUBCLASS_ID);
                DestroyWindow(self.hwnd);
            }
        }
    }

    thread_local! {
        static NO_ACTIVATE_TARGETS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn cbt_no_activate_hook(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 && (code == HCBT_ACTIVATE as i32 || code == HCBT_SETFOCUS as i32) {
            let hwnd = wparam as HWND;
            let veto = NO_ACTIVATE_TARGETS.with(|targets| match targets.try_borrow() {
                Ok(list) => list.contains(&hwnd),
                Err(_) => false,
            });
            if veto {
                return 1;
            }
        }
        // SAFETY: chains unhandled CBT hook events to the next hook in the thread chain.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    struct NoActivateShowGuard {
        window: HWND,
        added_no_activate: bool,
        hook: HHOOK,
    }

    impl NoActivateShowGuard {
        unsafe fn enter(window: HWND) -> Self {
            // SAFETY: reads and temporarily adds `WS_EX_NOACTIVATE` (preserving `WS_EX_APPWINDOW`)
            // on a live window owned by this thread, and installs a thread-local `WH_CBT` hook.
            unsafe {
                let prev_ex = GetWindowLongW(window, GWL_EXSTYLE) as u32;
                let added_no_activate = (prev_ex & WS_EX_NOACTIVATE) == 0;
                if added_no_activate {
                    SetWindowLongW(window, GWL_EXSTYLE, (prev_ex | WS_EX_NOACTIVATE) as i32);
                }
                NO_ACTIVATE_TARGETS.with(|targets| targets.borrow_mut().push(window));
                let hook = SetWindowsHookExW(
                    WH_CBT,
                    Some(cbt_no_activate_hook),
                    std::ptr::null_mut(),
                    GetCurrentThreadId(),
                );
                Self { window, added_no_activate, hook }
            }
        }
    }

    impl Drop for NoActivateShowGuard {
        fn drop(&mut self) {
            // SAFETY: unhooks this guard's thread-local `WH_CBT` hook and clears only the
            // temporary `WS_EX_NOACTIVATE` bit added on entry.
            unsafe {
                if !self.hook.is_null() {
                    UnhookWindowsHookEx(self.hook);
                }
                NO_ACTIVATE_TARGETS.with(|targets| {
                    let mut list = targets.borrow_mut();
                    if let Some(pos) = list.iter().rposition(|&h| h == self.window) {
                        list.remove(pos);
                    }
                });
                if self.added_no_activate {
                    let cur_ex = GetWindowLongW(self.window, GWL_EXSTYLE) as u32;
                    SetWindowLongW(self.window, GWL_EXSTYLE, (cur_ex & !WS_EX_NOACTIVATE) as i32);
                }
            }
        }
    }

    unsafe fn show_window_maximized_no_activate(window: HWND) {
        // SAFETY: queries foreground/active handles and shows `window` maximized without
        // activating it unless it is already the active foreground window.
        unsafe {
            if GetForegroundWindow() == window && GetActiveWindow() == window {
                ShowWindow(window, SW_SHOWMAXIMIZED);
                return;
            }
            let _guard = NoActivateShowGuard::enter(window);
            ShowWindow(window, SW_SHOWMAXIMIZED);
        }
    }

    #[test]
    fn hidden_maximized_transitions_stay_hidden_and_never_activate() {
        let anchor = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        // SAFETY: shows and attempts to activate the anchor test window on this thread.
        unsafe {
            ShowWindow(anchor.hwnd, SW_SHOW);
            SetActiveWindow(anchor.hwnd);
        }
        // SAFETY: read-only query of the thread's active window.
        let active_before = unsafe { GetActiveWindow() };

        // 1. Hidden normal window: leaving `WS_MAXIMIZE` clear while hidden keeps it hidden with
        // zero `ShowWindow` calls, and a subsequent inactive show maximizes to the monitor work area.
        let target = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        target.reset_counts();
        // SAFETY: style refresh on a hidden window owned by this thread (mirroring hidden
        // `set_maximized(true)` in `WindowFlags::apply_diff`).
        unsafe {
            let style = (GetWindowLongW(target.hwnd, GWL_STYLE) as u32) & !WS_MAXIMIZE;
            SetWindowLongW(target.hwnd, GWL_STYLE, style as i32);
            SetWindowPos(
                target.hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
            assert_eq!(IsWindowVisible(target.hwnd), 0, "hidden window must stay hidden");
            assert_eq!(GetActiveWindow(), active_before, "hidden toggle must not steal focus");
        }
        assert_eq!(target.probe.show_window_events.get(), 0, "no WM_SHOWWINDOW on hidden toggle");
        assert_eq!(target.probe.activate_events.get(), 0, "no WM_ACTIVATE on hidden toggle");
        assert_eq!(target.probe.setfocus_events.get(), 0, "no WM_SETFOCUS on hidden toggle");

        // Now show it maximized without activation: Win32 computes real maximized bounds.
        // SAFETY: `target.hwnd` is a live window owned by this thread.
        unsafe { show_window_maximized_no_activate(target.hwnd) };
        let (work_w, work_h) = target.work_area_size();
        let max_rect = target.window_rect();
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(target.hwnd), 0, "window must become visible");
            assert_ne!(IsZoomed(target.hwnd), 0, "window must be maximized on show");
            assert_eq!(GetActiveWindow(), active_before, "inactive show must not steal focus");
            assert_ne!(GetActiveWindow(), target.hwnd);
        }
        assert!(
            max_rect[2] >= work_w && max_rect[3] >= work_h,
            "maximized rect {max_rect:?} must span work area ({work_w}x{work_h})",
        );
        assert_eq!(target.probe.activate_events.get(), 0, "must never emit WM_ACTIVATE");
        assert_eq!(target.probe.setfocus_events.get(), 0, "must never emit WM_SETFOCUS");

        // 2. Hidden already-maximized window -> hidden unmaximize via `GetWindowPlacement` +
        // `SetWindowLongW` + `SetWindowPlacement(SW_HIDE)`: stays hidden, clears `WS_MAXIMIZE`,
        // restores normal dimensions, and never activates.
        let hidden_max = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW | WS_MAXIMIZE);
        hidden_max.reset_counts();
        // SAFETY: `hidden_max.hwnd` is a live hidden maximized window owned by this thread.
        let expected_normal = unsafe {
            assert_eq!(IsWindowVisible(hidden_max.hwnd), 0);
            assert_ne!(IsZoomed(hidden_max.hwnd), 0);
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = size_of::<WINDOWPLACEMENT>() as u32;
            assert_ne!(GetWindowPlacement(hidden_max.hwnd, &mut placement), 0);
            let expected = (
                placement.rcNormalPosition.right - placement.rcNormalPosition.left,
                placement.rcNormalPosition.bottom - placement.rcNormalPosition.top,
            );
            placement.flags &= !WPF_RESTORETOMAXIMIZED;
            placement.showCmd = SW_HIDE as u32;
            let style = (GetWindowLongW(hidden_max.hwnd, GWL_STYLE) as u32) & !WS_MAXIMIZE;
            SetWindowLongW(hidden_max.hwnd, GWL_STYLE, style as i32);
            SetWindowPlacement(hidden_max.hwnd, &placement);
            SetWindowPos(
                hidden_max.hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
            assert_eq!(IsWindowVisible(hidden_max.hwnd), 0, "hidden unmaximize must stay hidden");
            assert_eq!(IsZoomed(hidden_max.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before, "hidden unmaximize must not steal focus");
            expected
        };
        let restored = hidden_max.window_rect();
        assert_eq!(
            (restored[2], restored[3]),
            expected_normal,
            "hidden unmaximize must restore rcNormalPosition dimensions, got {restored:?}",
        );
        assert_eq!(hidden_max.probe.show_window_events.get(), 0);
        assert_eq!(hidden_max.probe.activate_events.get(), 0);
        assert_eq!(hidden_max.probe.setfocus_events.get(), 0);
    }

    #[test]
    fn inactive_show_on_hidden_maximized_and_visible_inactive_maximize_preserve_focus_and_styles() {
        let anchor = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        // SAFETY: shows and activates the anchor test window on this thread.
        unsafe {
            ShowWindow(anchor.hwnd, SW_SHOW);
            SetActiveWindow(anchor.hwnd);
        }
        // SAFETY: read-only query of the thread's active window.
        let active_before = unsafe { GetActiveWindow() };

        // 1. Hidden maximized window shown without activation (`AppHandle::show()`).
        let hidden_max = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW | WS_MAXIMIZE);
        hidden_max.reset_counts();
        // SAFETY: `hidden_max.hwnd` is a live window owned by this thread.
        unsafe { show_window_maximized_no_activate(hidden_max.hwnd) };
        let (work_w, work_h) = hidden_max.work_area_size();
        let shown_rect = hidden_max.window_rect();
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(hidden_max.hwnd), 0, "window must become visible");
            assert_ne!(IsZoomed(hidden_max.hwnd), 0, "window must remain maximized");
            assert_eq!(GetActiveWindow(), active_before, "must not steal focus from anchor");
            assert_ne!(GetActiveWindow(), hidden_max.hwnd);
        }
        assert!(shown_rect[2] >= work_w && shown_rect[3] >= work_h);
        let ex_after = hidden_max.ex_style();
        assert_ne!(ex_after & WS_EX_APPWINDOW, 0, "WS_EX_APPWINDOW must be preserved");
        assert_eq!(ex_after & WS_EX_NOACTIVATE, 0, "temporary WS_EX_NOACTIVATE must be restored");
        assert_eq!(hidden_max.probe.activate_events.get(), 0);
        assert_eq!(hidden_max.probe.setfocus_events.get(), 0);

        // 2. Visible inactive normal window -> maximize without activation -> restore without
        // activation (`open_inactive` / `no_activate`).
        let inactive = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        // SAFETY: shows `inactive` without activation, mirroring `set_visible(true)` with
        // `MARKER_ACTIVATE = false`.
        unsafe { ShowWindow(inactive.hwnd, SW_SHOWNOACTIVATE) };
        inactive.reset_counts();
        // SAFETY: maximizes `inactive` without activation.
        unsafe { show_window_maximized_no_activate(inactive.hwnd) };
        let max_rect = inactive.window_rect();
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(inactive.hwnd), 0);
            assert_ne!(IsZoomed(inactive.hwnd), 0, "window must become maximized");
            assert_eq!(GetActiveWindow(), active_before);
            assert_ne!(GetActiveWindow(), inactive.hwnd);
        }
        assert!(max_rect[2] > NORMAL_RECT[2] && max_rect[3] > NORMAL_RECT[3]);
        assert_ne!(inactive.ex_style() & WS_EX_APPWINDOW, 0);
        assert_eq!(inactive.ex_style() & WS_EX_NOACTIVATE, 0);
        assert_eq!(inactive.probe.activate_events.get(), 0);
        assert_eq!(inactive.probe.setfocus_events.get(), 0);

        // Non-activating restore (`SW_SHOWNOACTIVATE`) unmaximizes without stealing focus.
        // SAFETY: restores `inactive` without activation.
        unsafe { ShowWindow(inactive.hwnd, SW_SHOWNOACTIVATE) };
        let restored = inactive.window_rect();
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(inactive.hwnd), 0);
            assert_eq!(IsZoomed(inactive.hwnd), 0, "SW_SHOWNOACTIVATE must clear WS_MAXIMIZE");
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert_eq!((restored[2], restored[3]), (NORMAL_RECT[2], NORMAL_RECT[3]));
        assert_eq!(inactive.probe.activate_events.get(), 0);
        assert_eq!(inactive.probe.setfocus_events.get(), 0);

        // 3. A window with pre-existing `WS_EX_NOACTIVATE` keeps `WS_EX_NOACTIVATE` set.
        let permanent_no_act =
            ObservedHwnd::new(WS_EX_APPWINDOW | WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW);
        permanent_no_act.reset_counts();
        // SAFETY: maximizes `permanent_no_act` without activation.
        unsafe { show_window_maximized_no_activate(permanent_no_act.hwnd) };
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(permanent_no_act.hwnd), 0);
            assert_ne!(IsZoomed(permanent_no_act.hwnd), 0);
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert_ne!(
            permanent_no_act.ex_style() & WS_EX_NOACTIVATE,
            0,
            "pre-existing WS_EX_NOACTIVATE must not be stripped",
        );
        assert_eq!(permanent_no_act.probe.activate_events.get(), 0);
        assert_eq!(permanent_no_act.probe.setfocus_events.get(), 0);
    }

    #[test]
    fn normal_active_visible_maximize_still_maximizes_normally() {
        let anchor = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        // SAFETY: shows and attempts to activate the anchor window on this thread.
        unsafe {
            ShowWindow(anchor.hwnd, SW_SHOW);
            SetActiveWindow(anchor.hwnd);
        }
        // SAFETY: read-only query of the thread's active window.
        let had_thread_activation = unsafe { GetActiveWindow() } == anchor.hwnd;

        let active_target = ObservedHwnd::new(WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW);
        // SAFETY: normal active visible maximize (`MARKER_ACTIVATE` set -> `SW_MAXIMIZE`).
        unsafe { ShowWindow(active_target.hwnd, SW_MAXIMIZE) };
        let (work_w, work_h) = active_target.work_area_size();
        let rect = active_target.window_rect();
        // SAFETY: read-only Win32 queries on live windows owned by this thread.
        unsafe {
            assert_ne!(IsWindowVisible(active_target.hwnd), 0, "window must be visible");
            assert_ne!(IsZoomed(active_target.hwnd), 0, "window must be maximized");
            if had_thread_activation {
                assert_eq!(
                    GetActiveWindow(),
                    active_target.hwnd,
                    "active maximize must transfer activation when thread owns focus",
                );
            }
        }
        assert!(
            rect[2] >= work_w && rect[3] >= work_h,
            "active maximized rect {rect:?} must span work area ({work_w}x{work_h})",
        );
    }
}
