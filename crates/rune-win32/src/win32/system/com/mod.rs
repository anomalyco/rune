//! Bindings extracted from `windows-sys` 0.61.2.

#[path = "structured_storage.rs"]
pub mod StructuredStorage;

crate::link::link!("combase.dll" "system" {
    pub fn CoCreateFreeThreadedMarshaler(punkouter: *mut ::core::ffi::c_void, ppunkmarshal: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn CoIncrementMTAUsage(pcookie: *mut CO_MTA_USAGE_COOKIE) -> crate::core::HRESULT;
    pub fn CoTaskMemAlloc(cb: usize) -> *mut ::core::ffi::c_void;
    pub fn CoTaskMemFree(pv: *const ::core::ffi::c_void);
});

crate::link::link!("ole32.dll" "system" {
    pub fn CLSIDFromString(lpsz: crate::core::PCWSTR, pclsid: *mut crate::core::GUID) -> crate::core::HRESULT;
    pub fn CoCreateInstance(rclsid: *const crate::core::GUID, punkouter: *mut ::core::ffi::c_void, dwclscontext: CLSCTX, riid: *const crate::core::GUID, ppv: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn CoFreeUnusedLibrariesEx(dwunloaddelay: u32, dwreserved: u32);
    pub fn CoGetApartmentType(papttype: *mut APTTYPE, paptqualifier: *mut APTTYPEQUALIFIER) -> crate::core::HRESULT;
    pub fn CoInitializeEx(pvreserved: *const ::core::ffi::c_void, dwcoinit: u32) -> crate::core::HRESULT;
    pub fn CoRegisterClassObject(rclsid: *const crate::core::GUID, punk: *mut ::core::ffi::c_void, dwclscontext: CLSCTX, flags: u32, lpdwregister: *mut u32) -> crate::core::HRESULT;
    pub fn CoUninitialize();
});

pub type ADVANCED_FEATURE_FLAGS = u16;
pub type APTTYPE = i32;
pub type APTTYPEQUALIFIER = i32;
pub type CLSCTX = u32;
pub type CO_MTA_USAGE_COOKIE = *mut ::core::ffi::c_void;
pub type COINIT = i32;
pub type DATADIR = i32;
pub type DVASPECT = u32;
pub type REGCLS = i32;
pub type STGC = i32;
pub type STGM = u32;
pub type STREAM_SEEK = u32;
pub type TYMED = i32;

pub const APTTYPE_MTA: APTTYPE = 1i32;
pub const APTTYPEQUALIFIER_IMPLICIT_MTA: APTTYPEQUALIFIER = 1i32;
pub const CLSCTX_ALL: CLSCTX = 23u32;
pub const CLSCTX_INPROC_HANDLER: CLSCTX = 2u32;
pub const CLSCTX_INPROC_SERVER: CLSCTX = 1u32;
pub const CLSCTX_LOCAL_SERVER: CLSCTX = 4u32;
pub const COINIT_APARTMENTTHREADED: COINIT = 2i32;
pub const COINIT_DISABLE_OLE1DDE: COINIT = 4i32;
pub const COINIT_MULTITHREADED: COINIT = 0i32;
pub const DATADIR_GET: DATADIR = 1i32;
pub const DVASPECT_CONTENT: DVASPECT = 1u32;
pub const REGCLS_MULTIPLEUSE: REGCLS = 1i32;
pub const STGC_DEFAULT: STGC = 0i32;
pub const STGM_FAILIFTHERE: STGM = 0u32;
pub const STGM_READ: STGM = 0u32;
pub const STGM_READWRITE: STGM = 2u32;
pub const STGM_SHARE_DENY_WRITE: STGM = 32u32;
pub const STGM_SHARE_EXCLUSIVE: STGM = 16u32;
pub const TYMED_HGLOBAL: TYMED = 1i32;
pub const TYMED_ISTORAGE: TYMED = 8i32;
pub const TYMED_ISTREAM: TYMED = 4i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BLOB {
    pub cbSize: u32,
    pub pBlobData: *mut u8,
}

impl Default for BLOB {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union CY {
    pub Anonymous: CY_0,
    pub int64: i64,
}

impl Default for CY {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CY_0 {
    pub Lo: u32,
    pub Hi: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DVTARGETDEVICE {
    pub tdSize: u32,
    pub tdDriverNameOffset: u16,
    pub tdDeviceNameOffset: u16,
    pub tdPortNameOffset: u16,
    pub tdExtDevmodeOffset: u16,
    pub tdData: [u8; 1],
}

impl Default for DVTARGETDEVICE {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FORMATETC {
    pub cfFormat: u16,
    pub ptd: *mut DVTARGETDEVICE,
    pub dwAspect: u32,
    pub lindex: i32,
    pub tymed: u32,
}

impl Default for FORMATETC {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SAFEARRAY {
    pub cDims: u16,
    pub fFeatures: ADVANCED_FEATURE_FLAGS,
    pub cbElements: u32,
    pub cLocks: u32,
    pub pvData: *mut ::core::ffi::c_void,
    pub rgsabound: [SAFEARRAYBOUND; 1],
}

impl Default for SAFEARRAY {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SAFEARRAYBOUND {
    pub cElements: u32,
    pub lLbound: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct STATSTG {
    pub pwcsName: crate::core::PWSTR,
    pub r#type: u32,
    pub cbSize: u64,
    pub mtime: crate::Win32::Foundation::FILETIME,
    pub ctime: crate::Win32::Foundation::FILETIME,
    pub atime: crate::Win32::Foundation::FILETIME,
    pub grfMode: STGM,
    pub grfLocksSupported: u32,
    pub clsid: crate::core::GUID,
    pub grfStateBits: u32,
    pub reserved: u32,
}

impl Default for STATSTG {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct STGMEDIUM {
    pub tymed: u32,
    pub u: STGMEDIUM_0,
    pub pUnkForRelease: *mut ::core::ffi::c_void,
}

impl Default for STGMEDIUM {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union STGMEDIUM_0 {
    pub hBitmap: crate::Win32::Graphics::Gdi::HBITMAP,
    pub hMetaFilePict: *mut ::core::ffi::c_void,
    pub hEnhMetaFile: crate::Win32::Graphics::Gdi::HENHMETAFILE,
    pub hGlobal: crate::Win32::Foundation::HGLOBAL,
    pub lpszFileName: crate::core::PWSTR,
    pub pstm: *mut ::core::ffi::c_void,
    pub pstg: *mut ::core::ffi::c_void,
}

impl Default for STGMEDIUM_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
