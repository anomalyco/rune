//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn ProcessIdToSessionId(dwprocessid: u32, psessionid: *mut u32) -> crate::core::BOOL;
});
