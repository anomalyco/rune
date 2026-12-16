//! Bindings extracted from `windows-sys` 0.61.2.

#[repr(C)]
#[derive(Clone, Copy)]
pub struct COMDLG_FILTERSPEC {
    pub pszName: crate::core::PCWSTR,
    pub pszSpec: crate::core::PCWSTR,
}

impl Default for COMDLG_FILTERSPEC {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct ITEMIDLIST {
    pub mkid: SHITEMID,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct SHITEMID {
    pub cb: u16,
    pub abID: [u8; 1],
}

impl Default for SHITEMID {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
