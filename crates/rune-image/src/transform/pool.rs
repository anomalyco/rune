//! Bounded-concurrency native worker queue with cooperative `Drop` cancellation for
//! [`super::decode_rgba_scaled`], [`super::crop_and_encode`], and [`super::to_png`].
//!
//! Matches `crate::decode`'s worker pattern on top of `rune_core::task::spawn`: at most
//! `available_parallelism().clamp(1, MAX_WORKERS)` tasks run concurrently, queued requests wait in
//! a FIFO `VecDeque` without spawning idle threads, idle workers exit cleanly, and dropping a
//! future flips its [`AtomicBool`] cancel flag and evicts it immediately if still queued.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use crate::ImageError;

/// Upper bound on concurrent native image-transform worker tasks per process.
pub(super) const MAX_WORKERS: usize = 8;

/// Default worker concurrency cap (`available_parallelism().clamp(1, MAX_WORKERS)`).
#[inline]
pub(super) fn default_max_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, MAX_WORKERS)
}

/// Worker spawn function signature matching `rune_core::task::spawn` (injectable in tests).
pub(super) type Spawner = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

fn default_spawn(name: &'static str, f: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    rune_core::task::spawn(name, f)
}

struct Job {
    cancel: Arc<AtomicBool>,
    /// Invoked with `None` to run `work`, or `Some(msg)` to fail and wake the waiting future when
    /// spawning the last remaining worker fails.
    run: Box<dyn FnOnce(Option<&str>) + Send>,
}

fn complete_slot<T>(slot: &Mutex<Slot<T>>, result: Result<T, ImageError>) {
    let waker = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.value = Some(result);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

fn fail_all_queued(queued: VecDeque<Job>, err: &str) {
    let msg = format!("failed to spawn image worker: {err}");
    for job in queued {
        if !job.cancel.load(Ordering::Acquire) {
            (job.run)(Some(&msg));
        }
    }
}

fn handle_spawn_failure(queue: &Mutex<TransformQueue>, err: &std::io::Error) {
    let stranded = {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        q.workers = q.workers.saturating_sub(1);
        if q.workers == 0 {
            std::mem::take(&mut q.pending)
        } else {
            VecDeque::new()
        }
    };
    if !stranded.is_empty() {
        fail_all_queued(stranded, &err.to_string());
    }
}

/// FIFO pending queue and active worker count for bounded image-transform execution.
pub(super) struct TransformQueue {
    pending: VecDeque<Job>,
    workers: usize,
}

impl TransformQueue {
    /// Creates an empty queue with zero active workers.
    pub(super) const fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            workers: 0,
        }
    }
}

static GLOBAL: Mutex<TransformQueue> = Mutex::new(TransformQueue::new());

fn cancel_queued(queue: &Mutex<TransformQueue>, cancel: &Arc<AtomicBool>) {
    let mut dropped = Vec::new();
    {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < q.pending.len() {
            if Arc::ptr_eq(&q.pending[i].cancel, cancel)
                || q.pending[i].cancel.load(Ordering::Acquire)
            {
                if let Some(job) = q.pending.remove(i) {
                    dropped.push(job);
                }
            } else {
                i += 1;
            }
        }
    }
    drop(dropped);
}

struct WorkerGuard {
    queue: &'static Mutex<TransformQueue>,
    cap: usize,
    spawn: Spawner,
    active: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let respawn = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.workers = q.workers.saturating_sub(1);
            if !q.pending.is_empty() && q.workers < self.cap {
                q.workers += 1;
                true
            } else {
                false
            }
        };
        if respawn {
            let queue = self.queue;
            let cap = self.cap;
            let spawn = self.spawn;
            if let Err(err) = spawn(
                "rune-image-transform",
                Box::new(move || run_worker(queue, cap, spawn)),
            ) {
                handle_spawn_failure(queue, &err);
            }
        }
    }
}

fn run_worker(queue: &'static Mutex<TransformQueue>, cap: usize, spawn: Spawner) {
    let mut guard = WorkerGuard {
        queue,
        cap,
        spawn,
        active: true,
    };
    let mut skipped = Vec::new();
    loop {
        let next = {
            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match q.pending.pop_front() {
                    Some(job) if job.cancel.load(Ordering::Acquire) => skipped.push(job),
                    other => {
                        if other.is_none() {
                            q.workers = q.workers.saturating_sub(1);
                            guard.active = false;
                        }
                        break other;
                    }
                }
            }
        };
        skipped.clear();
        let Some(job) = next else {
            return;
        };
        (job.run)(None);
    }
}

struct Slot<T> {
    value: Option<Result<T, ImageError>>,
    waker: Option<Waker>,
}

struct SpawnFuture<T> {
    queue: &'static Mutex<TransformQueue>,
    slot: Arc<Mutex<Slot<T>>>,
    cancel: Arc<AtomicBool>,
    done: bool,
}

impl<T: Unpin> Future for SpawnFuture<T> {
    type Output = Result<T, ImageError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut guard = this.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(result) = guard.value.take() {
            this.done = true;
            Poll::Ready(result)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl<T> Drop for SpawnFuture<T> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.cancel.store(true, Ordering::Release);
        {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.waker = None;
        }
        cancel_queued(self.queue, &self.cancel);
    }
}

/// Runs `work` on `queue` with at most `cap.max(1)` concurrent workers using `spawn`, passing the
/// request's cancellation flag (set to `true` if the returned future is dropped before completion).
pub(super) async fn run_in_with_spawner<T: Send + Unpin + 'static>(
    queue: &'static Mutex<TransformQueue>,
    cap: usize,
    spawn: Spawner,
    work: impl FnOnce(&AtomicBool) -> Result<T, ImageError> + Send + 'static,
) -> Result<T, ImageError> {
    let cap = cap.max(1);
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
    }));
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_slot = Arc::clone(&slot);
    let worker_cancel = Arc::clone(&cancel);
    let job = Job {
        cancel: Arc::clone(&cancel),
        run: Box::new(move |abort_msg| {
            if worker_cancel.load(Ordering::Acquire) {
                return;
            }
            let result = if let Some(msg) = abort_msg {
                Err(ImageError(msg.to_owned()))
            } else {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    work(&worker_cancel)
                })) {
                    Ok(res) => res,
                    Err(_) => Err(ImageError("image transform worker panicked".into())),
                }
            };
            if worker_cancel.load(Ordering::Acquire) {
                return;
            }
            complete_slot(&worker_slot, result);
        }),
    };
    let should_spawn = {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        q.pending.push_back(job);
        if q.workers < cap {
            q.workers += 1;
            true
        } else {
            false
        }
    };
    if should_spawn
        && let Err(err) = spawn(
            "rune-image-transform",
            Box::new(move || run_worker(queue, cap, spawn)),
        )
    {
        handle_spawn_failure(queue, &err);
    }
    SpawnFuture {
        queue,
        slot,
        cancel,
        done: false,
    }
    .await
}

/// Runs `work` on `queue` with at most `cap.max(1)` concurrent workers.
pub(super) async fn run_in<T: Send + Unpin + 'static>(
    queue: &'static Mutex<TransformQueue>,
    cap: usize,
    work: impl FnOnce(&AtomicBool) -> Result<T, ImageError> + Send + 'static,
) -> Result<T, ImageError> {
    run_in_with_spawner(queue, cap, default_spawn, work).await
}

/// Runs `work` on the process-wide bounded image-transform queue.
pub(super) async fn run<T: Send + Unpin + 'static>(
    work: impl FnOnce(&AtomicBool) -> Result<T, ImageError> + Send + 'static,
) -> Result<T, ImageError> {
    run_in(&GLOBAL, default_max_workers(), work).await
}
