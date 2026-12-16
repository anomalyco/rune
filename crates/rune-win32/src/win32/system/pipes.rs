//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("kernel32.dll" "system" {
    pub fn ConnectNamedPipe(hnamedpipe: crate::Win32::Foundation::HANDLE, lpoverlapped: *mut crate::Win32::System::IO::OVERLAPPED) -> crate::core::BOOL;
    pub fn CreateNamedPipeW(lpname: crate::core::PCWSTR, dwopenmode: crate::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES, dwpipemode: NAMED_PIPE_MODE, nmaxinstances: u32, noutbuffersize: u32, ninbuffersize: u32, ndefaulttimeout: u32, lpsecurityattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES) -> crate::Win32::Foundation::HANDLE;
    pub fn DisconnectNamedPipe(hnamedpipe: crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
    pub fn GetNamedPipeServerProcessId(pipe: crate::Win32::Foundation::HANDLE, serverprocessid: *mut u32) -> crate::core::BOOL;
    pub fn WaitNamedPipeW(lpnamedpipename: crate::core::PCWSTR, ntimeout: u32) -> crate::core::BOOL;
});

pub type NAMED_PIPE_MODE = u32;

pub const PIPE_READMODE_BYTE: NAMED_PIPE_MODE = 0u32;
pub const PIPE_REJECT_REMOTE_CLIENTS: NAMED_PIPE_MODE = 8u32;
pub const PIPE_TYPE_BYTE: NAMED_PIPE_MODE = 0u32;
pub const PIPE_UNLIMITED_INSTANCES: u32 = 255u32;
pub const PIPE_WAIT: NAMED_PIPE_MODE = 0u32;
