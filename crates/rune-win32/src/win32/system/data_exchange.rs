//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("user32.dll" "system" {
    pub fn AddClipboardFormatListener(hwnd: crate::Win32::Foundation::HWND) -> crate::core::BOOL;
    pub fn CloseClipboard() -> crate::core::BOOL;
    pub fn EmptyClipboard() -> crate::core::BOOL;
    pub fn EnumClipboardFormats(format: u32) -> u32;
    pub fn GetClipboardData(uformat: u32) -> crate::Win32::Foundation::HANDLE;
    pub fn GetClipboardFormatNameW(format: u32, lpszformatname: crate::core::PWSTR, cchmaxcount: i32) -> i32;
    pub fn GetClipboardOwner() -> crate::Win32::Foundation::HWND;
    pub fn GetClipboardSequenceNumber() -> u32;
    pub fn GetOpenClipboardWindow() -> crate::Win32::Foundation::HWND;
    pub fn IsClipboardFormatAvailable(format: u32) -> crate::core::BOOL;
    pub fn OpenClipboard(hwndnewowner: crate::Win32::Foundation::HWND) -> crate::core::BOOL;
    pub fn RegisterClipboardFormatW(lpszformat: crate::core::PCWSTR) -> u32;
    pub fn RemoveClipboardFormatListener(hwnd: crate::Win32::Foundation::HWND) -> crate::core::BOOL;
    pub fn SetClipboardData(uformat: u32, hmem: crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::HANDLE;
});
