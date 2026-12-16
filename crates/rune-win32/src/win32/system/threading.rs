//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("advapi32.dll" "system" {
    pub fn OpenProcessToken(processhandle: crate::Win32::Foundation::HANDLE, desiredaccess: crate::Win32::Security::TOKEN_ACCESS_MASK, tokenhandle: *mut crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
});

crate::link::link!("kernel32.dll" "system" {
    pub fn CloseThreadpoolWait(pwa: PTP_WAIT);
    pub fn CreateEventA(lpeventattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, bmanualreset: crate::core::BOOL, binitialstate: crate::core::BOOL, lpname: crate::core::PCSTR) -> crate::Win32::Foundation::HANDLE;
    pub fn CreateEventW(lpeventattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, bmanualreset: crate::core::BOOL, binitialstate: crate::core::BOOL, lpname: crate::core::PCWSTR) -> crate::Win32::Foundation::HANDLE;
    pub fn CreateSemaphoreW(lpsemaphoreattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, linitialcount: i32, lmaximumcount: i32, lpname: crate::core::PCWSTR) -> crate::Win32::Foundation::HANDLE;
    pub fn CreateThreadpoolWait(pfnwa: PTP_WAIT_CALLBACK, pv: *mut ::core::ffi::c_void, pcbe: *const TP_CALLBACK_ENVIRON_V3) -> PTP_WAIT;
    pub fn CreateWaitableTimerExW(lptimerattributes: *const crate::Win32::Security::SECURITY_ATTRIBUTES, lptimername: crate::core::PCWSTR, dwflags: u32, dwdesiredaccess: u32) -> crate::Win32::Foundation::HANDLE;
    pub fn GetCurrentProcess() -> crate::Win32::Foundation::HANDLE;
    pub fn GetCurrentProcessId() -> u32;
    pub fn GetCurrentThread() -> crate::Win32::Foundation::HANDLE;
    pub fn GetCurrentThreadId() -> u32;
    pub fn GetExitCodeProcess(hprocess: crate::Win32::Foundation::HANDLE, lpexitcode: *mut u32) -> crate::core::BOOL;
    pub fn GetProcessAffinityMask(hprocess: crate::Win32::Foundation::HANDLE, lpprocessaffinitymask: *mut usize, lpsystemaffinitymask: *mut usize) -> crate::core::BOOL;
    pub fn GetProcessTimes(hprocess: crate::Win32::Foundation::HANDLE, lpcreationtime: *mut crate::Win32::Foundation::FILETIME, lpexittime: *mut crate::Win32::Foundation::FILETIME, lpkerneltime: *mut crate::Win32::Foundation::FILETIME, lpusertime: *mut crate::Win32::Foundation::FILETIME) -> crate::core::BOOL;
    pub fn GetStartupInfoW(lpstartupinfo: *mut STARTUPINFOW);
    pub fn GetThreadDescription(hthread: crate::Win32::Foundation::HANDLE, ppszthreaddescription: *mut crate::core::PWSTR) -> crate::core::HRESULT;
    pub fn GetThreadPriority(hthread: crate::Win32::Foundation::HANDLE) -> i32;
    pub fn GetThreadTimes(hthread: crate::Win32::Foundation::HANDLE, lpcreationtime: *mut crate::Win32::Foundation::FILETIME, lpexittime: *mut crate::Win32::Foundation::FILETIME, lpkerneltime: *mut crate::Win32::Foundation::FILETIME, lpusertime: *mut crate::Win32::Foundation::FILETIME) -> crate::core::BOOL;
    pub fn OpenEventW(dwdesiredaccess: SYNCHRONIZATION_ACCESS_RIGHTS, binherithandle: crate::core::BOOL, lpname: crate::core::PCWSTR) -> crate::Win32::Foundation::HANDLE;
    pub fn OpenProcess(dwdesiredaccess: PROCESS_ACCESS_RIGHTS, binherithandle: crate::core::BOOL, dwprocessid: u32) -> crate::Win32::Foundation::HANDLE;
    pub fn QueryFullProcessImageNameW(hprocess: crate::Win32::Foundation::HANDLE, dwflags: PROCESS_NAME_FORMAT, lpexename: crate::core::PWSTR, lpdwsize: *mut u32) -> crate::core::BOOL;
    pub fn ReleaseSemaphore(hsemaphore: crate::Win32::Foundation::HANDLE, lreleasecount: i32, lppreviouscount: *mut i32) -> crate::core::BOOL;
    pub fn ResetEvent(hevent: crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
    pub fn SetEvent(hevent: crate::Win32::Foundation::HANDLE) -> crate::core::BOOL;
    pub fn SetThreadDescription(hthread: crate::Win32::Foundation::HANDLE, lpthreaddescription: crate::core::PCWSTR) -> crate::core::HRESULT;
    pub fn SetThreadpoolWait(pwa: PTP_WAIT, h: crate::Win32::Foundation::HANDLE, pfttimeout: *const crate::Win32::Foundation::FILETIME);
    pub fn SetThreadPriority(hthread: crate::Win32::Foundation::HANDLE, npriority: THREAD_PRIORITY) -> crate::core::BOOL;
    pub fn SetWaitableTimer(htimer: crate::Win32::Foundation::HANDLE, lpduetime: *const i64, lperiod: i32, pfncompletionroutine: PTIMERAPCROUTINE, lpargtocompletionroutine: *const ::core::ffi::c_void, fresume: crate::core::BOOL) -> crate::core::BOOL;
    pub fn TerminateProcess(hprocess: crate::Win32::Foundation::HANDLE, uexitcode: u32) -> crate::core::BOOL;
    pub fn WaitForMultipleObjects(ncount: u32, lphandles: *const crate::Win32::Foundation::HANDLE, bwaitall: crate::core::BOOL, dwmilliseconds: u32) -> crate::Win32::Foundation::WAIT_EVENT;
    pub fn WaitForSingleObject(hhandle: crate::Win32::Foundation::HANDLE, dwmilliseconds: u32) -> crate::Win32::Foundation::WAIT_EVENT;
    pub fn WaitForThreadpoolWaitCallbacks(pwa: PTP_WAIT, fcancelpendingcallbacks: crate::core::BOOL);
});

crate::link::link!("user32.dll" "system" {
    pub fn AttachThreadInput(idattach: u32, idattachto: u32, fattach: crate::core::BOOL) -> crate::core::BOOL;
});

pub type PROCESS_ACCESS_RIGHTS = u32;
pub type PROCESS_NAME_FORMAT = u32;
pub type PTIMERAPCROUTINE = Option<unsafe extern "system" fn(lpargtocompletionroutine: *const ::core::ffi::c_void, dwtimerlowvalue: u32, dwtimerhighvalue: u32)>;
pub type PTP_CALLBACK_INSTANCE = isize;
pub type PTP_CLEANUP_GROUP = isize;
pub type PTP_CLEANUP_GROUP_CANCEL_CALLBACK = Option<unsafe extern "system" fn(objectcontext: *mut ::core::ffi::c_void, cleanupcontext: *mut ::core::ffi::c_void)>;
pub type PTP_POOL = isize;
pub type PTP_SIMPLE_CALLBACK = Option<unsafe extern "system" fn(instance: PTP_CALLBACK_INSTANCE, context: *mut ::core::ffi::c_void)>;
pub type PTP_WAIT = isize;
pub type PTP_WAIT_CALLBACK = Option<unsafe extern "system" fn(instance: PTP_CALLBACK_INSTANCE, context: *mut ::core::ffi::c_void, wait: PTP_WAIT, waitresult: u32)>;
pub type STARTUPINFOW_FLAGS = u32;
pub type SYNCHRONIZATION_ACCESS_RIGHTS = u32;
pub type THREAD_ACCESS_RIGHTS = u32;
pub type THREAD_PRIORITY = i32;
pub type TP_CALLBACK_PRIORITY = i32;

pub const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 2u32;
pub const INFINITE: u32 = 4294967295u32;
pub const PROCESS_NAME_WIN32: PROCESS_NAME_FORMAT = 0u32;
pub const PROCESS_QUERY_LIMITED_INFORMATION: PROCESS_ACCESS_RIGHTS = 4096u32;
pub const PROCESS_SYNCHRONIZE: PROCESS_ACCESS_RIGHTS = 1048576u32;
pub const PROCESS_TERMINATE: PROCESS_ACCESS_RIGHTS = 1u32;
pub const STARTF_USESHOWWINDOW: STARTUPINFOW_FLAGS = 1u32;
pub const THREAD_PRIORITY_ABOVE_NORMAL: THREAD_PRIORITY = 1i32;
pub const THREAD_PRIORITY_BELOW_NORMAL: THREAD_PRIORITY = -1i32;
pub const THREAD_PRIORITY_NORMAL: THREAD_PRIORITY = 0i32;
pub const THREAD_QUERY_LIMITED_INFORMATION: THREAD_ACCESS_RIGHTS = 2048u32;
pub const THREAD_SET_INFORMATION: THREAD_ACCESS_RIGHTS = 32u32;
pub const TIMER_ALL_ACCESS: SYNCHRONIZATION_ACCESS_RIGHTS = 2031619u32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct STARTUPINFOW {
    pub cb: u32,
    pub lpReserved: crate::core::PWSTR,
    pub lpDesktop: crate::core::PWSTR,
    pub lpTitle: crate::core::PWSTR,
    pub dwX: u32,
    pub dwY: u32,
    pub dwXSize: u32,
    pub dwYSize: u32,
    pub dwXCountChars: u32,
    pub dwYCountChars: u32,
    pub dwFillAttribute: u32,
    pub dwFlags: STARTUPINFOW_FLAGS,
    pub wShowWindow: u16,
    pub cbReserved2: u16,
    pub lpReserved2: *mut u8,
    pub hStdInput: crate::Win32::Foundation::HANDLE,
    pub hStdOutput: crate::Win32::Foundation::HANDLE,
    pub hStdError: crate::Win32::Foundation::HANDLE,
}

impl Default for STARTUPINFOW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TP_CALLBACK_ENVIRON_V3 {
    pub Version: u32,
    pub Pool: PTP_POOL,
    pub CleanupGroup: PTP_CLEANUP_GROUP,
    pub CleanupGroupCancelCallback: PTP_CLEANUP_GROUP_CANCEL_CALLBACK,
    pub RaceDll: *mut ::core::ffi::c_void,
    pub ActivationContext: isize,
    pub FinalizationCallback: PTP_SIMPLE_CALLBACK,
    pub u: TP_CALLBACK_ENVIRON_V3_0,
    pub CallbackPriority: TP_CALLBACK_PRIORITY,
    pub Size: u32,
}

impl Default for TP_CALLBACK_ENVIRON_V3 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union TP_CALLBACK_ENVIRON_V3_0 {
    pub Flags: u32,
    pub s: TP_CALLBACK_ENVIRON_V3_0_0,
}

impl Default for TP_CALLBACK_ENVIRON_V3_0 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TP_CALLBACK_ENVIRON_V3_0_0 {
    pub _bitfield: u32,
}
