#[allow(unused_imports)]
use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CREATESTRUCTW {
    pub lpCreateParams: *mut ::core::ffi::c_void,
    pub hInstance: crate::Win32::Foundation::HINSTANCE,
    pub hMenu: HMENU,
    pub hwndParent: crate::Win32::Foundation::HWND,
    pub cy: i32,
    pub cx: i32,
    pub y: i32,
    pub x: i32,
    pub style: i32,
    pub lpszName: crate::core::PCWSTR,
    pub lpszClass: crate::core::PCWSTR,
    pub dwExStyle: WINDOW_EX_STYLE,
}

impl Default for CREATESTRUCTW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CWPSTRUCT {
    pub lParam: crate::Win32::Foundation::LPARAM,
    pub wParam: crate::Win32::Foundation::WPARAM,
    pub message: u32,
    pub hwnd: crate::Win32::Foundation::HWND,
}

impl Default for CWPSTRUCT {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FLASHWINFO {
    pub cbSize: u32,
    pub hwnd: crate::Win32::Foundation::HWND,
    pub dwFlags: FLASHWINFO_FLAGS,
    pub uCount: u32,
    pub dwTimeout: u32,
}

impl Default for FLASHWINFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ICONINFO {
    pub fIcon: crate::core::BOOL,
    pub xHotspot: u32,
    pub yHotspot: u32,
    pub hbmMask: crate::Win32::Graphics::Gdi::HBITMAP,
    pub hbmColor: crate::Win32::Graphics::Gdi::HBITMAP,
}

impl Default for ICONINFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KBDLLHOOKSTRUCT {
    pub vkCode: u32,
    pub scanCode: u32,
    pub flags: KBDLLHOOKSTRUCT_FLAGS,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MINMAXINFO {
    pub ptReserved: crate::Win32::Foundation::POINT,
    pub ptMaxSize: crate::Win32::Foundation::POINT,
    pub ptMaxPosition: crate::Win32::Foundation::POINT,
    pub ptMinTrackSize: crate::Win32::Foundation::POINT,
    pub ptMaxTrackSize: crate::Win32::Foundation::POINT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MSG {
    pub hwnd: crate::Win32::Foundation::HWND,
    pub message: u32,
    pub wParam: crate::Win32::Foundation::WPARAM,
    pub lParam: crate::Win32::Foundation::LPARAM,
    pub time: u32,
    pub pt: crate::Win32::Foundation::POINT,
}

impl Default for MSG {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MSLLHOOKSTRUCT {
    pub pt: crate::Win32::Foundation::POINT,
    pub mouseData: u32,
    pub flags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NCCALCSIZE_PARAMS {
    pub rgrc: [crate::Win32::Foundation::RECT; 3],
    pub lppos: *mut WINDOWPOS,
}

impl Default for NCCALCSIZE_PARAMS {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TPMPARAMS {
    pub cbSize: u32,
    pub rcExclude: crate::Win32::Foundation::RECT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UPDATELAYEREDWINDOWINFO {
    pub cbSize: u32,
    pub hdcDst: crate::Win32::Graphics::Gdi::HDC,
    pub pptDst: *const crate::Win32::Foundation::POINT,
    pub psize: *const crate::Win32::Foundation::SIZE,
    pub hdcSrc: crate::Win32::Graphics::Gdi::HDC,
    pub pptSrc: *const crate::Win32::Foundation::POINT,
    pub crKey: crate::Win32::Foundation::COLORREF,
    pub pblend: *const crate::Win32::Graphics::Gdi::BLENDFUNCTION,
    pub dwFlags: UPDATE_LAYERED_WINDOW_FLAGS,
    pub prcDirty: *const crate::Win32::Foundation::RECT,
}

impl Default for UPDATELAYEREDWINDOWINFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct WINDOWINFO {
    pub cbSize: u32,
    pub rcWindow: crate::Win32::Foundation::RECT,
    pub rcClient: crate::Win32::Foundation::RECT,
    pub dwStyle: WINDOW_STYLE,
    pub dwExStyle: WINDOW_EX_STYLE,
    pub dwWindowStatus: u32,
    pub cxWindowBorders: u32,
    pub cyWindowBorders: u32,
    pub atomWindowType: u16,
    pub wCreatorVersion: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct WINDOWPLACEMENT {
    pub length: u32,
    pub flags: WINDOWPLACEMENT_FLAGS,
    pub showCmd: u32,
    pub ptMinPosition: crate::Win32::Foundation::POINT,
    pub ptMaxPosition: crate::Win32::Foundation::POINT,
    pub rcNormalPosition: crate::Win32::Foundation::RECT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WINDOWPOS {
    pub hwnd: crate::Win32::Foundation::HWND,
    pub hwndInsertAfter: crate::Win32::Foundation::HWND,
    pub x: i32,
    pub y: i32,
    pub cx: i32,
    pub cy: i32,
    pub flags: SET_WINDOW_POS_FLAGS,
}

impl Default for WINDOWPOS {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WNDCLASSEXW {
    pub cbSize: u32,
    pub style: WNDCLASS_STYLES,
    pub lpfnWndProc: WNDPROC,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: crate::Win32::Foundation::HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: crate::Win32::Graphics::Gdi::HBRUSH,
    pub lpszMenuName: crate::core::PCWSTR,
    pub lpszClassName: crate::core::PCWSTR,
    pub hIconSm: HICON,
}

impl Default for WNDCLASSEXW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WNDCLASSW {
    pub style: WNDCLASS_STYLES,
    pub lpfnWndProc: WNDPROC,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: crate::Win32::Foundation::HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: crate::Win32::Graphics::Gdi::HBRUSH,
    pub lpszMenuName: crate::core::PCWSTR,
    pub lpszClassName: crate::core::PCWSTR,
}

impl Default for WNDCLASSW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
