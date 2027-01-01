//! Pure-Rust Windows video audio endpoint recovery, bounded cancelable backoff, and stream epoch
//! tracking.
//!
//! Reuses the canonical WASAPI HRESULT invalidation/service-loss classification from
//! [`crate::audio::wasapi`] and is compiled on Windows inside `video::windows::audio` as well as
//! on non-Windows targets under `#[cfg(test)]` (`video::win_audio_endpoint`).

use crate::audio::wasapi::{WasapiErrorKind, classify_wasapi_hresult};
use crate::video::playout::{Feed, RETAIN_TAIL};
use rune_core::time::Instant;
use std::time::Duration;

/// Maximum wait while a started WASAPI render stream is active (ms).
pub(super) const ACTIVE_WAIT_MS: u32 = 20;
/// Cancelable wait before retrying after a non-invalidation fault or `free == 0` (ms).
pub(super) const TRANSIENT_WAIT_MS: u32 = 10;
/// Maximum wait while paused or stopped (ms); control and device changes wake immediately.
pub(super) const STOPPED_WAIT_MS: u32 = 250;
/// Maximum wait slice while disconnected and playing so expired samples prune smoothly as the
/// video monotonic clock advances without polling WASAPI before the backoff deadline (ms).
pub(super) const DISCONNECTED_PRUNE_SLICE_MS: u32 = 200;
/// Initial backoff delay after endpoint invalidation or failed stream open.
pub(super) const INITIAL_REBIND_BACKOFF: Duration = Duration::from_millis(100);
/// Upper bound on exponential backoff while no healthy audio endpoint is available.
pub(super) const MAX_REBIND_BACKOFF: Duration = Duration::from_millis(2_000);
/// Minimum interval between notification-triggered reopen attempts immediately after a failure so
/// flapping OS device notifications cannot cause a tight reopen loop.
pub(super) const MIN_NOTIFY_REBIND_INTERVAL: Duration = Duration::from_millis(50);
/// Consecutive `free == 0` observations (without a committed write) before escalating a wedged
/// stream to endpoint invalidation and bounded backoff.
pub(super) const MAX_CONSECUTIVE_ZERO_FREE: u32 = 4;
/// Consecutive active wait timeouts on a full buffer (`free == 0` after `ACTIVE_WAIT_MS`) without
/// a committed write before escalating a stalled stream to endpoint invalidation and backoff.
pub(super) const MAX_CONSECUTIVE_STALLED_TIMEOUTS: u32 = 8;
/// Consecutive non-invalidation render faults (without a committed write) before escalating to
/// endpoint invalidation and bounded backoff.
pub(super) const MAX_CONSECUTIVE_TRANSIENT_ERRORS: u32 = 3;

/// Failure observed while querying, acquiring, writing, releasing, or starting a WASAPI render
/// stream in the video clip playback worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamFault {
    /// COM / WASAPI call returned an error `HRESULT` (`err.code().0`).
    Hresult(i32),
    /// Endpoint reported zero buffer frames (`GetBufferSize() == 0`).
    ZeroBufferCapacity,
    /// Endpoint reported zero writable frames (`padding >= frames`) when expected to accept audio.
    ZeroFree,
    /// Active render wait timed out (`ACTIVE_WAIT_MS`) while the buffer remained full (`free == 0`).
    StalledWaitTimeout,
    /// `IAudioRenderClient::GetBuffer` returned a null pointer for a non-zero frame request.
    NullRenderBuffer,
    /// Checked buffer layout or raw copy into the WASAPI buffer rejected the write window.
    BufferWriteRejected,
}

/// Action the video audio worker must take after a [`StreamFault`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FaultAction {
    /// Keep the stream alive and wait cancelably on the wake event for at most `wait_ms` (`0`
    /// skips an extra control wait when the caller already waited on the audio event).
    WaitCancelable { wait_ms: u32 },
    /// Stop and release the stream immediately (without fade-out sleep), advance the stream epoch,
    /// and enter bounded cancelable backoff.
    InvalidateAndBackoff,
}

/// Whether the disconnected worker should attempt one stream open now or sleep cancelably.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReopenDecision {
    /// Attempt `open_stream` once now.
    Attempt,
    /// Do not touch WASAPI yet; prune expired samples if playing and wait cancelably for `wait_ms`.
    Wait { wait_ms: u32 },
}

/// Bounded cancelable backoff and fault-escalation state machine for the Windows video audio
/// worker.
#[derive(Clone, Copy, Debug)]
pub(super) struct EndpointRecovery {
    /// Consecutive invalidations or open failures since the last healthy started stream. Reset
    /// only once a stream commits audio and starts cleanly so a zombie endpoint that opens and
    /// immediately faults cannot bypass exponential backoff.
    backoff_attempts: u32,
    /// Next monotonic instant when a periodic reopen probe is permitted while disconnected.
    next_attempt_at: Option<Instant>,
    /// Monotonic instant of the most recent invalidation or open failure.
    last_failure_at: Option<Instant>,
    /// Allows a single immediate reopen following a live healthy default-device switch.
    immediate_switch: bool,
    /// Consecutive `free == 0` checks since the last committed write.
    consecutive_zero_free: u32,
    /// Consecutive active wait timeouts on a full buffer (`free == 0`) since the last write.
    consecutive_stalled_timeouts: u32,
    /// Consecutive non-invalidation faults since the last committed write.
    consecutive_transient: u32,
    /// Most recent invalidation or open failure classification while degraded.
    last_failure_kind: Option<WasapiErrorKind>,
}

impl EndpointRecovery {
    pub(super) fn new(has_stream: bool) -> Self {
        Self {
            backoff_attempts: 0,
            next_attempt_at: None,
            last_failure_at: None,
            immediate_switch: !has_stream,
            consecutive_zero_free: 0,
            consecutive_stalled_timeouts: 0,
            consecutive_transient: 0,
            last_failure_kind: None,
        }
    }

    /// Creates recovery state for a worker whose initial `open_stream` failed with a recoverable
    /// endpoint availability error, entering bounded backoff immediately without a redundant
    /// back-to-back reopen attempt.
    pub(super) fn from_initial_open_failure(now: Instant, kind: WasapiErrorKind) -> Self {
        let mut recovery = Self::new(false);
        let _wait_ms = recovery.on_open_failed(now, kind);
        recovery
    }

    /// Returns `true` when the endpoint is currently recovering from a fault or experiencing
    /// consecutive errors.
    pub(super) fn is_degraded(&self) -> bool {
        self.backoff_attempts > 0
            || self.consecutive_zero_free > 0
            || self.consecutive_stalled_timeouts > 0
            || self.consecutive_transient > 0
            || self.last_failure_kind.is_some()
    }

    /// Clears per-write transient fault counters after a buffer write commits cleanly.
    pub(super) fn on_write_committed(&mut self) {
        self.consecutive_zero_free = 0;
        self.consecutive_stalled_timeouts = 0;
        self.consecutive_transient = 0;
    }

    /// Marks the stream healthy after committing audio and starting `IAudioClient::Start()`,
    /// resetting backoff and fault counters to zero.
    pub(super) fn on_stream_healthy(&mut self) {
        self.backoff_attempts = 0;
        self.next_attempt_at = None;
        self.last_failure_at = None;
        self.immediate_switch = false;
        self.consecutive_zero_free = 0;
        self.consecutive_stalled_timeouts = 0;
        self.consecutive_transient = 0;
        self.last_failure_kind = None;
    }

    /// Arms a single immediate reopen when Windows reports a default output device switch on an
    /// active stream.
    pub(super) fn on_device_switch_requested(&mut self, now: Instant) {
        self.consecutive_zero_free = 0;
        self.consecutive_stalled_timeouts = 0;
        self.consecutive_transient = 0;
        self.immediate_switch = true;
        self.next_attempt_at = Some(now);
    }

    /// Records that `open_stream` returned a new COM stream. Intentionally preserves
    /// `backoff_attempts` and `last_failure_at` until [`Self::on_stream_healthy`] succeeds.
    pub(super) fn on_stream_opened(&mut self) {
        self.immediate_switch = false;
        self.next_attempt_at = None;
        self.consecutive_zero_free = 0;
        self.consecutive_stalled_timeouts = 0;
        self.consecutive_transient = 0;
    }

    /// Classifies a stream fault and decides whether to wait cancelably or invalidate and back off.
    pub(super) fn on_stream_fault(&mut self, fault: StreamFault, now: Instant) -> FaultAction {
        match fault {
            StreamFault::Hresult(code) => {
                let kind = classify_wasapi_hresult(code);
                if kind.requires_rebind() {
                    self.schedule_backoff(now, kind);
                    FaultAction::InvalidateAndBackoff
                } else {
                    self.escalate_or_wait_transient(now, WasapiErrorKind::Other)
                }
            }
            StreamFault::ZeroBufferCapacity => {
                self.schedule_backoff(now, WasapiErrorKind::EndpointCreateFailed);
                FaultAction::InvalidateAndBackoff
            }
            StreamFault::ZeroFree => {
                self.consecutive_zero_free = self.consecutive_zero_free.saturating_add(1);
                if self.consecutive_zero_free >= MAX_CONSECUTIVE_ZERO_FREE {
                    self.schedule_backoff(now, WasapiErrorKind::DeviceInvalidated);
                    FaultAction::InvalidateAndBackoff
                } else {
                    FaultAction::WaitCancelable { wait_ms: TRANSIENT_WAIT_MS }
                }
            }
            StreamFault::StalledWaitTimeout => {
                self.consecutive_stalled_timeouts =
                    self.consecutive_stalled_timeouts.saturating_add(1);
                if self.consecutive_stalled_timeouts >= MAX_CONSECUTIVE_STALLED_TIMEOUTS {
                    self.schedule_backoff(now, WasapiErrorKind::DeviceInvalidated);
                    FaultAction::InvalidateAndBackoff
                } else {
                    FaultAction::WaitCancelable { wait_ms: 0 }
                }
            }
            StreamFault::NullRenderBuffer | StreamFault::BufferWriteRejected => {
                self.escalate_or_wait_transient(now, WasapiErrorKind::DeviceInvalidated)
            }
        }
    }

    /// Records a failed `open_stream` attempt, advances exponential backoff, and returns the next
    /// cancelable wait duration in milliseconds.
    pub(super) fn on_open_failed(&mut self, now: Instant, kind: WasapiErrorKind) -> u32 {
        let delay = self.schedule_backoff(now, kind);
        clamp_disconnected_wait_ms(delay)
    }

    /// Decides whether the disconnected worker should attempt to open an endpoint right now or
    /// wait cancelably until either a device notification arrives or the backoff deadline elapses.
    pub(super) fn poll_reopen(&mut self, now: Instant, endpoint_notified: bool) -> ReopenDecision {
        if self.immediate_switch {
            self.immediate_switch = false;
            return ReopenDecision::Attempt;
        }
        if endpoint_notified {
            if let Some(last) = self.last_failure_at {
                let elapsed = now.saturating_duration_since(last);
                if elapsed < MIN_NOTIFY_REBIND_INTERVAL {
                    let rem = MIN_NOTIFY_REBIND_INTERVAL - elapsed;
                    self.next_attempt_at = Some(now + rem);
                    return ReopenDecision::Wait { wait_ms: clamp_disconnected_wait_ms(rem) };
                }
            }
            return ReopenDecision::Attempt;
        }
        match self.next_attempt_at {
            Some(deadline) if now < deadline => {
                let rem = deadline.saturating_duration_since(now);
                ReopenDecision::Wait { wait_ms: clamp_disconnected_wait_ms(rem) }
            }
            Some(_) | None => ReopenDecision::Attempt,
        }
    }

    fn escalate_or_wait_transient(
        &mut self,
        now: Instant,
        escalation_kind: WasapiErrorKind,
    ) -> FaultAction {
        self.consecutive_transient = self.consecutive_transient.saturating_add(1);
        if self.consecutive_transient >= MAX_CONSECUTIVE_TRANSIENT_ERRORS {
            self.schedule_backoff(now, escalation_kind);
            FaultAction::InvalidateAndBackoff
        } else {
            FaultAction::WaitCancelable { wait_ms: ACTIVE_WAIT_MS }
        }
    }

    fn schedule_backoff(&mut self, now: Instant, kind: WasapiErrorKind) -> Duration {
        let delay = backoff_delay(self.backoff_attempts);
        self.backoff_attempts = self.backoff_attempts.saturating_add(1);
        self.last_failure_at = Some(now);
        self.next_attempt_at = Some(now + delay);
        self.immediate_switch = false;
        self.consecutive_zero_free = 0;
        self.consecutive_stalled_timeouts = 0;
        self.consecutive_transient = 0;
        self.last_failure_kind = Some(kind);
        delay
    }

    #[cfg(test)]
    pub(super) fn backoff_attempts(&self) -> u32 {
        self.backoff_attempts
    }

    #[cfg(test)]
    pub(super) fn last_failure_kind(&self) -> Option<WasapiErrorKind> {
        self.last_failure_kind
    }

    #[cfg(test)]
    pub(super) fn next_attempt_at(&self) -> Option<Instant> {
        self.next_attempt_at
    }
}

/// Computes the bounded exponential backoff delay for 0-based `attempt`.
pub(super) fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let factor = 1u32 << shift;
    INITIAL_REBIND_BACKOFF.saturating_mul(factor).min(MAX_REBIND_BACKOFF)
}

pub(super) fn duration_to_wait_ms(duration: Duration) -> u32 {
    let ms = duration.as_millis();
    if ms == 0 && !duration.is_zero() {
        1
    } else {
        u32::try_from(ms).unwrap_or(u32::MAX)
    }
}

fn clamp_disconnected_wait_ms(remaining: Duration) -> u32 {
    duration_to_wait_ms(remaining).clamp(1, DISCONNECTED_PRUNE_SLICE_MS)
}

/// Tracks stream epoch and monotonic clock continuity across endpoint invalidation, disconnected
/// sample pruning, seeks/flushes, and recovery.
///
/// Invariants:
/// - Expired audio samples are never discarded while disconnected without a finite monotonic clock
///   position, clearing `Feed::cursor`, updating `clock_watermark`, and advancing `epoch`.
/// - `Clock::nudge` is allowed only while a live endpoint owns the exact epoch that produced the
///   render write, so video advances smoothly on its own monotonic clock when no endpoint exists.
#[derive(Clone, Copy, Debug)]
pub(super) struct StreamEpoch {
    epoch: u64,
    endpoint_active: bool,
    clock_watermark: Option<f64>,
}

impl StreamEpoch {
    pub(super) fn new(endpoint_active: bool) -> Self {
        Self { epoch: 1, endpoint_active, clock_watermark: None }
    }

    /// Current monotonically increasing stream epoch identifier.
    pub(super) fn id(&self) -> u64 {
        self.epoch
    }

    /// Advances the epoch when an audio endpoint drops or is detached, releasing clock ownership
    /// so video continues on its own monotonic clock.
    pub(super) fn on_endpoint_drop(&mut self, clock_pos: Option<f64>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.endpoint_active = false;
        self.update_watermark(clock_pos);
    }

    /// Advances the epoch when a fresh endpoint attaches at `clock_pos`.
    pub(super) fn on_endpoint_attached(&mut self, clock_pos: f64) {
        self.epoch = self.epoch.wrapping_add(1);
        self.endpoint_active = true;
        self.update_watermark(Some(clock_pos));
    }

    /// Advances the epoch and clears the monotonic watermark on seek / queue flush.
    pub(super) fn on_flush(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.clock_watermark = None;
    }

    /// Returns `true` only when a live audio endpoint owns `expected_epoch`.
    pub(super) fn allows_clock_nudge(&self, expected_epoch: u64) -> bool {
        self.endpoint_active && self.epoch == expected_epoch
    }

    /// Discards decoded chunks safely behind `clock_pos - RETAIN_TAIL` while disconnected,
    /// resetting `feed.cursor`, updating the monotonic clock watermark, and bumping the stream
    /// epoch whenever samples are dropped. Never discards on non-finite timestamps or while an
    /// active endpoint owns the stream.
    pub(super) fn discard_disconnected_samples(
        &mut self,
        feed: &mut Feed,
        clock_pos: f64,
        channels: usize,
        rate: f64,
    ) -> usize {
        if self.endpoint_active
            || !clock_pos.is_finite()
            || channels == 0
            || !rate.is_finite()
            || rate <= 0.0
        {
            return 0;
        }
        let effective_pos = self.clock_watermark.map_or(clock_pos, |prev| prev.max(clock_pos));
        let cutoff = effective_pos - RETAIN_TAIL;
        feed.cursor = None;
        let before = feed.samples;
        feed.discard_before(cutoff, channels, rate);
        let discarded = before.saturating_sub(feed.samples);
        self.clock_watermark = Some(effective_pos);
        if discarded > 0 {
            self.epoch = self.epoch.wrapping_add(1);
        }
        discarded
    }

    fn update_watermark(&mut self, clock_pos: Option<f64>) {
        if let Some(pos) = clock_pos.filter(|p| p.is_finite()) {
            self.clock_watermark = Some(self.clock_watermark.map_or(pos, |prev| prev.max(pos)));
        }
    }

    #[cfg(test)]
    pub(super) fn clock_watermark(&self) -> Option<f64> {
        self.clock_watermark
    }

    #[cfg(test)]
    pub(super) fn is_endpoint_active(&self) -> bool {
        self.endpoint_active
    }
}

/// Returns `true` when an initial `open_stream` failure reflects a missing or temporarily
/// unavailable audio endpoint so the worker should start in detached backoff recovery instead of
/// failing `Output::open`.
pub(super) const fn should_start_detached(kind: WasapiErrorKind) -> bool {
    kind.requires_rebind()
}

/// Returns `true` only when a stopping stream is healthy enough to render and drain a brief PCM
/// fade-out before `IAudioClient::Stop()`.
///
/// Broken, disappearing, or degraded endpoints skip the drain so shutdown never blocks waiting on
/// a dead audio device.
pub(super) const fn should_fade_out_on_stop(
    stream_broken: bool,
    default_changed: bool,
    recovery_degraded: bool,
) -> bool {
    !stream_broken && !default_changed && !recovery_degraded
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;
