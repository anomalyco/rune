use std::sync::{Arc, Condvar, Mutex};

use super::*;

#[cfg_attr(target_os = "macos", allow(dead_code))]
#[doc(hidden)] pub struct Inner<T> {
    state: State,
    payload: Option<T>,
    running_hardware_only: bool,
    build_seq: u64,
    discard_seq: u64,
    #[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
    last_build: Option<(u64, BuildFinish)>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
type PrepareBox<T> = Box<dyn FnOnce(&T) -> bool + Send>;

#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitReason {
    Discarded,
    HardwareOnly,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
enum StartWarm<T, F> {
    Joined(Option<u64>),
    WaitAndRetry {
        reason: WaitReason,
        discard_seq: u64,
        make: F,
        prepare: Option<PrepareBox<T>>,
    },
}

struct Settle<T> {
    stored: bool,
    taken: Option<T>,
    dropped: Option<T>,
    spawn: bool,
    notify_done: bool,
}

/// Single owner for GPU warm-up state, parked payload, and tracked worker threads.
#[doc(hidden)] pub struct WarmSlot<T, C = SystemClock> {
    inner: Mutex<Inner<T>>,
    changed: Condvar,
    clock: C,
}

/// Handle to a [`WarmSlot`] that can be moved into spawned worker threads (`&'static WarmSlot`
/// in production for zero allocation, `Arc<WarmSlot>` in isolated unit tests).
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[doc(hidden)] pub trait SlotHandle<T: Send + 'static, C: Clock + 'static>: Clone + Send + 'static {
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

/// Maximum time [`WarmSlot::take`] waits for an in-flight background prewarm build before
/// returning `None` so startup falls back cleanly instead of wedging on a slow or hung driver.
#[cfg_attr(target_os = "macos", allow(dead_code))]
const TAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Unwind guard for `rune-gpu-warm`: marks build `Failed` and wakes waiters if `make`/`prepare` panics.
#[cfg_attr(target_os = "macos", allow(dead_code))]
struct BuildGuard<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> {
    handle: H,
    seq: u64,
    armed: bool,
    _marker: std::marker::PhantomData<fn() -> (T, C)>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> BuildGuard<H, T, C> {
    fn new(handle: H, seq: u64) -> Self { Self { handle, seq, armed: true, _marker: std::marker::PhantomData } }
    fn disarm(&mut self) { self.armed = false; }
}

impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> Drop for BuildGuard<H, T, C> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let slot = self.handle.slot();
        let now = slot.clock.now();
        let mut inner = slot.lock();
        inner.running_hardware_only = false;
        inner.last_build = Some((self.seq, BuildFinish::Failed));
        let fx = step(&mut inner.state, Event::BuildFinished { ok: false, now });
        let settle = slot.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }
}

/// Unwind guard for `warm_then` offscreen frames: exits `Running` and wakes waiters on panic.
#[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
struct WarmFrameGuard<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> {
    handle: H,
    armed: bool,
    _marker: std::marker::PhantomData<fn() -> (T, C)>,
}

#[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> WarmFrameGuard<H, T, C> {
    fn new(handle: H) -> Self { Self { handle, armed: true, _marker: std::marker::PhantomData } }
    fn disarm(&mut self) { self.armed = false; }
}

impl<H: SlotHandle<T, C>, T: Send + 'static, C: Clock + 'static> Drop for WarmFrameGuard<H, T, C> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let slot = self.handle.slot();
        let now = slot.clock.now();
        let mut inner = slot.lock();
        let fx = step(&mut inner.state, Event::FinishWarmFrame { ok: false, now });
        let settle = slot.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl<T: Send + 'static, C: Clock + 'static> WarmSlot<T, C> {
    #[doc(hidden)] pub const fn new(clock: C) -> Self {
        Self {
            inner: Mutex::new(Inner {
                state: State::NotStarted { draining: 0 },
                payload: None,
                running_hardware_only: false,
                build_seq: 0,
                discard_seq: 0,
                last_build: None,
            }),
            changed: Condvar::new(),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<T>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[doc(hidden)] pub fn is_stopped(&self) -> bool {
        self.lock().state.is_stopped()
    }

    #[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn has_ready(&self) -> bool {
        matches!(self.lock().state, State::Parked { .. })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn live_workers(&self) -> usize {
        self.lock().state.live_workers()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn state(&self) -> State {
        self.lock().state
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_until_stopped(&self) -> State {
        let mut inner = self.lock();
        while !inner.state.is_stopped() {
            inner = self.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        inner.state
    }

    /// Wakes every waiter on the slot, as a spurious wake-up would, so a test driving a fake
    /// clock can make a waiting `shutdown` look at the time again.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wake_waiters(&self) {
        let _inner = self.lock();
        self.changed.notify_all();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_until_zero_workers(&self, timeout: Duration) -> usize {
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
        #[cfg(any(test, feature = "test-hooks"))]
        let notify = notify || inner.state.live_workers() == 0;
        if notify {
            self.changed.notify_all();
        }
    }

    /// Spawns a tracked auxiliary worker (`name`) unless warm-up is cancelled/done.
    #[doc(hidden)] pub fn spawn_attached<H: SlotHandle<T, C>>(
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
    #[cfg(any(test, feature = "test-hooks"))]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn start_warm<H: SlotHandle<T, C>>(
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
    ///
    /// When a stricter `hardware_only` build is currently in flight, waits on a tracked background
    /// worker for it to finish and retries with `make` and `prepare` intact (leaving discarded
    /// builds untouched so speculative warm-up never revives an explicit `discard()`).
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn start_warm_checked<H: SlotHandle<T, C>>(handle: H, linger: Duration, make: impl FnOnce() -> Option<T> + Send + 'static, prepare: Option<Box<dyn FnOnce(&T) -> bool + Send>>) {
        Self::start_warm_checked_outcome(handle, linger, move || make().map_or(BuildOutcome::Failed, BuildOutcome::Ready), prepare);
    }

    /// Outcome-preserving variant of [`Self::start_warm_checked`] so concurrent `warm_then_checked`
    /// callers joining a running prewarm observe [`BuildOutcome::NoAdapter`] instead of `Failed`.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub fn start_warm_checked_outcome<H: SlotHandle<T, C>>(handle: H, linger: Duration, make: impl FnOnce() -> BuildOutcome<T> + Send + 'static, prepare: Option<Box<dyn FnOnce(&T) -> bool + Send>>) {
        if let StartWarm::WaitAndRetry {
            reason: WaitReason::HardwareOnly,
            discard_seq,
            make,
            prepare,
        } = Self::try_start_warm_outcome(handle.clone(), linger, false, None, make, prepare)
        {
            let worker_handle = handle.clone();
            Self::spawn_attached(handle, "rune-gpu-warm", move || {
                let slot = worker_handle.slot();
                let mut pending = Some((make, prepare));
                while let Some((build, prep)) = pending.take() {
                    {
                        let mut inner = slot.lock();
                        while matches!(inner.state, State::Running { discarded: false, .. })
                            && inner.running_hardware_only
                            && inner.discard_seq == discard_seq
                        {
                            inner = slot.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
                        }
                        if inner.state.is_stopped() || inner.discard_seq != discard_seq {
                            return;
                        }
                    }
                    match Self::try_start_warm_outcome(
                        worker_handle.clone(),
                        linger,
                        false,
                        Some(discard_seq),
                        build,
                        prep,
                    ) {
                        StartWarm::Joined(_)
                        | StartWarm::WaitAndRetry { reason: WaitReason::Discarded, .. } => return,
                        StartWarm::WaitAndRetry {
                            reason: WaitReason::HardwareOnly,
                            make,
                            prepare,
                            ..
                        } => {
                            pending = Some((make, prepare));
                        }
                    }
                }
            })
            .ok();
        }
    }

    /// Requirement-aware speculative prewarm entry point: preserves `hardware_only` slot metadata
    /// and [`BuildOutcome::NoHardwareAdapter`] classification so concurrent or subsequent Linux
    /// `warm_then_checked` callers observe the exact adapter outcome without poisoning software
    /// fallback or waking late.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn start_warm_outcome<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        hardware_only: bool,
        make: impl FnOnce() -> BuildOutcome<T> + Send + 'static,
    ) {
        let _ = Self::try_start_warm_outcome(handle, linger, hardware_only, None, make, None);
    }

    /// Starts a warm-up build if the slot is idle, joins a compatible in-flight build, or returns
    /// `StartWarm::WaitAndRetry` without consuming `make` or `prepare` when a discarded build or a
    /// stricter `hardware_only` build is draining while this caller permits software GPUs.
    fn try_start_warm_outcome<
        H: SlotHandle<T, C>,
        F: FnOnce() -> BuildOutcome<T> + Send + 'static,
    >(
        handle: H,
        linger: Duration,
        hardware_only: bool,
        expected_discard_seq: Option<u64>,
        make: F,
        prepare: Option<PrepareBox<T>>,
    ) -> StartWarm<T, F> {
        let (spawn, seq) = {
            let slot = handle.slot();
            let now = slot.clock.now();
            let mut inner = slot.lock();
            if expected_discard_seq.is_some_and(|seq| inner.discard_seq != seq) {
                return StartWarm::Joined(None);
            }
            if matches!(inner.state, State::Running { discarded: true, .. }) {
                return StartWarm::WaitAndRetry {
                    reason: WaitReason::Discarded,
                    discard_seq: inner.discard_seq,
                    make,
                    prepare,
                };
            }
            if matches!(inner.state, State::Running { discarded: false, .. })
                && inner.running_hardware_only
                && !hardware_only
            {
                return StartWarm::WaitAndRetry {
                    reason: WaitReason::HardwareOnly,
                    discard_seq: inner.discard_seq,
                    make,
                    prepare,
                };
            }
            let spawn = step(&mut inner.state, Event::Start { linger, now })
                .into_iter()
                .any(|e| e == Effect::SpawnWorker);
            if spawn {
                inner.running_hardware_only = hardware_only;
                inner.build_seq = inner.build_seq.wrapping_add(1);
                (true, Some(inner.build_seq))
            } else if matches!(inner.state, State::Running { .. }) {
                (false, Some(inner.build_seq))
            } else {
                (false, None)
            }
        };
        if !spawn {
            return StartWarm::Joined(seq);
        }
        let my_seq = seq.expect("spawned build has sequence number");
        let thread_handle = handle.clone();
        let spawned = std::thread::Builder::new().name("rune-gpu-warm".into()).spawn(move || {
            let _guard = WorkerGuard::new(thread_handle.clone());
            let mut build_guard = BuildGuard::new(thread_handle.clone(), my_seq);
            let slot = thread_handle.slot();
            if slot.is_stopped() {
                build_guard.disarm();
                return;
            }
            let (mut made, finish_kind) = match make() {
                BuildOutcome::Ready(val) => (Some(val), BuildFinish::Ready),
                BuildOutcome::NoHardwareAdapter => (None, BuildFinish::NoHardwareAdapter),
                BuildOutcome::NoAdapter => (None, BuildFinish::NoAdapter),
                BuildOutcome::Failed => (None, BuildFinish::Failed),
            };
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
            build_guard.disarm();
            let was_discarded = matches!(inner.state, State::Running { discarded: true, .. });
            inner.running_hardware_only = false;
            let recorded = if made.is_some() && !was_discarded {
                BuildFinish::Ready
            } else if !was_discarded
                && matches!(finish_kind, BuildFinish::NoHardwareAdapter | BuildFinish::NoAdapter)
            {
                finish_kind
            } else {
                BuildFinish::Failed
            };
            inner.last_build = Some((my_seq, recorded));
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
            inner.running_hardware_only = false;
            inner.last_build = Some((my_seq, BuildFinish::Failed));
            for _ in step(&mut inner.state, Event::BuildFinished { ok: false, now }) {}
            for _ in step(&mut inner.state, Event::WorkerExited) {}
            slot.changed.notify_all();
        }
        StartWarm::Joined(seq)
    }

    /// Runs `start_warm` (if not already running/parked), waits for the device, draws `frame`
    /// offscreen while holding the slot in `Running`, re-parks the device with `linger` starting
    /// at completion, invokes `done`, and lingers until claimed or expired. If cancelled at any
    /// point before completion, skips `frame`, `done`, and linger wait, drops any local payload,
    /// and exits promptly.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn warm_then<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        make: impl FnOnce() -> Option<T> + Send + 'static,
        frame: impl FnOnce(T) -> Option<T> + Send + 'static,
        done: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<()> {
        Self::warm_then_checked(
            handle,
            linger,
            false,
            move || match make() {
                Some(value) => BuildOutcome::Ready(value),
                None => BuildOutcome::Failed,
            },
            frame,
            move |_| done(),
        )
    }

    /// Requirement-aware variant of `Self::warm_then`: when `hardware_only` is true and `make`
    /// returns [`BuildOutcome::NoHardwareAdapter`], invokes `done(WarmOutcome::NoHardwareAdapter)`
    /// without poisoning concurrent or subsequent `hardware_only == false` requests on this slot.
    #[cfg_attr(not(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_os = "macos")))), allow(dead_code))]
    #[doc(hidden)] pub fn warm_then_checked<H: SlotHandle<T, C>>(
        handle: H,
        linger: Duration,
        hardware_only: bool,
        make: impl FnOnce() -> BuildOutcome<T> + Send + 'static,
        frame: impl FnOnce(T) -> Option<T> + Send + 'static,
        done: impl FnOnce(WarmOutcome) + Send + 'static,
    ) -> std::io::Result<()> {
        let worker_handle = handle.clone();
        Self::spawn_attached(handle, "rune-gpu-window", move || {
            let slot = worker_handle.slot();
            let mut make = Some(make);
            let mut joined_seq = None;
            let mut inner = loop {
                if let Some(build) = make.take() {
                    match Self::try_start_warm_outcome(
                        worker_handle.clone(),
                        linger,
                        hardware_only,
                        None,
                        build,
                        None,
                    ) {
                        StartWarm::WaitAndRetry { make: build, .. } => {
                            make = Some(build);
                            let mut inner = slot.lock();
                            while matches!(inner.state, State::Running { discarded: true, .. })
                                || (matches!(inner.state, State::Running { discarded: false, .. })
                                    && inner.running_hardware_only
                                    && !hardware_only)
                            {
                                inner = slot.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
                            }
                            if inner.state.is_stopped() {
                                return;
                            }
                            continue;
                        }
                        StartWarm::Joined(seq) => {
                            joined_seq = seq;
                        }
                    }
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
            let last_finish = joined_seq
                .and_then(|s| inner.last_build.filter(|(seq, _)| *seq == s).map(|(_, f)| f));
            let miss_outcome = match last_finish {
                Some(BuildFinish::NoHardwareAdapter) if hardware_only => WarmOutcome::NoHardwareAdapter,
                Some(BuildFinish::NoAdapter) => WarmOutcome::NoAdapter,
                _ => WarmOutcome::Failed,
            };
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
                let mut frame_guard = WarmFrameGuard::new(worker_handle.clone());
                let mut updated = if slot.is_stopped() { None } else { frame(item) };
                let now = slot.clock.now();
                let mut inner = slot.lock();
                frame_guard.disarm();
                let fx = step(&mut inner.state, Event::FinishWarmFrame { ok: updated.is_some(), now });
                let settle = slot.apply_effects(&mut inner, fx, &mut updated);
                drop(inner);
                drop(settle.dropped);
                if !settle.notify_done {
                    return;
                }
                done(if settle.stored { WarmOutcome::Ready } else { WarmOutcome::Failed });
                slot.wait_for_surface(slot.lock());
            } else if !slot.is_stopped() {
                done(miss_outcome);
            }
        })?;
        Ok(())
    }

    /// Parks `payload` until `linger` elapses and spawns a tracked linger watcher thread.
    /// Drops `payload` immediately if the slot is busy, parked, cancelled, or done.
    #[doc(hidden)] pub fn park<H: SlotHandle<T, C>>(&self, handle: H, payload: T, linger: Duration) {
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

    /// Takes the warmed/parked payload, waiting up to [`TAKE_TIMEOUT`] while a build or
    /// warm-frame is in flight before falling back to `None` so startup can never deadlock.
    /// Returns `None` immediately when idle, cancelled, or shut down.
    #[doc(hidden)] pub fn take(&self) -> Option<T> {
        let deadline = self.clock.now() + TAKE_TIMEOUT;
        let mut inner = self.lock();
        while matches!(inner.state, State::Running { .. }) {
            let now = self.clock.now();
            if now >= deadline {
                return None;
            }
            let (guard, timeout) = self
                .changed
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
            if timeout.timed_out() && matches!(inner.state, State::Running { .. }) {
                return None;
            }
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
    #[doc(hidden)] pub fn discard(&self) {
        let mut inner = self.lock();
        inner.discard_seq = inner.discard_seq.wrapping_add(1);
        inner.last_build = None;
        let fx = step(&mut inner.state, Event::Discard);
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }

    /// Non-blocking early cancellation as soon as `Windows::exiting` starts: drops any parked
    /// payload outside the lock, wakes idle linger/window waiters, and tells in-flight builders
    /// to skip follow-up shader/frame/done work while the event loop tears down.
    #[doc(hidden)] pub fn cancel(&self) {
        let mut inner = self.lock();
        inner.running_hardware_only = false;
        inner.last_build = None;
        let fx = step(&mut inner.state, Event::Cancel);
        let settle = self.apply_effects(&mut inner, fx, &mut None);
        drop(inner);
        drop(settle.dropped);
    }

    /// Cancels all warm-up work and waits up to `timeout` for every tracked worker thread to
    /// exit. Returns [`ShutdownOutcome::Drained`] once zero workers remain, or
    /// [`ShutdownOutcome::TimedOut`] if a worker is still blocked past `timeout`.
    #[doc(hidden)] pub fn shutdown(&self, timeout: Duration) -> ShutdownOutcome {
        let deadline = self.clock.now() + timeout;
        let mut inner = self.lock();
        inner.running_hardware_only = false;
        inner.last_build = None;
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
    #[doc(hidden)] pub fn reopen(&self) {
        let mut inner = self.lock();
        inner.running_hardware_only = false;
        inner.last_build = None;
        for _ in step(&mut inner.state, Event::Reopen) {}
    }
}
