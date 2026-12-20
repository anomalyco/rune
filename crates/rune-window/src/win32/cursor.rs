//! Win32 cursor application, `WM_SETCURSOR` dispatch, and client-area hit-test gating.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::{FxBuildHasher, FxHashMap};
use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, POINTS, WPARAM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, HCURSOR, HTCLIENT, IMAGE_CURSOR, IsWindow, LR_SHARED,
    LoadCursorW, LoadImageW, SM_CXCURSOR, SM_CYCURSOR, SendMessageW, SetCursor, WM_NCHITTEST,
    WindowFromPoint,
};
use rune_win32::core::PCWSTR;

use crate::cursor::{Cursor, CursorIcon};
use crate::window::Theme;

use super::dll;
use super::dpi::hwnd_dpi;
use super::event_loop::EventLoopThreadExecutor;
use super::icon::{
    RaiiCursor, SelectedCursor, create_custom_cursor, materialize_non_xor_stock_cursor,
};
use super::state::{CursorFlags, MouseProperties, WindowState};
use super::window::pack_points;
use super::wndproc::ProcResult;
use super::{SendHwnd, loword, to_windows_cursor};

/// Stores `cursor` in `window_state` unconditionally and updates the live OS cursor on the UI
/// thread only while the pointer is tracked inside `window` and directly over its `HTCLIENT` area.
pub(crate) fn set_window_cursor(
    window: SendHwnd,
    window_state: &Arc<Mutex<WindowState>>,
    destroyed: &Arc<AtomicBool>,
    thread_executor: &EventLoopThreadExecutor,
    cursor: Cursor,
) {
    let next = match cursor {
        Cursor::Icon(icon) => SelectedCursor::Named(icon),
        Cursor::Custom(custom) => match create_custom_cursor(custom.source()) {
            Ok(raii) => SelectedCursor::Custom(raii),
            Err(err) => {
                crate::diag_log!(warn, "failed to create Win32 custom cursor: {err}");
                return;
            }
        },
    };
    let retired = {
        let mut state = window_state.lock().unwrap_or_else(|e| e.into_inner());
        mem::replace(&mut state.mouse.selected_cursor, next)
    };
    drop(retired);
    if destroyed.load(Ordering::Acquire) {
        return;
    }
    let (state, destroyed) = (Arc::clone(window_state), Arc::clone(destroyed));
    thread_executor.execute_in_thread(move || {
        if destroyed.load(Ordering::Acquire) {
            return;
        }
        reapply_window_cursor(window.raw(), &state);
    });
}

/// Updates `CursorFlags::HIDDEN` on the UI thread and, when restoring visibility, reapplies
/// `selected_cursor` while eligible (`IN_WINDOW` + `WindowFromPoint` + `HTCLIENT`) so a prior
/// `SetCursor(NULL)` does not leave the cursor invisible until the next mouse move.
pub(crate) fn set_window_cursor_visible(
    window: SendHwnd,
    window_state: &Arc<Mutex<WindowState>>,
    destroyed: &Arc<AtomicBool>,
    thread_executor: &EventLoopThreadExecutor,
    visible: bool,
) {
    if destroyed.load(Ordering::Acquire) {
        return;
    }
    let (state, destroyed) = (Arc::clone(window_state), Arc::clone(destroyed));
    thread_executor.execute_in_thread(move || {
        if destroyed.load(Ordering::Acquire) {
            return;
        }
        let hwnd = window.raw();
        let updated = MouseProperties::set_cursor_flags_unlocked(&state, hwnd, |f| {
            f.set(CursorFlags::HIDDEN, !visible);
        })
        .is_ok();
        if updated && visible {
            reapply_window_cursor(hwnd, &state);
        }
    });
}

/// Applies `state`'s stored cursor (or `NULL` while `CursorFlags::HIDDEN` is set) on the UI
/// thread when `IN_WINDOW` is set and the cursor lies directly over `hwnd`'s `HTCLIENT` area.
pub(crate) fn reapply_window_cursor(hwnd: HWND, state: &Mutex<WindowState>) {
    let (flags, selected, dark) = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.mouse.cursor_flags(),
            guard.mouse.selected_cursor.clone(),
            guard.current_theme == Theme::Dark,
        )
    };
    if !flags.contains(CursorFlags::IN_WINDOW) || !cursor_over_client(hwnd) {
        return;
    }
    // SAFETY: caller runs on `hwnd`'s UI thread while `selected` pins any owned custom `HCURSOR`.
    unsafe { apply_hcursor(hwnd, &selected, flags.contains(CursorFlags::HIDDEN), dark) };
}

/// Returns `true` iff `WM_SETCURSOR` targets `window` itself and its `HTCLIENT` hit-test region.
///
/// Messages bubbled from a child `HWND` (`wparam != window`) or targeting non-client areas
/// (`HTTOP`, `HTLEFT`, `HTCAPTION`, etc.) must pass through to `DefWindowProcW` untouched.
#[inline]
pub(crate) fn should_handle_set_cursor(window: HWND, wparam: WPARAM, lparam: LPARAM) -> bool {
    ptr::with_exposed_provenance_mut::<c_void>(wparam) == window
        && u32::from(loword(lparam as u32)) == HTCLIENT
}

/// Handles `WM_SETCURSOR` for `window`, applying the stored cursor (or `NULL` while hidden) and
/// returning `TRUE` (`1`) for `window`'s own client area, else forwarding to `DefWindowProcW`.
pub(crate) fn handle_set_cursor(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    state: &Mutex<WindowState>,
) -> ProcResult {
    if !should_handle_set_cursor(window, wparam, lparam) {
        return ProcResult::DefWindowProc(wparam);
    }
    let (selected, hidden, dark) = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.mouse.selected_cursor.clone(),
            guard.mouse.cursor_flags().contains(CursorFlags::HIDDEN),
            guard.current_theme == Theme::Dark,
        )
    };
    // SAFETY: `WM_SETCURSOR` runs synchronously on `window`'s owning UI thread.
    unsafe { apply_hcursor(window, &selected, hidden, dark) };
    ProcResult::Value(1)
}

/// Returns `true` when the OS cursor sits directly over `hwnd` (not a child or foreign window)
/// and `hwnd` answers `HTCLIENT` to `WM_NCHITTEST` at that screen point.
///
/// Callers must not hold `WindowState`'s mutex because `SendMessageW(WM_NCHITTEST)` dispatches
/// synchronously into the window procedure.
fn cursor_over_client(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid writable stack local for `GetCursorPos`.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return false;
    }
    // SAFETY: read-only desktop hit-test query on the UI thread.
    if unsafe { WindowFromPoint(pt) } != hwnd {
        return false;
    }
    let lparam = pack_points(clamp_point_to_points(pt));
    // SAFETY: `hwnd` is a live window on this UI thread and `WindowState` is unlocked.
    unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, lparam) == HTCLIENT as LRESULT }
}

/// Clamps a 32-bit Win32 screen [`POINT`] into the signed 16-bit [`POINTS`] `LPARAM` range.
#[inline]
pub(crate) fn clamp_point_to_points(pt: POINT) -> POINTS {
    POINTS {
        x: pt.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        y: pt.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
    }
}

type StockCursorKey = (CursorIcon, bool, i32, i32);
const MAX_STOCK_CURSOR_CACHE: usize = 24;

thread_local! {
    static STOCK_CURSOR_CACHE: RefCell<FxHashMap<StockCursorKey, Option<Arc<RaiiCursor>>>> =
        const { RefCell::new(FxHashMap::with_hasher(FxBuildHasher)) };
    /// Pins the most recently applied owned cursor (synthesized stock or custom) on this UI thread
    /// so cache invalidation, overflow, or `set_window_cursor` retiring a custom handle never
    /// destroys an active `HCURSOR` before a subsequent `SetCursor` call replaces or hides it.
    static LAST_APPLIED_CURSOR: RefCell<Option<Arc<RaiiCursor>>> = const { RefCell::new(None) };
}

/// Clears the UI-thread materialized stock-cursor cache and returns evicted handles so callers can
/// hold them alive across `reapply_window_cursor`.
pub(super) fn clear_stock_cursor_cache() -> Vec<Arc<RaiiCursor>> {
    STOCK_CURSOR_CACHE.with(|cache| {
        cache.borrow_mut().drain().filter_map(|(_, entry)| entry).collect()
    })
}

#[inline]
fn is_pure_xor_candidate(icon: CursorIcon) -> bool {
    matches!(icon, CursorIcon::Text | CursorIcon::VerticalText | CursorIcon::Crosshair)
}

fn stock_cursor_size(hwnd: HWND) -> Option<(i32, i32)> {
    if hwnd.is_null() {
        return None;
    }
    // SAFETY: `IsWindow` validates `hwnd` on the calling thread before `hwnd_dpi` inspects it.
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    // SAFETY: `hwnd` was confirmed valid by `IsWindow` on this UI thread.
    let dpi = unsafe { hwnd_dpi(hwnd) };
    let (cx, cy) = if let Some(get_for_dpi) = dll::get_system_metrics_for_dpi() {
        // SAFETY: valid Win32 cursor metric indices and monitor DPI.
        unsafe { (get_for_dpi(SM_CXCURSOR, dpi), get_for_dpi(SM_CYCURSOR, dpi)) }
    } else {
        // SAFETY: valid Win32 cursor metric indices.
        unsafe { (GetSystemMetrics(SM_CXCURSOR), GetSystemMetrics(SM_CYCURSOR)) }
    };
    Some((if cx > 0 { cx } else { 32 }, if cy > 0 { cy } else { 32 }))
}

fn load_stock_cursor_sized(id: PCWSTR, cx: i32, cy: i32) -> HCURSOR {
    // Win32 requires `LR_SHARED` when loading OEM cursors with `hInst == NULL`; if Win32 returns
    // a previously cached shared handle at a different DPI size, `materialize_non_xor_stock_cursor`
    // rescales the core mask and hotspot to `(cx, cy)` before generating the 1 px halo.
    // SAFETY: loads a shared stock system cursor resource at the requested pixel dimensions.
    let h = unsafe { LoadImageW(ptr::null_mut(), id, IMAGE_CURSOR, cx, cy, LR_SHARED) };
    if !h.is_null() {
        return h;
    }
    // SAFETY: falls back to the default-size shared stock system cursor resource.
    unsafe { LoadCursorW(ptr::null_mut(), id) }
}

fn resolve_pure_xor_stock_cursor(
    icon: CursorIcon,
    id: PCWSTR,
    dark: bool,
    cx: i32,
    cy: i32,
) -> (Option<HCURSOR>, Option<Arc<RaiiCursor>>, Vec<Arc<RaiiCursor>>) {
    let key = (icon, dark, cx, cy);
    let cached = STOCK_CURSOR_CACHE.with(|cache| cache.borrow().get(&key).cloned());
    let mut evicted = Vec::new();
    match cached {
        Some(Some(raii)) => (Some(raii.as_raw_handle()), Some(raii), evicted),
        Some(None) => {
            let h = load_stock_cursor_sized(id, cx, cy);
            ((!h.is_null()).then_some(h), None, evicted)
        }
        None => {
            let stock = load_stock_cursor_sized(id, cx, cy);
            if stock.is_null() {
                return (None, None, evicted);
            }
            let built = materialize_non_xor_stock_cursor(stock, dark, (cx as u32, cy as u32));
            STOCK_CURSOR_CACHE.with(|cache| {
                let mut map = cache.borrow_mut();
                if map.len() >= MAX_STOCK_CURSOR_CACHE {
                    evicted.extend(map.drain().filter_map(|(_, entry)| entry));
                }
                map.insert(key, built.clone());
            });
            match built {
                Some(raii) => (Some(raii.as_raw_handle()), Some(raii), evicted),
                None => (Some(stock), None, evicted),
            }
        }
    }
}

unsafe fn apply_hcursor(hwnd: HWND, cursor: &SelectedCursor, hidden: bool, dark: bool) {
    if hidden {
        // SAFETY: `SetCursor(NULL)` hides the OS cursor image while `CursorFlags::HIDDEN` is set.
        let _ = unsafe { SetCursor(ptr::null_mut()) };
        let prev = LAST_APPLIED_CURSOR.with(|slot| slot.replace(None));
        drop(prev);
        return;
    }
    let (hcursor, pinned, evicted) = match cursor {
        SelectedCursor::Named(icon) => {
            let id = to_windows_cursor(*icon);
            if is_pure_xor_candidate(*icon)
                && let Some((cx, cy)) = stock_cursor_size(hwnd)
            {
                resolve_pure_xor_stock_cursor(*icon, id, dark, cx, cy)
            } else {
                // SAFETY: loads a stock system cursor resource on the UI thread.
                let h = unsafe { LoadCursorW(ptr::null_mut(), id) };
                ((!h.is_null()).then_some(h), None, Vec::new())
            }
        }
        SelectedCursor::Custom(raii) => {
            (Some(raii.as_raw_handle()), Some(Arc::clone(raii)), Vec::new())
        }
    };
    if let Some(hc) = hcursor {
        // SAFETY: applies the loaded stock or live owned cursor handle on the UI thread while
        // `pinned`, `evicted`, and `LAST_APPLIED_CURSOR` keep any active handle alive across it.
        let _ = unsafe { SetCursor(hc) };
        let prev = LAST_APPLIED_CURSOR.with(|slot| slot.replace(pinned));
        drop(prev);
    }
    drop(evicted);
}
