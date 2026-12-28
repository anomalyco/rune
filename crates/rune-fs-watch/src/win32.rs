//! Windows overlapped `ReadDirectoryChangesW` watcher.
//!
//! Uses `rune-win32` for file, event, wait, and overlapped-I/O helpers, declaring only the single
//! `ReadDirectoryChangesW` import (not yet present in `rune-win32`) via `raw-dylib`.
//!
//! On shutdown or unwatch, the manual-reset stop event wakes `WaitForMultipleObjects`, and the
//! worker thread always calls `CancelIoEx` followed by `GetOverlappedResult(..., TRUE)` before
//! freeing the heap-allocated `OVERLAPPED` struct and 64 KiB `DWORD`-aligned buffer so the kernel
//! can never write into freed memory.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, FALSE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0,
};
use rune_win32::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use rune_win32::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use rune_win32::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use rune_win32::core::BOOL;

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::{EventCallback, normalize_path};

/// Number of `u32` words in the `DWORD`-aligned notification buffer (64 KiB, within the SMB cap).
const BUF_WORDS: usize = 16 * 1024;
/// Byte length of the notification buffer (65,536 bytes).
const BUF_BYTES: usize = BUF_WORDS * std::mem::size_of::<u32>();

const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 1;
const FILE_NOTIFY_CHANGE_DIR_NAME: u32 = 2;
const FILE_NOTIFY_CHANGE_ATTRIBUTES: u32 = 4;
const FILE_NOTIFY_CHANGE_SIZE: u32 = 8;
const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 16;
const FILE_NOTIFY_CHANGE_CREATION: u32 = 64;

const NOTIFY_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_ATTRIBUTES
    | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_LAST_WRITE
    | FILE_NOTIFY_CHANGE_CREATION;
const FILE_ACTION_ADDED: u32 = 1;
const FILE_ACTION_REMOVED: u32 = 2;
const FILE_ACTION_MODIFIED: u32 = 3;
const FILE_ACTION_RENAMED_OLD_NAME: u32 = 4;
const FILE_ACTION_RENAMED_NEW_NAME: u32 = 5;
const ERROR_NOTIFY_ENUM_DIR: u32 = 1022;
const FILE_NOTIFY_HEADER_BYTES: usize = 12;
const WAIT_OBJECT_IO: u32 = WAIT_OBJECT_0 + 1;

type OverlappedCompletionRoutine =
    Option<unsafe extern "system" fn(u32, u32, *mut OVERLAPPED)>;

#[cfg_attr(
    target_arch = "x86",
    link(name = "kernel32.dll", kind = "raw-dylib", modifiers = "+verbatim", import_name_type = "undecorated")
)]
#[cfg_attr(
    not(target_arch = "x86"),
    link(name = "kernel32.dll", kind = "raw-dylib", modifiers = "+verbatim")
)]
// SAFETY: Matches the Win32 `kernel32.dll` `ReadDirectoryChangesW` ABI.
unsafe extern "system" {
    fn ReadDirectoryChangesW(
        directory: HANDLE,
        buffer: *mut c_void,
        buffer_length: u32,
        watch_subtree: BOOL,
        notify_filter: u32,
        bytes_returned: *mut u32,
        overlapped: *mut OVERLAPPED,
        completion_routine: OverlappedCompletionRoutine,
    ) -> BOOL;
}

/// Owned, non-null, non-`INVALID_HANDLE_VALUE` Win32 kernel handle.
struct SafeHandle(HANDLE);

// SAFETY: Win32 directory and event kernel handles are process-global and thread-safe to wait on,
// signal, cancel, and close across threads.
unsafe impl Send for SafeHandle {}
// SAFETY: Shared references only pass the raw handle to thread-safe Win32 event/wait calls.
unsafe impl Sync for SafeHandle {}

impl SafeHandle {
    fn from_raw(handle: HANDLE) -> Result<Self> {
        if handle.is_null() || ptr::eq(handle, INVALID_HANDLE_VALUE) {
            Err(Error::io(io::Error::last_os_error()))
        } else {
            Ok(Self(handle))
        }
    }

    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for SafeHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an exclusively owned valid Win32 handle.
        let rc = unsafe { CloseHandle(self.0) };
        _ = rc;
    }
}

/// Guards the heap-allocated `OVERLAPPED` and `DWORD`-aligned buffer for an async
/// `ReadDirectoryChangesW` request, cancelling and waiting for kernel completion before freeing.
struct InFlight<'a> {
    dir: &'a SafeHandle,
    overlapped: *mut OVERLAPPED,
    buf: *mut [u32],
    pending: bool,
}

impl<'a> InFlight<'a> {
    fn new(dir: &'a SafeHandle) -> Self {
        Self {
            dir,
            overlapped: Box::into_raw(Box::new(OVERLAPPED::default())),
            buf: Box::into_raw(vec![0u32; BUF_WORDS].into_boxed_slice()),
            pending: false,
        }
    }

    fn arm(&mut self, io_event: &SafeHandle, watch_subtree: bool) -> Result<()> {
        debug_assert!(!self.pending);
        // SAFETY: `io_event` is a valid manual-reset event and no I/O is currently in flight.
        let reset_ok = unsafe { ResetEvent(io_event.raw()) };
        if reset_ok == FALSE {
            return Err(Error::io(io::Error::last_os_error()));
        }
        // SAFETY: `self.pending` is false, so `self.overlapped` is exclusively owned here.
        unsafe {
            self.overlapped.write(OVERLAPPED {
                hEvent: io_event.raw(),
                ..OVERLAPPED::default()
            });
        }
        // SAFETY: `self.dir` was opened with `FILE_FLAG_OVERLAPPED`, `self.buf` points to
        // `BUF_BYTES` writable 4-byte-aligned bytes, and `self.overlapped` points to a stable heap
        // allocation that remains untouched until `GetOverlappedResult` finishes (enforced by
        // `self.pending` and `Drop`).
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.dir.raw(),
                self.buf.cast::<c_void>(),
                BUF_BYTES as u32,
                BOOL::from(watch_subtree),
                NOTIFY_FILTER,
                ptr::null_mut(),
                self.overlapped,
                None,
            )
        };
        if ok != FALSE {
            self.pending = true;
            return Ok(());
        }
        // SAFETY: `GetLastError` reads thread-local error state with no pointer arguments.
        let code = unsafe { GetLastError() };
        if code == ERROR_IO_PENDING {
            self.pending = true;
            Ok(())
        } else {
            Err(Error::io(io::Error::from_raw_os_error(code as i32)))
        }
    }

    fn finish_read(&mut self) -> std::result::Result<u32, u32> {
        debug_assert!(self.pending);
        let mut bytes: u32 = 0;
        // SAFETY: `self.pending` is true and `self.dir` / `self.overlapped` are live.
        let ok = unsafe { GetOverlappedResult(self.dir.raw(), self.overlapped, &mut bytes, TRUE) };
        self.pending = false;
        if ok != FALSE {
            Ok(bytes)
        } else {
            // SAFETY: `GetLastError` reads thread-local error state with no pointer arguments.
            let code = unsafe { GetLastError() };
            Err(code)
        }
    }

    fn valid_bytes(&self, len: usize) -> &[u8] {
        debug_assert!(!self.pending);
        let clamped = len.min(BUF_BYTES);
        // SAFETY: `self.pending` is false (no kernel I/O accesses `self.buf`), `self.buf` was
        // zero-initialized and covers `BUF_BYTES` bytes, and `clamped <= BUF_BYTES`.
        unsafe { std::slice::from_raw_parts(self.buf.cast::<u8>().cast_const(), clamped) }
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.pending {
            // SAFETY: `self.dir` and `self.overlapped` outlive `self`; `CancelIoEx` cancels the
            // pending request and `GetOverlappedResult(..., TRUE)` waits until the kernel is done
            // writing into `self.overlapped` and `self.buf` (even if `CancelIoEx` returns
            // `ERROR_NOT_FOUND` because completion raced ahead).
            unsafe {
                let cancelled = CancelIoEx(self.dir.raw(), self.overlapped);
                _ = cancelled;
                let mut bytes: u32 = 0;
                let done =
                    GetOverlappedResult(self.dir.raw(), self.overlapped, &mut bytes, TRUE);
                _ = done;
            }
            self.pending = false;
        }
        // SAFETY: Kernel I/O is guaranteed complete above; pointers were allocated via
        // `Box::into_raw` in `Self::new`.
        unsafe {
            drop(Box::from_raw(self.overlapped));
            drop(Box::from_raw(self.buf));
        }
    }
}

struct RootWatch {
    stop_event: Arc<SafeHandle>,
    thread: Option<JoinHandle<()>>,
}

impl RootWatch {
    fn signal_stop(&self) {
        // SAFETY: `stop_event` is a valid manual-reset Win32 event handle.
        let rc = unsafe { SetEvent(self.stop_event.raw()) };
        _ = rc;
    }

    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl Drop for RootWatch {
    fn drop(&mut self) {
        self.signal_stop();
        self.join();
    }
}

/// Windows watcher managing one overlapped `ReadDirectoryChangesW` worker per registered root
/// (avoiding the 64-handle `WaitForMultipleObjects` ceiling).
pub(crate) struct Win32Watcher {
    watches: HashMap<PathBuf, RootWatch>,
    callback: Arc<Mutex<EventCallback>>,
}

impl Win32Watcher {
    pub(crate) fn new(callback: EventCallback) -> Self {
        Self {
            watches: HashMap::new(),
            callback: Arc::new(Mutex::new(callback)),
        }
    }

    pub(crate) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        let key = normalize_path(path);
        let meta = fs::metadata(&key).map_err(Error::io)?;
        let (watch_dir, watch_subtree, file_filter) = if meta.is_dir() {
            (key.clone(), mode == RecursiveMode::Recursive, None)
        } else {
            let parent = key.parent().ok_or_else(|| invalid_input("cannot watch file without parent directory"))?;
            let watch_parent = if parent.as_os_str().is_empty() { PathBuf::from(".") } else { normalize_path(parent) };
            let name = key.file_name().ok_or_else(|| invalid_input("cannot watch path without file name"))?;
            (watch_parent, false, Some(name.encode_wide().collect()))
        };

        let dir_handle = open_directory_handle(&watch_dir)?;
        let stop_event = Arc::new(create_manual_reset_event()?);
        let io_event = create_manual_reset_event()?;

        let worker_stop = Arc::clone(&stop_event);
        let callback = Arc::clone(&self.callback);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let watched_root = key.clone();

        let thread = thread::Builder::new()
            .name("rune-fs-watch".into())
            .spawn(move || {
                watch_loop(dir_handle, worker_stop, io_event, watch_dir, watched_root, watch_subtree, file_filter, callback, ready_tx);
            })
            .map_err(Error::io)?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                // Replace any previous watch only after the new one is armed.
                let previous = self.watches.insert(key, RootWatch { stop_event, thread: Some(thread) });
                drop(previous);
                Ok(())
            }
            Ok(Err(err)) => {
                thread.join().ok();
                Err(err)
            }
            Err(_) => {
                // SAFETY: `stop_event` is a valid manual-reset Win32 event handle.
                let rc = unsafe { SetEvent(stop_event.raw()) };
                _ = rc;
                thread.join().ok();
                Err(Error::generic("windows watcher thread exited before arming"))
            }
        }
    }

    pub(crate) fn unwatch(&mut self, path: &Path) -> Result<()> {
        let key = normalize_path(path);
        if self.watches.remove(&key).is_some() {
            Ok(())
        } else {
            Err(Error::watch_not_found(path))
        }
    }
}

impl Drop for Win32Watcher {
    fn drop(&mut self) {
        // Signal every worker first so all threads cancel and exit in parallel.
        for root in self.watches.values() {
            root.signal_stop();
        }
        for (_, mut root) in self.watches.drain() {
            root.join();
        }
    }
}

fn open_directory_handle(dir: &Path) -> Result<SafeHandle> {
    let mut wide: Vec<u16> = Vec::new();
    for unit in dir.as_os_str().encode_wide() {
        if unit == 0 {
            return Err(invalid_input("path contains interior NUL code unit"));
        }
        wide.push(unit);
    }
    wide.push(0);

    // SAFETY: `wide` is a NUL-terminated UTF-16 path string; null pointers match optional Win32
    // security attributes and template parameters.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            ptr::null_mut(),
        )
    };
    SafeHandle::from_raw(raw)
}

fn invalid_input(msg: &'static str) -> Error {
    Error::io(io::Error::new(io::ErrorKind::InvalidInput, msg))
}

fn create_manual_reset_event() -> Result<SafeHandle> {
    // SAFETY: Unnamed manual-reset event initialized to non-signaled with default security.
    let raw = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
    SafeHandle::from_raw(raw)
}

fn watch_loop(
    dir: SafeHandle,
    stop_event: Arc<SafeHandle>,
    io_event: SafeHandle,
    base_dir: PathBuf,
    watched_root: PathBuf,
    watch_subtree: bool,
    file_filter: Option<Vec<u16>>,
    callback: Arc<Mutex<EventCallback>>,
    ready_tx: SyncSender<Result<()>>,
) {
    // Declare `in_flight` after `dir` and `io_event` so it drops first and cancels pending I/O
    // before either handle is closed.
    let mut in_flight = InFlight::new(&dir);
    let mut ready_tx = Some(ready_tx);
    let mut events = Vec::new();
    let handles = [stop_event.raw(), io_event.raw()];

    loop {
        if let Err(err) = in_flight.arm(&io_event, watch_subtree) {
            if let Some(tx) = ready_tx.take() {
                tx.send(Err(err)).ok();
                return;
            }
            let raw_err = err.io_error().and_then(io::Error::raw_os_error);
            if raw_err == Some(ERROR_NOTIFY_ENUM_DIR as i32) {
                emit_one(&callback, Ok(WatchEvent::rescan()));
                continue;
            }
            // After the initial arm succeeds, `ERROR_ACCESS_DENIED` reports that the already-open
            // directory handle was deleted (`STATUS_DELETE_PENDING`), even if a replacement was
            // immediately created at the same path.
            if raw_err == Some(ERROR_ACCESS_DENIED as i32) {
                emit_one(&callback, Ok(WatchEvent::new(EventKind::Remove, vec![watched_root])));
                return;
            }
            emit_one(&callback, Err(err));
            return;
        }
        if let Some(tx) = ready_tx.take() {
            tx.send(Ok(())).ok();
        }

        // SAFETY: `handles` contains 2 live event handles owned by this thread or `stop_event`.
        // `stop_event` is at index 0 so it takes priority if both events are signaled at once.
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            return;
        }
        if wait != WAIT_OBJECT_IO {
            emit_one(&callback, Err(Error::io(io::Error::last_os_error())));
            return;
        }

        match in_flight.finish_read() {
            Ok(0) | Err(ERROR_NOTIFY_ENUM_DIR) => emit_one(&callback, Ok(WatchEvent::rescan())),
            Ok(bytes) => {
                let slice = in_flight.valid_bytes(bytes as usize);
                parse_notify_buffer(&base_dir, file_filter.as_deref(), slice, &mut events);
                emit_batch(&callback, &mut events);
            }
            Err(ERROR_OPERATION_ABORTED) => return,
            Err(ERROR_ACCESS_DENIED) => {
                emit_one(&callback, Ok(WatchEvent::new(EventKind::Remove, vec![watched_root])));
                return;
            }
            Err(code) => {
                emit_one(&callback, Err(Error::io(io::Error::from_raw_os_error(code as i32))));
                return;
            }
        }
    }
}

fn emit_one(callback: &Arc<Mutex<EventCallback>>, item: Result<WatchEvent>) {
    let guard = callback.lock();
    if let Ok(mut cb) = guard { cb(item); }
}

fn emit_batch(callback: &Arc<Mutex<EventCallback>>, events: &mut Vec<WatchEvent>) {
    if events.is_empty() { return; }
    let guard = callback.lock();
    if let Ok(mut cb) = guard {
        for event in events.drain(..) { cb(Ok(event)); }
    } else {
        events.clear();
    }
}

fn parse_notify_buffer(
    base_dir: &Path,
    file_filter: Option<&[u16]>,
    data: &[u8],
    events: &mut Vec<WatchEvent>,
) {
    let mut offset = 0usize;
    let mut pending_rename: Option<PathBuf> = None;
    let mut units = Vec::new();

    let mut malformed = false;
    loop {
        let Some(name_start) = offset.checked_add(FILE_NOTIFY_HEADER_BYTES) else {
            malformed = true;
            break;
        };
        if name_start > data.len() {
            malformed = true;
            break;
        }
        let header = &data[offset..name_start];
        let next_offset = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let action = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let name_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        let Some(name_end) = name_start.checked_add(name_len) else {
            malformed = true;
            break;
        };
        if name_len % 2 != 0 || name_end > data.len() {
            malformed = true;
            break;
        }
        let record_len = FILE_NOTIFY_HEADER_BYTES + name_len;
        let next = if next_offset == 0 {
            None
        } else {
            let step = next_offset as usize;
            let Some(candidate) = offset.checked_add(step) else {
                malformed = true;
                break;
            };
            if step < record_len || step % 4 != 0 || candidate > data.len() {
                malformed = true;
                break;
            }
            Some(candidate)
        };

        units.clear();
        for chunk in data[name_start..name_end].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }

        if !units.is_empty() && file_filter.is_none_or(|f| eq_wide_ascii_nocase(&units, f)) {
            push_win32_event(base_dir.join(OsString::from_wide(&units)), action, &mut pending_rename, events);
        } else if let Some(prev) = pending_rename.take() {
            events.push(WatchEvent::new(EventKind::Rename, vec![prev]));
        }

        match next {
            Some(pos) => offset = pos,
            None => break,
        }
    }

    if let Some(prev) = pending_rename {
        events.push(WatchEvent::new(EventKind::Rename, vec![prev]));
    }
    if malformed {
        events.push(WatchEvent::rescan());
    }
}

fn push_win32_event(
    full_path: PathBuf,
    action: u32,
    pending_rename: &mut Option<PathBuf>,
    events: &mut Vec<WatchEvent>,
) {
    if action == FILE_ACTION_RENAMED_OLD_NAME {
        if let Some(prev) = pending_rename.replace(full_path) {
            events.push(WatchEvent::new(EventKind::Rename, vec![prev]));
        }
    } else if action == FILE_ACTION_RENAMED_NEW_NAME {
        let paths = match pending_rename.take() {
            Some(prev) => vec![prev, full_path],
            None => vec![full_path],
        };
        events.push(WatchEvent::new(EventKind::Rename, paths));
    } else {
        if let Some(prev) = pending_rename.take() {
            events.push(WatchEvent::new(EventKind::Rename, vec![prev]));
        }
        let kind = match action {
            FILE_ACTION_ADDED => EventKind::Create,
            FILE_ACTION_REMOVED => EventKind::Remove,
            FILE_ACTION_MODIFIED => EventKind::Modify,
            _ => EventKind::Other,
        };
        events.push(WatchEvent::new(kind, vec![full_path]));
    }
}

#[inline]
fn eq_wide_ascii_nocase(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(&x, &y)| ascii_lower_u16(x) == ascii_lower_u16(y))
}

#[inline]
fn ascii_lower_u16(unit: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit + u16::from(b'a' - b'A')
    } else {
        unit
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn push_record(buf: &mut Vec<u8>, action: u32, name: &str, has_next: bool) {
        let wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
        let name_len = wide.len() * 2;
        let record_len = FILE_NOTIFY_HEADER_BYTES + name_len;
        let aligned_len = record_len.next_multiple_of(4);
        let next_offset = if has_next { aligned_len as u32 } else { 0 };
        buf.extend_from_slice(&next_offset.to_le_bytes());
        buf.extend_from_slice(&action.to_le_bytes());
        buf.extend_from_slice(&(name_len as u32).to_le_bytes());
        for unit in wide {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        if has_next {
            buf.resize(buf.len() + (aligned_len - record_len), 0);
        }
    }

    #[test]
    fn parse_notify_buffer_flushes_pending_rename_on_rejected_records() {
        let base = Path::new(r"C:\watched");

        // A record rejected by `file_filter` must flush a preceding `RENAMED_OLD_NAME` instead
        // of pairing it with a later matching `RENAMED_NEW_NAME`.
        let filter: Vec<u16> = OsStr::new("target.txt").encode_wide().collect();
        let mut filtered_buf = Vec::new();
        push_record(&mut filtered_buf, FILE_ACTION_RENAMED_OLD_NAME, "target.txt", true);
        push_record(&mut filtered_buf, FILE_ACTION_RENAMED_NEW_NAME, "other.txt", true);
        push_record(&mut filtered_buf, FILE_ACTION_RENAMED_NEW_NAME, "target.txt", false);

        let mut events = Vec::new();
        parse_notify_buffer(base, Some(&filter), &filtered_buf, &mut events);
        assert_eq!(
            events,
            vec![
                WatchEvent::new(EventKind::Rename, vec![base.join("target.txt")]),
                WatchEvent::new(EventKind::Rename, vec![base.join("target.txt")]),
            ]
        );

        // An empty-filename record must also flush a preceding `RENAMED_OLD_NAME`.
        let mut empty_buf = Vec::new();
        push_record(&mut empty_buf, FILE_ACTION_RENAMED_OLD_NAME, "a.txt", true);
        push_record(&mut empty_buf, FILE_ACTION_MODIFIED, "", true);
        push_record(&mut empty_buf, FILE_ACTION_RENAMED_NEW_NAME, "b.txt", false);

        events.clear();
        parse_notify_buffer(base, None, &empty_buf, &mut events);
        assert_eq!(
            events,
            vec![
                WatchEvent::new(EventKind::Rename, vec![base.join("a.txt")]),
                WatchEvent::new(EventKind::Rename, vec![base.join("b.txt")]),
            ]
        );
    }
}
