//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn CompareStringEx(lplocalename: crate::core::PCWSTR, dwcmpflags: COMPARE_STRING_FLAGS, lpstring1: crate::core::PCWSTR, cchcount1: i32, lpstring2: crate::core::PCWSTR, cchcount2: i32, lpversioninformation: *const NLSVERSIONINFO, lpreserved: *const ::core::ffi::c_void, lparam: crate::Win32::Foundation::LPARAM) -> COMPARESTRING_RESULT;
    pub fn GetLocaleInfoEx(lplocalename: crate::core::PCWSTR, lctype: u32, lplcdata: crate::core::PWSTR, cchdata: i32) -> i32;
    pub fn GetUserDefaultLocaleName(lplocalename: crate::core::PWSTR, cchlocalename: i32) -> i32;
    pub fn GetUserPreferredUILanguages(dwflags: u32, pulnumlanguages: *mut u32, pwszlanguagesbuffer: crate::core::PWSTR, pcchlanguagesbuffer: *mut u32) -> crate::core::BOOL;
    pub fn LCIDToLocaleName(locale: u32, lpname: crate::core::PWSTR, cchname: i32, dwflags: u32) -> i32;
    pub fn LocaleNameToLCID(lplocalename: crate::core::PCWSTR, dwflags: u32) -> u32;
});

pub type COMPARE_STRING_FLAGS = u32;
pub type COMPARESTRING_RESULT = i32;
pub type CORRECTIVE_ACTION = i32;

pub const CORRECTIVE_ACTION_GET_SUGGESTIONS: CORRECTIVE_ACTION = 1i32;
pub const CORRECTIVE_ACTION_REPLACE: CORRECTIVE_ACTION = 2i32;
pub const LINGUISTIC_IGNORECASE: COMPARE_STRING_FLAGS = 16u32;
pub const LOCALE_ALLOW_NEUTRAL_NAMES: u32 = 134217728u32;
pub const LOCALE_SENGLISHDISPLAYNAME: u32 = 114u32;
pub const MUI_LANGUAGE_NAME: u32 = 8u32;
pub const NORM_LINGUISTIC_CASING: COMPARE_STRING_FLAGS = 134217728u32;
pub const SORT_DIGITSASNUMBERS: COMPARE_STRING_FLAGS = 8u32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NLSVERSIONINFO {
    pub dwNLSVersionInfoSize: u32,
    pub dwNLSVersion: u32,
    pub dwDefinedVersion: u32,
    pub dwEffectiveId: u32,
    pub guidCustomVersion: crate::core::GUID,
}
