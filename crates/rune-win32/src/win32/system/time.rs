//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn FileTimeToSystemTime(lpfiletime: *const crate::Win32::Foundation::FILETIME, lpsystemtime: *mut crate::Win32::Foundation::SYSTEMTIME) -> crate::core::BOOL;
    pub fn GetDynamicTimeZoneInformation(ptimezoneinformation: *mut DYNAMIC_TIME_ZONE_INFORMATION) -> u32;
    pub fn SystemTimeToFileTime(lpsystemtime: *const crate::Win32::Foundation::SYSTEMTIME, lpfiletime: *mut crate::Win32::Foundation::FILETIME) -> crate::core::BOOL;
    pub fn SystemTimeToTzSpecificLocalTimeEx(lptimezoneinformation: *const DYNAMIC_TIME_ZONE_INFORMATION, lpuniversaltime: *const crate::Win32::Foundation::SYSTEMTIME, lplocaltime: *mut crate::Win32::Foundation::SYSTEMTIME) -> crate::core::BOOL;
});

pub const TIME_ZONE_ID_INVALID: u32 = 4294967295u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DYNAMIC_TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: crate::Win32::Foundation::SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: crate::Win32::Foundation::SYSTEMTIME,
    pub DaylightBias: i32,
    pub TimeZoneKeyName: [u16; 128],
    pub DynamicDaylightTimeDisabled: bool,
}

impl Default for DYNAMIC_TIME_ZONE_INFORMATION {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
