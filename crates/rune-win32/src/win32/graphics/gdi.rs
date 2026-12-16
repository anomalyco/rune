//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("gdi32.dll" "system" {
    pub fn BitBlt(hdc: HDC, x: i32, y: i32, cx: i32, cy: i32, hdcsrc: HDC, x1: i32, y1: i32, rop: ROP_CODE) -> crate::core::BOOL;
    pub fn CombineRgn(hrgndst: HRGN, hrgnsrc1: HRGN, hrgnsrc2: HRGN, imode: RGN_COMBINE_MODE) -> GDI_REGION_TYPE;
    pub fn CreateBitmap(nwidth: i32, nheight: i32, nplanes: u32, nbitcount: u32, lpbits: *const ::core::ffi::c_void) -> HBITMAP;
    pub fn CreateCompatibleBitmap(hdc: HDC, cx: i32, cy: i32) -> HBITMAP;
    pub fn CreateCompatibleDC(hdc: HDC) -> HDC;
    pub fn CreateDIBSection(hdc: HDC, pbmi: *const BITMAPINFO, usage: DIB_USAGE, ppvbits: *mut *mut ::core::ffi::c_void, hsection: crate::Win32::Foundation::HANDLE, offset: u32) -> HBITMAP;
    pub fn CreateFontW(cheight: i32, cwidth: i32, cescapement: i32, corientation: i32, cweight: i32, bitalic: u32, bunderline: u32, bstrikeout: u32, icharset: u32, ioutprecision: u32, iclipprecision: u32, iquality: u32, ipitchandfamily: u32, pszfacename: crate::core::PCWSTR) -> HFONT;
    pub fn CreateRectRgn(x1: i32, y1: i32, x2: i32, y2: i32) -> HRGN;
    pub fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> HRGN;
    pub fn CreateSolidBrush(color: crate::Win32::Foundation::COLORREF) -> HBRUSH;
    pub fn DeleteDC(hdc: HDC) -> crate::core::BOOL;
    pub fn DeleteObject(ho: HGDIOBJ) -> crate::core::BOOL;
    pub fn GdiFlush() -> crate::core::BOOL;
    pub fn GetClipRgn(hdc: HDC, hrgn: HRGN) -> i32;
    pub fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
    pub fn GetDIBits(hdc: HDC, hbm: HBITMAP, start: u32, clines: u32, lpvbits: *mut ::core::ffi::c_void, lpbmi: *mut BITMAPINFO, usage: DIB_USAGE) -> i32;
    pub fn GetObjectW(h: HGDIOBJ, c: i32, pv: *mut ::core::ffi::c_void) -> i32;
    pub fn RectInRegion(hrgn: HRGN, lprect: *const crate::Win32::Foundation::RECT) -> crate::core::BOOL;
    pub fn SelectClipRgn(hdc: HDC, hrgn: HRGN) -> GDI_REGION_TYPE;
    pub fn SelectObject(hdc: HDC, h: HGDIOBJ) -> HGDIOBJ;
    pub fn SetBitmapBits(hbm: HBITMAP, cb: u32, pvbits: *const ::core::ffi::c_void) -> i32;
    pub fn SetBkMode(hdc: HDC, mode: i32) -> i32;
    pub fn SetRectRgn(hrgn: HRGN, left: i32, top: i32, right: i32, bottom: i32) -> crate::core::BOOL;
    pub fn SetStretchBltMode(hdc: HDC, mode: STRETCH_BLT_MODE) -> i32;
    pub fn SetTextColor(hdc: HDC, color: crate::Win32::Foundation::COLORREF) -> crate::Win32::Foundation::COLORREF;
    pub fn StretchDIBits(hdc: HDC, xdest: i32, ydest: i32, destwidth: i32, destheight: i32, xsrc: i32, ysrc: i32, srcwidth: i32, srcheight: i32, lpbits: *const ::core::ffi::c_void, lpbmi: *const BITMAPINFO, iusage: DIB_USAGE, rop: ROP_CODE) -> i32;
});

crate::link::link!("user32.dll" "system" {
    pub fn BeginPaint(hwnd: crate::Win32::Foundation::HWND, lppaint: *mut PAINTSTRUCT) -> HDC;
    pub fn ChangeDisplaySettingsExW(lpszdevicename: crate::core::PCWSTR, lpdevmode: *const DEVMODEW, hwnd: crate::Win32::Foundation::HWND, dwflags: CDS_TYPE, lparam: *const ::core::ffi::c_void) -> DISP_CHANGE;
    pub fn ClientToScreen(hwnd: crate::Win32::Foundation::HWND, lppoint: *mut crate::Win32::Foundation::POINT) -> crate::core::BOOL;
    pub fn DrawTextW(hdc: HDC, lpchtext: crate::core::PCWSTR, cchtext: i32, lprc: *mut crate::Win32::Foundation::RECT, format: DRAW_TEXT_FORMAT) -> i32;
    pub fn EndPaint(hwnd: crate::Win32::Foundation::HWND, lppaint: *const PAINTSTRUCT) -> crate::core::BOOL;
    pub fn EnumDisplayDevicesW(lpdevice: crate::core::PCWSTR, idevnum: u32, lpdisplaydevice: *mut DISPLAY_DEVICEW, dwflags: u32) -> crate::core::BOOL;
    pub fn EnumDisplayMonitors(hdc: HDC, lprcclip: *const crate::Win32::Foundation::RECT, lpfnenum: MONITORENUMPROC, dwdata: crate::Win32::Foundation::LPARAM) -> crate::core::BOOL;
    pub fn EnumDisplaySettingsExW(lpszdevicename: crate::core::PCWSTR, imodenum: ENUM_DISPLAY_SETTINGS_MODE, lpdevmode: *mut DEVMODEW, dwflags: ENUM_DISPLAY_SETTINGS_FLAGS) -> crate::core::BOOL;
    pub fn EnumDisplaySettingsW(lpszdevicename: crate::core::PCWSTR, imodenum: ENUM_DISPLAY_SETTINGS_MODE, lpdevmode: *mut DEVMODEW) -> crate::core::BOOL;
    pub fn FillRect(hdc: HDC, lprc: *const crate::Win32::Foundation::RECT, hbr: HBRUSH) -> i32;
    pub fn GetDC(hwnd: crate::Win32::Foundation::HWND) -> HDC;
    pub fn GetMonitorInfoW(hmonitor: HMONITOR, lpmi: *mut MONITORINFO) -> crate::core::BOOL;
    pub fn GetSysColor(nindex: SYS_COLOR_INDEX) -> u32;
    pub fn GetUpdateRect(hwnd: crate::Win32::Foundation::HWND, lprect: *mut crate::Win32::Foundation::RECT, berase: crate::core::BOOL) -> crate::core::BOOL;
    pub fn GetWindowRgn(hwnd: crate::Win32::Foundation::HWND, hrgn: HRGN) -> GDI_REGION_TYPE;
    pub fn InvalidateRect(hwnd: crate::Win32::Foundation::HWND, lprect: *const crate::Win32::Foundation::RECT, berase: crate::core::BOOL) -> crate::core::BOOL;
    pub fn InvalidateRgn(hwnd: crate::Win32::Foundation::HWND, hrgn: HRGN, berase: crate::core::BOOL) -> crate::core::BOOL;
    pub fn MonitorFromPoint(pt: crate::Win32::Foundation::POINT, dwflags: MONITOR_FROM_FLAGS) -> HMONITOR;
    pub fn MonitorFromRect(lprc: *const crate::Win32::Foundation::RECT, dwflags: MONITOR_FROM_FLAGS) -> HMONITOR;
    pub fn MonitorFromWindow(hwnd: crate::Win32::Foundation::HWND, dwflags: MONITOR_FROM_FLAGS) -> HMONITOR;
    pub fn RedrawWindow(hwnd: crate::Win32::Foundation::HWND, lprcupdate: *const crate::Win32::Foundation::RECT, hrgnupdate: HRGN, flags: REDRAW_WINDOW_FLAGS) -> crate::core::BOOL;
    pub fn ReleaseDC(hwnd: crate::Win32::Foundation::HWND, hdc: HDC) -> i32;
    pub fn ScreenToClient(hwnd: crate::Win32::Foundation::HWND, lppoint: *mut crate::Win32::Foundation::POINT) -> crate::core::BOOL;
    pub fn SetWindowRgn(hwnd: crate::Win32::Foundation::HWND, hrgn: HRGN, bredraw: crate::core::BOOL) -> i32;
    pub fn UpdateWindow(hwnd: crate::Win32::Foundation::HWND) -> crate::core::BOOL;
    pub fn ValidateRect(hwnd: crate::Win32::Foundation::HWND, lprect: *const crate::Win32::Foundation::RECT) -> crate::core::BOOL;
});

pub type BACKGROUND_MODE = u32;
pub type BI_COMPRESSION = u32;
pub type CDS_TYPE = u32;
pub type DEVMODE_COLLATE = i16;
pub type DEVMODE_COLOR = i16;
pub type DEVMODE_DISPLAY_FIXED_OUTPUT = u32;
pub type DEVMODE_DISPLAY_ORIENTATION = u32;
pub type DEVMODE_DUPLEX = i16;
pub type DEVMODE_FIELD_FLAGS = u32;
pub type DEVMODE_TRUETYPE_OPTION = i16;
pub type DIB_USAGE = u32;
pub type DISP_CHANGE = i32;
pub type DISPLAY_DEVICE_STATE_FLAGS = u32;
pub type DRAW_TEXT_FORMAT = u32;
pub type ENUM_DISPLAY_SETTINGS_FLAGS = u32;
pub type ENUM_DISPLAY_SETTINGS_MODE = u32;
pub type FONT_CHARSET = u8;
pub type FONT_CLIP_PRECISION = u8;
pub type FONT_OUTPUT_PRECISION = u8;
pub type FONT_PITCH = u8;
pub type FONT_QUALITY = u8;
pub type FONT_WEIGHT = u32;
pub type GDI_REGION_TYPE = i32;
pub type GET_DEVICE_CAPS_INDEX = u32;
pub type HBITMAP = *mut ::core::ffi::c_void;
pub type HBRUSH = *mut ::core::ffi::c_void;
pub type HDC = *mut ::core::ffi::c_void;
pub type HENHMETAFILE = *mut ::core::ffi::c_void;
pub type HFONT = *mut ::core::ffi::c_void;
pub type HGDIOBJ = *mut ::core::ffi::c_void;
pub type HMONITOR = *mut ::core::ffi::c_void;
pub type HRGN = *mut ::core::ffi::c_void;
pub type MONITOR_FROM_FLAGS = u32;
pub type MONITORENUMPROC = Option<unsafe extern "system" fn(param0: HMONITOR, param1: HDC, param2: *mut crate::Win32::Foundation::RECT, param3: crate::Win32::Foundation::LPARAM) -> crate::core::BOOL>;
pub type REDRAW_WINDOW_FLAGS = u32;
pub type RGN_COMBINE_MODE = i32;
pub type ROP_CODE = u32;
pub type STRETCH_BLT_MODE = i32;
pub type SYS_COLOR_INDEX = i32;

pub const AC_SRC_ALPHA: u32 = 1u32;
pub const AC_SRC_OVER: u32 = 0u32;
pub const ANTIALIASED_QUALITY: FONT_QUALITY = 4u8;
pub const BI_RGB: BI_COMPRESSION = 0u32;
pub const CDS_FULLSCREEN: CDS_TYPE = 4u32;
pub const CLIP_DEFAULT_PRECIS: FONT_CLIP_PRECISION = 0u8;
pub const COMPLEXREGION: GDI_REGION_TYPE = 3i32;
pub const DEFAULT_CHARSET: FONT_CHARSET = 1u8;
pub const DEFAULT_PITCH: FONT_PITCH = 0u8;
pub const DIB_RGB_COLORS: DIB_USAGE = 0u32;
pub const DISPLAY_DEVICE_ATTACHED_TO_DESKTOP: DISPLAY_DEVICE_STATE_FLAGS = 1u32;
pub const DISPLAY_DEVICE_PRIMARY_DEVICE: DISPLAY_DEVICE_STATE_FLAGS = 4u32;
pub const DM_BITSPERPEL: DEVMODE_FIELD_FLAGS = 262144u32;
pub const DM_COPIES: DEVMODE_FIELD_FLAGS = 256u32;
pub const DM_DISPLAYFREQUENCY: DEVMODE_FIELD_FLAGS = 4194304u32;
pub const DM_ORIENTATION: DEVMODE_FIELD_FLAGS = 1u32;
pub const DM_PELSHEIGHT: DEVMODE_FIELD_FLAGS = 1048576u32;
pub const DM_PELSWIDTH: DEVMODE_FIELD_FLAGS = 524288u32;
pub const DMORIENT_LANDSCAPE: u32 = 2u32;
pub const DMORIENT_PORTRAIT: u32 = 1u32;
pub const DT_CENTER: DRAW_TEXT_FORMAT = 1u32;
pub const DT_NOPREFIX: DRAW_TEXT_FORMAT = 2048u32;
pub const DT_SINGLELINE: DRAW_TEXT_FORMAT = 32u32;
pub const DT_VCENTER: DRAW_TEXT_FORMAT = 4u32;
pub const ENUM_CURRENT_SETTINGS: ENUM_DISPLAY_SETTINGS_MODE = 4294967295u32;
pub const FW_BOLD: FONT_WEIGHT = 700u32;
pub const HALFTONE: STRETCH_BLT_MODE = 4i32;
pub const HORZRES: GET_DEVICE_CAPS_INDEX = 8u32;
pub const LOGPIXELSX: GET_DEVICE_CAPS_INDEX = 88u32;
pub const LOGPIXELSY: GET_DEVICE_CAPS_INDEX = 90u32;
pub const MONITOR_DEFAULTTONEAREST: MONITOR_FROM_FLAGS = 2u32;
pub const MONITOR_DEFAULTTONULL: MONITOR_FROM_FLAGS = 0u32;
pub const MONITOR_DEFAULTTOPRIMARY: MONITOR_FROM_FLAGS = 1u32;
pub const OUT_DEFAULT_PRECIS: FONT_OUTPUT_PRECISION = 0u8;
pub const PHYSICALHEIGHT: GET_DEVICE_CAPS_INDEX = 111u32;
pub const PHYSICALOFFSETX: GET_DEVICE_CAPS_INDEX = 112u32;
pub const PHYSICALOFFSETY: GET_DEVICE_CAPS_INDEX = 113u32;
pub const PHYSICALWIDTH: GET_DEVICE_CAPS_INDEX = 110u32;
pub const RDW_INTERNALPAINT: REDRAW_WINDOW_FLAGS = 2u32;
pub const RDW_NOINTERNALPAINT: REDRAW_WINDOW_FLAGS = 16u32;
pub const RGN_DIFF: RGN_COMBINE_MODE = 4i32;
pub const RGN_ERROR: GDI_REGION_TYPE = 0i32;
pub const RGN_OR: RGN_COMBINE_MODE = 2i32;
pub const SC_SCREENSAVE: u32 = 61760u32;
pub const SRCCOPY: ROP_CODE = 13369376u32;
pub const TRANSPARENT: BACKGROUND_MODE = 1u32;
pub const VERTRES: GET_DEVICE_CAPS_INDEX = 10u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BITMAP {
    pub bmType: i32,
    pub bmWidth: i32,
    pub bmHeight: i32,
    pub bmWidthBytes: i32,
    pub bmPlanes: u16,
    pub bmBitsPixel: u16,
    pub bmBits: *mut ::core::ffi::c_void,
}

impl Default for BITMAP {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BITMAPINFO {
    pub bmiHeader: BITMAPINFOHEADER,
    pub bmiColors: [RGBQUAD; 1],
}

impl Default for BITMAPINFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BITMAPINFOHEADER {
    pub biSize: u32,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: u16,
    pub biBitCount: u16,
    pub biCompression: u32,
    pub biSizeImage: u32,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: u32,
    pub biClrImportant: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BLENDFUNCTION {
    pub BlendOp: u8,
    pub BlendFlags: u8,
    pub SourceConstantAlpha: u8,
    pub AlphaFormat: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DEVMODEW {
    pub dmDeviceName: [u16; 32],
    pub dmSpecVersion: u16,
    pub dmDriverVersion: u16,
    pub dmSize: u16,
    pub dmDriverExtra: u16,
    pub dmFields: DEVMODE_FIELD_FLAGS,
    pub Anonymous1: DEVMODEW_0,
    pub dmColor: DEVMODE_COLOR,
    pub dmDuplex: DEVMODE_DUPLEX,
    pub dmYResolution: i16,
    pub dmTTOption: DEVMODE_TRUETYPE_OPTION,
    pub dmCollate: DEVMODE_COLLATE,
    pub dmFormName: [u16; 32],
    pub dmLogPixels: u16,
    pub dmBitsPerPel: u32,
    pub dmPelsWidth: u32,
    pub dmPelsHeight: u32,
    pub Anonymous2: DEVMODEW_1,
    pub dmDisplayFrequency: u32,
    pub dmICMMethod: u32,
    pub dmICMIntent: u32,
    pub dmMediaType: u32,
    pub dmDitherType: u32,
    pub dmReserved1: u32,
    pub dmReserved2: u32,
    pub dmPanningWidth: u32,
    pub dmPanningHeight: u32,
}

impl Default for DEVMODEW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union DEVMODEW_0 {
    pub Anonymous1: DEVMODEW_0_0,
    pub Anonymous2: DEVMODEW_0_1,
}

impl Default for DEVMODEW_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DEVMODEW_0_0 {
    pub dmOrientation: i16,
    pub dmPaperSize: i16,
    pub dmPaperLength: i16,
    pub dmPaperWidth: i16,
    pub dmScale: i16,
    pub dmCopies: i16,
    pub dmDefaultSource: i16,
    pub dmPrintQuality: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DEVMODEW_0_1 {
    pub dmPosition: crate::Win32::Foundation::POINTL,
    pub dmDisplayOrientation: DEVMODE_DISPLAY_ORIENTATION,
    pub dmDisplayFixedOutput: DEVMODE_DISPLAY_FIXED_OUTPUT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union DEVMODEW_1 {
    pub dmDisplayFlags: u32,
    pub dmNup: u32,
}

impl Default for DEVMODEW_1 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DISPLAY_DEVICEW {
    pub cb: u32,
    pub DeviceName: [u16; 32],
    pub DeviceString: [u16; 128],
    pub StateFlags: DISPLAY_DEVICE_STATE_FLAGS,
    pub DeviceID: [u16; 128],
    pub DeviceKey: [u16; 128],
}

impl Default for DISPLAY_DEVICEW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: crate::Win32::Foundation::RECT,
    pub rcWork: crate::Win32::Foundation::RECT,
    pub dwFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MONITORINFOEXW {
    pub monitorInfo: MONITORINFO,
    pub szDevice: [u16; 32],
}

impl Default for MONITORINFOEXW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PAINTSTRUCT {
    pub hdc: HDC,
    pub fErase: crate::core::BOOL,
    pub rcPaint: crate::Win32::Foundation::RECT,
    pub fRestore: crate::core::BOOL,
    pub fIncUpdate: crate::core::BOOL,
    pub rgbReserved: [u8; 32],
}

impl Default for PAINTSTRUCT {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RGBQUAD {
    pub rgbBlue: u8,
    pub rgbGreen: u8,
    pub rgbRed: u8,
    pub rgbReserved: u8,
}
