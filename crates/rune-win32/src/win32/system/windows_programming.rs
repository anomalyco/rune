//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn QueryThreadCycleTime(threadhandle: crate::Win32::Foundation::HANDLE, cycletime: *mut u64) -> crate::core::BOOL;
});
