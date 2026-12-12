//! A serial service that borrows a task worker only while it has messages.

use std::ops::ControlFlow;
use std::sync::mpsc::SendError;

/// Like [`super::serve`], with a sender that schedules the drain instead of keeping a thread
/// waiting for a message. Messages run in send order, one at a time. Use `serve` for an
/// existing `Receiver` or a service that needs a dedicated thread.
pub fn queue<T: Send + 'static>(name: impl Into<String>, each: impl FnMut(T) -> ControlFlow<()> + Send + 'static) -> Queue<T> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    { Queue { inner: native::Inner::new(name.into(), Box::new(each)) } }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let (inner, rx) = std::sync::mpsc::channel();
        // Served channels on a page already share the task fibers and never park a thread.
        super::serve(name, rx, each).expect("register a web task");
        Queue { inner }
    }
}

/// Sender returned by [`queue`]. Dropping the last sender lets pending work finish.
pub struct Queue<T> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    inner: std::sync::Arc<native::Inner<T>>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    inner: std::sync::mpsc::Sender<T>,
}

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}

impl<T: Send + 'static> Queue<T> {
    /// Sends without waiting for previous work. Returns the message if the service stopped
    /// or no worker could start its drain.
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        self.inner.send(value)?;
        // On the web, messages pushed from Promise microtasks, `fetch` streams, timers, or
        // pre-start hooks arrive outside a winit event batch; wake an idle fiber immediately
        // instead of waiting for the next `about_to_wait`.
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        super::pump();
        Ok(())
    }
}

/// Pure two-lane task queue and JSPI fiber wake scheduler shared between `task/web.rs` and native
/// unit tests (`task/queue_tests.rs`).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) mod web_lanes {
    use std::collections::VecDeque;

    /// Shared JSPI fibers: dequeue served drains, then foreground work, then background work.
    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    pub(crate) const SHARED_RUNNERS: usize = 12;

    /// Reserved JSPI fibers: dequeue served drains and foreground work only, so slow background
    /// tasks saturating all [`SHARED_RUNNERS`] fibers can never starve foreground work or channel
    /// drains.
    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    pub(crate) const FOREGROUND_RESERVE: usize = 4;

    /// Scheduling priority lane for enqueued web task work.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Lane {
        Foreground,
        Background,
    }

    /// Which fiber pool a JSPI runner belongs to.
    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum FiberKind {
        Shared,
        Foreground,
    }

    /// Next piece of work a fiber should run on one step.
    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum StepItem<T> {
        Drains,
        Work(T),
        Empty,
    }

    /// Idle JSPI fiber waker stacks, split between shared runners and the foreground reserve.
    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    #[derive(Debug)]
    pub(crate) struct IdleFibers<W> {
        idle_shared: Vec<W>,
        idle_fg: Vec<W>,
    }

    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    impl<W> Default for IdleFibers<W> {
        fn default() -> Self {
            Self {
                idle_shared: Vec::new(),
                idle_fg: Vec::new(),
            }
        }
    }

    #[cfg(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "jspi"
        )
    ))]
    impl<W> IdleFibers<W> {
        pub(crate) fn park(&mut self, kind: FiberKind, waker: W) {
            match kind {
                FiberKind::Shared => self.idle_shared.push(waker),
                FiberKind::Foreground => self.idle_fg.push(waker),
            }
        }

        /// Wakes an idle fiber for `lane`:
        /// - [`Lane::Foreground`] prefers a shared fiber first so the [`FOREGROUND_RESERVE`]
        ///   fibers stay free until all [`SHARED_RUNNERS`] fibers are busy/suspended.
        /// - [`Lane::Background`] wakes a shared fiber only and never touches `idle_fg`.
        pub(crate) fn pop_for(&mut self, lane: Lane) -> Option<W> {
            match lane {
                Lane::Foreground => self.idle_shared.pop().or_else(|| self.idle_fg.pop()),
                Lane::Background => self.idle_shared.pop(),
            }
        }

        #[cfg(test)]
        pub(crate) fn idle_counts(&self) -> (usize, usize) {
            (self.idle_shared.len(), self.idle_fg.len())
        }
    }

    /// Two-lane work queues (foreground `work` + `background`) plus `drains_due` flag.
    pub(crate) struct LaneQueues<T> {
        pub(crate) work: VecDeque<T>,
        pub(crate) background: VecDeque<T>,
        pub(crate) drains_due: bool,
    }

    impl<T> Default for LaneQueues<T> {
        fn default() -> Self {
            Self {
                work: VecDeque::new(),
                background: VecDeque::new(),
                drains_due: false,
            }
        }
    }

    impl<T> LaneQueues<T> {
        pub(crate) fn push_foreground(&mut self, item: T) {
            self.work.push_back(item);
        }

        pub(crate) fn push_background(&mut self, item: T) {
            self.background.push_back(item);
        }

        /// Dequeues the next step for a JSPI fiber according to its [`FiberKind`]:
        /// - [`FiberKind::Shared`]: `drains_due` -> `work` -> `background`.
        /// - [`FiberKind::Foreground`]: `drains_due` -> `work` only (never touches `background`).
        #[cfg(any(
            test,
            all(
                target_arch = "wasm32",
                target_os = "unknown",
                not(target_feature = "atomics"),
                feature = "jspi"
            )
        ))]
        pub(crate) fn pop_for_fiber(&mut self, kind: FiberKind) -> StepItem<T> {
            if std::mem::take(&mut self.drains_due) {
                return StepItem::Drains;
            }
            if let Some(item) = self.work.pop_front() {
                return StepItem::Work(item);
            }
            if kind == FiberKind::Shared
                && let Some(item) = self.background.pop_front()
            {
                return StepItem::Work(item);
            }
            StepItem::Empty
        }

        /// Non-JSPI timer-slice dequeue: always drains foreground `work` before `background`.
        pub(crate) fn pop_timer_slice(&mut self) -> Option<T> {
            self.work.pop_front().or_else(|| self.background.pop_front())
        }

        /// Next lane still having queued work after a timer slice, preferring [`Lane::Foreground`].
        pub(crate) fn next_pending_lane(&self) -> Option<Lane> {
            if !self.work.is_empty() {
                Some(Lane::Foreground)
            } else if !self.background.is_empty() {
                Some(Lane::Background)
            } else {
                None
            }
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::sync::lock_unpoisoned;

    type Handler<T> = Box<dyn FnMut(T) -> ControlFlow<()> + Send>;
    struct Inbox<T> {
        pending: VecDeque<T>,
        // The drain takes the handler to call it and puts it back when idle. When it stops,
        // neither a handler nor a scheduled drain remains.
        each: Option<Handler<T>>,
        draining: bool,
    }
    pub(super) struct Inner<T> { name: String, state: Mutex<Inbox<T>> }

    impl<T: Send + 'static> Inner<T> {
        pub(super) fn new(name: String, each: Handler<T>) -> Arc<Self> {
            Arc::new(Self { name, state: Mutex::new(Inbox { pending: VecDeque::new(), each: Some(each), draining: false }) })
        }

        pub(super) fn send(self: &Arc<Self>, value: T) -> Result<(), SendError<T>> {
            let mut state = lock_unpoisoned(&self.state);
            if !state.draining {
                if state.each.is_none() { return Err(SendError(value)); }
                let this = self.clone();
                if super::super::spawn(self.name.clone(), move || this.drain()).is_err() { return Err(SendError(value)); }
                state.draining = true;
            }
            state.pending.push_back(value);
            Ok(())
        }

        fn drain(&self) {
            let mut each = lock_unpoisoned(&self.state).each.take().expect("one drain per service");
            loop {
                let value = {
                    let mut state = lock_unpoisoned(&self.state);
                    match state.pending.pop_front() {
                        Some(v) => v,
                        None => { state.each = Some(each); state.draining = false; return; }
                    }
                };
                // No queue lock across user work. As with a disconnected channel, a handler
                // that breaks or panics drops queued messages and all later sends fail.
                if !matches!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| each(value))), Ok(ControlFlow::Continue(()))) {
                    let mut state = lock_unpoisoned(&self.state);
                    state.draining = false;
                    let pending = std::mem::take(&mut state.pending);
                    drop(state);
                    drop(pending); // a message's destructor may itself try to send
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
