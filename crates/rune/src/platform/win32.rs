//! Win32 pieces winit 0.30 doesn't expose, for overlays.

use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

mod aspect_ratio;
pub(crate) mod backdrop;
mod clicks;
mod cloak;
pub(crate) mod dark_mode;
pub(crate) mod dcomp_handover;
pub(crate) mod dib;
pub(crate) mod direct_manipulation;
mod dpi_drag;
pub(crate) mod drop_target;
mod frame;
mod hide_now;
pub(crate) mod jump_list;
pub(crate) mod layered;
mod minmaxinfo;
mod nccalcsize;
pub(crate) mod occlusion;
pub(crate) mod opacity;
mod overlay_window;
mod placement;
pub(crate) mod popup;
pub(crate) mod press_point;
mod pointer;
#[cfg(not(feature = "segmenter-dictionaries"))]
pub(crate) use rune_text::segmenter;
pub(crate) mod session_lock;
pub(crate) mod taskbar;
pub(crate) mod touch_input;
#[cfg(test)]
mod maximize_no_activate_tests;
mod window_options;
pub(crate) mod winrt;

pub(crate) use aspect_ratio::AspectRatio;
pub(crate) use cloak::{Cloak, set_cloaked};
#[cfg(test)]
pub(crate) use dpi_drag::{
    MODAL_TICK_INTERVAL_MS, ModalTickEffect, ModalTickEvent, ModalTickState, step_modal_tick,
};
pub(crate) use dpi_drag::ModalDemand;
pub(crate) use dpi_drag::follow_suggested_rect;
pub(crate) use dpi_drag::in_size_move;
pub(crate) use dpi_drag::register_resize_sync;
pub(crate) use dpi_drag::run_in_paint;
pub(crate) use dpi_drag::set_modal_tick_demand;
pub(crate) use dpi_drag::set_resize_sync_active;
pub(crate) use dpi_drag::take_resize_sync_signal;
pub(crate) use frame::CustomFrame;
pub(crate) use frame::DragHitSync;
pub(crate) use frame::DragRegions;
pub(crate) use frame::has_window_menu;
pub(crate) use frame::request_inner_size;
pub(crate) use frame::window_menu;
pub(crate) use hide_now::hide_now;
pub(crate) use overlay_window::{OverlayWindow, is_overlay};
pub(crate) use placement::{
    apply_window_frame, is_minimized_from_maximized, outer_size, restore_frame, restore_minimized,
    set_outer_frame, window_placement_rects,
};
pub(crate) use window_options::{
    apply_hwnd_skip_taskbar, apply_hwnd_styles, apply_window_skip_taskbar, apply_window_styles,
    configure_window, set_exclude_from_capture, set_hwnd_exclude_from_capture,
};

/// Whether this process is running under Wine or Proton (`ntdll.dll` exports `wine_get_version`).
/// Called only on DirectComposition error paths to add a hint — never at launch.
#[allow(unsafe_code)]
pub(crate) fn running_under_wine() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    const NTDLL: [u16; 10] = [
        b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16,
        b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    // SAFETY: `ntdll.dll` is already loaded in every Windows/Wine process; `GetModuleHandleW`
    // does not load any DLL and `GetProcAddress` only inspects its export table.
    unsafe {
        let ntdll = GetModuleHandleW(NTDLL.as_ptr());
        !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
    }
}

/// Loads a Windows system DLL from System32 only, never from the application directory or CWD,
/// caching successful `HMODULE` handles process-wide by ASCII-lowercased filename.
/// Rejects names containing path separators, drive prefixes, or embedded NULs.
/// Callers must not pass the returned handle to `FreeLibrary`.
pub(crate) fn load_system_dll(name: &str) -> windows_sys::Win32::Foundation::HMODULE {
    rune_gpu::d3d11_interop::load_system_dll(name).map_or(std::ptr::null_mut(), |h| h.0)
}

pub(crate) fn hwnd(window: &winit::window::Window) -> Option<HWND> {
    let RawWindowHandle::Win32(h) = window.window_handle().ok()?.as_raw() else { return None };
    Some(h.hwnd.get() as HWND)
}

/// Whether `hwnd` currently identifies an existing Win32 window (`IsWindow != 0`).
#[allow(unsafe_code)]
pub(crate) fn is_live_hwnd(hwnd: HWND) -> bool {
    // SAFETY: `IsWindow` is a read-only Win32 query that safely accepts any `HWND` (including
    // null or already-destroyed handles) without sending messages or dereferencing pointers.
    !hwnd.is_null() && unsafe { IsWindow(hwnd) != 0 }
}

/// Whether `window`'s native Win32 handle still identifies a live window (`IsWindow != 0`).
pub(crate) fn is_live_window(window: &winit::window::Window) -> bool {
    hwnd(window).is_some_and(is_live_hwnd)
}

/// Whether `window`'s native Win32 handle currently has `WS_VISIBLE` set.
#[allow(unsafe_code)]
pub(crate) fn is_visible(window: &winit::window::Window) -> bool {
    // SAFETY: `IsWindowVisible` is a read-only Win32 query on a live top-level window.
    hwnd(window).is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) != 0 })
}

/// Brings a visible `window` to the top of its z-order band without activating it or stealing
/// keyboard focus (`SetWindowPos(HWND_TOP, SWP_NOACTIVATE)`).
#[allow(unsafe_code)]
pub(crate) fn raise_without_focus(window: &winit::window::Window) -> bool {
    let Some(hwnd) = hwnd(window) else { return false };
    // SAFETY: `hwnd` is a live top-level window owned by this thread; `IsWindowVisible` is a
    // read-only query and `SetWindowPos` with `HWND_TOP` + `SWP_NOACTIVATE` raises without
    // moving, resizing, showing, or activating the window.
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            return false;
        }
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) != 0
    }
}

/// Top-level `HWND` visually frontmost at desktop physical pixel `(sx, sy)` via
/// `WindowFromPoint` + `GetAncestor(..., GA_ROOT)`, or `None` when no interactive window lies
/// under the point.
#[allow(unsafe_code)]
pub(crate) fn top_window_at(sx: i32, sy: i32) -> Option<u64> {
    // SAFETY: `WindowFromPoint` and `GetAncestor` are read-only Win32 queries called on the UI
    // thread with a by-value `POINT` and a handle returned by the OS.
    unsafe {
        let hit = WindowFromPoint(POINT { x: sx, y: sy });
        if hit.is_null() {
            return None;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let top = if root.is_null() { hit } else { root };
        (!top.is_null()).then_some(top as usize as u64)
    }
}

/// Atomically updates an overlay window's physical desktop origin and size in one `SetWindowPos`.
#[allow(unsafe_code)]
pub(crate) fn set_window_rect(window: &winit::window::Window, origin: (i32, i32), size: (u32, u32)) {
    let Some(hwnd) = hwnd(window) else { return };
    // SAFETY: live window owned by this thread; `SWP_NOZORDER | SWP_NOACTIVATE` moves and resizes atomically.
    unsafe {
        SetWindowPos(hwnd, std::ptr::null_mut(), origin.0, origin.1, size.0.max(1) as i32, size.1.max(1) as i32, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// DWM's monotonically increasing desktop composition count (`DWM_TIMING_INFO::cFrame`), or
/// `None` when DWM timing is unavailable.
#[allow(unsafe_code)]
pub(crate) fn dwm_composed_frame() -> Option<u64> {
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    // SAFETY: plain out-parameter with `cbSize` set; `hwnd` must be NULL on Windows 8.1+.
    unsafe {
        let mut t: DWM_TIMING_INFO = std::mem::zeroed();
        t.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        (DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut t) >= 0).then_some(t.cFrame)
    }
}

/// When the display shows its next refresh after `now`, from DWM's timing (`now` plus a 60 Hz
/// frame when DWM won't say).
#[allow(unsafe_code)]
pub(crate) fn next_vblank(now: std::time::Instant) -> std::time::Instant {
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    // The first ask comes from the window's first frame, as DWM shows the window: the query then
    // waits on DWM for 2-2.5 ms, in front of the first input. A refresh from now does for that one.
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return now + std::time::Duration::from_micros(16_667);
    }
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    // SAFETY: plain out-parameters.
    unsafe {
        let mut t: DWM_TIMING_INFO = std::mem::zeroed();
        t.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        let (mut qpc, mut freq) = (0i64, 0i64);
        if DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut t) < 0 || t.qpcRefreshPeriod == 0
            || QueryPerformanceCounter(&mut qpc) == 0 || QueryPerformanceFrequency(&mut freq) == 0 || freq <= 0 {
            return now + std::time::Duration::from_micros(16_667);
        }
        let (period, last) = (t.qpcRefreshPeriod as i64, t.qpcVBlank as i64);
        let next = last + ((qpc - last) / period + 1) * period;
        now + std::time::Duration::from_nanos(((next - qpc).max(0) as i128 * 1_000_000_000 / freq as i128) as u64)
    }
}

/// The window's display vblank grid from `DwmGetCompositionTimingInfo` and `monitor_mhz`,
/// following Chromium's `VSyncProviderWin` validation and mixed-rate monitor rules.
#[allow(unsafe_code)]
pub(crate) fn vsync_grid(
    now: std::time::Instant,
    monitor_mhz: Option<u32>,
    previous: Option<crate::window::poll_pace::VSyncGrid>,
) -> Option<crate::window::poll_pace::VSyncGrid> {
    use windows_sys::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    // SAFETY: plain out-parameters.
    let dwm = unsafe {
        let mut t: DWM_TIMING_INFO = std::mem::zeroed();
        t.cbSize = size_of::<DWM_TIMING_INFO>() as u32;
        let (mut qpc, mut freq) = (0i64, 0i64);
        if DwmGetCompositionTimingInfo(std::ptr::null_mut(), &mut t) >= 0
            && QueryPerformanceCounter(&mut qpc) != 0
            && QueryPerformanceFrequency(&mut freq) != 0
        {
            crate::window::poll_pace::dwm_grid_from_raw(
                now,
                qpc,
                freq,
                t.qpcVBlank,
                t.qpcRefreshPeriod,
                t.rateRefresh.uiNumerator,
                t.rateRefresh.uiDenominator,
            )
        } else {
            None
        }
    };
    crate::window::poll_pace::resolve_grid(dwm, monitor_mhz, previous, now)
}

/// Whether a screen reader is running (`SPI_GETSCREENREADER`).
#[allow(unsafe_code)]
pub(crate) fn screen_reader() -> bool {
    let mut on = 0i32;
    // SAFETY: SPI_GETSCREENREADER writes one BOOL.
    unsafe { SystemParametersInfoW(SPI_GETSCREENREADER, 0, (&raw mut on).cast(), 0) != 0 && on != 0 }
}

/// Whether the system asks `window` to paint part of itself again (an update region): it threw
/// away what the window showed, as when a window covered whole comes back.
#[allow(unsafe_code)]
pub(crate) fn repaint_owed(window: &winit::window::Window) -> bool {
    use windows_sys::Win32::Graphics::Gdi::GetUpdateRect;
    let Some(hwnd) = hwnd(window) else { return false };
    // SAFETY: a live window this thread owns; no rectangle asked for.
    unsafe { GetUpdateRect(hwnd, std::ptr::null_mut(), 0) != 0 }
}

/// Raises D3D12's "D3D Background Thread"s, once, from idle priority to below normal, on a thread of
/// its own. D3D12 starts them at idle priority (base 1) for the driver's shader work, and a thread
/// has to run to end: on a busy machine they sat Ready, never scheduled, after the process was
/// ended (a kill, the uninstaller closing running copies), keeping it alive for seconds, once
/// 106 s. Called once a first GPU frame is done; a second pass 2 s later takes any D3D12 started
/// since. Returns how many it raised.
pub(crate) fn unidle_d3d_threads_soon() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| { std::thread::Builder::new().name("rune-unidle".into()).spawn(|| { unidle_d3d_threads(); std::thread::sleep(std::time::Duration::from_secs(2)); unidle_d3d_threads(); }).ok(); });
}

/// This process's threads by name and priority, counted (`name (priority) xN`, unnamed ones as
/// `?`), for saying what a quit waits on.
#[allow(unsafe_code)]
pub(crate) fn threads_summary() -> String {
    let mut seen: Vec<(String, i32, usize)> = Vec::new();
    for_each_own_thread(|thread| {
        let name = thread_name(thread).filter(|n| !n.is_empty()).unwrap_or_else(|| "?".into());
        // SAFETY: a thread handle `for_each_own_thread` opened for querying.
        let priority = unsafe { windows_sys::Win32::System::Threading::GetThreadPriority(thread) };
        match seen.iter_mut().find(|(n, p, _)| *n == name && *p == priority) {
            Some(s) => s.2 += 1,
            None => seen.push((name, priority, 1)),
        }
    });
    use std::fmt::Write as _;
    let mut out = String::with_capacity(seen.len().saturating_mul(24));
    for (i, (n, p, c)) in seen.iter().enumerate() {
        if i > 0 { out.push_str(", "); }
        if *c > 1 { write!(out, "{n} ({p}) x{c}").ok(); } else { write!(out, "{n} ({p})").ok(); }
    }
    out
}

/// Raises this process's threads whose name passes `named` and whose priority is under `floor` to
/// `floor` (a `THREAD_PRIORITY_*`); returns how many. Walks only this process's threads.
#[allow(unsafe_code)]
pub fn raise_threads(named: impl Fn(&str) -> bool, floor: i32) -> usize {
    use windows_sys::Win32::System::Threading::{GetThreadPriority, SetThreadPriority};
    let mut raised = 0;
    for_each_own_thread(|thread| {
        // SAFETY: a thread handle `for_each_own_thread` opened for querying and setting.
        unsafe {
            if GetThreadPriority(thread) < floor && thread_name(thread).is_some_and(|n| named(&n)) && SetThreadPriority(thread, floor) != 0 {
                raised += 1;
            }
        }
    });
    raised
}

fn unidle_d3d_threads() -> usize {
    raise_threads(|name| name.starts_with("D3D Background Thread"), windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL)
}

/// Calls `f` with a handle to each of this process's threads, open for querying and setting its
/// priority, walking this process's own thread list (`NtGetNextThread`). A Toolhelp snapshot lists
/// every thread on the machine: 67-75 ms a walk on a busy one, twice per launch.
#[allow(unsafe_code)]
fn for_each_own_thread(mut f: impl FnMut(windows_sys::Win32::Foundation::HANDLE)) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION};
    type NextThread = unsafe extern "system" fn(HANDLE, HANDLE, u32, u32, u32, *mut HANDLE) -> i32;
    static NEXT: std::sync::OnceLock<Option<NextThread>> = std::sync::OnceLock::new();
    // SAFETY: ntdll is loaded in every process; NtGetNextThread has this signature since Vista.
    let next = *NEXT.get_or_init(|| unsafe {
        let ntdll = GetModuleHandleW(windows_sys::core::w!("ntdll.dll"));
        if ntdll.is_null() { return None; }
        GetProcAddress(ntdll, c"NtGetNextThread".as_ptr().cast()).map(|p| std::mem::transmute::<_, NextThread>(p))
    });
    let Some(next) = next else { return };
    let mut prev: HANDLE = std::ptr::null_mut();
    loop {
        let mut thread: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's pseudo-handle and the last thread handle it returned (or none);
        // each handle it returns is closed once the next is taken.
        let status = unsafe { next(GetCurrentProcess(), prev, THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_INFORMATION, 0, 0, &mut thread) };
        // SAFETY: `prev` is a non-null thread handle returned by the prior `NtGetNextThread` call and is closed once here.
        if !prev.is_null() { unsafe { CloseHandle(prev) }; }
        if status < 0 || thread.is_null() { return; }
        f(thread);
        prev = thread;
    }
}

/// A thread's description (`SetThreadDescription`), if it has one.
#[allow(unsafe_code)]
fn thread_name(thread: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    let mut desc = std::ptr::null_mut();
    // SAFETY: a live thread handle; the description is read to its NUL and freed with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut desc) < 0 || desc.is_null() { return None; }
        let len = (0..).take_while(|&i| *desc.add(i) != 0).count();
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(desc, len));
        LocalFree(desc.cast());
        Some(name)
    }
}

/// Drops the paint the system still owes `window`, which the loop just painted itself.
#[allow(unsafe_code)]
pub(crate) fn drop_paint(window: &winit::window::Window) {
    use windows_sys::Win32::Graphics::Gdi::{RDW_NOINTERNALPAINT, RedrawWindow};
    let Some(hwnd) = hwnd(window) else { return };
    // SAFETY: a live window this thread owns; no region or rectangle.
    unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_NOINTERNALPAINT) };
}

#[allow(unsafe_code)]
pub(crate) fn pointer_position() -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: `p` is a valid, aligned local `POINT` out-parameter.
    (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
}

#[allow(unsafe_code)]
fn last_error() -> String {
    // SAFETY: reads this thread's last Win32 error.
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    format!("Win32 error {code}")
}

/// Converts a Win32 `RECT` (`left`, `top`, `right`, `bottom`) into `(origin, size)` in
/// physical desktop pixels, clamping negative spans to zero without `i32` overflow.
pub(crate) fn rect_to_work_area(left: i32, top: i32, right: i32, bottom: i32) -> ((i32, i32), (u32, u32)) {
    let width = (i64::from(right) - i64::from(left)).max(0) as u32;
    let height = (i64::from(bottom) - i64::from(top)).max(0) as u32;
    ((left, top), (width, height))
}

/// `monitor`'s work area (excluding its taskbar and docked app bars) as `(origin, size)` in
/// physical desktop pixels, matching `Display::position` and `Display::size`.
#[allow(unsafe_code)]
pub(crate) fn work_area(monitor: &winit::monitor::MonitorHandle) -> Option<((i32, i32), (u32, u32))> {
    use winit::platform::windows::MonitorHandleExtWindows;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    // SAFETY: MONITORINFO is plain data; all zeros is valid before cbSize is set.
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: GetMonitorInfoW fills `info`, whose cbSize says which struct it is.
    (unsafe { GetMonitorInfoW(monitor.hmonitor() as _, &mut info) } != 0)
        .then(|| rect_to_work_area(info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom))
}

/// Destroys this thread's windows at once, for a fast exit: each gets the default window procedure
/// first, so neither winit's nor a subclass runs while the process is ending.
#[allow(unsafe_code)]
pub(crate) fn destroy_own_windows() {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumThreadWindows;
    use windows_sys::core::BOOL;
    unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the Vec `destroy_own_windows` passes, alive for the enumeration.
        unsafe { (*(list as *mut Vec<HWND>)).push(hwnd) };
        TRUE
    }
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: this thread's own top-level windows; each is destroyed by the thread that made it.
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(add), (&raw mut windows) as LPARAM);
    }
    for hwnd in windows { destroy(hwnd); }
}

/// Destroys `window` at once, for the last window of an app that ends fast (`Host::close`):
/// what's left of the quit runs without it.
pub(crate) fn destroy_window_now(window: &winit::window::Window) {
    if let Some(hwnd) = hwnd(window) { destroy(hwnd); }
}

/// Destroys `hwnd` with the default window procedure in place, so neither winit's nor a subclass
/// runs while the process is ending.
#[allow(unsafe_code)]
fn destroy(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow, GWLP_WNDPROC, SetWindowLongPtrW};
    // SAFETY: a window of this thread's; nothing of this process's uses it after.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, DefWindowProcW as *const () as usize as isize);
        DestroyWindow(hwnd);
    }
}
