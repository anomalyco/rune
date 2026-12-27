//! Win32 monitor enumeration, geometry, DPI scale, and display mode queries.

use std::collections::BTreeSet;
use std::{io, mem, ptr};

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use rune_win32::Win32::Graphics::Gdi::{
    DEVMODEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS,
    EnumDisplayMonitors, EnumDisplaySettingsExW, GetMonitorInfoW, HDC, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW,
    MonitorFromPoint, MonitorFromWindow,
};
use rune_win32::core::BOOL;

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

use super::decode_wide;
use super::dpi::{BASE_DPI, dpi_to_scale_factor, get_monitor_dpi};

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _place: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let ptr = std::ptr::with_exposed_provenance_mut::<Vec<HMONITOR>>(data as usize);
    // SAFETY: `EnumDisplayMonitors` passes the live `&mut Vec<HMONITOR>` synchronously on this thread.
    unsafe { (*ptr).push(hmonitor) };
    1
}

/// Enumerates all attached Win32 display monitors.
pub(crate) fn available_monitors() -> Vec<MonitorHandle> {
    let mut raw: Vec<HMONITOR> = Vec::new();
    let raw_ptr = (&raw mut raw).expose_provenance();
    // SAFETY: `monitor_enum_proc` executes synchronously before `EnumDisplayMonitors` returns.
    crate::win32::ignore(unsafe {
        EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(monitor_enum_proc), raw_ptr as isize)
    });
    raw.into_iter().map(monitor_handle_from_hmonitor).collect()
}

/// Returns the primary Win32 display monitor.
pub(crate) fn primary_monitor() -> MonitorHandle {
    const ORIGIN: POINT = POINT { x: 0, y: 0 };
    // SAFETY: `MonitorFromPoint` is safe for any desktop coordinate.
    let hmonitor = unsafe { MonitorFromPoint(ORIGIN, MONITOR_DEFAULTTOPRIMARY) };
    monitor_handle_from_hmonitor(hmonitor)
}

/// Returns the DPI scale factor of the monitor containing `point`, or the nearest monitor when
/// `point` lies outside every monitor rectangle (falling back to `BASE_DPI` if none are found).
pub(crate) fn scale_factor_at(point: PhysicalPosition<i32>) -> f64 {
    let (px, py) = (i64::from(point.x), i64::from(point.y));
    let mut best: Option<(i128, f64)> = None;
    for m in available_monitors() {
        let pos = m.position();
        let sz = m.size();
        if sz.width == 0 || sz.height == 0 {
            continue;
        }
        let (x0, y0) = (i64::from(pos.x), i64::from(pos.y));
        let (x1, y1) = (x0 + i64::from(sz.width) - 1, y0 + i64::from(sz.height) - 1);
        let dx = i128::from(if px < x0 { x0 - px } else if px > x1 { px - x1 } else { 0 });
        let dy = i128::from(if py < y0 { y0 - py } else if py > y1 { py - y1 } else { 0 });
        let dist_sq = dx * dx + dy * dy;
        if dist_sq == 0 {
            return m.scale_factor();
        }
        if best.is_none_or(|(d, _)| dist_sq < d) {
            best = Some((dist_sq, m.scale_factor()));
        }
    }
    best.map_or_else(|| dpi_to_scale_factor(BASE_DPI), |(_, s)| s)
}

/// Returns the monitor nearest to `hwnd`.
pub(crate) fn current_monitor(hwnd: HWND) -> MonitorHandle {
    // SAFETY: `MonitorFromWindow` handles invalid handles gracefully with `MONITOR_DEFAULTTONEAREST`.
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitor_handle_from_hmonitor(hmonitor)
}

/// Queries `MONITORINFOEXW` for `hmonitor`.
pub(crate) fn get_monitor_info(hmonitor: HMONITOR) -> io::Result<MONITORINFOEXW> {
    // SAFETY: `MONITORINFOEXW` is a plain C POD struct where all-zeroes is valid.
    let mut info: MONITORINFOEXW = unsafe { mem::zeroed() };
    info.monitorInfo.cbSize = mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `MONITORINFOEXW` begins with `MONITORINFO` and `cbSize` is initialized.
    let ok = unsafe { GetMonitorInfoW(hmonitor, (&raw mut info).cast::<MONITORINFO>()) != 0 };
    if ok { Ok(info) } else { Err(io::Error::last_os_error()) }
}

/// Builds a [`MonitorHandle`] snapshot from a raw Win32 `HMONITOR`.
pub(crate) fn monitor_handle_from_hmonitor(hmonitor: HMONITOR) -> MonitorHandle {
    let info = get_monitor_info(hmonitor).ok();
    let (device_name, position, size) = match info.as_ref() {
        Some(mi) => {
            let name = decode_wide(&mi.szDevice).to_string_lossy().into_owned();
            let rc = mi.monitorInfo.rcMonitor;
            (
                name,
                PhysicalPosition::new(rc.left, rc.top),
                PhysicalSize::new(
                    (rc.right - rc.left).max(0) as u32,
                    (rc.bottom - rc.top).max(0) as u32,
                ),
            )
        }
        None => (String::new(), PhysicalPosition::new(0, 0), PhysicalSize::new(0, 0)),
    };

    let scale_factor = dpi_to_scale_factor(get_monitor_dpi(hmonitor).unwrap_or(BASE_DPI));
    let refresh_rate_millihertz = info.as_ref().and_then(query_refresh_rate_millihertz);

    let base = MonitorInfo {
        name: (!device_name.is_empty()).then(|| device_name.clone()),
        size,
        position,
        scale_factor,
        refresh_rate_millihertz,
        native_id: MonitorNativeId::Windows { hmonitor: hmonitor as isize, device_name },
        video_modes: Vec::new(),
    };
    MonitorHandle::with_lazy_video_modes(base, load_win32_video_modes)
}

fn load_win32_video_modes(info: &MonitorInfo) -> Vec<VideoModeInfo> {
    let MonitorNativeId::Windows { device_name, .. } = &info.native_id else {
        return Vec::new();
    };
    if device_name.is_empty() {
        return Vec::new();
    }
    let device_wide = super::encode_wide(device_name);
    query_video_modes_for_device(&device_wide)
}

fn query_refresh_rate_millihertz(info: &MONITORINFOEXW) -> Option<u32> {
    // SAFETY: `DEVMODEW` is a plain C POD struct where all-zeroes is valid.
    let mut mode: DEVMODEW = unsafe { mem::zeroed() };
    mode.dmSize = mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: `szDevice` is NUL-terminated UTF-16 and `mode.dmSize` is initialized.
    let ok = unsafe {
        EnumDisplaySettingsExW(
            info.szDevice.as_ptr(),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
            0,
        )
         != 0
    };
    (ok && mode.dmDisplayFrequency > 0).then(|| mode.dmDisplayFrequency.saturating_mul(1000))
}

fn query_video_modes_for_device(device_wide: &[u16]) -> Vec<VideoModeInfo> {
    let mut modes = BTreeSet::new();
    let required = DM_BITSPERPEL | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    let mut index = 0u32;
    loop {
        // SAFETY: `DEVMODEW` is a plain C POD struct.
        let mut mode: DEVMODEW = unsafe { mem::zeroed() };
        mode.dmSize = mem::size_of::<DEVMODEW>() as u16;
        // SAFETY: `device_wide` is NUL-terminated UTF-16 from `encode_wide` and `mode.dmSize` is initialized.
        let ok = unsafe {
            EnumDisplaySettingsExW(
                device_wide.as_ptr(),
                index,
                &mut mode,
                0,
            )
             != 0
        };
        if !ok {
            break;
        }
        if (mode.dmFields & required) == required {
            modes.insert(VideoModeInfo {
                size: PhysicalSize::new(mode.dmPelsWidth, mode.dmPelsHeight),
                bit_depth: mode.dmBitsPerPel as u16,
                refresh_rate_millihertz: mode.dmDisplayFrequency.saturating_mul(1000),
            });
        }
        index += 1;
    }
    modes.into_iter().collect()
}

/// Finds the native Win32 `DEVMODEW` matching a requested exclusive fullscreen [`VideoModeInfo`].
pub(crate) fn find_matching_devmode(
    hmonitor: HMONITOR,
    target: VideoModeInfo,
) -> Option<(MONITORINFOEXW, DEVMODEW)> {
    let info = get_monitor_info(hmonitor).ok()?;
    let mut index = 0u32;
    loop {
        // SAFETY: `DEVMODEW` is a plain C POD struct.
        let mut mode: DEVMODEW = unsafe { mem::zeroed() };
        mode.dmSize = mem::size_of::<DEVMODEW>() as u16;
        // SAFETY: `szDevice` is NUL-terminated UTF-16 and `mode.dmSize` is initialized.
        let ok = unsafe {
            EnumDisplaySettingsExW(
                info.szDevice.as_ptr(),
                index,
                &mut mode,
                0,
            )
             != 0
        };
        if !ok {
            return None;
        }
        if mode.dmPelsWidth == target.size.width
            && mode.dmPelsHeight == target.size.height
            && mode.dmBitsPerPel as u16 == target.bit_depth
            && mode.dmDisplayFrequency.saturating_mul(1000) == target.refresh_rate_millihertz
        {
            return Some((info, mode));
        }
        index += 1;
    }
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod tests;