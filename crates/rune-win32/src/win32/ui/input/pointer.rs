//! Bindings extracted from `windows-sys` 0.61.2.

pub type POINTER_BUTTON_CHANGE_TYPE = i32;
pub type POINTER_FLAGS = u32;

pub const POINTER_FLAG_CANCELED: POINTER_FLAGS = 32768u32;
pub const POINTER_FLAG_DOWN: POINTER_FLAGS = 65536u32;
pub const POINTER_FLAG_INCONTACT: POINTER_FLAGS = 4u32;
pub const POINTER_FLAG_UP: POINTER_FLAGS = 262144u32;
pub const POINTER_FLAG_UPDATE: POINTER_FLAGS = 131072u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct POINTER_INFO {
    pub pointerType: crate::Win32::UI::WindowsAndMessaging::POINTER_INPUT_TYPE,
    pub pointerId: u32,
    pub frameId: u32,
    pub pointerFlags: POINTER_FLAGS,
    pub sourceDevice: crate::Win32::Foundation::HANDLE,
    pub hwndTarget: crate::Win32::Foundation::HWND,
    pub ptPixelLocation: crate::Win32::Foundation::POINT,
    pub ptHimetricLocation: crate::Win32::Foundation::POINT,
    pub ptPixelLocationRaw: crate::Win32::Foundation::POINT,
    pub ptHimetricLocationRaw: crate::Win32::Foundation::POINT,
    pub dwTime: u32,
    pub historyCount: u32,
    pub InputData: i32,
    pub dwKeyStates: u32,
    pub PerformanceCount: u64,
    pub ButtonChangeType: POINTER_BUTTON_CHANGE_TYPE,
}

impl Default for POINTER_INFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINTER_PEN_INFO {
    pub pointerInfo: POINTER_INFO,
    pub penFlags: u32,
    pub penMask: u32,
    pub pressure: u32,
    pub rotation: u32,
    pub tiltX: i32,
    pub tiltY: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINTER_TOUCH_INFO {
    pub pointerInfo: POINTER_INFO,
    pub touchFlags: u32,
    pub touchMask: u32,
    pub rcContact: crate::Win32::Foundation::RECT,
    pub rcContactRaw: crate::Win32::Foundation::RECT,
    pub orientation: u32,
    pub pressure: u32,
}
