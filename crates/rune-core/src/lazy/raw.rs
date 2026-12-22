//! Non-generic timing phase, retry planning, mailbox coordination, and teardown helpers backing
//! [`super::LazySlot`] and [`super::LazyCompleter`].
//!
//! Keeping these transitions out of generic `LazySlot<T, E>` avoids monomorphizing the attempt,
//! deadline, backoff, formatting, and waker state machine for every `(T, E)` pair while keeping
//! [`super::LazyState`] and the single-mutex completion mailbox inline with zero `unsafe`.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::Waker;
use crate::machine::Effects;

use super::types::{Attempt, LazyEffect, LazyOptions, LazyStep};

/// Internal timing phase paired with [`super::LazyState`]. Data exists only in the phase where it
/// is valid — never a cluster of loose booleans and optional timestamps.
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

enum PollTimer {
    None,
    TimedOut { attempt: Attempt, retries_used: u32 },
    Retry { retries_used: u32 },
}

pub(super) enum RetryPlan {
    Settle,
    Immediate(u32),
    Backoff { retry_at: f64, retries_used: u32 },
}

pub(super) enum PollAction {
    Step(LazyStep),
    SetLoading(LazyStep),
    SetTimedOut,
}

/// Stack-borrowed hook into a typed slot's single-mutex completion mailbox so [`RawLazySlot`]
/// transitions stay non-generic without splitting the lock or boxing payloads.
pub(super) trait LazyMailbox {
    fn try_claim_locked(&self, attempt: Attempt) -> bool;
    fn set_active_and_drain(&self, active: u64);
    fn fire_waker(&self);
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

/// Non-generic state core shared across every [`super::LazySlot`] instantiation.
#[derive(Clone, Copy, Debug)]
pub(super) struct RawLazySlot {
    options: LazyOptions,
    settled_attempt: Option<Attempt>,
    phase: Phase,
}

impl RawLazySlot {
    pub(super) const fn new(options: LazyOptions) -> Self {
        Self { options, settled_attempt: None, phase: Phase::Settled }
    }

    pub(super) const fn options(&self) -> LazyOptions {
        self.options
    }

    pub(super) fn set_options(&mut self, options: LazyOptions) {
        self.options = options;
    }

    pub(super) const fn active_attempt(&self) -> Option<Attempt> {
        self.phase.active_attempt()
    }

    pub(super) const fn settled_attempt(&self) -> Option<Attempt> {
        self.settled_attempt
    }

    pub(super) const fn next_wake_at(&self) -> Option<f64> {
        self.phase.next_wake_at()
    }

    pub(super) const fn retries_used(&self) -> u32 {
        self.phase.retries_used()
    }

    pub(super) const fn is_waiting_retry(&self) -> bool {
        matches!(self.phase, Phase::Backoff { .. })
    }

    pub(super) fn matches_in_flight(&self, attempt: Attempt) -> bool {
        self.phase.matches_in_flight(attempt)
    }

    pub(super) fn poll_probe(&self, now: f64) -> (Option<Attempt>, bool) {
        self.phase.poll_probe(now)
    }

    #[inline(never)]
    pub(super) fn start_attempt(
        &mut self,
        next_gen: &mut u64,
        mailbox: &dyn LazyMailbox,
        now: f64,
        retries_used: u32,
        was_loading: bool,
    ) -> LazyStep {
        let attempt = next_attempt(next_gen);
        let deadline = deadline_at(now, self.options.deadline);
        let had_timer = self.phase.next_wake_at().is_some();
        mailbox.set_active_and_drain(attempt.0);
        self.phase = Phase::InFlight { attempt, deadline, retries_used };
        self.settled_attempt = None;
        let mut effects = Effects::one(LazyEffect::StartLoad(attempt));
        if let Some(due) = deadline {
            effects.push(LazyEffect::WakeAt(due));
        } else if had_timer {
            effects.push(LazyEffect::CancelWake);
        }
        LazyStep { changed: !was_loading, effects }
    }

    #[inline(never)]
    pub(super) fn reset(&mut self, mailbox: &dyn LazyMailbox, is_idle: bool) -> Option<LazyStep> {
        if is_idle && matches!(self.phase, Phase::Settled) {
            return None;
        }
        let had_timer = self.phase.next_wake_at().is_some();
        mailbox.set_active_and_drain(0);
        self.phase = Phase::Settled;
        self.settled_attempt = None;
        Some(settled_step(had_timer))
    }

    #[inline(never)]
    pub(super) fn claim_outcome(
        &self,
        mailbox: &dyn LazyMailbox,
        attempt: Attempt,
        already_woken: bool,
    ) -> Option<(bool, u32)> {
        let matched = self.phase.match_outcome(attempt)?;
        if !already_woken && !mailbox.try_claim_locked(attempt) {
            return None;
        }
        Some(matched)
    }

    #[inline(never)]
    pub(super) fn begin_terminal(&mut self, mailbox: &dyn LazyMailbox, attempt: Attempt) {
        mailbox.set_active_and_drain(0);
        self.phase = Phase::Settled;
        self.settled_attempt = Some(attempt);
    }

    #[inline(never)]
    pub(super) fn enter_backoff(
        &mut self,
        mailbox: &dyn LazyMailbox,
        retry_at: f64,
        retries_used: u32,
    ) -> LazyStep {
        mailbox.set_active_and_drain(0);
        self.phase = Phase::Backoff { retry_at, retries_used };
        self.settled_attempt = None;
        LazyStep { changed: false, effects: Effects::one(LazyEffect::WakeAt(retry_at)) }
    }

    #[inline(never)]
    pub(super) fn poll_timer(
        &mut self,
        next_gen: &mut u64,
        mailbox: &dyn LazyMailbox,
        now: f64,
        timed_out: bool,
        was_loading: bool,
    ) -> PollAction {
        match self.phase.poll_timer_action(now, timed_out) {
            PollTimer::TimedOut { attempt, retries_used } => {
                match plan_retry(self.options, retries_used, now, true) {
                    RetryPlan::Settle => {
                        self.begin_terminal(mailbox, attempt);
                        PollAction::SetTimedOut
                    }
                    RetryPlan::Immediate(next_retry) => PollAction::SetLoading(
                        self.start_attempt(next_gen, mailbox, now, next_retry, was_loading),
                    ),
                    RetryPlan::Backoff { retry_at, retries_used } => {
                        PollAction::Step(self.enter_backoff(mailbox, retry_at, retries_used))
                    }
                }
            }
            PollTimer::Retry { retries_used } => PollAction::SetLoading(
                self.start_attempt(next_gen, mailbox, now, retries_used, was_loading),
            ),
            PollTimer::None => PollAction::Step(LazyStep::default()),
        }
    }

    #[inline(never)]
    pub(super) fn fmt_debug(
        &self,
        state: &dyn fmt::Debug,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.debug_struct("LazySlot")
            .field("options", &self.options)
            .field("state", state)
            .field("active_attempt", &self.phase.active_attempt())
            .field("settled_attempt", &self.settled_attempt)
            .field("next_wake_at", &self.phase.next_wake_at())
            .field("retries_used", &self.phase.retries_used())
            .finish()
    }
}

/// Issues the next non-zero monotonic 64-bit fencing [`Attempt`] (`Attempt(0)` is reserved as
/// the disarmed / "no active attempt" sentinel and is never issued).
pub(super) fn next_attempt(counter: &mut u64) -> Attempt {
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

fn settled_step(had_timer: bool) -> LazyStep {
    let effects = if had_timer {
        Effects::one(LazyEffect::CancelWake)
    } else {
        Effects::none()
    };
    LazyStep { changed: true, effects }
}

#[inline(never)]
pub(super) fn finish_terminal(
    mailbox: &dyn LazyMailbox,
    had_timer: bool,
    already_woken: bool,
) -> LazyStep {
    if !already_woken {
        mailbox.fire_waker();
    }
    settled_step(had_timer)
}

#[inline(never)]
pub(super) fn plan_retry(
    options: LazyOptions,
    retries_used: u32,
    now: f64,
    allow_retry: bool,
) -> RetryPlan {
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
pub(super) fn try_claim_attempt(active: &AtomicU64, attempt: Attempt) -> bool {
    active.compare_exchange(attempt.0, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

#[inline(never)]
pub(super) fn drop_quietly(drop_fn: &mut dyn FnMut()) {
    catch_unwind(AssertUnwindSafe(drop_fn)).ok();
}

#[inline(never)]
pub(super) fn wake_quietly(waker: Option<Waker>) {
    if let Some(wake) = waker {
        catch_unwind(AssertUnwindSafe(|| wake())).ok();
    }
}

#[inline(never)]
pub(super) fn drop_waker(waker: Option<Waker>) {
    drop(waker);
}

#[cold]
#[inline(never)]
pub(super) fn finish_drop(
    has_stale: bool,
    drop_stale: &mut dyn FnMut(),
    waker: Option<Waker>,
) {
    if has_stale {
        drop_quietly(drop_stale);
    }
    drop_waker(waker);
}

#[inline(never)]
pub(super) fn finish_complete(
    was_rejected: bool,
    drop_rejected: &mut dyn FnMut(),
    waker: Option<Waker>,
) -> bool {
    if was_rejected {
        drop_quietly(drop_rejected);
        return false;
    }
    wake_quietly(waker);
    true
}

#[inline(never)]
pub(super) fn decide_poll_mailbox(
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
pub(super) fn fmt_completer(
    attempt: Attempt,
    current: bool,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.debug_struct("LazyCompleter")
        .field("attempt", &attempt)
        .field("current", &current)
        .finish()
}
