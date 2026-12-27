//! Bindings extracted from `windows-sys` 0.61.2.

#[path = "common.rs"]
pub mod Common;

crate::link::link!("comctl32.dll" "system" {
    pub fn DefSubclassProc(hwnd: crate::Win32::Foundation::HWND, umsg: u32, wparam: crate::Win32::Foundation::WPARAM, lparam: crate::Win32::Foundation::LPARAM) -> crate::Win32::Foundation::LRESULT;
    pub fn RemoveWindowSubclass(hwnd: crate::Win32::Foundation::HWND, pfnsubclass: SUBCLASSPROC, uidsubclass: usize) -> crate::core::BOOL;
    pub fn SetWindowSubclass(hwnd: crate::Win32::Foundation::HWND, pfnsubclass: SUBCLASSPROC, uidsubclass: usize, dwrefdata: usize) -> crate::core::BOOL;
});

crate::link::link!("shell32.dll" "system" {
    pub fn DragQueryFileW(hdrop: HDROP, ifile: u32, lpszfile: crate::core::PWSTR, cch: u32) -> u32;
    pub fn ILClone(pidl: *const crate::Win32::UI::Shell::Common::ITEMIDLIST) -> *mut crate::Win32::UI::Shell::Common::ITEMIDLIST;
    pub fn ILCreateFromPathW(pszpath: crate::core::PCWSTR) -> *mut crate::Win32::UI::Shell::Common::ITEMIDLIST;
    pub fn ILFindLastID(pidl: *const crate::Win32::UI::Shell::Common::ITEMIDLIST) -> *mut crate::Win32::UI::Shell::Common::ITEMIDLIST;
    pub fn ILFree(pidl: *const crate::Win32::UI::Shell::Common::ITEMIDLIST);
    pub fn ILIsParent(pidl1: *const crate::Win32::UI::Shell::Common::ITEMIDLIST, pidl2: *const crate::Win32::UI::Shell::Common::ITEMIDLIST, fimmediate: crate::core::BOOL) -> crate::core::BOOL;
    pub fn ILRemoveLastID(pidl: *mut crate::Win32::UI::Shell::Common::ITEMIDLIST) -> crate::core::BOOL;
    pub fn SetCurrentProcessExplicitAppUserModelID(appid: crate::core::PCWSTR) -> crate::core::HRESULT;
    pub fn SHAppBarMessage(dwmessage: u32, pdata: *mut APPBARDATA) -> usize;
    pub fn SHChangeNotify(weventid: i32, uflags: SHCNF_FLAGS, dwitem1: *const ::core::ffi::c_void, dwitem2: *const ::core::ffi::c_void);
    pub fn SHCreateDataObject(pidlfolder: *const crate::Win32::UI::Shell::Common::ITEMIDLIST, cidl: u32, apidl: *const *const crate::Win32::UI::Shell::Common::ITEMIDLIST, pdtinner: *mut ::core::ffi::c_void, riid: *const crate::core::GUID, ppv: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn SHCreateItemFromParsingName(pszpath: crate::core::PCWSTR, pbc: *mut ::core::ffi::c_void, riid: *const crate::core::GUID, ppv: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn SHCreateStdEnumFmtEtc(cfmt: u32, afmt: *const crate::Win32::System::Com::FORMATETC, ppenumformatetc: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn Shell_NotifyIconGetRect(identifier: *const NOTIFYICONIDENTIFIER, iconlocation: *mut crate::Win32::Foundation::RECT) -> crate::core::HRESULT;
    pub fn Shell_NotifyIconW(dwmessage: NOTIFY_ICON_MESSAGE, lpdata: *const NOTIFYICONDATAW) -> crate::core::BOOL;
    pub fn ShellExecuteExW(pexecinfo: *mut SHELLEXECUTEINFOW) -> crate::core::BOOL;
    pub fn ShellExecuteW(hwnd: crate::Win32::Foundation::HWND, lpoperation: crate::core::PCWSTR, lpfile: crate::core::PCWSTR, lpparameters: crate::core::PCWSTR, lpdirectory: crate::core::PCWSTR, nshowcmd: crate::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) -> crate::Win32::Foundation::HINSTANCE;
    pub fn SHGetKnownFolderPath(rfid: *const crate::core::GUID, dwflags: u32, htoken: crate::Win32::Foundation::HANDLE, ppszpath: *mut crate::core::PWSTR) -> crate::core::HRESULT;
    pub fn SHOpenFolderAndSelectItems(pidlfolder: *const crate::Win32::UI::Shell::Common::ITEMIDLIST, cidl: u32, apidl: *const *const crate::Win32::UI::Shell::Common::ITEMIDLIST, dwflags: u32) -> crate::core::HRESULT;
    pub fn SHQueryUserNotificationState(pquns: *mut QUERY_USER_NOTIFICATION_STATE) -> crate::core::HRESULT;
});

crate::link::link!("shlwapi.dll" "system" {
    pub fn SHCreateStreamOnFileEx(pszfile: crate::core::PCWSTR, grfmode: u32, dwattributes: u32, fcreate: crate::core::BOOL, pstmtemplate: *mut ::core::ffi::c_void, ppstm: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
});

pub type DROPIMAGETYPE = i32;
pub type DSH_FLAGS = i32;
pub type FD_FLAGS = i32;
pub type FILEOPENDIALOGOPTIONS = u32;
pub type HDROP = *mut ::core::ffi::c_void;
pub type KNOWN_FOLDER_FLAG = i32;
pub type NOTIFY_ICON_DATA_FLAGS = u32;
pub type NOTIFY_ICON_INFOTIP_FLAGS = u32;
pub type NOTIFY_ICON_MESSAGE = u32;
pub type NOTIFY_ICON_STATE = u32;
pub type QUERY_USER_NOTIFICATION_STATE = i32;
pub type SHCNE_ID = u32;
pub type SHCNF_FLAGS = u32;
pub type SIGDN = i32;
pub type SUBCLASSPROC = Option<unsafe extern "system" fn(hwnd: crate::Win32::Foundation::HWND, umsg: u32, wparam: crate::Win32::Foundation::WPARAM, lparam: crate::Win32::Foundation::LPARAM, uidsubclass: usize, dwrefdata: usize) -> crate::Win32::Foundation::LRESULT>;
pub type TBPFLAG = i32;

pub const ABE_BOTTOM: u32 = 3u32;
pub const ABE_LEFT: u32 = 0u32;
pub const ABE_RIGHT: u32 = 2u32;
pub const ABE_TOP: u32 = 1u32;
pub const ABM_GETAUTOHIDEBAREX: u32 = 11u32;
pub const BHID_DataObject: crate::core::GUID = crate::core::GUID::from_u128(0xb8c0bd9f_ed24_455c_83e6_d5390c4fe8c4);
pub const CFSTR_DROPDESCRIPTION: crate::core::PCWSTR = crate::core::w!("DropDescription");
pub const CLSID_DragDropHelper: crate::core::GUID = crate::core::GUID::from_u128(0x4657278a_411b_11d2_839a_00c04fd918d0);
pub const DROPIMAGE_COPY: DROPIMAGETYPE = 1i32;
pub const DROPIMAGE_INVALID: DROPIMAGETYPE = -1i32;
pub const DROPIMAGE_LABEL: DROPIMAGETYPE = 6i32;
pub const DROPIMAGE_LINK: DROPIMAGETYPE = 4i32;
pub const DROPIMAGE_MOVE: DROPIMAGETYPE = 2i32;
pub const DROPIMAGE_NONE: DROPIMAGETYPE = 0i32;
pub const DROPIMAGE_WARNING: DROPIMAGETYPE = 7i32;
pub const DSH_ALLOWDROPDESCRIPTIONTEXT: DSH_FLAGS = 1i32;
pub const FD_ATTRIBUTES: FD_FLAGS = 4i32;
pub const FD_FILESIZE: FD_FLAGS = 64i32;
pub const FD_PROGRESSUI: FD_FLAGS = 16384i32;
pub const FD_UNICODE: FD_FLAGS = -2147483648i32;
pub const FOLDERID_Desktop: crate::core::GUID = crate::core::GUID::from_u128(0xb4bfcc3a_db2c_424c_b029_7fe99a87c641);
pub const FOLDERID_Documents: crate::core::GUID = crate::core::GUID::from_u128(0xfdd39ad0_238f_46af_adb4_6c85480369c7);
pub const FOLDERID_Downloads: crate::core::GUID = crate::core::GUID::from_u128(0x374de290_123f_4565_9164_39c4925e467b);
pub const FOLDERID_LocalAppData: crate::core::GUID = crate::core::GUID::from_u128(0xf1b32785_6fba_4fcf_9d55_7b8e7f157091);
pub const FOLDERID_Profile: crate::core::GUID = crate::core::GUID::from_u128(0x5e6c858f_0e22_4760_9afe_ea3317b67173);
pub const FOLDERID_ProgramFiles: crate::core::GUID = crate::core::GUID::from_u128(0x905e63b6_c1bf_494e_b29c_65b732d3d21a);
pub const FOLDERID_Programs: crate::core::GUID = crate::core::GUID::from_u128(0xa77f5d77_2e2b_44c3_a6a2_aba601054a51);
pub const FOLDERID_RoamingAppData: crate::core::GUID = crate::core::GUID::from_u128(0x3eb685db_65f9_4cf6_a03a_e3ef65729f3d);
pub const FOLDERID_UserProgramFiles: crate::core::GUID = crate::core::GUID::from_u128(0x5cd7aee2_2219_4a67_b85d_6c9ce15660cb);
pub const FOLDERID_Windows: crate::core::GUID = crate::core::GUID::from_u128(0xf38bf404_1d43_42f2_9305_67de0b28fc23);
pub const FOS_ALLOWMULTISELECT: FILEOPENDIALOGOPTIONS = 512u32;
pub const FOS_DONTADDTORECENT: FILEOPENDIALOGOPTIONS = 33554432u32;
pub const FOS_FILEMUSTEXIST: FILEOPENDIALOGOPTIONS = 4096u32;
pub const FOS_FORCEFILESYSTEM: FILEOPENDIALOGOPTIONS = 64u32;
pub const FOS_NOCHANGEDIR: FILEOPENDIALOGOPTIONS = 8u32;
pub const FOS_OVERWRITEPROMPT: FILEOPENDIALOGOPTIONS = 2u32;
pub const FOS_PATHMUSTEXIST: FILEOPENDIALOGOPTIONS = 2048u32;
pub const FOS_PICKFOLDERS: FILEOPENDIALOGOPTIONS = 32u32;
pub const KF_FLAG_DEFAULT: KNOWN_FOLDER_FLAG = 0i32;
pub const KF_FLAG_DONT_VERIFY: KNOWN_FOLDER_FLAG = 16384i32;
pub const NIF_ICON: NOTIFY_ICON_DATA_FLAGS = 2u32;
pub const NIF_MESSAGE: NOTIFY_ICON_DATA_FLAGS = 1u32;
pub const NIF_TIP: NOTIFY_ICON_DATA_FLAGS = 4u32;
pub const NIM_ADD: NOTIFY_ICON_MESSAGE = 0u32;
pub const NIM_DELETE: NOTIFY_ICON_MESSAGE = 2u32;
pub const NIM_MODIFY: NOTIFY_ICON_MESSAGE = 1u32;
pub const NIN_SELECT: u32 = 1024u32;
pub const NINF_KEY: u32 = 1u32;
pub const QUNS_ACCEPTS_NOTIFICATIONS: QUERY_USER_NOTIFICATION_STATE = 5i32;
pub const SEE_MASK_FLAG_NO_UI: u32 = 1024u32;
pub const SEE_MASK_NOASYNC: u32 = 256u32;
pub const SHCNE_ASSOCCHANGED: SHCNE_ID = 134217728u32;
pub const SHCNF_IDLIST: SHCNF_FLAGS = 0u32;
pub const SIGDN_FILESYSPATH: SIGDN = -2147123200i32;
pub const TBPF_ERROR: TBPFLAG = 4i32;
pub const TBPF_INDETERMINATE: TBPFLAG = 1i32;
pub const TBPF_NOPROGRESS: TBPFLAG = 0i32;
pub const TBPF_NORMAL: TBPFLAG = 2i32;
pub const TBPF_PAUSED: TBPFLAG = 8i32;

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub struct APPBARDATA {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uCallbackMessage: u32,
    pub uEdge: u32,
    pub rc: crate::Win32::Foundation::RECT,
    pub lParam: crate::Win32::Foundation::LPARAM,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for APPBARDATA {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub struct APPBARDATA {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uCallbackMessage: u32,
    pub uEdge: u32,
    pub rc: crate::Win32::Foundation::RECT,
    pub lParam: crate::Win32::Foundation::LPARAM,
}

#[cfg(target_arch = "x86")]
impl Default for APPBARDATA {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct DROPDESCRIPTION {
    pub r#type: DROPIMAGETYPE,
    pub szMessage: [u16; 260],
    pub szInsert: [u16; 260],
}

impl Default for DROPDESCRIPTION {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct FILEDESCRIPTORW {
    pub dwFlags: u32,
    pub clsid: crate::core::GUID,
    pub sizel: crate::Win32::Foundation::SIZE,
    pub pointl: crate::Win32::Foundation::POINTL,
    pub dwFileAttributes: u32,
    pub ftCreationTime: crate::Win32::Foundation::FILETIME,
    pub ftLastAccessTime: crate::Win32::Foundation::FILETIME,
    pub ftLastWriteTime: crate::Win32::Foundation::FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub cFileName: [u16; 260],
}

impl Default for FILEDESCRIPTORW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub struct NOTIFYICONDATAW {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uID: u32,
    pub uFlags: NOTIFY_ICON_DATA_FLAGS,
    pub uCallbackMessage: u32,
    pub hIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
    pub szTip: [u16; 128],
    pub dwState: NOTIFY_ICON_STATE,
    pub dwStateMask: NOTIFY_ICON_STATE,
    pub szInfo: [u16; 256],
    pub Anonymous: NOTIFYICONDATAW_0,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: NOTIFY_ICON_INFOTIP_FLAGS,
    pub guidItem: crate::core::GUID,
    pub hBalloonIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for NOTIFYICONDATAW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub struct NOTIFYICONDATAW {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uID: u32,
    pub uFlags: NOTIFY_ICON_DATA_FLAGS,
    pub uCallbackMessage: u32,
    pub hIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
    pub szTip: [u16; 128],
    pub dwState: NOTIFY_ICON_STATE,
    pub dwStateMask: NOTIFY_ICON_STATE,
    pub szInfo: [u16; 256],
    pub Anonymous: NOTIFYICONDATAW_0,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: NOTIFY_ICON_INFOTIP_FLAGS,
    pub guidItem: crate::core::GUID,
    pub hBalloonIcon: crate::Win32::UI::WindowsAndMessaging::HICON,
}

#[cfg(target_arch = "x86")]
impl Default for NOTIFYICONDATAW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub union NOTIFYICONDATAW_0 {
    pub uTimeout: u32,
    pub uVersion: u32,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for NOTIFYICONDATAW_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub union NOTIFYICONDATAW_0 {
    pub uTimeout: u32,
    pub uVersion: u32,
}

#[cfg(target_arch = "x86")]
impl Default for NOTIFYICONDATAW_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub struct NOTIFYICONIDENTIFIER {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uID: u32,
    pub guidItem: crate::core::GUID,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for NOTIFYICONIDENTIFIER {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub struct NOTIFYICONIDENTIFIER {
    pub cbSize: u32,
    pub hWnd: crate::Win32::Foundation::HWND,
    pub uID: u32,
    pub guidItem: crate::core::GUID,
}

#[cfg(target_arch = "x86")]
impl Default for NOTIFYICONIDENTIFIER {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SHDRAGIMAGE {
    pub sizeDragImage: crate::Win32::Foundation::SIZE,
    pub ptOffset: crate::Win32::Foundation::POINT,
    pub hbmpDragImage: crate::Win32::Graphics::Gdi::HBITMAP,
    pub crColorKey: crate::Win32::Foundation::COLORREF,
}

impl Default for SHDRAGIMAGE {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub struct SHELLEXECUTEINFOW {
    pub cbSize: u32,
    pub fMask: u32,
    pub hwnd: crate::Win32::Foundation::HWND,
    pub lpVerb: crate::core::PCWSTR,
    pub lpFile: crate::core::PCWSTR,
    pub lpParameters: crate::core::PCWSTR,
    pub lpDirectory: crate::core::PCWSTR,
    pub nShow: i32,
    pub hInstApp: crate::Win32::Foundation::HINSTANCE,
    pub lpIDList: *mut ::core::ffi::c_void,
    pub lpClass: crate::core::PCWSTR,
    pub hkeyClass: crate::Win32::System::Registry::HKEY,
    pub dwHotKey: u32,
    pub Anonymous: SHELLEXECUTEINFOW_0,
    pub hProcess: crate::Win32::Foundation::HANDLE,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for SHELLEXECUTEINFOW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub struct SHELLEXECUTEINFOW {
    pub cbSize: u32,
    pub fMask: u32,
    pub hwnd: crate::Win32::Foundation::HWND,
    pub lpVerb: crate::core::PCWSTR,
    pub lpFile: crate::core::PCWSTR,
    pub lpParameters: crate::core::PCWSTR,
    pub lpDirectory: crate::core::PCWSTR,
    pub nShow: i32,
    pub hInstApp: crate::Win32::Foundation::HINSTANCE,
    pub lpIDList: *mut ::core::ffi::c_void,
    pub lpClass: crate::core::PCWSTR,
    pub hkeyClass: crate::Win32::System::Registry::HKEY,
    pub dwHotKey: u32,
    pub Anonymous: SHELLEXECUTEINFOW_0,
    pub hProcess: crate::Win32::Foundation::HANDLE,
}

#[cfg(target_arch = "x86")]
impl Default for SHELLEXECUTEINFOW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
pub union SHELLEXECUTEINFOW_0 {
    pub hIcon: crate::Win32::Foundation::HANDLE,
    pub hMonitor: crate::Win32::Foundation::HANDLE,
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm64ec", target_arch = "x86_64"))]
impl Default for SHELLEXECUTEINFOW_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86")]
pub union SHELLEXECUTEINFOW_0 {
    pub hIcon: crate::Win32::Foundation::HANDLE,
    pub hMonitor: crate::Win32::Foundation::HANDLE,
}

#[cfg(target_arch = "x86")]
impl Default for SHELLEXECUTEINFOW_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
