//! Windows duplex overlapped named-pipe transport for live update handover.
//!
//! Uses a single-instance, local-only named pipe (`FILE_FLAG_FIRST_PIPE_INSTANCE`,
//! `PIPE_REJECT_REMOTE_CLIENTS`, `nMaxInstances = 1`) opened with `FILE_FLAG_OVERLAPPED` so
//! connect, read, and write calls have strict bounded timeouts and wake immediately if the
//! spawned replacement process exits, without enabling `bInheritHandles` on `CreateProcessW`.

#![allow(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io;
use std::os::windows::io::AsRawHandle as _;
use std::process::Child;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use rune_win32::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use rune_win32::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use rune_win32::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use rune_win32::Win32::System::Threading::{
    CreateEventW, WaitForMultipleObjects, WaitForSingleObject,
};

use super::{
    ENVELOPE_HEADER_LEN, HANDOVER_PIPE_ENV, HandoverEnvelope, INCOMING, INCOMING_STATE,
    INCOMING_WINDOW, PromoteSignal, SIGNAL_ABORT, SIGNAL_MAIN, SIGNAL_PROMOTE,
    SIGNAL_PROMOTED_ACK, SIGNAL_READY, decode_header,
};

const PIPE_PREFIX: &str = r"\\.\pipe\rune-handover-";
const PIPE_NAME_MAX_LEN: usize = 128;
const PIPE_BUF_BYTES: u32 = 64 * 1024;
const PIPE_CREATE_TRIES: u32 = 8;

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);
static CAPTURED_PIPE: Mutex<Option<String>> = Mutex::new(None);
static CONTROL_PIPE: Mutex<Option<HandoverPipe>> = Mutex::new(None);
static FRAME_READY_SENT: AtomicBool = AtomicBool::new(false);

struct OwnedHandle(HANDLE);

// SAFETY: `OwnedHandle` exclusively owns its kernel handle and never aliases it across threads.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is a uniquely owned valid Win32 kernel handle closed once here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn create_manual_event() -> io::Result<OwnedHandle> {
    // SAFETY: creates an unnamed, non-inheritable manual-reset event initialized unsignaled.
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if ev.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(ev))
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns `true` when `name` is a local `\\.\pipe\rune-handover-*` pipe name with only safe
/// ASCII identifier characters (rejecting UNC paths, device paths, and separators).
pub fn is_valid_pipe_name(name: &str) -> bool {
    if name.len() > PIPE_NAME_MAX_LEN {
        return false;
    }
    let Some(suffix) = name.strip_prefix(PIPE_PREFIX) else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn next_nonce(seq: u64) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(seq);
    let nanos = crate::time::system_now()
        .duration_since(crate::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    hasher.write_u64(nanos);
    hasher.finish()
}

/// Listening end of a single-instance Windows handover named pipe.
pub struct HandoverPipeServer {
    name: String,
    pipe: HandoverPipe,
}

impl HandoverPipeServer {
    /// Creates a fresh, single-instance, local-only duplex overlapped named pipe.
    pub fn create() -> io::Result<Self> {
        let pid = std::process::id();
        let mut last_err = None;
        for _ in 0..PIPE_CREATE_TRIES {
            let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
            let nonce = next_nonce(seq);
            let name = format!("{PIPE_PREFIX}{pid}-{seq}-{nonce:016x}");
            let wide = to_wide_nul(&name);
            // SAFETY: `wide` is a valid NUL-terminated UTF-16 local pipe path; `null` security
            // attributes yield the caller's default non-inheritable DACL.
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    PIPE_BUF_BYTES,
                    PIPE_BUF_BYTES,
                    0,
                    std::ptr::null(),
                )
            };
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                let event = create_manual_event()?;
                return Ok(Self {
                    name,
                    pipe: HandoverPipe {
                        handle: OwnedHandle(handle),
                        event,
                    },
                });
            }
            let err = io::Error::last_os_error();
            let code = err.raw_os_error().map(|c| c as u32);
            if matches!(code, Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY)) {
                last_err = Some(err);
                continue;
            }
            return Err(err);
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate handover pipe")
        }))
    }

    /// Full `\\.\pipe\rune-handover-*` name to pass via [`HANDOVER_PIPE_ENV`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Waits for the replacement process to connect within `timeout`, waking early if `child`
    /// exits before connecting.
    pub fn accept(self, child: Option<&Child>, timeout: Duration) -> io::Result<HandoverPipe> {
        let start = crate::time::now();
        let mut ov = OVERLAPPED {
            hEvent: self.pipe.event.0,
            ..OVERLAPPED::default()
        };
        // SAFETY: `self.pipe.handle.0` is an overlapped named pipe server handle and `ov` remains
        // pinned on this stack frame until `ConnectNamedPipe` finishes or is cancelled and drained.
        let ok = unsafe { ConnectNamedPipe(self.pipe.handle.0, &raw mut ov) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error().map(|c| c as u32) {
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_IO_PENDING) => {
                    self.pipe.wait_overlapped(&raw mut ov, child, start, timeout)?;
                }
                _ => return Err(err),
            }
        }
        Ok(self.pipe)
    }
}

/// Connected duplex overlapped Windows named pipe for live update handover.
pub struct HandoverPipe {
    handle: OwnedHandle,
    event: OwnedHandle,
}

impl HandoverPipe {
    /// Connects to an existing local handover pipe created by [`HandoverPipeServer::create`].
    pub fn connect(name: &str) -> io::Result<Self> {
        if !is_valid_pipe_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid handover pipe name",
            ));
        }
        let wide = to_wide_nul(name);
        // SAFETY: `wide` is a validated NUL-terminated local named-pipe path; `null` security
        // attributes keep the handle non-inheritable.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let event = create_manual_event()?;
        Ok(Self {
            handle: OwnedHandle(handle),
            event,
        })
    }

    /// Returns the OS process ID owning the server end of this pipe.
    pub fn server_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: `self.handle.0` is an open named-pipe client handle and `pid` is writable.
        if unsafe { GetNamedPipeServerProcessId(self.handle.0, &raw mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }

    /// Writes `buf` completely within `timeout`, waking early if `child` exits.
    pub fn write_all_timeout(
        &self,
        mut buf: &[u8],
        child: Option<&Child>,
        timeout: Duration,
    ) -> io::Result<()> {
        let start = crate::time::now();
        while !buf.is_empty() {
            let chunk_len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written = 0u32;
            let mut ov = OVERLAPPED {
                hEvent: self.event.0,
                ..OVERLAPPED::default()
            };
            // SAFETY: `self.handle.0` is an open overlapped pipe; `buf` and `ov` stay valid until
            // synchronous completion or `wait_overlapped` drains the operation (including cancel).
            let ok = unsafe {
                WriteFile(
                    self.handle.0,
                    buf.as_ptr(),
                    chunk_len,
                    &raw mut written,
                    &raw mut ov,
                )
            };
            let n = if ok != 0 {
                written
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error().map(|c| c as u32) != Some(ERROR_IO_PENDING) {
                    return Err(err);
                }
                self.wait_overlapped(&raw mut ov, child, start, timeout)?
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "handover pipe write returned 0",
                ));
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }

    /// Reads `buf.len()` bytes completely within `timeout`, waking early if `child` exits.
    pub fn read_exact_timeout(
        &self,
        mut buf: &mut [u8],
        child: Option<&Child>,
        timeout: Duration,
    ) -> io::Result<()> {
        let start = crate::time::now();
        while !buf.is_empty() {
            let chunk_len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut read = 0u32;
            let mut ov = OVERLAPPED {
                hEvent: self.event.0,
                ..OVERLAPPED::default()
            };
            // SAFETY: `self.handle.0` is an open overlapped pipe; `buf` and `ov` stay valid until
            // synchronous completion or `wait_overlapped` drains the operation (including cancel).
            let ok = unsafe {
                ReadFile(
                    self.handle.0,
                    buf.as_mut_ptr(),
                    chunk_len,
                    &raw mut read,
                    &raw mut ov,
                )
            };
            let n = if ok != 0 {
                read
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error().map(|c| c as u32) != Some(ERROR_IO_PENDING) {
                    return Err(err);
                }
                self.wait_overlapped(&raw mut ov, child, start, timeout)?
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "handover pipe closed",
                ));
            }
            buf = &mut buf[n as usize..];
        }
        Ok(())
    }

    /// Reads and validates one `RHO1` envelope, verifying that the pipe server PID matches
    /// `envelope.old_pid`.
    pub fn read_envelope(&self, timeout: Duration) -> Result<HandoverEnvelope, String> {
        let start = crate::time::now();
        let mut header = [0u8; ENVELOPE_HEADER_LEN];
        self.read_exact_timeout(&mut header, None, timeout)
            .map_err(|e| format!("reading handover header failed: {e}"))?;
        let (old_pid, window, state_len) = decode_header(&header)?;
        let server_pid = self
            .server_process_id()
            .map_err(|e| format!("querying handover pipe server pid failed: {e}"))?;
        if server_pid != old_pid {
            return Err(format!(
                "handover pipe server pid {server_pid} does not match envelope pid {old_pid}"
            ));
        }
        let mut state = vec![0u8; state_len];
        if state_len > 0 {
            let rem = timeout.saturating_sub(crate::time::now().saturating_duration_since(start));
            self.read_exact_timeout(&mut state, None, rem)
                .map_err(|e| format!("reading handover state failed: {e}"))?;
        }
        Ok(HandoverEnvelope {
            old_pid,
            window,
            state,
        })
    }

    /// Waits for a pending overlapped operation on `self.handle` to complete, always cancelling
    /// and draining it before returning on timeout, error, or child exit so the caller's stack
    /// `OVERLAPPED` and buffer are never touched by the kernel afterwards.
    fn wait_overlapped(
        &self,
        ov: *mut OVERLAPPED,
        child: Option<&Child>,
        start: crate::time::Instant,
        timeout: Duration,
    ) -> io::Result<u32> {
        let rem = timeout.saturating_sub(crate::time::now().saturating_duration_since(start));
        if rem.is_zero() {
            return self.cancel_and_drain(
                ov,
                io::Error::new(io::ErrorKind::TimedOut, "handover channel timed out"),
            );
        }
        // Cap below `INFINITE` (`u32::MAX`) so a finite timeout never becomes an unbounded wait.
        let timeout_ms = rem
            .as_nanos()
            .div_ceil(1_000_000)
            .clamp(1, (u32::MAX - 1) as u128) as u32;
        let wait_rc = match child {
            Some(proc_handle) => {
                let handles = [self.event.0, proc_handle.as_raw_handle().cast()];
                // SAFETY: both `self.event.0` and `proc_handle`'s handle are live for this call.
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) }
            }
            None => {
                // SAFETY: `self.event.0` is a live event handle owned by `self`.
                unsafe { WaitForSingleObject(self.event.0, timeout_ms) }
            }
        };
        if wait_rc == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            // SAFETY: `self.event.0` is signaled for the pending `ov` on `self.handle.0`.
            if unsafe { GetOverlappedResult(self.handle.0, ov, &raw mut transferred, 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(transferred);
        }
        if child.is_some() && wait_rc == WAIT_OBJECT_0 + 1 {
            return self.cancel_and_drain(
                ov,
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "handover replacement exited before completing handshake",
                ),
            );
        }
        if wait_rc == WAIT_TIMEOUT {
            return self.cancel_and_drain(
                ov,
                io::Error::new(io::ErrorKind::TimedOut, "handover channel timed out"),
            );
        }
        let err = io::Error::last_os_error();
        self.cancel_and_drain(ov, err)
    }

    fn cancel_and_drain(&self, ov: *mut OVERLAPPED, fallback_err: io::Error) -> io::Result<u32> {
        let mut transferred = 0u32;
        // SAFETY: `ov` belongs to an in-flight overlapped call on `self.handle.0`; cancelling and
        // blocking in `GetOverlappedResult(..., 1)` guarantees the kernel releases `ov` and its
        // buffer before we return. If the I/O completed just before cancellation, honor it.
        let completed = unsafe {
            let _ = CancelIoEx(self.handle.0, ov);
            GetOverlappedResult(self.handle.0, ov, &raw mut transferred, 1) != 0
        };
        if completed {
            Ok(transferred)
        } else {
            Err(fallback_err)
        }
    }
}

pub(super) fn capture_startup_pipe() {
    if let Some(name) = crate::env::var_os(HANDOVER_PIPE_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| is_valid_pipe_name(s))
    {
        *CAPTURED_PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
    }
}

pub(super) fn read_captured_pipe() {
    let Some(name) = CAPTURED_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let pipe = match HandoverPipe::connect(&name) {
        Ok(pipe) => pipe,
        Err(err) => {
            eprintln!("rune: could not connect to handover pipe: {err}");
            return;
        }
    };
    let env = match pipe.read_envelope(Duration::from_secs(5)) {
        Ok(env) => env,
        Err(err) => {
            eprintln!("rune: ignoring invalid handover envelope: {err}");
            return;
        }
    };
    if let Err(err) = pipe.write_all_timeout(&[SIGNAL_MAIN], None, Duration::from_secs(2)) {
        eprintln!("rune: could not send handover main signal: {err}");
        return;
    }
    *INCOMING_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some((env.old_pid, env.window));
    *INCOMING_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(env.state);
    *CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe);
    INCOMING.store(true, Ordering::Release);
    crate::marks::mark("update.ready.main");
}

pub(super) fn signal_frame_ready() {
    if !super::is_incoming() || FRAME_READY_SENT.swap(true, Ordering::AcqRel) {
        return;
    }
    let pipe = CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(pipe) = pipe else {
        return;
    };
    let ok = pipe
        .write_all_timeout(&[SIGNAL_READY], None, Duration::from_secs(1))
        .is_ok();
    if ok {
        *CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe);
        crate::marks::mark("update.ready.frame");
    }
}

pub(super) fn wait_for_promote(timeout: Duration) -> PromoteSignal {
    let pipe = CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(pipe) = pipe else {
        return PromoteSignal::Closed;
    };
    let mut byte = [0u8; 1];
    match pipe.read_exact_timeout(&mut byte, None, timeout) {
        Ok(()) if byte[0] == SIGNAL_PROMOTE => {
            *CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe);
            PromoteSignal::Promote
        }
        Ok(()) if byte[0] == SIGNAL_ABORT => PromoteSignal::Abort,
        _ => PromoteSignal::Closed,
    }
}

pub(super) fn send_promoted_ack() {
    let pipe = CONTROL_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(pipe) = pipe {
        pipe.write_all_timeout(&[SIGNAL_PROMOTED_ACK], None, Duration::from_millis(100))
            .ok();
    }
}
