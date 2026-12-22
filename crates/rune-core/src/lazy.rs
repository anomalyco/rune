//! Reusable on-demand loading state machine with generation-guarded stale-reply rejection,
//! virtual-clock deadlines, bounded exponential-backoff retries, and one-shot wake signaling.
//!
//! Built on [`crate::machine::Effects`] with a monotonic 64-bit [`Attempt`] counter, zero
//! extra dependencies, and no system-clock reads: every deadline and retry timestamp lives on
//! the caller's monotonic logical clock (`f64` seconds, matching `Tx::clock` and headless
//! virtual clocks).
//!
//! ```
//! use std::time::Duration;
//! use rune_core::lazy::{LazyOptions, LazySlot, LazyState};
//!
//! let mut slot: LazySlot<String, &'static str> = LazySlot::new(
//!     LazyOptions::default().with_deadline(Some(Duration::from_secs(5))),
//! );
//! assert!(slot.is_idle());
//!
//! let start = slot.load(0.0);
//! let attempt = start.started_attempt().expect("load starts an attempt");
//! assert!(slot.is_loading());
//!
//! let done = slot.resolve(attempt, "loaded".to_owned());
//! assert!(done.changed);
//! assert_eq!(slot.state(), &LazyState::Ready("loaded".to_owned()));
//! ```

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::Waker;
use crate::sync::lock_unpoisoned;

mod raw;
mod types;
#[cfg(test)]
use raw::next_attempt;
use raw::{
    LazyMailbox, PollAction, RawLazySlot, RetryPlan, decide_poll_mailbox, drop_quietly, drop_waker,
    finish_complete, finish_drop, finish_terminal, fmt_completer, plan_retry, try_claim_attempt,
    wake_quietly,
};
pub use types::{
    Attempt, DEFAULT_DEADLINE, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, LazyEffect,
    LazyError, LazyOptions, LazyState, LazyStep,
};

struct Mailbox<T, E> {
    pending: Option<(Attempt, Result<T, E>)>,
    waker: Option<Waker>,
}

struct Shared<T, E> {
    /// Non-zero monotonic `u64` ID of the currently in-flight [`Attempt`], or `0` when disarmed
    /// (idle, settled, waiting out retry backoff, already completed, or dropped).
    active_attempt: AtomicU64,
    inner: Mutex<Mailbox<T, E>>,
}

struct FailureCtx {
    retries_used: u32,
    had_timer: bool,
    already_woken: bool,
    allow_retry: bool,
}

impl<T, E> Shared<T, E> {
    #[inline]
    fn poll_mailbox(
        &self,
        in_flight: Option<Attempt>,
        deadline_due: bool,
    ) -> (Option<(Attempt, Result<T, E>)>, bool) {
        let mut mailbox = lock_unpoisoned(&self.inner);
        // Atomically disarm strictly before taking the reply so no concurrent
        // completer can ever enter the gap after the mailbox is emptied.
        let (take, timed_out) = decide_poll_mailbox(
            &self.active_attempt,
            mailbox.pending.is_some(),
            in_flight,
            deadline_due,
        );
        (if take { mailbox.pending.take() } else { None }, timed_out)
    }
}

impl<T, E> LazyMailbox for Shared<T, E> {
    fn try_claim_locked(&self, attempt: Attempt) -> bool {
        let _mailbox = lock_unpoisoned(&self.inner);
        try_claim_attempt(&self.active_attempt, attempt)
    }

    fn set_active_and_drain(&self, active: u64) {
        let mut stale = {
            let mut mailbox = lock_unpoisoned(&self.inner);
            self.active_attempt.store(active, Ordering::Release);
            mailbox.pending.take()
        };
        if stale.is_some() {
            drop_quietly(&mut || drop(stale.take()));
        }
    }

    fn fire_waker(&self) {
        let waker = lock_unpoisoned(&self.inner).waker.clone();
        wake_quietly(waker);
    }
}

/// One-shot, thread-safe completion handle bound to a single [`Attempt`] of a [`LazySlot`].
///
/// Move this into a background task (`rune::task::spawn`, worker thread, or browser `fetch`) and
/// call [`Self::complete`], [`Self::resolve`], or [`Self::reject`]. If the originating slot was
/// superseded (`retry`, `reload`, `reset`, deadline timeout, or dropped), the reply is dropped
/// without mutating state or invoking the slot's [`Waker`].
pub struct LazyCompleter<T, E> {
    attempt: Attempt,
    /// `true` iff this completer was minted while `attempt` was actively in flight and not yet
    /// completed; `false` permanently disarms it (for `Attempt(0)` or any inactive attempt).
    armed: bool,
    shared: Arc<Shared<T, E>>,
}

impl<T, E> LazyCompleter<T, E> {
    /// The fenced [`Attempt`] this completer settles.
    pub const fn attempt(&self) -> Attempt {
        self.attempt
    }

    /// Lock-free check for whether this attempt is still the slot's active in-flight attempt.
    /// Background workers can check this before expensive decode/parse steps to skip superseded
    /// work early.
    pub fn is_current(&self) -> bool {
        self.armed
            && self.attempt.0 != 0
            && self.shared.active_attempt.load(Ordering::Acquire) == self.attempt.0
    }

    /// Delivers `result` for this attempt. Returns `true` if the reply was accepted and queued
    /// for the next [`LazySlot::poll`] (invoking the attached [`Waker`] once), or `false` if this
    /// attempt was invalid (`Attempt(0)`), already completed, superseded, or settled (dropping
    /// `result` without waking).
    pub fn complete(self, result: Result<T, E>) -> bool {
        let (waker, mut rejected) = if self.armed && self.attempt.0 != 0 {
            let mut mailbox = lock_unpoisoned(&self.shared.inner);
            // Atomically disarm the active attempt strictly before storing the reply or waking,
            // so a concurrent second completer for the same attempt never enters a gap.
            if try_claim_attempt(&self.shared.active_attempt, self.attempt) {
                mailbox.pending = Some((self.attempt, result));
                (mailbox.waker.clone(), None)
            } else {
                (None, Some(result))
            }
        } else {
            (None, Some(result))
        };
        finish_complete(rejected.is_some(), &mut || drop(rejected.take()), waker)
    }

    /// Convenience for `self.complete(Ok(value))`.
    pub fn resolve(self, value: T) -> bool {
        self.complete(Ok(value))
    }

    /// Convenience for `self.complete(Err(err))`.
    pub fn reject(self, err: E) -> bool {
        self.complete(Err(err))
    }
}

impl<T, E> fmt::Debug for LazyCompleter<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_completer(self.attempt, self.is_current(), f)
    }
}

/// Reusable loading state machine for an on-demand feature, asset, module, or data pack.
///
/// Owns its visible [`LazyState<T, LazyError<E>>`], monotonic 64-bit fencing counter, virtual
/// deadline / backoff timer phase, and optional [`Waker`] + off-thread completion mailbox.
pub struct LazySlot<T, E = String> {
    raw: RawLazySlot,
    retry_if: Option<fn(&E) -> bool>,
    next_gen: u64,
    state: LazyState<T, LazyError<E>>,
    shared: Arc<Shared<T, E>>,
}

impl<T, E> Default for LazySlot<T, E> {
    fn default() -> Self {
        Self::new(LazyOptions::default())
    }
}

impl<T, E> LazySlot<T, E> {
    /// Creates an [`LazyState::Idle`] slot with `options` and no waker.
    pub fn new(options: LazyOptions) -> Self {
        Self::create(options, None)
    }

    /// Creates an [`LazyState::Idle`] slot with `options` and an attached [`Waker`].
    pub fn with_waker(options: LazyOptions, waker: Waker) -> Self {
        Self::create(options, Some(waker))
    }

    fn create(options: LazyOptions, waker: Option<Waker>) -> Self {
        Self {
            raw: RawLazySlot::new(options),
            retry_if: None,
            next_gen: 0,
            state: LazyState::Idle,
            shared: Arc::new(Shared {
                active_attempt: AtomicU64::new(0),
                inner: Mutex::new(Mailbox { pending: None, waker }),
            }),
        }
    }

    /// Configures a predicate determining whether a [`LazyError::Load`] failure is eligible for
    /// automatic retry backoff.
    ///
    /// When `predicate(&err)` returns `false`, the slot skips automatic retry backoff and settles
    /// immediately to [`LazyState::Failed(LazyError::Load(err))`] even when
    /// `options.max_retries > 0`. Deadline timeouts ([`LazyError::TimedOut`]) always remain
    /// eligible for automatic retries while retries remain.
    pub const fn with_retry_if(mut self, predicate: fn(&E) -> bool) -> Self {
        self.retry_if = Some(predicate);
        self
    }

    /// Replaces or clears the predicate determining whether [`LazyError::Load`] failures are
    /// eligible for automatic retry backoff.
    ///
    /// Passing `None` restores the default behavior where every load error follows
    /// `options.max_retries`.
    pub fn set_retry_if(&mut self, predicate: Option<fn(&E) -> bool>) {
        self.retry_if = predicate;
    }

    /// Attaches or replaces the [`Waker`] invoked once when the slot transitions out of
    /// [`LazyState::Loading`] into [`LazyState::Ready`] or [`LazyState::Failed`] (or when a
    /// current off-thread [`LazyCompleter`] deposits a reply).
    pub fn set_waker(&mut self, waker: Waker) {
        let old = lock_unpoisoned(&self.shared.inner).waker.replace(waker);
        drop_waker(old);
    }

    /// Removes any attached [`Waker`].
    pub fn clear_waker(&mut self) {
        let old = lock_unpoisoned(&self.shared.inner).waker.take();
        drop_waker(old);
    }

    /// Returns the configured [`LazyOptions`].
    pub const fn options(&self) -> LazyOptions {
        self.raw.options()
    }

    /// Replaces the [`LazyOptions`] used for subsequent load attempts and retries.
    pub fn set_options(&mut self, options: LazyOptions) {
        self.raw.set_options(options);
    }

    /// Returns the current visible [`LazyState`].
    pub const fn state(&self) -> &LazyState<T, LazyError<E>> {
        &self.state
    }

    /// Returns `true` when [`LazyState::Idle`].
    pub const fn is_idle(&self) -> bool {
        self.state.is_idle()
    }

    /// Returns `true` when [`LazyState::Loading`] (either in flight or waiting out automatic
    /// retry backoff).
    pub const fn is_loading(&self) -> bool {
        self.state.is_loading()
    }

    /// Returns `true` when [`LazyState::Ready`].
    pub const fn is_ready(&self) -> bool {
        self.state.is_ready()
    }

    /// Returns `true` when [`LazyState::Failed`].
    pub const fn is_failed(&self) -> bool {
        self.state.is_failed()
    }

    /// Borrows the loaded value when [`LazyState::Ready`].
    pub const fn value(&self) -> Option<&T> {
        self.state.as_ready()
    }

    /// Mutably borrows the loaded value when [`LazyState::Ready`].
    pub fn value_mut(&mut self) -> Option<&mut T> {
        self.state.as_ready_mut()
    }

    /// Borrows the failure reason when [`LazyState::Failed`].
    pub const fn error(&self) -> Option<&LazyError<E>> {
        self.state.as_failed()
    }

    /// Returns the currently in-flight [`Attempt`], or `None` when idle, settled, or waiting out
    /// automatic retry backoff.
    pub const fn active_attempt(&self) -> Option<Attempt> {
        self.raw.active_attempt()
    }

    /// Returns the [`Attempt`] that last settled this slot into [`LazyState::Ready`] or
    /// [`LazyState::Failed`], or `None` while idle, in flight, or waiting out automatic retry
    /// backoff.
    pub const fn settled_attempt(&self) -> Option<Attempt> {
        self.raw.settled_attempt()
    }

    /// Logical clock timestamp (`Tx::clock` seconds) of the next pending deadline or automatic
    /// retry backoff timer, if any.
    pub const fn next_wake_at(&self) -> Option<f64> {
        self.raw.next_wake_at()
    }

    /// Number of automatic retries already consumed in the current load cycle.
    pub const fn retries_used(&self) -> u32 {
        self.raw.retries_used()
    }

    /// Returns `true` while waiting out exponential backoff before launching the next automatic
    /// retry.
    pub const fn is_waiting_retry(&self) -> bool {
        self.raw.is_waiting_retry()
    }

    /// Starts loading if the slot is currently [`LazyState::Idle`]. No-op when already loading,
    /// ready, or failed.
    pub fn load(&mut self, now: f64) -> LazyStep {
        if !self.state.is_idle() {
            return LazyStep::default();
        }
        self.start_attempt(now, 0)
    }

    /// Explicitly triggers a fresh load from [`LazyState::Failed`], [`LazyState::Idle`], or while
    /// [`LazyState::Loading`] (superseding any in-flight attempt or backoff wait and resetting the
    /// automatic retry counter to `0`).
    ///
    /// No-op when already [`LazyState::Ready`]; call [`Self::reload`] to replace a ready value.
    pub fn retry(&mut self, now: f64) -> LazyStep {
        if self.state.is_ready() {
            return LazyStep::default();
        }
        self.start_attempt(now, 0)
    }

    /// Unconditionally starts a fresh load attempt from any state (`Idle`, `Loading`, `Ready`, or
    /// `Failed`), superseding any in-flight attempt and resetting the automatic retry counter.
    pub fn reload(&mut self, now: f64) -> LazyStep {
        self.start_attempt(now, 0)
    }

    /// Resets the slot to [`LazyState::Idle`], superseding any in-flight attempt, clearing queued
    /// off-thread replies, and emitting [`LazyEffect::CancelWake`] if a timer was armed.
    ///
    /// The monotonic attempt counter is never rewound, so replies from earlier attempts remain
    /// permanently stale.
    pub fn reset(&mut self) -> LazyStep {
        let Some(step) = self.raw.reset(self.shared.as_ref(), self.state.is_idle()) else {
            return LazyStep::default();
        };
        self.replace_state(LazyState::Idle);
        step
    }

    /// Creates a one-shot, thread-safe [`LazyCompleter`] bound to `attempt`.
    ///
    /// Explicitly rejects `Attempt(0)` (the reserved disarmed sentinel) and any attempt that is
    /// not currently in flight, returning a permanently disarmed completer whose
    /// [`LazyCompleter::is_current`] is `false` and whose completion methods return `false`
    /// without mutating state or waking.
    pub fn completer(&self, attempt: Attempt) -> LazyCompleter<T, E> {
        let armed = self.raw.matches_in_flight(attempt)
            && self.shared.active_attempt.load(Ordering::Acquire) == attempt.0;
        LazyCompleter { attempt, armed, shared: Arc::clone(&self.shared) }
    }

    /// Synchronously delivers `result` for `attempt` at logical clock `now`.
    ///
    /// Stale replies (where `attempt` is not the active in-flight attempt) are silently ignored
    /// with `changed == false`, no effects, and no wake.
    pub fn complete(&mut self, attempt: Attempt, result: Result<T, E>, now: f64) -> LazyStep {
        self.apply_outcome(attempt, result, now, false)
    }

    /// Convenience for `self.complete(attempt, Ok(value), 0.0)`.
    pub fn resolve(&mut self, attempt: Attempt, value: T) -> LazyStep {
        self.apply_outcome(attempt, Ok(value), 0.0, false)
    }

    /// Convenience for `self.complete(attempt, Err(err), now)`.
    pub fn fail(&mut self, attempt: Attempt, err: E, now: f64) -> LazyStep {
        self.apply_outcome(attempt, Err(err), now, false)
    }

    /// Advances the slot at virtual/logical clock `now` (`Tx::clock` seconds):
    ///
    /// 1. Drains any reply delivered off-thread through a [`LazyCompleter`].
    /// 2. Checks whether an active attempt's deadline elapsed (`now >= deadline`), scheduling an
    ///    automatic retry or transitioning `Loading -> Failed(LazyError::TimedOut)`.
    /// 3. Checks whether an automatic retry backoff timer elapsed (`now >= retry_at`), launching
    ///    the next fenced [`Attempt`].
    pub fn poll(&mut self, now: f64) -> LazyStep {
        let (in_flight_attempt, deadline_due) = self.raw.poll_probe(now);
        let (pending, timed_out) = self.shared.poll_mailbox(in_flight_attempt, deadline_due);
        if let Some((attempt, result)) = pending {
            if self.raw.matches_in_flight(attempt) {
                return self.apply_outcome(attempt, result, now, true);
            }
            let mut stale = Some(result);
            drop_quietly(&mut || drop(stale.take()));
        }
        match self.raw.poll_timer(
            &mut self.next_gen,
            self.shared.as_ref(),
            now,
            timed_out,
            self.state.is_loading(),
        ) {
            PollAction::Step(step) => step,
            PollAction::SetLoading(step) => {
                self.replace_state(LazyState::Loading);
                step
            }
            PollAction::SetTimedOut => {
                self.replace_state(LazyState::Failed(LazyError::TimedOut));
                finish_terminal(self.shared.as_ref(), true, false)
            }
        }
    }

    #[inline]
    fn replace_state(&mut self, next: LazyState<T, LazyError<E>>) {
        let old_state = std::mem::replace(&mut self.state, next);
        drop(old_state);
    }

    #[inline]
    fn start_attempt(&mut self, now: f64, retries_used: u32) -> LazyStep {
        let step = self.raw.start_attempt(
            &mut self.next_gen,
            self.shared.as_ref(),
            now,
            retries_used,
            self.state.is_loading(),
        );
        self.replace_state(LazyState::Loading);
        step
    }

    #[inline]
    fn apply_outcome(
        &mut self,
        attempt: Attempt,
        result: Result<T, E>,
        now: f64,
        already_woken: bool,
    ) -> LazyStep {
        let Some((had_timer, retries_used)) =
            self.raw.claim_outcome(self.shared.as_ref(), attempt, already_woken)
        else {
            drop(result);
            return LazyStep::default();
        };
        match result {
            Ok(value) => {
                self.settle_terminal(attempt, LazyState::Ready(value), had_timer, already_woken)
            }
            Err(err) => {
                let allow_retry = self.retry_if.is_none_or(|pred| pred(&err));
                self.settle_failure(
                    attempt,
                    LazyError::Load(err),
                    now,
                    FailureCtx { retries_used, had_timer, already_woken, allow_retry },
                )
            }
        }
    }

    #[inline]
    fn settle_failure(
        &mut self,
        attempt: Attempt,
        err: LazyError<E>,
        now: f64,
        ctx: FailureCtx,
    ) -> LazyStep {
        match plan_retry(self.raw.options(), ctx.retries_used, now, ctx.allow_retry) {
            RetryPlan::Settle => self.settle_terminal(
                attempt,
                LazyState::Failed(err),
                ctx.had_timer,
                ctx.already_woken,
            ),
            RetryPlan::Immediate(next_retry) => {
                drop(err);
                self.start_attempt(now, next_retry)
            }
            RetryPlan::Backoff { retry_at, retries_used } => {
                drop(err);
                self.raw.enter_backoff(self.shared.as_ref(), retry_at, retries_used)
            }
        }
    }

    #[inline]
    fn settle_terminal(
        &mut self,
        attempt: Attempt,
        next: LazyState<T, LazyError<E>>,
        had_timer: bool,
        already_woken: bool,
    ) -> LazyStep {
        self.raw.begin_terminal(self.shared.as_ref(), attempt);
        self.replace_state(next);
        finish_terminal(self.shared.as_ref(), had_timer, already_woken)
    }
}

impl<T: fmt::Debug, E: fmt::Debug> fmt::Debug for LazySlot<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.raw.fmt_debug(&self.state, f)
    }
}

impl<T, E> Drop for LazySlot<T, E> {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        let (mut stale, waker) = {
            let mut mailbox = lock_unpoisoned(&self.shared.inner);
            self.shared.active_attempt.store(0, Ordering::Release);
            (mailbox.pending.take(), mailbox.waker.take())
        };
        finish_drop(stale.is_some(), &mut || drop(stale.take()), waker);
    }
}

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod tests;
