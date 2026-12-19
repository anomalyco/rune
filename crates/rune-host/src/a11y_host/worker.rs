//! Lazy dedicated `"rune-a11y"` background worker and bounded lock-free-handoff mailbox for
//! desktop accessibility adapters (Windows, Linux, macOS).
//!
//! Zero threads and zero heap allocations occur when no assistive technology is active. On
//! first assistive-technology activation, [`A11yWorkerHandle::ensure_spawned`] starts a single
//! `"rune-a11y"` OS thread that drains urgent operations (`FocusOnly`, `AnnounceOnly`,
//! `HostFocus`, Windows root WinEvents, Linux root bounds) ahead of FIFO tree batches.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rune_a11y::{Node as AkNode, NodeId as AkId};
use rune_runtime::a11y::batch::{A11yCommitBatch, RecycledBatchBufs};

/// Maximum number of queued urgent operations before the oldest entry is evicted (`HostFocus`
/// lives in a dedicated non-evictable slot outside this queue).
#[doc(hidden)]
pub const MAX_URGENT_OPS: usize = 64;

/// Maximum time [`A11yWorkerHandle::shutdown`] waits for the worker thread to exit before
/// detaching, avoiding UI-thread deadlocks on an in-flight synchronous OS accessibility RPC.
#[doc(hidden)]
pub const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(250);

/// High-priority operation drained ahead of queued tree batches on the `"rune-a11y"` worker.
#[doc(hidden)]
pub enum UrgentA11yOp {
    /// Immediate focus move when no earlier tree delta is waiting behind it.
    FocusOnly { focus: AkId },
    /// Immediate live-region announcement when no earlier tree delta is waiting behind it.
    AnnounceOnly {
        focus: AkId,
        pass: u32,
        print: u64,
        announcer: AkNode,
    },
    /// Host window keyboard-focus state change tagged with a monotonic sequence number (`seq`).
    HostFocus { focused: bool, seq: u64 },
    /// Debounced Windows root `OBJID_CLIENT` WinEvent flush on rest.
    #[cfg(target_os = "windows")]
    FlushWinEvents { now: crate::time::Instant },
    /// Explicit Windows root structure WinEvent notification.
    #[cfg(target_os = "windows")]
    NotifyStructure { now: crate::time::Instant },
    /// Linux AT-SPI2 root window outer/inner bounds update.
    #[cfg(target_os = "linux")]
    Bounds { outer: [f64; 4], inner: [f64; 4] },
}

/// Tree commit batch handed off from the UI thread to the `"rune-a11y"` worker.
#[doc(hidden)]
pub struct QueuedBatch {
    #[doc(hidden)] pub batch: A11yCommitBatch,
    /// Optional host-focus `(focused, seq)` pair sampled on the UI thread before submission.
    #[doc(hidden)] pub host_focus: Option<(bool, u64)>,
    /// Whether continuous motion was active when the batch was extracted (Windows WinEvents).
    #[doc(hidden)] pub motion: bool,
}

/// Platform backend executed exclusively on the `"rune-a11y"` worker thread.
#[doc(hidden)]
pub trait WorkerTarget: Send + 'static {
    /// Thread-scoped RAII guard (e.g. Windows MTA `ComGuard`) dropped strictly after the target.
    type ThreadGuard;

    /// Initializes thread-affine state once on worker entry (before any batch executes).
    fn enter_thread(&self) -> Self::ThreadGuard;

    /// Applies one urgent operation. Must drop all Rust locks before invoking any OS FFI and
    /// check `shutting_down` before raising blocking OS notifications.
    fn apply_urgent(&mut self, op: UrgentA11yOp, shutting_down: &AtomicBool);

    /// Expands deferred payloads, commits `queued`, drops all Rust locks, and notifies the OS
    /// unless `shutting_down` is set.
    fn apply_batch(&mut self, queued: QueuedBatch, shutting_down: &AtomicBool);

    /// Like [`Self::apply_batch`], returning drained `Vec<BatchNode>` / `Vec<BatchGeomPatch>`
    /// allocations (capped at `MAX_RECYCLED_BATCH_CAP`) into `recycle` for UI-thread reuse.
    fn apply_batch_recycling(
        &mut self,
        queued: QueuedBatch,
        _recycle: &mut RecycledBatchBufs,
        shutting_down: &AtomicBool,
    ) {
        self.apply_batch(queued, shutting_down);
    }
}

#[derive(Default)]
struct MailboxState {
    pending_host_focus: Option<(bool, u64)>,
    urgent: VecDeque<UrgentA11yOp>,
    batches: VecDeque<QueuedBatch>,
    recycled: RecycledBatchBufs,
    wake_on_idle: bool,
    shutdown: bool,
    exited: bool,
}

/// Shared synchronization mailbox connecting the UI thread (and `WndProc` hook on Windows) to the
/// lazy `"rune-a11y"` worker thread.
#[doc(hidden)]
#[derive(Default)]
pub struct WorkerMailbox {
    state: Mutex<MailboxState>,
    condvar: Condvar,
    done_cv: Condvar,
    busy: AtomicBool,
    has_recycled: AtomicBool,
    shutting_down: AtomicBool,
    next_focus_seq: AtomicU64,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WorkerMailbox>();
};

fn push_urgent_locked(state: &mut MailboxState, op: UrgentA11yOp) {
    let queue = &mut state.urgent;
    match &op {
        UrgentA11yOp::HostFocus { focused, seq } => {
            if state.pending_host_focus.is_none_or(|(_, prev)| *seq >= prev) {
                state.pending_host_focus = Some((*focused, *seq));
            }
            return;
        }
        UrgentA11yOp::FocusOnly { .. } => {
            if let Some(UrgentA11yOp::FocusOnly { .. }) = queue.back() {
                let _ = queue.pop_back();
            }
        }
        #[cfg(target_os = "windows")]
        UrgentA11yOp::FlushWinEvents { .. } => {
            queue.retain(|item| !matches!(item, UrgentA11yOp::FlushWinEvents { .. }));
        }
        #[cfg(target_os = "linux")]
        UrgentA11yOp::Bounds { .. } => {
            queue.retain(|item| !matches!(item, UrgentA11yOp::Bounds { .. }));
        }
        UrgentA11yOp::AnnounceOnly { .. } => {}
        #[cfg(target_os = "windows")]
        UrgentA11yOp::NotifyStructure { .. } => {}
    }
    if queue.len() >= MAX_URGENT_OPS {
        let _ = queue.pop_front();
    }
    queue.push_back(op);
}

impl WorkerMailbox {
    #[inline]
    fn new() -> Self {
        Self::default()
    }

    /// Mints the next strictly positive monotonic host-focus sequence number (`1, 2, ...`).
    #[inline]
    #[doc(hidden)]
    pub fn next_focus_seq(&self) -> u64 {
        self.next_focus_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Returns `true` once shutdown has been signaled on this mailbox.
    #[inline]
    #[doc(hidden)]
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    /// Returns `true` while the worker is executing or has queued work.
    #[inline]
    #[doc(hidden)]
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Returns the number of queued (not yet popped) tree batches.
    #[inline]
    #[doc(hidden)]
    pub fn queued_batch_len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).batches.len()
    }

    /// Returns the number of queued (not yet popped) urgent operations (including pending host focus).
    #[inline]
    #[doc(hidden)]
    pub fn queued_urgent_len(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.urgent.len() + usize::from(state.pending_host_focus.is_some())
    }

    /// Takes the single-slot recycled `Vec<BatchNode>` / `Vec<BatchGeomPatch>` buffers without
    /// locking when empty.
    #[inline]
    #[doc(hidden)]
    pub fn take_recycled(&self) -> RecycledBatchBufs {
        if !self.has_recycled.load(Ordering::Acquire) {
            return RecycledBatchBufs::default();
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.has_recycled.store(false, Ordering::Release);
        std::mem::take(&mut state.recycled)
    }

    /// Returns cleared batch buffers (dropping any allocation above `MAX_RECYCLED_BATCH_CAP`
    /// outside the mutex) to the single-slot return pool for the next UI-thread extraction.
    #[inline]
    #[doc(hidden)]
    pub fn return_recycled(&self, mut bufs: RecycledBatchBufs) {
        bufs.trim_oversized();
        if bufs.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.shutdown {
            state.recycled.merge(bufs);
            self.has_recycled.store(!state.recycled.is_empty(), Ordering::Release);
        }
    }

    /// Gate called on the UI thread before extracting a tree snapshot.
    ///
    /// When `busy` is `true` and either `!urgent` or a pending tree batch is already queued, sets
    /// `wake_on_idle` under the mailbox mutex and returns `false` so the UI thread skips extraction
    /// without advancing `A11yTree::stamp`; the worker calls `wake()` once idle so the next turn
    /// diffs `last_committed -> latest` with zero lost mutations and a single-slot pending bound.
    #[inline]
    #[doc(hidden)]
    pub fn try_begin(&self, urgent: bool) -> bool {
        if !self.busy.load(Ordering::Acquire) {
            return true;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.busy.load(Ordering::Acquire)
            && !state.shutdown
            && (!urgent || !state.batches.is_empty())
        {
            state.wake_on_idle = true;
            false
        } else {
            true
        }
    }

    /// Mints a monotonic `seq` and enqueues [`UrgentA11yOp::HostFocus`]. Returns `false` if shutting down.
    #[inline]
    #[doc(hidden)]
    pub fn push_host_focus(&self, focused: bool) -> bool {
        let seq = self.next_focus_seq();
        self.push_urgent(UrgentA11yOp::HostFocus { focused, seq })
    }

    /// Enqueues an urgent operation and wakes the worker. Returns `false` if shutting down.
    #[doc(hidden)]
    pub fn push_urgent(&self, op: UrgentA11yOp) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return false;
        }
        push_urgent_locked(&mut state, op);
        self.busy.store(true, Ordering::Release);
        drop(state);
        self.condvar.notify_one();
        true
    }

    /// Enqueues a [`QueuedBatch`] and wakes the worker. Returns `false` if shutting down.
    ///
    /// `Full` batches supersede all older queued deltas and pending `FocusOnly` / `AnnounceOnly`
    /// ops (preserving any newer `host_focus` tag). When no earlier tree batch is waiting,
    /// standalone `FocusOnly` and `AnnounceOnly` batches with `host_focus: None` route into the
    /// bounded urgent queue so they drain ahead of subsequent tree deltas while preserving
    /// ordering behind any earlier in-flight delta that may introduce the target node.
    #[doc(hidden)]
    pub fn push_batch(&self, mut queued: QueuedBatch) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return false;
        }
        if queued.batch.is_full() {
            let mut newest_focus = queued.host_focus;
            for old in state.batches.drain(..) {
                if let Some((f, s)) = old.host_focus
                    && newest_focus.is_none_or(|(_, prev)| s > prev)
                {
                    newest_focus = Some((f, s));
                }
            }
            queued.host_focus = newest_focus;
            state.urgent.retain(|item| {
                !matches!(
                    item,
                    UrgentA11yOp::FocusOnly { .. } | UrgentA11yOp::AnnounceOnly { .. }
                )
            });
            state.batches.push_back(queued);
        } else if state.batches.is_empty() && queued.host_focus.is_none() && queued.batch.is_urgent()
        {
            match queued.batch {
                A11yCommitBatch::FocusOnly { focus } => {
                    push_urgent_locked(&mut state, UrgentA11yOp::FocusOnly { focus });
                }
                A11yCommitBatch::AnnounceOnly {
                    focus,
                    pass,
                    print,
                    announcer,
                } => {
                    push_urgent_locked(
                        &mut state,
                        UrgentA11yOp::AnnounceOnly {
                            focus,
                            pass,
                            print,
                            announcer,
                        },
                    );
                }
                other => state.batches.push_back(QueuedBatch {
                    batch: other,
                    host_focus: queued.host_focus,
                    motion: queued.motion,
                }),
            }
        } else if matches!(queued.batch, A11yCommitBatch::FocusOnly { .. })
            && let Some(back) = state.batches.back_mut()
            && matches!(back.batch, A11yCommitBatch::FocusOnly { .. })
        {
            back.batch = queued.batch;
            if let Some((f, s)) = queued.host_focus
                && back.host_focus.is_none_or(|(_, prev)| s >= prev)
            {
                back.host_focus = Some((f, s));
            }
        } else {
            state.batches.push_back(queued);
        }
        self.busy.store(true, Ordering::Release);
        drop(state);
        self.condvar.notify_one();
        true
    }
}

struct RunningWorker {
    mailbox: Arc<WorkerMailbox>,
    thread: Option<JoinHandle<()>>,
}

/// Owning handle to the lazily spawned `"rune-a11y"` worker thread for one surface.
#[doc(hidden)]
#[derive(Default)]
pub struct A11yWorkerHandle {
    running: Option<RunningWorker>,
}

impl A11yWorkerHandle {
    /// Creates an idle handle spawning zero threads and performing zero heap allocations.
    #[inline]
    #[doc(hidden)]
    pub const fn new() -> Self {
        Self { running: None }
    }

    /// Returns `true` once the `"rune-a11y"` thread has been spawned and not yet shut down.
    #[inline]
    #[doc(hidden)]
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Returns `true` when the worker is spawned and currently processing or holding queued work.
    #[inline]
    #[doc(hidden)]
    pub fn is_busy(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.mailbox.is_busy())
    }

    /// Mints the next monotonic host-focus sequence number (`0` when no worker is running).
    #[inline]
    #[doc(hidden)]
    pub fn next_focus_seq(&self) -> u64 {
        self.running
            .as_ref()
            .map_or(0, |r| r.mailbox.next_focus_seq())
    }

    /// Returns the number of queued (not yet popped) tree batches (`0` when not running).
    #[inline]
    #[doc(hidden)]
    pub fn queued_batch_len(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |r| r.mailbox.queued_batch_len())
    }

    /// Returns the number of queued (not yet popped) urgent ops (`0` when not running).
    #[inline]
    #[doc(hidden)]
    pub fn queued_urgent_len(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |r| r.mailbox.queued_urgent_len())
    }

    /// Returns `false` (and arms an idle wakeup) when the worker is busy and `!urgent` or a
    /// pending tree batch is already queued.
    #[inline]
    #[doc(hidden)]
    pub fn try_begin(&self, urgent: bool) -> bool {
        self.running
            .as_ref()
            .is_none_or(|r| r.mailbox.try_begin(urgent))
    }

    /// Spawns `"rune-a11y"` lazily if not already running and returns a handle to its mailbox.
    /// Returns `None` if the OS refuses thread creation (callers should fall back synchronously).
    #[doc(hidden)]
    pub fn ensure_spawned<T: WorkerTarget>(
        &mut self,
        make_target: impl FnOnce() -> T,
        wake: crate::Waker,
    ) -> Option<Arc<WorkerMailbox>> {
        if let Some(r) = &self.running {
            return Some(Arc::clone(&r.mailbox));
        }
        let mailbox = Arc::new(WorkerMailbox::new());
        let worker_mailbox = Arc::clone(&mailbox);
        let target = make_target();
        let handle = thread::Builder::new()
            .name("rune-a11y".into())
            .spawn(move || run_worker(worker_mailbox, target, wake))
            .ok()?;
        self.running = Some(RunningWorker {
            mailbox: Arc::clone(&mailbox),
            thread: Some(handle),
        });
        Some(mailbox)
    }

    /// Enqueues a sequenced [`UrgentA11yOp::HostFocus`] if the worker is currently running.
    #[inline]
    #[doc(hidden)]
    pub fn submit_host_focus(&self, focused: bool) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.mailbox.push_host_focus(focused))
    }

    /// Enqueues an urgent operation if the worker is currently running.
    #[inline]
    #[doc(hidden)]
    pub fn submit_urgent(&self, op: UrgentA11yOp) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.mailbox.push_urgent(op))
    }

    /// Takes the single-slot recycled batch buffers when the worker is running.
    #[inline]
    #[doc(hidden)]
    pub fn take_recycled(&self) -> RecycledBatchBufs {
        self.running
            .as_ref()
            .map_or_else(RecycledBatchBufs::default, |r| r.mailbox.take_recycled())
    }

    /// Returns unused recycled batch buffers when the worker is running.
    #[inline]
    #[doc(hidden)]
    pub fn return_recycled(&self, bufs: RecycledBatchBufs) {
        if let Some(r) = &self.running {
            r.mailbox.return_recycled(bufs);
        }
    }

    /// Enqueues a [`QueuedBatch`] if the worker is currently running.
    #[inline]
    #[doc(hidden)]
    pub fn submit_batch(&self, queued: QueuedBatch) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.mailbox.push_batch(queued))
    }

    /// Signals `shutdown = true` and `shutting_down = true`, wakes the worker, and waits up to
    /// `timeout` (in 10 ms slices) for completion. Returns `true` if joined cleanly, or `false` if
    /// the thread was detached after `timeout` to avoid deadlocking the UI thread.
    #[doc(hidden)]
    pub fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        let Some(mut running) = self.running.take() else {
            return true;
        };
        running.mailbox.shutting_down.store(true, Ordering::Release);
        let mut state = running.mailbox.state.lock().unwrap_or_else(|e| e.into_inner());
        state.shutdown = true;
        state.wake_on_idle = false;
        state.pending_host_focus = None;
        state.urgent.clear();
        state.batches.clear();
        state.recycled = RecycledBatchBufs::default();
        running.mailbox.has_recycled.store(false, Ordering::Release);
        running.mailbox.condvar.notify_one();
        let deadline = crate::time::now() + timeout;
        let slice = Duration::from_millis(10);
        while !state.exited {
            let remaining = deadline.saturating_duration_since(crate::time::now());
            if remaining.is_zero() {
                break;
            }
            let (next, _) = running
                .mailbox
                .done_cv
                .wait_timeout(state, remaining.min(slice))
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
        let exited = state.exited;
        drop(state);
        if exited {
            if let Some(handle) = running.thread.take() {
                drop(handle.join());
            }
            true
        } else {
            #[cfg(debug_assertions)]
            eprintln!(
                "rune: a11y worker did not exit within {} ms during shutdown; detaching",
                timeout.as_millis()
            );
            // Dropping `running.thread` detaches the OS thread instead of blocking the UI thread.
            false
        }
    }

    /// Signals shutdown and waits up to [`SHUTDOWN_JOIN_TIMEOUT`], returning `true` if joined.
    #[inline]
    #[doc(hidden)]
    pub fn shutdown(&mut self) -> bool {
        self.shutdown_with_timeout(SHUTDOWN_JOIN_TIMEOUT)
    }
}

impl Drop for A11yWorkerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

enum WorkItem {
    Urgent(UrgentA11yOp),
    Batch(QueuedBatch),
}

struct ExitSignal(Arc<WorkerMailbox>);

impl Drop for ExitSignal {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.exited = true;
        drop(state);
        self.0.done_cv.notify_all();
    }
}

fn run_worker<T: WorkerTarget>(mailbox: Arc<WorkerMailbox>, target: T, wake: crate::Waker) {
    // Declared first so `_exit` signals completion strictly after `wake`, `target`, and
    // `_thread_guard` have all dropped (including on unwind).
    let _exit = ExitSignal(Arc::clone(&mailbox));
    // Re-bind `target` and `wake` after `_thread_guard` so COM pointers drop before `CoUninitialize`.
    let _thread_guard = target.enter_thread();
    let mut target = target;
    let wake = wake;
    run_loop(&mailbox, &mut target, &wake);
}

fn run_loop<T: WorkerTarget>(mailbox: &WorkerMailbox, target: &mut T, wake: &crate::Waker) {
    let mut applied_focus_seq: u64 = 0;
    let mut pending_recycled = RecycledBatchBufs::default();
    loop {
        let mut should_wake = false;
        pending_recycled.trim_oversized();
        let item = {
            let mut state = mailbox.state.lock().unwrap_or_else(|e| e.into_inner());
            if !pending_recycled.is_empty() {
                let returned = std::mem::take(&mut pending_recycled);
                if !state.shutdown {
                    state.recycled.merge(returned);
                    mailbox.has_recycled.store(!state.recycled.is_empty(), Ordering::Release);
                }
            }
            loop {
                if state.shutdown {
                    mailbox.busy.store(false, Ordering::Release);
                    return;
                }
                if let Some((focused, seq)) = state.pending_host_focus.take() {
                    mailbox.busy.store(true, Ordering::Release);
                    break Some(WorkItem::Urgent(UrgentA11yOp::HostFocus { focused, seq }));
                }
                if let Some(op) = state.urgent.pop_front() {
                    mailbox.busy.store(true, Ordering::Release);
                    break Some(WorkItem::Urgent(op));
                }
                if let Some(batch) = state.batches.pop_front() {
                    mailbox.busy.store(true, Ordering::Release);
                    break Some(WorkItem::Batch(batch));
                }
                mailbox.busy.store(false, Ordering::Release);
                if state.wake_on_idle {
                    state.wake_on_idle = false;
                    should_wake = true;
                    break None;
                }
                state = mailbox
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        // Mailbox lock is dropped before invoking `wake()` or backend commit / OS FFI.
        if should_wake {
            if !mailbox.is_shutting_down() {
                wake();
            }
            continue;
        }
        match item {
            Some(WorkItem::Urgent(UrgentA11yOp::HostFocus { focused, seq })) => {
                if seq <= applied_focus_seq {
                    continue;
                }
                applied_focus_seq = seq;
                target.apply_urgent(
                    UrgentA11yOp::HostFocus { focused, seq },
                    &mailbox.shutting_down,
                );
            }
            Some(WorkItem::Urgent(op)) => target.apply_urgent(op, &mailbox.shutting_down),
            Some(WorkItem::Batch(mut batch)) => {
                if let Some((_, seq)) = batch.host_focus {
                    if seq <= applied_focus_seq {
                        batch.host_focus = None;
                    } else {
                        applied_focus_seq = seq;
                    }
                }
                target.apply_batch_recycling(batch, &mut pending_recycled, &mailbox.shutting_down);
            }
            None => {}
        }
    }
}
