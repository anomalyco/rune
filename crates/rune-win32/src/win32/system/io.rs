//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn CancelIoEx(hfile: crate::Win32::Foundation::HANDLE, lpoverlapped: *const OVERLAPPED) -> crate::core::BOOL;
    pub fn GetOverlappedResult(hfile: crate::Win32::Foundation::HANDLE, lpoverlapped: *const OVERLAPPED, lpnumberofbytestransferred: *mut u32, bwait: crate::core::BOOL) -> crate::core::BOOL;
});

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub InternalHigh: usize,
    pub Anonymous: OVERLAPPED_0,
    pub hEvent: crate::Win32::Foundation::HANDLE,
}

impl Default for OVERLAPPED {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OVERLAPPED_0 {
    pub Anonymous: OVERLAPPED_0_0,
    pub Pointer: *mut ::core::ffi::c_void,
}

impl Default for OVERLAPPED_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OVERLAPPED_0_0 {
    pub Offset: u32,
    pub OffsetHigh: u32,
}
