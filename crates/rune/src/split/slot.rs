//! Integration between [`crate::split`] async chunk boundaries and [`crate::lazy::LazySlot`].
//!
//! [`SplitSlot<T>`] wraps a [`LazySlot<T, SplitError>`] pre-configured with
//! [`SplitError::is_retryable`] (so transient `Fetch`, `Compile`, and `Timeout` errors use
//! bounded exponential backoff while permanent [`SplitError::Stale`] errors settle immediately
//! without retrying), an auto-minted [`WakeKey`], and a boxed `!Send` future factory suitable for
//! both native targets and single-threaded browser `wasm32`.
//!
//! Because [`SplitSlot<T>`] implements [`Deref<Target = LazySlot<T, SplitError>>`], callers can
//! pass `&s.feature` directly into [`crate::lazy::LazyView::new`] and [`crate::lazy::lazy_el`].

use std::fmt;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake};

use crate::Waker;
use crate::el::{Tx, WakeKey};
use crate::lazy::{Attempt, LazyError, LazyOptions, LazySlot, LazyStep, apply_step};

use super::error::SplitError;
use super::loader::{DEFAULT_SPLIT_DEADLINE, note_stale_build};

/// Default automatic retry budget for transient [`SplitError`] failures (`Fetch`, `Compile`, and
/// `Timeout`). Non-retryable [`SplitError::Stale`] failures always settle immediately without
/// consuming retries.
pub const DEFAULT_SPLIT_MAX_RETRIES: u32 = 2;

/// Default [`LazyOptions`] applied by [`slot`] and [`SplitSlot::new`]: a 15-second per-attempt
/// deadline ([`DEFAULT_SPLIT_DEADLINE`]) and up to 2 bounded exponential-backoff retries
/// ([`DEFAULT_SPLIT_MAX_RETRIES`]).
pub const DEFAULT_SPLIT_SLOT_OPTIONS: LazyOptions = LazyOptions::new()
    .with_deadline(Some(DEFAULT_SPLIT_DEADLINE))
    .with_max_retries(DEFAULT_SPLIT_MAX_RETRIES);

static NEXT_WAKE_KEY: AtomicU64 = AtomicU64::new(0x5255_4e45_5350_0001);

fn mint_wake_key() -> WakeKey {
    let mut id = NEXT_WAKE_KEY.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        id = NEXT_WAKE_KEY.fetch_add(1, Ordering::Relaxed);
    }
    WakeKey::new(id)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn is_stale_error(err: Option<&LazyError<SplitError>>) -> bool {
    matches!(err, Some(LazyError::Load(SplitError::Stale { .. })))
}

type SplitEntryFuture<T> = Pin<Box<dyn Future<Output = Result<T, SplitError>>>>;
type SplitEntryFn<T> = Box<dyn FnMut() -> SplitEntryFuture<T>>;

struct WakeBridge {
    armed: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl WakeBridge {
    fn new(waker: Option<Waker>) -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
            waker: Mutex::new(waker),
        })
    }

    fn set_waker(&self, waker: Waker) {
        let old = lock_unpoisoned(&self.waker).replace(waker);
        drop(old);
    }

    fn clear_waker(&self) {
        let old = lock_unpoisoned(&self.waker).take();
        drop(old);
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
        let old = lock_unpoisoned(&self.waker).take();
        drop(old);
    }
}

impl Wake for WakeBridge {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.armed.load(Ordering::Acquire) {
            return;
        }
        let waker = lock_unpoisoned(&self.waker).clone();
        if let Some(wake) = waker {
            catch_unwind(AssertUnwindSafe(|| wake())).ok();
        }
    }
}

struct ActiveBridge {
    attempt: Attempt,
    bridge: Arc<WakeBridge>,
}

impl Drop for ActiveBridge {
    fn drop(&mut self) {
        self.bridge.disarm();
    }
}

struct DisarmOnDrop<'a>(Option<&'a WakeBridge>);

impl Drop for DisarmOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(bridge) = self.0 {
            bridge.disarm();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawOutcome {
    Other,
    Stale,
}

trait SplitOps {
    fn active_attempt(&self) -> Option<Attempt>;
    fn start(&mut self);
    fn clear_future(&mut self);
    fn poll_future(&mut self, cx: &mut Context<'_>, bridge: &WakeBridge) -> Poll<RawOutcome>;
    fn complete(&mut self, attempt: Attempt, now: f64) -> LazyStep;
}

struct SplitHarness<'a, T> {
    slot: &'a mut LazySlot<T, SplitError>,
    entry: &'a mut SplitEntryFn<T>,
    future: &'a mut Option<SplitEntryFuture<T>>,
    pending_result: Option<Result<T, SplitError>>,
}

impl<'a, T> SplitHarness<'a, T> {
    #[inline]
    fn new(
        slot: &'a mut LazySlot<T, SplitError>,
        entry: &'a mut SplitEntryFn<T>,
        future: &'a mut Option<SplitEntryFuture<T>>,
    ) -> Self {
        Self { slot, entry, future, pending_result: None }
    }
}

impl<T> SplitOps for SplitHarness<'_, T> {
    fn active_attempt(&self) -> Option<Attempt> {
        self.slot.active_attempt()
    }

    fn start(&mut self) {
        *self.future = Some((self.entry)());
    }

    fn clear_future(&mut self) {
        *self.future = None;
    }

    fn poll_future(&mut self, cx: &mut Context<'_>, bridge: &WakeBridge) -> Poll<RawOutcome> {
        let Some(mut fut) = self.future.take() else {
            return Poll::Pending;
        };
        // Declared after `fut` so `bridge` is disarmed before `fut` drops on both ready and unwind.
        let mut disarm = DisarmOnDrop(Some(bridge));
        match fut.as_mut().poll(cx) {
            Poll::Ready(result) => {
                let outcome = if matches!(result, Err(SplitError::Stale { .. })) {
                    RawOutcome::Stale
                } else {
                    RawOutcome::Other
                };
                self.pending_result = Some(result);
                Poll::Ready(outcome)
            }
            Poll::Pending => {
                disarm.0 = None;
                *self.future = Some(fut);
                Poll::Pending
            }
        }
    }

    fn complete(&mut self, attempt: Attempt, now: f64) -> LazyStep {
        let Some(result) = self.pending_result.take() else {
            return LazyStep::default();
        };
        self.slot.complete(attempt, result, now)
    }
}

struct RawSplitDriver {
    wake_key: WakeKey,
    app_waker: Option<Waker>,
    active: Option<ActiveBridge>,
}

impl RawSplitDriver {
    #[inline(never)]
    fn new() -> Self {
        Self { wake_key: mint_wake_key(), app_waker: None, active: None }
    }

    #[inline(never)]
    fn set_waker(&mut self, waker: Waker) {
        if let Some(active) = &self.active {
            active.bridge.set_waker(waker.clone());
        }
        let old = self.app_waker.replace(waker);
        drop(old);
    }

    #[inline(never)]
    fn clear_waker(&mut self) {
        if let Some(active) = &self.active {
            active.bridge.clear_waker();
        }
        let old = self.app_waker.take();
        drop(old);
    }

    #[inline(never)]
    fn clear_if_stale(&mut self, active: Option<Attempt>) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|in_flight| active != Some(in_flight.attempt))
        {
            self.active = None;
            true
        } else {
            false
        }
    }

    #[inline(never)]
    fn finish_poll(
        &mut self,
        step: LazyStep,
        settled_stale: bool,
        tx: &mut Tx,
        ops: &mut dyn SplitOps,
    ) -> bool {
        let started_new = step.started_attempt().is_some();
        let mut changed = self.drive_step(step, tx, ops);
        if settled_stale {
            note_stale_build();
        }
        if !started_new && self.poll_in_flight(tx, ops) {
            changed = true;
        }
        changed
    }

    #[inline(never)]
    fn drop_stale_and_drive(
        &mut self,
        step: LazyStep,
        tx: &mut Tx,
        ops: &mut dyn SplitOps,
    ) -> bool {
        self.drop_stale_in_flight(ops);
        self.drive_step(step, tx, ops)
    }

    #[inline(never)]
    fn finish_reset(&self, step: &LazyStep, tx: &mut Tx) -> bool {
        apply_step(step, self.wake_key, tx);
        step.changed
    }

    #[inline(never)]
    fn drive_step(&mut self, mut step: LazyStep, tx: &mut Tx, ops: &mut dyn SplitOps) -> bool {
        let mut changed = step.changed;
        let mut saw_stale = false;
        let now = tx.clock();
        while let Some(attempt) = apply_step(&step, self.wake_key, tx) {
            self.start_in_flight(attempt, ops);
            let Some(outcome) = self.poll_in_flight_once(ops) else {
                break;
            };
            if outcome == RawOutcome::Stale {
                saw_stale = true;
            }
            step = ops.complete(attempt, now);
            changed |= step.changed;
        }
        self.drop_stale_in_flight(ops);
        if saw_stale {
            note_stale_build();
        }
        changed
    }

    fn start_in_flight(&mut self, attempt: Attempt, ops: &mut dyn SplitOps) {
        self.active = None;
        ops.clear_future();
        ops.start();
        self.active = Some(ActiveBridge {
            attempt,
            bridge: WakeBridge::new(self.app_waker.clone()),
        });
    }

    fn poll_in_flight(&mut self, tx: &mut Tx, ops: &mut dyn SplitOps) -> bool {
        self.drop_stale_in_flight(ops);
        let Some(attempt) = self.active.as_ref().map(|active| active.attempt) else {
            return false;
        };
        let Some(outcome) = self.poll_in_flight_once(ops) else {
            return false;
        };
        let saw_stale = outcome == RawOutcome::Stale;
        let step = ops.complete(attempt, tx.clock());
        let changed = self.drive_step(step, tx, ops);
        if saw_stale {
            note_stale_build();
        }
        changed
    }

    fn poll_in_flight_once(&mut self, ops: &mut dyn SplitOps) -> Option<RawOutcome> {
        let active = self.active.take()?;
        let task_waker = std::task::Waker::from(Arc::clone(&active.bridge));
        let mut cx = Context::from_waker(&task_waker);
        match ops.poll_future(&mut cx, &active.bridge) {
            Poll::Ready(outcome) => {
                drop(active);
                Some(outcome)
            }
            Poll::Pending => {
                self.active = Some(active);
                None
            }
        }
    }

    fn drop_stale_in_flight(&mut self, ops: &mut dyn SplitOps) {
        if self.clear_if_stale(ops.active_attempt()) {
            ops.clear_future();
        }
    }

    #[inline(never)]
    fn fmt_debug(&self, slot: &dyn fmt::Debug, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitSlot")
            .field("slot", slot)
            .field("wake_key", &self.wake_key)
            .field("has_waker", &self.app_waker.is_some())
            .field("in_flight", &self.active.as_ref().map(|a| a.attempt))
            .finish()
    }
}

/// Ergonomic slot driver pairing an async `#[rune::split]` entrypoint with [`LazySlot`].
///
/// Manages fenced attempts, virtual-clock deadlines and exponential backoff on [`Tx`], immediate
/// fail-fast handling for [`SplitError::Stale`], and dropping superseded or timed-out in-flight
/// futures cleanly.
///
/// Dereferences to [`LazySlot<T, SplitError>`] so [`crate::lazy::LazyView::new`] and
/// [`crate::lazy::lazy_el`] accept `&split_slot` directly.
pub struct SplitSlot<T> {
    slot: LazySlot<T, SplitError>,
    // Declared before `future` so `ActiveBridge::drop` disarms wakes before `future` drops.
    driver: RawSplitDriver,
    entry: SplitEntryFn<T>,
    future: Option<SplitEntryFuture<T>>,
}

impl<T> SplitSlot<T> {
    /// Creates an [`crate::lazy::LazyState::Idle`] split slot backed by `entry` using
    /// [`DEFAULT_SPLIT_SLOT_OPTIONS`].
    pub fn new<F, Fut>(entry: F) -> Self
    where
        F: FnMut() -> Fut + 'static,
        Fut: Future<Output = Result<T, SplitError>> + 'static,
    {
        Self::new_with(DEFAULT_SPLIT_SLOT_OPTIONS, entry)
    }

    /// Creates an [`crate::lazy::LazyState::Idle`] split slot backed by `entry` with custom
    /// [`LazyOptions`].
    ///
    /// Always installs [`SplitError::is_retryable`] as the retry predicate so
    /// [`SplitError::Stale`] skips automatic retries even when `options.max_retries > 0`.
    pub fn new_with<F, Fut>(options: LazyOptions, mut entry: F) -> Self
    where
        F: FnMut() -> Fut + 'static,
        Fut: Future<Output = Result<T, SplitError>> + 'static,
    {
        Self {
            slot: LazySlot::new(options).with_retry_if(SplitError::is_retryable),
            driver: RawSplitDriver::new(),
            entry: Box::new(move || Box::pin(entry())),
            future: None,
        }
    }

    /// Replaces the [`LazyOptions`] used for subsequent load attempts and retries.
    pub fn with_options(mut self, options: LazyOptions) -> Self {
        self.slot.set_options(options);
        self
    }

    /// Updates the [`LazyOptions`] used for subsequent load attempts and retries.
    pub fn set_options(&mut self, options: LazyOptions) {
        self.slot.set_options(options);
    }

    /// Overrides the auto-minted [`WakeKey`] used for [`Tx`] deadline and backoff timers.
    pub fn with_wake_key(mut self, key: WakeKey) -> Self {
        self.driver.wake_key = key;
        self
    }

    /// Returns the [`WakeKey`] used for [`Tx`] deadline and backoff timers.
    pub const fn wake_key(&self) -> WakeKey {
        self.driver.wake_key
    }

    /// Attaches an app [`Waker`] notified when a pending split future wakes the runtime.
    pub fn with_waker(mut self, waker: Waker) -> Self {
        self.set_waker(waker);
        self
    }

    /// Attaches or replaces the app [`Waker`] notified when a pending split future wakes the
    /// runtime (including any attempt already in flight).
    pub fn set_waker(&mut self, waker: Waker) {
        self.driver.set_waker(waker);
    }

    /// Removes any attached app [`Waker`].
    pub fn clear_waker(&mut self) {
        self.driver.clear_waker();
    }

    /// Starts loading if the slot is [`crate::lazy::LazyState::Idle`], polling the newly created
    /// future once immediately.
    ///
    /// Returns `true` iff the slot's visible [`crate::lazy::LazyState`] changed.
    pub fn load(&mut self, tx: &mut Tx) -> bool {
        self.drop_stale_in_flight();
        let step = self.slot.load(tx.clock());
        self.driver.drive_step(
            step,
            tx,
            &mut SplitHarness::new(&mut self.slot, &mut self.entry, &mut self.future),
        )
    }

    /// Advances deadlines, automatic retry backoff, and any in-flight split future at
    /// `tx.clock()`.
    ///
    /// Returns `true` iff the slot's visible [`crate::lazy::LazyState`] changed — suitable as the
    /// direct return value of `AppSpec::poll`.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let step = self.slot.poll(tx.clock());
        let settled_stale = step.changed && is_stale_error(self.slot.error());
        self.driver.finish_poll(
            step,
            settled_stale,
            tx,
            &mut SplitHarness::new(&mut self.slot, &mut self.entry, &mut self.future),
        )
    }

    /// Explicitly retries loading from `Failed`, `Idle`, or while `Loading` (superseding any
    /// in-flight attempt and resetting the automatic retry counter). No-op when `Ready`.
    ///
    /// Returns `true` iff the slot's visible [`crate::lazy::LazyState`] changed.
    pub fn retry(&mut self, tx: &mut Tx) -> bool {
        let step = self.slot.retry(tx.clock());
        self.driver.drop_stale_and_drive(
            step,
            tx,
            &mut SplitHarness::new(&mut self.slot, &mut self.entry, &mut self.future),
        )
    }

    /// Unconditionally starts a fresh load from any state (`Idle`, `Loading`, `Ready`, or
    /// `Failed`), superseding any in-flight attempt and resetting the automatic retry counter.
    ///
    /// Returns `true` iff the slot's visible [`crate::lazy::LazyState`] changed.
    pub fn reload(&mut self, tx: &mut Tx) -> bool {
        let step = self.slot.reload(tx.clock());
        self.driver.drop_stale_and_drive(
            step,
            tx,
            &mut SplitHarness::new(&mut self.slot, &mut self.entry, &mut self.future),
        )
    }

    /// Resets the slot to [`crate::lazy::LazyState::Idle`], dropping any in-flight future and
    /// cancelling any armed wake timer under [`Self::wake_key`].
    ///
    /// Returns `true` iff the slot's visible [`crate::lazy::LazyState`] changed.
    pub fn reset(&mut self, tx: &mut Tx) -> bool {
        let step = self.slot.reset();
        self.drop_stale_in_flight();
        self.driver.finish_reset(&step, tx)
    }

    #[inline]
    fn drop_stale_in_flight(&mut self) {
        if self.driver.clear_if_stale(self.slot.active_attempt()) {
            self.future = None;
        }
    }
}

impl<T> Deref for SplitSlot<T> {
    type Target = LazySlot<T, SplitError>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.slot
    }
}

impl<T> DerefMut for SplitSlot<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.slot
    }
}

impl<T> AsRef<LazySlot<T, SplitError>> for SplitSlot<T> {
    #[inline]
    fn as_ref(&self) -> &LazySlot<T, SplitError> {
        &self.slot
    }
}

impl<T: fmt::Debug> fmt::Debug for SplitSlot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.driver.fmt_debug(&self.slot, f)
    }
}

/// Constructs a [`SplitSlot`] backed by `entry` using [`DEFAULT_SPLIT_SLOT_OPTIONS`].
pub fn slot<T, F, Fut>(entry: F) -> SplitSlot<T>
where
    F: FnMut() -> Fut + 'static,
    Fut: Future<Output = Result<T, SplitError>> + 'static,
{
    SplitSlot::new(entry)
}

/// Constructs a [`SplitSlot`] backed by `entry` with custom [`LazyOptions`].
pub fn slot_with<T, F, Fut>(options: LazyOptions, entry: F) -> SplitSlot<T>
where
    F: FnMut() -> Fut + 'static,
    Fut: Future<Output = Result<T, SplitError>> + 'static,
{
    SplitSlot::new_with(options, entry)
}
