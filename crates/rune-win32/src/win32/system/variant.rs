//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("oleaut32.dll" "system" {
    pub fn VariantClear(pvarg: *mut VARIANT) -> crate::core::HRESULT;
    pub fn VariantInit(pvarg: *mut VARIANT);
});

pub type VARENUM = u16;

pub const VT_ARRAY: VARENUM = 8192u16;
pub const VT_BOOL: VARENUM = 11u16;
pub const VT_BSTR: VARENUM = 8u16;
pub const VT_BYREF: VARENUM = 16384u16;
pub const VT_CLSID: VARENUM = 72u16;
pub const VT_EMPTY: VARENUM = 0u16;
pub const VT_I4: VARENUM = 3u16;
pub const VT_I8: VARENUM = 20u16;
pub const VT_LPWSTR: VARENUM = 31u16;
pub const VT_R8: VARENUM = 5u16;
pub const VT_TYPEMASK: VARENUM = 4095u16;
pub const VT_UI4: VARENUM = 19u16;
pub const VT_UI8: VARENUM = 21u16;
pub const VT_UNKNOWN: VARENUM = 13u16;
pub const VT_VECTOR: VARENUM = 4096u16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VARIANT {
    pub Anonymous: VARIANT_0,
}

impl Default for VARIANT {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VARIANT_0 {
    pub Anonymous: VARIANT_0_0,
    pub decVal: crate::Win32::Foundation::DECIMAL,
}

impl Default for VARIANT_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VARIANT_0_0 {
    pub vt: VARENUM,
    pub wReserved1: u16,
    pub wReserved2: u16,
    pub wReserved3: u16,
    pub Anonymous: VARIANT_0_0_0,
}

impl Default for VARIANT_0_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VARIANT_0_0_0 {
    pub llVal: i64,
    pub lVal: i32,
    pub bVal: u8,
    pub iVal: i16,
    pub fltVal: f32,
    pub dblVal: f64,
    pub boolVal: crate::Win32::Foundation::VARIANT_BOOL,
    pub __OBSOLETE__VARIANT_BOOL: crate::Win32::Foundation::VARIANT_BOOL,
    pub scode: i32,
    pub cyVal: crate::Win32::System::Com::CY,
    pub date: f64,
    pub bstrVal: crate::core::BSTR,
    pub punkVal: *mut ::core::ffi::c_void,
    pub pdispVal: *mut ::core::ffi::c_void,
    pub parray: *mut crate::Win32::System::Com::SAFEARRAY,
    pub pbVal: *mut u8,
    pub piVal: *mut i16,
    pub plVal: *mut i32,
    pub pllVal: *mut i64,
    pub pfltVal: *mut f32,
    pub pdblVal: *mut f64,
    pub pboolVal: *mut crate::Win32::Foundation::VARIANT_BOOL,
    pub __OBSOLETE__VARIANT_PBOOL: *mut crate::Win32::Foundation::VARIANT_BOOL,
    pub pscode: *mut i32,
    pub pcyVal: *mut crate::Win32::System::Com::CY,
    pub pdate: *mut f64,
    pub pbstrVal: *mut crate::core::BSTR,
    pub ppunkVal: *mut *mut ::core::ffi::c_void,
    pub ppdispVal: *mut *mut ::core::ffi::c_void,
    pub pparray: *mut *mut crate::Win32::System::Com::SAFEARRAY,
    pub pvarVal: *mut VARIANT,
    pub byref: *mut ::core::ffi::c_void,
    pub cVal: i8,
    pub uiVal: u16,
    pub ulVal: u32,
    pub ullVal: u64,
    pub intVal: i32,
    pub uintVal: u32,
    pub pdecVal: *mut crate::Win32::Foundation::DECIMAL,
    pub pcVal: crate::core::PSTR,
    pub puiVal: *mut u16,
    pub pulVal: *mut u32,
    pub pullVal: *mut u64,
    pub pintVal: *mut i32,
    pub puintVal: *mut u32,
    pub Anonymous: VARIANT_0_0_0_0,
}

impl Default for VARIANT_0_0_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VARIANT_0_0_0_0 {
    pub pvRecord: *mut ::core::ffi::c_void,
    pub pRecInfo: *mut ::core::ffi::c_void,
}

impl Default for VARIANT_0_0_0_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
