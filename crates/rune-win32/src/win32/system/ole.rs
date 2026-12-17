//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("ole32.dll" "system" {
    pub fn DoDragDrop(pdataobj: *mut ::core::ffi::c_void, pdropsource: *mut ::core::ffi::c_void, dwokeffects: DROPEFFECT, pdweffect: *mut DROPEFFECT) -> crate::core::HRESULT;
    pub fn OleInitialize(pvreserved: *const ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn OleUninitialize();
    pub fn RegisterDragDrop(hwnd: crate::Win32::Foundation::HWND, pdroptarget: *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn ReleaseStgMedium(param0: *mut crate::Win32::System::Com::STGMEDIUM);
    pub fn RevokeDragDrop(hwnd: crate::Win32::Foundation::HWND) -> crate::core::HRESULT;
});

crate::link::link!("oleaut32.dll" "system" {
    pub fn SafeArrayAccessData(psa: *const crate::Win32::System::Com::SAFEARRAY, ppvdata: *mut *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn SafeArrayCreate(vt: crate::Win32::System::Variant::VARENUM, cdims: u32, rgsabound: *const crate::Win32::System::Com::SAFEARRAYBOUND) -> *mut crate::Win32::System::Com::SAFEARRAY;
    pub fn SafeArrayCreateVector(vt: crate::Win32::System::Variant::VARENUM, llbound: i32, celements: u32) -> *mut crate::Win32::System::Com::SAFEARRAY;
    pub fn SafeArrayDestroy(psa: *const crate::Win32::System::Com::SAFEARRAY) -> crate::core::HRESULT;
    pub fn SafeArrayGetElement(psa: *const crate::Win32::System::Com::SAFEARRAY, rgindices: *const i32, pv: *mut ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn SafeArrayGetLBound(psa: *const crate::Win32::System::Com::SAFEARRAY, ndim: u32, pllbound: *mut i32) -> crate::core::HRESULT;
    pub fn SafeArrayGetUBound(psa: *const crate::Win32::System::Com::SAFEARRAY, ndim: u32, plubound: *mut i32) -> crate::core::HRESULT;
    pub fn SafeArrayGetVartype(psa: *const crate::Win32::System::Com::SAFEARRAY, pvt: *mut crate::Win32::System::Variant::VARENUM) -> crate::core::HRESULT;
    pub fn SafeArrayPutElement(psa: *const crate::Win32::System::Com::SAFEARRAY, rgindices: *const i32, pv: *const ::core::ffi::c_void) -> crate::core::HRESULT;
    pub fn SafeArrayUnaccessData(psa: *const crate::Win32::System::Com::SAFEARRAY) -> crate::core::HRESULT;
});

pub type CLIPBOARD_FORMAT = u16;
pub type DROPEFFECT = u32;

pub const CF_HDROP: CLIPBOARD_FORMAT = 15u16;
pub const CF_UNICODETEXT: CLIPBOARD_FORMAT = 13u16;
pub const DROPEFFECT_COPY: DROPEFFECT = 1u32;
pub const DROPEFFECT_LINK: DROPEFFECT = 4u32;
pub const DROPEFFECT_MOVE: DROPEFFECT = 2u32;
pub const DROPEFFECT_NONE: DROPEFFECT = 0u32;
