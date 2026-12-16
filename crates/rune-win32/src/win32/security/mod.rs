//! Bindings extracted from `windows-sys` 0.61.2.

#[path = "credentials.rs"]
pub mod Credentials;
#[path = "cryptography/mod.rs"]
pub mod Cryptography;
#[path = "win_trust.rs"]
pub mod WinTrust;

crate::link::link!("advapi32.dll" "system" {
    pub fn AddAccessAllowedAce(pacl: *mut ACL, dwacerevision: ACE_REVISION, accessmask: u32, psid: PSID) -> crate::core::BOOL;
    pub fn EqualSid(psid1: PSID, psid2: PSID) -> crate::core::BOOL;
    pub fn GetAce(pacl: *const ACL, dwaceindex: u32, pace: *mut *mut ::core::ffi::c_void) -> crate::core::BOOL;
    pub fn GetAclInformation(pacl: *const ACL, paclinformation: *mut ::core::ffi::c_void, naclinformationlength: u32, dwaclinformationclass: ACL_INFORMATION_CLASS) -> crate::core::BOOL;
    pub fn GetKernelObjectSecurity(handle: crate::Win32::Foundation::HANDLE, requestedinformation: u32, psecuritydescriptor: PSECURITY_DESCRIPTOR, nlength: u32, lpnlengthneeded: *mut u32) -> crate::core::BOOL;
    pub fn GetLengthSid(psid: PSID) -> u32;
    pub fn GetSecurityDescriptorDacl(psecuritydescriptor: PSECURITY_DESCRIPTOR, lpbdaclpresent: *mut crate::core::BOOL, pdacl: *mut *mut ACL, lpbdacldefaulted: *mut crate::core::BOOL) -> crate::core::BOOL;
    pub fn GetTokenInformation(tokenhandle: crate::Win32::Foundation::HANDLE, tokeninformationclass: TOKEN_INFORMATION_CLASS, tokeninformation: *mut ::core::ffi::c_void, tokeninformationlength: u32, returnlength: *mut u32) -> crate::core::BOOL;
    pub fn InitializeAcl(pacl: *mut ACL, nacllength: u32, dwaclrevision: ACE_REVISION) -> crate::core::BOOL;
    pub fn InitializeSecurityDescriptor(psecuritydescriptor: PSECURITY_DESCRIPTOR, dwrevision: u32) -> crate::core::BOOL;
    pub fn IsValidAcl(pacl: *const ACL) -> crate::core::BOOL;
    pub fn IsValidSecurityDescriptor(psecuritydescriptor: PSECURITY_DESCRIPTOR) -> crate::core::BOOL;
    pub fn SetSecurityDescriptorControl(psecuritydescriptor: PSECURITY_DESCRIPTOR, controlbitsofinterest: SECURITY_DESCRIPTOR_CONTROL, controlbitstoset: SECURITY_DESCRIPTOR_CONTROL) -> crate::core::BOOL;
    pub fn SetSecurityDescriptorDacl(psecuritydescriptor: PSECURITY_DESCRIPTOR, bdaclpresent: crate::core::BOOL, pdacl: *const ACL, bdacldefaulted: crate::core::BOOL) -> crate::core::BOOL;
    pub fn SetSecurityDescriptorOwner(psecuritydescriptor: PSECURITY_DESCRIPTOR, powner: PSID, bownerdefaulted: crate::core::BOOL) -> crate::core::BOOL;
});

pub type ACE_REVISION = u32;
pub type ACL_INFORMATION_CLASS = i32;
pub type OBJECT_SECURITY_INFORMATION = u32;
pub type PSECURITY_DESCRIPTOR = *mut ::core::ffi::c_void;
pub type PSID = *mut ::core::ffi::c_void;
pub type SECURITY_DESCRIPTOR_CONTROL = u16;
pub type TOKEN_ACCESS_MASK = u32;
pub type TOKEN_INFORMATION_CLASS = i32;

pub const ACL_REVISION: ACE_REVISION = 2u32;
pub const AclSizeInformation: ACL_INFORMATION_CLASS = 2i32;
pub const DACL_SECURITY_INFORMATION: OBJECT_SECURITY_INFORMATION = 4u32;
pub const SE_DACL_PROTECTED: SECURITY_DESCRIPTOR_CONTROL = 4096u16;
pub const TOKEN_QUERY: TOKEN_ACCESS_MASK = 8u32;
pub const TokenUser: TOKEN_INFORMATION_CLASS = 1i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ACCESS_ALLOWED_ACE {
    pub Header: ACE_HEADER,
    pub Mask: u32,
    pub SidStart: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ACE_HEADER {
    pub AceType: u8,
    pub AceFlags: u8,
    pub AceSize: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ACL {
    pub AclRevision: u8,
    pub Sbz1: u8,
    pub AclSize: u16,
    pub AceCount: u16,
    pub Sbz2: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ACL_SIZE_INFORMATION {
    pub AceCount: u32,
    pub AclBytesInUse: u32,
    pub AclBytesFree: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SECURITY_ATTRIBUTES {
    pub nLength: u32,
    pub lpSecurityDescriptor: *mut ::core::ffi::c_void,
    pub bInheritHandle: crate::core::BOOL,
}

impl Default for SECURITY_ATTRIBUTES {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SECURITY_DESCRIPTOR {
    pub Revision: u8,
    pub Sbz1: u8,
    pub Control: SECURITY_DESCRIPTOR_CONTROL,
    pub Owner: PSID,
    pub Group: PSID,
    pub Sacl: *mut ACL,
    pub Dacl: *mut ACL,
}

impl Default for SECURITY_DESCRIPTOR {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SID_AND_ATTRIBUTES {
    pub Sid: PSID,
    pub Attributes: u32,
}

impl Default for SID_AND_ATTRIBUTES {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TOKEN_USER {
    pub User: SID_AND_ATTRIBUTES,
}
