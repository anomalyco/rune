//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn CreateToolhelp32Snapshot(dwflags: CREATE_TOOLHELP_SNAPSHOT_FLAGS, th32processid: u32) -> crate::Win32::Foundation::HANDLE;
    pub fn Process32FirstW(hsnapshot: crate::Win32::Foundation::HANDLE, lppe: *mut PROCESSENTRY32W) -> crate::core::BOOL;
    pub fn Process32NextW(hsnapshot: crate::Win32::Foundation::HANDLE, lppe: *mut PROCESSENTRY32W) -> crate::core::BOOL;
});

pub type CREATE_TOOLHELP_SNAPSHOT_FLAGS = u32;

pub const TH32CS_SNAPPROCESS: CREATE_TOOLHELP_SNAPSHOT_FLAGS = 2u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PROCESSENTRY32W {
    pub dwSize: u32,
    pub cntUsage: u32,
    pub th32ProcessID: u32,
    pub th32DefaultHeapID: usize,
    pub th32ModuleID: u32,
    pub cntThreads: u32,
    pub th32ParentProcessID: u32,
    pub pcPriClassBase: i32,
    pub dwFlags: u32,
    pub szExeFile: [u16; 260],
}

impl Default for PROCESSENTRY32W {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
