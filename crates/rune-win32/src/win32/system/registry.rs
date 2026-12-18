//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("advapi32.dll" "system" {
    pub fn RegCloseKey(hkey: HKEY) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegCreateKeyExW(hkey: HKEY, lpsubkey: crate::core::PCWSTR, reserved: u32, lpclass: crate::core::PCWSTR, dwoptions: REG_OPEN_CREATE_OPTIONS, samdesired: REG_SAM_FLAGS, lpsecurityattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, phkresult: *mut HKEY, lpdwdisposition: *mut REG_CREATE_KEY_DISPOSITION) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegDeleteKeyW(hkey: HKEY, lpsubkey: crate::core::PCWSTR) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegDeleteTreeW(hkey: HKEY, lpsubkey: crate::core::PCWSTR) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegDeleteValueW(hkey: HKEY, lpvaluename: crate::core::PCWSTR) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegEnumKeyExW(hkey: HKEY, dwindex: u32, lpname: crate::core::PWSTR, lpcchname: *mut u32, lpreserved: *const u32, lpclass: crate::core::PWSTR, lpcchclass: *mut u32, lpftlastwritetime: *mut crate::Win32::Foundation::FILETIME) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegEnumValueW(hkey: HKEY, dwindex: u32, lpvaluename: crate::core::PWSTR, lpcchvaluename: *mut u32, lpreserved: *const u32, lptype: *mut u32, lpdata: *mut u8, lpcbdata: *mut u32) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegGetValueW(hkey: HKEY, lpsubkey: crate::core::PCWSTR, lpvalue: crate::core::PCWSTR, dwflags: REG_ROUTINE_FLAGS, pdwtype: *mut REG_VALUE_TYPE, pvdata: *mut ::core::ffi::c_void, pcbdata: *mut u32) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegOpenKeyExW(hkey: HKEY, lpsubkey: crate::core::PCWSTR, uloptions: u32, samdesired: REG_SAM_FLAGS, phkresult: *mut HKEY) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegQueryInfoKeyW(hkey: HKEY, lpclass: crate::core::PWSTR, lpcchclass: *mut u32, lpreserved: *const u32, lpcsubkeys: *mut u32, lpcbmaxsubkeylen: *mut u32, lpcbmaxclasslen: *mut u32, lpcvalues: *mut u32, lpcbmaxvaluenamelen: *mut u32, lpcbmaxvaluelen: *mut u32, lpcbsecuritydescriptor: *mut u32, lpftlastwritetime: *mut crate::Win32::Foundation::FILETIME) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegQueryValueExW(hkey: HKEY, lpvaluename: crate::core::PCWSTR, lpreserved: *const u32, lptype: *mut REG_VALUE_TYPE, lpdata: *mut u8, lpcbdata: *mut u32) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn RegSetValueExW(hkey: HKEY, lpvaluename: crate::core::PCWSTR, reserved: u32, dwtype: REG_VALUE_TYPE, lpdata: *const u8, cbdata: u32) -> crate::Win32::Foundation::WIN32_ERROR;
});

pub type HKEY = *mut ::core::ffi::c_void;
pub type REG_CREATE_KEY_DISPOSITION = u32;
pub type REG_OPEN_CREATE_OPTIONS = u32;
pub type REG_ROUTINE_FLAGS = u32;
pub type REG_SAM_FLAGS = u32;
pub type REG_VALUE_TYPE = u32;

pub const HKEY_CLASSES_ROOT: HKEY = -2147483648i32 as _;
pub const HKEY_CURRENT_CONFIG: HKEY = -2147483643i32 as _;
pub const HKEY_CURRENT_USER: HKEY = -2147483647i32 as _;
pub const HKEY_CURRENT_USER_LOCAL_SETTINGS: HKEY = -2147483641i32 as _;
pub const HKEY_DYN_DATA: HKEY = -2147483642i32 as _;
pub const HKEY_LOCAL_MACHINE: HKEY = -2147483646i32 as _;
pub const HKEY_PERFORMANCE_DATA: HKEY = -2147483644i32 as _;
pub const HKEY_PERFORMANCE_NLSTEXT: HKEY = -2147483552i32 as _;
pub const HKEY_PERFORMANCE_TEXT: HKEY = -2147483568i32 as _;
pub const HKEY_USERS: HKEY = -2147483645i32 as _;
pub const KEY_READ: REG_SAM_FLAGS = 131097u32;
pub const KEY_WRITE: REG_SAM_FLAGS = 131078u32;
pub const REG_BINARY: REG_VALUE_TYPE = 3u32;
pub const REG_DWORD: REG_VALUE_TYPE = 4u32;
pub const REG_EXPAND_SZ: REG_VALUE_TYPE = 2u32;
pub const REG_MULTI_SZ: REG_VALUE_TYPE = 7u32;
pub const REG_OPTION_NON_VOLATILE: REG_OPEN_CREATE_OPTIONS = 0u32;
pub const REG_QWORD: REG_VALUE_TYPE = 11u32;
pub const REG_SZ: REG_VALUE_TYPE = 1u32;
pub const RRF_NOEXPAND: REG_ROUTINE_FLAGS = 268435456u32;
pub const RRF_RT_ANY: REG_ROUTINE_FLAGS = 65535u32;
pub const RRF_RT_DWORD: REG_ROUTINE_FLAGS = 24u32;
pub const RRF_RT_QWORD: REG_ROUTINE_FLAGS = 72u32;
pub const RRF_RT_REG_BINARY: REG_ROUTINE_FLAGS = 8u32;
pub const RRF_RT_REG_DWORD: REG_ROUTINE_FLAGS = 16u32;
pub const RRF_RT_REG_EXPAND_SZ: REG_ROUTINE_FLAGS = 4u32;
pub const RRF_RT_REG_MULTI_SZ: REG_ROUTINE_FLAGS = 32u32;
pub const RRF_RT_REG_NONE: REG_ROUTINE_FLAGS = 1u32;
pub const RRF_RT_REG_QWORD: REG_ROUTINE_FLAGS = 64u32;
pub const RRF_RT_REG_SZ: REG_ROUTINE_FLAGS = 2u32;
pub const RRF_SUBKEY_WOW6432KEY: REG_ROUTINE_FLAGS = 131072u32;
pub const RRF_SUBKEY_WOW6464KEY: REG_ROUTINE_FLAGS = 65536u32;
pub const RRF_WOW64_MASK: REG_ROUTINE_FLAGS = 196608u32;
pub const RRF_ZEROONFAILURE: REG_ROUTINE_FLAGS = 536870912u32;
