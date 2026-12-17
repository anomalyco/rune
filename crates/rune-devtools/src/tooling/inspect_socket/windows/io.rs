//! Low-level Win32 handle wrappers, stop events, and cancellable overlapped I/O for
//! `--inspect-socket` named pipes.

#![allow(unsafe_code)]

use std::io::{self, ErrorKind, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use rune_win32::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use rune_win32::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use rune_win32::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

/// Per-write deadline matching the Unix client socket's 5-second write timeout.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-read slice timeout so idle / partial-line timeouts are checked promptly.
const READ_TIMEOUT: Duration = Duration::from_secs(1);

#[doc(hidden)] pub struct OwnedHandle(#[doc(hidden)] pub HANDLE);

// SAFETY: Win32 kernel handles (`HANDLE`) returned by `OpenProcessToken`, `CreateEventW`, and
// `CreateNamedPipeW` are safe to transfer across threads and are closed once on `Drop`.
unsafe impl Send for OwnedHandle {}
// SAFETY: Shared Win32 calls on `OwnedHandle` here (`SetEvent`, `WaitFor*`, overlapped I/O with
// distinct per-call `OVERLAPPED` structs) are thread-safe per Win32 documentation.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    #[doc(hidden)] pub fn into_raw(self) -> HANDLE {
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

#[doc(hidden)] pub struct ConnectedPipe(#[doc(hidden)] pub HANDLE);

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

#[doc(hidden)] pub struct StopEvent(OwnedHandle);

impl StopEvent {
    #[doc(hidden)] pub fn new_manual() -> Result<Self, String> {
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

    #[doc(hidden)] pub fn new_auto() -> Result<Self, String> {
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

    #[doc(hidden)] pub fn raw(&self) -> HANDLE {
        self.0.0
    }

    #[doc(hidden)] pub fn signal(&self) {
        // SAFETY: `self.0.0` is an open Win32 event handle until `Drop`.
        unsafe { SetEvent(self.0.0) };
    }

    #[doc(hidden)] pub fn is_set(&self) -> bool {
        // SAFETY: `self.0.0` is an open Win32 event handle until `Drop`.
        unsafe { WaitForSingleObject(self.0.0, 0) == WAIT_OBJECT_0 }
    }
}

#[doc(hidden)] pub fn wait_backoff(slot_freed: &StopEvent, stop_event: &StopEvent, ms: u32) {
    let handles = [slot_freed.raw(), stop_event.raw()];
    // SAFETY: both Win32 event handles stay open for the lifetime of `accept_loop`.
    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
}

#[doc(hidden)] pub fn overlapped_io(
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

#[cold]
#[inline(never)]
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

#[doc(hidden)] pub struct PipeReader {
    #[doc(hidden)] pub pipe: Arc<ConnectedPipe>,
    #[doc(hidden)] pub stop: Arc<StopEvent>,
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

#[doc(hidden)] pub struct PipeWriter {
    #[doc(hidden)] pub pipe: Arc<ConnectedPipe>,
    #[doc(hidden)] pub stop: Arc<StopEvent>,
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
