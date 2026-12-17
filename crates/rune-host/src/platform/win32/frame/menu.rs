//! Keyboard and pointer access to the native window menu.

#[cfg(feature = "desktop-shell")]
use std::cell::{Cell, RefCell};
#[cfg(feature = "desktop-shell")]
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::ClientToScreen;
use rune_win32::Win32::UI::WindowsAndMessaging::*;
use winit::platform::windows::WindowExtWindows;

use crate::platform::win32;
#[cfg(feature = "desktop-shell")]
use crate::runtime::Waker;
use crate::runtime::WindowMenu;

#[cfg(feature = "desktop-shell")]
static NEXT_TIMER: AtomicUsize = AtomicUsize::new(0x5255_4e50);
#[cfg(feature = "desktop-shell")]
const TURN_MS: u32 = 16;

#[cfg(feature = "desktop-shell")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ModalPhase {
    #[default]
    Idle,
    Active,
}

#[cfg(feature = "desktop-shell")]
thread_local! {
    static TURN: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static IN_TURN: Cell<ModalPhase> = const { Cell::new(ModalPhase::Idle) };
    static IN_MENU: Cell<ModalPhase> = const { Cell::new(ModalPhase::Idle) };
}

/// Guard preventing re-entrant Win32 modal menu loops (`TrackPopupMenu` / `TrackPopupMenuEx`) on
/// the same thread.
#[doc(hidden)] pub struct MenuLoopGuard;

#[cfg(feature = "desktop-shell")]
impl Drop for MenuLoopGuard {
    fn drop(&mut self) {
        IN_MENU.with(|phase| phase.set(ModalPhase::Idle));
    }
}

/// Enters a Win32 modal menu loop on this thread, returning `None` if one is already active.
#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub fn enter_menu_loop() -> Option<MenuLoopGuard> {
    IN_MENU.with(|phase| {
        if phase.get() != ModalPhase::Idle {
            return None;
        }
        phase.set(ModalPhase::Active);
        Some(MenuLoopGuard)
    })
}

#[cfg(not(feature = "desktop-shell"))]
#[inline(always)]
fn enter_menu_loop() -> Option<MenuLoopGuard> {
    Some(MenuLoopGuard)
}

#[cfg(feature = "desktop-shell")]
struct TurnGuard;

#[cfg(feature = "desktop-shell")]
impl Drop for TurnGuard {
    fn drop(&mut self) {
        IN_TURN.with(|phase| phase.set(ModalPhase::Idle));
    }
}

/// Installs this thread's modal-turn waker (forwarded by `popup_menu::win32::start`).
#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub fn set_turn_waker(turn: Waker) {
    TURN.with(|t| *t.borrow_mut() = Some(turn));
}

#[cfg(feature = "desktop-shell")]
#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe extern "system" fn turn(_: HWND, _: u32, _: usize, _: u32) {
    let entered = IN_TURN.with(|phase| {
        if phase.get() != ModalPhase::Idle {
            return false;
        }
        phase.set(ModalPhase::Active);
        true
    });
    if !entered {
        return;
    }
    let _guard = TurnGuard;
    // Clone before invoking so the `RefCell` borrow is released before user code runs.
    let waker = TURN
        .with(|t| t.borrow().clone())
        .or_else(crate::overlay::runtime_hooks::shell_presenters::pending_popup_turn);
    if let Some(waker) = waker {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
    }
}

/// Asks for the event loop's idle turn about once a frame while a modal loop over `hwnd` runs
/// (a menu's), until it drops.
#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub struct Turns {
    hwnd: HWND,
    #[doc(hidden)] pub id: usize,
    armed: bool,
}

#[cfg(not(feature = "desktop-shell"))]
#[doc(hidden)] pub struct Turns;

#[cfg(feature = "desktop-shell")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn turns(hwnd: HWND) -> Turns {
    let id = NEXT_TIMER.fetch_add(1, Ordering::Relaxed);
    // SAFETY: a timer on this thread's live window, killed when the guard drops.
    let armed = unsafe { IsWindow(hwnd) != 0 && SetTimer(hwnd, id, TURN_MS, Some(turn)) != 0 };
    Turns { hwnd, id, armed }
}

#[cfg(not(feature = "desktop-shell"))]
#[inline(always)]
fn turns(_: HWND) -> Turns {
    Turns
}

#[cfg(feature = "desktop-shell")]
impl Drop for Turns {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `IsWindow` safely validates `self.hwnd` on this thread before killing the timer.
        if self.armed && unsafe { IsWindow(self.hwnd) != 0 } {
            // SAFETY: `self.hwnd` was just confirmed live and `self.id` is the timer `turns` armed on it.
            unsafe { KillTimer(self.hwnd, self.id) };
        }
    }
}

/// How a menu lays out in the app's language ([`crate::labels::set_direction`]): from its left
/// edge, or right to left from its right edge, mirrored, as a right-to-left Windows lays out its
/// menus.
#[cfg(feature = "desktop-shell")]
#[doc(hidden)] pub fn layout() -> TRACK_POPUP_MENU_FLAGS {
    if crate::labels::rtl() { TPM_LAYOUTRTL | TPM_RIGHTALIGN } else { TPM_LEFTALIGN }
}

#[cfg(not(feature = "desktop-shell"))]
#[inline(always)]
fn layout() -> TRACK_POPUP_MENU_FLAGS {
    0
}

/// Whether the window has a window menu (`WS_SYSMENU`) for Alt+Space to open.
#[doc(hidden)] pub fn has_window_menu(window: &winit::window::Window) -> bool {
    // SAFETY: reads the style of a live window.
    win32::hwnd(window).is_some_and(|hwnd| unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_SYSMENU != 0)
}

/// Opens the window menu and carries out what the user picks: at `at` (the click), as a right-click
/// on a native title bar does, or from the keyboard, as Alt+Space does. Both are posted, so the
/// menu's modal loop runs from the message loop rather than inside the event loop's handler,
/// where neither a quit (`crate::quit`) nor the windows' timers could run until it closed.
#[doc(hidden)] pub fn window_menu(window: &winit::window::Window, menu: WindowMenu, at: Option<(i32, i32)>) {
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
#[doc(hidden)] pub fn client_top_right(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain queries on a live window this thread owns.
    unsafe {
        if GetClientRect(hwnd, &mut r) == 0 { return None; }
        let mut p = POINT { x: r.right, y: r.top };
        (ClientToScreen(hwnd, &mut p) != 0).then_some((p.x, p.y))
    }
}

/// Shows the window menu at screen point (`x`, `y`) until it closes, and carries out the pick.
#[doc(hidden)] pub fn track_window_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(_modal) = enter_menu_loop() else { return };
    // SAFETY: `IsWindow` safely validates whether `hwnd` still refers to a live window.
    if unsafe { IsWindow(hwnd) == 0 } { return; }
    let _turns = turns(hwnd);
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
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | layout(), x, y, 0, hwnd, std::ptr::null());
        if picked != 0 && IsWindow(hwnd) != 0 { PostMessageW(hwnd, WM_SYSCOMMAND, picked as WPARAM, 0); }
    }
}
