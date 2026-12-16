//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("comctl32.dll" "system" {
    pub fn TaskDialogIndirect(ptaskconfig: *const TASKDIALOGCONFIG, pnbutton: *mut i32, pnradiobutton: *mut i32, pfverificationflagchecked: *mut crate::core::BOOL) -> crate::core::HRESULT;
});

crate::link::link!("uxtheme.dll" "system" {
    pub fn SetWindowTheme(hwnd: crate::Win32::Foundation::HWND, pszsubappname: crate::core::PCWSTR, pszsubidlist: crate::core::PCWSTR) -> crate::core::HRESULT;
});

pub type PFTASKDIALOGCALLBACK = Option<unsafe extern "system" fn(hwnd: crate::Win32::Foundation::HWND, msg: u32, wparam: crate::Win32::Foundation::WPARAM, lparam: crate::Win32::Foundation::LPARAM, lprefdata: isize) -> crate::core::HRESULT>;
pub type TASKDIALOG_COMMON_BUTTON_FLAGS = i32;
pub type TASKDIALOG_FLAGS = i32;

pub const HOVER_DEFAULT: u32 = 4294967295u32;
pub const TD_ERROR_ICON: crate::core::PCWSTR = 65534u16 as _;
pub const TD_INFORMATION_ICON: crate::core::PCWSTR = 65533u16 as _;
pub const TD_WARNING_ICON: crate::core::PCWSTR = 65535u16 as _;
pub const TDCBF_OK_BUTTON: TASKDIALOG_COMMON_BUTTON_FLAGS = 1i32;
pub const TDF_ALLOW_DIALOG_CANCELLATION: TASKDIALOG_FLAGS = 8i32;
pub const TDF_POSITION_RELATIVE_TO_WINDOW: TASKDIALOG_FLAGS = 4096i32;
pub const WM_MOUSELEAVE: u32 = 675u32;

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct TASKDIALOG_BUTTON {
    pub nButtonID: i32,
    pub pszButtonText: crate::core::PCWSTR,
}

impl Default for TASKDIALOG_BUTTON {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct TASKDIALOGCONFIG {
    pub cbSize: u32,
    pub hwndParent: crate::Win32::Foundation::HWND,
    pub hInstance: crate::Win32::Foundation::HINSTANCE,
    pub dwFlags: TASKDIALOG_FLAGS,
    pub dwCommonButtons: TASKDIALOG_COMMON_BUTTON_FLAGS,
    pub pszWindowTitle: crate::core::PCWSTR,
    pub Anonymous1: TASKDIALOGCONFIG_0,
    pub pszMainInstruction: crate::core::PCWSTR,
    pub pszContent: crate::core::PCWSTR,
    pub cButtons: u32,
    pub pButtons: *const TASKDIALOG_BUTTON,
    pub nDefaultButton: i32,
    pub cRadioButtons: u32,
    pub pRadioButtons: *const TASKDIALOG_BUTTON,
    pub nDefaultRadioButton: i32,
    pub pszVerificationText: crate::core::PCWSTR,
    pub pszExpandedInformation: crate::core::PCWSTR,
    pub pszExpandedControlText: crate::core::PCWSTR,
    pub pszCollapsedControlText: crate::core::PCWSTR,
    pub Anonymous2: TASKDIALOGCONFIG_1,
    pub pszFooter: crate::core::PCWSTR,
    pub pfCallback: PFTASKDIALOGCALLBACK,
    pub lpCallbackData: isize,
    pub cxWidth: u32,
}

impl Default for TASKDIALOGCONFIG {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub union TASKDIALOGCONFIG_0 {
    pub hMainIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
    pub pszMainIcon: crate::core::PCWSTR,
}

impl Default for TASKDIALOGCONFIG_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub union TASKDIALOGCONFIG_1 {
    pub hFooterIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
    pub pszFooterIcon: crate::core::PCWSTR,
}

impl Default for TASKDIALOGCONFIG_1 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
