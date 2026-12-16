//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn CreateFileTransactedW(lpfilename: crate::core::PCWSTR, dwdesiredaccess: u32, dwsharemode: FILE_SHARE_MODE, lpsecurityattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, dwcreationdisposition: FILE_CREATION_DISPOSITION, dwflagsandattributes: FILE_FLAGS_AND_ATTRIBUTES, htemplatefile: crate::Win32::Foundation::HANDLE, htransaction: crate::Win32::Foundation::HANDLE, pusminiversion: *const TXFS_MINIVERSION, lpextendedparameter: *const ::core::ffi::c_void) -> crate::Win32::Foundation::HANDLE;
    pub fn CreateFileW(lpfilename: crate::core::PCWSTR, dwdesiredaccess: u32, dwsharemode: FILE_SHARE_MODE, lpsecurityattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, dwcreationdisposition: FILE_CREATION_DISPOSITION, dwflagsandattributes: FILE_FLAGS_AND_ATTRIBUTES, htemplatefile: crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::HANDLE;
    pub fn GetFileInformationByHandle(hfile: crate::Win32::Foundation::HANDLE, lpfileinformation: *mut BY_HANDLE_FILE_INFORMATION) -> crate::core::BOOL;
    pub fn GetFileInformationByHandleEx(hfile: crate::Win32::Foundation::HANDLE, fileinformationclass: FILE_INFO_BY_HANDLE_CLASS, lpfileinformation: *mut ::core::ffi::c_void, dwbuffersize: u32) -> crate::core::BOOL;
    pub fn LockFileEx(hfile: crate::Win32::Foundation::HANDLE, dwflags: LOCK_FILE_FLAGS, dwreserved: u32, nnumberofbytestolocklow: u32, nnumberofbytestolockhigh: u32, lpoverlapped: *mut crate::Win32::System::IO::OVERLAPPED) -> crate::core::BOOL;
    pub fn MoveFileExW(lpexistingfilename: crate::core::PCWSTR, lpnewfilename: crate::core::PCWSTR, dwflags: MOVE_FILE_FLAGS) -> crate::core::BOOL;
    pub fn MoveFileTransactedW(lpexistingfilename: crate::core::PCWSTR, lpnewfilename: crate::core::PCWSTR, lpprogressroutine: LPPROGRESS_ROUTINE, lpdata: *const ::core::ffi::c_void, dwflags: MOVE_FILE_FLAGS, htransaction: crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
    pub fn ReadFile(hfile: crate::Win32::Foundation::HANDLE, lpbuffer: *mut u8, nnumberofbytestoread: u32, lpnumberofbytesread: *mut u32, lpoverlapped: *mut crate::Win32::System::IO::OVERLAPPED) -> crate::core::BOOL;
    pub fn SetFileInformationByHandle(hfile: crate::Win32::Foundation::HANDLE, fileinformationclass: FILE_INFO_BY_HANDLE_CLASS, lpfileinformation: *const ::core::ffi::c_void, dwbuffersize: u32) -> crate::core::BOOL;
    pub fn WriteFile(hfile: crate::Win32::Foundation::HANDLE, lpbuffer: *const u8, nnumberofbytestowrite: u32, lpnumberofbyteswritten: *mut u32, lpoverlapped: *mut crate::Win32::System::IO::OVERLAPPED) -> crate::core::BOOL;
});

crate::link::link!("ktmw32.dll" "system" {
    pub fn CommitTransaction(transactionhandle: crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
    pub fn CreateTransaction(lptransactionattributes: *mut crate::Win32::Security::SECURITY_ATTRIBUTES, uow: *mut crate::core::GUID, createoptions: u32, isolationlevel: u32, isolationflags: u32, timeout: u32, description: crate::core::PCWSTR) -> crate::Win32::Foundation::HANDLE;
});

pub type COPYPROGRESSROUTINE_PROGRESS = u32;
pub type FILE_ACCESS_RIGHTS = u32;
pub type FILE_CREATION_DISPOSITION = u32;
pub type FILE_FLAGS_AND_ATTRIBUTES = u32;
pub type FILE_INFO_BY_HANDLE_CLASS = i32;
pub type FILE_SHARE_MODE = u32;
pub type LOCK_FILE_FLAGS = u32;
pub type LPPROGRESS_ROUTINE = Option<unsafe extern "system" fn(totalfilesize: i64, totalbytestransferred: i64, streamsize: i64, streambytestransferred: i64, dwstreamnumber: u32, dwcallbackreason: LPPROGRESS_ROUTINE_CALLBACK_REASON, hsourcefile: crate::Win32::Foundation::HANDLE, hdestinationfile: crate::Win32::Foundation::HANDLE, lpdata: *const ::core::ffi::c_void) -> COPYPROGRESSROUTINE_PROGRESS>;
pub type LPPROGRESS_ROUTINE_CALLBACK_REASON = u32;
pub type MOVE_FILE_FLAGS = u32;
pub type TXFS_MINIVERSION = u32;

pub const DELETE: FILE_ACCESS_RIGHTS = 65536u32;
pub const FILE_ALL_ACCESS: FILE_ACCESS_RIGHTS = 2032127u32;
pub const FILE_ATTRIBUTE_DIRECTORY: FILE_FLAGS_AND_ATTRIBUTES = 16u32;
pub const FILE_ATTRIBUTE_NORMAL: FILE_FLAGS_AND_ATTRIBUTES = 128u32;
pub const FILE_ATTRIBUTE_READONLY: FILE_FLAGS_AND_ATTRIBUTES = 1u32;
pub const FILE_ATTRIBUTE_REPARSE_POINT: FILE_FLAGS_AND_ATTRIBUTES = 1024u32;
pub const FILE_FLAG_BACKUP_SEMANTICS: FILE_FLAGS_AND_ATTRIBUTES = 33554432u32;
pub const FILE_FLAG_FIRST_PIPE_INSTANCE: FILE_FLAGS_AND_ATTRIBUTES = 524288u32;
pub const FILE_FLAG_OPEN_REPARSE_POINT: FILE_FLAGS_AND_ATTRIBUTES = 2097152u32;
pub const FILE_FLAG_OVERLAPPED: FILE_FLAGS_AND_ATTRIBUTES = 1073741824u32;
pub const FILE_LIST_DIRECTORY: FILE_ACCESS_RIGHTS = 1u32;
pub const FILE_READ_ATTRIBUTES: FILE_ACCESS_RIGHTS = 128u32;
pub const FILE_SHARE_DELETE: FILE_SHARE_MODE = 4u32;
pub const FILE_SHARE_READ: FILE_SHARE_MODE = 1u32;
pub const FILE_SHARE_WRITE: FILE_SHARE_MODE = 2u32;
pub const FILE_WRITE_ATTRIBUTES: FILE_ACCESS_RIGHTS = 256u32;
pub const FileBasicInfo: FILE_INFO_BY_HANDLE_CLASS = 0i32;
pub const FileDispositionInfo: FILE_INFO_BY_HANDLE_CLASS = 4i32;
pub const FileIdBothDirectoryInfo: FILE_INFO_BY_HANDLE_CLASS = 10i32;
pub const FileIdInfo: FILE_INFO_BY_HANDLE_CLASS = 18i32;
pub const LOCKFILE_EXCLUSIVE_LOCK: LOCK_FILE_FLAGS = 2u32;
pub const LOCKFILE_FAIL_IMMEDIATELY: LOCK_FILE_FLAGS = 1u32;
pub const MOVEFILE_REPLACE_EXISTING: MOVE_FILE_FLAGS = 1u32;
pub const OPEN_EXISTING: FILE_CREATION_DISPOSITION = 3u32;
pub const PIPE_ACCESS_DUPLEX: FILE_FLAGS_AND_ATTRIBUTES = 3u32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BY_HANDLE_FILE_INFORMATION {
    pub dwFileAttributes: u32,
    pub ftCreationTime: crate::Win32::Foundation::FILETIME,
    pub ftLastAccessTime: crate::Win32::Foundation::FILETIME,
    pub ftLastWriteTime: crate::Win32::Foundation::FILETIME,
    pub dwVolumeSerialNumber: u32,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub nNumberOfLinks: u32,
    pub nFileIndexHigh: u32,
    pub nFileIndexLow: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FILE_BASIC_INFO {
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub FileAttributes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FILE_DISPOSITION_INFO {
    pub DeleteFile: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FILE_ID_128 {
    pub Identifier: [u8; 16],
}

impl Default for FILE_ID_128 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FILE_ID_BOTH_DIR_INFO {
    pub NextEntryOffset: u32,
    pub FileIndex: u32,
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub EndOfFile: i64,
    pub AllocationSize: i64,
    pub FileAttributes: u32,
    pub FileNameLength: u32,
    pub EaSize: u32,
    pub ShortNameLength: i8,
    pub ShortName: [u16; 12],
    pub FileId: i64,
    pub FileName: [u16; 1],
}

impl Default for FILE_ID_BOTH_DIR_INFO {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FILE_ID_INFO {
    pub VolumeSerialNumber: u64,
    pub FileId: FILE_ID_128,
}
