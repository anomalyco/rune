#![forbid(unsafe_code)]

//! Reusable restartable idle-retiring worker slot shared by the system clipboard worker
//! (`rune-clipboard`) and the Linux primary-selection fallback worker (`rune-primary`).

use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use rune_core::time::Instant;

/// Classifies a queued message for [`RetireContext::try_retire`] so idle-retirement draining stays
/// generic over each worker's request enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlMsg {
    /// Wake-only ping (discarded while draining before retirement).
    Wake,
    /// Shutdown signal (exits the worker immediately).
    Shutdown,
    /// Real work item (aborts retirement and returns the item for processing).
    Work,
}

/// Result of [`RetireContext::try_retire`].
#[allow(clippy::large_enum_variant, reason = "consumed immediately on the worker thread")]
pub enum RetireOutcome<R> {
    /// The worker retired cleanly (slot cleared and `JoinHandle` detached) or received shutdown.
    Exit,
    /// Keep-alive changed or deadline has not elapsed yet; stay running.
    Stay,
    /// A real request arrived before retirement; handle it before looping again.
    Request(R),
}

struct RunningWorker<R> {
    id: u64,
    sender: mpsc::Sender<R>,
    handle: std::thread::JoinHandle<()>,
    completed: mpsc::Receiver<()>,
}

struct SlotState<R> {
    worker: Option<RunningWorker<R>>,
    keep_alive: Option<Duration>,
    next_id: u64,
    active_threads: usize,
    #[cfg(test)]
    spawn_count: u64,
}

struct SlotInner<R> {
    state: Mutex<SlotState<R>>,
    exited: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct ExitGuard<R>(Arc<SlotInner<R>>);
impl<R> Drop for ExitGuard<R> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.active_threads = state.active_threads.saturating_sub(1);
        if state.active_threads == 0 {
            self.0.exited.notify_all();
        }
    }
}

/// Context passed to a [`RetireSlot`] worker thread for race-free idle retirement and wakeups.
pub struct RetireContext<R: Send + 'static> {
    id: u64,
    inner: Arc<SlotInner<R>>,
    wake_sender: mpsc::Sender<R>,
}

impl<R: Send + 'static> RetireContext<R> {
    /// Cloned sender targeting this worker instance (used by backend ownership-loss wake hooks).
    pub fn wake_sender(&self) -> mpsc::Sender<R> {
        self.wake_sender.clone()
    }

    /// Current keep-alive duration stored on the slot.
    pub fn keep_alive(&self) -> Option<Duration> {
        lock(&self.inner.state).keep_alive
    }

    /// Atomically checks the channel and revalidates the active keep-alive policy under the slot
    /// lock (`resolve_keep_alive` receives the slot's current `keep_alive`), detaching our own
    /// `JoinHandle` on retirement so exiting threads release OS resources immediately.
    pub fn try_retire(
        &self,
        recv: &mpsc::Receiver<R>,
        idle_since: Instant,
        resolve_keep_alive: impl FnOnce(Option<Duration>) -> Option<Duration>,
        classify: impl Fn(&R) -> ControlMsg,
    ) -> RetireOutcome<R> {
        let mut state = lock(&self.inner.state);
        loop {
            match recv.try_recv() {
                Ok(req) => match classify(&req) {
                    ControlMsg::Wake => continue,
                    ControlMsg::Shutdown => return RetireOutcome::Exit,
                    ControlMsg::Work => return RetireOutcome::Request(req),
                },
                Err(mpsc::TryRecvError::Disconnected) => return RetireOutcome::Exit,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if state.worker.as_ref().is_none_or(|w| w.id != self.id) {
            return RetireOutcome::Exit;
        }
        let keep_alive = resolve_keep_alive(state.keep_alive);
        let Some(due) = keep_alive.and_then(|d| idle_since.checked_add(d)) else {
            return RetireOutcome::Stay;
        };
        if rune_core::time::now() < due {
            return RetireOutcome::Stay;
        }
        let retired = state.worker.take();
        drop(state);
        // Dropping `RunningWorker` detaches our `JoinHandle` so thread resources reclaim on exit.
        drop(retired);
        RetireOutcome::Exit
    }
}

type WorkerFn<R> = Box<dyn FnOnce(mpsc::Receiver<R>, RetireContext<R>) + Send>;
type SpawnFactory<R> = Arc<dyn Fn() -> WorkerFn<R> + Send + Sync>;

/// Lazy, restartable single-worker slot that spawns a named thread on first request, retires it
/// cleanly after idle keep-alive, and joins with a 250 ms shutdown bound.
pub struct RetireSlot<R: Send + 'static> {
    inner: Arc<SlotInner<R>>,
    thread_name: &'static str,
    /// When `Some(msg)`, any attempt to spawn a real OS worker panics with `msg` (callers pass
    /// `cfg!(test)` evaluated in their own crate so downstream test isolation holds even when
    /// `rune-transfer` itself is compiled without `cfg(test)`).
    forbid_spawn: Option<&'static str>,
    make_run: SpawnFactory<R>,
}

impl<R: Send + 'static> RetireSlot<R> {
    /// Creates a new idle-retiring worker slot.
    pub fn new(
        thread_name: &'static str,
        forbid_spawn: Option<&'static str>,
        run: impl Fn(mpsc::Receiver<R>, RetireContext<R>) + Send + Sync + 'static,
    ) -> Self {
        let run = Arc::new(run);
        Self::with_factory(thread_name, forbid_spawn, move || {
            let run = Arc::clone(&run);
            move |recv, ctx| run(recv, ctx)
        })
    }

    /// Creates a slot whose `make_run` factory executes synchronously under the slot lock right
    /// before each worker thread spawns, letting callers snapshot per-spawn state before the
    /// triggering request is enqueued.
    pub(crate) fn with_factory<F, W>(
        thread_name: &'static str,
        forbid_spawn: Option<&'static str>,
        make_run: F,
    ) -> Self
    where
        F: Fn() -> W + Send + Sync + 'static,
        W: FnOnce(mpsc::Receiver<R>, RetireContext<R>) + Send + 'static,
    {
        Self {
            inner: Arc::new(SlotInner {
                state: Mutex::new(SlotState {
                    worker: None,
                    keep_alive: None,
                    next_id: 1,
                    active_threads: 0,
                    #[cfg(test)]
                    spawn_count: 0,
                }),
                exited: Condvar::new(),
            }),
            thread_name,
            forbid_spawn,
            make_run: Arc::new(move || {
                let run_once: WorkerFn<R> = Box::new(make_run());
                run_once
            }),
        }
    }

    fn ensure_worker_locked(&self, state: &mut SlotState<R>) -> Option<mpsc::Sender<R>> {
        if let Some(worker) = &state.worker {
            return Some(worker.sender.clone());
        }
        if let Some(msg) = self.forbid_spawn {
            panic!("{msg}");
        }
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1).max(1);
        let (sender, recv) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let run_once = (self.make_run)();
        let wake_sender = sender.clone();
        let handle = std::thread::Builder::new()
            .name(self.thread_name.into())
            .spawn(move || {
                let _exit = ExitGuard(Arc::clone(&inner));
                run_once(recv, RetireContext { id, inner: Arc::clone(&inner), wake_sender });
                done.send(()).ok();
            })
            .ok()?;
        state.active_threads += 1;
        #[cfg(test)]
        {
            state.spawn_count += 1;
        }
        let tx = sender.clone();
        state.worker = Some(RunningWorker { id, sender, handle, completed });
        Some(tx)
    }

    /// Ensures the worker is running and invokes `f` with its sender while holding the slot lock.
    pub fn with_sender<T>(&self, f: impl FnOnce(Option<&mpsc::Sender<R>>) -> T) -> T {
        let mut state = lock(&self.inner.state);
        let sender = self.ensure_worker_locked(&mut state);
        f(sender.as_ref())
    }

    /// Invokes `f` with the existing worker's sender (if running) while holding the slot lock,
    /// without spawning a thread.
    pub fn with_existing_sender<T>(&self, f: impl FnOnce(Option<&mpsc::Sender<R>>) -> T) -> T {
        let state = lock(&self.inner.state);
        f(state.worker.as_ref().map(|w| &w.sender))
    }

    /// Sends `request`, spawning the worker if idle/stopped. Returns `Err(request)` without
    /// dropping `request` if the OS refused a thread or the channel disconnected, so callers can
    /// settle failure callbacks cleanly outside the slot lock.
    pub fn send(&self, request: R) -> Result<(), R> {
        self.with_sender(|sender| match sender {
            Some(tx) => tx.send(request).map_err(|err| err.0),
            None => Err(request),
        })
    }

    /// Sends `request` only if a worker thread is currently active.
    pub fn send_if_running(&self, request: R) {
        self.with_existing_sender(|sender| {
            if let Some(tx) = sender {
                tx.send(request).ok();
            }
        });
    }

    /// Updates the slot's idle keep-alive and wakes a running worker with `wake_msg`.
    pub fn set_keep_alive(&self, keep_alive: Option<Duration>, wake_msg: R) {
        let mut state = lock(&self.inner.state);
        if state.keep_alive == keep_alive {
            return;
        }
        state.keep_alive = keep_alive;
        if let Some(worker) = &state.worker {
            worker.sender.send(wake_msg).ok();
        }
    }

    /// Returns the slot's configured idle keep-alive.
    pub fn keep_alive(&self) -> Option<Duration> {
        lock(&self.inner.state).keep_alive
    }

    /// Stops the active worker (if any) with `shutdown_msg`, waiting up to 250 ms for clean exit
    /// so a hung OS owner never blocks application shutdown.
    pub fn shutdown(&self, shutdown_msg: R) {
        self.shutdown_with_timeout(shutdown_msg, Duration::from_millis(250));
    }

    /// Stops the active worker (if any) with `shutdown_msg`, waiting up to `timeout` for clean
    /// exit so a hung OS owner never blocks application shutdown.
    pub fn shutdown_with_timeout(&self, shutdown_msg: R, timeout: Duration) {
        let timeout = timeout.min(Duration::from_secs(3600));
        let running = lock(&self.inner.state).worker.take();
        if let Some(worker) = running {
            worker.sender.send(shutdown_msg).ok();
            if worker.completed.recv_timeout(timeout).is_ok() {
                worker.handle.join().ok();
            }
            return;
        }
        let now = rune_core::time::now();
        let deadline = now.checked_add(timeout).unwrap_or(now);
        let mut state = lock(&self.inner.state);
        while state.active_threads > 0 {
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                break;
            }
            state = self.inner.exited.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Like [`shutdown_with_timeout`](Self::shutdown_with_timeout), invoking `pump` between short
    /// wait slices so a main-thread caller can service queued worker callbacks (such as macOS
    /// `NSPasteboard` teardown/secret-wipe jobs) without deadlocking until `timeout`.
    #[cfg(target_os = "macos")]
    pub(crate) fn shutdown_with_pump(
        &self,
        shutdown_msg: R,
        timeout: Duration,
        mut pump: impl FnMut(),
    ) {
        const SLICE: Duration = Duration::from_millis(2);
        let timeout = timeout.min(Duration::from_secs(3600));
        let running = lock(&self.inner.state).worker.take();
        let now = rune_core::time::now();
        let deadline = now.checked_add(timeout).unwrap_or(now);
        if let Some(worker) = running {
            worker.sender.send(shutdown_msg).ok();
            loop {
                pump();
                let remaining = deadline.saturating_duration_since(rune_core::time::now());
                if remaining.is_zero() {
                    if worker.completed.try_recv().is_ok() {
                        worker.handle.join().ok();
                    }
                    break;
                }
                match worker.completed.recv_timeout(remaining.min(SLICE)) {
                    Ok(()) => {
                        worker.handle.join().ok();
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            return;
        }
        loop {
            pump();
            let state = lock(&self.inner.state);
            if state.active_threads == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                break;
            }
            drop(
                self.inner
                    .exited
                    .wait_timeout(state, remaining.min(SLICE))
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }

    /// Whether a worker thread is currently registered in this slot.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android"))))), allow(dead_code))]
    pub fn is_running(&self) -> bool {
        lock(&self.inner.state).worker.is_some()
    }

    #[cfg(test)]
    pub(crate) fn active_threads(&self) -> usize {
        lock(&self.inner.state).active_threads
    }

    #[cfg(test)]
    pub(crate) fn spawn_count(&self) -> u64 {
        lock(&self.inner.state).spawn_count
    }

    #[cfg(test)]
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = rune_core::time::now() + timeout;
        let mut state = lock(&self.inner.state);
        while state.active_threads > 0 {
            let remaining = deadline.saturating_duration_since(rune_core::time::now());
            if remaining.is_zero() {
                return false;
            }
            state = self.inner.exited.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}