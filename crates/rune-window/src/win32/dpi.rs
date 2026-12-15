//! Per-monitor DPI awareness, DPI queries, maximized frame overhang math, and `WM_DPICHANGED`.

use std::mem;
use std::sync::{Arc, Mutex, Once};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetDeviceCaps, GetMonitorInfoW, HMONITOR, LOGPIXELSX, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromRect, MonitorFromWindow, ReleaseDC,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI, PROCESS_PER_MONITOR_DPI_AWARE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetSystemMetrics, GetWindowRect, IsProcessDPIAware, IsZoomed,
    MINMAXINFO, SM_CXFRAME, SM_CXPADDEDBORDER, SM_CYFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOZORDER, SYSTEM_METRICS_INDEX, SetWindowPos, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT,
    WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
};

use crate::dpi::PhysicalSize;
use crate::window::WindowId;

use super::dll;
use super::event_loop::InternalEvent;
use super::state::{WindowFlags, WindowState};
use super::wndproc::{ProcResult, WindowData, should_refit_maximized_on_dpi_change};
use super::{WindowArea, is_maximized, loword};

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
                if !set_ctx(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool() {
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
        if !monitor.0.is_null() {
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
        if !IsProcessDPIAware().as_bool() {
            return BASE_DPI;
        }
        let hdc = GetDC(Some(hwnd));
        if hdc.0.is_null() {
            return BASE_DPI;
        }
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSX);
        ReleaseDC(Some(hwnd), hdc);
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
    (metric(SM_CXFRAME) + pad, metric(SM_CYFRAME) + pad)
}

/// Expands a monitor's work area (`rc_work`) outward by the maximized frame overhang `(frame_x, frame_y)`.
pub(crate) fn maximized_outer_rect(rc_work: RECT, frame_x: i32, frame_y: i32) -> RECT {
    let frame_x = frame_x.max(0);
    let frame_y = frame_y.max(0);
    RECT {
        left: rc_work.left - frame_x,
        top: rc_work.top - frame_y,
        right: rc_work.right + frame_x,
        bottom: rc_work.bottom + frame_y,
    }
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
    let new_dpi = u32::from(loword(wparam.0 as u32));
    let new_scale = dpi_to_scale_factor(new_dpi);
    // SAFETY: queries Win32 maximized state BEFORE acquiring `window_state_lock()`.
    let zoomed_before = unsafe { IsZoomed(window) }.as_bool();
    let (old_scale, allow_resize, flags) = {
        let mut state = userdata.window_state_lock();
        let old = state.scale_factor;
        state.set_scale_factor(new_scale);
        if (new_scale - old).abs() < f64::EPSILON {
            return;
        }
        let allow = state.fullscreen.is_none()
            && !state.window_flags().contains(WindowFlags::MAXIMIZED)
            && !zoomed_before;
        (old, allow, state.window_flags)
    };

    let rect_ptr = std::ptr::with_exposed_provenance::<RECT>(lparam.0 as usize);
    // SAFETY: `lparam` addresses a valid suggested `RECT` during `WM_DPICHANGED`.
    let suggested_rect = unsafe { rect_ptr.read() };

    let adjusted = flags.adjust_rect(window, suggested_rect).unwrap_or(suggested_rect);
    let margin_left = suggested_rect.left - adjusted.left;
    let margin_top = suggested_rect.top - adjusted.top;

    let Ok(old_inner_rect) = WindowArea::Inner.get_rect(window) else { return };
    let old_inner = PhysicalSize::new(
        (old_inner_rect.right - old_inner_rect.left).max(0) as u32,
        (old_inner_rect.bottom - old_inner_rect.top).max(0) as u32,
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
        let zoomed = unsafe { IsZoomed(window) }.as_bool();
        should_refit_maximized_on_dpi_change(cur_flags, in_fs, zoomed, false)
    };

    let (outer_rect, swp) = if still_maximized {
        // SAFETY: resolves target monitor from the OS suggested rect (fallback: window).
        let mut mon = unsafe { MonitorFromRect(&suggested_rect, MONITOR_DEFAULTTONEAREST) };
        if mon.0.is_null() {
            // SAFETY: fallback to window's current monitor.
            mon = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        }
        let mut info = MONITORINFO {
            cbSize: mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info.cbSize` is initialized and `mon` is non-null.
        let got_info = !mon.0.is_null() && unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool();
        let rect = if got_info {
            let (fx, fy) = maximized_frame_overhang(new_dpi);
            maximized_outer_rect(info.rcWork, fx, fy)
        } else {
            suggested_rect
        };
        (rect, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED)
    } else {
        let ul_x = suggested_rect.left + margin_left;
        let ul_y = suggested_rect.top + margin_top;
        let mut rect = RECT {
            left: ul_x,
            top: ul_y,
            right: ul_x + chosen_inner.width as i32,
            bottom: ul_y + chosen_inner.height as i32,
        };
        rect = cur_flags.adjust_rect(window, rect).unwrap_or(rect);
        if dragging_window {
            let mut cursor = POINT::default();
            // SAFETY: queries current cursor screen position to preserve drag grab ratio.
            if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
                let sug_w = (suggested_rect.right - suggested_rect.left) as f64;
                if sug_w > 0.0 {
                    let ratio = f64::from(cursor.x - suggested_rect.left) / sug_w;
                    let new_left = cursor.x - (f64::from(rect.right - rect.left) * ratio) as i32;
                    let bias = new_left - rect.left;
                    rect.left += bias;
                    rect.right += bias;
                }
            }
        }
        (rect, SWP_NOZORDER | SWP_NOACTIVATE)
    };

    // SAFETY: applies final DPI-scaled bounds to `window` without stealing focus.
    crate::win32::ignore(unsafe {
        SetWindowPos(
            window,
            None,
            outer_rect.left,
            outer_rect.top,
            outer_rect.right - outer_rect.left,
            outer_rect.bottom - outer_rect.top,
            swp,
        )
    });
}

/// Applies `content_aspect_ratio` or `resize_increments` clamping during `WM_SIZING`.
pub(crate) unsafe fn handle_sizing(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) -> ProcResult {
    fn snap_delta(value: i32, inc: i32) -> i32 {
        let half_one = inc / 2;
        half_one - (value - (inc - half_one)) % inc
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
        && lparam.0 != 0
        && (WMSZ_LEFT..=WMSZ_BOTTOMRIGHT).contains(&(wparam.0 as u32))
        && !is_maximized(window)
    {
        let (mut wr, mut cr) = (RECT::default(), RECT::default());
        // SAFETY: queries outer and client rects of live `window` on this UI thread.
        if unsafe { GetWindowRect(window, &mut wr).is_ok() && GetClientRect(window, &mut cr).is_ok() } {
            let chrome_w = ((wr.right - wr.left) - (cr.right - cr.left)).max(0);
            let chrome_h = ((wr.bottom - wr.top) - (cr.bottom - cr.top)).max(0);
            let min_c = min_size.map(|s| (s.width.max(1), s.height.max(1)));
            let max_c = max_size.map(|s| (s.width.max(1), s.height.max(1)));
            let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam.0 as usize);
            // SAFETY: `lparam` addresses a live `RECT` during `WM_SIZING`.
            let old = unsafe { rect_ptr.read() };
            let [left, top, right, bottom] = crate::platform::windows::adjust_win32_aspect_sizing_rect(
                [old.left, old.top, old.right, old.bottom],
                wparam.0 as u32,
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

    let rect_ptr = std::ptr::with_exposed_provenance_mut::<RECT>(lparam.0 as usize);
    // SAFETY: `lparam` addresses a live `RECT` during `WM_SIZING`.
    let mut rect = unsafe { rect_ptr.read() };
    let adj = flags.adjust_rect(window, rect).unwrap_or(rect);
    let deco_w = rect.left - adj.left + adj.right - rect.right;
    let deco_h = rect.top - adj.top + adj.bottom - rect.bottom;
    let (width, height) = (rect.right - rect.left - deco_w, rect.bottom - rect.top - deco_h);

    let mut dw = snap_delta(width, inc.width);
    let mut dh = snap_delta(height, inc.height);
    if let Some(min) = min_size {
        if width + dw < min.width {
            dw += min.width - (width + dw);
        }
        if height + dh < min.height {
            dh += min.height - (height + dh);
        }
    }
    if let Some(max) = max_size {
        if width + dw > max.width {
            dw -= (width + dw) - max.width;
        }
        if height + dh > max.height {
            dh -= (height + dh) - max.height;
        }
    }
    match wparam.0 as u32 {
        WMSZ_LEFT | WMSZ_BOTTOMLEFT | WMSZ_TOPLEFT => rect.left -= dw,
        WMSZ_RIGHT | WMSZ_BOTTOMRIGHT | WMSZ_TOPRIGHT => rect.right += dw,
        _ => {}
    }
    match wparam.0 as u32 {
        WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => rect.top -= dh,
        WMSZ_BOTTOM | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT => rect.bottom += dh,
        _ => {}
    }
    // SAFETY: writes updated snapped bounds back to `WM_SIZING` `RECT`.
    unsafe { rect_ptr.write(rect) };
    ProcResult::DefWindowProc(wparam)
}

/// Applies `min_size` and `max_size` outer track bounds during `WM_GETMINMAXINFO`.
pub(crate) unsafe fn handle_getminmaxinfo(window: HWND, lparam: LPARAM, userdata: &WindowData) {
    let mmi_ptr = std::ptr::with_exposed_provenance_mut::<MINMAXINFO>(lparam.0 as usize);
    let (flags, scale, min_size, max_size) = {
        let state = userdata.window_state_lock();
        (state.window_flags, state.scale_factor, state.min_size, state.max_size)
    };
    if let Some(min_size) = min_size {
        let outer = flags.adjust_size(window, min_size.to_physical::<u32>(scale));
        // SAFETY: `lparam` addresses a valid `MINMAXINFO`; raw field write avoids `&mut`.
        unsafe {
            (&raw mut (*mmi_ptr).ptMinTrackSize)
                .write(POINT { x: outer.width as i32, y: outer.height as i32 });
        }
    }
    if let Some(max_size) = max_size {
        let outer = flags.adjust_size(window, max_size.to_physical::<u32>(scale));
        // SAFETY: `lparam` addresses a valid `MINMAXINFO`; raw field write avoids `&mut`.
        unsafe {
            (&raw mut (*mmi_ptr).ptMaxTrackSize)
                .write(POINT { x: outer.width as i32, y: outer.height as i32 });
        }
    }
}