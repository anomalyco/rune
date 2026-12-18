//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn GetComputerNameExW(nametype: COMPUTER_NAME_FORMAT, lpbuffer: crate::core::PWSTR, nsize: *mut u32) -> crate::core::BOOL;
    pub fn GetSystemTimeAsFileTime(lpsystemtimeasfiletime: *mut crate::Win32::Foundation::FILETIME);
    pub fn GetTickCount() -> u32;
});

pub type COMPUTER_NAME_FORMAT = i32;

pub const ComputerNameDnsDomain: COMPUTER_NAME_FORMAT = 2i32;
pub const ComputerNameDnsFullyQualified: COMPUTER_NAME_FORMAT = 3i32;
pub const ComputerNameDnsHostname: COMPUTER_NAME_FORMAT = 1i32;
pub const ComputerNameMax: COMPUTER_NAME_FORMAT = 8i32;
pub const ComputerNameNetBIOS: COMPUTER_NAME_FORMAT = 0i32;
pub const ComputerNamePhysicalDnsDomain: COMPUTER_NAME_FORMAT = 6i32;
pub const ComputerNamePhysicalDnsFullyQualified: COMPUTER_NAME_FORMAT = 7i32;
pub const ComputerNamePhysicalDnsHostname: COMPUTER_NAME_FORMAT = 5i32;
pub const ComputerNamePhysicalNetBIOS: COMPUTER_NAME_FORMAT = 4i32;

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
