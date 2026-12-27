//! DLL-hijack-hardened System32 dynamic loader and cached optional Win32 entry points.
//!
//! Every system DLL (`user32.dll`, `shcore.dll`, `uxtheme.dll`, `ntdll.dll`) is loaded with
//! `LOAD_LIBRARY_SEARCH_SYSTEM32` so an attacker-controlled binary in the app directory or CWD
//! can never hijack an optional OS API lookup.

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::{HANDLE, HMODULE, HWND, NTSTATUS, RECT};
use rune_win32::Win32::Graphics::Gdi::HMONITOR;
use rune_win32::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use rune_win32::Win32::System::SystemInformation::OSVERSIONINFOW;
use rune_win32::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, MONITOR_DPI_TYPE, PROCESS_DPI_AWARENESS,
};
use rune_win32::Win32::UI::Input::Pointer::{POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SYSTEM_METRICS_INDEX, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use rune_win32::core::{BOOL, HRESULT};

/// Undocumented `SetWindowCompositionAttribute` payload for dark-mode title bar tinting.
#[repr(C)]
#[allow(non_snake_case)]
pub(crate) struct WindowCompositionAttribData {
    pub Attrib: u32,
    pub pvData: *mut c_void,
    pub cbData: usize,
}

/// `WCA_USEDARKMODECOLORS` attribute constant for `SetWindowCompositionAttribute`.
pub(crate) const WCA_USEDARKMODECOLORS: u32 = 26;

pub(crate) type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> NTSTATUS;
pub(crate) type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;
pub(crate) type ShouldAppsUseDarkModeFn = unsafe extern "system" fn() -> u8;
pub(crate) type SetProcessDpiAwarenessContextFn =
    unsafe extern "system" fn(DPI_AWARENESS_CONTEXT) -> BOOL;
pub(crate) type SetProcessDpiAwarenessFn =
    unsafe extern "system" fn(PROCESS_DPI_AWARENESS) -> HRESULT;
pub(crate) type SetProcessDpiAwareFn = unsafe extern "system" fn() -> BOOL;
pub(crate) type EnableNonClientDpiScalingFn = unsafe extern "system" fn(HWND) -> BOOL;
pub(crate) type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
pub(crate) type GetDpiForMonitorFn =
    unsafe extern "system" fn(HMONITOR, MONITOR_DPI_TYPE, *mut u32, *mut u32) -> HRESULT;
pub(crate) type AdjustWindowRectExForDpiFn =
    unsafe extern "system" fn(*mut RECT, WINDOW_STYLE, BOOL, WINDOW_EX_STYLE, u32) -> BOOL;
pub(crate) type GetSystemMetricsForDpiFn =
    unsafe extern "system" fn(SYSTEM_METRICS_INDEX, u32) -> i32;
pub(crate) type GetPointerInfoFn = unsafe extern "system" fn(u32, *mut POINTER_INFO) -> BOOL;
pub(crate) type GetPointerFrameInfoHistoryFn =
    unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut POINTER_INFO) -> BOOL;
pub(crate) type SkipPointerFrameMessagesFn = unsafe extern "system" fn(u32) -> BOOL;
pub(crate) type GetPointerDeviceRectsFn =
    unsafe extern "system" fn(HANDLE, *mut RECT, *mut RECT) -> BOOL;
pub(crate) type GetPointerTouchInfoFn =
    unsafe extern "system" fn(u32, *mut POINTER_TOUCH_INFO) -> BOOL;
pub(crate) type GetPointerPenInfoFn = unsafe extern "system" fn(u32, *mut POINTER_PEN_INFO) -> BOOL;
pub(crate) type GetPointerFrameTouchInfoHistoryFn =
    unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut POINTER_TOUCH_INFO) -> BOOL;
pub(crate) type GetPointerFramePenInfoHistoryFn =
    unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut POINTER_PEN_INFO) -> BOOL;

/// Loads a Windows system DLL strictly from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
pub(crate) fn load_system32_dll(dll_name: &str) -> Option<HMODULE> {
    let wide: Vec<u16> = dll_name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts
    // resolution strictly to the OS System32 directory.
    let m = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    (!m.is_null()).then_some(m)
}

fn user32() -> Option<HMODULE> {
    static MOD: OnceLock<Option<isize>> = OnceLock::new();
    (*MOD.get_or_init(|| load_system32_dll("user32.dll").map(|m| m as isize)))
        .map(|raw| std::ptr::with_exposed_provenance_mut::<c_void>(raw as usize))
}

fn shcore() -> Option<HMODULE> {
    static MOD: OnceLock<Option<isize>> = OnceLock::new();
    (*MOD.get_or_init(|| load_system32_dll("shcore.dll").map(|m| m as isize)))
        .map(|raw| std::ptr::with_exposed_provenance_mut::<c_void>(raw as usize))
}

fn uxtheme() -> Option<HMODULE> {
    static MOD: OnceLock<Option<isize>> = OnceLock::new();
    (*MOD.get_or_init(|| load_system32_dll("uxtheme.dll").map(|m| m as isize)))
        .map(|raw| std::ptr::with_exposed_provenance_mut::<c_void>(raw as usize))
}

fn ntdll() -> Option<HMODULE> {
    static MOD: OnceLock<Option<isize>> = OnceLock::new();
    (*MOD.get_or_init(|| load_system32_dll("ntdll.dll").map(|m| m as isize)))
        .map(|raw| std::ptr::with_exposed_provenance_mut::<c_void>(raw as usize))
}

fn proc_by_name(module: Option<HMODULE>, name: &'static [u8]) -> Option<*const c_void> {
    debug_assert!(name.last() == Some(&0));
    let module = module?;
    // SAFETY: `module` is a live System32 HMODULE kept loaded for the process lifetime and
    // `name` is a NUL-terminated ASCII symbol name.
    let f = unsafe { GetProcAddress(module, name.as_ptr()) }?;
    Some(f as *const c_void)
}

fn proc_by_ordinal(module: Option<HMODULE>, ordinal: u16) -> Option<*const c_void> {
    let module = module?;
    // SAFETY: `MAKEINTRESOURCEA(ordinal)` passes an integer ordinal in the low 16 bits of PCSTR.
    let f = unsafe { GetProcAddress(module, std::ptr::without_provenance::<u8>(ordinal as usize)) }?;
    Some(f as *const c_void)
}

macro_rules! cached_proc {
    ($fn_name:ident, $mod_fn:ident, $sym:literal, $ty:ty) => {
        pub(crate) fn $fn_name() -> Option<$ty> {
            static PROC: OnceLock<Option<$ty>> = OnceLock::new();
            *PROC.get_or_init(|| {
                let ptr = proc_by_name($mod_fn(), $sym)?;
                // SAFETY: caller guarantees `$ty` matches the Win32 ABI of `$sym` in `$mod_fn`.
                Some(unsafe { std::mem::transmute::<*const c_void, $ty>(ptr) })
            })
        }
    };
}

cached_proc!(rtl_get_version, ntdll, b"RtlGetVersion\0", RtlGetVersionFn);
cached_proc!(
    set_window_composition_attribute,
    user32,
    b"SetWindowCompositionAttribute\0",
    SetWindowCompositionAttributeFn
);
cached_proc!(
    set_process_dpi_awareness_context,
    user32,
    b"SetProcessDpiAwarenessContext\0",
    SetProcessDpiAwarenessContextFn
);
cached_proc!(
    set_process_dpi_awareness,
    shcore,
    b"SetProcessDpiAwareness\0",
    SetProcessDpiAwarenessFn
);
cached_proc!(set_process_dpi_aware, user32, b"SetProcessDPIAware\0", SetProcessDpiAwareFn);
cached_proc!(
    enable_non_client_dpi_scaling,
    user32,
    b"EnableNonClientDpiScaling\0",
    EnableNonClientDpiScalingFn
);
cached_proc!(get_dpi_for_window, user32, b"GetDpiForWindow\0", GetDpiForWindowFn);
cached_proc!(get_dpi_for_monitor, shcore, b"GetDpiForMonitor\0", GetDpiForMonitorFn);
cached_proc!(
    adjust_window_rect_ex_for_dpi,
    user32,
    b"AdjustWindowRectExForDpi\0",
    AdjustWindowRectExForDpiFn
);
cached_proc!(
    get_system_metrics_for_dpi,
    user32,
    b"GetSystemMetricsForDpi\0",
    GetSystemMetricsForDpiFn
);
cached_proc!(get_pointer_info, user32, b"GetPointerInfo\0", GetPointerInfoFn);
cached_proc!(
    get_pointer_frame_info_history,
    user32,
    b"GetPointerFrameInfoHistory\0",
    GetPointerFrameInfoHistoryFn
);
cached_proc!(
    skip_pointer_frame_messages,
    user32,
    b"SkipPointerFrameMessages\0",
    SkipPointerFrameMessagesFn
);
cached_proc!(
    get_pointer_device_rects,
    user32,
    b"GetPointerDeviceRects\0",
    GetPointerDeviceRectsFn
);
cached_proc!(get_pointer_touch_info, user32, b"GetPointerTouchInfo\0", GetPointerTouchInfoFn);
cached_proc!(get_pointer_pen_info, user32, b"GetPointerPenInfo\0", GetPointerPenInfoFn);
cached_proc!(
    get_pointer_frame_touch_info_history,
    user32,
    b"GetPointerFrameTouchInfoHistory\0",
    GetPointerFrameTouchInfoHistoryFn
);
cached_proc!(
    get_pointer_frame_pen_info_history,
    user32,
    b"GetPointerFramePenInfoHistory\0",
    GetPointerFramePenInfoHistoryFn
);

/// Looks up `uxtheme.dll` ordinal 132 (`ShouldAppsUseDarkMode`) strictly from System32.
pub(crate) fn should_apps_use_dark_mode_fn() -> Option<ShouldAppsUseDarkModeFn> {
    static PROC: OnceLock<Option<ShouldAppsUseDarkModeFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        const UXTHEME_SHOULD_APPS_USE_DARK_MODE_ORDINAL: u16 = 132;
        let ptr = proc_by_ordinal(uxtheme(), UXTHEME_SHOULD_APPS_USE_DARK_MODE_ORDINAL)?;
        // SAFETY: ordinal 132 in `uxtheme.dll` (Win10 >= 17763) takes no arguments and returns a
        // raw byte in `AL` whose bit 0 encodes dark mode while bits 1..=7 may be unmasked.
        // Returning `u8` instead of `bool` avoids Rust `bool` validity UB when any upper bit is
        // set; callers must inspect `(raw & 1) != 0`.
        Some(unsafe { std::mem::transmute::<*const c_void, ShouldAppsUseDarkModeFn>(ptr) })
    })
}

/// Returns whether this process is running under Wine or Proton (`ntdll.dll` exports
/// `wine_get_version`).
pub(crate) fn is_wine() -> bool {
    static IS_WINE: OnceLock<bool> = OnceLock::new();
    *IS_WINE.get_or_init(|| proc_by_name(ntdll(), b"wine_get_version\0").is_some())
}