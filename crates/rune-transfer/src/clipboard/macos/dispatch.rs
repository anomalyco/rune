//! Main-thread confinement and serialization for macOS `NSPasteboard` access.
//!
//! `NSPasteboard` is an AppKit class and is not safe for concurrent or off-main-thread use while
//! AppKit is running (concurrent calls from `rune-clipboard`, `rune-clip-watch`, and the main
//! thread can corrupt `CFPasteboard`'s internal dictionaries). Every raw `NSPasteboard` call in
//! `rune-transfer` goes through [`with_pasteboard`]:
//!
//! - On the main thread, it runs inline under a process-wide mutex and an `autoreleasepool`.
//! - On a background thread while `NSApplication` or the main `CFRunLoop` is running (or while
//!   the main thread is actively waiting inside [`recv_pumping`], [`join_pumping`], or
//!   [`enter_main_waiter`]), it enqueues a job onto a dedicated queue and schedules a single
//!   `rune_core::main_queue::on_main` drain. Synchronous main-thread waits drain this queue
//!   directly without re-entering `CFRunLoopRunInMode`, preventing both deadlocks and arbitrary
//!   AppKit event re-entrancy.
//! - On a background thread when no main run loop is pumping (such as `cargo test` or before/after
//!   `NSApplication::run`), it runs inline under the same process-wide mutex and
//!   `autoreleasepool` so callers never hang. If the main loop exits after a job was enqueued, the
//!   waiting thread reclaims the still-pending job and runs it once under the mutex.

use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use rune_objc::cf::{CFRelease, CFRunLoopGetMain, CFRunLoopRef, CFStringRef};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, BOOL, autoreleasepool, from_objc_bool, msg_send};

use crate::clipboard::lock;

/// How often a waiting background thread re-checks whether the main loop stopped after enqueue.
const RECHECK_INTERVAL: Duration = Duration::from_millis(25);

/// Maximum sleep slice while the main thread pumps queued pasteboard jobs during a blocking wait.
const PUMP_SLICE: Duration = Duration::from_millis(2);

#[link(name = "AppKit", kind = "framework")]
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    static NSApp: *mut AnyObject;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopCopyCurrentMode(rl: CFRunLoopRef) -> CFStringRef;
}

thread_local! {
    /// Address of the `pb_lock` currently held by this thread (`0` when none), preventing
    /// self-deadlock if a pasteboard closure ever re-enters on the same thread.
    static HELD_LOCK: Cell<usize> = const { Cell::new(0) };
}

struct HeldLockGuard(usize);

impl Drop for HeldLockGuard {
    fn drop(&mut self) {
        HELD_LOCK.set(self.0);
    }
}

fn run_locked<R>(pb_lock: &Mutex<()>, f: impl FnOnce() -> R) -> R {
    let addr = ptr::from_ref(pb_lock).addr();
    let prev = HELD_LOCK.get();
    if prev == addr {
        return autoreleasepool(f);
    }
    let _guard = lock(pb_lock);
    HELD_LOCK.set(addr);
    let _reset = HeldLockGuard(prev);
    autoreleasepool(f)
}

/// Returns `true` when called on the macOS main thread (`+[NSThread isMainThread]`).
#[inline]
pub(crate) fn is_main_thread() -> bool {
    NSThread::is_main_thread()
}

/// Returns `true` when AppKit's `NSApplication` is inside `-run` or the main `CFRunLoop` is
/// currently executing a mode. Never instantiates `NSApplication`.
fn main_loop_is_running() -> bool {
    // SAFETY: `NSApp` is AppKit's public global pointer (`nil` until `+sharedApplication`
    // initializes it once to a process-lifetime singleton). Reading it does not instantiate
    // `NSApplication`.
    let app: *mut AnyObject = unsafe { (&raw const NSApp).read_volatile() };
    if !app.is_null() {
        // SAFETY: once non-null, `NSApp` is the process-lifetime `NSApplication` singleton;
        // `-isRunning` is a public `BOOL` getter reporting whether `-run` is active (including
        // between `nextEventMatchingMask:` calls while `sendEvent:` runs).
        let running: BOOL = unsafe { msg_send![app, isRunning] };
        if from_objc_bool(running) {
            return true;
        }
    }
    // SAFETY: `CFRunLoopGetMain` and `CFRunLoopCopyCurrentMode` are thread-safe public
    // CoreFoundation APIs. `CFRunLoopCopyCurrentMode` returns NULL when the main run loop is not
    // running, or a `+1` retained `CFStringRef` released immediately below.
    unsafe {
        let mode = CFRunLoopCopyCurrentMode(CFRunLoopGetMain());
        if !mode.is_null() {
            CFRelease(mode.cast());
            return true;
        }
    }
    false
}

enum JobState<F, R> {
    Pending(F),
    Running,
    Done(R),
    Panicked(Box<dyn Any + Send + 'static>),
    Taken,
}

struct JobSlot<F, R> {
    state: Mutex<JobState<F, R>>,
    done: Condvar,
}

impl<F, R> JobSlot<F, R> {
    fn new(f: F) -> Self {
        Self {
            state: Mutex::new(JobState::Pending(f)),
            done: Condvar::new(),
        }
    }
}

trait PendingJob: Send + Sync {
    fn run_on_main(&self, pb_lock: &Mutex<()>);
}

impl<F, R> PendingJob for JobSlot<F, R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    fn run_on_main(&self, pb_lock: &Mutex<()>) {
        let f = {
            let mut guard = lock(&self.state);
            if !matches!(*guard, JobState::Pending(_)) {
                return;
            }
            match std::mem::replace(&mut *guard, JobState::Running) {
                JobState::Pending(f) => f,
                _ => return,
            }
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| run_locked(pb_lock, f)));
        {
            let mut guard = lock(&self.state);
            *guard = match outcome {
                Ok(value) => JobState::Done(value),
                Err(payload) => JobState::Panicked(payload),
            };
        }
        self.done.notify_one();
    }
}

struct QueueState {
    pending: VecDeque<Arc<dyn PendingJob>>,
    dispatch_scheduled: bool,
    main_waiters: usize,
}

/// Cooperative main-thread pasteboard job queue.
///
/// Lock-ordering invariant: `state`, `JobSlot::state`, and `pb_lock` are never nested.
pub(super) struct PasteboardQueue {
    state: Mutex<QueueState>,
    main_wake: Condvar,
    pb_lock: Mutex<()>,
}

/// RAII guard marking that the main thread is currently draining pending pasteboard jobs while
/// waiting on a background clipboard thread.
pub(crate) struct MainWaiterGuard<'a>(&'a PasteboardQueue);

impl Drop for MainWaiterGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.main_waiters = state.main_waiters.saturating_sub(1);
    }
}

impl PasteboardQueue {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                pending: VecDeque::new(),
                dispatch_scheduled: false,
                main_waiters: 0,
            }),
            main_wake: Condvar::new(),
            pb_lock: Mutex::new(()),
        }
    }

    pub(super) fn enter_main_waiter(&self) -> MainWaiterGuard<'_> {
        lock(&self.state).main_waiters += 1;
        MainWaiterGuard(self)
    }

    pub(super) fn notify_main_waiters(&self) {
        self.main_wake.notify_all();
    }

    pub(super) fn drain_pending(&self) {
        loop {
            let job = lock(&self.state).pending.pop_front();
            let Some(job) = job else {
                break;
            };
            job.run_on_main(&self.pb_lock);
        }
    }

    pub(super) fn drain_from_main_queue(&self) {
        // Clear `dispatch_scheduled` before draining so any job pushed concurrently schedules a
        // fresh main-queue wakeup instead of being stranded.
        lock(&self.state).dispatch_scheduled = false;
        self.drain_pending();
    }

    pub(super) fn run_with<F, R>(
        &self,
        is_main: bool,
        is_pumping: impl Fn() -> bool,
        schedule: impl FnOnce(),
        f: F,
    ) -> R
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        if is_main {
            return run_locked(&self.pb_lock, f);
        }
        let pumping = is_pumping();
        let (slot, need_schedule) = {
            let mut state = lock(&self.state);
            if state.main_waiters == 0 && !pumping {
                drop(state);
                return run_locked(&self.pb_lock, f);
            }
            let slot = Arc::new(JobSlot::new(f));
            let erased: Arc<dyn PendingJob> = slot.clone();
            state.pending.push_back(erased);
            let need_schedule = !state.dispatch_scheduled;
            if need_schedule {
                state.dispatch_scheduled = true;
            }
            (slot, need_schedule)
        };
        self.main_wake.notify_all();
        if need_schedule {
            schedule();
        }
        loop {
            let mut guard = lock(&slot.state);
            match std::mem::replace(&mut *guard, JobState::Taken) {
                JobState::Done(value) => return value,
                JobState::Panicked(payload) => resume_unwind(payload),
                JobState::Running => {
                    *guard = JobState::Running;
                    drop(
                        slot.done
                            .wait_timeout(guard, RECHECK_INTERVAL)
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                }
                JobState::Pending(f) => {
                    *guard = JobState::Pending(f);
                    let (next, wait_res) = slot
                        .done
                        .wait_timeout(guard, RECHECK_INTERVAL)
                        .unwrap_or_else(|e| e.into_inner());
                    let still_pending = matches!(*next, JobState::Pending(_));
                    drop(next);
                    if !wait_res.timed_out() || !still_pending {
                        continue;
                    }
                    let has_waiter = lock(&self.state).main_waiters > 0;
                    if has_waiter || is_pumping() {
                        continue;
                    }
                    let reclaimed = {
                        let mut reclaim = lock(&slot.state);
                        if matches!(*reclaim, JobState::Pending(_)) {
                            match std::mem::replace(&mut *reclaim, JobState::Taken) {
                                JobState::Pending(f) => Some(f),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(f) = reclaimed {
                        let target = Arc::as_ptr(&slot).cast::<()>();
                        lock(&self.state)
                            .pending
                            .retain(|job| Arc::as_ptr(job).cast::<()>() != target);
                        return run_locked(&self.pb_lock, f);
                    }
                }
                JobState::Taken => unreachable!("pasteboard job consumed more than once"),
            }
        }
    }

    pub(super) fn recv_pumping_with<T>(
        &self,
        is_main: bool,
        rx: &mpsc::Receiver<T>,
        timeout: Duration,
    ) -> Result<T, mpsc::RecvTimeoutError> {
        if !is_main {
            return rx.recv_timeout(timeout);
        }
        let _waiter = self.enter_main_waiter();
        let now = rune_core::time::now();
        let deadline = now.checked_add(timeout).unwrap_or(now);
        loop {
            self.drain_pending();
            match rx.try_recv() {
                Ok(value) => return Ok(value),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(mpsc::RecvTimeoutError::Disconnected);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
            match rx.recv_timeout(remaining.min(PUMP_SLICE)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(mpsc::RecvTimeoutError::Disconnected);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub(super) fn join_pumping_with(&self, is_main: bool, thread: std::thread::JoinHandle<()>) {
        if !is_main {
            thread.join().ok();
            return;
        }
        let _waiter = self.enter_main_waiter();
        loop {
            self.drain_pending();
            if thread.is_finished() {
                thread.join().ok();
                return;
            }
            let state = lock(&self.state);
            if state.pending.is_empty() && !thread.is_finished() {
                drop(
                    self.main_wake
                        .wait_timeout(state, PUMP_SLICE)
                        .unwrap_or_else(|e| e.into_inner()),
                );
            }
        }
    }

    #[cfg(test)]
    pub(super) fn pending_len(&self) -> usize {
        lock(&self.state).pending.len()
    }
}

static QUEUE: PasteboardQueue = PasteboardQueue::new();

fn schedule_main_drain() {
    rune_core::main_queue::on_main(|| QUEUE.drain_from_main_queue());
}

/// Runs a raw `NSPasteboard` operation inside an `autoreleasepool`, confined to the main thread
/// whenever the main run loop is active (or a main-thread clipboard wait is pumping), and always
/// serialized across Rune threads by a process-wide mutex.
pub(crate) fn with_pasteboard<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    QUEUE.run_with(
        is_main_thread(),
        main_loop_is_running,
        schedule_main_drain,
        f,
    )
}

/// Marks the calling main thread as actively draining queued pasteboard jobs for the lifetime of
/// the returned guard.
pub(crate) fn enter_main_waiter() -> MainWaiterGuard<'static> {
    QUEUE.enter_main_waiter()
}

/// Wakes any main thread currently waiting inside [`join_pumping`].
pub(crate) fn notify_main_waiters() {
    QUEUE.notify_main_waiters();
}

/// Executes all currently queued pasteboard jobs on the calling main thread.
pub(crate) fn drain_pending() {
    debug_assert!(is_main_thread(), "drain_pending must run on the main thread");
    QUEUE.drain_pending();
}

/// Waits for `rx` up to `timeout`, draining queued pasteboard jobs when called on the main thread
/// so synchronous callers never deadlock against `rune-clipboard`.
pub(crate) fn recv_pumping<T>(
    rx: &mpsc::Receiver<T>,
    timeout: Duration,
) -> Result<T, mpsc::RecvTimeoutError> {
    QUEUE.recv_pumping_with(is_main_thread(), rx, timeout)
}

/// Joins `thread`, draining queued pasteboard jobs when called on the main thread so watcher
/// teardown never deadlocks against an in-flight `NSPasteboard` poll.
pub(crate) fn join_pumping(thread: std::thread::JoinHandle<()>) {
    QUEUE.join_pumping_with(is_main_thread(), thread);
}
