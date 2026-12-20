//! macOS `FSEvents` filesystem watcher (`CoreServices`) scheduled on a dedicated serial
//! `libdispatch` queue (`FSEventStreamSetDispatchQueue`).
//!
//! Each registered root (or parent directory for a single-file watch) owns one `FSEventStream`
//! backed by `kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer |
//! kFSEventStreamCreateFlagWatchRoot`, sharing a single serial dispatch queue with zero polling
//! and zero dedicated idle OS threads.
//!
//! `StreamContext` is reference-counted via `Arc` and paired with `FSEventStreamContext::{retain,
//! release}` so CoreServices can never dereference a freed context pointer. On `unwatch` and
//! `Drop`, streams are deactivated, stopped (`FSEventStreamStop`), invalidated
//! (`FSEventStreamInvalidate`), and released (`FSEventStreamRelease`), followed by a synchronous
//! `dispatch_sync_f` barrier on the serial queue (skipped when already executing on that queue to
//! allow reentrant `unwatch` / replacement / `Drop` without deadlocking) so in-flight callbacks
//! and cancellation handlers complete before returning. Callbacks are taken out of their mutex
//! while running and restored via an RAII guard, so reentrant teardown never deadlocks and a
//! panicking callback cannot unwind across `extern "C"` or poison the mutex.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_void};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::{EventCallback, normalize_path};

#[cfg(test)]
mod tests;

type Boolean = u8;
type CFIndex = isize;
type CFTimeInterval = f64;

/// Coalescing window (seconds) passed alongside `kFSEventStreamCreateFlagNoDefer`: the first event
/// after an idle period is delivered immediately, while sustained bursts coalesce into 5 ms
/// batches.
const EVENT_LATENCY_SECS: CFTimeInterval = 0.005;

const EVENT_ID_SINCE_NOW: u64 = 0xFFFF_FFFF_FFFF_FFFF;

const CREATE_FLAG_NO_DEFER: u32 = 0x0000_0002;
const CREATE_FLAG_WATCH_ROOT: u32 = 0x0000_0004;
const CREATE_FLAG_FILE_EVENTS: u32 = 0x0000_0010;
// Intentionally omit `kFSEventStreamCreateFlagIgnoreSelf` (0x08) so same-process writes are
// observed, matching Linux `inotify`, Windows `ReadDirectoryChangesW`, and `PollWatcher`.
const CREATE_FLAGS: u32 =
    CREATE_FLAG_NO_DEFER | CREATE_FLAG_WATCH_ROOT | CREATE_FLAG_FILE_EVENTS;

const EVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const EVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
const EVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
const EVENT_FLAG_EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const EVENT_FLAG_HISTORY_DONE: u32 = 0x0000_0010;
const EVENT_FLAG_ROOT_CHANGED: u32 = 0x0000_0020;
const EVENT_FLAG_MOUNT: u32 = 0x0000_0040;
const EVENT_FLAG_UNMOUNT: u32 = 0x0000_0080;
const EVENT_FLAG_ITEM_CREATED: u32 = 0x0000_0100;
const EVENT_FLAG_ITEM_REMOVED: u32 = 0x0000_0200;
const EVENT_FLAG_ITEM_INODE_META_MOD: u32 = 0x0000_0400;
const EVENT_FLAG_ITEM_RENAMED: u32 = 0x0000_0800;
const EVENT_FLAG_ITEM_MODIFIED: u32 = 0x0000_1000;
const EVENT_FLAG_ITEM_FINDER_INFO_MOD: u32 = 0x0000_2000;
const EVENT_FLAG_ITEM_CHANGE_OWNER: u32 = 0x0000_4000;
const EVENT_FLAG_ITEM_XATTR_MOD: u32 = 0x0000_8000;
const EVENT_FLAG_ITEM_IS_DIR: u32 = 0x0002_0000;
const EVENT_FLAG_ITEM_CLONED: u32 = 0x0040_0000;

/// Flags that always require a rescan even when `FSEvents` reports `"/"` or an ancestor path.
const ALWAYS_RESCAN_FLAGS: u32 = EVENT_FLAG_USER_DROPPED
    | EVENT_FLAG_KERNEL_DROPPED
    | EVENT_FLAG_ROOT_CHANGED
    | EVENT_FLAG_EVENT_IDS_WRAPPED;

const MODIFY_FLAGS: u32 = EVENT_FLAG_ITEM_MODIFIED
    | EVENT_FLAG_ITEM_INODE_META_MOD
    | EVENT_FLAG_ITEM_FINDER_INFO_MOD
    | EVENT_FLAG_ITEM_CHANGE_OWNER
    | EVENT_FLAG_ITEM_XATTR_MOD
    | EVENT_FLAG_ITEM_CLONED;

type FSEventStreamCallback = unsafe extern "C" fn(
    stream_ref: *const c_void,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    event_ids: *const u64,
);

#[repr(C)]
#[allow(dead_code)]
struct FSEventStreamContext {
    version: CFIndex,
    info: *mut c_void,
    retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<unsafe extern "C" fn(*const c_void)>,
    copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
}

#[link(name = "System", kind = "dylib")]
// SAFETY: Matches the public libdispatch ABI exported by macOS `libSystem`.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_sync_f(
        queue: *mut c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
    fn dispatch_release(object: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
// SAFETY: Matches the public `CoreFoundation` framework ABI on macOS.
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithFileSystemRepresentation(
        alloc: *const c_void,
        buffer: *const c_char,
    ) -> *const c_void;
    fn CFArrayCreate(
        allocator: *const c_void,
        values: *const *const c_void,
        num_values: CFIndex,
        call_backs: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreServices", kind = "framework")]
// SAFETY: Matches the public `CoreServices` (`FSEvents`) framework ABI on macOS.
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: *const c_void,
        since_when: u64,
        latency: CFTimeInterval,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream_ref: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream_ref: *mut c_void) -> Boolean;
    fn FSEventStreamStop(stream_ref: *mut c_void);
    fn FSEventStreamInvalidate(stream_ref: *mut c_void);
    fn FSEventStreamRelease(stream_ref: *mut c_void);
}

/// Owned `+1` CoreFoundation reference released via `CFRelease` on drop.
struct CfRef(NonNull<c_void>);

impl CfRef {
    #[inline]
    fn from_raw(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(Self)
    }

    #[inline]
    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned, non-null CoreFoundation object from a Create-rule call.
        unsafe { CFRelease(self.0.as_ptr().cast_const()) };
    }
}

/// Owned `+1` serial `dispatch_queue_t` released via `dispatch_release` on drop.
struct DispatchQueue(NonNull<c_void>);

// SAFETY: `dispatch_queue_t` is an atomically reference-counted, thread-safe libdispatch handle
// that may be moved across threads, synchronized, and released from any thread.
unsafe impl Send for DispatchQueue {}
// SAFETY: Shared references only inspect the queue address, schedule `FSEventStream`s, or
// submit synchronization barriers to the thread-safe serial libdispatch queue.
unsafe impl Sync for DispatchQueue {}

thread_local! {
    static ACTIVE_QUEUE: Cell<usize> = const { Cell::new(0) };
}

/// Records the serial `dispatch_queue_t` currently executing on this thread and restores the
/// previous address on drop so nested watchers and reentrant teardown never self-deadlock.
struct ActiveQueueGuard(usize);

impl ActiveQueueGuard {
    fn enter(queue: &DispatchQueue) -> Self {
        Self(ACTIVE_QUEUE.with(|cell| cell.replace(queue.addr())))
    }
}

impl Drop for ActiveQueueGuard {
    fn drop(&mut self) {
        ACTIVE_QUEUE.with(|cell| cell.set(self.0));
    }
}

impl DispatchQueue {
    fn new_serial(label: &'static CStr) -> Result<Self> {
        // SAFETY: `label` is a valid NUL-terminated static C string and `NULL` selects
        // `DISPATCH_QUEUE_SERIAL`.
        let raw = unsafe { dispatch_queue_create(label.as_ptr(), ptr::null()) };
        NonNull::new(raw)
            .map(Self)
            .ok_or_else(|| Error::generic("failed to create macOS FSEvents dispatch queue"))
    }

    #[inline]
    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    #[inline]
    fn addr(&self) -> usize {
        self.0.as_ptr().addr()
    }

    #[inline]
    fn is_current(&self) -> bool {
        ACTIVE_QUEUE.with(|cell| cell.get() == self.addr())
    }

    fn barrier(&self) {
        if self.is_current() {
            // Already running on this serial queue: `dispatch_sync_f` would trap/deadlock, and
            // no sibling callback can run concurrently on the same serial queue.
            return;
        }
        // SAFETY: `self.0` is a live serial dispatch queue, `context` is unused, `noop_barrier` is
        // a valid `extern "C"` function, and `is_current()` confirmed we are not on this queue.
        unsafe { dispatch_sync_f(self.0.as_ptr(), ptr::null_mut(), noop_barrier) };
    }
}

impl Drop for DispatchQueue {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` retained `dispatch_queue_t` returned by
        // `dispatch_queue_create`, released once here.
        unsafe { dispatch_release(self.0.as_ptr()) };
    }
}

enum WatchScope {
    Directory {
        logical_dir: PathBuf,
        recursive: bool,
    },
    SingleFile {
        watched_path: PathBuf,
        file_name: OsString,
    },
}

struct WatchFilter {
    canonical_dir: PathBuf,
    scope: WatchScope,
}

struct CallbackSlot {
    cb: Option<EventCallback>,
    dropped: bool,
}

/// Restores a taken callback to [`CallbackSlot`] once invocation finishes, or drops it outside the
/// mutex if [`MacosWatcher`] was dropped while the callback was running.
struct CallbackGuard<'a> {
    slot: &'a Mutex<CallbackSlot>,
    cb: Option<EventCallback>,
}

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        let Some(cb) = self.cb.take() else {
            return;
        };
        let to_drop = {
            let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.dropped {
                Some(cb)
            } else {
                guard.cb = Some(cb);
                None
            }
        };
        if let Some(cb) = to_drop
            && catch_unwind(AssertUnwindSafe(|| drop(cb))).is_err()
        {
            // Never unwind across the `extern "C"` boundary into CoreServices.
        }
    }
}

struct StreamContext {
    active: AtomicBool,
    filter: WatchFilter,
    // Held here (not vice versa — `DispatchQueue` owns no `StreamContext`, so no cycle) so a
    // callback running on the queue keeps the queue alive if `MacosWatcher` drops reentrantly.
    queue: Arc<DispatchQueue>,
    callback: Arc<Mutex<CallbackSlot>>,
}

/// Owned, scheduled, and started `FSEventStreamRef`.
struct StreamHandle {
    stream: NonNull<c_void>,
    ctx: Arc<StreamContext>,
}

// SAFETY: `FSEventStreamRef` is exclusively owned by `StreamHandle` (mutated only under `&mut` on
// `MacosWatcher`) and scheduled on `MacosWatcher`'s serial dispatch queue.
unsafe impl Send for StreamHandle {}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.ctx.active.store(false, Ordering::Release);
        // SAFETY: `self.stream` was created, scheduled on `queue` via
        // `FSEventStreamSetDispatchQueue`, and started via `FSEventStreamStart`. Per `FSEvents.h`,
        // `Invalidate` must be called while still scheduled (without setting the queue to `NULL`
        // first), followed by `Release`. `ctx` is retained by `FSEventStreamContext::{retain,
        // release}` until CoreServices finishes deallocating the stream.
        unsafe {
            FSEventStreamStop(self.stream.as_ptr());
            FSEventStreamInvalidate(self.stream.as_ptr());
            FSEventStreamRelease(self.stream.as_ptr());
        }
    }
}

/// macOS watcher managing one `FSEventStream` per registered root on a shared serial dispatch
/// queue.
pub(crate) struct MacosWatcher {
    watches: HashMap<PathBuf, StreamHandle>,
    queue: Arc<DispatchQueue>,
    callback: Arc<Mutex<CallbackSlot>>,
}

impl MacosWatcher {
    pub(crate) fn new(callback: EventCallback) -> Result<Self> {
        let queue = Arc::new(DispatchQueue::new_serial(c"dev.rune.fs-watch")?);
        Ok(Self {
            watches: HashMap::new(),
            queue,
            callback: Arc::new(Mutex::new(CallbackSlot {
                cb: Some(callback),
                dropped: false,
            })),
        })
    }

    pub(crate) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        let key = normalize_path(path);
        let filter = prepare_watch_filter(&key, mode)?;
        let paths_array = build_paths_array(&filter.canonical_dir)?;

        let ctx = Arc::new(StreamContext {
            active: AtomicBool::new(true),
            filter,
            queue: Arc::clone(&self.queue),
            callback: Arc::clone(&self.callback),
        });
        let info_arc = Arc::into_raw(Arc::clone(&ctx));
        let mut stream_ctx = FSEventStreamContext {
            version: 0,
            info: info_arc.cast_mut().cast::<c_void>(),
            retain: Some(retain_context),
            release: Some(release_context),
            copy_description: None,
        };

        // SAFETY: `NULL` selects `kCFAllocatorDefault`, `stream_callback` matches
        // `FSEventStreamCallback`, `stream_ctx` stays valid across the call (CoreServices copies
        // its fields and invokes `retain_context`), and `paths_array` is a valid non-empty
        // `CFArray` of `CFStringRef`.
        let raw_stream = unsafe {
            FSEventStreamCreate(
                ptr::null(),
                stream_callback,
                &raw mut stream_ctx,
                paths_array.as_ptr(),
                EVENT_ID_SINCE_NOW,
                EVENT_LATENCY_SECS,
                CREATE_FLAGS,
            )
        };
        // SAFETY: `info_arc` was produced by `Arc::into_raw` above; any retain performed by
        // `FSEventStreamCreate` is paired with `release_context`.
        drop(unsafe { Arc::from_raw(info_arc) });
        drop(paths_array);

        let stream = NonNull::new(raw_stream)
            .ok_or_else(|| Error::generic("FSEventStreamCreate returned null"))?;

        // SAFETY: `stream` and `self.queue` are live handles; scheduling precedes `Start` and
        // `Invalidate` per `FSEvents.h`.
        unsafe { FSEventStreamSetDispatchQueue(stream.as_ptr(), self.queue.as_ptr()) };

        // SAFETY: `stream` is valid and scheduled on `self.queue`.
        let started = unsafe { FSEventStreamStart(stream.as_ptr()) };
        if started == 0 {
            ctx.active.store(false, Ordering::Release);
            // SAFETY: `stream` was scheduled above, and `FSEventStreamStart` failed so
            // `FSEventStreamStop` must not be called; `Invalidate` + `Release` clean it up.
            unsafe {
                FSEventStreamInvalidate(stream.as_ptr());
                FSEventStreamRelease(stream.as_ptr());
            }
            self.queue.barrier();
            return Err(Error::generic("FSEventStreamStart failed"));
        }

        // Replace any existing watch only after the new stream is started.
        let handle = StreamHandle { stream, ctx };
        if let Some(previous) = self.watches.insert(key, handle) {
            drop(previous);
            self.queue.barrier();
        }
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, path: &Path) -> Result<()> {
        let key = normalize_path(path);
        let Some(handle) = self.watches.remove(&key) else {
            return Err(Error::watch_not_found(path));
        };
        drop(handle);
        self.queue.barrier();
        Ok(())
    }
}

impl Drop for MacosWatcher {
    fn drop(&mut self) {
        // Mark dropped before tearing down streams so neither queued callbacks nor an in-flight
        // callback (which currently owns the taken `EventCallback`) will invoke or restore it.
        let callback = {
            let mut slot = self.callback.lock().unwrap_or_else(PoisonError::into_inner);
            slot.dropped = true;
            slot.cb.take()
        };
        for handle in self.watches.values() {
            handle.ctx.active.store(false, Ordering::Release);
        }
        self.watches.clear();
        // Always run the barrier (no-op when already on `self.queue`) even if `watches` was
        // emptied by a prior reentrant `unwatch` whose callback frame is still unwinding.
        self.queue.barrier();
        if let Some(cb) = callback
            && catch_unwind(AssertUnwindSafe(|| drop(cb))).is_err()
        {
            // Never unwind out of `Drop`.
        }
    }
}

fn prepare_watch_filter(key: &Path, mode: RecursiveMode) -> Result<WatchFilter> {
    let meta = fs::metadata(key).map_err(Error::io)?;
    if meta.is_dir() {
        let canonical_dir = fs::canonicalize(key).map_err(Error::io)?;
        Ok(WatchFilter {
            canonical_dir,
            scope: WatchScope::Directory {
                logical_dir: key.to_path_buf(),
                recursive: mode == RecursiveMode::Recursive,
            },
        })
    } else {
        let parent = key
            .parent()
            .ok_or_else(|| invalid_input("cannot watch file without parent directory"))?;
        let watch_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let file_name = key
            .file_name()
            .ok_or_else(|| invalid_input("cannot watch path without file name"))?
            .to_os_string();
        let canonical_dir = fs::canonicalize(watch_parent).map_err(Error::io)?;
        Ok(WatchFilter {
            canonical_dir,
            scope: WatchScope::SingleFile {
                watched_path: key.to_path_buf(),
                file_name,
            },
        })
    }
}

fn build_paths_array(canonical_dir: &Path) -> Result<CfRef> {
    let c_path = CString::new(canonical_dir.as_os_str().as_bytes())
        .map_err(|_| invalid_input("path contains interior NUL byte"))?;
    // SAFETY: `NULL` selects `kCFAllocatorDefault`, and `c_path` is a valid NUL-terminated POSIX
    // path string.
    let raw_str =
        unsafe { CFStringCreateWithFileSystemRepresentation(ptr::null(), c_path.as_ptr()) };
    let cf_path = CfRef::from_raw(raw_str)
        .ok_or_else(|| Error::generic("failed to convert watch path to CFString"))?;

    let values = [cf_path.as_ptr()];
    // SAFETY: `values` holds one valid `CFStringRef`, `kCFTypeArrayCallBacks` is exported by
    // `CoreFoundation`, and `NULL` selects `kCFAllocatorDefault`. `CFArrayCreate` retains the
    // element before `cf_path` drops at the end of this function.
    let raw_arr = unsafe {
        CFArrayCreate(
            ptr::null(),
            values.as_ptr(),
            1,
            &raw const kCFTypeArrayCallBacks,
        )
    };
    CfRef::from_raw(raw_arr)
        .ok_or_else(|| Error::generic("failed to allocate CFArray for FSEventStream"))
}

fn invalid_input(msg: &'static str) -> Error {
    Error::io(io::Error::new(io::ErrorKind::InvalidInput, msg))
}

unsafe extern "C" fn noop_barrier(_context: *mut c_void) {}

unsafe extern "C" fn retain_context(info: *const c_void) -> *const c_void {
    if !info.is_null() {
        // SAFETY: `info` originated from `Arc::into_raw` on a live `StreamContext`.
        unsafe { Arc::increment_strong_count(info.cast::<StreamContext>()) };
    }
    info
}

unsafe extern "C" fn release_context(info: *const c_void) {
    if !info.is_null() {
        // SAFETY: Matches a prior `retain_context` call on the same `StreamContext`.
        unsafe { Arc::decrement_strong_count(info.cast::<StreamContext>()) };
    }
}

unsafe extern "C" fn stream_callback(
    _stream_ref: *const c_void,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    _event_ids: *const u64,
) {
    if client_callback_info.is_null()
        || num_events == 0
        || event_paths.is_null()
        || event_flags.is_null()
    {
        return;
    }
    let ctx_ptr = client_callback_info.cast::<StreamContext>().cast_const();
    // SAFETY: `client_callback_info` is retained by `FSEventStreamContext::{retain, release}` for
    // the lifetime of the stream. Taking an owned `Arc` clone keeps `StreamContext` and its
    // `DispatchQueue` alive until this callback returns even if a reentrant `unwatch` or `Drop`
    // releases the `FSEventStream`. Declared before `_queue_guard` so `ACTIVE_QUEUE` resets first.
    let ctx = unsafe {
        Arc::increment_strong_count(ctx_ptr);
        Arc::from_raw(ctx_ptr)
    };
    if !ctx.active.load(Ordering::Acquire) {
        return;
    }
    let _queue_guard = ActiveQueueGuard::enter(&ctx.queue);
    // SAFETY: `kFSEventStreamCreateFlagUseCFTypes` is not set, so CoreServices passes `num_events`
    // NUL-terminated C path pointers and `num_events` `FSEventStreamEventFlags` entries valid for
    // the duration of this callback.
    let (raw_paths, flags) = unsafe {
        (
            std::slice::from_raw_parts(event_paths.cast::<*const c_char>().cast_const(), num_events),
            std::slice::from_raw_parts(event_flags, num_events),
        )
    };
    if catch_unwind(AssertUnwindSafe(|| dispatch_batch(&ctx, raw_paths, flags))).is_err() {
        // Never unwind across the `extern "C"` boundary into CoreServices.
    }
}

fn dispatch_batch(ctx: &StreamContext, raw_paths: &[*const c_char], flags: &[u32]) {
    let mut events = Vec::new();
    let mut batch_rescan = false;
    for (&raw_ptr, &event_flags) in raw_paths.iter().zip(flags.iter()) {
        if raw_ptr.is_null() {
            if (event_flags & ALWAYS_RESCAN_FLAGS) != 0 {
                batch_rescan = true;
            }
            continue;
        }
        // SAFETY: Non-null entry in the `eventPaths` C-string array owned by CoreServices for the
        // duration of `stream_callback`.
        let bytes = unsafe { CStr::from_ptr(raw_ptr) }.to_bytes();
        let raw_path = Path::new(OsStr::from_bytes(bytes));
        push_event_for_flags(
            &ctx.filter,
            raw_path,
            event_flags,
            &mut events,
            &mut batch_rescan,
            || fs::symlink_metadata(raw_path).is_ok(),
        );
    }
    if batch_rescan {
        events.push(WatchEvent::rescan());
    }
    if events.is_empty() || !ctx.active.load(Ordering::Acquire) {
        return;
    }
    // Take the callback out of the mutex before calling it so reentrant `unwatch` / `Drop` cannot
    // deadlock on `CallbackSlot` and a panicking callback cannot poison the mutex.
    let cb = {
        let mut slot = ctx.callback.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.dropped {
            None
        } else {
            slot.cb.take()
        }
    };
    let Some(cb) = cb else {
        return;
    };
    let mut cb_guard = CallbackGuard {
        slot: &ctx.callback,
        cb: Some(cb),
    };
    for event in events {
        if !ctx.active.load(Ordering::Acquire) {
            break;
        }
        let Some(cb) = cb_guard.cb.as_mut() else {
            break;
        };
        if catch_unwind(AssertUnwindSafe(|| cb(Ok(event)))).is_err() {
            // Never unwind across `extern "C"`; keep the callback restored for later events.
        }
    }
}

fn resolve_event_path(filter: &WatchFilter, raw_path: &Path) -> Option<(PathBuf, bool)> {
    let rel = raw_path.strip_prefix(&filter.canonical_dir).ok()?;
    match &filter.scope {
        WatchScope::Directory {
            logical_dir,
            recursive,
        } => {
            if rel.as_os_str().is_empty() {
                return Some((logical_dir.clone(), true));
            }
            let mut comps = rel.components();
            let Some(first) = comps.next() else {
                return Some((logical_dir.clone(), true));
            };
            let has_second = comps.next().is_some();
            if !has_second && matches!(first, Component::CurDir) {
                return Some((logical_dir.clone(), true));
            }
            if !recursive && has_second {
                return None;
            }
            Some((logical_dir.join(rel), false))
        }
        WatchScope::SingleFile {
            watched_path,
            file_name,
        } => {
            let mut comps = rel.components();
            match (comps.next(), comps.next()) {
                (Some(Component::Normal(name)), None) if name == file_name.as_os_str() => {
                    Some((watched_path.clone(), false))
                }
                _ => None,
            }
        }
    }
}

fn push_event_for_flags(
    filter: &WatchFilter,
    raw_path: &Path,
    flags: u32,
    events: &mut Vec<WatchEvent>,
    batch_rescan: &mut bool,
    path_exists: impl FnOnce() -> bool,
) {
    if (flags & EVENT_FLAG_HISTORY_DONE) != 0 {
        return;
    }
    if (flags & ALWAYS_RESCAN_FLAGS) != 0 {
        *batch_rescan = true;
        return;
    }
    if (flags & (EVENT_FLAG_MUST_SCAN_SUBDIRS | EVENT_FLAG_MOUNT | EVENT_FLAG_UNMOUNT)) != 0 {
        if filter.canonical_dir.starts_with(raw_path)
            || resolve_event_path(filter, raw_path).is_some()
        {
            *batch_rescan = true;
        }
        return;
    }

    let Some((logical_path, is_root)) = resolve_event_path(filter, raw_path) else {
        return;
    };
    if flags == 0 {
        *batch_rescan = true;
        return;
    }

    let created = (flags & EVENT_FLAG_ITEM_CREATED) != 0;
    let removed = (flags & EVENT_FLAG_ITEM_REMOVED) != 0;
    let renamed = (flags & EVENT_FLAG_ITEM_RENAMED) != 0;
    let modified = (flags & MODIFY_FLAGS) != 0;

    if is_root && (flags & EVENT_FLAG_ITEM_IS_DIR) != 0 && !removed && !renamed {
        return;
    }

    // `fseventsd` retains `ItemCreated` / `ItemModified` bits across coalesced events on the same
    // path. Emit each observed lifecycle transition, suppressing stale `Create`/`Modify` bits
    // when `ItemRemoved` is set and the path no longer exists.
    if removed {
        events.push(WatchEvent::new(EventKind::Remove, vec![logical_path.clone()]));
        if !(created || renamed) || !path_exists() {
            return;
        }
    }
    if created {
        events.push(WatchEvent::new(EventKind::Create, vec![logical_path.clone()]));
    }
    if renamed {
        events.push(WatchEvent::new(EventKind::Rename, vec![logical_path.clone()]));
    }
    if modified {
        events.push(WatchEvent::new(EventKind::Modify, vec![logical_path]));
    }
}
