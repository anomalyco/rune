//! Headless-safe Windows smoke tests verifying real Win32 popup `HWND` styles, zero focus/activation
//! steal (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, `WM_MOUSEACTIVATE == MA_NOACTIVATE`), DPI &
//! monitor work-area queries, parent subclass lifecycle forwarding, and clean `HWND` teardown.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW, HTCLIENT,
    HTTRANSPARENT, IsWindow, IsWindowVisible, MA_NOACTIVATE, SendMessageW, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::popup::PopupId;

use super::geometry::{PhysicalRect, dpi_to_scale};
use super::input::{PopupWindowData, Win32EventInbox};
use super::machine::{
    EX_WS_EX_NOACTIVATE, EX_WS_EX_NOREDIRECTIONBITMAP, EX_WS_EX_TOOLWINDOW, EX_WS_EX_TOPMOST,
    EX_WS_EX_TRANSPARENT, STYLE_WS_CLIPCHILDREN, STYLE_WS_CLIPSIBLINGS, STYLE_WS_POPUP,
    resolve_popup_window_chrome,
};
use super::window::{
    ParentSubclassGuard, create_popup_hwnd, destroy_popup_hwnd, hide_popup_hwnd,
    is_hwnd_on_current_thread, move_resize_popup_hwnd, query_monitor_work_area, query_window_dpi,
    reveal_popup_hwnd,
};

#[test]
fn style_constants_match_windows_sys_definitions() {
    assert_eq!(STYLE_WS_POPUP, WS_POPUP);
    assert_eq!(STYLE_WS_CLIPSIBLINGS, WS_CLIPSIBLINGS);
    assert_eq!(STYLE_WS_CLIPCHILDREN, WS_CLIPCHILDREN);
    assert_eq!(EX_WS_EX_TOPMOST, WS_EX_TOPMOST);
    assert_eq!(EX_WS_EX_TRANSPARENT, WS_EX_TRANSPARENT);
    assert_eq!(EX_WS_EX_TOOLWINDOW, WS_EX_TOOLWINDOW);
    assert_eq!(EX_WS_EX_NOACTIVATE, WS_EX_NOACTIVATE);
    assert_eq!(EX_WS_EX_NOREDIRECTIONBITMAP, WS_EX_NOREDIRECTIONBITMAP);
}

#[test]
fn native_popup_hwnd_creates_non_activating_and_tears_down_cleanly() {
    let inbox = Win32EventInbox::new();
    let data = PopupWindowData::new(PopupId::from_raw(42), false, 1.0, inbox.clone());
    let chrome = resolve_popup_window_chrome(Some(22621), true, false, false);
    let rect = PhysicalRect::new(64, 64, 180, 120);

    let hwnd: HWND =
        create_popup_hwnd(std::ptr::null_mut(), rect, chrome, data.clone()).expect("popup HWND");
    // SAFETY: read-only Win32 queries and cleanup on the HWND created on this test thread.
    unsafe {
        assert_ne!(IsWindow(hwnd), 0, "popup HWND must be live");
        assert!(is_hwnd_on_current_thread(hwnd));
        assert_eq!(
            IsWindowVisible(hwnd),
            0,
            "popup HWND must start hidden until first GPU frame presents"
        );

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        assert_ne!(style & WS_POPUP, 0, "must carry WS_POPUP");
        assert_ne!(
            ex_style & WS_EX_NOACTIVATE,
            0,
            "must carry WS_EX_NOACTIVATE"
        );
        assert_ne!(
            ex_style & WS_EX_TOOLWINDOW,
            0,
            "must carry WS_EX_TOOLWINDOW"
        );
        assert_ne!(
            ex_style & WS_EX_NOREDIRECTIONBITMAP,
            0,
            "DirectComposition popup must carry WS_EX_NOREDIRECTIONBITMAP"
        );

        // Clicking a popup must return MA_NOACTIVATE (zero activation steal).
        let activate_reply = SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0);
        assert_eq!(
            activate_reply, MA_NOACTIVATE as isize,
            "WM_MOUSEACTIVATE must return MA_NOACTIVATE"
        );

        // DPI and monitor work area queries succeed on a live HWND.
        let dpi = query_window_dpi(hwnd);
        let scale = dpi_to_scale(dpi, 1.0);
        assert!(scale.is_finite() && scale >= 0.5 && scale <= 8.0);
        if let Some(work) = query_monitor_work_area(hwnd, (64, 64)) {
            assert!(work.is_non_empty(), "monitor work area should be non-empty");
        }

        // Revealing via SW_SHOWNOACTIVATE must never steal foreground activation.
        let fg_before = GetForegroundWindow();
        reveal_popup_hwnd(hwnd);
        assert_ne!(IsWindowVisible(hwnd), 0);
        let fg_after = GetForegroundWindow();
        assert_ne!(
            fg_after, hwnd,
            "SW_SHOWNOACTIVATE must never make the popup the foreground window (before={fg_before:?})"
        );

        move_resize_popup_hwnd(hwnd, PhysicalRect::new(80, 96, 200, 140));
        hide_popup_hwnd(hwnd);
        assert_eq!(IsWindowVisible(hwnd), 0);

        data.mark_closing();
        destroy_popup_hwnd(hwnd);
        assert_eq!(IsWindow(hwnd), 0, "DestroyWindow must destroy popup HWND");
    }
}

#[test]
fn owned_popup_hwnd_records_parent_owner_relationship() {
    let inbox = Win32EventInbox::new();
    let parent_data = PopupWindowData::new(PopupId::from_raw(1), false, 1.0, inbox.clone());
    let child_data = PopupWindowData::new(PopupId::from_raw(2), false, 1.0, inbox);
    let chrome = resolve_popup_window_chrome(Some(22621), false, false, false);

    let owner = create_popup_hwnd(
        std::ptr::null_mut(),
        PhysicalRect::new(40, 40, 160, 120),
        chrome,
        parent_data.clone(),
    )
    .expect("owner HWND");
    let child = create_popup_hwnd(
        owner,
        PhysicalRect::new(204, 40, 140, 100),
        chrome,
        child_data.clone(),
    )
    .expect("child HWND");

    // SAFETY: read-only `GetWindow(GW_OWNER)` query and ordered child-before-owner cleanup.
    unsafe {
        assert_eq!(
            GetWindow(child, GW_OWNER),
            owner,
            "owned popup must preserve GW_OWNER chain for z-order above parent"
        );
        child_data.mark_closing();
        destroy_popup_hwnd(child);
        parent_data.mark_closing();
        destroy_popup_hwnd(owner);
        assert_eq!(IsWindow(child), 0);
        assert_eq!(IsWindow(owner), 0);
    }
}

#[test]
fn parent_subclass_guard_uses_unique_ids_and_handles_destroy_before_drop() {
    let inbox_a = Win32EventInbox::new();
    let inbox_b = Win32EventInbox::new();
    let data = PopupWindowData::new(PopupId::from_raw(99), false, 1.0, inbox_a.clone());
    let chrome = resolve_popup_window_chrome(Some(22621), false, false, false);
    let hwnd = create_popup_hwnd(
        std::ptr::null_mut(),
        PhysicalRect::new(20, 20, 120, 80),
        chrome,
        data.clone(),
    )
    .expect("host HWND");

    let guard_a = ParentSubclassGuard::install(hwnd, inbox_a).expect("guard A");
    let guard_b = ParentSubclassGuard::install(hwnd, inbox_b).expect("guard B");
    assert_ne!(
        guard_a.subclass_id(),
        guard_b.subclass_id(),
        "concurrent guards on one HWND must have distinct subclass IDs"
    );
    assert!(guard_a.is_installed());
    assert!(guard_b.is_installed());

    // Destroy the HWND *before* dropping either guard: WM_NCDESTROY must clear `installed` on both
    // guards so their Drop impls never touch a destroyed/recycled HWND or double-free Rc.
    data.mark_closing();
    destroy_popup_hwnd(hwnd);
    assert!(data.is_destroyed());
    assert!(!guard_a.is_installed());
    assert!(!guard_b.is_installed());
    drop(guard_a);
    drop(guard_b);
}

#[test]
fn passive_popup_hwnd_returns_httransparent_and_interactive_returns_htclient() {
    let inbox = Win32EventInbox::new();
    let rect = PhysicalRect::new(64, 64, 180, 120);
    let inside_lparam =
        ((((rect.y + 16) as u32 & 0xFFFF) << 16) | ((rect.x + 16) as u32 & 0xFFFF)) as isize;

    let passive_data = PopupWindowData::new(PopupId::from_raw(70), true, 1.0, inbox.clone());
    let passive_chrome = resolve_popup_window_chrome(Some(22621), true, false, true);
    let passive_hwnd = create_popup_hwnd(
        std::ptr::null_mut(),
        rect,
        passive_chrome,
        passive_data.clone(),
    )
    .expect("passive popup HWND");

    let interactive_data = PopupWindowData::new(PopupId::from_raw(71), false, 1.0, inbox);
    let interactive_chrome = resolve_popup_window_chrome(Some(22621), true, false, false);
    let interactive_hwnd = create_popup_hwnd(
        std::ptr::null_mut(),
        rect,
        interactive_chrome,
        interactive_data.clone(),
    )
    .expect("interactive popup HWND");

    // SAFETY: read-only style queries, synchronous WM_NCHITTEST dispatch, and cleanup on HWNDs
    // created on this test thread.
    unsafe {
        let passive_ex = GetWindowLongPtrW(passive_hwnd, GWL_EXSTYLE) as u32;
        assert_ne!(
            passive_ex & WS_EX_TRANSPARENT,
            0,
            "passive popup HWND must carry WS_EX_TRANSPARENT"
        );
        assert_eq!(
            SendMessageW(passive_hwnd, WM_NCHITTEST, 0, inside_lparam),
            HTTRANSPARENT as isize,
            "passive popup WM_NCHITTEST must return HTTRANSPARENT (-1) for click-through"
        );

        let interactive_ex = GetWindowLongPtrW(interactive_hwnd, GWL_EXSTYLE) as u32;
        assert_eq!(
            interactive_ex & WS_EX_TRANSPARENT,
            0,
            "interactive popup HWND must not carry WS_EX_TRANSPARENT"
        );
        assert_eq!(
            SendMessageW(interactive_hwnd, WM_NCHITTEST, 0, inside_lparam),
            HTCLIENT as isize,
            "interactive popup WM_NCHITTEST inside rect must return HTCLIENT"
        );

        passive_data.mark_closing();
        destroy_popup_hwnd(passive_hwnd);
        interactive_data.mark_closing();
        destroy_popup_hwnd(interactive_hwnd);
        assert_eq!(IsWindow(passive_hwnd), 0);
        assert_eq!(IsWindow(interactive_hwnd), 0);
    }
}
