//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("user32.dll" "system" {
    pub fn CloseDesktop(hdesktop: HDESK) -> crate::core::BOOL;
    pub fn GetThreadDesktop(dwthreadid: u32) -> HDESK;
    pub fn GetUserObjectInformationW(hobj: crate::Win32::Foundation::HANDLE, nindex: USER_OBJECT_INFORMATION_INDEX, pvinfo: *mut ::core::ffi::c_void, nlength: u32, lpnlengthneeded: *mut u32) -> crate::core::BOOL;
    pub fn OpenInputDesktop(dwflags: DESKTOP_CONTROL_FLAGS, finherit: crate::core::BOOL, dwdesiredaccess: DESKTOP_ACCESS_FLAGS) -> HDESK;
});

pub type DESKTOP_ACCESS_FLAGS = u32;
pub type DESKTOP_CONTROL_FLAGS = u32;
pub type HDESK = *mut ::core::ffi::c_void;
pub type USER_OBJECT_INFORMATION_INDEX = i32;

pub const DESKTOP_READOBJECTS: DESKTOP_ACCESS_FLAGS = 1u32;
pub const UOI_NAME: USER_OBJECT_INFORMATION_INDEX = 2i32;
