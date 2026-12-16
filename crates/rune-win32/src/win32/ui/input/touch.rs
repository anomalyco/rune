//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("user32.dll" "system" {
    pub fn CloseTouchInputHandle(htouchinput: HTOUCHINPUT) -> crate::core::BOOL;
    pub fn GetTouchInputInfo(htouchinput: HTOUCHINPUT, cinputs: u32, pinputs: *mut TOUCHINPUT, cbsize: i32) -> crate::core::BOOL;
    pub fn RegisterTouchWindow(hwnd: crate::Win32::Foundation::HWND, ulflags: REGISTER_TOUCH_WINDOW_FLAGS) -> crate::core::BOOL;
});

pub type HTOUCHINPUT = *mut ::core::ffi::c_void;
pub type REGISTER_TOUCH_WINDOW_FLAGS = u32;
pub type TOUCHEVENTF_FLAGS = u32;
pub type TOUCHINPUTMASKF_MASK = u32;

pub const TOUCHEVENTF_DOWN: TOUCHEVENTF_FLAGS = 2u32;
pub const TOUCHEVENTF_MOVE: TOUCHEVENTF_FLAGS = 1u32;
pub const TOUCHEVENTF_UP: TOUCHEVENTF_FLAGS = 4u32;
pub const TWF_WANTPALM: REGISTER_TOUCH_WINDOW_FLAGS = 2u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TOUCHINPUT {
    pub x: i32,
    pub y: i32,
    pub hSource: crate::Win32::Foundation::HANDLE,
    pub dwID: u32,
    pub dwFlags: TOUCHEVENTF_FLAGS,
    pub dwMask: TOUCHINPUTMASKF_MASK,
    pub dwTime: u32,
    pub dwExtraInfo: usize,
    pub cxContact: u32,
    pub cyContact: u32,
}

impl Default for TOUCHINPUT {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
