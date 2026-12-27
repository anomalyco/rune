//! Per-monitor DPI awareness, DPI queries, frame overhang math, `WM_DPICHANGED`, and `WM_NCCALCSIZE`.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::{Arc, Mutex, Once};

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT, S_OK, WPARAM};
use rune_win32::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, GetMonitorInfoW, HMONITOR, LOGPIXELSX, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect, MonitorFromWindow, ReleaseDC,
};
use rune_win32::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI, PROCESS_PER_MONITOR_DPI_AWARE,
};
use rune_win32::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, SHAppBarMessage,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetSystemMetrics, GetWindowRect, IsProcessDPIAware, IsWindow,
    IsZoomed, MINMAXINFO, NCCALCSIZE_PARAMS, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_METRICS_INDEX, SetWindowPos,
    WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT,
    WMSZ_TOPRIGHT,
};

use crate::dpi::PhysicalSize;
use crate::window::WindowId;

use super::dll;
use super::event_loop::InternalEvent;
use super::monitor::get_monitor_info;
use super::state::{WindowFlags, WindowState, clamp_u32_to_i32};
use super::wndproc::{ProcResult, WindowData, should_refit_maximized_on_dpi_change};
use super::{WindowArea, is_maximized, is_minimized, loword};

/// Standard Windows 100% scale DPI (`96`).
pub(crate) const BASE_DPI: u32 = 96;

/// Converts a Win32 DPI value into a floating-point scale factor (`dpi / 96.0`).
#[inline]
pub(crate) fn dpi_to_scale_factor(dpi: u32) -> f64 {
    f64::from(dpi) / f64::from(BASE_DPI)
}

/// Enables Per-Monitor V2 DPI awareness (falling back cleanly to V1 / 8.1 / Vista).
pub(crate) fn become_dpi_aware() {
    static ENABLE_DPI_AWARENESS: Once = Once::new();
    ENABLE_DPI_AWARENESS.call_once(|| {
        // SAFETY: process-wide DPI awareness calls with documented Win32 constants.
        unsafe {
            if let Some(set_ctx) = dll::set_process_dpi_awareness_context() {
                if set_ctx(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
                    crate::win32::ignore(set_ctx(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE));
                }
            } else if let Some(set_awareness) = dll::set_process_dpi_awareness() {
                crate::win32::ignore(set_awareness(PROCESS_PER_MONITOR_DPI_AWARE));
            } else if let Some(set_aware) = dll::set_process_dpi_aware() {
                crate::win32::ignore(set_aware());
            }
        }
    });
}

/// Enables automatic non-client DPI scaling on Windows 10 Anniversary Update+.
pub(crate) fn enable_non_client_dpi_scaling(hwnd: HWND) {
    if let Some(enable) = dll::enable_non_client_dpi_scaling() {
        // SAFETY: `hwnd` is a live window handle on the calling UI thread.
        crate::win32::ignore(unsafe { enable(hwnd) });
    }
}

/// Queries the effective DPI of `hmonitor` via `GetDpiForMonitor`.
pub(crate) fn get_monitor_dpi(hmonitor: HMONITOR) -> Option<u32> {
    let get_dpi = dll::get_dpi_for_monitor()?;
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    // SAFETY: `dpi_x` and `dpi_y` are valid writable out pointers.
    let hr = unsafe { get_dpi(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    (hr == S_OK && dpi_x > 0).then_some(dpi_x)
}

/// Queries the effective DPI of `hwnd`, falling back across Win10 -> Win8.1 -> GDI.
pub(crate) unsafe fn hwnd_dpi(hwnd: HWND) -> u32 {
    if let Some(get_dpi) = dll::get_dpi_for_window() {
        // SAFETY: caller guarantees `hwnd` is a valid Win32 window handle.
        return match unsafe { get_dpi(hwnd) } {
            0 => BASE_DPI,
            dpi => dpi,
        };
    }
    if let Some(get_dpi_for_monitor) = dll::get_dpi_for_monitor() {
        // SAFETY: caller guarantees `hwnd` is a valid Win32 window handle.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_null() {
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            // SAFETY: out pointers are valid stack locals.
            if unsafe { get_dpi_for_monitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
                == S_OK
                && dpi_x > 0
            {
                return dpi_x;
            }
        }
        return BASE_DPI;
    }
    // SAFETY: `IsProcessDPIAware`, `GetDC`, `GetDeviceCaps`, and `ReleaseDC` are safe Win32 calls.
    unsafe {
        if IsProcessDPIAware() == 0 {
            return BASE_DPI;
        }
        let hdc = GetDC(hwnd);
        if hdc.is_null() {
            return BASE_DPI;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
        ReleaseDC(hwnd, hdc);
        if dpi > 0 { dpi as u32 } else { BASE_DPI }
    }
}

/// Returns the `(horizontal, vertical)` invisible resize border overhang for a maximized window at `dpi`.
pub(crate) fn maximized_frame_overhang(dpi: u32) -> (i32, i32) {
    let metric = |index: SYSTEM_METRICS_INDEX| -> i32 {
        if let Some(get_for_dpi) = dll::get_system_metrics_for_dpi() {
            // SAFETY: valid system metrics index and DPI value.
            unsafe { get_for_dpi(index, dpi) }
        } else {
            // SAFETY: valid system metrics index.
            unsafe { GetSystemMetrics(index) }
        }
    };
    let pad = metric(SM_CXPADDEDBORDER);
    (metric(SM_CXFRAME).saturating_add(pad), metric(SM_CYFRAME).saturating_add(pad))
}

/// Expands a monitor's work area (`rc_work`) outward by the maximized frame overhang `(frame_x, frame_y)`.
pub(crate) fn maximized_outer_rect(rc_work: RECT, frame_x: i32, frame_y: i32) -> RECT {
    let frame_x = frame_x.max(0);
    let frame_y = frame_y.max(0);
    RECT {
        left: rc_work.left.saturating_sub(frame_x),
        top: rc_work.top.saturating_sub(frame_y),
        right: rc_work.right.saturating_add(frame_x),
        bottom: rc_work.bottom.saturating_add(frame_y),
    }
}

/// Returns whether `WM_DPICHANGED` may apply resized bounds via `SetWindowPos`.
///
/// Minimized (`IsIconic`) windows and windows reporting a zero-sized client area (such as during
/// display sleep or monitor-disconnect transitions) keep their existing placement instead of being
/// resized to a degenerate frame-only rect.
#[inline]
pub(crate) fn should_apply_dpichanged_rect(
    minimized: bool,
    old_inner: PhysicalSize<u32>,
    chosen_inner: PhysicalSize<u32>,
) -> bool {
    !minimized
        && old_inner.width > 0
        && old_inner.height > 0
        && chosen_inner.width > 0
        && chosen_inner.height > 0
}

/// Handles `WM_DPICHANGED`, refitting maximized windows to the target monitor's `rcWork` plus
/// DPI-scaled frame overhang and preserving logical inner size on normal windows.
pub(crate) unsafe fn handle_dpichanged(
    window: HWND,
    window_id: WindowId,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) {
    if lparam == 0 {
        return;
    }
    let new_dpi = u32::from(loword(wparam as u32));
    if new_dpi == 0 {
        return;
    }
    let new_scale = dpi_to_scale_factor(new_dpi);
    // SAFETY: queries Win32 maximized state BEFORE acquiring `window_state_lock()`.
    let zoomed_before = unsafe { IsZoomed(window) } != 0;
    let minimized_before = is_minimized(window);
    let (old_scale, allow_resize, flags) = {
        let mut state = userdata.window_state_lock();
        let old = state.scale_factor;
        state.set_scale_factor(new_scale);
        if (new_scale - old).abs() < f64::EPSILON {
            return;
        }
        let allow = state.fullscreen.is_none()
            && !state.window_flags().contains(WindowFlags::MAXIMIZED)
            && !zoomed_before
            && !minimized_before;
        (old, allow, state.window_flags)
    };

    let rect_ptr = std::ptr::with_exposed_provenance::<RECT>(lparam as usize);
    // SAFETY: `lparam` is non-null (checked above) and addresses a valid suggested `RECT` during `WM_DPICHANGED`.
    let suggested_rect = unsafe { rect_ptr.read() };

    let adjusted = flags.adjust_rect(window, suggested_rect).unwrap_or(suggested_rect);
    let margin_left = suggested_rect.left.saturating_sub(adjusted.left);
    let margin_top = suggested_rect.top.saturating_sub(adjusted.top);

    let Ok(old_inner_rect) = WindowArea::Inner.get_rect(window) else { return };
    let old_inner = PhysicalSize::new(
        old_inner_rect.right.saturating_sub(old_inner_rect.left).max(0) as u32,
        old_inner_rect.bottom.saturating_sub(old_inner_rect.top).max(0) as u32,
    );
    let proposed_inner = if allow_resize {
        old_inner.to_logical::<f64>(old_scale).to_physical::<u32>(new_scale)
    } else {
        old_inner
    };

    let cell = Arc::new(Mutex::new(proposed_inner));
    userdata.event_loop_runner.send_event(InternalEvent::ScaleFactorChanged {
        window_id,
        scale_factor: new_scale,
        new_inner_size: Arc::clone(&cell),
        window_state: Arc::clone(&userdata.window_state),
        destroyed: Arc::clone(&userdata.destroyed),
    });
    let chosen_inner = *cell.lock().unwrap_or_else(|e| e.into_inner());
    drop(cell);

    if !should_apply_dpichanged_rect(
        minimized_before || is_minimized(window),
        old_inner,
        chosen_inner,
    ) {
        return;
    }

    let (dragging_window, mut cur_flags, in_fs) = {
        let state = userdata.window_state_lock();
        let cur_flags = state.window_flags();
        let dragging = cur_flags.contains(WindowFlags::MARKER_IN_SIZE_MOVE);
        let in_fs = state.fullscreen.is_some();
        if chosen_inner != old_inner {
            WindowState::set_window_flags(state, window, |f| f.set(WindowFlags::MAXIMIZED, false));
        }
        (dragging, cur_flags, in_fs)
    };
    if chosen_inner != old_inner {
        cur_flags.set(WindowFlags::MAXIMIZED, false);
    }
    let still_maximized = if chosen_inner != old_inner {
        false
    } else {
        // SAFETY: queries Win32 maximized state AFTER releasing `window_state_lock()`.
        let zoomed = unsafe { IsZoomed(window) } != 0;
        should_refit_maximized_on_dpi_change(cur_flags, in_fs, zoomed, false)
    };

    let (outer_rect, swp) = if still_maximized {
        // SAFETY: resolves target monitor from the OS suggested rect (fallback: window).
        let mut mon = unsafe { MonitorFromRect(&suggested_rect, MONITOR_DEFAULTTONEAREST) };
        if mon.is_null() {
            // SAFETY: fallback to window's current monitor.
            mon = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        }
        let mut info = MONITORINFO {
            cbSize: mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info.cbSize` is initialized and `mon` is non-null.
        let got_info = !mon.is_null() && unsafe { GetMonitorInfoW(mon, &mut info) } != 0;
        let rect = if got_info {
            let (fx, fy) = maximized_frame_overhang(new_dpi);
            maximized_outer_rect(info.rcWork, fx, fy)
        } else {
            suggested_rect
        };
        (rect, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED)
    } else {
        let ul_x = suggested_rect.left.saturating_add(margin_left);
        let ul_y = suggested_rect.top.saturating_add(margin_top);
        let mut rect = RECT {
            left: ul_x,
            top: ul_y,
            right: ul_x.saturating_add(clamp_u32_to_i32(chosen_inner.width)),
            bottom: ul_y.saturating_add(clamp_u32_to_i32(chosen_inner.height)),
        };
        rect = cur_flags.adjust_rect(window, rect).unwrap_or(rect);
        if dragging_window {
            let mut cursor = POINT::default();
            // SAFETY: queries current cursor screen position to preserve drag grab ratio.
            if unsafe { GetCursorPos(&mut cursor) } != 0 {
                let sug_w = f64::from(suggested_rect.right) - f64::from(suggested_rect.left);
                if sug_w > 0.0 {
                    let ratio = (f64::from(cursor.x) - f64::from(suggested_rect.left)) / sug_w;
                    let rect_w = f64::from(rect.right) - f64::from(rect.left);
                    let new_left = cursor.x.saturating_sub((rect_w * ratio) as i32);
                    let bias = new_left.saturating_sub(rect.left);
                    rect.left = rect.left.saturating_add(bias);
                    rect.right = rect.right.saturating_add(bias);
                }
            }
        }
        (rect, SWP_NOZORDER | SWP_NOACTIVATE)
    };

    // SAFETY: applies final DPI-scaled bounds to `window` without stealing focus.
    crate::win32::ignore(unsafe {
        SetWindowPos(
            window,
            ptr::null_mut(),
            outer_rect.left,
            outer_rect.top,
            outer_rect.right.saturating_sub(outer_rect.left),
            outer_rect.bottom.saturating_sub(outer_rect.top),
            swp,
        )
    });
    if !userdata.destroyed.load(std::sync::atomic::Ordering::Acquire) {
        super::cursor::reapply_window_cursor(window, &userdata.window_state);
    }
}

/// Snaps a `WM_SIZING` outer `rect` to `inc` client steps (clamped by `min_size`/`max_size`) in
/// widened `i64` arithmetic so extreme coordinates or negative client spans never overflow or invert.
pub(crate) fn snap_sizing_rect(
    mut rect: RECT,
    adj: RECT,
    wmsz: u32,
    inc: PhysicalSize<i32>,
    min_size: Option<PhysicalSize<i32>>,
    max_size: Option<PhysicalSize<i32>>,
) -> RECT {
    fn snap_to_step(raw_client: i64, inc: i64) -> i64 {
        if raw_client <= 0 {
            inc
        } else {
            ((raw_client + inc / 2) / inc).max(1) * inc
        }
    }

    if inc.width <= 0 || inc.height <= 0 {
        return rect;
    }

    let left = i64::from(rect.left);
    let top = i64::from(rect.top);
    let right = i64::from(rect.right);
    let bottom = i64::from(rect.bottom);
    let deco_w = (left - i64::from(adj.left) + i64::from(adj.right) - right).max(0);
    let deco_h = (top - i64::from(adj.top) + i64::from(adj.bottom) - bottom).max(0);
    let raw_w = right - left - deco_w;
    let raw_h = bottom - top - deco_h;

    let mut target_w = snap_to_step(raw_w, i64::from(inc.width));
    let mut target_h = snap_to_step(raw_h, i64::from(inc.height));
    if let Some(min) = min_size {
        target_w = target_w.max(i64::from(min.width).max(0));
        target_h = target_h.max(i64::from(min.height).max(0));
    }
    if let Some(max) = max_size {
        target_w = target_w.min(i64::from(max.width).max(0));
        target_h = target_h.min(i64::from(max.height).max(0));
    }
    let dw = target_w - raw_w;
    let dh = target_h - raw_h;
    let clamp_edge = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;

    match wmsz {
        WMSZ_LEFT | WMSZ_BOTTOMLEFT | WMSZ_TOPLEFT => rect.left = clamp_edge(left - dw),
        WMSZ_RIGHT | WMSZ_BOTTOMRIGHT | WMSZ_TOPRIGHT => rect.right = clamp_edge(right + dw),
        _ => {}
    }
    match wmsz {
        WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => rect.top = clamp_edge(top - dh),
        WMSZ_BOTTOM | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT => rect.bottom = clamp_edge(bottom + dh),
        _ => {}
    }
    rect
}

/// Applies `content_aspect_ratio` or `resize_increments` clamping during `WM_SIZING`.
pub(crate) unsafe fn handle_sizing(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) -> ProcResult {
    if lparam == 0 {
        return ProcResult::Value(0);
    }

    let (aspect_ratio, inc, flags, min_size, max_size) = {
        let state = userdata.window_state_lock();
        let scale = state.scale_factor;
        let inc = state
            .resize_increments
            .map(|s| s.to_physical::<i32>(scale))
            .filter(|s| s.width > 0 && s.height > 0);
        (
            state.content_aspect_ratio,
            inc,
            state.window_flags,
            state.min_size.map(|s| s.to_physical::<i32>(scale)),
            state.max_size.map(|s| s.to_physical::<i32>(scale)),
        )
    };

    if let Some(ratio) = aspect_ratio
        && ratio.0.is_finite()
        && ratio.1.is_finite()
        && ratio.0 > 0.0
        && ratio.1 > 0.0
        && (WMSZ_LEFT..=WMSZ_BOTTOMRIGHT).contains(&(wparam as u32))
        && !is_maximized(window)
    {
        let (mut wr, mut cr) = (RECT::default(), RECT::default());
        // SAFETY: queries outer and client rects of live `window` on this UI thread.
        if unsafe { GetWindowRect(window, &mut wr) != 0 && GetClientRect(window, &mut cr) != 0 } {
            let chrome_w = wr
                .right
                .saturating_sub(wr.left)
                .saturating_sub(cr.right.saturating_sub(cr.left))
                .max(0);
            let chrome_h = wr
                .bottom
                .saturating_sub(wr.top)
                .saturating_sub(cr.bottom.saturating_sub(cr.top))
                .max(0);
            let min_c = min_size.map(|s| (s.width.max(1), s.height.max(1)));
            let max_c = max_size.map(|s| (s.width.max(1), s.height.max(1)));
            let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
            // SAFETY: `lparam` is non-null (checked above) and addresses a live `RECT` during `WM_SIZING`.
            let old = unsafe { rect_ptr.read() };
            let [left, top, right, bottom] = crate::platform::windows::adjust_win32_aspect_sizing_rect(
                [old.left, old.top, old.right, old.bottom],
                wparam as u32,
                (chrome_w, chrome_h),
                ratio,
                min_c,
                max_c,
            );
            // SAFETY: writes adjusted bounds back to `WM_SIZING` `RECT`.
            unsafe { rect_ptr.write(RECT { left, top, right, bottom }) };
            return ProcResult::Value(1);
        }
    }

    let Some(inc) = inc else { return ProcResult::Value(0) };

    let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
    // SAFETY: `lparam` is non-null (checked above) and addresses a live `RECT` during `WM_SIZING`.
    let rect = unsafe { rect_ptr.read() };
    let adj = flags.adjust_rect(window, rect).unwrap_or(rect);
    let snapped = snap_sizing_rect(rect, adj, wparam as u32, inc, min_size, max_size);
    // SAFETY: writes updated snapped bounds back to `WM_SIZING` `RECT`.
    unsafe { rect_ptr.write(snapped) };
    ProcResult::DefWindowProc(wparam)
}

/// Applies `min_size` and `max_size` outer track bounds during `WM_GETMINMAXINFO`.
pub(crate) unsafe fn handle_getminmaxinfo(window: HWND, lparam: LPARAM, userdata: &WindowData) {
    if lparam == 0 {
        return;
    }
    let mmi_ptr = std::ptr::with_exposed_provenance_mut::<MINMAXINFO>(lparam as usize);
    let (flags, scale, min_size, max_size) = {
        let state = userdata.window_state_lock();
        (state.window_flags, state.scale_factor, state.min_size, state.max_size)
    };
    if let Some(min_size) = min_size {
        let outer = flags.adjust_size(window, min_size.to_physical::<u32>(scale));
        let pt = POINT { x: clamp_u32_to_i32(outer.width), y: clamp_u32_to_i32(outer.height) };
        // SAFETY: `lparam` is non-null (checked above) and addresses a valid `MINMAXINFO`; raw field write avoids `&mut`.
        unsafe {
            (&raw mut (*mmi_ptr).ptMinTrackSize).write(pt);
        }
    }
    if let Some(max_size) = max_size {
        let outer = flags.adjust_size(window, max_size.to_physical::<u32>(scale));
        let pt = POINT { x: clamp_u32_to_i32(outer.width), y: clamp_u32_to_i32(outer.height) };
        // SAFETY: `lparam` is non-null (checked above) and addresses a valid `MINMAXINFO`; raw field write avoids `&mut`.
        unsafe {
            (&raw mut (*mmi_ptr).ptMaxTrackSize).write(pt);
        }
    }
}

/// Returns which `[top, left, bottom, right]` edges of `rc_work` touch `rc_monitor`, skipping
/// edges where a docked taskbar has already reserved space so they are never double-inset.
pub(crate) fn autohide_candidate_edges(rc_monitor: RECT, rc_work: RECT) -> [bool; 4] {
    [
        rc_work.top == rc_monitor.top,
        rc_work.left == rc_monitor.left,
        rc_work.bottom == rc_monitor.bottom,
        rc_work.right == rc_monitor.right,
    ]
}

/// Insets `rc` by `1 px` on each active `[top, left, bottom, right]` auto-hide taskbar edge so
/// hovering the display edge while maximized can reveal the bar, without inverting small or
/// degenerate rects (`width <= 2` or `height <= 2`).
pub(crate) fn apply_autohide_taskbar_insets(rc: &mut RECT, edges: [bool; 4]) {
    let [top, left, bottom, right] = edges;
    if rc.bottom.saturating_sub(rc.top) > 2 {
        if top { rc.top += 1; }
        if bottom { rc.bottom -= 1; }
    }
    if rc.right.saturating_sub(rc.left) > 2 {
        if left { rc.left += 1; }
        if right { rc.right -= 1; }
    }
}

fn autohide_taskbar_edges(rc_monitor: RECT, rc_work: RECT) -> [bool; 4] {
    const EDGES: [u32; 4] = [ABE_TOP, ABE_LEFT, ABE_BOTTOM, ABE_RIGHT];
    let touches = autohide_candidate_edges(rc_monitor, rc_work);
    let mut active = [false; 4];
    for ((slot, edge), touches_monitor) in active.iter_mut().zip(EDGES).zip(touches) {
        if !touches_monitor {
            continue;
        }
        let mut bar = APPBARDATA {
            cbSize: mem::size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: rc_monitor,
            ..Default::default()
        };
        // SAFETY: `bar.cbSize` is initialized and `ABM_GETAUTOHIDEBAREX` reads `uEdge` and `rc`,
        // returning the registered auto-hide appbar `HWND` or `0` when none exists on that edge.
        let raw = unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) };
        if raw != 0 {
            let found = std::ptr::with_exposed_provenance_mut::<c_void>(raw);
            // SAFETY: `IsWindow` safely validates a shell-returned non-null `HWND`.
            *slot = unsafe { IsWindow(found) != 0 };
        }
    }
    active
}

/// Computes the client rectangle for `WM_NCCALCSIZE` on undecorated Win32 windows.
///
/// Top-level borderless windows keep `WS_CAPTION | WS_BORDER | WS_EX_WINDOWEDGE` for native shell
/// behavior and remove visual chrome here for both `wparam == 0` and `wparam != 0`.
///
/// # Safety
/// When `lparam != 0`, it must address a live `NCCALCSIZE_PARAMS` (if `wparam != 0`) or `RECT`
/// (if `wparam == 0`) owned by the active `WM_NCCALCSIZE` dispatch for `window`.
pub(crate) unsafe fn handle_nccalcsize(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) -> ProcResult {
    if lparam == 0 {
        return ProcResult::Value(0);
    }
    let flags = userdata.window_state_lock().window_flags;
    if flags.intersects(
        WindowFlags::MARKER_BORDERLESS_FULLSCREEN | WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
    ) {
        return ProcResult::Value(0);
    }
    if flags.contains(WindowFlags::MARKER_DECORATIONS) {
        return ProcResult::DefWindowProc(wparam);
    }

    let mut r0 = if wparam != 0 {
        let params_ptr =
            std::ptr::with_exposed_provenance_mut::<NCCALCSIZE_PARAMS>(lparam as usize);
        // SAFETY: `wparam != 0` and `lparam != 0` guarantee a live `NCCALCSIZE_PARAMS`.
        unsafe { (&raw const (*params_ptr).rgrc[0]).read() }
    } else {
        let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
        // SAFETY: `wparam == 0` and `lparam != 0` guarantee a live `RECT`.
        unsafe { rect_ptr.read() }
    };

    let mut updated = false;
    // SAFETY: `IsZoomed` safely queries the maximized style bit on `window`.
    if unsafe { IsZoomed(window) != 0 } || is_maximized(window) {
        // SAFETY: queries the monitor containing the proposed maximized rect (fallback: window).
        let mut monitor = unsafe { MonitorFromRect(&r0, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() {
            // SAFETY: falls back to `window`'s nearest monitor when `r0` lies outside all displays.
            monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        }
        if !monitor.is_null() {
            if let Ok(info) = get_monitor_info(monitor) {
                let rc_monitor = info.monitorInfo.rcMonitor;
                let rc_work = info.monitorInfo.rcWork;
                r0 = rc_work;
                apply_autohide_taskbar_insets(&mut r0, autohide_taskbar_edges(rc_monitor, rc_work));
                updated = true;
            }
        }
    } else if flags.contains(WindowFlags::MARKER_UNDECORATED_SHADOW) {
        r0.top += 1;
        r0.bottom += 1;
        updated = true;
    }

    if updated {
        if wparam != 0 {
            let params_ptr =
                std::ptr::with_exposed_provenance_mut::<NCCALCSIZE_PARAMS>(lparam as usize);
            // SAFETY: raw field write into `NCCALCSIZE_PARAMS::rgrc[0]`.
            unsafe { (&raw mut (*params_ptr).rgrc[0]).write(r0) };
        } else {
            let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
            // SAFETY: raw write into the `WM_NCCALCSIZE` (`wparam == 0`) `RECT`.
            unsafe { rect_ptr.write(r0) };
        }
    }
    ProcResult::Value(0)
}
