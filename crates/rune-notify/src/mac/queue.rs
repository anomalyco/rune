//! The serial background queue every macOS `UNUserNotificationCenter` request runs on.
//!
//! The center waits for a reply from the system's notification service inside calls that look
//! asynchronous (`removePendingNotificationRequestsWithIdentifiers:` among them), so a stuck
//! service blocks whichever thread made the call, for as long as it stays stuck. One serial queue
//! keeps that wait off the UI thread and keeps calls in the order the app made them: a delayed
//! `remove` never takes out a notification posted after it.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::Duration;

use rune_objc::autoreleasepool;

const LABEL: &CStr = c"dev.rune.notify";

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

struct Queue(NonNull<c_void>);

// SAFETY: a `dispatch_queue_t` may be used from any thread; this one is never released.
unsafe impl Send for Queue {}
// SAFETY: as above, libdispatch synchronizes every operation on the queue itself.
unsafe impl Sync for Queue {}

static QUEUE: OnceLock<Queue> = OnceLock::new();

struct Job {
    what: &'static str,
    work: Box<dyn FnOnce() + Send>,
}

/// Runs `work` after everything already queued, inside an autorelease pool, and returns at once.
/// `what` names it in the line written to stderr if it panics.
pub(super) fn run(what: &'static str, work: impl FnOnce() + Send + 'static) {
    let queue = QUEUE.get_or_init(|| {
        // SAFETY: `LABEL` is a static NUL-terminated string; a null attribute makes it serial.
        let raw = unsafe { dispatch_queue_create(LABEL.as_ptr(), ptr::null()) };
        Queue(NonNull::new(raw).expect("dispatch_queue_create returned null"))
    });
    let job = Box::into_raw(Box::new(Job { what, work: Box::new(work) }));
    // SAFETY: the queue lives as long as the process, and `run_job` takes `job` back exactly once.
    unsafe { dispatch_async_f(queue.0.as_ptr(), job.cast(), run_job) };
}

extern "C" fn run_job(context: *mut c_void) {
    // SAFETY: `context` is the `Box<Job>` that `run` handed to libdispatch, delivered once.
    let job = unsafe { Box::from_raw(context.cast::<Job>()) };
    crate::caught(job.what, (), || autoreleasepool(job.work));
}

/// Waits until everything queued so far has run, for at most `timeout`. True when it has.
pub(crate) fn flush(timeout: Duration) -> bool {
    if QUEUE.get().is_none() {
        return true;
    }
    let (done, wait) = mpsc::sync_channel(1);
    run("a notification flush", move || {
        done.send(()).ok();
    });
    wait.recv_timeout(timeout).is_ok()
}
