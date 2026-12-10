//! Keyboard and pointer access to the native window menu.

use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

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
    let id = NEXT_MENU.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Screen points fit 16 bits each, as in every mouse message's.
    let point = ((y as u16 as u32) << 16 | x as u16 as u32) as usize;
    // SAFETY: Win32 calls on a live window this thread owns; the subclass keeps no pointer.
    unsafe {
        if SetWindowSubclass(hwnd, Some(menu_procedure), id, point) == 0 { return; }
        if PostMessageW(hwnd, menu_message(), id, 0) == 0 {
            RemoveWindowSubclass(hwnd, Some(menu_procedure), id);
        }
    }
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

/// Each posted window menu's subclass id, named in its message.
static NEXT_MENU: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn menu_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is NUL-terminated.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(windows_sys::core::w!("Rune::WindowMenu")) })
}

unsafe extern "system" fn menu_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, point: usize) -> LRESULT {
    if (message == menu_message() && w == id) || message == WM_NCDESTROY {
        // SAFETY: removes this subclass, on the window it was set on.
        unsafe { RemoveWindowSubclass(hwnd, Some(menu_procedure), id) };
        if message != WM_NCDESTROY {
            let (x, y) = ((point & 0xffff) as u16 as i16 as i32, (point >> 16 & 0xffff) as u16 as i16 as i32);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| track_window_menu(hwnd, x, y))).ok();
            return 0;
        }
    }
    // SAFETY: passes every other message on.
    unsafe { DefSubclassProc(hwnd, message, w, l) }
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
