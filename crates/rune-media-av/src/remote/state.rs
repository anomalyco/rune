//! Explicit transport state machine, exponential backoff reconnect policy, and clock abstraction
//! for remote HTTP `Range` media streams.

use super::RemoteError;
use rune_core::machine::{Attempt, Seq};
use rune_core::time::{Instant, now};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Transport health and recovery state of a remote media stream.
///
/// Kept distinct from [`crate::PlayerState`] so playback lifecycle (`Loading`, `Ready`, `Playing`,
/// `Ended`) remains cleanly decoupled from transient network drops and cache-backed offline reads.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransportState {
    /// Stream constructed; no network range transfer has started yet.
    Idle,
    /// Healthy connection; most recent network probe or range fetch succeeded.
    Connected,
    /// Actively fetching uncached byte ranges over the network.
    Buffering,
    /// Recovering from a transient transport or server error with bounded exponential backoff.
    Reconnecting {
        /// 1-based retry attempt for the active outage.
        attempt: u32,
        /// Scheduled backoff delay before the next attempt, in milliseconds.
        backoff_ms: u64,
        /// Elapsed milliseconds since the first failure of this outage.
        offline_elapsed_ms: u64,
    },
    /// Sustained network outage (exceeded [`ReconnectPolicy::offline_threshold`] or retry window).
    /// Cached byte ranges may still be read while offline; subsequent uncached reads or
    /// [`super::HttpRangeStream::probe_reconnect`] recover cleanly back to [`Self::Connected`].
    Offline {
        /// Elapsed milliseconds spent offline during this outage.
        offline_elapsed_ms: u64,
        /// Consecutive transient failures observed during this outage.
        consecutive_failures: u32,
        /// `true` when at least one chunk is cached and readable while offline.
        cached_reads_available: bool,
    },
    /// Fatal, non-retryable error (such as 404/403, SSRF block, or mid-stream validator mismatch).
    Error(String),
}

impl TransportState {
    /// Returns `true` when [`Self::Connected`].
    #[must_use]
    pub const fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    /// Returns `true` when [`Self::Buffering`].
    #[must_use]
    pub const fn is_buffering(&self) -> bool {
        matches!(self, Self::Buffering)
    }

    /// Returns `true` when [`Self::Reconnecting`].
    #[must_use]
    pub const fn is_reconnecting(&self) -> bool {
        matches!(self, Self::Reconnecting { .. })
    }

    /// Returns `true` when [`Self::Offline`].
    #[must_use]
    pub const fn is_offline(&self) -> bool {
        matches!(self, Self::Offline { .. })
    }

    /// Returns `true` when [`Self::Error`].
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

impl fmt::Display for TransportState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Connected => f.write_str("connected"),
            Self::Buffering => f.write_str("buffering"),
            Self::Reconnecting { attempt, backoff_ms, offline_elapsed_ms } => write!(
                f,
                "reconnecting (attempt {attempt}, backoff {backoff_ms}ms, elapsed {offline_elapsed_ms}ms)"
            ),
            Self::Offline { offline_elapsed_ms, consecutive_failures, .. } => write!(
                f,
                "offline ({consecutive_failures} failures, elapsed {offline_elapsed_ms}ms)"
            ),
            Self::Error(msg) => write!(f, "error: {msg}"),
        }
    }
}

/// Snapshot of transport state and cumulative recovery metrics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportSnapshot {
    /// Current transport state.
    pub state: TransportState,
    /// Current state-machine attempt fencing token.
    pub attempt_token: Attempt,
    /// Consecutive transient failures in the current outage (`0` when healthy).
    pub consecutive_failures: u32,
    /// Total number of outages from which the stream successfully recovered.
    pub total_reconnects: u64,
    /// Cumulative network bytes fetched across all range responses.
    pub total_bytes_fetched: u64,
    /// Milliseconds elapsed in the current outage, or `0` when connected.
    pub current_outage_ms: u64,
}

/// Exponential backoff and outage recovery thresholds for [`TransportMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    /// Delay before the first retry attempt (default `100ms`).
    pub initial_backoff: Duration,
    /// Upper bound on any single backoff sleep (default `4s`).
    pub max_backoff: Duration,
    /// Exponential growth factor per consecutive attempt (default `2`, clamped to `>= 1`).
    pub backoff_multiplier: u32,
    /// Outage duration after which state transitions from `Reconnecting` to `Offline` (default
    /// `3s`).
    pub offline_threshold: Duration,
    /// Maximum outage window a single blocking read will wait through before surfacing
    /// [`RemoteError::Offline`] (default `35s` to survive a 30s drop cleanly).
    pub max_retry_window: Duration,
    /// Hard cap on retry attempts per blocking read to prevent spin loops (default `32`).
    pub max_attempts_per_read: u32,
    /// Upper clamp on server-supplied `Retry-After` delays (default `15s`).
    pub max_retry_after: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(4),
            backoff_multiplier: 2,
            offline_threshold: Duration::from_secs(3),
            max_retry_window: Duration::from_secs(35),
            max_attempts_per_read: 32,
            max_retry_after: Duration::from_secs(15),
        }
    }
}

impl ReconnectPolicy {
    /// Validates reconnect timing bounds.
    pub fn validate(&self) -> Result<(), RemoteError> {
        if self.backoff_multiplier == 0 {
            return Err(RemoteError::InvalidConfig(
                "backoff_multiplier must be at least 1".into(),
            ));
        }
        if self.max_backoff < self.initial_backoff {
            return Err(RemoteError::InvalidConfig(
                "max_backoff must be >= initial_backoff".into(),
            ));
        }
        if self.max_attempts_per_read == 0 {
            return Err(RemoteError::InvalidConfig(
                "max_attempts_per_read must be at least 1".into(),
            ));
        }
        Ok(())
    }

    /// Computes the bounded exponential backoff for a 1-based `attempt`, honoring an optional
    /// clamped `Retry-After` delay.
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        let initial_ms = u64::try_from(self.initial_backoff.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.max_backoff.as_millis()).unwrap_or(u64::MAX);
        let mult = u64::from(self.backoff_multiplier.max(1));
        let exp = attempt.saturating_sub(1).min(30);
        let mut delay_ms = initial_ms;
        for _ in 0..exp {
            delay_ms = delay_ms.saturating_mul(mult).min(max_ms);
            if delay_ms >= max_ms {
                break;
            }
        }
        let mut delay = Duration::from_millis(delay_ms.min(max_ms));
        if let Some(server_delay) = retry_after {
            let clamped = server_delay.min(self.max_retry_after);
            if clamped > delay {
                delay = clamped;
            }
        }
        delay
    }
}

/// Decision produced by [`TransportMachine::on_transient_failure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectDecision {
    /// Wait `backoff` (interruptibly) and retry the request.
    Retry {
        /// 1-based attempt number for this read.
        attempt: u32,
        /// Duration to sleep before retrying.
        backoff: Duration,
        /// Fencing token for this retry attempt.
        token: Attempt,
    },
    /// Outage exceeded the configured retry window or attempt ceiling; surface offline error
    /// without wedging the caller.
    GiveUp {
        /// Elapsed milliseconds since outage start.
        offline_elapsed_ms: u64,
    },
}

/// Event-driven cancellation signal with a lock-free fast path.
///
/// [`Self::cancel`] locks its mutex, increments a wrapping cancellation epoch, sets the flag, and
/// calls [`std::sync::Condvar::notify_all`] so a concurrent waiter in [`Self::wait_timeout`]
/// cannot miss the wakeup even if [`Self::reset`] clears the flag before it reacquires the mutex.
pub(super) struct CancelSignal {
    cancelled: AtomicBool,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    gate: Mutex<u64>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    cv: Condvar,
}

impl CancelSignal {
    /// Creates an uncancelled signal.
    #[must_use]
    pub(super) const fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            gate: Mutex::new(0),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            cv: Condvar::new(),
        }
    }

    /// Marks the signal cancelled, increments the cancellation epoch, and wakes every thread
    /// waiting in [`Self::wait_timeout`].
    pub(super) fn cancel(&self) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let mut guard = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = guard.wrapping_add(1);
            self.cancelled.store(true, Ordering::Release);
            self.cv.notify_all();
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        self.cancelled.store(true, Ordering::Release);
    }

    /// Clears the cancellation flag so subsequent waits proceed normally.
    pub(super) fn reset(&self) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let _guard = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            self.cancelled.store(false, Ordering::Release);
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        self.cancelled.store(false, Ordering::Release);
    }

    /// Returns `true` when [`Self::cancel`] is active (lock-free `Acquire` load).
    #[must_use]
    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Borrows the underlying flag for custom/mock [`RemoteClock`] implementations.
    #[must_use]
    pub(super) fn flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// Sleeps up to `duration` without polling, returning `false` if cancelled before or during
    /// the wait (including when [`Self::reset`] runs before this waiter reacquires the mutex), and
    /// `true` once `duration` elapses while uncancelled.
    #[must_use]
    pub(super) fn wait_timeout(&self, duration: Duration) -> bool {
        if self.is_cancelled() {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if duration.is_zero() {
                return !self.is_cancelled();
            }
            let deadline = now().checked_add(duration);
            let mut guard = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            let start_epoch = *guard;
            loop {
                if self.is_cancelled() || *guard != start_epoch {
                    return false;
                }
                guard = match deadline {
                    Some(deadline) => {
                        let remaining = deadline.saturating_duration_since(now());
                        if remaining.is_zero() {
                            return true;
                        }
                        self.cv
                            .wait_timeout(guard, remaining)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                    None => self
                        .cv
                        .wait(guard)
                        .unwrap_or_else(PoisonError::into_inner),
                };
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _unused_duration = duration;
            !self.is_cancelled()
        }
    }
}

/// Sleeps up to `duration`, using `signal`'s event-driven [`std::sync::Condvar`] wait on
/// [`SystemClock`] and delegating to [`RemoteClock::sleep_cancellable`] for custom/virtual test
/// clocks.
#[must_use]
pub(super) fn sleep_with_cancel(
    clock: &dyn RemoteClock,
    duration: Duration,
    signal: &CancelSignal,
) -> bool {
    if clock.is_wall_clock() {
        signal.wait_timeout(duration)
    } else {
        clock.sleep_cancellable(duration, signal.flag())
    }
}

/// Monotonic clock and cancellable sleeper abstraction for [`super::HttpRangeStream`].
///
/// Defaults to [`SystemClock`] (backed by `rune_core::time::now()`). Tests inject a deterministic
/// virtual clock to simulate multi-second network drops instantaneously.
pub trait RemoteClock: Send + Sync {
    /// Monotonic timestamp in milliseconds.
    fn now_ms(&self) -> u64;

    /// Sleeps up to `duration`, returning `false` early if `cancelled` becomes `true`.
    fn sleep_cancellable(&self, duration: Duration, cancelled: &AtomicBool) -> bool;

    /// Returns `true` for real wall/monotonic clocks so internal callers wait on a
    /// [`std::sync::Condvar`] via `CancelSignal` instead of polling a bare [`AtomicBool`].
    #[doc(hidden)]
    fn is_wall_clock(&self) -> bool {
        false
    }
}

/// Default monotonic clock backed by `rune_core::time::now()` (safe on native and `wasm32`).
#[derive(Debug)]
pub struct SystemClock {
    origin: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClock {
    /// Creates a new monotonic clock anchored at the current `rune_core::time::now()`.
    #[must_use]
    pub fn new() -> Self {
        Self { origin: now() }
    }
}

impl RemoteClock for SystemClock {
    fn now_ms(&self) -> u64 {
        let elapsed = now().saturating_duration_since(self.origin);
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }

    fn sleep_cancellable(&self, duration: Duration, cancelled: &AtomicBool) -> bool {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            // Retained only for direct callers of the public `&AtomicBool` trait method without a
            // `Condvar`; `HttpRangeStream` and probe retries wait on `CancelSignal` with zero
            // polling.
            const SLICE: Duration = Duration::from_millis(25);
            let mut remaining = duration;
            while !remaining.is_zero() {
                if cancelled.load(Ordering::Acquire) {
                    return false;
                }
                let step = remaining.min(SLICE);
                std::thread::sleep(step);
                remaining = remaining.saturating_sub(step);
            }
            !cancelled.load(Ordering::Acquire)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let _unused_duration = duration;
            !cancelled.load(Ordering::Acquire)
        }
    }

    fn is_wall_clock(&self) -> bool {
        true
    }
}

/// Pure, deterministic state machine managing [`TransportState`] transitions and reconnect timing.
#[derive(Clone, Debug)]
pub struct TransportMachine {
    policy: ReconnectPolicy,
    state: TransportState,
    seq: Seq,
    attempt_token: Attempt,
    outage_started_ms: Option<u64>,
    consecutive_failures: u32,
    total_reconnects: u64,
    total_bytes_fetched: u64,
}

impl TransportMachine {
    /// Creates a new transport machine in [`TransportState::Idle`].
    #[must_use]
    pub fn new(policy: ReconnectPolicy) -> Self {
        let mut seq = Seq::default();
        let attempt_token = seq.next();
        Self {
            policy,
            state: TransportState::Idle,
            seq,
            attempt_token,
            outage_started_ms: None,
            consecutive_failures: 0,
            total_reconnects: 0,
            total_bytes_fetched: 0,
        }
    }

    /// Current transport state.
    #[must_use]
    pub fn state(&self) -> &TransportState {
        &self.state
    }

    /// Reconnect policy used by this machine.
    #[must_use]
    pub const fn policy(&self) -> ReconnectPolicy {
        self.policy
    }

    /// Returns a snapshot of current state and counters at `now_ms`.
    #[must_use]
    pub fn snapshot(&self, now_ms: u64) -> TransportSnapshot {
        let current_outage_ms = self
            .outage_started_ms
            .map_or(0, |start| now_ms.saturating_sub(start));
        TransportSnapshot {
            state: self.state.clone(),
            attempt_token: self.attempt_token,
            consecutive_failures: self.consecutive_failures,
            total_reconnects: self.total_reconnects,
            total_bytes_fetched: self.total_bytes_fetched,
            current_outage_ms,
        }
    }

    /// Marks the beginning of a network fetch. Returns `true` if [`TransportState`] changed.
    pub fn begin_fetch(&mut self) -> bool {
        if matches!(self.state, TransportState::Idle | TransportState::Connected) {
            self.state = TransportState::Buffering;
            return true;
        }
        false
    }

    /// Records a successful network fetch of `bytes` bytes, transitioning cleanly back to
    /// [`TransportState::Connected`] and counting a reconnect if recovering from an outage.
    /// Returns `true` if [`TransportState`] changed.
    pub fn on_success(&mut self, bytes: u64) -> bool {
        self.total_bytes_fetched = self.total_bytes_fetched.saturating_add(bytes);
        let was_outage = self.outage_started_ms.is_some() || self.consecutive_failures > 0;
        self.outage_started_ms = None;
        self.consecutive_failures = 0;
        if was_outage {
            self.total_reconnects = self.total_reconnects.saturating_add(1);
        }
        let changed = self.state != TransportState::Connected;
        self.state = TransportState::Connected;
        changed
    }

    /// Records a transient transport/server failure at `now_ms` for a read that began at
    /// `read_started_ms` (1-based `read_attempt`), updates [`TransportState`] (`Reconnecting` or
    /// `Offline`), and returns whether to retry with backoff or give up on the current read.
    pub fn on_transient_failure(
        &mut self,
        now_ms: u64,
        read_started_ms: u64,
        read_attempt: u32,
        retry_after: Option<Duration>,
        cached_reads_available: bool,
    ) -> ReconnectDecision {
        let outage_start = *self.outage_started_ms.get_or_insert(now_ms);
        let outage_elapsed_ms = now_ms.saturating_sub(outage_start);
        let read_elapsed_ms = now_ms.saturating_sub(read_started_ms);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let token = self.seq.next();
        self.attempt_token = token;

        let max_window_ms =
            u64::try_from(self.policy.max_retry_window.as_millis()).unwrap_or(u64::MAX);
        let offline_thresh_ms =
            u64::try_from(self.policy.offline_threshold.as_millis()).unwrap_or(u64::MAX);

        if read_attempt >= self.policy.max_attempts_per_read || read_elapsed_ms >= max_window_ms {
            self.state = TransportState::Offline {
                offline_elapsed_ms: outage_elapsed_ms,
                consecutive_failures: self.consecutive_failures,
                cached_reads_available,
            };
            return ReconnectDecision::GiveUp { offline_elapsed_ms: outage_elapsed_ms };
        }

        let remaining_ms = max_window_ms.saturating_sub(read_elapsed_ms);
        let raw_backoff = self.policy.backoff_for_attempt(read_attempt, retry_after);
        let raw_backoff_ms = u64::try_from(raw_backoff.as_millis()).unwrap_or(u64::MAX);
        let capped_backoff_ms = raw_backoff_ms.min(remaining_ms);
        let backoff = Duration::from_millis(capped_backoff_ms);

        if outage_elapsed_ms >= offline_thresh_ms {
            self.state = TransportState::Offline {
                offline_elapsed_ms: outage_elapsed_ms,
                consecutive_failures: self.consecutive_failures,
                cached_reads_available,
            };
        } else {
            self.state = TransportState::Reconnecting {
                attempt: self.consecutive_failures,
                backoff_ms: capped_backoff_ms,
                offline_elapsed_ms: outage_elapsed_ms,
            };
        }

        ReconnectDecision::Retry { attempt: read_attempt, backoff, token }
    }

    /// Marks the stream as having encountered a fatal, non-retryable error.
    pub fn on_fatal_error(&mut self, message: impl Into<String>) -> bool {
        let next = TransportState::Error(message.into());
        let changed = self.state != next;
        self.state = next;
        changed
    }

    /// Resets outage timing when a caller explicitly initiates a fresh reconnect probe after a
    /// previous read gave up as [`TransportState::Offline`].
    pub fn begin_reconnect_probe(&mut self, now_ms: u64) -> bool {
        if matches!(self.state, TransportState::Offline { .. }) {
            let elapsed_ms = self
                .outage_started_ms
                .map_or(0, |start| now_ms.saturating_sub(start));
            self.state = TransportState::Reconnecting {
                attempt: self.consecutive_failures.saturating_add(1),
                backoff_ms: 0,
                offline_elapsed_ms: elapsed_ms,
            };
            return true;
        }
        self.begin_fetch()
    }
}
