//! Unit tests for Win32 fullscreen style stripping/restoration and post-uncloak taskbar resync.

use rune_win32::Win32::Foundation::RECT;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOACTIVATE,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_CAPTION, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME,
    WS_EX_STATICEDGE, WS_EX_WINDOWEDGE, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_SIZEBOX, WS_VISIBLE,
};

use crate::platform::windows::sync_hwnd_fullscreen_taskbar;
use crate::window::Fullscreen;

use super::fullscreen::{
    TaskbarFullscreenSync, apply_fullscreen_diff, apply_fullscreen_flag_transition,
    fullscreen_diff_styles, fullscreen_swp_activate_flag, placement_was_maximized,
    plan_fullscreen_restore_placement, plan_taskbar_fullscreen_sync,
};
use super::show_plan::{ApplyDiffShowPlan, MaximizeAction, plan_apply_diff_show};
use super::state::{FullscreenBounds, SavedWindow, WindowFlags};
use super::window::should_activate_initial_fullscreen;

fn base_flags(decorated: bool) -> WindowFlags {
    let mut flags = WindowFlags::RESIZABLE
        | WindowFlags::MINIMIZABLE
        | WindowFlags::MAXIMIZABLE
        | WindowFlags::CLOSABLE
        | WindowFlags::ON_TASKBAR
        | WindowFlags::VISIBLE;
    if decorated {
        flags.insert(WindowFlags::MARKER_DECORATIONS);
    }
    flags
}

fn saved_with(show_cmd: i32, flags: u32) -> FullscreenBounds {
    let rect = RECT {
        left: 100,
        top: 80,
        right: 1060,
        bottom: 720,
    };
    FullscreenBounds::Restore(SavedWindow {
        placement: WINDOWPLACEMENT {
            showCmd: show_cmd as u32,
            flags,
            rcNormalPosition: rect,
            ..Default::default()
        },
        rect,
    })
}

#[test]
fn fullscreen_styles_strip_ws_maximize_for_decorated_and_custom_titlebar_windows() {
    for decorated in [false, true] {
        let maximized = base_flags(decorated) | WindowFlags::MAXIMIZED;
        let (max_style, max_ex) = maximized.to_window_styles();
        assert_eq!(max_style & WS_MAXIMIZE, WS_MAXIMIZE);
        assert_eq!(
            max_style & (WS_CAPTION | WS_SIZEBOX),
            WS_CAPTION | WS_SIZEBOX
        );
        assert_eq!(max_ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);

        for marker in [
            WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
            WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
        ] {
            let (fs_style, fs_ex) = (maximized | marker).to_window_styles();
            assert_eq!(
                fs_style & WS_MAXIMIZE,
                0,
                "fullscreen must strip WS_MAXIMIZE"
            );
            assert_eq!(fs_style & WS_OVERLAPPEDWINDOW, 0);
            assert_eq!(fs_style & WS_VISIBLE, WS_VISIBLE);
            assert_eq!(
                fs_ex
                    & (WS_EX_DLGMODALFRAME
                        | WS_EX_WINDOWEDGE
                        | WS_EX_CLIENTEDGE
                        | WS_EX_STATICEDGE),
                0
            );
        }
    }
}

#[test]
fn fullscreen_flag_transition_clears_and_restores_maximized_state() {
    let borderless = Fullscreen::Borderless(None);

    // Entering from maximized clears `MAXIMIZED` during fullscreen; leaving restores it.
    let mut flags = base_flags(false) | WindowFlags::MAXIMIZED;
    apply_fullscreen_flag_transition(&mut flags, Some(&borderless), None);
    assert!(flags.contains(WindowFlags::MARKER_BORDERLESS_FULLSCREEN));
    assert!(!flags.contains(WindowFlags::MAXIMIZED));

    apply_fullscreen_flag_transition(&mut flags, None, Some(true));
    assert!(!flags.contains(WindowFlags::MARKER_BORDERLESS_FULLSCREEN));
    assert!(flags.contains(WindowFlags::MAXIMIZED));

    // Entering from normal leaves `MAXIMIZED` clear on enter and exit.
    let mut normal = base_flags(false);
    apply_fullscreen_flag_transition(&mut normal, Some(&borderless), None);
    assert!(normal.contains(WindowFlags::MARKER_BORDERLESS_FULLSCREEN));
    assert!(!normal.contains(WindowFlags::MAXIMIZED));

    apply_fullscreen_flag_transition(&mut normal, None, Some(false));
    assert!(!normal.contains(WindowFlags::MARKER_BORDERLESS_FULLSCREEN));
    assert!(!normal.contains(WindowFlags::MAXIMIZED));

    // Leaving without a saved placement (`FrameOnly`) preserves the current `MAXIMIZED` bit.
    let mut frame_only = base_flags(true) | WindowFlags::MAXIMIZED;
    apply_fullscreen_flag_transition(&mut frame_only, None, None);
    assert!(frame_only.contains(WindowFlags::MAXIMIZED));
}

#[test]
fn placement_was_maximized_and_diff_styles_defer_ws_maximize_to_set_window_placement() {
    assert!(placement_was_maximized(SW_SHOWMAXIMIZED as u32, 0));
    assert!(!placement_was_maximized(SW_SHOWNORMAL as u32, 0));
    assert!(!placement_was_maximized(SW_SHOWMINIMIZED as u32, 0));
    assert!(placement_was_maximized(
        SW_SHOWMINIMIZED as u32,
        WPF_RESTORETOMAXIMIZED
    ));

    let restored_max = base_flags(false) | WindowFlags::MAXIMIZED;
    let (deferred_style, deferred_ex) =
        fullscreen_diff_styles(restored_max, &saved_with(SW_SHOWMAXIMIZED, 0));
    assert_eq!(deferred_style & WS_MAXIMIZE, 0);
    assert_eq!(deferred_style & WS_CAPTION, WS_CAPTION);
    assert_eq!(deferred_ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);

    let (frame_only_style, _) = fullscreen_diff_styles(restored_max, &FullscreenBounds::FrameOnly);
    assert_eq!(frame_only_style & WS_MAXIMIZE, WS_MAXIMIZE);

    let restored_normal = base_flags(false);
    let (normal_style, _) = fullscreen_diff_styles(restored_normal, &saved_with(SW_SHOWNORMAL, 0));
    assert_eq!(normal_style & WS_MAXIMIZE, 0);
    assert_eq!(normal_style & WS_CAPTION, WS_CAPTION);

    let enter_rect = FullscreenBounds::Rect(RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    });
    let (enter_style, _) = fullscreen_diff_styles(
        restored_max | WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
        &enter_rect,
    );
    assert_eq!(enter_style & WS_MAXIMIZE, 0);
    assert_eq!(enter_style & WS_OVERLAPPEDWINDOW, 0);
}

#[test]
fn taskbar_fullscreen_sync_plan_and_null_hwnd_guard() {
    assert_eq!(
        plan_taskbar_fullscreen_sync(true, true, false, true),
        TaskbarFullscreenSync::ResetAndMark { raise_top: true },
    );
    assert_eq!(
        plan_taskbar_fullscreen_sync(true, true, false, false),
        TaskbarFullscreenSync::ResetAndMark { raise_top: false },
    );
    assert_eq!(
        plan_taskbar_fullscreen_sync(true, true, true, true),
        TaskbarFullscreenSync::ResetAndMark { raise_top: false },
    );
    assert_eq!(
        plan_taskbar_fullscreen_sync(true, false, false, true),
        TaskbarFullscreenSync::Skip,
    );
    assert_eq!(
        plan_taskbar_fullscreen_sync(false, true, false, true),
        TaskbarFullscreenSync::Clear,
    );
    assert_eq!(
        plan_taskbar_fullscreen_sync(false, false, false, false),
        TaskbarFullscreenSync::Clear,
    );
    assert!(!sync_hwnd_fullscreen_taskbar(0));
}

#[test]
fn fullscreen_swp_activate_flag_respects_visibility_marker_activate_and_no_activate() {
    for marker in [
        WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
        WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
    ] {
        // Direct `rune-window` windows created with `active: true` (`MARKER_ACTIVATE`) and without
        // `NO_ACTIVATE` keep activating `SetWindowPos` (Rune's host creates Win32 windows with
        // `with_active(false)` and activates on cloak lift instead).
        let active_vis_fs = base_flags(true) | WindowFlags::MARKER_ACTIVATE | marker;
        assert_eq!(fullscreen_swp_activate_flag(active_vis_fs), 0);

        // Inactive (`!MARKER_ACTIVATE`, e.g. `App::open_inactive` / Rune's cloaked open) must keep
        // `SWP_NOACTIVATE`.
        let inactive_vis_fs = base_flags(true) | marker;
        assert_eq!(
            fullscreen_swp_activate_flag(inactive_vis_fs),
            SWP_NOACTIVATE
        );

        // `NO_ACTIVATE` (`WS_EX_NOACTIVATE`) overrides `MARKER_ACTIVATE`.
        let no_activate_fs = active_vis_fs | WindowFlags::NO_ACTIVATE;
        assert_eq!(fullscreen_swp_activate_flag(no_activate_fs), SWP_NOACTIVATE);

        // Hidden fullscreen windows must never activate.
        let hidden_active_fs = active_vis_fs - WindowFlags::VISIBLE;
        assert_eq!(
            fullscreen_swp_activate_flag(hidden_active_fs),
            SWP_NOACTIVATE
        );
    }

    // Non-fullscreen windows always pass `SWP_NOACTIVATE`.
    assert_eq!(
        fullscreen_swp_activate_flag(base_flags(true) | WindowFlags::MARKER_ACTIVATE),
        SWP_NOACTIVATE,
    );

    // Initial fullscreen creation only force-activates when both visible and active.
    assert!(should_activate_initial_fullscreen(true, true));
    assert!(!should_activate_initial_fullscreen(true, false));
    assert!(!should_activate_initial_fullscreen(false, true));
    assert!(!should_activate_initial_fullscreen(false, false));

    // `plan_apply_diff_show` also treats `NO_ACTIVATE` as non-activating even when `MARKER_ACTIVATE` is set.
    let hidden_active_no_act = (base_flags(true) - WindowFlags::VISIBLE)
        | WindowFlags::MARKER_ACTIVATE
        | WindowFlags::NO_ACTIVATE;
    let vis_active_no_act = hidden_active_no_act | WindowFlags::VISIBLE;
    assert_eq!(
        plan_apply_diff_show(
            hidden_active_no_act,
            vis_active_no_act,
            hidden_active_no_act ^ vis_active_no_act,
        ),
        ApplyDiffShowPlan {
            show_before_z_order: Some(SW_SHOWNOACTIVATE),
            maximize: MaximizeAction::None,
            hide: false,
        },
    );
}

#[test]
fn fullscreen_restore_placement_never_unhides_or_activates_inactive_windows() {
    let make_placement = |show_cmd: i32| WINDOWPLACEMENT {
        showCmd: show_cmd as u32,
        ..Default::default()
    };

    let hidden = base_flags(true) - WindowFlags::VISIBLE;
    let hidden_active = hidden | WindowFlags::MARKER_ACTIVATE;
    let active_vis = base_flags(true) | WindowFlags::MARKER_ACTIVATE;
    let inactive_vis = base_flags(true);
    let no_activate_vis = active_vis | WindowFlags::NO_ACTIVATE;

    // Hidden windows stay hidden (`SW_HIDE`) regardless of saved `showCmd` or `MARKER_ACTIVATE`.
    for flags in [hidden, hidden_active] {
        for saved_cmd in [SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SW_SHOWMINIMIZED] {
            let (planned, guard) =
                plan_fullscreen_restore_placement(make_placement(saved_cmd), flags);
            assert_eq!(planned.showCmd, SW_HIDE as u32);
            assert!(!guard);
        }
    }

    // Active visible windows preserve saved placement without an extra no-activate guard.
    for saved_cmd in [SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SW_SHOWMINIMIZED] {
        let (planned, guard) =
            plan_fullscreen_restore_placement(make_placement(saved_cmd), active_vis);
        assert_eq!(planned.showCmd, saved_cmd as u32);
        assert!(!guard);
    }

    // Inactive (`!MARKER_ACTIVATE`) and `NO_ACTIVATE` visible windows avoid activating commands.
    for flags in [inactive_vis, no_activate_vis] {
        let (max_p, max_guard) =
            plan_fullscreen_restore_placement(make_placement(SW_SHOWMAXIMIZED), flags);
        assert_eq!(max_p.showCmd, SW_SHOWMAXIMIZED as u32);
        assert!(max_guard);

        for normal_cmd in [SW_SHOWNORMAL, SW_RESTORE, SW_SHOW] {
            let (p, guard) = plan_fullscreen_restore_placement(make_placement(normal_cmd), flags);
            assert_eq!(p.showCmd, SW_SHOWNOACTIVATE as u32);
            assert!(!guard);
        }

        for min_cmd in [SW_SHOWMINIMIZED, SW_MINIMIZE] {
            let (p, guard) = plan_fullscreen_restore_placement(make_placement(min_cmd), flags);
            assert_eq!(p.showCmd, SW_SHOWMINNOACTIVE as u32);
            assert!(!guard);
        }

        for passive_cmd in [SW_HIDE, SW_SHOWNA, SW_SHOWNOACTIVATE, SW_SHOWMINNOACTIVE] {
            let (p, guard) = plan_fullscreen_restore_placement(make_placement(passive_cmd), flags);
            assert_eq!(p.showCmd, passive_cmd as u32);
            assert!(!guard);
        }
    }
}

#[test]
fn live_hwnd_inactive_fullscreen_enter_style_diff_and_restore_preserve_active_window() {
    use std::ptr;

    use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowPlacement, IsWindowVisible, IsZoomed,
        WS_EX_APPWINDOW,
    };

    struct TestHwnd(rune_win32::Win32::Foundation::HWND);
    impl TestHwnd {
        fn new() -> Self {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            // SAFETY: creates a top-level test HWND owned by this thread; destroyed in `Drop`.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_APPWINDOW,
                    class.as_ptr(),
                    ptr::null(),
                    WS_OVERLAPPEDWINDOW,
                    80,
                    80,
                    320,
                    220,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            Self(hwnd)
        }
    }
    impl Drop for TestHwnd {
        fn drop(&mut self) {
            // SAFETY: destroys the test HWND owned by this thread.
            super::ignore(unsafe { DestroyWindow(self.0) });
        }
    }

    let anchor = TestHwnd::new();
    // SAFETY: shows and attempts to activate the anchor window on this thread.
    unsafe {
        super::ignore(rune_win32::Win32::UI::WindowsAndMessaging::ShowWindow(
            anchor.0, SW_SHOW,
        ));
        super::ignore(SetActiveWindow(anchor.0));
    }
    // SAFETY: read-only query of the thread's active window.
    let active_before = unsafe { GetActiveWindow() };

    // 1. Inactive visible window enters borderless fullscreen without taking focus.
    let target = TestHwnd::new();
    // SAFETY: shows `target` without activation, mirroring `set_visible(true)` with `!MARKER_ACTIVATE`.
    unsafe {
        super::ignore(rune_win32::Win32::UI::WindowsAndMessaging::ShowWindow(
            target.0,
            SW_SHOWNOACTIVATE,
        ));
    }
    let old_flags = base_flags(true);
    let fs_flags = old_flags | WindowFlags::MARKER_BORDERLESS_FULLSCREEN;
    let fs_rect = RECT {
        left: 0,
        top: 0,
        right: 640,
        bottom: 480,
    };
    apply_fullscreen_diff(
        old_flags,
        target.0,
        fs_flags,
        FullscreenBounds::Rect(fs_rect),
    );
    // SAFETY: read-only Win32 queries on live HWNDs owned by this thread.
    unsafe {
        assert_ne!(IsWindowVisible(target.0), 0);
        assert_eq!(
            GetActiveWindow(),
            active_before,
            "inactive fullscreen enter must not steal focus"
        );
        assert_ne!(GetActiveWindow(), target.0);
    }

    // 2. Style change via `apply_diff` while inactive and fullscreen also preserves focus.
    let styled_fs = fs_flags | WindowFlags::NO_ACTIVATE;
    fs_flags.apply_diff(target.0, styled_fs);
    // SAFETY: read-only Win32 query on live HWNDs owned by this thread.
    unsafe {
        assert_eq!(
            GetActiveWindow(),
            active_before,
            "style diff on inactive fullscreen must not steal focus"
        );
        assert_ne!(GetActiveWindow(), target.0);
    }

    // 3. Restoring a saved maximized placement from inactive fullscreen preserves focus too.
    let mut saved_placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: reads current placement of `target` owned by this thread.
    let got_placement = unsafe { GetWindowPlacement(target.0, &mut saved_placement) };
    assert_ne!(got_placement, 0);
    saved_placement.showCmd = SW_SHOWMAXIMIZED as u32;
    let restored_flags = base_flags(true) | WindowFlags::MAXIMIZED;
    apply_fullscreen_diff(
        styled_fs,
        target.0,
        restored_flags,
        FullscreenBounds::Restore(SavedWindow {
            placement: saved_placement,
            rect: saved_placement.rcNormalPosition,
        }),
    );
    // SAFETY: read-only Win32 queries on live HWNDs owned by this thread.
    unsafe {
        assert_ne!(
            IsZoomed(target.0),
            0,
            "restoring maximized placement must zoom target"
        );
        assert_eq!(
            GetActiveWindow(),
            active_before,
            "inactive maximized fullscreen exit must not steal focus"
        );
        assert_ne!(GetActiveWindow(), target.0);
    }
}

#[test]
fn fullscreen_rejects_os_drag_and_cancels_pending_caption_drag() {
    use crate::window::{Theme, WindowAttributes};
    use super::os_drag::begin_os_drag;
    use super::state::{PendingOsDrag, WindowState};

    let mut state = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    state.mouse.left_down_position = Some((50, 20));
    state.mouse.left_move_position = Some((50, 20));

    // Arm a deferred caption drag before entering fullscreen; entering fullscreen cancels it on move.
    assert!(!begin_os_drag(&mut state, true, true, (4, 4)));
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) }));
    state.fullscreen = Some(Fullscreen::Borderless(None));
    assert!(state.is_fullscreen());
    assert!(!state.advance_pending_drag((80, 60), true));
    assert_eq!(state.pending_drag, None);
    assert!(!state.dragging);

    // Both caption and resize drags (including inside WM_POINTERDOWN) are rejected while fullscreen.
    state.active_pointer_down = Some((7, (50, 20)));
    assert!(!begin_os_drag(&mut state, true, true, (4, 4)));
    assert!(!begin_os_drag(&mut state, false, true, (0, 0)));
    assert_eq!(state.promoted_drag_pointer, None);
    assert_eq!(state.pending_drag, None);
    assert!(!state.dragging);
    state.active_pointer_down = None;

    // Style marker flags alone also block OS drags while a fullscreen transition is in flight.
    state.fullscreen = None;
    for marker in [WindowFlags::MARKER_BORDERLESS_FULLSCREEN, WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN] {
        state.set_window_flags_in_place(|f| f.insert(marker));
        assert!(state.is_fullscreen());
        assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
        assert!(!begin_os_drag(&mut state, false, false, (0, 0)));
        assert!(!state.dragging);
        state.set_window_flags_in_place(|f| f.remove(marker));
    }

    // Leaving fullscreen restores normal OS drag initiation.
    assert!(!state.is_fullscreen());
    assert!(begin_os_drag(&mut state, false, false, (0, 0)));
    assert!(state.dragging);
}
