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
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::Waker;
use crate::machine::Effects;
use crate::sync::lock_unpoisoned;

mod types;
pub use types::{
    Attempt, DEFAULT_DEADLINE, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, LazyEffect,
    LazyError, LazyOptions, LazyState, LazyStep,
};

/// Internal timing phase paired with [`LazyState`]. Data exists only in the phase where it is
/// valid — never a cluster of loose booleans and optional timestamps.
#[derive(Clone, Copy, Debug)]
enum Phase {
    /// Matches `Idle`, `Ready(_)`, or `Failed(_)`.
    Settled,
    /// A fenced load attempt is actively running.
    InFlight {
        attempt: Attempt,
        deadline: Option<f64>,
        retries_used: u32,
    },
    /// Waiting out bounded exponential backoff before launching the next automatic retry.
    Backoff {
        retry_at: f64,
        retries_used: u32,
    },
}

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

/// Issues the next non-zero monotonic 64-bit fencing [`Attempt`] (`Attempt(0)` is reserved as
/// the disarmed / "no active attempt" sentinel and is never issued).
fn next_attempt(counter: &mut u64) -> Attempt {
    let mut next = counter.wrapping_add(1);
    if next == 0 {
        next = 1;
    }
    *counter = next;
    Attempt(next)
}

/// Computes `now + deadline` on the logical clock, returning `None` if no deadline is configured
/// or either value is non-finite.
fn deadline_at(now: f64, deadline: Option<Duration>) -> Option<f64> {
    if !now.is_finite() {
        return None;
    }
    let span = deadline?;
    let due = now + span.as_secs_f64();
    due.is_finite().then_some(due)
}

enum PollTimer {
    None,
    TimedOut { attempt: Attempt, retries_used: u32 },
    Retry { retries_used: u32 },
}

enum RetryPlan {
    Settle,
    Immediate(u32),
    Backoff { retry_at: f64, retries_used: u32 },
}

struct FailureCtx {
    retries_used: u32,
    had_timer: bool,
    already_woken: bool,
    allow_retry: bool,
}

impl Phase {
    const fn active_attempt(self) -> Option<Attempt> {
        match self {
            Self::InFlight { attempt, .. } => Some(attempt),
            Self::Settled | Self::Backoff { .. } => None,
        }
    }

    const fn next_wake_at(self) -> Option<f64> {
        match self {
            Self::InFlight { deadline, .. } => deadline,
            Self::Backoff { retry_at, .. } => Some(retry_at),
            Self::Settled => None,
        }
    }

    const fn retries_used(self) -> u32 {
        match self {
            Self::InFlight { retries_used, .. } | Self::Backoff { retries_used, .. } => retries_used,
            Self::Settled => 0,
        }
    }

    fn matches_in_flight(self, attempt: Attempt) -> bool {
        attempt.0 != 0 && matches!(self, Self::InFlight { attempt: cur, .. } if cur == attempt)
    }

    fn match_outcome(self, attempt: Attempt) -> Option<(bool, u32)> {
        if attempt.0 == 0 {
            return None;
        }
        match self {
            Self::InFlight { attempt: cur, deadline, retries_used } if cur == attempt => {
                Some((deadline.is_some(), retries_used))
            }
            Self::Settled | Self::InFlight { .. } | Self::Backoff { .. } => None,
        }
    }

    fn poll_probe(self, now: f64) -> (Option<Attempt>, bool) {
        match self {
            Self::InFlight { attempt, deadline: Some(due), .. } => {
                (Some(attempt), now.is_finite() && now >= due)
            }
            Self::InFlight { attempt, deadline: None, .. } => (Some(attempt), false),
            Self::Settled | Self::Backoff { .. } => (None, false),
        }
    }

    fn poll_timer_action(self, now: f64, timed_out: bool) -> PollTimer {
        if !now.is_finite() {
            return PollTimer::None;
        }
        match self {
            Self::InFlight { attempt, deadline: Some(_), retries_used } if timed_out => {
                PollTimer::TimedOut { attempt, retries_used }
            }
            Self::Backoff { retry_at, retries_used } if now >= retry_at => {
                PollTimer::Retry { retries_used }
            }
            Self::Settled | Self::InFlight { .. } | Self::Backoff { .. } => PollTimer::None,
        }
    }
}

#[inline(never)]
fn try_claim_attempt(active: &AtomicU64, attempt: Attempt) -> bool {
    active.compare_exchange(attempt.0, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

#[inline(never)]
fn drop_quietly(drop_fn: &mut dyn FnMut()) {
    catch_unwind(AssertUnwindSafe(drop_fn)).ok();
}

#[inline(never)]
fn wake_quietly(waker: Option<Waker>) {
    if let Some(wake) = waker {
        catch_unwind(AssertUnwindSafe(|| wake())).ok();
    }
}

#[inline(never)]
fn drop_waker(waker: Option<Waker>) { drop(waker); }

#[cold]
#[inline(never)]
fn finish_drop(has_stale: bool, drop_stale: &mut dyn FnMut(), waker: Option<Waker>) {
    if has_stale { drop_quietly(drop_stale); }
    drop_waker(waker);
}

#[inline(never)]
fn finish_complete(was_rejected: bool, drop_rejected: &mut dyn FnMut(), waker: Option<Waker>) -> bool {
    if was_rejected {
        drop_quietly(drop_rejected);
        return false;
    }
    wake_quietly(waker);
    true
}

#[inline(never)]
fn decide_poll_mailbox(
    active: &AtomicU64,
    has_pending: bool,
    in_flight: Option<Attempt>,
    deadline_due: bool,
) -> (bool, bool) {
    if has_pending {
        if let Some(attempt) = in_flight {
            try_claim_attempt(active, attempt);
        }
        (true, false)
    } else if deadline_due {
        (false, in_flight.is_some_and(|a| try_claim_attempt(active, a)))
    } else {
        (false, false)
    }
}

#[inline(never)]
fn settled_step(had_timer: bool) -> LazyStep {
    let effects = if had_timer {
        Effects::one(LazyEffect::CancelWake)
    } else {
        Effects::none()
    };
    LazyStep { changed: true, effects }
}

#[inline(never)]
fn backoff_step(retry_at: f64) -> LazyStep {
    LazyStep { changed: false, effects: Effects::one(LazyEffect::WakeAt(retry_at)) }
}

#[inline(never)]
fn plan_start(next_gen: &mut u64, options: LazyOptions, phase: Phase, now: f64) -> (Attempt, Option<f64>, bool) {
    (next_attempt(next_gen), deadline_at(now, options.deadline), phase.next_wake_at().is_some())
}

#[inline(never)]
fn build_start_step(attempt: Attempt, deadline: Option<f64>, had_timer: bool, was_loading: bool) -> LazyStep {
    let mut effects = Effects::one(LazyEffect::StartLoad(attempt));
    if let Some(due) = deadline {
        effects.push(LazyEffect::WakeAt(due));
    } else if had_timer {
        effects.push(LazyEffect::CancelWake);
    }
    LazyStep { changed: !was_loading, effects }
}

#[inline(never)]
fn plan_retry(options: LazyOptions, retries_used: u32, now: f64, allow_retry: bool) -> RetryPlan {
    if !allow_retry || retries_used >= options.max_retries {
        return RetryPlan::Settle;
    }
    let next_retry = retries_used + 1;
    let backoff = options.backoff_for(next_retry);
    if !backoff.is_zero() && now.is_finite() {
        let retry_at = now + backoff.as_secs_f64();
        if retry_at.is_finite() {
            return RetryPlan::Backoff { retry_at, retries_used: next_retry };
        }
    }
    RetryPlan::Immediate(next_retry)
}

#[inline(never)]
fn fmt_completer(attempt: Attempt, current: bool, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("LazyCompleter")
        .field("attempt", &attempt)
        .field("current", &current)
        .finish()
}

#[inline(never)]
fn fmt_slot(
    options: &LazyOptions,
    state: &dyn fmt::Debug,
    phase: Phase,
    settled_attempt: Option<Attempt>,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.debug_struct("LazySlot")
        .field("options", options)
        .field("state", state)
        .field("active_attempt", &phase.active_attempt())
        .field("settled_attempt", &settled_attempt)
        .field("next_wake_at", &phase.next_wake_at())
        .field("retries_used", &phase.retries_used())
        .finish()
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
        if !self.armed || self.attempt.0 == 0 {
            let mut rejected = Some(result);
            drop_quietly(&mut || drop(rejected.take()));
            return false;
        }
        let (waker, mut rejected) = {
            let mut mailbox = lock_unpoisoned(&self.shared.inner);
            // Atomically disarm the active attempt strictly before storing the reply or waking,
            // so a concurrent second completer for the same attempt never enters a gap.
            if try_claim_attempt(&self.shared.active_attempt, self.attempt) {
                mailbox.pending = Some((self.attempt, result));
                (mailbox.waker.clone(), None)
            } else {
                (None, Some(result))
            }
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
    options: LazyOptions,
    retry_if: Option<fn(&E) -> bool>,
    next_gen: u64,
    settled_attempt: Option<Attempt>,
    state: LazyState<T, LazyError<E>>,
    phase: Phase,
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
            options,
            retry_if: None,
            next_gen: 0,
            settled_attempt: None,
            state: LazyState::Idle,
            phase: Phase::Settled,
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
        self.options
    }

    /// Replaces the [`LazyOptions`] used for subsequent load attempts and retries.
    pub fn set_options(&mut self, options: LazyOptions) {
        self.options = options;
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
        self.phase.active_attempt()
    }

    /// Returns the [`Attempt`] that last settled this slot into [`LazyState::Ready`] or
    /// [`LazyState::Failed`], or `None` while idle, in flight, or waiting out automatic retry
    /// backoff.
    pub const fn settled_attempt(&self) -> Option<Attempt> {
        self.settled_attempt
    }

    /// Logical clock timestamp (`Tx::clock` seconds) of the next pending deadline or automatic
    /// retry backoff timer, if any.
    pub const fn next_wake_at(&self) -> Option<f64> {
        self.phase.next_wake_at()
    }

    /// Number of automatic retries already consumed in the current load cycle.
    pub const fn retries_used(&self) -> u32 {
        self.phase.retries_used()
    }

    /// Returns `true` while waiting out exponential backoff before launching the next automatic
    /// retry.
    pub const fn is_waiting_retry(&self) -> bool {
        matches!(self.phase, Phase::Backoff { .. })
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
        if self.state.is_idle() && matches!(self.phase, Phase::Settled) {
            return LazyStep::default();
        }
        let had_timer = self.next_wake_at().is_some();
        self.disarm();
        self.phase = Phase::Settled;
        self.settled_attempt = None;
        let old_state = std::mem::replace(&mut self.state, LazyState::Idle);
        drop(old_state);
        settled_step(had_timer)
    }

    /// Creates a one-shot, thread-safe [`LazyCompleter`] bound to `attempt`.
    ///
    /// Explicitly rejects `Attempt(0)` (the reserved disarmed sentinel) and any attempt that is
    /// not currently in flight, returning a permanently disarmed completer whose
    /// [`LazyCompleter::is_current`] is `false` and whose completion methods return `false`
    /// without mutating state or waking.
    pub fn completer(&self, attempt: Attempt) -> LazyCompleter<T, E> {
        let armed = self.phase.matches_in_flight(attempt)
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
        let (in_flight_attempt, deadline_due) = self.phase.poll_probe(now);
        let (pending, timed_out) = {
            let mut mailbox = lock_unpoisoned(&self.shared.inner);
            // Atomically disarm strictly before taking the reply so no concurrent
            // completer can ever enter the gap after the mailbox is emptied.
            let (take, timed_out) = decide_poll_mailbox(
                &self.shared.active_attempt,
                mailbox.pending.is_some(),
                in_flight_attempt,
                deadline_due,
            );
            (if take { mailbox.pending.take() } else { None }, timed_out)
        };
        if let Some((attempt, result)) = pending {
            if self.phase.matches_in_flight(attempt) {
                return self.apply_outcome(attempt, result, now, true);
            }
            let mut stale = Some(result);
            drop_quietly(&mut || drop(stale.take()));
        }
        match self.phase.poll_timer_action(now, timed_out) {
            PollTimer::TimedOut { attempt, retries_used } => self.settle_failure(
                attempt,
                LazyError::TimedOut,
                now,
                FailureCtx { retries_used, had_timer: true, already_woken: false, allow_retry: true },
            ),
            PollTimer::Retry { retries_used } => self.start_attempt(now, retries_used),
            PollTimer::None => LazyStep::default(),
        }
    }

    #[inline(never)]
    fn start_attempt(&mut self, now: f64, retries_used: u32) -> LazyStep {
        let was_loading = self.state.is_loading();
        let (attempt, deadline, had_timer) = plan_start(&mut self.next_gen, self.options, self.phase, now);
        self.set_active_and_drain(attempt.0);
        self.phase = Phase::InFlight { attempt, deadline, retries_used };
        self.settled_attempt = None;
        let old_state = std::mem::replace(&mut self.state, LazyState::Loading);
        drop(old_state);
        build_start_step(attempt, deadline, had_timer, was_loading)
    }

    #[inline(never)]
    fn apply_outcome(&mut self, attempt: Attempt, result: Result<T, E>, now: f64, already_woken: bool) -> LazyStep {
        let Some((had_timer, retries_used)) = self.phase.match_outcome(attempt) else {
            drop(result);
            return LazyStep::default();
        };
        if !already_woken {
            let claimed = {
                let _mailbox = lock_unpoisoned(&self.shared.inner);
                try_claim_attempt(&self.shared.active_attempt, attempt)
            };
            if !claimed {
                drop(result);
                return LazyStep::default();
            }
        }
        match result {
            Ok(value) => self.settle_terminal(attempt, LazyState::Ready(value), had_timer, already_woken),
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

    #[inline(never)]
    fn settle_failure(&mut self, attempt: Attempt, err: LazyError<E>, now: f64, ctx: FailureCtx) -> LazyStep {
        match plan_retry(self.options, ctx.retries_used, now, ctx.allow_retry) {
            RetryPlan::Settle => {
                self.settle_terminal(attempt, LazyState::Failed(err), ctx.had_timer, ctx.already_woken)
            }
            RetryPlan::Immediate(next_retry) => {
                drop(err);
                self.start_attempt(now, next_retry)
            }
            RetryPlan::Backoff { retry_at, retries_used } => {
                drop(err);
                self.disarm();
                self.phase = Phase::Backoff { retry_at, retries_used };
                self.settled_attempt = None;
                backoff_step(retry_at)
            }
        }
    }

    #[inline(never)]
    fn settle_terminal(
        &mut self,
        attempt: Attempt,
        next: LazyState<T, LazyError<E>>,
        had_timer: bool,
        already_woken: bool,
    ) -> LazyStep {
        self.disarm();
        self.phase = Phase::Settled;
        self.settled_attempt = Some(attempt);
        let old_state = std::mem::replace(&mut self.state, next);
        drop(old_state);
        if !already_woken {
            self.fire_waker();
        }
        settled_step(had_timer)
    }

    fn set_active_and_drain(&self, active: u64) {
        let mut stale = {
            let mut mailbox = lock_unpoisoned(&self.shared.inner);
            self.shared.active_attempt.store(active, Ordering::Release);
            mailbox.pending.take()
        };
        if stale.is_some() {
            drop_quietly(&mut || drop(stale.take()));
        }
    }

    fn disarm(&self) {
        self.set_active_and_drain(0);
    }

    fn fire_waker(&self) {
        let waker = lock_unpoisoned(&self.shared.inner).waker.clone();
        wake_quietly(waker);
    }
}

impl<T: fmt::Debug, E: fmt::Debug> fmt::Debug for LazySlot<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_slot(&self.options, &self.state, self.phase, self.settled_attempt, f)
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