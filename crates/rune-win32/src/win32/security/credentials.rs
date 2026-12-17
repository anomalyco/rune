//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("advapi32.dll" "system" {
    pub fn CredDeleteW(targetname: crate::core::PCWSTR, r#type: CRED_TYPE, flags: u32) -> crate::core::BOOL;
    pub fn CredFree(buffer: *const ::core::ffi::c_void);
    pub fn CredReadW(targetname: crate::core::PCWSTR, r#type: CRED_TYPE, flags: u32, credential: *mut *mut CREDENTIALW) -> crate::core::BOOL;
    pub fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> crate::core::BOOL;
});

pub type CRED_FLAGS = u32;
pub type CRED_PERSIST = u32;
pub type CRED_TYPE = u32;

pub const CRED_MAX_CREDENTIAL_BLOB_SIZE: u32 = 2560u32;
pub const CRED_MAX_GENERIC_TARGET_NAME_LENGTH: u32 = 32767u32;
pub const CRED_MAX_USERNAME_LENGTH: u32 = 513u32;
pub const CRED_PERSIST_LOCAL_MACHINE: CRED_PERSIST = 2u32;
pub const CRED_TYPE_GENERIC: CRED_TYPE = 1u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CREDENTIAL_ATTRIBUTEW {
    pub Keyword: crate::core::PWSTR,
    pub Flags: u32,
    pub ValueSize: u32,
    pub Value: *mut u8,
}

impl Default for CREDENTIAL_ATTRIBUTEW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CREDENTIALW {
    pub Flags: CRED_FLAGS,
    pub Type: CRED_TYPE,
    pub TargetName: crate::core::PWSTR,
    pub Comment: crate::core::PWSTR,
    pub LastWritten: crate::Win32::Foundation::FILETIME,
    pub CredentialBlobSize: u32,
    pub CredentialBlob: *mut u8,
    pub Persist: CRED_PERSIST,
    pub AttributeCount: u32,
    pub Attributes: *mut CREDENTIAL_ATTRIBUTEW,
    pub TargetAlias: crate::core::PWSTR,
    pub UserName: crate::core::PWSTR,
}

impl Default for CREDENTIALW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
