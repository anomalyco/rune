//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("api-ms-win-core-handle-l1-1-0.dll" "system" {
    pub fn CompareObjectHandles(hfirstobjecthandle: HANDLE, hsecondobjecthandle: HANDLE) -> crate::core::BOOL;
});

crate::link::link!("kernel32.dll" "system" {
    pub fn CloseHandle(hobject: HANDLE) -> crate::core::BOOL;
    pub fn DuplicateHandle(hsourceprocesshandle: HANDLE, hsourcehandle: HANDLE, htargetprocesshandle: HANDLE, lptargethandle: *mut HANDLE, dwdesiredaccess: u32, binherithandle: crate::core::BOOL, dwoptions: DUPLICATE_HANDLE_OPTIONS) -> crate::core::BOOL;
    pub fn FreeLibrary(hlibmodule: HMODULE) -> crate::core::BOOL;
    pub fn GetLastError() -> WIN32_ERROR;
    pub fn GlobalFree(hmem: HGLOBAL) -> HGLOBAL;
    pub fn LocalFree(hmem: HLOCAL) -> HLOCAL;
    pub fn SetLastError(dwerrcode: WIN32_ERROR);
});

crate::link::link!("oleaut32.dll" "system" {
    pub fn SysAllocStringLen(strin: crate::core::PCWSTR, ui: u32) -> crate::core::BSTR;
    pub fn SysFreeString(bstrstring: crate::core::BSTR);
    pub fn SysStringLen(pbstr: crate::core::BSTR) -> u32;
});

pub type COLORREF = u32;
pub type DUPLICATE_HANDLE_OPTIONS = u32;
pub type FARPROC = Option<unsafe extern "system" fn() -> isize>;
pub type GENERIC_ACCESS_RIGHTS = u32;
pub type HANDLE = *mut ::core::ffi::c_void;
pub type HGLOBAL = *mut ::core::ffi::c_void;
pub type HINSTANCE = *mut ::core::ffi::c_void;
pub type HLOCAL = *mut ::core::ffi::c_void;
pub type HMODULE = *mut ::core::ffi::c_void;
pub type HWND = *mut ::core::ffi::c_void;
pub type LPARAM = isize;
pub type LRESULT = isize;
pub type NTSTATUS = i32;
pub type VARIANT_BOOL = i16;
pub type WAIT_EVENT = u32;
pub type WIN32_ERROR = u32;
pub type WPARAM = usize;

pub const DRAGDROP_S_CANCEL: crate::core::HRESULT = 0x40101_u32 as _;
pub const DRAGDROP_S_DROP: crate::core::HRESULT = 0x40100_u32 as _;
pub const DRAGDROP_S_USEDEFAULTCURSORS: crate::core::HRESULT = 0x40102_u32 as _;
pub const DUPLICATE_SAME_ACCESS: DUPLICATE_HANDLE_OPTIONS = 2u32;
pub const DV_E_DVASPECT: crate::core::HRESULT = 0x8004006B_u32 as _;
pub const DV_E_FORMATETC: crate::core::HRESULT = 0x80040064_u32 as _;
pub const DV_E_LINDEX: crate::core::HRESULT = 0x80040068_u32 as _;
pub const DV_E_TYMED: crate::core::HRESULT = 0x80040069_u32 as _;
pub const E_ACCESSDENIED: crate::core::HRESULT = 0x80070005_u32 as _;
pub const E_FAIL: crate::core::HRESULT = 0x80004005_u32 as _;
pub const E_NOINTERFACE: crate::core::HRESULT = 0x80004002_u32 as _;
pub const ERROR_ACCESS_DENIED: WIN32_ERROR = 5u32;
pub const ERROR_ALREADY_EXISTS: WIN32_ERROR = 183u32;
pub const ERROR_BROKEN_PIPE: WIN32_ERROR = 109u32;
pub const ERROR_CALL_NOT_IMPLEMENTED: WIN32_ERROR = 120u32;
pub const ERROR_CANCELLED: WIN32_ERROR = 1223u32;
pub const ERROR_CLASS_ALREADY_EXISTS: WIN32_ERROR = 1410u32;
pub const ERROR_DIR_NOT_EMPTY: WIN32_ERROR = 145u32;
pub const ERROR_DISK_FULL: WIN32_ERROR = 112u32;
pub const ERROR_ENVVAR_NOT_FOUND: WIN32_ERROR = 203u32;
pub const ERROR_FILE_NOT_FOUND: WIN32_ERROR = 2u32;
pub const ERROR_HOTKEY_ALREADY_REGISTERED: WIN32_ERROR = 1409u32;
pub const ERROR_INSUFFICIENT_BUFFER: WIN32_ERROR = 122u32;
pub const ERROR_INVALID_DATA: WIN32_ERROR = 13u32;
pub const ERROR_INVALID_FUNCTION: WIN32_ERROR = 1u32;
pub const ERROR_INVALID_PARAMETER: WIN32_ERROR = 87u32;
pub const ERROR_IO_PENDING: WIN32_ERROR = 997u32;
pub const ERROR_LOCK_VIOLATION: WIN32_ERROR = 33u32;
pub const ERROR_MORE_DATA: WIN32_ERROR = 234u32;
pub const ERROR_NO_DATA: WIN32_ERROR = 232u32;
pub const ERROR_NO_MORE_FILES: WIN32_ERROR = 18u32;
pub const ERROR_NO_MORE_ITEMS: WIN32_ERROR = 259u32;
pub const ERROR_NOT_FOUND: WIN32_ERROR = 1168u32;
pub const ERROR_NOT_SAME_DEVICE: WIN32_ERROR = 17u32;
pub const ERROR_NOT_SUPPORTED: WIN32_ERROR = 50u32;
pub const ERROR_NOT_SUPPORTED_ON_DAX: WIN32_ERROR = 360u32;
pub const ERROR_OPERATION_ABORTED: WIN32_ERROR = 995u32;
pub const ERROR_PATH_NOT_FOUND: WIN32_ERROR = 3u32;
pub const ERROR_PIPE_BUSY: WIN32_ERROR = 231u32;
pub const ERROR_PIPE_CONNECTED: WIN32_ERROR = 535u32;
pub const ERROR_PIPE_NOT_CONNECTED: WIN32_ERROR = 233u32;
pub const ERROR_RM_DISCONNECTED: WIN32_ERROR = 6819u32;
pub const ERROR_RM_NOT_ACTIVE: WIN32_ERROR = 6801u32;
pub const ERROR_SHARING_VIOLATION: WIN32_ERROR = 32u32;
pub const ERROR_SUCCESS: WIN32_ERROR = 0u32;
pub const ERROR_TRANSACTED_MAPPING_UNSUPPORTED_REMOTE: WIN32_ERROR = 6834u32;
pub const ERROR_TRANSACTIONAL_OPEN_NOT_ALLOWED: WIN32_ERROR = 6832u32;
pub const ERROR_TRANSACTIONMANAGER_NOT_FOUND: WIN32_ERROR = 6718u32;
pub const ERROR_TRANSACTIONMANAGER_NOT_ONLINE: WIN32_ERROR = 6719u32;
pub const ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE: WIN32_ERROR = 6805u32;
pub const ERROR_UNSUPPORTED_TYPE: WIN32_ERROR = 1630u32;
pub const FALSE: crate::core::BOOL = 0i32;
pub const GENERIC_ALL: GENERIC_ACCESS_RIGHTS = 268435456u32;
pub const GENERIC_READ: GENERIC_ACCESS_RIGHTS = 2147483648u32;
pub const GENERIC_WRITE: GENERIC_ACCESS_RIGHTS = 1073741824u32;
pub const INVALID_HANDLE_VALUE: HANDLE = -1i32 as _;
pub const NO_ERROR: WIN32_ERROR = 0u32;
pub const RPC_E_CHANGED_MODE: crate::core::HRESULT = 0x80010106_u32 as _;
pub const S_FALSE: crate::core::HRESULT = 0x1_u32 as _;
pub const S_OK: crate::core::HRESULT = 0x0_u32 as _;
pub const STILL_ACTIVE: NTSTATUS = 0x103_u32 as _;
pub const TRUE: crate::core::BOOL = 1i32;
pub const VARIANT_FALSE: VARIANT_BOOL = 0i16;
pub const VARIANT_TRUE: VARIANT_BOOL = -1i16;
pub const WAIT_FAILED: WAIT_EVENT = 4294967295u32;
pub const WAIT_OBJECT_0: WAIT_EVENT = 0u32;
pub const WAIT_TIMEOUT: WAIT_EVENT = 258u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DECIMAL {
    pub wReserved: u16,
    pub Anonymous1: DECIMAL_0,
    pub Hi32: u32,
    pub Anonymous2: DECIMAL_1,
}

impl Default for DECIMAL {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union DECIMAL_0 {
    pub Anonymous: DECIMAL_0_0,
    pub signscale: u16,
}

impl Default for DECIMAL_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DECIMAL_0_0 {
    pub scale: u8,
    pub sign: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union DECIMAL_1 {
    pub Anonymous: DECIMAL_1_0,
    pub Lo64: u64,
}

impl Default for DECIMAL_1 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DECIMAL_1_0 {
    pub Lo32: u32,
    pub Mid32: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FILETIME {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct LUID {
    pub LowPart: u32,
    pub HighPart: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINTL {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINTS {
    pub x: i16,
    pub y: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PROPERTYKEY {
    pub fmtid: crate::core::GUID,
    pub pid: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SIZE {
    pub cx: i32,
    pub cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}
