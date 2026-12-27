//! Win32 pop-up menus. `TrackPopupMenuEx` runs its own modal loop until the menu closes. Run
//! inside a winit handler, that loop would hold every Rune frame: winit buffers the events it
//! dispatches while its handler is busy. So the menu opens from a message posted to the window,
//! which winit's loop dispatches after the handler returns. While the menu tracks, its loop
//! hands the window's paints and wakes to winit as usual, so Rune keeps drawing. winit's own
//! idle turn (`AboutToWait`, resting timers) runs only between its message loops, so a timer
//! asks for that turn while the menu tracks (`start`).
//!
//! The menu drops down below an element anchor and opens with its top-left corner at a point,
//! as Windows menus do. A plain Win32 menu can't put an item under the pointer or take a
//! minimum width, so `Show::positioned` and `Show::min_width` don't apply. Keyboard navigation
//! (arrows, Enter, Esc, first letters, submenus), screen-edge flipping and dismissal by a click
//! outside are the system's. Menus are light or dark as the window's content is (`scheme`).

#![allow(unsafe_code)]

use std::{rc::Rc, sync::Arc};

use rune_win32::Win32::Foundation::{HWND, POINT, RECT};
use rune_win32::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, EndMenu, GetClientRect, GetCursorPos, GetForegroundWindow,
    IsWindow, IsWindowVisible, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW,
    SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS, TrackPopupMenuEx,
    WM_NULL, WindowFromPoint,
};
use winit::platform::windows::WindowExtWindows;
use winit::window::Window;

use super::{PopupEntry, PopupMenu, Session, Show};
use crate::native_menu::win32::escape_title;
use crate::runtime::Waker;
#[doc(hidden)] pub use crate::native_menu::win32::{OwnedMenu, format_item_label_with_access_key, format_item_label_with_hint, format_title_with_access_key, wide};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::platform::win32::frame::menu::turn;
use crate::platform::win32::frame::menu::{enter_menu_loop, set_turn_waker};
#[doc(hidden)] pub use crate::platform::win32::frame::menu::{Turns, layout, turns};

#[doc(hidden)] pub const SUPPORTED: bool = true;

/// The menu's owner while `TrackPopupMenuEx` runs, so `EndMenu` (which ends whatever menu this
/// thread tracks) only ends this one.
#[doc(hidden)] pub type Tracking = HWND;

/// A menu handed over and waiting for its posted message.
#[doc(hidden)] pub struct Pending { #[doc(hidden)] pub show: Show, #[doc(hidden)] pub dark: bool, #[doc(hidden)] pub session: Rc<Session>, #[doc(hidden)] pub wake: Option<Waker> }

/// Posts `show` to `window`, to open once the current winit handler returns. The answer lands
/// in `session` and `wake` brings the host to read it. False when the window has no Win32
/// handle. A session cancelled before then never opens; one whose window was hidden by then
/// answers `None`.
#[doc(hidden)] pub fn show(window: &Arc<Window>, show: Show, dark: bool, session: Rc<Session>, wake: Option<Waker>) -> bool {
    let Some(hwnd) = crate::platform::win32::hwnd(window) else { return false };
    let raw = hwnd as isize;
    let pending = Pending { show, dark, session, wake };
    window.post_win32_deferred_action(Box::new(move |opens| {
        let mut pointer = None;
        let picked = if opens {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                track(raw as HWND, &pending, &mut pointer)
            }))
        } else {
            Ok(None)
        };
        let picked = picked.unwrap_or_else(|_| {
            eprintln!("rune: pop-up menu panicked");
            None
        });
        if pending.session.resolve(picked, pointer)
            && let Some(wake) = &pending.wake
        {
            wake();
        }
    }))
}

/// Stops the menu tracking on this thread. Its `TrackPopupMenuEx` returns once the handler that
/// asked returns.
#[doc(hidden)] pub fn stop(_: Tracking) {
    // SAFETY: ends this thread's active menu, which is this session's.
    unsafe { EndMenu() };
}

/// The event loop starts on this thread: menus follow the system's app mode until a window
/// says what it draws, and ask for `turn` while they track.
#[doc(hidden)] pub fn start(turn: Waker) {
    crate::platform::win32::dark_mode::follow_system();
    set_turn_waker(turn);
}

/// Shows the menu over `hwnd` until it closes. The picked item's id, or `None` when it was
/// dismissed, cancelled or couldn't open. Leaves where the pointer is in `pointer`.
#[doc(hidden)] pub fn track(hwnd: HWND, pending: &Pending, pointer: &mut Option<(f32, f32)>) -> Option<String> {
    let _modal = enter_menu_loop()?;
    if !pending.session.begin() { return None; }
    // SAFETY: Win32 calls on this thread's live window. The menu is built, tracked and
    // destroyed here.
    unsafe {
        // A close or hide in the same turn as the request, after the host handed it over.
        if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 { return None; }
        let _menu_theme = crate::platform::win32::dark_mode::scoped_popup_menus(pending.dark);
        let mut ids = Vec::new();
        let menu = build(&pending.show.menu, &mut ids)?;
        let (x, y, params) = placement(hwnd, &pending.show);
        // A menu closes on a click elsewhere, and gets the keyboard, only while its owner is
        // the foreground window. An overlay takes the foreground for its menu, and hands it back
        // after (`hands_back`).
        let previous = GetForegroundWindow();
        if previous != hwnd { SetForegroundWindow(hwnd); }
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_TOPALIGN | layout()
            | if params.is_some() { TPM_VERTICAL } else { 0 };
        let params_ptr = params.as_ref().map_or(std::ptr::null(), |p| p as *const TPMPARAMS);
        let turns = turns(hwnd);
        pending.session.tracking(Some(hwnd));
        let command = TrackPopupMenuEx(menu.0, flags, x, y, hwnd, params_ptr);
        pending.session.tracking(None);
        drop(turns);
        if IsWindow(hwnd) != 0 {
            // The menu's loop lets go of the foreground state once the owner gets a message.
            PostMessageW(hwnd, WM_NULL, 0, 0);
            if hands_back(crate::platform::win32::is_overlay(hwnd), previous, hwnd, GetForegroundWindow()) {
                SetForegroundWindow(previous);
            }
            // winit sends no pointer move until the pointer leaves the pixel it's on.
            *pointer = client_pointer(hwnd);
        }
        usize::try_from(command).ok()?.checked_sub(1).and_then(|i| ids.get(i)).cloned()
    }
}

/// Whether the menu's `owner` gives the foreground back to `previous` once the menu closes: an
/// overlay, whatever its `KeyPolicy`, that took the foreground only for the menu and still has
/// it. One that had the foreground before (an `OnDemand` overlay the user clicked) keeps it.
#[doc(hidden)] pub fn hands_back(overlay: bool, previous: HWND, owner: HWND, foreground: HWND) -> bool {
    overlay && !previous.is_null() && previous != owner && foreground == owner
}

/// Where the pointer is over `hwnd`'s content, in points, unless another window covers it.
#[doc(hidden)] pub fn client_pointer(hwnd: HWND) -> Option<(f32, f32)> {
    // SAFETY: plain queries on this thread's live window.
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut point) == 0 || WindowFromPoint(point) != hwnd { return None; }
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if ScreenToClient(hwnd, &mut point) == 0 || GetClientRect(hwnd, &mut client) == 0 { return None; }
        if point.x < client.left || point.y < client.top || point.x >= client.right || point.y >= client.bottom { return None; }
        let scale = scale(hwnd);
        Some((point.x as f32 / scale, point.y as f32 / scale))
    }
}

/// Where the menu opens, in screen pixels: below an element anchor (from its left edge, or its
/// right right to left), keeping clear of it when it has to flip up, or with its top-left corner
/// (top-right right to left) at a point.
#[doc(hidden)] pub fn placement(hwnd: HWND, show: &Show) -> (i32, i32, Option<TPMPARAMS>) {
    let scale = scale(hwnd);
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: a plain query on this thread's live window.
    unsafe { ClientToScreen(hwnd, &mut origin) };
    let px = |v: f32, o: i32| o.saturating_add((v * scale).round() as i32);
    let Some([x, y, w, h]) = show.element else { return (px(show.at.0, origin.x), px(show.at.1, origin.y), None) };
    let element = RECT { left: px(x, origin.x), top: px(y, origin.y), right: px(x + w, origin.x), bottom: px(y + h, origin.y) };
    let params = TPMPARAMS { cbSize: size_of::<TPMPARAMS>() as u32, rcExclude: element };
    (if crate::labels::rtl() { element.right } else { element.left }, element.bottom, Some(params))
}

/// Physical pixels per point on `hwnd`'s monitor.
#[doc(hidden)] pub fn scale(hwnd: HWND) -> f32 {
    // SAFETY: a plain query on this thread's live window.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// The menu's items, numbered from 1 in order (`ids[n - 1]` is item `n`'s id). `None` when
/// Windows has no menu to give. Win32 command ids are 16-bit: items past the 65,535th are left
/// out.
#[doc(hidden)] pub unsafe fn build(menu: &PopupMenu, ids: &mut Vec<String>) -> Option<OwnedMenu> {
    // SAFETY: the caller's thread owns the new menu; every string is NUL-terminated and copied.
    // A submenu the menu took is the menu's to destroy; one it refused drops here.
    unsafe {
        let hmenu = OwnedMenu(CreatePopupMenu());
        if hmenu.0.is_null() { return None; }
        for entry in &menu.entries {
            match entry {
                PopupEntry::Item(item) => {
                    let Ok(command) = u16::try_from(ids.len() + 1) else { break };
                    let flags = MF_STRING | if item.enabled { 0 } else { MF_GRAYED } | if item.checked { MF_CHECKED } else { 0 };
                    // Match mnemonics strictly against the original title, then append the
                    // separately escaped `" (badge)"` suffix before any `'\t'` shortcut column.
                    let mut label = format_item_label_with_hint(&item.title, item.access_key, item.key_equivalent.as_ref(), item.shortcut_hint_text());
                    if let Some(badge) = item.badge_text() {
                        let suffix = format!(" ({})", escape_title(badge));
                        let at = label.find('\t').unwrap_or(label.len());
                        label.insert_str(at, &suffix);
                    }
                    if AppendMenuW(hmenu.0, flags, usize::from(command), wide(&label).as_ptr()) != 0 {
                        ids.push(item.id.clone());
                    }
                }
                PopupEntry::Separator => { AppendMenuW(hmenu.0, MF_SEPARATOR, 0, std::ptr::null()); }
                PopupEntry::Submenu { title, menu, enabled } => {
                    let Some(submenu) = build(menu, ids) else { continue };
                    let flags = MF_STRING | MF_POPUP | if *enabled { 0 } else { MF_GRAYED };
                    let mut label = format_title_with_access_key(title, menu.access_key);
                    if let Some(badge) = menu.badge_text() {
                        label.push_str(&format!(" ({})", escape_title(badge)));
                    }
                    if AppendMenuW(hmenu.0, flags, submenu.0 as usize, wide(&label).as_ptr()) != 0 {
                        std::mem::forget(submenu);
                    }
                }
                _ => {}
            }
        }
        Some(hmenu)
    }
}
