mod read_worker;
#[cfg(test)]
mod wait_tests;

#[allow(unused_imports)]
pub(crate) use read_worker::*;

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    /// Parked, waiting for a submission.
    Idle,
    /// A submission arrived while parked; the worker has not entered its poll loop yet.
    Pending,
    /// The worker is inside its poll loop; `rewake` marks a submission that arrived mid-poll.
    Polling { rewake: bool },
    /// Worker exited (or failed to spawn) after dropping its poll closure and device; never poll again.
    Stopped,
}

struct WorkerState {
    signal: Signal,
    /// When true, the worker exits cleanly instead of parking in `Signal::Idle` once the current
    /// poll observes `PollStatus::QueueEmpty` with no pending rewake.
    exit_when_idle: bool,
    /// When true, immediate shutdown was requested (or the worker is unwinding/exiting); `run_loop`
    /// returns promptly and only `ExitGuard::drop` transitions `signal` to `Signal::Stopped` after
    /// dropping `poll` and its `Device`.
    stop_requested: bool,
}

struct Shared {
    state: Mutex<WorkerState>,
    condvar: Condvar,
}

/// Coalesced wakeup handle for [`CompletionWorker`]. Holding a clone (for example inside a GPU
/// completion callback) never prevents [`CompletionWorker::stop`] from joining the thread.
#[derive(Clone)]
pub(crate) struct CompletionWake {
    shared: Arc<Shared>,
}

impl CompletionWake {
    /// Wakes the completion worker for a new submission, cancelling any pending idle retirement.
    pub(crate) fn wake(&self) {
        self.wake_inner(true);
    }

    /// Wakes the completion worker from an in-flight GPU completion callback (e.g. a deferred
    /// timestamp resolve) so it drains the follow-up work WITHOUT cancelling a pending
    /// `exit_when_idle` retirement request.
    pub(crate) fn wake_for_callback(&self) {
        self.wake_inner(false);
    }

    fn wake_inner(&self, clear_exit: bool) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.stop_requested {
            return;
        }
        match state.signal {
            Signal::Idle => {
                if clear_exit {
                    state.exit_when_idle = false;
                }
                state.signal = Signal::Pending;
                self.shared.condvar.notify_one();
            }
            Signal::Polling { rewake: false } => {
                if clear_exit {
                    state.exit_when_idle = false;
                }
                state.signal = Signal::Polling { rewake: true };
                self.shared.condvar.notify_one();
            }
            Signal::Polling { rewake: true } | Signal::Pending => {
                if clear_exit {
                    state.exit_when_idle = false;
                }
            }
            Signal::Stopped => {}
        }
    }

    /// Waits until `CompletionWorker::stop` (or worker exit) has requested shutdown.
    #[cfg(test)]
    pub(crate) fn wait_stopping(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.stop_requested && state.signal != Signal::Stopped {
            state = self
                .shared
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until worker exit (`ExitGuard::drop`) has dropped the poll closure/device and
    /// transitioned the signal to `Stopped`.
    #[cfg(test)]
    pub(crate) fn wait_stopped(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.signal != Signal::Stopped {
            state = self
                .shared
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Work a completion callback has to submit, parked until it may be. A callback runs on
/// whichever thread polls the device, usually the completion thread, and a submission from
/// there that lands while the window's thread configures a surface makes wgpu refuse the
/// configuration (`rune_gpu::configure`). So nothing is submitted from a callback directly: it
/// parks the work here and flushes, and what a configure kept back the completion thread
/// flushes once the configure is done.
pub(crate) struct Parked<T> {
    waiting: Mutex<Vec<T>>,
}

impl<T> Default for Parked<T> {
    fn default() -> Self {
        Self {
            waiting: Mutex::new(Vec::new()),
        }
    }
}

impl<T> Parked<T> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub(crate) fn park(&self, work: T) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(work);
    }

    /// Hands everything parked to `submit`, in the order it was parked, unless `gate` says a
    /// surface is being configured. True when nothing is left parked.
    pub(crate) fn flush(
        &self,
        gate: &rune_gpu::configure::Gate,
        submit: impl FnOnce(Vec<T>),
    ) -> bool {
        if self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return true;
        }
        gate.try_submit(|| {
            let work = std::mem::take(&mut *self.waiting.lock().unwrap_or_else(|e| e.into_inner()));
            if !work.is_empty() {
                submit(work);
            }
        })
        .is_some()
    }
}

/// A frame's timestamp resolve and the queue it goes to, held weakly: a renderer that is gone
/// resolves nothing.
pub(crate) type Resolve = (std::sync::Weak<rune_gpu::Queue>, rune_gpu::CommandBuffer);

impl Parked<Resolve> {
    /// Submits the parked resolves unless a surface is being configured; true when none is left.
    pub(crate) fn submit(&self) -> bool {
        self.flush(rune_gpu::configure::gate(), |resolves| {
            for (queue, resolve) in resolves {
                if let Some(queue) = queue.upgrade() {
                    queue.submit([resolve]);
                }
            }
        })
    }
}

/// Marks the worker `Stopped` on every thread exit path (normal stop, lost device, or panic
/// unwind) so no waiter can hang.
struct ExitGuard(Arc<Shared>);

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.stop_requested = true;
        state.signal = Signal::Stopped;
        self.0.condvar.notify_all();
    }
}

/// Background thread that polls a `rune_gpu::Device` after video submissions so completion callbacks
/// fire even after the window goes idle, and stops cleanly before the device is torn down.
pub(crate) struct CompletionWorker {
    wake: CompletionWake,
    thread: Option<JoinHandle<()>>,
    worker_tid: Option<ThreadId>,
}

/// How long a blocking Vulkan completion wait blocks before re-checking whether shutdown was
/// requested; only hit if the GPU hangs. Matches Vulkan's internal drain timeout.
#[cfg(any(target_os = "linux", target_os = "android", test))]
const VULKAN_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

#[inline]
fn completion_poll_type(blocking_wait: bool, resolves_submitted: bool) -> rune_gpu::PollType {
    #[cfg(any(target_os = "linux", target_os = "android", test))]
    if blocking_wait && resolves_submitted {
        return rune_gpu::PollType::Wait {
            submission_index: None,
            timeout: Some(VULKAN_WAIT_TIMEOUT),
        };
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", test)))]
    let _ = (blocking_wait, resolves_submitted);
    rune_gpu::PollType::Poll
}

fn supports_blocking_completion_wait(device: &rune_gpu::Device) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Rune's Vulkan backend copies the timeline semaphore or pins fences under `sync.state`
        // and releases all locks before `vkWaitSemaphores` / `vkWaitForFences`, so blocking here
        // never contends with `queue.submit` or `queue.present`. Skip on `NoopDevice` under
        // `test-gpu-noop` (where `try_raw_vk_device()` is `None` and `PollType::Wait` always
        // reports `WaitSucceeded` instead of `QueueEmpty`).
        device.try_raw_vk_device().is_some()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = device;
        false
    }
}

impl CompletionWorker {
    /// Polls (or on Vulkan, blocks until the latest submission completes on) `device` after each
    /// wakeup, and submits the resolves a surface configure kept back (`Parked`) once it may:
    /// while one is still parked the device counts as busy and polls non-blockingly, so the
    /// worker comes back for it instead of going idle or blocking past the configure.
    pub(crate) fn spawn(device: rune_gpu::Device, resolves: Arc<Parked<Resolve>>) -> Self {
        let blocking_wait = supports_blocking_completion_wait(&device);
        Self::spawn_with(move || {
            let submitted = resolves.submit();
            let poll_type = completion_poll_type(blocking_wait, submitted);
            let status = rune_gpu::health::poll(&device, poll_type)?;
            Ok(if submitted {
                status
            } else {
                rune_gpu::PollStatus::Poll
            })
        })
    }

    pub(crate) fn spawn_with(
        #[allow(unused_mut)]
        mut poll: impl FnMut() -> Result<rune_gpu::PollStatus, rune_gpu::health::PollFailed>
        + Send
        + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(WorkerState {
                signal: Signal::Idle,
                exit_when_idle: false,
                stop_requested: false,
            }),
            condvar: Condvar::new(),
        });
        let worker_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("rune-video-completion".into())
            .spawn(move || {
                // Declared first so `poll` (and the `rune_gpu::Device` it owns) drops before
                // `ExitGuard::drop` transitions to `Stopped` and notifies waiters, on both
                // normal exit and panic unwind.
                let _exit = ExitGuard(worker_shared.clone());
                let mut poll = poll;
                run_loop(&worker_shared, &mut poll);
                drop(poll);
            });
        Self::from_spawn_result(shared, spawned)
    }

    #[cfg(test)]
    pub(crate) fn from_spawn_result_for_test(spawned: std::io::Result<JoinHandle<()>>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(WorkerState {
                signal: Signal::Idle,
                exit_when_idle: false,
                stop_requested: false,
            }),
            condvar: Condvar::new(),
        });
        Self::from_spawn_result(shared, spawned)
    }

    fn from_spawn_result(shared: Arc<Shared>, spawned: std::io::Result<JoinHandle<()>>) -> Self {
        let (thread, worker_tid) = match spawned {
            Ok(thread) => {
                let tid = thread.thread().id();
                (Some(thread), Some(tid))
            }
            Err(err) => {
                static LOGGED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    eprintln!("rune: couldn't spawn video completion thread: {err}");
                }
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.stop_requested = true;
                state.signal = Signal::Stopped;
                shared.condvar.notify_all();
                (None, None)
            }
        };
        Self {
            wake: CompletionWake { shared },
            thread,
            worker_tid,
        }
    }

    pub(crate) fn wake(&self) {
        self.wake.wake();
    }

    /// Wakes the worker if it is still live; returns `false` if shutdown was requested or the
    /// thread has already stopped.
    pub(crate) fn try_wake(&self) -> bool {
        let mut state = self
            .wake
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.stop_requested {
            return false;
        }
        match state.signal {
            Signal::Idle => {
                state.exit_when_idle = false;
                state.signal = Signal::Pending;
                self.wake.shared.condvar.notify_one();
                true
            }
            Signal::Polling { rewake: false } => {
                state.exit_when_idle = false;
                state.signal = Signal::Polling { rewake: true };
                self.wake.shared.condvar.notify_one();
                true
            }
            Signal::Polling { rewake: true } | Signal::Pending => {
                state.exit_when_idle = false;
                true
            }
            Signal::Stopped => false,
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.wake
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .signal
            == Signal::Stopped
    }

    fn is_exiting(&self) -> bool {
        let state = self
            .wake
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.stop_requested || state.signal == Signal::Stopped
    }

    /// Requests immediate exit for an idle/stopped worker (returning `true` so the caller can
    /// stop/join it without blocking), or marks an active worker to exit once its queue drains.
    pub(crate) fn request_exit_when_idle(&self) -> bool {
        let mut state = self
            .wake
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if state.stop_requested || state.signal == Signal::Stopped {
            return true;
        }
        match state.signal {
            Signal::Idle => {
                state.stop_requested = true;
                self.wake.shared.condvar.notify_all();
                true
            }
            Signal::Pending | Signal::Polling { .. } => {
                state.exit_when_idle = true;
                false
            }
            Signal::Stopped => true,
        }
    }

    /// Drops the `JoinHandle` without joining (`pthread_detach` on Unix so the OS/glibc can reap
    /// the thread and its stack once the thread exits). `Self::stop` still fences on
    /// `Signal::Stopped` via `Self::worker_tid` before device teardown.
    pub(crate) fn detach_handle(&mut self) {
        drop(self.thread.take());
    }

    #[cfg(test)]
    pub(crate) fn has_join_handle(&self) -> bool {
        self.thread.is_some()
    }

    pub(crate) fn waker(&self) -> CompletionWake {
        self.wake.clone()
    }

    /// Waits until the worker has taken a pending wakeup and entered its polling loop (or
    /// stopped).
    #[cfg(test)]
    pub(crate) fn wait_polling(&self) {
        let mut state = self
            .wake
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while state.signal == Signal::Pending && !state.stop_requested {
            state = self
                .wake
                .shared
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Signals the worker to stop and waits until it exits (joining its handle, or waiting on
    /// `Signal::Stopped` after `detach_handle`) so no poll can race device teardown.
    /// Idempotent, unwind-safe, and safe if dropped from a callback running on the worker thread
    /// itself (in which case it signals stop without self-joining or self-waiting).
    pub(crate) fn stop(&mut self) {
        {
            let mut state = self
                .wake
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.stop_requested = true;
            self.wake.shared.condvar.notify_all();
        }
        let current = std::thread::current().id();
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != current {
                handle.join().ok();
            }
        } else if self.worker_tid.is_some_and(|id| id != current) {
            let mut state = self
                .wake
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while state.signal != Signal::Stopped {
                state = self
                    .wake
                    .shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

impl Drop for CompletionWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lazily-spawned [`CompletionWorker`] slot. Spawns `"rune-video-completion"` only on the first
/// [`Self::wake`] or [`Self::waker`] call, and stops/joins the idle worker on
/// [`Self::retire_when_idle`], [`Self::stop`], or [`Drop`].
pub(crate) struct CompletionSlot {
    device: rune_gpu::Device,
    resolves: Arc<Parked<Resolve>>,
    worker: Mutex<Option<CompletionWorker>>,
}

impl CompletionSlot {
    pub(crate) fn new(device: rune_gpu::Device, resolves: Arc<Parked<Resolve>>) -> Self {
        Self {
            device,
            resolves,
            worker: Mutex::new(None),
        }
    }

    pub(crate) fn wake(&self) {
        let dead = {
            let mut slot = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(worker) = slot.as_ref()
                && worker.try_wake()
            {
                return;
            }
            let prev = slot.take();
            let next = CompletionWorker::spawn(self.device.clone(), self.resolves.clone());
            next.wake();
            *slot = Some(next);
            prev
        };
        drop(dead);
    }

    pub(crate) fn waker(&self) -> CompletionWake {
        let (waker, dead) = {
            let mut slot = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(worker) = slot.as_ref()
                && !worker.is_exiting()
            {
                return worker.waker();
            }
            let prev = slot.take();
            let next = CompletionWorker::spawn(self.device.clone(), self.resolves.clone());
            let waker = next.waker();
            *slot = Some(next);
            (waker, prev)
        };
        drop(dead);
        waker
    }

    /// Stops and joins the completion thread when idle (or prunes an already-stopped slot), or
    /// marks an in-flight poll to exit on `QueueEmpty` and detaches its `JoinHandle` so the
    /// OS/glibc can reap the thread and its stack once it exits.
    pub(crate) fn retire_when_idle(&self) {
        let to_stop = {
            let mut slot = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            let take = match slot.as_mut() {
                Some(worker) if worker.is_stopped() || worker.request_exit_when_idle() => true,
                Some(worker) => {
                    worker.detach_handle();
                    false
                }
                None => false,
            };
            if take { slot.take() } else { None }
        };
        if let Some(mut worker) = to_stop {
            worker.stop();
        }
    }

    pub(crate) fn stop(&mut self) {
        let worker = self
            .worker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut worker) = worker {
            worker.stop();
        }
    }

    pub(crate) fn is_spawned(&self) -> bool {
        self.worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| !w.is_stopped())
    }

    #[cfg(test)]
    pub(crate) fn wait_polling(&self) {
        let shared = {
            let slot = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            slot.as_ref().map(|w| w.wake.shared.clone())
        };
        if let Some(shared) = shared {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.signal == Signal::Pending && !state.stop_requested {
                state = shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

impl Drop for CompletionSlot {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Explicit polling backoff tier while GPU work remains in flight (`1 ms -> 4 ms -> 8 ms`),
/// avoiding continuous 1 kHz `device.poll(Poll)` lock contention on D3D12 while still retiring
/// quick completions within 1 ms of a fresh wakeup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BackoffState {
    #[default]
    Fast1Ms,
    Medium4Ms,
    Slow8Ms,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackoffEvent {
    /// Fresh wakeup from `Idle` or a `QueueEmpty` rewake boundary.
    Reset,
    /// `device.poll(Poll)` observed GPU work still in flight.
    BusyPoll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackoffEffect {
    None,
    Sleep(Duration),
}

#[inline]
pub(crate) fn step_backoff(state: &mut BackoffState, event: BackoffEvent) -> BackoffEffect {
    match (*state, event) {
        (_, BackoffEvent::Reset) => {
            *state = BackoffState::Fast1Ms;
            BackoffEffect::None
        }
        (BackoffState::Fast1Ms, BackoffEvent::BusyPoll) => {
            *state = BackoffState::Medium4Ms;
            BackoffEffect::Sleep(Duration::from_millis(1))
        }
        (BackoffState::Medium4Ms, BackoffEvent::BusyPoll) => {
            *state = BackoffState::Slow8Ms;
            BackoffEffect::Sleep(Duration::from_millis(4))
        }
        (BackoffState::Slow8Ms, BackoffEvent::BusyPoll) => {
            BackoffEffect::Sleep(Duration::from_millis(8))
        }
    }
}

fn run_loop(
    shared: &Shared,
    poll: &mut impl FnMut() -> Result<rune_gpu::PollStatus, rune_gpu::health::PollFailed>,
) {
    // On Vulkan (`PollType::Wait`), `wait_for_serial_fence_only` releases all sync locks before
    // `vkWaitSemaphores` / `vkWaitForFences`, so waiting does not contend with `queue.submit` or
    // `queue.present`: `WaitSucceeded` immediately waits on newer submissions without sleeping,
    // and `PollError::Timeout` (hit only on a GPU hang) re-checks `stop_requested` before waiting
    // again. Non-Vulkan backends and parked resolves waiting out a surface configure use
    // non-blocking `PollType::Poll` with 1 -> 4 -> 8 ms condvar backoff.
    // Wakeups are coalesced; the final frame still completes after the window goes idle.
    // A lost device's work never finishes: the worker stops rather than poll or wait forever.
    let mut backoff = BackoffState::default();
    loop {
        {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.signal == Signal::Idle && !state.stop_requested {
                state = shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if state.stop_requested || state.signal == Signal::Stopped {
                return;
            }
            match state.signal {
                Signal::Pending => {
                    state.signal = Signal::Polling { rewake: false };
                    shared.condvar.notify_all();
                }
                Signal::Polling { .. } | Signal::Idle | Signal::Stopped => unreachable!(),
            }
        }
        let _ = step_backoff(&mut backoff, BackoffEvent::Reset);
        loop {
            match poll() {
                Ok(rune_gpu::PollStatus::QueueEmpty) => {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.stop_requested || state.signal == Signal::Stopped {
                        return;
                    }
                    match state.signal {
                        Signal::Polling { rewake: true } => {
                            state.signal = Signal::Polling { rewake: false };
                            drop(state);
                            let _ = step_backoff(&mut backoff, BackoffEvent::Reset);
                        }
                        Signal::Polling { rewake: false } => {
                            if state.exit_when_idle {
                                state.stop_requested = true;
                                return;
                            }
                            state.signal = Signal::Idle;
                            break;
                        }
                        Signal::Idle | Signal::Pending | Signal::Stopped => unreachable!(),
                    }
                }
                Ok(rune_gpu::PollStatus::WaitSucceeded)
                | Err(rune_gpu::health::PollFailed::Wait(rune_gpu::PollError::Timeout)) => {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.stop_requested || state.signal == Signal::Stopped {
                        return;
                    }
                    match state.signal {
                        Signal::Polling { rewake: true } => {
                            state.signal = Signal::Polling { rewake: false };
                        }
                        Signal::Polling { rewake: false } => {}
                        Signal::Idle | Signal::Pending | Signal::Stopped => unreachable!(),
                    }
                    drop(state);
                    let _ = step_backoff(&mut backoff, BackoffEvent::Reset);
                }
                Ok(rune_gpu::PollStatus::Poll) => {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.stop_requested || state.signal == Signal::Stopped {
                        return;
                    }
                    match state.signal {
                        Signal::Polling { rewake: true } => {
                            state.signal = Signal::Polling { rewake: false };
                            drop(state);
                            let _ = step_backoff(&mut backoff, BackoffEvent::Reset);
                            continue;
                        }
                        Signal::Polling { rewake: false } => {}
                        Signal::Idle | Signal::Pending | Signal::Stopped => unreachable!(),
                    }
                    let BackoffEffect::Sleep(wait_for) =
                        step_backoff(&mut backoff, BackoffEvent::BusyPoll)
                    else {
                        unreachable!()
                    };
                    let (mut state, _) = shared
                        .condvar
                        .wait_timeout_while(state, wait_for, |s| {
                            !s.stop_requested
                                && matches!(s.signal, Signal::Polling { rewake: false })
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    if state.stop_requested || state.signal == Signal::Stopped {
                        return;
                    }
                    match state.signal {
                        Signal::Polling { rewake: true } => {
                            state.signal = Signal::Polling { rewake: false };
                            drop(state);
                            let _ = step_backoff(&mut backoff, BackoffEvent::Reset);
                        }
                        Signal::Polling { rewake: false } => {}
                        Signal::Idle | Signal::Pending | Signal::Stopped => unreachable!(),
                    }
                }
                Err(_) => {
                    shared
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .stop_requested = true;
                    return;
                }
            }
        }
    }
}
