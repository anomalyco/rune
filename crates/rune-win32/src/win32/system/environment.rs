//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn GetCommandLineW() -> crate::core::PCWSTR;
});
