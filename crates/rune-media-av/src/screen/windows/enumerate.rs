//! Win32 monitor and top-level window enumeration for Windows screen capture.

#![allow(unsafe_code)]

use super::super::{
    ListCallback, ScreenListOptions, ScreenSourceInfo, ScreenSourceKind, normalize_sources,
};
use super::{
    DWMWA_CLOAKED, MONITORINFOF_PRIMARY, ParsedSourceId, WindowCandidate, app_name_from_image_path,
    decode_utf16_nul, format_display_id, format_display_title, format_window_id,
    is_desktop_class_name, rect_dimensions, should_include_window,
};
use core::ffi::{CStr, c_void};
use core::mem::{size_of, size_of_val, transmute_copy};
use core::ptr;
use rune_gpu::win_com::load_system_dll;
use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE, HWND, LPARAM, RECT,
};
use rune_win32::Win32::Graphics::Gdi::{
    DEVMODEW, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors,
    EnumDisplaySettingsExW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use rune_win32::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetDesktopWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible,
};
use rune_win32::core::BOOL;
use std::sync::OnceLock;

const MAX_WINDOW_TITLE_UNITS: usize = 4096;
const INITIAL_IMAGE_PATH_UNITS: usize = 260;
const MAX_IMAGE_PATH_UNITS: usize = 32_768;

type FnDwmGetWindowAttribute = unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;
type FnGetShellWindow = unsafe extern "system" fn() -> HWND;

/// Looks up `symbol` in a System32 DLL loaded lazily for the lifetime of the process.
///
/// # Safety
/// `F` must match the exact ABI and signature of `symbol` in `dll`.
pub(super) unsafe fn load_symbol<F: Copy>(dll: &str, symbol: &CStr) -> Option<F> {
    let module = load_system_dll(dll)?;
    // SAFETY: `module` is a live process-lifetime System32 `HMODULE` and `symbol` is
    // NUL-terminated.
    let proc_addr = unsafe { GetProcAddress(module, symbol.as_ptr().cast()) }?;
    debug_assert_eq!(size_of::<F>(), size_of_val(&proc_addr));
    // SAFETY: Caller guarantees `F` matches the exported symbol's ABI and signature.
    Some(unsafe { transmute_copy(&proc_addr) })
}

/// RAII wrapper closing a Win32 process `HANDLE` on drop.
struct OwnedProcess(HANDLE);

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a uniquely owned non-null `HANDLE` from `OpenProcess`.
        unsafe {
            let _closed = CloseHandle(self.0);
        }
    }
}

/// Snapshot of a live display monitor enumerated via `EnumDisplayMonitors`.
pub(super) struct EnumeratedMonitor {
    pub(super) hmonitor: HMONITOR,
    pub(super) device_name: String,
    pub(super) hmonitor_id: u64,
    pub(super) is_primary: bool,
    pub(super) rect: RECT,
    pub(super) physical_size: [u32; 2],
}

/// Returns `true` when DWM reports `hwnd` as cloaked (`DWMWA_CLOAKED != 0`).
pub(super) fn is_window_cloaked(hwnd: HWND) -> bool {
    static FN: OnceLock<Option<FnDwmGetWindowAttribute>> = OnceLock::new();
    let Some(func) = *FN.get_or_init(|| {
        // SAFETY: `DwmGetWindowAttribute` in `dwmapi.dll` matches `FnDwmGetWindowAttribute`.
        unsafe { load_symbol("dwmapi.dll", c"DwmGetWindowAttribute") }
    }) else {
        return false;
    };
    let mut cloaked: u32 = 0;
    // SAFETY: `DWMWA_CLOAKED` writes one `u32` (4 bytes) into `cloaked` on success.
    let hr = unsafe {
        func(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    hr >= 0 && cloaked != 0
}

fn get_shell_window() -> HWND {
    static FN: OnceLock<Option<FnGetShellWindow>> = OnceLock::new();
    let Some(func) = *FN.get_or_init(|| {
        // SAFETY: `GetShellWindow` in `user32.dll` matches `FnGetShellWindow`.
        unsafe { load_symbol("user32.dll", c"GetShellWindow") }
    }) else {
        return ptr::null_mut();
    };
    // SAFETY: `GetShellWindow` takes no arguments and returns null or the shell window `HWND`.
    unsafe { func() }
}

fn query_monitor_physical_size(sz_device: &[u16; 32], fallback: RECT) -> [u32; 2] {
    if sz_device[0] != 0 {
        let mut mode = DEVMODEW::default();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        // SAFETY: `sz_device` is NUL-terminated by `GetMonitorInfoW` and `mode.dmSize` is set.
        let ok = unsafe {
            EnumDisplaySettingsExW(sz_device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode, 0)
        };
        let mask = DM_PELSWIDTH | DM_PELSHEIGHT;
        if ok != 0
            && (mode.dmFields & mask) == mask
            && mode.dmPelsWidth > 0
            && mode.dmPelsHeight > 0
        {
            return [mode.dmPelsWidth, mode.dmPelsHeight];
        }
    }
    rect_dimensions(fallback.left, fallback.top, fallback.right, fallback.bottom)
}

// SAFETY: Matches `MONITORENUMPROC` ABI; `EnumDisplayMonitors` invokes it synchronously on the
// calling thread with `lparam` carrying the exposed provenance of a live `&mut Vec<HMONITOR>`.
unsafe extern "system" fn collect_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !hmonitor.is_null() {
            let out = ptr::with_exposed_provenance_mut::<Vec<HMONITOR>>(lparam as usize);
            // SAFETY: `out` points to the stack-local `Vec<HMONITOR>` alive for this call.
            unsafe { (*out).push(hmonitor) };
        }
    }));
    i32::from(result.is_ok())
}

pub(super) fn enumerate_monitors() -> Vec<EnumeratedMonitor> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    let data = (&raw mut handles).expose_provenance() as LPARAM;
    // SAFETY: `collect_monitor_proc` runs synchronously before `EnumDisplayMonitors` returns and
    // only pushes into `handles`.
    let _ok = unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(collect_monitor_proc),
            data,
        )
    };
    let mut monitors = Vec::with_capacity(handles.len());
    for hmonitor in handles {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `MONITORINFOEXW` starts with `MONITORINFO` and `cbSize` names the full struct.
        let ok = unsafe { GetMonitorInfoW(hmonitor, (&raw mut info).cast::<MONITORINFO>()) };
        if ok == 0 {
            continue;
        }
        let device_name = decode_utf16_nul(&info.szDevice);
        let rect = info.monitorInfo.rcMonitor;
        let physical_size = query_monitor_physical_size(&info.szDevice, rect);
        monitors.push(EnumeratedMonitor {
            hmonitor,
            device_name,
            hmonitor_id: hmonitor as usize as u64,
            is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            rect,
            physical_size,
        });
    }
    monitors
}

/// Resolves a parsed display source identifier to a live `HMONITOR` snapshot.
pub(super) fn find_monitor(parsed: &ParsedSourceId) -> Option<EnumeratedMonitor> {
    let monitors = enumerate_monitors();
    match parsed {
        ParsedSourceId::DisplayDevice(target) => monitors
            .into_iter()
            .find(|mon| mon.device_name.eq_ignore_ascii_case(target)),
        ParsedSourceId::DisplayHandle(handle) => {
            monitors.into_iter().find(|mon| mon.hmonitor_id == *handle)
        }
        ParsedSourceId::Window(_) => None,
    }
}

// SAFETY: Matches `WNDENUMPROC` ABI; `EnumWindows` invokes it synchronously on the calling thread
// with `lparam` carrying the exposed provenance of a live `&mut Vec<HWND>`.
unsafe extern "system" fn collect_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !hwnd.is_null() {
            let out = ptr::with_exposed_provenance_mut::<Vec<HWND>>(lparam as usize);
            // SAFETY: `out` points to the stack-local `Vec<HWND>` alive for this call.
            unsafe { (*out).push(hwnd) };
        }
    }));
    i32::from(result.is_ok())
}

fn enumerate_window_handles() -> Vec<HWND> {
    let mut handles: Vec<HWND> = Vec::new();
    let data = (&raw mut handles).expose_provenance() as LPARAM;
    // SAFETY: `collect_window_proc` runs synchronously before `EnumWindows` returns.
    let _ok = unsafe { EnumWindows(Some(collect_window_proc), data) };
    handles
}

/// Resolves a window number (`hwnd as usize as u32`) to its canonical live `HWND`.
pub(super) fn find_window(hwnd_id: u32) -> Option<HWND> {
    if hwnd_id == 0 {
        return None;
    }
    enumerate_window_handles().into_iter().find(|&hwnd| {
        // SAFETY: `IsWindow` safely validates any candidate `HWND`.
        (hwnd as usize as u32) == hwnd_id && unsafe { IsWindow(hwnd) } != 0
    })
}

fn read_window_title(hwnd: HWND) -> String {
    // SAFETY: `GetWindowTextLengthW` is safe on any `HWND`.
    let raw_len = unsafe { GetWindowTextLengthW(hwnd) };
    if raw_len <= 0 {
        return String::new();
    }
    let cap = (raw_len as usize)
        .saturating_add(1)
        .min(MAX_WINDOW_TITLE_UNITS + 1);
    let mut buf = vec![0u16; cap];
    // SAFETY: `buf` holds `cap` writable UTF-16 code units.
    let written = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), cap as i32) };
    if written <= 0 {
        return String::new();
    }
    decode_utf16_nul(&buf[..(written as usize).min(cap)])
}

fn read_window_class_is_desktop(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: `buf` holds `buf.len()` writable UTF-16 code units.
    let written = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if written <= 0 {
        return false;
    }
    let name = decode_utf16_nul(&buf[..(written as usize).min(buf.len())]);
    is_desktop_class_name(&name)
}

fn read_process_app_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` returns null or an owned handle.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = OwnedProcess(raw);
    let mut cap = INITIAL_IMAGE_PATH_UNITS;
    loop {
        let mut buf = vec![0u16; cap];
        let mut len = cap as u32;
        // SAFETY: `handle.0` is a live process handle and `buf` holds `len` writable `u16`s.
        let ok = unsafe {
            QueryFullProcessImageNameW(handle.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        };
        if ok != 0 {
            let text = decode_utf16_nul(&buf[..(len as usize).min(buf.len())]);
            return app_name_from_image_path(&text);
        }
        // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
        let err = unsafe { GetLastError() };
        if err != ERROR_INSUFFICIENT_BUFFER || cap >= MAX_IMAGE_PATH_UNITS {
            return None;
        }
        cap = (cap * 4).min(MAX_IMAGE_PATH_UNITS);
    }
}

fn collect_sources(options: &ScreenListOptions) -> Vec<ScreenSourceInfo> {
    let mut out = Vec::new();
    if options.include_displays {
        let mut monitors = enumerate_monitors();
        rune_core::sort::small_sort_unstable_by(&mut monitors, |a, b| {
            b.is_primary
                .cmp(&a.is_primary)
                .then_with(|| a.device_name.cmp(&b.device_name))
                .then_with(|| a.hmonitor_id.cmp(&b.hmonitor_id))
                .is_lt()
        });
        for (idx, mon) in monitors.into_iter().enumerate() {
            let id = format_display_id(&mon.device_name, mon.hmonitor_id);
            if id.is_empty() {
                continue;
            }
            out.push(ScreenSourceInfo::new(
                id,
                ScreenSourceKind::Display,
                format_display_title(idx + 1, mon.is_primary),
                None,
                mon.physical_size,
            ));
        }
    }
    if options.include_windows {
        // SAFETY: Stateless queries for the current process ID and desktop/shell windows.
        let (current_pid, desktop, shell) = unsafe {
            (
                GetCurrentProcessId(),
                GetDesktopWindow(),
                get_shell_window(),
            )
        };
        for hwnd in enumerate_window_handles() {
            let hwnd_id = hwnd as usize as u32;
            if hwnd_id == 0 || options.exclude_window_numbers.contains(&hwnd_id) {
                continue;
            }
            // SAFETY: Plain visibility/minimized/style queries on an enumerated `HWND`.
            let (visible, iconic) = unsafe { (IsWindowVisible(hwnd) != 0, IsIconic(hwnd) != 0) };
            if !visible || iconic {
                continue;
            }
            let mut owner_pid = 0u32;
            // SAFETY: `owner_pid` is a valid writable `u32` out-pointer.
            let _tid = unsafe { GetWindowThreadProcessId(hwnd, &mut owner_pid) };
            if options.exclude_self && owner_pid != 0 && owner_pid == current_pid {
                continue;
            }
            let is_shell_or_desktop = hwnd == desktop
                || (!shell.is_null() && hwnd == shell)
                || (options.exclude_desktop_windows && read_window_class_is_desktop(hwnd));
            if options.exclude_desktop_windows && is_shell_or_desktop {
                continue;
            }
            let mut rect = RECT::default();
            // SAFETY: `rect` is a valid writable `RECT` out-pointer.
            if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                continue;
            }
            let [width, height] = rect_dimensions(rect.left, rect.top, rect.right, rect.bottom);
            if width == 0 || height == 0 {
                continue;
            }
            // SAFETY: `GetWindowLongW(GWL_EXSTYLE)` is safe on any `HWND`.
            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            let cloaked = is_window_cloaked(hwnd);
            if cloaked {
                continue;
            }
            let title = read_window_title(hwnd);
            let candidate = WindowCandidate {
                hwnd_id,
                owner_pid,
                title: &title,
                visible,
                iconic,
                cloaked,
                ex_style,
                width: width.min(i32::MAX as u32) as i32,
                height: height.min(i32::MAX as u32) as i32,
                is_shell_or_desktop,
            };
            if !should_include_window(&candidate, current_pid, options) {
                continue;
            }
            let app_name = read_process_app_name(owner_pid);
            let id = format_window_id(hwnd_id);
            out.push(
                ScreenSourceInfo::new(
                    id,
                    ScreenSourceKind::Window,
                    title,
                    app_name,
                    [width, height],
                )
                .with_window_number(hwnd_id),
            );
        }
    }
    normalize_sources(out, Some(options))
}

pub(in crate::screen) fn list(options: ScreenListOptions, callback: ListCallback) {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(callback)));
    let worker_slot = std::sync::Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("rune-screen-list".into())
        .spawn(move || {
            let sources = collect_sources(&options);
            if let Some(cb) = crate::lock::lock(&worker_slot).take() {
                cb(sources);
            }
        });
    if spawned.is_err()
        && let Some(cb) = crate::lock::lock(&slot).take()
    {
        cb(Vec::new());
    }
}
