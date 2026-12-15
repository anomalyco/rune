//! Lazily-spawned off-UI-thread readiness waiter for deferred producer acquire fences.

use super::super::{Frame, NativeSurface};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;

/// Non-blocking or bounded-timeout outcome of probing one deferred producer fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PollStatus {
    Pending,
    Ready,
    Failed(String),
}

/// Platform or test callback polling a deferred producer fence for up to `timeout_ms`.
pub(crate) type WaitStep = Box<dyn FnMut(u32) -> PollStatus + Send>;

/// Result of attempting to import a frame whose producer fence may require off-UI-thread deferral.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows"))]
pub(crate) enum ImportStep<T> {
    Ready(T),
    Deferred(WaitStep),
}

struct WaitJob {
    surface_key: usize,
    frame_ptr: usize,
    frame: Weak<Frame>,
    surface: NativeSurface,
    step: WaitStep,
}

#[derive(Default)]
struct WaiterState {
    jobs: VecDeque<WaitJob>,
    /// Most recent `frame_ptr` actively being polled off-lock so duplicate `watch` calls for the
    /// same deferred frame are coalesced without spawning duplicate jobs.
    in_flight: Option<(usize, usize)>,
    stopped: bool,
}

struct WaiterShared {
    state: Mutex<WaiterState>,
    wake: Condvar,
}

/// Single lazily-spawned background worker that waits on deferred [`ProducerFence`]s off the UI
/// thread. Zero threads are spawned until a frame actually defers.
///
/// Holds only [`Weak<Frame>`] references so superseded, cleared, or dropped frames release their
/// backing handles and fire `on_release` immediately without waiting for an unsignaled fence.
#[derive(Default)]
pub(crate) struct DeferredWaiter {
    shared: Option<Arc<WaiterShared>>,
    thread: Option<JoinHandle<()>>,
}

impl DeferredWaiter {
    /// Starts waiting on `frame` for `surface_key` unless that exact `Arc<Frame>` is already being
    /// watched. Replaces any earlier deferred wait for the same `surface_key`.
    pub(crate) fn watch(
        &mut self,
        surface_key: usize,
        surface: NativeSurface,
        frame: &Arc<Frame>,
        step: WaitStep,
    ) {
        let frame_ptr = Arc::as_ptr(frame).addr();
        if let Some(shared) = &self.shared {
            let mut st = shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.stopped {
                return;
            }
            if st.in_flight == Some((surface_key, frame_ptr))
                || st.jobs.iter().any(|j| {
                    j.surface_key == surface_key
                        && j.frame_ptr == frame_ptr
                        && j.frame.strong_count() > 0
                })
            {
                return;
            }
            st.jobs.retain(|j| j.surface_key != surface_key);
            st.jobs.push_back(WaitJob {
                surface_key,
                frame_ptr,
                frame: Arc::downgrade(frame),
                surface,
                step,
            });
            shared.wake.notify_one();
            return;
        }
        let shared = Arc::new(WaiterShared {
            state: Mutex::new(WaiterState {
                jobs: VecDeque::from([WaitJob {
                    surface_key,
                    frame_ptr,
                    frame: Arc::downgrade(frame),
                    surface,
                    step,
                }]),
                in_flight: None,
                stopped: false,
            }),
            wake: Condvar::new(),
        });
        let worker_shared = shared.clone();
        match std::thread::Builder::new()
            .name("rune-fence-wait".into())
            .spawn(move || run_waiter(worker_shared))
        {
            Ok(handle) => {
                self.shared = Some(shared);
                self.thread = Some(handle);
            }
            Err(_) => {
                // If the OS cannot spawn a thread, immediately wake the surface so the caller
                // can retry on the next turn without leaking the job.
                let dropped = {
                    let mut st =
                        shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    std::mem::take(&mut st.jobs)
                };
                for job in dropped {
                    if let Some(frame) = job.frame.upgrade() {
                        job.surface.note_fence_ready(&frame);
                    }
                }
            }
        }
    }

    pub(crate) fn cancel(&mut self, surface_key: usize) {
        let Some(shared) = &self.shared else {
            return;
        };
        let removed = {
            let mut st = shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut out = Vec::new();
            let mut i = 0;
            while i < st.jobs.len() {
                if st.jobs[i].surface_key == surface_key {
                    if let Some(job) = st.jobs.remove(i) {
                        out.push(job);
                    }
                } else {
                    i += 1;
                }
            }
            out
        };
        drop(removed);
    }

    pub(crate) fn retain_surfaces(&mut self, mut keep: impl FnMut(usize) -> bool) {
        let Some(shared) = &self.shared else {
            return;
        };
        let removed = {
            let mut st = shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut out = Vec::new();
            let mut i = 0;
            while i < st.jobs.len() {
                if keep(st.jobs[i].surface_key) {
                    i += 1;
                } else if let Some(job) = st.jobs.remove(i) {
                    out.push(job);
                }
            }
            out
        };
        drop(removed);
    }

    pub(crate) fn clear(&mut self) {
        let Some(shared) = &self.shared else {
            return;
        };
        let removed = {
            let mut st = shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut st.jobs)
        };
        drop(removed);
    }

    /// True when no deferred fence wait is queued or in flight (including when no waiter thread
    /// has been spawned).
    pub(crate) fn is_idle(&self) -> bool {
        let Some(shared) = &self.shared else {
            return true;
        };
        let st = shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.in_flight.is_none() && !st.jobs.iter().any(|j| j.frame.strong_count() > 0)
    }

    pub(crate) fn stop(&mut self) {
        if let Some(shared) = self.shared.take() {
            let removed = {
                let mut st =
                    shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.stopped = true;
                std::mem::take(&mut st.jobs)
            };
            drop(removed);
            shared.wake.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            drop(handle.join());
        }
    }

    #[cfg(test)]
    pub(crate) fn is_spawned(&self) -> bool {
        self.thread.is_some()
    }
}

impl Drop for DeferredWaiter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_waiter(shared: Arc<WaiterShared>) {
    loop {
        let (mut job, slice_ms) = {
            let mut st = shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.in_flight = None;
            loop {
                st.jobs.retain(|j| j.frame.strong_count() > 0);
                if st.stopped {
                    return;
                }
                let count = st.jobs.len();
                if let Some(job) = st.jobs.pop_front() {
                    st.in_flight = Some((job.surface_key, job.frame_ptr));
                    let slice_ms = if count == 1 { 8 } else { 2 };
                    break (job, slice_ms);
                }
                st = shared.wake.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };

        if job.frame.strong_count() == 0 {
            continue;
        }
        let status = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (job.step)(slice_ms)
        }))
        .unwrap_or_else(|_| PollStatus::Failed("producer fence wait panicked".into()));

        match status {
            PollStatus::Pending => {
                if job.frame.strong_count() == 0 {
                    continue;
                }
                let mut st =
                    shared.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.in_flight = None;
                let superseded = st.stopped
                    || st.jobs.iter().any(|j| j.surface_key == job.surface_key);
                if !superseded {
                    st.jobs.push_back(job);
                }
            }
            PollStatus::Ready => {
                if let Some(frame) = job.frame.upgrade() {
                    job.surface.note_fence_ready(&frame);
                }
            }
            PollStatus::Failed(msg) => {
                if let Some(frame) = job.frame.upgrade() {
                    job.surface.note_fence_error(&frame, msg);
                }
            }
        }
    }
}
impl NativeSurface {
    pub(crate) fn note_fence_ready(&self, frame: &Arc<Frame>) {
        let wake = {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if !s.latest.as_ref().is_some_and(|l| Arc::ptr_eq(l, frame)) {
                return;
            }
            s.revision = super::super::next_revision();
            s.waker.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    pub(crate) fn note_fence_error(&self, frame: &Arc<Frame>, error: String) {
        let wake = {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if !s.latest.as_ref().is_some_and(|l| Arc::ptr_eq(l, frame)) {
                return;
            }
            s.error = Some(error);
            s.revision = super::super::next_revision();
            s.waker.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}
