//! Same-user Windows named-pipe transport for `--inspect-socket` (`\\.\pipe\<name>`).
//!
//! Security properties matching Unix owner-only (`0o600`) domain sockets:
//! - Explicit protected DACL (`SE_DACL_PROTECTED`, `bDaclPresent = TRUE`, `bDaclDefaulted = FALSE`)
//!   containing **exactly one** `ACCESS_ALLOWED_ACE` granting `FILE_ALL_ACCESS` strictly to the
//!   current process token's `TokenUser` SID (no Administrators, Users, Authenticated Users, or
//!   Everyone ACEs, and no inherited ACEs).
//! - Explicit owner set to `TokenUser` SID and non-inheritable handle (`bInheritHandle = FALSE`).
//! - `PIPE_REJECT_REMOTE_CLIENTS` set on every pipe instance (blocks SMB/network clients).
//! - `FILE_FLAG_FIRST_PIPE_INSTANCE` set on the initial bind instance so a live pipe cannot be
//!   hijacked or shadowed by a second process.
//! - Overlapped I/O cancelled cleanly on shutdown via a manual-reset Win32 event + `CancelIoEx`.
//! - Integrity-level note: the explicit DACL enforces same-user isolation matching Unix UID-only
//!   `0o600` permissions (so elevated developer terminals and CI runners can still bind without
//!   failing). When running elevated (High integrity), blocking lower-integrity processes under
//!   the **same** user account would additionally require attaching a mandatory-label SACL
//!   (`SYSTEM_MANDATORY_LABEL_ACE` with `SYSTEM_MANDATORY_LABEL_NO_WRITE_UP`); keep
//!   `--inspect-socket` restricted to trusted same-user tooling workflows.

#![allow(unsafe_code)]

use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER,
    ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, IsValidAcl, IsValidSecurityDescriptor, PSID,
    SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};

use super::protocol::{ERR_OVERLOADED, error_response};
use super::transport::{IncomingRequest, serve_client, write_json_line};
use super::{MAX_CLIENTS, normalize_windows_pipe_name};

/// Win32 documented `SECURITY_DESCRIPTOR_REVISION` constant (`1`).
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
/// Pipe read/write kernel buffer size (64 KiB).
const PIPE_BUF_BYTES: u32 = 64 * 1024;
/// Extra temporary pipe instances solely to pre-create the next listener and deliver structured
/// `ERR_OVERLOADED` JSON-RPC replies without hitting a zero-instance gap.
const MAX_PIPE_INSTANCES: u32 = (MAX_CLIENTS as u32) + 4;
/// Per-write deadline matching the Unix client socket's 5-second write timeout.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-read slice timeout so idle / partial-line timeouts are checked promptly.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// Bounded join timeout for the Windows pipe accept thread on shutdown.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel handles (`HANDLE`) returned by `OpenProcessToken`, `CreateEventW`, and
// `CreateNamedPipeW` are safe to transfer across threads and are closed once on `Drop`.
unsafe impl Send for OwnedHandle {}
// SAFETY: Shared Win32 calls on `OwnedHandle` here (`SetEvent`, `WaitFor*`, overlapped I/O with
// distinct per-call `OVERLAPPED` structs) are thread-safe per Win32 documentation.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    fn into_raw(self) -> HANDLE {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: handle is owned exclusively by `self` and closed exactly once here.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct ConnectedPipe(HANDLE);

// SAFETY: Connected overlapped named-pipe handles may move across threads and be shared across
// sequential `PipeReader`/`PipeWriter` wrappers using independent per-call `OVERLAPPED` events.
unsafe impl Send for ConnectedPipe {}
// SAFETY: Overlapped `ReadFile`/`WriteFile` with distinct `OVERLAPPED` structures and `CancelIoEx`
// are thread-safe.
unsafe impl Sync for ConnectedPipe {}

impl Drop for ConnectedPipe {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: closes the server handle once without `DisconnectNamedPipe`, allowing the
            // client to drain already-buffered error/response bytes before observing EOF.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct StopEvent(OwnedHandle);

impl StopEvent {
    fn new_manual() -> Result<Self, String> {
        // SAFETY: creates an unnamed, unsignalled manual-reset event closed by `OwnedHandle::drop`.
        let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if h.is_null() {
            // SAFETY: queries last error on this thread.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "failed to create inspect stop event (Win32 error {err})"
            ));
        }
        Ok(Self(OwnedHandle(h)))
    }

    fn new_auto() -> Result<Self, String> {
        // SAFETY: creates an unnamed, unsignalled auto-reset event closed by `OwnedHandle::drop`.
        let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if h.is_null() {
            // SAFETY: queries last error on this thread.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "failed to create inspect slot event (Win32 error {err})"
            ));
        }
        Ok(Self(OwnedHandle(h)))
    }

    fn raw(&self) -> HANDLE {
        self.0.0
    }

    fn signal(&self) {
        // SAFETY: `self.0.0` is an open Win32 event handle until `Drop`.
        unsafe { SetEvent(self.0.0) };
    }

    fn is_set(&self) -> bool {
        // SAFETY: `self.0.0` is an open Win32 event handle until `Drop`.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }
}

/// Heap-owned current-user token SID and explicit single-ACE DACL buffer.
///
/// Automatically `Send + Sync` (holds only owned heap slices `Box<[u64]>` and `Box<[u32]>`).
/// `SECURITY_DESCRIPTOR` and `SECURITY_ATTRIBUTES` are assembled on the stack inside
/// [`Self::with_security_attributes`] so no self-referential raw pointers cross moves.
struct OwnerOnlySecurity {
    /// 8-byte aligned buffer holding `TOKEN_USER` and its trailing `SID`.
    token_buf: Box<[u64]>,
    /// 4-byte aligned buffer holding the initialized `ACL` with one `ACCESS_ALLOWED_ACE`.
    acl_buf: Box<[u32]>,
}

impl OwnerOnlySecurity {
    fn current_user() -> Result<Self, String> {
        let mut raw_token: HANDLE = std::ptr::null_mut();
        // SAFETY: opens the current process's access token for `TOKEN_QUERY`; closed via `OwnedHandle`.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
            // SAFETY: reads thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            return Err(format!("OpenProcessToken failed (Win32 error {err})"));
        }
        let token = OwnedHandle(raw_token);

        let mut needed = 0u32;
        // SAFETY: queries required byte length for `TokenUser` with a null buffer.
        let probe = unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed)
        };
        if probe == 0 {
            // SAFETY: reads thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            if err != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
                return Err(format!(
                    "GetTokenInformation size query failed (Win32 error {err})"
                ));
            }
        }
        if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(format!(
                "GetTokenInformation returned undersized TokenUser length ({needed})"
            ));
        }
        let words = (needed as usize)
            .div_ceil(std::mem::size_of::<u64>())
            .max(1);
        let mut token_buf = vec![0u64; words].into_boxed_slice();
        let byte_len = token_buf
            .len()
            .checked_mul(std::mem::size_of::<u64>())
            .ok_or_else(|| "TokenUser buffer byte length overflow".to_owned())?;
        let byte_cap = u32::try_from(byte_len)
            .map_err(|_| format!("TokenUser buffer size {byte_len} exceeds u32::MAX"))?;
        // SAFETY: `token_buf` is 8-byte aligned (matching `TOKEN_USER`) and at least `needed` bytes.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                token_buf.as_mut_ptr().cast(),
                byte_cap,
                &mut needed,
            )
        } == 0
        {
            // SAFETY: reads thread-local Win32 error code.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "GetTokenInformation(TokenUser) failed (Win32 error {err})"
            ));
        }
        if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(format!(
                "GetTokenInformation populated undersized TokenUser ({needed} bytes)"
            ));
        }

        // SAFETY: `GetTokenInformation(TokenUser)` populated at least `size_of::<TOKEN_USER>()`
        // bytes at offset 0 of `token_buf`.
        let user_sid: PSID = unsafe { (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        if user_sid.is_null() {
            return Err("process token returned null user SID".into());
        }
        // SAFETY: `user_sid` is a valid SID returned by `GetTokenInformation`.
        let sid_len = unsafe { GetLengthSid(user_sid) } as usize;
        if sid_len == 0 {
            return Err("process token user SID has zero length".into());
        }
        let buf_start = token_buf.as_ptr() as usize;
        let buf_end = buf_start.saturating_add(byte_len);
        let sid_addr = user_sid as usize;
        if sid_addr < buf_start || sid_addr.checked_add(sid_len).is_none_or(|e| e > buf_end) {
            return Err("process token user SID points outside token buffer".into());
        }

        let acl_bytes_raw = std::mem::size_of::<ACL>()
            .saturating_add(std::mem::size_of::<ACCESS_ALLOWED_ACE>())
            .saturating_sub(std::mem::size_of::<u32>())
            .saturating_add(sid_len);
        let acl_bytes = (acl_bytes_raw + 3) & !3;
        if acl_bytes > u16::MAX as usize {
            return Err(format!(
                "computed DACL size {acl_bytes} exceeds Win32 limit"
            ));
        }
        let mut acl_buf = vec![0u32; acl_bytes / 4].into_boxed_slice();
        let acl_ptr = acl_buf.as_mut_ptr().cast::<ACL>();

        // SAFETY: `acl_ptr` is 4-byte aligned, writable for `acl_bytes` bytes, and `user_sid` is
        // verified to reside within `token_buf`.
        unsafe {
            if InitializeAcl(acl_ptr, acl_bytes as u32, ACL_REVISION) == 0 {
                let err = GetLastError();
                return Err(format!("InitializeAcl failed (Win32 error {err})"));
            }
            if AddAccessAllowedAce(acl_ptr, ACL_REVISION, FILE_ALL_ACCESS, user_sid) == 0 {
                let err = GetLastError();
                return Err(format!("AddAccessAllowedAce failed (Win32 error {err})"));
            }
            if IsValidAcl(acl_ptr) == 0 {
                return Err("constructed owner-only DACL failed IsValidAcl".into());
            }
        }

        Ok(Self { token_buf, acl_buf })
    }

    fn user_sid(&self) -> PSID {
        // SAFETY: `token_buf` holds an immutable `TOKEN_USER` populated by `GetTokenInformation`.
        unsafe { (*(self.token_buf.as_ptr() as *const TOKEN_USER)).User.Sid }
    }

    fn with_security_attributes<R>(
        &self,
        f: impl FnOnce(*const SECURITY_ATTRIBUTES) -> R,
    ) -> Result<R, String> {
        let mut sd = SECURITY_DESCRIPTOR::default();
        let sd_ptr: *mut core::ffi::c_void = (&raw mut sd).cast();
        let acl_ptr = self.acl_buf.as_ptr().cast::<ACL>();
        let owner_sid = self.user_sid();

        // SAFETY: `sd` lives for the entire call to `f`, and `acl_ptr` / `owner_sid` point into
        // `self`'s immutable heap allocations which outlive `sd`.
        unsafe {
            if InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) == 0 {
                let err = GetLastError();
                return Err(format!(
                    "InitializeSecurityDescriptor failed (Win32 error {err})"
                ));
            }
            if SetSecurityDescriptorOwner(sd_ptr, owner_sid, 0) == 0 {
                let err = GetLastError();
                return Err(format!(
                    "SetSecurityDescriptorOwner failed (Win32 error {err})"
                ));
            }
            if SetSecurityDescriptorDacl(sd_ptr, 1, acl_ptr, 0) == 0 {
                let err = GetLastError();
                return Err(format!(
                    "SetSecurityDescriptorDacl failed (Win32 error {err})"
                ));
            }
            if SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0 {
                let err = GetLastError();
                return Err(format!(
                    "SetSecurityDescriptorControl failed (Win32 error {err})"
                ));
            }
            if IsValidSecurityDescriptor(sd_ptr) == 0 {
                return Err(
                    "constructed security descriptor failed IsValidSecurityDescriptor".into(),
                );
            }
        }

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd_ptr,
            bInheritHandle: 0,
        };
        Ok(f(&raw const sa))
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn create_pipe_instance(
    wide_name: &[u16],
    sec: &OwnerOnlySecurity,
    first: bool,
) -> Result<OwnedHandle, u32> {
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let handle = sec
        .with_security_attributes(|sa| {
            // SAFETY: `wide_name` is NUL-terminated and `sa` points to a valid stack
            // `SECURITY_ATTRIBUTES` with explicit owner-only DACL for the duration of the call.
            unsafe {
                CreateNamedPipeW(
                    wide_name.as_ptr(),
                    open_mode,
                    pipe_mode,
                    MAX_PIPE_INSTANCES,
                    PIPE_BUF_BYTES,
                    PIPE_BUF_BYTES,
                    0,
                    sa,
                )
            }
        })
        .map_err(|_| ERROR_ACCESS_DENIED)?;
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: reads thread-local Win32 error code.
        Err(unsafe { GetLastError() })
    } else {
        Ok(OwnedHandle(handle))
    }
}

fn overlapped_io(
    handle: HANDLE,
    timeout: Option<Duration>,
    stop: HANDLE,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> Result<u32, u32> {
    // SAFETY: unnamed manual-reset event closed before returning.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        // SAFETY: reads thread-local Win32 error code.
        return Err(unsafe { GetLastError() });
    }
    let _event_guard = OwnedHandle(event);

    // SAFETY: zeroed `OVERLAPPED` with valid `hEvent`; remains on stack until
    // `GetOverlappedResult(..., 1)` completes after either signalling or `CancelIoEx`.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.hEvent = event;

    // SAFETY: `handle` is an open overlapped pipe handle and `ov` outlives the operation.
    unsafe {
        if start(&raw mut ov) == 0 {
            let err = GetLastError();
            if err != ERROR_IO_PENDING {
                return Err(err);
            }
            let wait_ms = match timeout {
                Some(d) => u32::try_from(d.as_millis())
                    .unwrap_or(u32::MAX - 1)
                    .clamp(1, u32::MAX - 1),
                None => INFINITE,
            };
            let handles = [event, stop];
            let waited = WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms);
            if waited != WAIT_OBJECT_0 {
                CancelIoEx(handle, &raw const ov);
                let mut transferred = 0u32;
                let ok = GetOverlappedResult(handle, &raw const ov, &mut transferred, 1) != 0;
                if ok {
                    return Ok(transferred);
                }
                let final_err = GetLastError();
                if waited == WAIT_TIMEOUT && final_err == ERROR_OPERATION_ABORTED {
                    return Err(WAIT_TIMEOUT);
                }
                return Err(final_err);
            }
        }
        let mut transferred = 0u32;
        if GetOverlappedResult(handle, &raw const ov, &mut transferred, 1) != 0 {
            Ok(transferred)
        } else {
            Err(GetLastError())
        }
    }
}

fn win32_to_io_error(code: u32) -> io::Error {
    match code {
        ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED => io::Error::new(
            ErrorKind::BrokenPipe,
            format!("pipe closed (Win32 error {code})"),
        ),
        WAIT_TIMEOUT => io::Error::new(ErrorKind::TimedOut, "pipe operation timed out"),
        ERROR_OPERATION_ABORTED => {
            io::Error::new(ErrorKind::Interrupted, "pipe operation cancelled")
        }
        other => io::Error::from_raw_os_error(other as i32),
    }
}

struct PipeReader {
    pipe: Arc<ConnectedPipe>,
    stop: Arc<StopEvent>,
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.stop.is_set() {
            return Ok(0);
        }
        let want = buf.len().min(u32::MAX as usize) as u32;
        match overlapped_io(self.pipe.0, Some(READ_TIMEOUT), self.stop.raw(), |ov| {
            // SAFETY: `buf` is writable for `want` bytes and stays alive until `overlapped_io` ends.
            unsafe {
                ReadFile(
                    self.pipe.0,
                    buf.as_mut_ptr(),
                    want,
                    std::ptr::null_mut(),
                    ov,
                )
            }
        }) {
            Ok(n) => Ok(n as usize),
            Err(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            Err(_) if self.stop.is_set() => Ok(0),
            Err(code) => Err(win32_to_io_error(code)),
        }
    }
}

struct PipeWriter {
    pipe: Arc<ConnectedPipe>,
    stop: Arc<StopEvent>,
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.stop.is_set() {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "inspector pipe shutting down",
            ));
        }
        let want = buf.len().min(u32::MAX as usize) as u32;
        match overlapped_io(self.pipe.0, Some(WRITE_TIMEOUT), self.stop.raw(), |ov| {
            // SAFETY: `buf` is readable for `want` bytes and stays alive until `overlapped_io` ends.
            unsafe { WriteFile(self.pipe.0, buf.as_ptr(), want, std::ptr::null_mut(), ov) }
        }) {
            Ok(n) => Ok(n as usize),
            Err(code) => Err(win32_to_io_error(code)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ClientSlot {
    active: Arc<AtomicUsize>,
    freed: Arc<StopEvent>,
    idle_disconnect: Arc<AtomicBool>,
}

impl Drop for ClientSlot {
    fn drop(&mut self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle_disconnect.store(true, Ordering::Release);
        }
        self.freed.signal();
    }
}

/// Active Windows named-pipe accept loop guard.
///
/// Mirrors Unix's `UnixGuard`: joins only `listener_thread` on shutdown and does NOT join detached
/// client threads on the UI thread, avoiding deadlock when a client awaits an in-flight reply
/// whose `ReplyHandle` is still parked inside `host.frame_captures` or another queued callback.
pub(super) struct WindowsGuard {
    stopped: Arc<AtomicBool>,
    stop_event: Arc<StopEvent>,
    done: Arc<(Mutex<bool>, Condvar)>,
    listener_thread: Option<JoinHandle<()>>,
}

impl WindowsGuard {
    pub(super) fn shutdown(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.stop_event.signal();
        if let Some(handle) = self.listener_thread.take() {
            let (lock, cvar) = &*self.done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cvar
                .wait_timeout_while(guard, SHUTDOWN_JOIN_TIMEOUT, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            let finished = *guard;
            drop(guard);
            if finished {
                handle.join().ok();
            }
        }
    }
}

impl Drop for WindowsGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LoopDoneGuard {
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for LoopDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.done;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        cvar.notify_all();
    }
}

/// Starts an owner-only Windows named-pipe inspector listener on `path` (`\\.\pipe\<name>`).
pub(super) fn start(
    path: &Path,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    idle_disconnect: Arc<AtomicBool>,
    global_inflight: Arc<AtomicUsize>,
) -> Result<WindowsGuard, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| "--inspect-socket Windows pipe path must be valid UTF-8".to_owned())?;
    let pipe_name = normalize_windows_pipe_name(raw)?;
    let wide_name = wide_nul(&pipe_name);
    let security = Arc::new(OwnerOnlySecurity::current_user()?);
    let first_pipe = create_pipe_instance(&wide_name, &security, true).map_err(|code| {
        if code == ERROR_ACCESS_DENIED {
            format!(
                "--inspect-socket pipe {pipe_name} is already in use or access was denied (Win32 error {code})"
            )
        } else {
            format!("failed to create inspect named pipe {pipe_name} (Win32 error {code})")
        }
    })?;

    let stopped = Arc::new(AtomicBool::new(false));
    let stop_event = Arc::new(StopEvent::new_manual()?);
    let slot_freed = Arc::new(StopEvent::new_auto()?);
    let active_clients = Arc::new(AtomicUsize::new(0));
    let done = Arc::new((Mutex::new(false), Condvar::new()));

    let stopped_bg = Arc::clone(&stopped);
    let stop_bg = Arc::clone(&stop_event);
    let done_bg = Arc::clone(&done);
    let listener_thread = std::thread::Builder::new()
        .name("rune-inspect-pipe-accept".into())
        .spawn(move || {
            accept_loop(
                wide_name,
                security,
                first_pipe,
                stopped_bg,
                stop_bg,
                done_bg,
                slot_freed,
                active_clients,
                idle_disconnect,
                req_tx,
                wake,
                global_inflight,
            );
        })
        .map_err(|err| format!("failed to spawn inspect pipe accept thread: {err}"))?;

    Ok(WindowsGuard {
        stopped,
        stop_event,
        done,
        listener_thread: Some(listener_thread),
    })
}

fn wait_backoff(slot_freed: &StopEvent, stop_event: &StopEvent, ms: u32) {
    let handles = [slot_freed.raw(), stop_event.raw()];
    // SAFETY: both Win32 event handles stay open for the lifetime of `accept_loop`.
    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
}

#[allow(clippy::too_many_arguments)]
fn accept_loop(
    wide_name: Vec<u16>,
    security: Arc<OwnerOnlySecurity>,
    first_pipe: OwnedHandle,
    stopped: Arc<AtomicBool>,
    stop_event: Arc<StopEvent>,
    done: Arc<(Mutex<bool>, Condvar)>,
    slot_freed: Arc<StopEvent>,
    active_clients: Arc<AtomicUsize>,
    idle_disconnect: Arc<AtomicBool>,
    req_tx: mpsc::SyncSender<IncomingRequest>,
    wake: crate::runtime::Waker,
    global_inflight: Arc<AtomicUsize>,
) {
    let _done_guard = LoopDoneGuard { done };
    let mut next_pipe = Some(first_pipe);
    let mut connect_err_backoff_ms = 0u32;
    let is_stopping = || stopped.load(Ordering::Acquire) || stop_event.is_set();

    while !is_stopping() {
        let listening = match next_pipe.take() {
            Some(h) => h,
            None => match create_pipe_instance(&wide_name, &security, false) {
                Ok(h) => h,
                Err(ERROR_PIPE_BUSY) => {
                    wait_backoff(&slot_freed, &stop_event, 50);
                    continue;
                }
                Err(_) => {
                    if is_stopping() {
                        return;
                    }
                    wait_backoff(&slot_freed, &stop_event, 50);
                    continue;
                }
            },
        };

        let connect_res = overlapped_io(listening.0, None, stop_event.raw(), |ov| {
            // SAFETY: `listening.0` is an overlapped server pipe handle; `ov` outlives wait.
            unsafe { ConnectNamedPipe(listening.0, ov) }
        });
        if is_stopping() {
            return;
        }

        // Always pre-create the replacement listening instance BEFORE spawning or dropping
        // `listening` so the kernel named pipe object never drops to zero open server instances
        // (eliminating `ERROR_FILE_NOT_FOUND` races and pipe-name squatting windows).
        next_pipe = create_pipe_instance(&wide_name, &security, false).ok();

        let connected = matches!(
            connect_res,
            Ok(_) | Err(ERROR_PIPE_CONNECTED) | Err(ERROR_NO_DATA)
        );
        if !connected {
            // Transient per-client connect failure (e.g. ERROR_BROKEN_PIPE when a probe disconnected
            // mid-handshake): drop this instance and back off briefly (1..=50 ms) to avoid spinning.
            drop(listening);
            connect_err_backoff_ms = if connect_err_backoff_ms == 0 {
                1
            } else {
                connect_err_backoff_ms.saturating_mul(2).min(50)
            };
            wait_backoff(&slot_freed, &stop_event, connect_err_backoff_ms);
            continue;
        }
        connect_err_backoff_ms = 0;

        let pipe = Arc::new(ConnectedPipe(listening.into_raw()));
        let prev = active_clients.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CLIENTS {
            active_clients.fetch_sub(1, Ordering::AcqRel);
            let mut writer = PipeWriter {
                pipe,
                stop: Arc::clone(&stop_event),
            };
            let err = error_response(
                Value::Null,
                ERR_OVERLOADED,
                format!("too many concurrent inspect clients (limit {MAX_CLIENTS})"),
                None,
            );
            write_json_line(&mut writer, &err).ok();
            slot_freed.signal();
            continue;
        }

        let slot = ClientSlot {
            active: Arc::clone(&active_clients),
            freed: Arc::clone(&slot_freed),
            idle_disconnect: Arc::clone(&idle_disconnect),
        };
        let reader = PipeReader {
            pipe: Arc::clone(&pipe),
            stop: Arc::clone(&stop_event),
        };
        let writer = PipeWriter {
            pipe,
            stop: Arc::clone(&stop_event),
        };
        let tx = req_tx.clone();
        let wake_c = Arc::clone(&wake);
        let stopped_c = Arc::clone(&stopped);
        let inflight_c = Arc::clone(&global_inflight);
        std::thread::Builder::new()
            .name("rune-inspect-pipe-client".into())
            .spawn(move || {
                let _slot = slot;
                serve_client(reader, writer, stopped_c, tx, wake_c, inflight_c);
            })
            .ok();
    }
}

/// Test helper verifying that an open kernel handle carries a present, non-defaulted DACL with
/// exactly one `ACCESS_ALLOWED_ACE` whose SID equals the current process user SID.
#[cfg(test)]
pub(super) fn verify_owner_only_dacl(
    raw_handle: std::os::windows::io::RawHandle,
) -> Result<(u32, bool), u32> {
    use windows_sys::Win32::Security::{
        ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetAclInformation, GetKernelObjectSecurity, GetSecurityDescriptorDacl,
    };

    let sec = OwnerOnlySecurity::current_user().map_err(|_| ERROR_ACCESS_DENIED)?;
    let handle = raw_handle as HANDLE;
    let mut needed = 0u32;
    // SAFETY: queries required buffer size for the kernel object's DACL.
    unsafe {
        GetKernelObjectSecurity(
            handle,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        // SAFETY: reads thread-local Win32 error code.
        return Err(unsafe { GetLastError() });
    }
    let mut sd_buf = vec![0u64; (needed as usize).div_ceil(8)];
    let cap = u32::try_from(sd_buf.len().saturating_mul(8)).unwrap_or(u32::MAX);
    // SAFETY: `sd_buf` is 8-byte aligned and holds at least `needed` bytes.
    unsafe {
        if GetKernelObjectSecurity(
            handle,
            DACL_SECURITY_INFORMATION,
            sd_buf.as_mut_ptr().cast(),
            cap,
            &mut needed,
        ) == 0
        {
            return Err(GetLastError());
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        if GetSecurityDescriptorDacl(
            sd_buf.as_mut_ptr().cast(),
            &raw mut present,
            &raw mut dacl,
            &raw mut defaulted,
        ) == 0
        {
            return Err(GetLastError());
        }
        if present == 0 || defaulted != 0 || dacl.is_null() {
            return Ok((0, false));
        }
        let mut info = ACL_SIZE_INFORMATION::default();
        if GetAclInformation(
            dacl,
            (&raw mut info).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ) == 0
        {
            return Err(GetLastError());
        }
        let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        if info.AceCount != 1 || GetAce(dacl, 0, &raw mut ace_ptr) == 0 {
            return Ok((info.AceCount, false));
        }
        let ace = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
        let ace_sid: PSID = (&raw const (*ace).SidStart).cast_mut().cast();
        let matches = EqualSid(ace_sid, sec.user_sid()) != 0;
        Ok((info.AceCount, matches))
    }
}
