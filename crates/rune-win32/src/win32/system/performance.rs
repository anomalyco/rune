//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn QueryPerformanceCounter(lpperformancecount: *mut i64) -> crate::core::BOOL;
    pub fn QueryPerformanceFrequency(lpfrequency: *mut i64) -> crate::core::BOOL;
});
