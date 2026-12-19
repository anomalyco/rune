//! Lazy dedicated `"rune-a11y"` background worker and bounded lock-free-handoff mailbox for
//! desktop accessibility adapters (Windows, Linux, macOS).
//!
//! Zero threads and zero heap allocations occur for unactivated users (99%+ of sessions). On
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use rune_a11y::{Node as AkNode, NodeId as AkId};
use rune_runtime::a11y::batch::A11yCommitBatch;

/// Maximum number of queued urgent operations before the oldest entry is evicted.
#[doc(hidden)]
pub const MAX_URGENT_OPS: usize = 64;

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
    /// Host window keyboard-focus state change (`WM_SETFOCUS` / `WM_ACTIVATEAPP` / `Focused`).
    HostFocus(bool),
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
    /// Host-focus flag sampled on the UI thread immediately before submission (Windows only).
    #[doc(hidden)] pub host_focus: Option<bool>,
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

    /// Applies one urgent operation. Must drop all Rust locks before invoking any OS FFI.
    fn apply_urgent(&mut self, op: UrgentA11yOp);

    /// Expands deferred payloads, commits `queued`, drops all Rust locks, and notifies the OS.
    fn apply_batch(&mut self, queued: QueuedBatch);
}

#[derive(Default)]
struct MailboxState {
    urgent: VecDeque<UrgentA11yOp>,
    batches: VecDeque<QueuedBatch>,
    wake_on_idle: bool,
    shutdown: bool,
}

/// Shared synchronization mailbox connecting the UI thread (and `WndProc` hook on Windows) to the
/// lazy `"rune-a11y"` worker thread.
#[doc(hidden)]
#[derive(Default)]
pub struct WorkerMailbox {
    state: Mutex<MailboxState>,
    condvar: Condvar,
    busy: AtomicBool,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WorkerMailbox>();
};

fn push_urgent_locked(queue: &mut VecDeque<UrgentA11yOp>, op: UrgentA11yOp) {
    match &op {
        UrgentA11yOp::HostFocus(_) => {
            queue.retain(|item| !matches!(item, UrgentA11yOp::HostFocus(_)));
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

    /// Returns `true` while the worker is executing or has queued work.
    #[inline]
    #[doc(hidden)]
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Gate called on the UI thread before extracting a tree snapshot.
    ///
    /// When `busy` is `true` and `!urgent`, sets `wake_on_idle` under the mailbox mutex and
    /// returns `false` so the UI thread skips extraction entirely without advancing
    /// `A11yTree::stamp`; the worker calls `wake()` when it goes idle so the next turn diffs
    /// `last_committed -> latest` with zero lost mutations.
    #[inline]
    #[doc(hidden)]
    pub fn try_begin(&self, urgent: bool) -> bool {
        if urgent || !self.busy.load(Ordering::Acquire) {
            return true;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.busy.load(Ordering::Acquire) && !state.shutdown {
            state.wake_on_idle = true;
            false
        } else {
            true
        }
    }

    /// Enqueues an urgent operation and wakes the worker. Returns `false` if shutting down.
    #[doc(hidden)]
    pub fn push_urgent(&self, op: UrgentA11yOp) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return false;
        }
        push_urgent_locked(&mut state.urgent, op);
        self.busy.store(true, Ordering::Release);
        drop(state);
        self.condvar.notify_one();
        true
    }

    /// Enqueues a [`QueuedBatch`] and wakes the worker. Returns `false` if shutting down.
    ///
    /// `Full` batches supersede all older queued deltas and pending `FocusOnly` / `AnnounceOnly`
    /// ops. When no earlier tree batch is waiting, standalone `FocusOnly` and `AnnounceOnly`
    /// batches route into the urgent queue so they drain ahead of subsequent tree deltas while
    /// preserving ordering behind any earlier in-flight delta that may introduce the target node.
    #[doc(hidden)]
    pub fn push_batch(&self, queued: QueuedBatch) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return false;
        }
        if queued.batch.is_full() {
            state.batches.clear();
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
                    push_urgent_locked(&mut state.urgent, UrgentA11yOp::FocusOnly { focus });
                }
                A11yCommitBatch::AnnounceOnly {
                    focus,
                    pass,
                    print,
                    announcer,
                } => {
                    push_urgent_locked(
                        &mut state.urgent,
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
            if queued.host_focus.is_some() {
                back.host_focus = queued.host_focus;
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

    /// Returns `false` (and arms an idle wakeup) when the worker is busy and `!urgent`.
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

    /// Enqueues an urgent operation if the worker is currently running.
    #[inline]
    #[doc(hidden)]
    pub fn submit_urgent(&self, op: UrgentA11yOp) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.mailbox.push_urgent(op))
    }

    /// Enqueues a [`QueuedBatch`] if the worker is currently running.
    #[inline]
    #[doc(hidden)]
    pub fn submit_batch(&self, queued: QueuedBatch) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.mailbox.push_batch(queued))
    }

    /// Signals `shutdown = true`, notifies the worker condvar, and joins the thread cleanly.
    #[doc(hidden)]
    pub fn shutdown(&mut self) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        {
            let mut state = running.mailbox.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            state.wake_on_idle = false;
            state.urgent.clear();
            state.batches.clear();
            running.mailbox.condvar.notify_one();
        }
        if let Some(handle) = running.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for A11yWorkerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum WorkItem {
    Urgent(UrgentA11yOp),
    Batch(QueuedBatch),
}

fn run_worker<T: WorkerTarget>(mailbox: Arc<WorkerMailbox>, mut target: T, wake: crate::Waker) {
    // Declared first so `target`, `mailbox`, and `wake` (including any COM pointers) drop
    // strictly before `_thread_guard` (e.g. Windows `CoUninitialize`).
    let _thread_guard = target.enter_thread();
    run_loop(&mailbox, &mut target, &wake);
    drop(target);
    drop(mailbox);
    drop(wake);
}

fn run_loop<T: WorkerTarget>(mailbox: &WorkerMailbox, target: &mut T, wake: &crate::Waker) {
    loop {
        let mut should_wake = false;
        let item = {
            let mut state = mailbox.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown {
                    mailbox.busy.store(false, Ordering::Release);
                    return;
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
            wake();
            continue;
        }
        match item {
            Some(WorkItem::Urgent(op)) => target.apply_urgent(op),
            Some(WorkItem::Batch(batch)) => target.apply_batch(batch),
            None => {}
        }
    }
}