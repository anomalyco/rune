//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("api-ms-win-shcore-scaling-l1-1-1.dll" "system" {
    pub fn GetDpiForMonitor(hmonitor: crate::Win32::Graphics::Gdi::HMONITOR, dpitype: MONITOR_DPI_TYPE, dpix: *mut u32, dpiy: *mut u32) -> crate::core::HRESULT;
});

crate::link::link!("user32.dll" "system" {
    pub fn AdjustWindowRectExForDpi(lprect: *mut crate::Win32::Foundation::RECT, dwstyle: crate::Win32::UI::WindowsAndMessaging::WINDOW_STYLE, bmenu: crate::core::BOOL, dwexstyle: crate::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE, dpi: u32) -> crate::core::BOOL;
    pub fn AreDpiAwarenessContextsEqual(dpicontexta: DPI_AWARENESS_CONTEXT, dpicontextb: DPI_AWARENESS_CONTEXT) -> crate::core::BOOL;
    pub fn GetDpiForSystem() -> u32;
    pub fn GetDpiForWindow(hwnd: crate::Win32::Foundation::HWND) -> u32;
    pub fn GetSystemMetricsForDpi(nindex: crate::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX, dpi: u32) -> i32;
    pub fn GetThreadDpiAwarenessContext() -> DPI_AWARENESS_CONTEXT;
    pub fn SetProcessDpiAwarenessContext(value: DPI_AWARENESS_CONTEXT) -> crate::core::BOOL;
    pub fn SetThreadDpiAwarenessContext(dpicontext: DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS_CONTEXT;
});

pub type DPI_AWARENESS_CONTEXT = *mut ::core::ffi::c_void;
pub type MONITOR_DPI_TYPE = i32;
pub type PROCESS_DPI_AWARENESS = i32;

pub const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE: DPI_AWARENESS_CONTEXT = -3i32 as _;
pub const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: DPI_AWARENESS_CONTEXT = -4i32 as _;
pub const MDT_EFFECTIVE_DPI: MONITOR_DPI_TYPE = 0i32;
pub const PROCESS_PER_MONITOR_DPI_AWARE: PROCESS_DPI_AWARENESS = 2i32;
