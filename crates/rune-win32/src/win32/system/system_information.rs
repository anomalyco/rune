//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn GetSystemTimeAsFileTime(lpsystemtimeasfiletime: *mut crate::Win32::Foundation::FILETIME);
    pub fn GetTickCount() -> u32;
});

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OSVERSIONINFOW {
    pub dwOSVersionInfoSize: u32,
    pub dwMajorVersion: u32,
    pub dwMinorVersion: u32,
    pub dwBuildNumber: u32,
    pub dwPlatformId: u32,
    pub szCSDVersion: [u16; 128],
}

impl Default for OSVERSIONINFOW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
