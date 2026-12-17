//! Atomic Win32 fullscreen transitions, `WM_WINDOWPOSCHANGING` monitor lock, and lazy COM taskbar helpers.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{self, size_of};
use std::ptr;
use std::sync::{Arc, Mutex};

use rune_core::com::{ComInterface, ComPtr, Guid, HResult, IUnknownVtbl, co_create};
use rune_win32::Win32::Foundation::{HWND, LPARAM, RECT};
use rune_win32::Win32::Graphics::Gdi::{
    CDS_FULLSCREEN, ChangeDisplaySettingsExW, InvalidateRgn, MONITOR_DEFAULTTONULL,
    MonitorFromRect,
};
use rune_win32::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetWindowPlacement, GetWindowRect, HWND_BOTTOM, HWND_NOTOPMOST,
    HWND_TOPMOST, MSG, PM_NOREMOVE, PeekMessageW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetWindowLongW, SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT, WINDOWPOS,
};
use rune_win32::core::BOOL;

use crate::monitor::MonitorNativeId;
use crate::window::Fullscreen;

use super::WindowArea;
use super::event_loop::SET_RETAIN_STATE_ON_SIZE_MSG_ID;
use super::monitor::{
    current_monitor, find_matching_devmode, get_monitor_info, monitor_handle_from_hmonitor,
};
use super::state::{FullscreenBounds, SavedWindow, WindowFlags, WindowState, clamp_u32_to_i32};
use super::wndproc::WindowData;

const CLSID_TASKBAR_LIST: Guid = Guid::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);

#[repr(C)]
#[allow(non_snake_case)]
struct ITaskbarListVtbl {
    base: IUnknownVtbl,
    HrInit: unsafe extern "system" fn(*mut c_void) -> HResult,
    AddTab: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    DeleteTab: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    ActivateTab: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    SetActiveAlt: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
}
struct ITaskbarList;
// SAFETY: `ITaskbarListVtbl` matches the canonical 8-slot `ITaskbarList` ABI.
unsafe impl ComInterface for ITaskbarList {
    type Vtbl = ITaskbarListVtbl;
    const IID: Guid = Guid::from_u128(0x56fdf342_fd6d_11d0_958a_006097c9a090);
}

#[repr(C)]
#[allow(non_snake_case)]
struct ITaskbarList2Vtbl {
    base: ITaskbarListVtbl,
    MarkFullscreenWindow: unsafe extern "system" fn(*mut c_void, HWND, BOOL) -> HResult,
}
struct ITaskbarList2;
// SAFETY: `ITaskbarList2Vtbl` matches the canonical 9-slot `ITaskbarList2` ABI.
unsafe impl ComInterface for ITaskbarList2 {
    type Vtbl = ITaskbarList2Vtbl;
    const IID: Guid = Guid::from_u128(0x602d4995_b13a_429b_a66e_1935e44f4317);
}

#[allow(clippy::manual_bits)]
const _: () = {
    assert!(size_of::<ITaskbarListVtbl>() == 8 * size_of::<usize>());
    assert!(size_of::<ITaskbarList2Vtbl>() == 9 * size_of::<usize>());
};

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances successful `CoInitializeEx` (`S_OK`/`S_FALSE`) on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Thread-local COM apartment + cached `ITaskbarList` / `ITaskbarList2`.
/// Field order guarantees COM pointers release strictly BEFORE `com_guard` runs `CoUninitialize`.
#[derive(Default)]
struct ThreadComState {
    taskbar_list: Option<ComPtr<ITaskbarList>>,
    taskbar_list2: Option<ComPtr<ITaskbarList2>>,
    com_guard: Option<ComGuard>,
}

thread_local! {
    static COM_STATE: RefCell<ThreadComState> = RefCell::new(ThreadComState::default());
}

fn ensure_com_initialized() -> bool {
    let initialized = COM_STATE.with(|slot| slot.borrow().com_guard.is_some());
    if initialized {
        return true;
    }
    // SAFETY: initializes single-threaded COM without legacy OLE1 DDE and with no TLS borrow held.
    let hr = HResult(unsafe {
        CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
    });
    let owned = match hr {
        HResult::S_OK | HResult::S_FALSE => true,
        HResult::RPC_E_CHANGED_MODE => false,
        _ => return false,
    };
    let redundant = COM_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        if state.com_guard.is_none() {
            state.com_guard = Some(ComGuard(owned));
            false
        } else {
            owned
        }
    });
    if redundant {
        // SAFETY: balances redundant re-entrant `CoInitializeEx` outside TLS borrow.
        unsafe { CoUninitialize() };
    }
    true
}

/// Restores default desktop display settings after leaving or dropping exclusive fullscreen.
pub(crate) fn restore_exclusive_display_mode() {
    // SAFETY: restores default desktop display settings.
    crate::win32::ignore(unsafe {
        ChangeDisplaySettingsExW(ptr::null(), ptr::null(), ptr::null_mut(), CDS_FULLSCREEN, ptr::null())
    });
}

/// Lazily initializes `ITaskbarList` and adds or removes `hwnd` from the Windows taskbar.
pub(crate) unsafe fn set_skip_taskbar(hwnd: HWND, skip: bool) {
    if !ensure_com_initialized() { return; }
    let cached = COM_STATE.with(|slot| slot.borrow().taskbar_list.clone());
    let tb = match cached {
        Some(tb) => tb,
        None => {
            // SAFETY: standard COM activation of `CLSID_TaskbarList` with no TLS borrow held.
            let Ok(tb) = (unsafe { co_create::<ITaskbarList>(&CLSID_TASKBAR_LIST, CLSCTX_ALL) })
            else { return };
            // SAFETY: `tb` was freshly created on this thread; no TLS borrow is held.
            if unsafe { (tb.vtbl().HrInit)(tb.as_raw()) }.is_err() { return; }
            let retired = COM_STATE.with(|slot| slot.borrow_mut().taskbar_list.replace(tb.clone()));
            drop(retired);
            tb
        }
    };
    // SAFETY: `tb` is initialized and no TLS borrow is held.
    crate::win32::ignore(unsafe { if skip { (tb.vtbl().DeleteTab)(tb.as_raw(), hwnd) } else { (tb.vtbl().AddTab)(tb.as_raw(), hwnd) } });
}

/// Lazily initializes `ITaskbarList2` and marks/unmarks `hwnd` as fullscreen for shell z-order.
pub(crate) unsafe fn taskbar_mark_fullscreen(hwnd: HWND, fullscreen: bool) {
    if !ensure_com_initialized() { return; }
    let cached = COM_STATE.with(|slot| slot.borrow().taskbar_list2.clone());
    let tb = match cached {
        Some(tb) => tb,
        None => {
            // SAFETY: standard COM activation of `ITaskbarList2` with no TLS borrow held.
            let Ok(tb) = (unsafe { co_create::<ITaskbarList2>(&CLSID_TASKBAR_LIST, CLSCTX_ALL) })
            else { return };
            // SAFETY: `tb` was freshly created on this thread; no TLS borrow is held.
            if unsafe { (tb.vtbl().base.HrInit)(tb.as_raw()) }.is_err() { return; }
            let retired = COM_STATE.with(|slot| slot.borrow_mut().taskbar_list2.replace(tb.clone()));
            drop(retired);
            tb
        }
    };
    // SAFETY: `tb` is initialized and no TLS borrow is held.
    crate::win32::ignore(unsafe { (tb.vtbl().MarkFullscreenWindow)(tb.as_raw(), hwnd, i32::from(fullscreen)) });
}

/// Whether leaving fullscreen can restore the saved outer rect in one atomic `SetWindowPos`.
pub(crate) fn can_restore_rect_directly(show_cmd: u32, rect: RECT, monitor_exists: bool) -> bool {
    show_cmd != SW_SHOWMAXIMIZED as u32
        && show_cmd != SW_SHOWMINIMIZED as u32
        && rect.right > rect.left
        && rect.bottom > rect.top
        && monitor_exists
}

/// Applies fullscreen style and bounds atomically in one synchronous `SetWindowPos(..., SWP_FRAMECHANGED)`.
pub(crate) fn apply_fullscreen_diff(
    mut old: WindowFlags,
    window: HWND,
    mut new: WindowFlags,
    bounds: FullscreenBounds,
) {
    old = old.mask();
    new = new.mask();

    let z_changed =
        (old ^ new).intersects(WindowFlags::ALWAYS_ON_TOP | WindowFlags::ALWAYS_ON_BOTTOM);
    let (insert_after, z_flag) = if z_changed {
        let after = match (
            new.contains(WindowFlags::ALWAYS_ON_TOP),
            new.contains(WindowFlags::ALWAYS_ON_BOTTOM),
        ) {
            (true, false) => HWND_TOPMOST,
            (false, false) => HWND_NOTOPMOST,
            (false, true) => HWND_BOTTOM,
            (true, true) => unreachable!("window cannot be both top and bottom"),
        };
        (after, 0)
    } else {
        (ptr::null_mut(), SWP_NOZORDER)
    };

    let (style, style_ex) = new.to_window_styles();
    let entering = new.intersects(
        WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN | WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
    );
    let activate_flag = if entering { 0 } else { SWP_NOACTIVATE };

    // SAFETY: synchronous style + placement update on `window` owned by this UI thread.
    unsafe {
        crate::win32::ignore(SendMessageW(
            window,
            SET_RETAIN_STATE_ON_SIZE_MSG_ID.get(),
            1,
            0,
        ));
        if !new.contains(WindowFlags::MINIMIZED) {
            SetWindowLongW(window, GWL_STYLE, style as i32);
            SetWindowLongW(window, GWL_EXSTYLE, style_ex as i32);
        }

        match bounds {
            FullscreenBounds::Rect(r) => {
                crate::win32::ignore(SetWindowPos(
                    window,
                    insert_after,
                    r.left,
                    r.top,
                    r.right.saturating_sub(r.left),
                    r.bottom.saturating_sub(r.top),
                    z_flag | activate_flag | SWP_FRAMECHANGED,
                ));
            }
            FullscreenBounds::Restore(saved) => {
                let monitor_exists =
                    !MonitorFromRect(&saved.rect, MONITOR_DEFAULTTONULL).is_null();
                if can_restore_rect_directly(saved.placement.showCmd, saved.rect, monitor_exists) {
                    crate::win32::ignore(SetWindowPos(
                        window,
                        insert_after,
                        saved.rect.left,
                        saved.rect.top,
                        saved.rect.right.saturating_sub(saved.rect.left),
                        saved.rect.bottom.saturating_sub(saved.rect.top),
                        z_flag | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    ));
                } else {
                    crate::win32::ignore(SetWindowPlacement(window, &saved.placement));
                    crate::win32::ignore(SetWindowPos(
                        window,
                        insert_after,
                        0,
                        0,
                        0,
                        0,
                        z_flag | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    ));
                }
            }
            FullscreenBounds::FrameOnly => {
                crate::win32::ignore(SetWindowPos(
                    window,
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    z_flag | SWP_NOMOVE | SWP_NOSIZE | activate_flag | SWP_FRAMECHANGED,
                ));
            }
        }

        crate::win32::ignore(SendMessageW(
            window,
            SET_RETAIN_STATE_ON_SIZE_MSG_ID.get(),
            0,
            0,
        ));
    }
}

/// Executes the full UI-thread fullscreen transition before marking fullscreen on `ITaskbarList2`.
pub(crate) fn apply_fullscreen_transition(
    window: HWND,
    window_state: &Arc<Mutex<WindowState>>,
    old_fullscreen: Option<Fullscreen>,
    fullscreen: Option<Fullscreen>,
) {
    match (&old_fullscreen, &fullscreen) {
        (_, Some(Fullscreen::Exclusive(video_mode))) => {
            let mon = video_mode.monitor();
            if let MonitorNativeId::Windows { hmonitor, .. } = *mon.native_id_info() {
                let target = crate::monitor::VideoModeInfo {
                    size: video_mode.size(),
                    bit_depth: video_mode.bit_depth(),
                    refresh_rate_millihertz: video_mode.refresh_rate_millihertz(),
                };
                if let Some((info, devmode)) =
                    find_matching_devmode(std::ptr::with_exposed_provenance_mut::<c_void>(hmonitor as usize), target)
                {
                    // SAFETY: `szDevice` is NUL-terminated UTF-16 and `devmode` is from `EnumDisplaySettingsExW`.
                    crate::win32::ignore(unsafe {
                        ChangeDisplaySettingsExW(
                            info.szDevice.as_ptr(),
                            &devmode,
                            ptr::null_mut(),
                            CDS_FULLSCREEN,
                            ptr::null(),
                        )
                    });
                }
            }
        }
        (Some(Fullscreen::Exclusive(_)), _) => {
            // SAFETY: restores default desktop display settings.
            crate::win32::ignore(unsafe {
                ChangeDisplaySettingsExW(ptr::null(), ptr::null(), ptr::null_mut(), CDS_FULLSCREEN, ptr::null())
            });
        }
        _ => {}
    }

    let mut msg = MSG::default();
    // SAFETY: peeks without removing to release DWM fullscreen lock before changing styles.
    crate::win32::ignore(unsafe { PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE) });

    let bounds = match &fullscreen {
        Some(fs) => {
            if old_fullscreen.is_none() {
                let mut placement = WINDOWPLACEMENT {
                    length: mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                let mut rect = RECT::default();
                // SAFETY: captures both `WINDOWPLACEMENT` and outer `RECT` before touching styles.
                unsafe {
                    crate::win32::ignore(GetWindowPlacement(window, &mut placement));
                    crate::win32::ignore(GetWindowRect(window, &mut rect));
                }
                window_state.lock().unwrap_or_else(|e| e.into_inner()).saved_window =
                    Some(SavedWindow { placement, rect });
            }
            let monitor = match fs {
                Fullscreen::Exclusive(vm) => vm.monitor(),
                Fullscreen::Borderless(Some(mon)) => mon.clone(),
                Fullscreen::Borderless(None) => current_monitor(window),
            };
            let pos = monitor.position();
            let size = monitor.size();
            FullscreenBounds::Rect(RECT {
                left: pos.x,
                top: pos.y,
                right: pos.x.saturating_add(clamp_u32_to_i32(size.width)),
                bottom: pos.y.saturating_add(clamp_u32_to_i32(size.height)),
            })
        }
        None => window_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .saved_window
            .take()
            .map_or(FullscreenBounds::FrameOnly, FullscreenBounds::Restore),
    };

    WindowState::set_fullscreen_flags(
        window_state.lock().unwrap_or_else(|e| e.into_inner()),
        window,
        bounds,
        |f| {
            f.set(
                WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
                matches!(fullscreen, Some(Fullscreen::Exclusive(_))),
            );
            f.set(
                WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
                matches!(fullscreen, Some(Fullscreen::Borderless(_))),
            );
        },
    );

    // SAFETY: mark fullscreen with taskbar AFTER styles and bounds are final.
    unsafe {
        taskbar_mark_fullscreen(window, fullscreen.is_some());
        crate::win32::ignore(InvalidateRgn(window, ptr::null_mut(), 0));
    }
}

/// Computes the proposed outer rectangle for `WM_WINDOWPOSCHANGING` without overflowing signed
/// `i32` coordinates or applying negative `WINDOWPOS` extents.
pub(crate) fn proposed_windowpos_rect(
    wp_x: i32,
    wp_y: i32,
    wp_cx: i32,
    wp_cy: i32,
    flags: u32,
    current_outer: impl FnOnce() -> Option<RECT>,
) -> Option<RECT> {
    let nomove = (flags & SWP_NOMOVE) != 0;
    let nosize = (flags & SWP_NOSIZE) != 0;
    let cx = wp_cx.max(0);
    let cy = wp_cy.max(0);
    match (nomove, nosize) {
        (true, true) => None,
        (false, false) => Some(RECT {
            left: wp_x,
            top: wp_y,
            right: wp_x.saturating_add(cx),
            bottom: wp_y.saturating_add(cy),
        }),
        (true, false) => current_outer().map(|cur| RECT {
            left: cur.left,
            top: cur.top,
            right: cur.left.saturating_add(cx),
            bottom: cur.top.saturating_add(cy),
        }),
        (false, true) => current_outer().map(|cur| {
            let width = (i64::from(cur.right) - i64::from(cur.left)).max(0);
            let height = (i64::from(cur.bottom) - i64::from(cur.top)).max(0);
            let clamp_edge = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            RECT {
                left: wp_x,
                top: wp_y,
                right: clamp_edge(i64::from(wp_x) + width),
                bottom: clamp_edge(i64::from(wp_y) + height),
            }
        }),
    }
}

/// Keeps fullscreen windows snapped to their monitor during `WM_WINDOWPOSCHANGING`.
pub(crate) unsafe fn handle_windowposchanging(window: HWND, lparam: LPARAM, userdata: &WindowData) {
    if lparam == 0 {
        return;
    }
    let fullscreen = userdata.window_state_lock().fullscreen.clone();
    let Some(fullscreen) = fullscreen else { return };
    let wp_ptr = std::ptr::with_exposed_provenance_mut::<WINDOWPOS>(lparam as usize);
    // SAFETY: `lparam` is non-null (checked above) and points to a valid `WINDOWPOS` during `WM_WINDOWPOSCHANGING`.
    let wp = unsafe { wp_ptr.read() };

    let new_rect = proposed_windowpos_rect(wp.x, wp.y, wp.cx, wp.cy, wp.flags, || {
        WindowArea::Outer.get_rect(window).ok()
    });

    let Some(new_rect) = new_rect else { return };
    // SAFETY: queries monitor covering `new_rect`.
    let new_mon = unsafe { MonitorFromRect(&new_rect, MONITOR_DEFAULTTONULL) };
    let write_monitor_rect = |r: RECT| {
        // SAFETY: raw field writes to `WINDOWPOS` avoid creating `&mut` over OS memory.
        unsafe {
            (&raw mut (*wp_ptr).x).write(r.left);
            (&raw mut (*wp_ptr).y).write(r.top);
            (&raw mut (*wp_ptr).cx).write(r.right.saturating_sub(r.left));
            (&raw mut (*wp_ptr).cy).write(r.bottom.saturating_sub(r.top));
        }
    };
    match fullscreen {
        Fullscreen::Borderless(fs_mon) => {
            let current_hmon = fs_mon.as_ref().and_then(|m| match *m.native_id_info() {
                MonitorNativeId::Windows { hmonitor, .. } => Some(std::ptr::with_exposed_provenance_mut::<c_void>(hmonitor as usize)),
                _ => None,
            });
            if !new_mon.is_null() && current_hmon != Some(new_mon) {
                if let Ok(info) = get_monitor_info(new_mon) {
                    write_monitor_rect(info.monitorInfo.rcMonitor);
                }
                let updated = monitor_handle_from_hmonitor(new_mon);
                let mut state = userdata.window_state_lock();
                if let Some(Fullscreen::Borderless(slot)) = &mut state.fullscreen {
                    *slot = Some(updated);
                }
            }
        }
        Fullscreen::Exclusive(vm) => {
            if let MonitorNativeId::Windows { hmonitor, .. } = *vm.monitor().native_id_info() {
                if let Ok(info) = get_monitor_info(std::ptr::with_exposed_provenance_mut::<c_void>(hmonitor as usize)) {
                    write_monitor_rect(info.monitorInfo.rcMonitor);
                }
            }
        }
    }
}