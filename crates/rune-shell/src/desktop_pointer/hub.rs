//! Subscriber registry, strictly bounded FIFO sample ring, and event-loop dispatch hub for desktop
//! pointer observation.

#![cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "x11"))),
    allow(dead_code)
)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[allow(unused_imports)] use crate::window::WakeGate;

use super::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, DesktopPointerSubscription,
};

/// Hard upper bound on events buffered between an off-thread OS hook/reader (Windows / X11) and
/// Rune's event-loop thread.
#[doc(hidden)] pub const RING_CAPACITY: usize = 1024;

use crate::window::desktop_pointer_types::Unsubscribe;

#[doc(hidden)] pub type Callback = Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>;

/// How a platform backend delivers observed samples into [`Hub`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DispatchMode {
    /// Backend invokes callbacks directly on Rune's event-loop thread (macOS `NSEvent` monitors).
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    Direct,
    /// Backend pushes from an OS hook/reader thread into [`SampleRing`] and wakes the event loop.
    #[cfg_attr(
        not(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11"))),
        allow(dead_code)
    )]
    Queued,
}

#[doc(hidden)] pub type SampleSink = Arc<dyn Fn(DesktopPointerEvent) + Send + Sync>;

#[doc(hidden)] pub trait PointerBackend: Send + Sync + 'static {
    type Handle: Send + 'static;

    const MODE: DispatchMode;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError>;
    fn stop(&self, handle: Self::Handle);

    /// Returns `true` when the calling thread can drive a pending main-thread install directly
    /// (for example macOS when `observe_desktop_pointer` is called on the main thread while a
    /// background worker is waiting for the main thread to finish `0 -> 1` install).
    fn can_drive_pending_start(&self) -> bool {
        false
    }

    /// Attempts to complete any pending main-thread install job synchronously on the calling
    /// thread. Returns `true` if a pending install was driven.
    fn drive_pending_start(&self) -> bool {
        false
    }

    /// Cancels any in-progress installation and synchronously removes any native monitors
    /// (including deferred removals) during [`Hub::shutdown`].
    fn shutdown_backend(&self) {}
}

/// Event stamped with a monotonic sequence number at capture/ingest time.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct StampedEvent {
    #[doc(hidden)] pub seq: u64,
    #[doc(hidden)] pub event: DesktopPointerEvent,
}

/// Strictly bounded FIFO ring buffer for off-thread OS pointer samples.
///
/// Hard invariant: `self.buf.len() <= self.capacity` at all times (never grows past `capacity`).
///
/// Overload policy at `capacity`:
/// 1. For [`DesktopPointerKind::Move`]: coalesce in place onto the tail when the tail is `Move`;
///    otherwise coalesce the oldest adjacent `Move` pair (or evict the oldest `Move`); if every
///    slot holds a button edge, drop the incoming `Move`.
/// 2. For [`DesktopPointerKind::Down`] / [`DesktopPointerKind::Up`]: first free a slot by
///    coalescing the oldest adjacent `Move` pair (or evicting the oldest `Move`); if every slot
///    already holds a button edge (pure-edge overload), drop the oldest entry at the front so the
///    ring stays strictly bounded at `capacity`.
#[doc(hidden)] pub struct SampleRing {
    buf: VecDeque<StampedEvent>,
    capacity: usize,
}

impl SampleRing {
    #[doc(hidden)] pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self { buf: VecDeque::with_capacity(cap.min(64)), capacity: cap }
    }

    #[doc(hidden)] pub fn push(&mut self, stamped: StampedEvent) {
        if self.buf.len() < self.capacity {
            self.buf.push_back(stamped);
            return;
        }
        match stamped.event.kind {
            DesktopPointerKind::Move => {
                if let Some(last) = self.buf.back_mut()
                    && matches!(last.event.kind, DesktopPointerKind::Move)
                {
                    *last = stamped;
                    return;
                }
                if self.make_room_from_move() {
                    self.buf.push_back(stamped);
                }
            }
            DesktopPointerKind::Down(_) | DesktopPointerKind::Up(_) => {
                if !self.make_room_from_move() {
                    // Pure-edge overload: drop oldest entry to enforce the hard capacity cap.
                    self.buf.pop_front();
                }
                self.buf.push_back(stamped);
            }
            _ => {}
        }
    }

    /// Frees one slot by coalescing the oldest adjacent `Move` pair, or if none are adjacent,
    /// evicting the oldest `Move`. Returns `true` if a slot was freed.
    fn make_room_from_move(&mut self) -> bool {
        if let Some(idx) = self.oldest_adjacent_move() {
            self.buf.remove(idx);
            return true;
        }
        if let Some(idx) =
            self.buf.iter().position(|e| matches!(e.event.kind, DesktopPointerKind::Move))
        {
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
            if matches!(self.buf[i].event.kind, DesktopPointerKind::Move)
                && matches!(self.buf[i + 1].event.kind, DesktopPointerKind::Move)
            {
                return Some(i);
            }
        }
        None
    }

    #[cfg_attr(
        not(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn drain_into(&mut self, out: &mut Vec<StampedEvent>) {
        out.extend(self.buf.drain(..));
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.buf.clear();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.buf.len()
    }
}

struct Slot {
    id: u64,
    /// Minimum event sequence number eligible for delivery to this subscriber.
    since_seq: u64,
    /// `None` while this subscriber's callback is executing on `invoking_thread`.
    callback: Option<Callback>,
    /// Thread currently executing or dropping this slot's callback, or `None` when idle.
    invoking_thread: Option<ThreadId>,
    /// Set atomically when the subscription drops or `shutdown()` runs.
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

#[doc(hidden)] pub struct Hub<B: PointerBackend> {
    backend: B,
    state: Mutex<HubState<B::Handle>>,
    backend_cv: Condvar,
    invoke_cv: Condvar,
    next_seq: AtomicU64,
    ring: Mutex<SampleRing>,
    #[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
    wake_gate: WakeGate,
}

impl<B: PointerBackend> Hub<B> {
    #[doc(hidden)] pub fn new(backend: B) -> Arc<Self> {
        Arc::new(Self {
            backend,
            state: Mutex::new(HubState::new()),
            backend_cv: Condvar::new(),
            invoke_cv: Condvar::new(),
            next_seq: AtomicU64::new(1),
            ring: Mutex::new(SampleRing::with_capacity(RING_CAPACITY)),
            #[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
            wake_gate: WakeGate::new(),
        })
    }

    #[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn enter_running(&self, send_wake: Arc<dyn Fn() -> bool + Send + Sync>) {
        self.wake_gate.clear();
        crate::sync::lock_unpoisoned(&self.ring).clear();
        let waker = self.wake_gate.waker(move || send_wake());
        let mut st = crate::sync::lock_unpoisoned(&self.state);
        st.running = true;
        st.run_generation = st.run_generation.wrapping_add(1);
        st.waker = Some(waker);
        self.backend_cv.notify_all();
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn is_running(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.state).running
    }

    #[cfg(all(target_os = "linux", feature = "x11"))]
    #[doc(hidden)] pub fn has_live_subscribers(&self) -> bool {
        let st = crate::sync::lock_unpoisoned(&self.state);
        st.running && st.has_live_slots()
    }

    #[doc(hidden)] pub fn subscribe(
        self: &Arc<Self>,
        callback: Callback,
    ) -> Result<DesktopPointerSubscription, DesktopPointerError> {
        let start_job = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            loop {
                if !st.running {
                    return Err(DesktopPointerError::NotRunning);
                }
                if !matches!(st.backend, BackendState::Starting { .. }) {
                    break;
                }
                if self.backend.can_drive_pending_start() {
                    // Avoid worker <-> main-thread deadlock on macOS: release `state` and drive
                    // any pending main-thread install directly instead of blocking indefinitely
                    // on a worker thread that is waiting on the main thread.
                    drop(st);
                    let drove = self.backend.drive_pending_start();
                    st = crate::sync::lock_unpoisoned(&self.state);
                    if !drove && st.running && matches!(st.backend, BackendState::Starting { .. }) {
                        let (guard, _) = self
                            .backend_cv
                            .wait_timeout(st, Duration::from_millis(1))
                            .unwrap_or_else(|e| e.into_inner());
                        st = guard;
                    }
                } else {
                    st = self.backend_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }

            st.next_id = st.next_id.wrapping_add(1).max(1);
            let id = st.next_id;
            // Stamp `since_seq` with the next unassigned sequence number so events captured before
            // this subscription (including any remaining in an active drain batch) are skipped.
            let since_seq = self.next_seq.load(Ordering::Acquire);
            st.slots.push(Slot {
                id,
                since_seq,
                callback: Some(callback),
                invoking_thread: None,
                tombstoned: false,
            });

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
                BackendState::Starting { .. } => unreachable!("loop exited while Starting"),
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

    fn stamp(&self, event: DesktopPointerEvent) -> StampedEvent {
        let seq = self.next_seq.fetch_add(1, Ordering::AcqRel);
        StampedEvent { seq, event }
    }

    #[doc(hidden)] pub fn push_queued(&self, event: DesktopPointerEvent, waker: Option<&crate::Waker>) {
        let stamped = self.stamp(event);
        crate::sync::lock_unpoisoned(&self.ring).push(stamped);
        if let Some(waker) = waker {
            waker();
        }
    }

    #[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
    #[cfg_attr(
        not(any(test, feature = "test-hooks", target_os = "windows", all(target_os = "linux", feature = "x11"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn drain(&self) {
        // Clear the WakeGate BEFORE draining the ring so any concurrent push after this point
        // posts a fresh wake (zero lost wakes).
        self.wake_gate.clear();
        let mut batch = Vec::new();
        crate::sync::lock_unpoisoned(&self.ring).drain_into(&mut batch);
        for stamped in batch {
            self.dispatch_stamped(stamped);
        }
    }

    #[doc(hidden)] pub fn dispatch(&self, event: DesktopPointerEvent) {
        let stamped = self.stamp(event);
        self.dispatch_stamped(stamped);
    }

    fn dispatch_stamped(&self, stamped: StampedEvent) {
        let ids: Vec<u64> = {
            let st = crate::sync::lock_unpoisoned(&self.state);
            if !st.running || st.slots.is_empty() {
                return;
            }
            st.slots
                .iter()
                .filter(|s| !s.tombstoned && stamped.seq >= s.since_seq)
                .map(|s| s.id)
                .collect()
        };

        let current = std::thread::current().id();
        for id in ids {
            let taken = {
                let mut st = crate::sync::lock_unpoisoned(&self.state);
                if !st.running {
                    break;
                }
                st.slots
                    .iter_mut()
                    .find(|s| s.id == id && !s.tombstoned && stamped.seq >= s.since_seq)
                    .and_then(|s| {
                        let cb = s.callback.take()?;
                        s.invoking_thread = Some(current);
                        Some(cb)
                    })
            };
            let Some(mut cb) = taken else { continue };

            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(stamped.event))).is_err()
            {
                eprintln!("rune: desktop pointer observer panicked");
            }

            let keep_alive = {
                let mut st = crate::sync::lock_unpoisoned(&self.state);
                if let Some(pos) = st.slots.iter().position(|s| s.id == id) {
                    if st.running && !st.slots[pos].tombstoned {
                        st.slots[pos].callback = Some(cb);
                        st.slots[pos].invoking_thread = None;
                        self.invoke_cv.notify_all();
                        None
                    } else {
                        // Tombstoned or shut down while invoking: keep `invoking_thread` marked
                        // while dropping the closure and stopping the backend (if `1 -> 0`) so any
                        // cross-thread `drop(sub)` waiter only returns once everything has finished.
                        Some(cb)
                    }
                } else {
                    Some(cb)
                }
            };

            if let Some(dropped_cb) = keep_alive {
                drop(dropped_cb);
                let (stop_handle, clear_queue) = {
                    let mut st = crate::sync::lock_unpoisoned(&self.state);
                    let no_live = !st.has_live_slots();
                    let stop_handle =
                        if no_live { take_running_backend(&mut st.backend) } else { None };
                    if stop_handle.is_some() {
                        self.backend_cv.notify_all();
                    }
                    (stop_handle, no_live)
                };
                if clear_queue {
                    self.clear_pending_samples();
                }
                if let Some(handle) = stop_handle {
                    self.backend.stop(handle);
                }
                let mut st = crate::sync::lock_unpoisoned(&self.state);
                if let Some(pos) = st.slots.iter().position(|s| s.id == id) {
                    st.slots.remove(pos);
                }
                self.invoke_cv.notify_all();
            }
        }
    }

    fn clear_pending_samples(&self) {
        #[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
        self.wake_gate.clear();
        crate::sync::lock_unpoisoned(&self.ring).clear();
    }

    #[doc(hidden)] pub fn shutdown(&self) {
        let current = std::thread::current().id();
        let (dropped_cbs, dropped_waker, stop_handle) = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            st.running = false;
            st.run_generation = st.run_generation.wrapping_add(1);
            let waker = st.waker.take();
            for slot in &mut st.slots {
                slot.tombstoned = true;
            }
            let stop_handle = match std::mem::replace(&mut st.backend, BackendState::Stopped) {
                BackendState::Running { handle } => Some(handle),
                BackendState::Stopped | BackendState::Starting { .. } => None,
            };
            self.backend_cv.notify_all();

            // Wait for any subscriber callbacks currently running on another thread to finish
            // before teardown completes.
            while st
                .slots
                .iter()
                .any(|s| s.invoking_thread.is_some_and(|tid| tid != current))
            {
                st = self.invoke_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }

            let mut dropped_cbs = Vec::new();
            st.slots.retain_mut(|slot| {
                if slot.invoking_thread.is_none() {
                    if let Some(cb) = slot.callback.take() {
                        dropped_cbs.push(cb);
                    }
                    false
                } else {
                    true
                }
            });
            (dropped_cbs, waker, stop_handle)
        };
        self.clear_pending_samples();
        if let Some(handle) = stop_handle {
            self.backend.stop(handle);
        }
        // Cancel any in-progress installation and synchronously remove any native monitors
        // (including deferred removals queued earlier off the main thread).
        self.backend.shutdown_backend();
        drop(dropped_cbs);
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
        let current = std::thread::current().id();
        let (dropped_cb, stop_handle, clear_queue) = {
            let mut st = crate::sync::lock_unpoisoned(&self.state);
            let mut dropped_cb = None;
            if let Some(pos) = st.slots.iter().position(|s| s.id == id) {
                st.slots[pos].tombstoned = true;
                if st.slots[pos].invoking_thread.is_none() {
                    dropped_cb = st.slots.remove(pos).callback;
                } else if st.slots[pos].invoking_thread != Some(current) {
                    // Cross-thread drop while this subscriber's callback is currently executing:
                    // wait until the active invocation (and closure drop / 1->0 teardown) finishes
                    // so zero callbacks can execute after `drop(sub)` returns.
                    while st.slots.iter().any(|s| s.id == id && s.invoking_thread.is_some()) {
                        st = self.invoke_cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
            let no_live = !st.has_live_slots();
            let stop_handle = if no_live {
                take_running_backend(&mut st.backend)
            } else {
                None
            };
            if stop_handle.is_some() {
                self.backend_cv.notify_all();
            }
            (dropped_cb, stop_handle, no_live)
        };
        if clear_queue {
            self.clear_pending_samples();
        }
        drop(dropped_cb);
        if let Some(handle) = stop_handle {
            self.backend.stop(handle);
        }
    }
}
