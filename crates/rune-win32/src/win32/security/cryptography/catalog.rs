//! Bindings extracted from `windows-sys` 0.61.2.

pub type CRYPTCAT_OPEN_FLAGS = u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CRYPTCATMEMBER {
    pub cbStruct: u32,
    pub pwszReferenceTag: crate::core::PWSTR,
    pub pwszFileName: crate::core::PWSTR,
    pub gSubjectType: crate::core::GUID,
    pub fdwMemberFlags: u32,
    pub pIndirectData: *mut crate::Win32::Security::Cryptography::Sip::SIP_INDIRECT_DATA,
    pub dwCertVersion: u32,
    pub dwReserved: u32,
    pub hReserved: crate::Win32::Foundation::HANDLE,
    pub sEncodedIndirectData: crate::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
    pub sEncodedMemberInfo: crate::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
}

impl Default for CRYPTCATMEMBER {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CRYPTCATSTORE {
    pub cbStruct: u32,
    pub dwPublicVersion: u32,
    pub pwszP7File: crate::core::PWSTR,
    pub hProv: usize,
    pub dwEncodingType: u32,
    pub fdwStoreFlags: CRYPTCAT_OPEN_FLAGS,
    pub hReserved: crate::Win32::Foundation::HANDLE,
    pub hAttrs: crate::Win32::Foundation::HANDLE,
    pub hCryptMsg: *mut ::core::ffi::c_void,
    pub hSorted: crate::Win32::Foundation::HANDLE,
}

impl Default for CRYPTCATSTORE {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MS_ADDINFO_CATALOGMEMBER {
    pub cbStruct: u32,
    pub pStore: *mut CRYPTCATSTORE,
    pub pMember: *mut CRYPTCATMEMBER,
}

impl Default for MS_ADDINFO_CATALOGMEMBER {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
