//! Subscriber registry, bounded FIFO sample ring, and event-loop dispatch hub for desktop pointer
//! observation.

#![cfg_attr(
    not(any(test, target_os = "macos", target_os = "windows", all(target_os = "linux", x11))),
    allow(dead_code)
)]

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

#[cfg(any(test, not(target_arch = "wasm32")))]
use crate::window::WakeGate;

use super::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
};

/// Maximum queued events buffered between an off-thread OS hook/reader (Windows / X11) and
/// Rune's event-loop thread before adjacent [`DesktopPointerKind::Move`] samples coalesce.
pub(crate) const RING_CAPACITY: usize = 1024;

pub(super) trait Unsubscribe: Send + Sync {
    fn unsubscribe(&self, id: u64);
}

pub(super) type Callback = Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>;

/// How a platform backend delivers observed samples into [`Hub`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchMode {
    /// Backend invokes callbacks directly on Rune's event-loop thread (macOS `NSEvent` monitors).
    Direct,
    /// Backend pushes from an OS hook/reader thread into [`SampleRing`] and wakes the event loop.
    Queued,
}

pub(crate) type SampleSink = Arc<dyn Fn(DesktopPointerEvent) + Send + Sync>;

pub(crate) trait PointerBackend: Send + Sync + 'static {
    type Handle: Send + 'static;

    const MODE: DispatchMode;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError>;
    fn stop(&self, handle: Self::Handle);
}

/// Bounded FIFO ring buffer for off-thread OS pointer samples.
///
/// Below `capacity`, every sample is preserved in exact arrival order without coalescing.
/// At capacity:
/// - Adjacent [`DesktopPointerKind::Move`] samples coalesce so continuous motion stays bounded.
/// - [`DesktopPointerKind::Down`] and [`DesktopPointerKind::Up`] button transitions are **never**
///   dropped.
pub(crate) struct SampleRing {
    buf: VecDeque<DesktopPointerEvent>,
    capacity: usize,
}

impl SampleRing {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self { buf: VecDeque::with_capacity(cap.min(64)), capacity: cap }
    }

    pub(crate) fn push(&mut self, event: DesktopPointerEvent) {
        if self.buf.len() < self.capacity {
            self.buf.push_back(event);
            return;
        }
        match event.kind {
            DesktopPointerKind::Move => {
                if let Some(last) = self.buf.back_mut()
                    && matches!(last.kind, DesktopPointerKind::Move)
                {
                    *last = event;
                    return;
                }
                if self.make_room_from_move() {
                    self.buf.push_back(event);
                }
            }
            DesktopPointerKind::Down(_) | DesktopPointerKind::Up(_) => {
                let _ = self.make_room_from_move();
                // Never drop button press/release edges even if every slot holds Down/Up.
                self.buf.push_back(event);
            }
        }
    }

    /// Frees one slot by coalescing the oldest adjacent `Move` pair, or if none are adjacent,
    /// evicting the oldest `Move`. Returns `true` if a slot was freed.
    fn make_room_from_move(&mut self) -> bool {
        if let Some(idx) = self.oldest_adjacent_move() {
            self.buf.remove(idx);
            return true;
        }
        if let Some(idx) = self.buf.iter().position(|e| matches!(e.kind, DesktopPointerKind::Move)) {
            self.buf.remove(idx);
            return true;
        }
        false
    }

    fn oldest_adjacent_move(&self) -> Option<usize> {
        let len = self.buf.len();
        if len < 2 {
            return None;
        }
        for i in 0..(len - 1) {
            if matches!(self.buf[i].kind, DesktopPointerKind::Move)
                && matches!(self.buf[i + 1].kind, DesktopPointerKind::Move)
            {
                return Some(i);
            }
        }
        None
    }

    #[cfg_attr(
        not(any(test, target_os = "windows", all(target_os = "linux", x11))),
        allow(dead_code)
    )]
    pub(crate) fn drain_into(&mut self, out: &mut Vec<DesktopPointerEvent>) {
        out.extend(self.buf.drain(..));
    }

    pub(crate) fn clear(&mut self) {
        self.buf.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.buf.len()
    }
}

struct Slot {
    id: u64,
    /// `None` while this subscriber's callback is executing on the event-loop thread.
    callback: Option<Callback>,
    /// Set atomically when the subscription drops while executing (re-entrantly or off-thread).
    tombstoned: bool,
}

enum BackendState<H> {
    Stopped,
    Starting { generation: u64 },
    Running { handle: H },
}

struct HubState<H> {
    running: bool,
    run_generation: u64,
    next_id: u64,
    next_backend_generation: u64,
    waker: Option<crate::Waker>,
    backend: BackendState<H>,
    slots: Vec<Slot>,
}

impl<H> HubState<H> {
    fn new() -> Self {
        Self {
            running: false,
            run_generation: 0,
            next_id: 0,
            next_backend_generation: 0,
            waker: None,
            backend: BackendState::Stopped,
            slots: Vec::new(),
        }
    }

    fn has_live_slots(&self) -> bool {
        self.slots.iter().any(|s| !s.tombstoned)
    }
}

pub(crate) struct Hub<B: PointerBackend> {
    backend: B,
    state: Mutex<HubState<B::Handle>>,
    backend_cv: Condvar,
    ring: Mutex<SampleRing>,
    #[cfg(any(test, not(target_arch = "wasm32")))]
    wake_gate: WakeGate,
}

impl<B: PointerBackend> Hub<B> {
    pub(crate) fn new(backend: B) -> Arc<Self> {
        Arc::new(Self {
            backend,
            state: Mutex::new(HubState::new()),
            backend_cv: Condvar::new(),
            ring: Mutex::new(SampleRing::with_capacity(RING_CAPACITY)),
            #[cfg(any(test, not(target_arch = "wasm32")))]
            wake_gate: WakeGate::new(),
        })
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn enter_running(&self, send_wake: Arc<dyn Fn() -> bool + Send + Sync>) {
        self.wake_gate.clear();
        crate::sync::lock_unpoisoned(&self.ring).clear();
        let waker = self.wake_gate.waker(move || send_wake());
        let mut st = crate::sync::lock_unpoisoned(&self.state);
        st.running = true;
        st.run_generation = st.run_generation.wrapping_add(1);
        st.waker = Some(waker);
        self.backend_cv.notify_all();
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn is_running(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.state).running
    }

    pub(crate) fn subscribe(
        self: &Arc<Self>,
        callback: Callback,
    ) -> Result<DesktopPointerSubscription, DesktopPointerError> {
        let start_job = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            while st.running && matches!(st.backend, BackendState::Starting { .. }) {
                st = self.backend_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if !st.running {
                return Err(DesktopPointerError::NotRunning);
            }
            st.next_id = st.next_id.wrapping_add(1).max(1);
            let id = st.next_id;
            st.slots.push(Slot { id, callback: Some(callback), tombstoned: false });

            match st.backend {
                BackendState::Running { .. } => {
                    return Ok(DesktopPointerSubscription::new(
                        id,
                        Arc::clone(self) as Arc<dyn Unsubscribe>,
                    ));
                }
                BackendState::Stopped => {
                    st.next_backend_generation = st.next_backend_generation.wrapping_add(1).max(1);
                    let generation = st.next_backend_generation;
                    let run_generation = st.run_generation;
                    let waker = st.waker.clone();
                    st.backend = BackendState::Starting { generation };
                    (id, generation, run_generation, waker)
                }
                BackendState::Starting { .. } => unreachable!("waited until not Starting"),
            }
        };

        let (id, generation, run_generation, waker) = start_job;
        let sink = self.build_sample_sink(waker);
        let started = self.backend.start(generation, sink);

        match started {
            Ok(handle) => {
                let (result, stop_handle) = {
                    let mut st = crate::sync::lock_unpoisoned(&self.state);
                    let matching_start = matches!(
                        st.backend,
                        BackendState::Starting { generation: g } if g == generation
                    );
                    if st.running
                        && st.run_generation == run_generation
                        && matching_start
                        && st.has_live_slots()
                    {
                        st.backend = BackendState::Running { handle };
                        self.backend_cv.notify_all();
                        (
                            Ok(DesktopPointerSubscription::new(
                                id,
                                Arc::clone(self) as Arc<dyn Unsubscribe>,
                            )),
                            None,
                        )
                    } else {
                        if matching_start {
                            st.backend = BackendState::Stopped;
                        }
                        let running = st.running && st.run_generation == run_generation;
                        self.backend_cv.notify_all();
                        let res = if running {
                            Ok(DesktopPointerSubscription::new(
                                id,
                                Arc::clone(self) as Arc<dyn Unsubscribe>,
                            ))
                        } else {
                            Err(DesktopPointerError::NotRunning)
                        };
                        (res, Some(handle))
                    }
                };
                if let Some(handle) = stop_handle {
                    self.backend.stop(handle);
                }
                result
            }
            Err(err) => {
                let dropped_cb = {
                    let mut st = crate::sync::lock_unpoisoned(&self.state);
                    if matches!(
                        st.backend,
                        BackendState::Starting { generation: g } if g == generation
                    ) {
                        st.backend = BackendState::Stopped;
                    }
                    let cb = st
                        .slots
                        .iter()
                        .position(|s| s.id == id)
                        .and_then(|idx| st.slots.remove(idx).callback);
                    self.backend_cv.notify_all();
                    cb
                };
                drop(dropped_cb);
                Err(err)
            }
        }
    }

    fn build_sample_sink(self: &Arc<Self>, waker: Option<crate::Waker>) -> SampleSink {
        let hub = Arc::clone(self);
        match B::MODE {
            DispatchMode::Direct => Arc::new(move |event| hub.dispatch(event)),
            DispatchMode::Queued => Arc::new(move |event| hub.push_queued(event, waker.as_ref())),
        }
    }

    pub(crate) fn push_queued(&self, event: DesktopPointerEvent, waker: Option<&crate::Waker>) {
        crate::sync::lock_unpoisoned(&self.ring).push(event);
        if let Some(waker) = waker {
            waker();
        }
    }

    #[cfg(any(test, not(target_arch = "wasm32")))]
    #[cfg_attr(
        not(any(test, target_os = "windows", all(target_os = "linux", x11))),
        allow(dead_code)
    )]
    pub(crate) fn drain(&self) {
        // Clear the WakeGate BEFORE draining the ring so any concurrent push after this point
        // posts a fresh wake (zero lost wakes).
        self.wake_gate.clear();
        let mut batch = Vec::new();
        crate::sync::lock_unpoisoned(&self.ring).drain_into(&mut batch);
        for event in batch {
            self.dispatch(event);
        }
    }

    pub(crate) fn dispatch(&self, event: DesktopPointerEvent) {
        let ids: Vec<u64> = {
            let st = crate::sync::lock_unpoisoned(&self.state);
            if !st.running || st.slots.is_empty() {
                return;
            }
            st.slots.iter().filter(|s| !s.tombstoned).map(|s| s.id).collect()
        };

        for id in ids {
            let taken = {
                let mut st = crate::sync::lock_unpoisoned(&self.state);
                if !st.running {
                    break;
                }
                st.slots
                    .iter_mut()
                    .find(|s| s.id == id && !s.tombstoned)
                    .and_then(|s| s.callback.take())
            };
            let Some(mut cb) = taken else { continue };

            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(event))).is_err() {
                eprintln!("rune: desktop pointer observer panicked");
            }

            let (dropped_cb, stop_handle) = {
                let mut st = crate::sync::lock_unpoisoned(&self.state);
                let mut dropped_cb = None;
                if let Some(pos) = st.slots.iter().position(|s| s.id == id) {
                    if st.running && !st.slots[pos].tombstoned {
                        st.slots[pos].callback = Some(cb);
                    } else {
                        st.slots.remove(pos);
                        dropped_cb = Some(cb);
                    }
                } else {
                    dropped_cb = Some(cb);
                }
                let stop_handle = if !st.has_live_slots() {
                    take_running_backend(&mut st.backend)
                } else {
                    None
                };
                if stop_handle.is_some() {
                    self.backend_cv.notify_all();
                }
                (dropped_cb, stop_handle)
            };
            drop(dropped_cb);
            if let Some(handle) = stop_handle {
                self.backend.stop(handle);
            }
        }
    }

    pub(crate) fn shutdown(&self) {
        let (dropped_slots, dropped_waker, stop_handle) = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            st.running = false;
            st.run_generation = st.run_generation.wrapping_add(1);
            let waker = st.waker.take();
            for slot in &mut st.slots {
                slot.tombstoned = true;
            }
            let slots = std::mem::take(&mut st.slots);
            let stop_handle = match std::mem::replace(&mut st.backend, BackendState::Stopped) {
                BackendState::Running { handle } => Some(handle),
                BackendState::Stopped | BackendState::Starting { .. } => None,
            };
            self.backend_cv.notify_all();
            (slots, waker, stop_handle)
        };
        #[cfg(any(test, not(target_arch = "wasm32")))]
        self.wake_gate.clear();
        crate::sync::lock_unpoisoned(&self.ring).clear();
        if let Some(handle) = stop_handle {
            self.backend.stop(handle);
        }
        drop(dropped_slots);
        drop(dropped_waker);
    }
}

fn take_running_backend<H>(backend: &mut BackendState<H>) -> Option<H> {
    if matches!(backend, BackendState::Running { .. }) {
        match std::mem::replace(backend, BackendState::Stopped) {
            BackendState::Running { handle } => Some(handle),
            BackendState::Stopped | BackendState::Starting { .. } => None,
        }
    } else {
        None
    }
}

impl<B: PointerBackend> Unsubscribe for Hub<B> {
    fn unsubscribe(&self, id: u64) {
        let (dropped_cb, stop_handle) = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            let mut dropped_cb = None;
            if let Some(pos) = st.slots.iter().position(|s| s.id == id) {
                st.slots[pos].tombstoned = true;
                if st.slots[pos].callback.is_some() {
                    dropped_cb = st.slots.remove(pos).callback;
                }
            }
            let stop_handle = if !st.has_live_slots() {
                take_running_backend(&mut st.backend)
            } else {
                None
            };
            if stop_handle.is_some() {
                self.backend_cv.notify_all();
            }
            (dropped_cb, stop_handle)
        };
        drop(dropped_cb);
        if let Some(handle) = stop_handle {
            self.backend.stop(handle);
        }
    }
}