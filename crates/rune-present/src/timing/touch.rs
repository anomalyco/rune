//! Opt-in touch-event-to-presentation latency types and per-window attribution state machine.
//!
//! All measurements track *input-to-frame attribution* (which touch batch was latched before a
//! frame's runtime step and when that frame completed encoding/presentation) rather than proven
//! pixel-level visual response. Coordinates, pointer IDs, tool types, and hit targets are omitted.

use std::time::Duration;

use rune_core::time::Instant;

use super::encoded::{FrameOutcome, FrameSkip};

/// Maximum accepted lag between an input event's monotonic timestamp and runtime dispatch (60 s).
/// Larger skews (or timestamps ahead of dispatch) likely come from a mismatched clock domain and
/// are recorded as `None` rather than clamped or substituted.
pub(crate) const MAX_EVENT_DISPATCH_SKEW_NS: u64 = 60_000_000_000;

/// Encode-time latency stages for one attributed touch sample (earliest or latest in a batch).
///
/// Both fields remain `None` when the corresponding monotonic timestamp is unavailable or rejected
/// (negative, zero, ahead of the following stage, or skewed beyond 60 s). Coordinates, pointer IDs,
/// tool types, and hit targets are omitted.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchEncodeSample {
    /// Elapsed time from the platform input event timestamp to runtime dispatch.
    pub event_to_dispatch: Option<Duration>,
    /// Elapsed time from runtime dispatch to
    /// [`FrameEncoded::at()`](crate::timing::encoded::FrameEncoded::at) (inline submission
    /// completion, or UI-thread `PresentWorker` handoff on steady-state Android Vulkan).
    ///
    /// Shares that exact boundary with [`TouchPresentTiming::encode_to_present`], with no gap or
    /// double-counting.
    pub dispatch_to_encode: Option<Duration>,
}

impl TouchEncodeSample {
    /// Constructs a `TouchEncodeSample` from its two stage durations.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn new(
        event_to_dispatch: Option<Duration>,
        dispatch_to_encode: Option<Duration>,
    ) -> Self {
        Self {
            event_to_dispatch,
            dispatch_to_encode,
        }
    }
}

/// Encode-time touch-latency record delivered as `FrameObservation::TouchEncoded` for a
/// touch-attributed `Drawn`, `Unchanged`, or `Skipped` frame attempt.
///
/// Correlates with `FrameEncoded::seq` and (for `Drawn` frames) a matching
/// `FrameObservation::TouchPresented` record via [`Self::seq`].
///
/// Measures *input-to-frame attribution* (samples latched into the frame's runtime step, or
/// retired when skipped) rather than proven pixel-level visual response. Coordinates, pointer IDs,
/// tool types, and hit targets are omitted.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchEncodedTiming {
    /// Per-window frame sequence number matching `FrameEncoded::seq`.
    pub seq: u64,
    /// Outcome of the frame attempt (`Drawn`, `Unchanged`, or `Skipped`).
    pub outcome: FrameOutcome,
    /// Skip reason when `outcome == FrameOutcome::Skipped`; `None` otherwise.
    pub skipped: Option<FrameSkip>,
    /// Total eligible touch samples attributed to this frame (including batched historical samples
    /// and multi-touch pointers, saturating at `u32::MAX`).
    pub sample_count: u32,
    /// Latency breakdown anchored on the earliest attributed sample (worst-case lag / queue depth).
    pub earliest: TouchEncodeSample,
    /// Latency breakdown anchored on the latest attributed sample (input freshness).
    pub latest: TouchEncodeSample,
}

impl TouchEncodedTiming {
    /// Constructs a `TouchEncodedTiming` record.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn new(
        seq: u64,
        outcome: FrameOutcome,
        skipped: Option<FrameSkip>,
        sample_count: u32,
        earliest: TouchEncodeSample,
        latest: TouchEncodeSample,
    ) -> Self {
        Self {
            seq,
            outcome,
            skipped,
            sample_count,
            earliest,
            latest,
        }
    }
}

/// Terminal presentation resolution for a touch-attributed `Drawn` frame.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPresentStatus {
    /// Actual display presentation timestamp was reported and passed monotonic sanity checks.
    Presented,
    /// The tracked frame was evicted from the pending display-timing ring or invalidated by a
    /// swapchain/renderer reset before presentation resolved.
    Discarded,
    /// Presentation timing was unavailable (unsupported driver/backend, CPU fallback, headless
    /// frame, zero driver timestamp, or skew-rejected driver timestamp).
    Unavailable,
}

/// Presentation-time touch-latency record delivered as `FrameObservation::TouchPresented` once a
/// touch-attributed `Drawn` frame resolves (synchronously as [`TouchPresentStatus::Unavailable`]
/// when display timing is not armed, or asynchronously when `VK_GOOGLE_display_timing` drains or
/// discards the frame).
///
/// Correlates with [`TouchEncodedTiming::seq`] and `FrameEncoded::seq` via [`Self::seq`].
/// Missing or rejected durations stay `None` rather than substituting choreographer or submit
/// times.
///
/// Measures *input-to-frame attribution* rather than proven pixel-level visual response.
/// Coordinates, pointer IDs, tool types, and hit targets are omitted.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchPresentTiming {
    /// Per-window frame sequence number matching `FrameEncoded::seq`.
    pub seq: u64,
    /// Whether the frame's presentation was reported, discarded, or lacked timing support.
    pub status: TouchPresentStatus,
    /// Total eligible touch samples attributed to this frame (matching
    /// [`TouchEncodedTiming::sample_count`]).
    pub sample_count: u32,
    /// Elapsed time from [`FrameEncoded::at()`](crate::timing::encoded::FrameEncoded::at) to
    /// actual display presentation.
    ///
    /// Shares that exact boundary with [`TouchEncodeSample::dispatch_to_encode`]. On steady-state
    /// Android Vulkan frames where submission is offloaded to `PresentWorker`, this spans from
    /// the post-enqueue UI-thread handoff stamp and covers the remaining worker-thread submit and
    /// present work (which may overlap with or begin before `at()` once enqueued), GPU execution,
    /// composition, and display scanout, with no gap or double-counting relative to
    /// `dispatch_to_encode`.
    pub encode_to_present: Option<Duration>,
    /// End-to-end elapsed time from the earliest attributed sample's event timestamp to actual
    /// presentation.
    pub earliest_event_to_present: Option<Duration>,
    /// End-to-end elapsed time from the latest attributed sample's event timestamp to actual
    /// presentation.
    pub latest_event_to_present: Option<Duration>,
}

impl TouchPresentTiming {
    /// Constructs a `TouchPresentTiming` record.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn new(
        seq: u64,
        status: TouchPresentStatus,
        sample_count: u32,
        encode_to_present: Option<Duration>,
        earliest_event_to_present: Option<Duration>,
        latest_event_to_present: Option<Duration>,
    ) -> Self {
        Self {
            seq,
            status,
            sample_count,
            encode_to_present,
            earliest_event_to_present,
            latest_event_to_present,
        }
    }

    /// Creates a [`TouchPresentStatus::Discarded`] record with all durations set to `None`.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn discarded(seq: u64, sample_count: u32) -> Self {
        Self::new(
            seq,
            TouchPresentStatus::Discarded,
            sample_count,
            None,
            None,
            None,
        )
    }

    /// Creates a [`TouchPresentStatus::Unavailable`] record with all durations set to `None`.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn unavailable(seq: u64, sample_count: u32) -> Self {
        Self::new(
            seq,
            TouchPresentStatus::Unavailable,
            sample_count,
            None,
            None,
            None,
        )
    }
}

/// Monotonic-clock correlation metadata captured when a touch-attributed `Drawn` frame finishes
/// encoding, used to compute [`TouchPresentTiming`] once presentation resolves or is discarded.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingTouchPresent {
    pub seq: u64,
    pub gate_epoch: u64,
    pub sample_count: u32,
    pub encode_mono_ns: Option<u64>,
    pub earliest_event_mono_ns: Option<u64>,
    pub latest_event_mono_ns: Option<u64>,
}

impl PendingTouchPresent {
    /// Resolves this pending frame against a validated driver `actual_present_ns` reading.
    #[inline]
    #[must_use]
    pub fn into_presented(self, actual_present_ns: u64) -> TouchPresentTiming {
        let encode_to_present = self
            .encode_mono_ns
            .and_then(|enc| actual_present_ns.checked_sub(enc))
            .map(Duration::from_nanos);
        let earliest_event_to_present = self
            .earliest_event_mono_ns
            .and_then(|ev| actual_present_ns.checked_sub(ev))
            .map(Duration::from_nanos);
        let latest_event_to_present = self
            .latest_event_mono_ns
            .and_then(|ev| actual_present_ns.checked_sub(ev))
            .map(Duration::from_nanos);
        TouchPresentTiming::new(
            self.seq,
            TouchPresentStatus::Presented,
            self.sample_count,
            encode_to_present,
            earliest_event_to_present,
            latest_event_to_present,
        )
    }

    /// Resolves this pending frame as [`TouchPresentStatus::Discarded`] with all durations `None`.
    #[inline]
    #[must_use]
    pub const fn into_discarded(self) -> TouchPresentTiming {
        TouchPresentTiming::discarded(self.seq, self.sample_count)
    }

    /// Resolves this pending frame as [`TouchPresentStatus::Unavailable`] with all durations `None`.
    #[inline]
    #[must_use]
    pub const fn into_unavailable(self) -> TouchPresentTiming {
        TouchPresentTiming::unavailable(self.seq, self.sample_count)
    }
}

/// A resolved or discarded [`TouchPresentTiming`] paired with the `FrameGate` epoch that armed it
/// so stale events from an ended or rotated observation session are never delivered to a new one.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedTouchPresent {
    pub gate_epoch: u64,
    pub timing: TouchPresentTiming,
}

/// Result of settling a touch-attributed `Drawn` frame: the immediate encode-time observation plus
/// the monotonic-clock metadata needed for async `TouchPresented` correlation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawnTouchTiming {
    pub encoded: TouchEncodedTiming,
    pub pending: PendingTouchPresent,
}

/// Converts a past or current `Instant` sample to nanoseconds on the host monotonic clock using a
/// paired `(now, now_mono_ns)` reading. Returns `None` if `sample > now` or the conversion would
/// underflow/overflow `u64`.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn past_instant_to_mono_ns(sample: Instant, now: Instant, now_mono_ns: u64) -> Option<u64> {
    if sample > now {
        return None;
    }
    let delta = u64::try_from(now.duration_since(sample).as_nanos()).ok()?;
    now_mono_ns.checked_sub(delta)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TouchAnchor {
    event_mono_ns: Option<u64>,
    dispatch_at: Instant,
    dispatch_mono_ns: u64,
}

impl TouchAnchor {
    fn new(event_time_ns: i64, dispatch_at: Instant, dispatch_mono_ns: u64) -> Self {
        let event_mono_ns = u64::try_from(event_time_ns).ok().filter(|&ev| {
            ev > 0 && ev <= dispatch_mono_ns && dispatch_mono_ns - ev <= MAX_EVENT_DISPATCH_SKEW_NS
        });
        Self {
            event_mono_ns,
            dispatch_at,
            dispatch_mono_ns,
        }
    }

    fn to_encode_sample(
        self,
        encode_at: Option<Instant>,
        encode_mono_ns: Option<u64>,
    ) -> TouchEncodeSample {
        let event_to_dispatch = self
            .event_mono_ns
            .map(|ev| Duration::from_nanos(self.dispatch_mono_ns - ev));
        let dispatch_to_encode = if let Some(enc_ns) = encode_mono_ns {
            enc_ns
                .checked_sub(self.dispatch_mono_ns)
                .map(Duration::from_nanos)
        } else {
            encode_at.and_then(|enc| enc.checked_duration_since(self.dispatch_at))
        };
        TouchEncodeSample {
            event_to_dispatch,
            dispatch_to_encode,
        }
    }
}

#[inline]
fn pick_earliest(current: TouchAnchor, candidate: TouchAnchor) -> TouchAnchor {
    match (current.event_mono_ns, candidate.event_mono_ns) {
        (Some(cur), Some(new)) if new < cur => candidate,
        (None, Some(_)) => candidate,
        _ => current,
    }
}

#[inline]
fn pick_latest(current: TouchAnchor, candidate: TouchAnchor) -> TouchAnchor {
    match (current.event_mono_ns, candidate.event_mono_ns) {
        (Some(cur), Some(new)) if new >= cur => candidate,
        (Some(_), _) => current,
        (None, _) => candidate,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TouchBatch {
    earliest: TouchAnchor,
    latest: TouchAnchor,
    sample_count: u32,
}

impl TouchBatch {
    const fn single(anchor: TouchAnchor) -> Self {
        Self {
            earliest: anchor,
            latest: anchor,
            sample_count: 1,
        }
    }

    fn push(&mut self, anchor: TouchAnchor) {
        self.sample_count = self.sample_count.saturating_add(1);
        self.earliest = pick_earliest(self.earliest, anchor);
        self.latest = pick_latest(self.latest, anchor);
    }

    fn merge(mut self, later: Self) -> Self {
        self.sample_count = self.sample_count.saturating_add(later.sample_count);
        self.earliest = pick_earliest(self.earliest, later.earliest);
        self.latest = pick_latest(self.latest, later.latest);
        self
    }

    fn into_encoded(
        self,
        seq: u64,
        outcome: FrameOutcome,
        skipped: Option<FrameSkip>,
        encode_at: Option<Instant>,
        encode_mono_ns: Option<u64>,
    ) -> TouchEncodedTiming {
        TouchEncodedTiming {
            seq,
            outcome,
            skipped,
            sample_count: self.sample_count,
            earliest: self.earliest.to_encode_sample(encode_at, encode_mono_ns),
            latest: self.latest.to_encode_sample(encode_at, encode_mono_ns),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TouchState {
    #[default]
    Idle,
    Pending(TouchBatch),
    LatchedNone {
        next: Option<TouchBatch>,
    },
    Latched {
        latched: TouchBatch,
        next: Option<TouchBatch>,
    },
}

/// Explicit per-window touch-latency attribution state machine mirroring `InputLatency`.
///
/// Tracks earliest and latest coherent `(event_mono_ns, dispatch_at, dispatch_mono_ns)` anchors
/// plus `sample_count` across batched and multi-touch samples, rolls post-latch arrivals to the
/// next frame on `Drawn` and `Unchanged`, retires all tracked touch on `Skipped`, and resets on
/// `FrameGate` epoch transitions.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TouchLatencyTracker {
    state: TouchState,
    epoch: Option<u64>,
}

impl TouchLatencyTracker {
    /// Creates an idle tracker with no active observation epoch.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: TouchState::Idle,
            epoch: None,
        }
    }

    /// Returns `true` when no pending or latched touch batch is currently held.
    #[inline]
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        matches!(self.state, TouchState::Idle)
    }

    /// Returns `true` when calling [`Self::on_drawn`] for `gate_epoch` would emit a
    /// [`DrawnTouchTiming`] record (so callers can skip monotonic-clock reads on non-touch frames).
    #[inline]
    #[must_use]
    pub fn would_emit_drawn(&self, gate_epoch: u64) -> bool {
        self.epoch == Some(gate_epoch)
            && matches!(
                self.state,
                TouchState::Pending(_) | TouchState::Latched { .. }
            )
    }

    /// Drops all pending and latched touch state and clears the tracked epoch.
    #[inline]
    pub fn clear(&mut self) {
        self.state = TouchState::Idle;
        self.epoch = None;
    }

    /// Drops unlatched (`Pending` or post-latch `next`) touch samples while preserving any
    /// already-latched in-flight frame batch.
    #[inline]
    pub fn clear_unlatched(&mut self) {
        self.state = match self.state {
            TouchState::Idle | TouchState::Pending(_) => TouchState::Idle,
            TouchState::LatchedNone { .. } => TouchState::LatchedNone { next: None },
            TouchState::Latched { latched, .. } => TouchState::Latched {
                latched,
                next: None,
            },
        };
    }

    #[inline]
    fn sync_epoch(&mut self, gate_epoch: u64) {
        if self.epoch != Some(gate_epoch) {
            self.state = TouchState::Idle;
            self.epoch = Some(gate_epoch);
        }
    }

    /// Records one eligible touch sample while the observation gate is enabled at `gate_epoch`.
    pub fn on_touch(
        &mut self,
        gate_epoch: u64,
        event_time_ns: i64,
        dispatch_at: Instant,
        dispatch_mono_ns: u64,
    ) {
        self.sync_epoch(gate_epoch);
        let anchor = TouchAnchor::new(event_time_ns, dispatch_at, dispatch_mono_ns);
        match &mut self.state {
            TouchState::Idle => self.state = TouchState::Pending(TouchBatch::single(anchor)),
            TouchState::Pending(batch) => batch.push(anchor),
            TouchState::LatchedNone { next } | TouchState::Latched { next, .. } => match next {
                Some(batch) => batch.push(anchor),
                None => *next = Some(TouchBatch::single(anchor)),
            },
        }
    }

    /// Latches the pending touch batch when the frame's runtime step begins.
    pub fn on_runtime_latch(&mut self, gate_epoch: u64) {
        self.sync_epoch(gate_epoch);
        self.state = match self.state {
            TouchState::Idle => TouchState::LatchedNone { next: None },
            TouchState::Pending(batch) | TouchState::LatchedNone { next: Some(batch) } => {
                TouchState::Latched {
                    latched: batch,
                    next: None,
                }
            }
            TouchState::LatchedNone { next: None } => TouchState::LatchedNone { next: None },
            TouchState::Latched { latched, next } => TouchState::Latched {
                latched: next.map_or(latched, |n| latched.merge(n)),
                next: None,
            },
        };
    }

    fn take_latched(&mut self, gate_epoch: u64) -> Option<TouchBatch> {
        self.sync_epoch(gate_epoch);
        let (latched, next) = match self.state {
            TouchState::Idle => return None,
            TouchState::Pending(batch) => (Some(batch), None),
            TouchState::LatchedNone { next } => (None, next),
            TouchState::Latched { latched, next } => (Some(latched), next),
        };
        self.state = next.map_or(TouchState::Idle, TouchState::Pending);
        latched
    }

    /// Finishes a `Drawn` frame at `seq`, returning its encode-time observation and pending
    /// presentation metadata when a touch batch was attributed. Rolls post-latch arrivals forward.
    pub fn on_drawn(
        &mut self,
        gate_epoch: u64,
        seq: u64,
        encode_at: Instant,
        now: Instant,
        now_mono_ns: u64,
    ) -> Option<DrawnTouchTiming> {
        let batch = self.take_latched(gate_epoch)?;
        let encode_mono_ns = past_instant_to_mono_ns(encode_at, now, now_mono_ns);
        let encoded = batch.into_encoded(
            seq,
            FrameOutcome::Drawn,
            None,
            Some(encode_at),
            encode_mono_ns,
        );
        let pending = PendingTouchPresent {
            seq,
            gate_epoch,
            sample_count: batch.sample_count,
            encode_mono_ns,
            earliest_event_mono_ns: batch.earliest.event_mono_ns,
            latest_event_mono_ns: batch.latest.event_mono_ns,
        };
        Some(DrawnTouchTiming { encoded, pending })
    }

    /// Finishes an `Unchanged` frame at `seq`, returning its encode-time observation (with
    /// `dispatch_to_encode = None`) when a touch batch was latched. Rolls post-latch arrivals
    /// forward.
    pub fn on_unchanged(&mut self, gate_epoch: u64, seq: u64) -> Option<TouchEncodedTiming> {
        self.take_latched(gate_epoch)
            .map(|b| b.into_encoded(seq, FrameOutcome::Unchanged, None, None, None))
    }

    /// Finishes a `Skipped(reason)` frame at `seq`, coalescing and retiring all tracked touch
    /// (pending, latched, and post-latch) to `Idle`.
    pub fn on_skipped(
        &mut self,
        gate_epoch: u64,
        seq: u64,
        reason: FrameSkip,
    ) -> Option<TouchEncodedTiming> {
        self.sync_epoch(gate_epoch);
        let retired = match std::mem::take(&mut self.state) {
            TouchState::Idle | TouchState::LatchedNone { next: None } => return None,
            TouchState::Pending(batch) | TouchState::LatchedNone { next: Some(batch) } => batch,
            TouchState::Latched { latched, next } => next.map_or(latched, |n| latched.merge(n)),
        };
        Some(retired.into_encoded(seq, FrameOutcome::Skipped, Some(reason), None, None))
    }
}
