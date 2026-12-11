//! Data types for [`crate::lazy`]: [`Attempt`], [`LazyOptions`], [`LazyState`], [`LazyError`],
//! [`LazyEffect`], and [`LazyStep`].

use std::fmt;
use std::time::Duration;

use crate::machine::Effects;

/// Monotonic 64-bit fencing token identifying a single [`super::LazySlot`] load attempt.
///
/// `Attempt(0)` is reserved as the disarmed / "no active attempt" sentinel: it is never issued
/// by [`super::LazySlot`] and is always rejected by [`super::LazySlot::completer`],
/// [`super::LazySlot::complete`], [`super::LazySlot::resolve`], and [`super::LazySlot::fail`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Attempt(pub u64);

/// Default per-attempt deadline when none is overridden (`30 s`).
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(30);

/// Default delay before the first automatic retry (`250 ms`).
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);

/// Default upper bound on exponential retry backoff (`8 s`).
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(8);

/// Configuration for a [`super::LazySlot`]: per-attempt deadline, bounded automatic retries, and
/// exponential retry backoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LazyOptions {
    /// Maximum time a single in-flight attempt may run before timing out (`None` disables the
    /// deadline timer).
    pub deadline: Option<Duration>,
    /// Maximum number of automatic retries after an initial attempt fails or times out (`0`
    /// disables automatic retries; explicit [`super::LazySlot::retry`] always remains available).
    pub max_retries: u32,
    /// Delay before the first automatic retry. Subsequent retries double up to
    /// [`Self::max_backoff`].
    pub initial_backoff: Duration,
    /// Maximum delay between automatic retries.
    pub max_backoff: Duration,
}

impl Default for LazyOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl LazyOptions {
    /// Default options: `30 s` deadline, `0` automatic retries (opt-in so permanent 404s do not
    /// spin in the background), and `250 ms ..= 8 s` exponential backoff once retries are enabled.
    pub const fn new() -> Self {
        Self {
            deadline: Some(DEFAULT_DEADLINE),
            max_retries: 0,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
        }
    }

    /// Sets the per-attempt deadline (`None` disables deadlines).
    pub const fn with_deadline(mut self, deadline: Option<Duration>) -> Self {
        self.deadline = deadline;
        self
    }

    /// Sets the maximum number of automatic retries after an initial failure or timeout.
    pub const fn with_max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Sets the initial and maximum exponential backoff delays for automatic retries.
    pub const fn with_backoff(mut self, initial: Duration, max: Duration) -> Self {
        self.initial_backoff = initial;
        self.max_backoff = max;
        self
    }

    /// Computes the capped exponential backoff delay for a 1-based `retry_index` (`1` ->
    /// `initial_backoff`, `2` -> `2 * initial_backoff`, ..., capped at `max_backoff`).
    pub fn backoff_for(&self, retry_index: u32) -> Duration {
        if self.initial_backoff.is_zero() || self.max_backoff.is_zero() || retry_index == 0 {
            return Duration::ZERO;
        }
        let mut delay = self.initial_backoff;
        if delay >= self.max_backoff {
            return self.max_backoff;
        }
        for _ in 1..retry_index {
            delay = delay.saturating_mul(2);
            if delay >= self.max_backoff {
                return self.max_backoff;
            }
        }
        delay
    }
}

/// Visible loading state for an on-demand value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LazyState<T, E> {
    /// No load has been started yet, or the slot was reset.
    #[default]
    Idle,
    /// A load attempt (or bounded automatic retry backoff) is in progress.
    Loading,
    /// The latest load succeeded with `T`.
    Ready(T),
    /// The latest load failed with `E` (and no automatic retry remains).
    Failed(E),
}

impl<T, E> LazyState<T, E> {
    /// Returns `true` when in [`Self::Idle`].
    pub const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Returns `true` when in [`Self::Loading`].
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// Returns `true` when in [`Self::Ready`].
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Returns `true` when in [`Self::Failed`].
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Borrows the ready value, if [`Self::Ready`].
    pub const fn as_ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Idle | Self::Loading | Self::Failed(_) => None,
        }
    }

    /// Mutably borrows the ready value, if [`Self::Ready`].
    pub fn as_ready_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Idle | Self::Loading | Self::Failed(_) => None,
        }
    }

    /// Borrows the error value, if [`Self::Failed`].
    pub const fn as_failed(&self) -> Option<&E> {
        match self {
            Self::Failed(err) => Some(err),
            Self::Idle | Self::Loading | Self::Ready(_) => None,
        }
    }

    /// Transforms a [`Self::Ready`] value while keeping other states unchanged.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> LazyState<U, E> {
        match self {
            Self::Idle => LazyState::Idle,
            Self::Loading => LazyState::Loading,
            Self::Ready(value) => LazyState::Ready(f(value)),
            Self::Failed(err) => LazyState::Failed(err),
        }
    }

    /// Transforms a [`Self::Failed`] error while keeping other states unchanged.
    pub fn map_err<F>(self, f: impl FnOnce(E) -> F) -> LazyState<T, F> {
        match self {
            Self::Idle => LazyState::Idle,
            Self::Loading => LazyState::Loading,
            Self::Ready(value) => LazyState::Ready(value),
            Self::Failed(err) => LazyState::Failed(f(err)),
        }
    }
}

/// Failure reason stored in [`super::LazySlot`]'s [`LazyState::Failed`] variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LazyError<E> {
    /// The loader reported an application error.
    Load(E),
    /// The in-flight load attempt exceeded its configured [`LazyOptions::deadline`].
    TimedOut,
}

impl<E> LazyError<E> {
    /// Returns `true` if this failure was caused by a deadline timeout.
    pub const fn is_timeout(&self) -> bool {
        matches!(self, Self::TimedOut)
    }

    /// Borrows the underlying loader error when [`Self::Load`].
    pub const fn as_load(&self) -> Option<&E> {
        match self {
            Self::Load(err) => Some(err),
            Self::TimedOut => None,
        }
    }

    /// Consumes this error and returns the underlying loader error when [`Self::Load`].
    pub fn into_load(self) -> Option<E> {
        match self {
            Self::Load(err) => Some(err),
            Self::TimedOut => None,
        }
    }
}

impl<E: fmt::Display> fmt::Display for LazyError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(err) => fmt::Display::fmt(err, f),
            Self::TimedOut => f.write_str("lazy load timed out"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for LazyError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(err) => Some(err),
            Self::TimedOut => None,
        }
    }
}

/// Side effect requested by a [`super::LazySlot`] transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LazyEffect {
    /// Start executing the load for this fenced [`Attempt`].
    StartLoad(Attempt),
    /// Arm or replace the slot's poll wake at logical clock time `due` (`Tx::clock` seconds)
    /// for the active deadline or automatic retry backoff timer.
    WakeAt(f64),
    /// Cancel any previously armed deadline or retry backoff wake for this slot.
    CancelWake,
}

/// Result of a [`super::LazySlot`] transition or [`super::LazySlot::poll`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LazyStep {
    /// `true` iff the visible [`LazyState`] changed (for example `Idle -> Loading`,
    /// `Loading -> Ready`, `Loading -> Failed`, `Failed -> Loading`, or `* -> Idle`).
    /// Return this from `AppSpec::poll` so the window redraws only on visible transitions.
    pub changed: bool,
    /// Ordered effects for the host to carry out (`StartLoad`, `WakeAt`, `CancelWake`).
    pub effects: Effects<LazyEffect>,
}

impl LazyStep {
    /// Returns the fenced [`Attempt`] started by this step, if any.
    pub fn started_attempt(&self) -> Option<Attempt> {
        let mut found = None;
        self.for_each_effect(|effect| {
            if let LazyEffect::StartLoad(attempt) = effect {
                found = Some(attempt);
            }
        });
        found
    }

    /// Returns the logical clock wake deadline requested by this step, if any.
    pub fn wake_at(&self) -> Option<f64> {
        let mut found = None;
        self.for_each_effect(|effect| {
            if let LazyEffect::WakeAt(due) = effect {
                found = Some(due);
            }
        });
        found
    }

    /// Returns `true` if this step requested cancelling a previously armed wake.
    pub fn cancels_wake(&self) -> bool {
        let mut found = false;
        self.for_each_effect(|effect| {
            if matches!(effect, LazyEffect::CancelWake) {
                found = true;
            }
        });
        found
    }

    /// Visits every [`LazyEffect`] in emission order without cloning.
    pub fn for_each_effect(&self, mut f: impl FnMut(LazyEffect)) {
        match &self.effects {
            Effects::None => {}
            Effects::One(a) => f(*a),
            Effects::Two(a, b) => {
                f(*a);
                f(*b);
            }
            Effects::Many(list) => {
                for effect in list {
                    f(*effect);
                }
            }
        }
    }
}