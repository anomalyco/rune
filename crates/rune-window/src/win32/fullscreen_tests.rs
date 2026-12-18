//! Unit tests for Win32 fullscreen style stripping/restoration and post-uncloak taskbar resync.

use rune_win32::Win32::Foundation::RECT;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    WS_CAPTION, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_WINDOWEDGE,
    WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_SIZEBOX, WS_VISIBLE,
};

use crate::platform::windows::sync_hwnd_fullscreen_taskbar;
use crate::window::Fullscreen;

use super::fullscreen::{
    TaskbarFullscreenSync, apply_fullscreen_flag_transition, fullscreen_diff_styles,
    placement_was_maximized, plan_taskbar_fullscreen_sync,
};
use super::state::{FullscreenBounds, SavedWindow, WindowFlags};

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
