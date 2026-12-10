use std::sync::{Arc, Condvar, Mutex};

use super::*;

struct Inner<T> {
    state: State,
    payload: Option<T>,
}

struct Settle<T> {
    stored: bool,
    taken: Option<T>,
    dropped: Option<T>,
    spawn: bool,
    notify_done: bool,
}

/// Single owner for GPU warm-up state, parked payload, and tracked worker threads.
pub(crate) struct WarmSlot<T, C = SystemClock> {
    inner: Mutex<Inner<T>>,
    changed: Condvar,
    clock: C,
}

/// Handle to a [`WarmSlot`] that can be moved into spawned worker threads (`&'static WarmSlot`
/// in production for zero allocation, `Arc<WarmSlot>` in isolated unit tests).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) trait SlotHandle<T: Send + 'static, C: Clock + 'static>: Clone + Send + 'static {
    fn slot(&self) -> &WarmSlot<T, C>;
}

impl<T: Send + 'static, C: Clock + 'static> SlotHandle<T, C> for &'static WarmSlot<T, C> {
    fn slot(&self) -> &WarmSlot<T, C> {
        self
    }
}

impl<T: Send + 'static, C: Clock + 'static> SlotHandle<T, C> for Arc<WarmSlot<T, C>> {
    fn slot(&self) -> &WarmSlot<T, C> {
        self
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
struct WorkerGuard<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> {
    handle: H,
    _marker: std::marker::PhantomData<fn() -> (T, C)>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> WorkerGuard<H, T, C> {
    fn new(handle: H) -> Self {
        Self { handle, _marker: std::marker::PhantomData }
    }
}

impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> Drop for WorkerGuard<H, T, C> {
    fn drop(&mut self) {
        self.handle.slot().worker_exited();
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl<T: Send + 'static, C: Clock + 'static> WarmSlot<T, C> {
    pub(crate) const fn new(clock: C) -> Self {
        Self {
            inner: Mutex::new(Inner { state: State::NotStarted { draining: 0 }, payload: None }),
            changed: Condvar::new(),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<T>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.lock().state.is_stopped()
    }

    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn has_ready(&self) -> bool {
        matches!(self.lock().state, State::Parked { .. })
    }

    #[cfg(test)]
    pub(crate) fn live_workers(&self) -> usize {
        self.lock().state.live_workers()
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> State {
        self.lock().state
    }

    #[cfg(test)]
    pub(crate) fn wait_until_stopped(&self) -> State {
        let mut inner = self.lock();
        while !inner.state.is_stopped() {
            inner = self.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        inner.state
    }

    /// Wakes every waiter on the slot, as a spurious wake-up would, so a test driving a fake
    /// clock can make a waiting `shutdown` look at the time again.
    #[cfg(test)]
    pub(crate) fn wake_waiters(&self) {
        let _inner = self.lock();
        self.changed.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn wait_until_zero_workers(&self, timeout: Duration) -> usize {
        let deadline = self.clock.now() + timeout;
        let mut inner = self.lock();
        while inner.state.live_workers() > 0 {
            let now = self.clock.now();
            if now >= deadline {
                break;
            }
            inner = self
                .changed
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        inner.state.live_workers()
    }

    fn apply_effects(&self, inner: &mut Inner<T>, fx: Effects<Effect>, incoming: &mut Option<T>) -> Settle<T> {
        let mut settle = Settle {
            stored: false,
            taken: None,
            dropped: None,
            spawn: false,
            notify_done: false,
        };
        let mut notify = false;
        for effect in fx {
            match effect {
                Effect::StorePayload => {
                    if let Some(val) = incoming.take() {
                        settle.dropped = inner.payload.replace(val);
                        settle.stored = true;
                    }
                }
                Effect::TakePayload => settle.taken = inner.payload.take(),
                Effect::DropPayload => {
                    settle.dropped = incoming.take().or_else(|| inner.payload.take());
                }
                Effect::SpawnWorker => settle.spawn = true,
                Effect::NotifyWaiters => notify = true,
                Effect::NotifyDone => settle.notify_done = true,
                Effect::WorkerAttached => {}
            }
        }
        if notify {
            self.changed.notify_all();
        }
        settle
    }

    fn worker_exited(&self) {
        let mut inner = self.lock();
        let fx = step(&mut inner.state, Event::WorkerExited);
        let notify = fx.into_iter().any(|e| e == Effect::NotifyWaiters);
        #[cfg(test)]
        let notify = notify || inner.state.live_workers() == 0;
        if notify {
            self.changed.notify_all();
        }
    }

    /// Spawns a tracked auxiliary worker (`name`) unless warm-up is cancelled/done.
    pub(crate) fn spawn_attached<H: SlotHandle<T, C>>(
        handle: H,
        name: &str,
        work: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<bool> {
        let attached = {
            let mut inner = handle.slot().lock();
            step(&mut inner.state, Event::AttachWorker)
                .into_iter()
                .any(|e| e == Effect::WorkerAttached)
        };
        if !attached {
            return Ok(false);
        }
        let guard_handle = handle.clone();
        match std::thread::Builder::new().name(name.into()).spawn(move || {
            let _guard = WorkerGuard::new(guard_handle);
            work();
        }) {
            Ok(_) => Ok(true),
            Err(err) => {
                handle.slot().worker_exited();
                Err(err)
            }
        }
    }

    /// Starts a warm-up build (`make`, then optional `prepare`), or extends the linger deadline
    /// if one is already running or parked. No-op once cancelled/shut down.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn start_warm<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        make: impl FnOnce() -> Option<T> + Send + 'static,
        prepare: Option<Box<dyn FnOnce(&T) + Send>>,
    ) {
        let prepare = prepare.map(|f| -> Box<dyn FnOnce(&T) -> bool + Send> {
            Box::new(move |warmed: &T| {
                f(warmed);
                true
            })
        });
        Self::start_warm_checked(handle, linger, make, prepare);
    }

    /// Like [`Self::start_warm`], except `prepare` returns whether the built payload is still
    /// healthy to park: returning `false` drops the payload immediately instead of parking it.
    #[allow(clippy::type_complexity)]
    pub(crate) fn start_warm_checked<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        make: impl FnOnce() -> Option<T> + Send + 'static,
        prepare: Option<Box<dyn FnOnce(&T) -> bool + Send>>,
    ) {
        if let Err(unused_make) = Self::try_start_warm_checked(handle, linger, make, prepare) {
            drop(unused_make);
        }
    }

    /// Starts a warm-up build if the slot is idle, or returns `Err(make)` without consuming
    /// `make` when an explicitly discarded build is still draining so [`Self::warm_then`] can
    /// wait for it and launch a fresh build instead of reporting a spurious failure.
    #[allow(clippy::type_complexity)]
    fn try_start_warm_checked<H: SlotHandle<T, C>, F: FnOnce() -> Option<T> + Send + 'static>(
        handle: H,
        linger: Duration,
        make: F,
        prepare: Option<Box<dyn FnOnce(&T) -> bool + Send>>,
    ) -> Result<(), F> {
        let spawn = {
            let slot = handle.slot();
            let now = slot.clock.now();
            let mut inner = slot.lock();
            if matches!(inner.state, State::Running { discarded: true, .. }) {
                return Err(make);
            }
            step(&mut inner.state, Event::Start { linger, now })
                .into_iter()
                .any(|e| e == Effect::SpawnWorker)
        };
        if !spawn {
            return Ok(());
        }
        let thread_handle = handle.clone();
        let spawned = std::thread::Builder::new().name("rune-gpu-warm".into()).spawn(move || {
            let _guard = WorkerGuard::new(thread_handle.clone());
            let slot = thread_handle.slot();
            if slot.is_stopped() {
                return;
            }
            let mut made = make();
            let mut prepare_ok = true;
            if let (Some(warmed), Some(prepare)) = (&made, prepare)
                && !slot.is_stopped()
            {
                prepare_ok = prepare(warmed);
            }
            if !prepare_ok {
                drop(made.take());
            }
            let now = slot.clock.now();
            let mut inner = slot.lock();
            let fx = step(&mut inner.state, Event::BuildFinished { ok: made.is_some(), now });
            let settle = slot.apply_effects(&mut inner, fx, &mut made);
            if !settle.stored {
                drop(inner);
                drop(settle.dropped);
                return;
            }
            if let Some(old) = settle.dropped {
                drop(inner);
                drop(old);
                slot.wait_for_surface(slot.lock());
            } else {
                slot.wait_for_surface(inner);
            }
        });
        if spawned.is_err() {
            let slot = handle.slot();
            let now = slot.clock.now();
            let mut inner = slot.lock();
            for _ in step(&mut inner.state, Event::BuildFinished { ok: false, now }) {}
            for _ in step(&mut inner.state, Event::WorkerExited) {}
            slot.changed.notify_all();
        }
        Ok(())
    }

    /// Runs `start_warm` (if not already running/parked), waits for the device, draws `frame`
    /// offscreen while holding the slot in `Running`, re-parks the device with `linger` starting
    /// at completion, invokes `done`, and lingers until claimed or expired. If cancelled at any
    /// point before completion, skips `frame`, `done`, and linger wait, drops any local payload,
    /// and exits promptly.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn warm_then<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        make: impl FnOnce() -> Option<T> + Send + 'static,
        frame: impl FnOnce(T) -> Option<T> + Send + 'static,
        done: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<()> {
        let worker_handle = handle.clone();
        Self::spawn_attached(handle, "rune-gpu-window", move || {
            let slot = worker_handle.slot();
            let mut make = Some(make);
            let mut inner = loop {
                if let Some(build) = make.take()
                    && let Err(build) =
                        Self::try_start_warm_checked(worker_handle.clone(), linger, build, None)
                {
                    make = Some(build);
                    let mut inner = slot.lock();
                    while matches!(inner.state, State::Running { discarded: true, .. }) {
                        inner = slot.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
                    }
                    if inner.state.is_stopped() {
                        return;
                    }
                    continue;
                }
                let mut inner = slot.lock();
                while matches!(inner.state, State::Running { .. }) {
                    inner = slot.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
                }
                break inner;
            };
            if inner.state.is_stopped() {
                return;
            }
            let keep = match inner.state {
                State::Parked { until, .. } => {
                    let now = slot.clock.now();
                    if until > now { (until - now).max(linger) } else { linger }
                }
                _ => linger,
            };
            let fx = step(&mut inner.state, Event::BeginWarmFrame { linger: keep });
            let settle = slot.apply_effects(&mut inner, fx, &mut None);
            drop(inner);
            drop(settle.dropped);

            if let Some(item) = settle.taken {
                let mut updated = if slot.is_stopped() { None } else { frame(item) };
                let now = slot.clock.now();
                let mut inner = slot.lock();
                let fx = step(&mut inner.state, Event::FinishWarmFrame { ok: updated.is_some(), now });
                let settle = slot.apply_effects(&mut inner, fx, &mut updated);
                drop(inner);
                drop(settle.dropped);
                if !settle.notify_done {
                    return;
                }
                done();
                slot.wait_for_surface(slot.lock());
            } else if !slot.is_stopped() {
                done();
            }
        })?;
        Ok(())
    }

    /// Parks `payload` until `linger` elapses and spawns a tracked linger watcher thread.
    /// Drops `payload` immediately if the slot is busy, parked, cancelled, or done.
    pub(crate) fn park<H: SlotHandle<T, C>>(&self, handle: H, payload: T, linger: Duration) {
        let mut payload = Some(payload);
        let until = self.clock.now() + linger;
        let mut inner = self.lock();
        let fx = step(&mut inner.state, Event::Park { until });
        let settle = self.apply_effects(&mut inner, fx, &mut payload);
        drop(inner);
        drop(settle.dropped);
        if !settle.spawn {
            return;
        }
        let thread_handle = handle.clone();
        let spawned = std::thread::Builder::new().name("rune-gpu-parked".into()).spawn(move || {
            let _guard = WorkerGuard::new(thread_handle.clone());
            let slot = thread_handle.slot();
            slot.wait_for_surface(slot.lock());
        });
        if spawned.is_err() {
            self.discard();
            self.worker_exited();
        }
    }

    /// Keeps a parked payload until `until` or until taken/discarded/cancelled, dropping any
    /// expired payload outside the lock.
    fn wait_for_surface(&self, mut inner: std::sync::MutexGuard<'_, Inner<T>>) {
        loop {
            let State::Parked { until, .. } = inner.state else { return };
            let now = self.clock.now();
            if now >= until {
                let fx = step(&mut inner.state, Event::Tick { now });
                let settle = self.apply_effects(&mut inner, fx, &mut None);
                drop(inner);
                drop(settle.dropped);
                return;
            }
            let wait = until - now;
            inner = self.changed.wait_timeout(inner, wait).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Takes the warmed/parked payload, waiting while a build or warm-frame is in flight.
    /// Returns `None` immediately when idle, cancelled, or shut down.
    pub(crate) fn take(&self) -> Option<T> {
        let mut inner = self.lock();
        while matches!(inner.state, State::Running { .. }) {
            inner = self.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        let fx = step(&mut inner.state, Event::Take);
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
        settle.taken
    }

    /// Non-blocking discard (used at launch, policy changes, and headless runs): drops any parked
    /// payload outside the lock and marks any in-flight build so its payload is dropped on
    /// completion without waiting.
    pub(crate) fn discard(&self) {
        let mut inner = self.lock();
        let fx = step(&mut inner.state, Event::Discard);
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }

    /// Non-blocking early cancellation as soon as `Windows::exiting` starts: drops any parked
    /// payload outside the lock, wakes idle linger/window waiters, and tells in-flight builders
    /// to skip follow-up shader/frame/done work while the event loop tears down.
    pub(crate) fn cancel(&self) {
        let mut inner = self.lock();
        let fx = step(&mut inner.state, Event::Cancel);
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }

    /// Cancels all warm-up work and waits up to `timeout` for every tracked worker thread to
    /// exit. Returns [`ShutdownOutcome::Drained`] once zero workers remain, or
    /// [`ShutdownOutcome::TimedOut`] if a worker is still blocked past `timeout`.
    pub(crate) fn shutdown(&self, timeout: Duration) -> ShutdownOutcome {
        let deadline = self.clock.now() + timeout;
        let mut inner = self.lock();
        let fx = step(&mut inner.state, Event::Shutdown { deadline });
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        if let Some(dropped) = settle.dropped {
            // Drop the parked GPU outside the lock before waiting for workers.
            drop(inner);
            drop(dropped);
            inner = self.lock();
        }
        loop {
            match inner.state {
                State::Done { timed_out_workers: 0 } => return ShutdownOutcome::Drained,
                State::Done { timed_out_workers } => {
                    return ShutdownOutcome::TimedOut { remaining: timed_out_workers };
                }
                State::Cancelled { deadline: Some(deadline), .. } => {
                    let now = self.clock.now();
                    if now >= deadline {
                        let _ = step(&mut inner.state, Event::Tick { now });
                        self.changed.notify_all();
                        continue;
                    }
                    let wait = deadline - now;
                    inner = self
                        .changed
                        .wait_timeout(inner, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                _ => return ShutdownOutcome::Drained,
            }
        }
    }

    /// Re-opens a cleanly drained slot for a subsequent event loop run in the same process.
    pub(crate) fn reopen(&self) {
        let mut inner = self.lock();
        let _ = step(&mut inner.state, Event::Reopen);
    }
}
