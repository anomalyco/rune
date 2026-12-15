//! Keyboard and pointer access to the native window menu.

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use winit::platform::windows::WindowExtWindows;

use crate::platform::win32;
use crate::runtime::WindowMenu;

/// Whether the window has a window menu (`WS_SYSMENU`) for Alt+Space to open.
pub(crate) fn has_window_menu(window: &winit::window::Window) -> bool {
    // SAFETY: reads the style of a live window.
    win32::hwnd(window).is_some_and(|hwnd| unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_SYSMENU != 0)
}

/// Opens the window menu and carries out what the user picks: at `at` (the click), as a right-click
/// on a native title bar does, or from the keyboard, as Alt+Space does. Both are posted, so the
/// menu's modal loop runs from the message loop rather than inside the event loop's handler,
/// where neither a quit (`crate::quit`) nor the windows' timers could run until it closed.
pub(crate) fn window_menu(window: &winit::window::Window, menu: WindowMenu, at: Option<(i32, i32)>) {
    let Some(hwnd) = win32::hwnd(window) else { return };
    if menu == WindowMenu::Keyboard {
        // SAFETY: posts to a live window this thread owns.
        unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, SC_KEYMENU as WPARAM, LPARAM::from(b' ')); }
        return;
    }
    // Where the click was, in desktop pixels; the pointer may have moved since.
    let Some((x, y)) = at.or_else(win32::pointer_position) else { return };
    let raw = hwnd as isize;
    let _ = window.post_win32_deferred_action(Box::new(move |live| {
        if live {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                track_window_menu(raw as HWND, x, y)
            }))
            .ok();
        }
    }));
}

/// The top right corner of `hwnd`'s client area, in desktop pixels.
pub(super) fn client_top_right(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain queries on a live window this thread owns.
    unsafe {
        if GetClientRect(hwnd, &mut r) == 0 { return None; }
        let mut p = POINT { x: r.right, y: r.top };
        (ClientToScreen(hwnd, &mut p) != 0).then_some((p.x, p.y))
    }
}

/// Shows the window menu at screen point (`x`, `y`) until it closes, and carries out the pick.
pub(super) fn track_window_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(_modal) = crate::popup_menu::enter_menu_loop() else { return };
    // SAFETY: `IsWindow` safely validates whether `hwnd` still refers to a live window.
    if unsafe { IsWindow(hwnd) == 0 } { return; }
    let _turns = crate::popup_menu::turns(hwnd);
    // SAFETY: Win32 calls on a live window this thread owns and its own system menu.
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if menu.is_null() { return; }
        let zoomed = IsZoomed(hwnd) != 0;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let enable = |item: u32, on: bool| { EnableMenuItem(menu, item, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED }); };
        enable(SC_RESTORE, zoomed);
        enable(SC_MOVE, !zoomed);
        enable(SC_SIZE, !zoomed && style & WS_THICKFRAME != 0);
        enable(SC_MINIMIZE, style & WS_MINIMIZEBOX != 0);
        enable(SC_MAXIMIZE, !zoomed && style & WS_MAXIMIZEBOX != 0);
        enable(SC_CLOSE, true);
        SetMenuDefaultItem(menu, SC_CLOSE, 0);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | crate::popup_menu::layout(), x, y, 0, hwnd, std::ptr::null());
        if picked != 0 && IsWindow(hwnd) != 0 { PostMessageW(hwnd, WM_SYSCOMMAND, picked as WPARAM, 0); }
    }
}
