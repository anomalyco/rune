//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn GetModuleFileNameW(hmodule: crate::Win32::Foundation::HMODULE, lpfilename: crate::core::PWSTR, nsize: u32) -> u32;
    pub fn GetModuleHandleA(lpmodulename: crate::core::PCSTR) -> crate::Win32::Foundation::HMODULE;
    pub fn GetModuleHandleExW(dwflags: u32, lpmodulename: crate::core::PCWSTR, phmodule: *mut crate::Win32::Foundation::HMODULE) -> crate::core::BOOL;
    pub fn GetModuleHandleW(lpmodulename: crate::core::PCWSTR) -> crate::Win32::Foundation::HMODULE;
    pub fn GetProcAddress(hmodule: crate::Win32::Foundation::HMODULE, lpprocname: crate::core::PCSTR) -> crate::Win32::Foundation::FARPROC;
    pub fn LoadLibraryExW(lplibfilename: crate::core::PCWSTR, hfile: crate::Win32::Foundation::HANDLE, dwflags: LOAD_LIBRARY_FLAGS) -> crate::Win32::Foundation::HMODULE;
    pub fn LoadLibraryW(lplibfilename: crate::core::PCWSTR) -> crate::Win32::Foundation::HMODULE;
});

pub type LOAD_LIBRARY_FLAGS = u32;

pub const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4u32;
pub const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 1u32;
pub const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 2u32;
pub const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: LOAD_LIBRARY_FLAGS = 4096u32;
pub const LOAD_LIBRARY_SEARCH_SYSTEM32: LOAD_LIBRARY_FLAGS = 2048u32;
