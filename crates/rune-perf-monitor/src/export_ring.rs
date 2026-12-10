//! Lazily allocated compact rolling export ring buffer with explicit lifecycle state machine.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameOutcome, FrameStage};

use crate::spans::{
    EXPORT_TOP_SPANS, HostAttribution, HostSpanEntry, nanos_to_us_round, nanos_to_us_round_u64,
};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES, StageTimes};

/// Export frame flag: exclusive Rune [`FrameStage`] timings are valid.
pub const EXPORT_FLAG_STAGE_VALID: u16 = 1 << 0;
/// Export frame flag: host sub-span attribution is valid.
pub const EXPORT_FLAG_HOST_VALID: u16 = 1 << 1;
/// Export frame flag: frame work met or exceeded the configured work budget.
pub const EXPORT_FLAG_BREACH: u16 = 1 << 2;
/// Export frame flag: frame triggered an armed capture freeze.
pub const EXPORT_FLAG_TRIGGER_HIT: u16 = 1 << 3;
/// Export frame flag: UI-thread allocation counters (`ui_alloc_bytes`, `ui_alloc_count`) were recorded.
pub const EXPORT_FLAG_HAS_ALLOC: u16 = 1 << 4;

/// Maps [`FrameOutcome`] to its stable index in `dictionaries.outcomes` (`["drawn","unchanged","skipped"]`).
#[inline]
pub(crate) fn outcome_index(outcome: FrameOutcome) -> usize {
    match outcome {
        FrameOutcome::Drawn => 0,
        FrameOutcome::Unchanged => 1,
        FrameOutcome::Skipped => 2,
        _ => 2,
    }
}

/// Compact lossless microsecond record retained inside the lazy rolling export ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportFrame {
    pub seq: u64,
    /// Elapsed microseconds since the monitor's monotonic epoch timestamp.
    pub at_us: u64,
    pub outcome: FrameOutcome,
    /// Measured CPU frame work (`update + encode`) in microseconds for `Drawn` frames (`None` for
    /// non-drawn attempts or missing/invalid upstream timings).
    pub work_us: Option<u32>,
    /// Total pacing call time (`DisplayLink + Acquire + Present`) in microseconds.
    pub pacing_us: u32,
    pub input_to_frame_us: Option<u32>,
    pub poll_count: u16,
    /// Bitmask of `EXPORT_FLAG_*` constants.
    pub flags: u16,
    /// Valid only when [`Self::has_alloc`] is true.
    pub ui_alloc_bytes: u64,
    /// Valid only when [`Self::has_alloc`] is true.
    pub ui_alloc_count: u32,
    /// Exclusive Rune [`FrameStage`] durations in microseconds when [`EXPORT_FLAG_STAGE_VALID`]
    /// (indices `0..17` are known stages; index `17` is `"other"`).
    pub stages_us: [u32; EXPORT_STAGE_COUNT],
    /// Top non-zero exclusive host sub-span entries when [`EXPORT_FLAG_HOST_VALID`].
    pub host_spans: [HostSpanEntry; EXPORT_TOP_SPANS],
    /// Number of populated entries in [`Self::host_spans`] (`0..=EXPORT_TOP_SPANS`).
    pub host_span_len: u8,
    /// Sum of non-zero measured host sub-span entries beyond [`EXPORT_TOP_SPANS`], in microseconds.
    pub omitted_host_us: u32,
    /// Rounded residual `(runtime_stage_ns - runtime_attributed_ns)` computed in nanoseconds before
    /// rounding; valid only when both [`Self::stage_valid`] and [`Self::host_valid`] are true.
    pub runtime_uninstrumented_us: u32,
    /// Slowest individual static system sample recorded during this attempt.
    pub top_system: Option<&'static str>,
    /// Rounded duration of [`Self::top_system`] in microseconds (valid when `top_system.is_some()`).
    pub top_system_us: u32,
}

impl ExportFrame {
    #[inline]
    pub fn stage_valid(&self) -> bool { (self.flags & EXPORT_FLAG_STAGE_VALID) != 0 }
    #[inline]
    pub fn host_valid(&self) -> bool { (self.flags & EXPORT_FLAG_HOST_VALID) != 0 }
    #[inline]
    pub fn is_breach(&self) -> bool { (self.flags & EXPORT_FLAG_BREACH) != 0 }
    #[inline]
    pub fn has_alloc(&self) -> bool { (self.flags & EXPORT_FLAG_HAS_ALLOC) != 0 }
    #[inline]
    pub fn host_span_slice(&self) -> &[HostSpanEntry] {
        &self.host_spans[..usize::from(self.host_span_len).min(EXPORT_TOP_SPANS)]
    }
}

pub(crate) struct AttemptRecord {
    pub(crate) seq: u64,
    pub(crate) epoch: Instant,
    pub(crate) at: Instant,
    pub(crate) outcome: FrameOutcome,
    pub(crate) work: Option<Duration>,
    pub(crate) stages: Option<StageTimes>,
    pub(crate) host_attr: HostAttribution,
    pub(crate) input_to_frame: Option<Duration>,
    pub(crate) ui_alloc: Option<ThreadTraffic>,
    pub(crate) breached: bool,
    pub(crate) trigger_hit: bool,
    pub(crate) quiet_threshold_us: u32,
}

/// Heap-backed circular export ring allocated only via fallible `try_reserve_exact`.
pub(crate) struct ExportRing {
    items: Vec<ExportFrame>,
    capacity: usize,
    head: usize,
    len: usize,
    outcome_counts: [u64; 3],
    omitted_quiet_attempts: u64,
    host_unavailable_count: u64,
}

impl ExportRing {
    pub(crate) fn try_new(capacity: usize) -> Option<Self> {
        if capacity == 0 {
            return None;
        }
        let initial = capacity.min(64);
        let mut items = Vec::new();
        items.try_reserve_exact(initial).ok()?;
        Some(Self {
            items,
            capacity,
            head: 0,
            len: 0,
            outcome_counts: [0; 3],
            omitted_quiet_attempts: 0,
            host_unavailable_count: 0,
        })
    }

    pub(crate) fn record_attempt(&mut self, rec: AttemptRecord) -> Option<ExportFrame> {
        let idx = outcome_index(rec.outcome);
        self.outcome_counts[idx] = self.outcome_counts[idx].saturating_add(1);

        let is_drawn = rec.outcome == FrameOutcome::Drawn;
        let retain = if is_drawn || rec.quiet_threshold_us == 0 {
            true
        } else {
            let threshold = u64::from(rec.quiet_threshold_us);
            let stage_over = rec.stages.is_some_and(|st| {
                nanos_to_us_round_u64(st.work_exclusive_nanos()) >= threshold
            });
            let host_over = matches!(
                rec.host_attr,
                HostAttribution::Available(sum) if sum.non_pacing_measured_us() >= threshold
            );
            stage_over || host_over
        };
        if !retain {
            self.omitted_quiet_attempts = self.omitted_quiet_attempts.saturating_add(1);
            return None;
        }

        let mut flags = 0u16;
        if rec.breached {
            flags |= EXPORT_FLAG_BREACH;
        }
        if rec.trigger_hit {
            flags |= EXPORT_FLAG_TRIGGER_HIT;
        }
        let (ui_alloc_bytes, ui_alloc_count) = match rec.ui_alloc {
            Some(a) => {
                flags |= EXPORT_FLAG_HAS_ALLOC;
                (a.bytes, a.requests.min(u64::from(u32::MAX)) as u32)
            }
            None => (0, 0),
        };
        let mut stages_us = [0u32; EXPORT_STAGE_COUNT];
        let pacing_us = if let Some(st) = rec.stages {
            flags |= EXPORT_FLAG_STAGE_VALID;
            for (i, &ns) in st.known_ns().iter().enumerate() {
                stages_us[i] = nanos_to_us_round(u128::from(ns));
            }
            stages_us[KNOWN_STAGES] = nanos_to_us_round(st.other().as_nanos());
            nanos_to_us_round(st.pacing_calls().as_nanos())
        } else {
            0
        };
        let (host_spans, host_span_len, omitted_host_us, poll_count, top_system, top_system_us) =
            match rec.host_attr {
                HostAttribution::Available(sum) => {
                    flags |= EXPORT_FLAG_HOST_VALID;
                    (
                        sum.entries,
                        sum.len,
                        sum.omitted_us,
                        sum.poll_count,
                        sum.top_system,
                        sum.top_system_us,
                    )
                }
                HostAttribution::Unavailable(_) => {
                    self.host_unavailable_count = self.host_unavailable_count.saturating_add(1);
                    ([HostSpanEntry::default(); EXPORT_TOP_SPANS], 0, 0, 0, None, 0)
                }
            };
        let runtime_uninstrumented_us = match (rec.stages, rec.host_attr) {
            (Some(st), HostAttribution::Available(sum)) => {
                let rt_ns = st.get(FrameStage::Runtime).as_nanos().min(u128::from(u64::MAX)) as u64;
                nanos_to_us_round(u128::from(rt_ns.saturating_sub(sum.runtime_attributed_ns)))
            }
            _ => 0,
        };
        let frame = ExportFrame {
            seq: rec.seq,
            at_us: nanos_to_us_round_u64(rec.at.saturating_duration_since(rec.epoch).as_nanos()),
            outcome: rec.outcome,
            work_us: if is_drawn { rec.work.map(|w| nanos_to_us_round(w.as_nanos())) } else { None },
            pacing_us,
            input_to_frame_us: rec.input_to_frame.map(|d| nanos_to_us_round(d.as_nanos())),
            poll_count,
            flags,
            ui_alloc_bytes,
            ui_alloc_count,
            stages_us,
            host_spans,
            host_span_len,
            omitted_host_us,
            runtime_uninstrumented_us,
            top_system,
            top_system_us,
        };
        self.push(frame);
        Some(frame)
    }

    fn push(&mut self, frame: ExportFrame) {
        if self.items.len() < self.capacity {
            if self.items.len() == self.items.capacity() {
                let target = self.items.capacity().saturating_mul(2).clamp(64.min(self.capacity), self.capacity);
                if self.items.try_reserve_exact(target.saturating_sub(self.items.len())).is_err() {
                    if !self.items.is_empty() {
                        let cap = self.items.len();
                        self.items[self.head] = frame;
                        self.head = (self.head + 1) % cap;
                        self.len = cap;
                    }
                    return;
                }
            }
            self.items.push(frame);
            self.len = self.items.len();
        } else {
            self.items[self.head] = frame;
            self.head = (self.head + 1) % self.capacity;
            self.len = self.capacity;
        }
    }

    pub(crate) fn copy_to_vec(&self) -> Vec<ExportFrame> {
        let mut out = Vec::with_capacity(self.len);
        if self.len == 0 {
            return out;
        }
        let first_len = (self.items.len() - self.head).min(self.len);
        out.extend_from_slice(&self.items[self.head..self.head + first_len]);
        let rem = self.len - first_len;
        if rem > 0 {
            out.extend_from_slice(&self.items[..rem]);
        }
        out
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.head = 0;
        self.len = 0;
        self.outcome_counts = [0; 3];
        self.omitted_quiet_attempts = 0;
        self.host_unavailable_count = 0;
    }

    #[inline]
    pub(crate) fn len(&self) -> usize { self.len }
    #[inline]
    pub(crate) fn capacity(&self) -> usize { self.capacity }
    #[inline]
    pub(crate) fn allocated_capacity(&self) -> usize { self.items.capacity() }
    #[inline]
    pub(crate) fn outcome_counts(&self) -> [u64; 3] { self.outcome_counts }
    #[inline]
    pub(crate) fn omitted_quiet_attempts(&self) -> u64 { self.omitted_quiet_attempts }
    #[inline]
    pub(crate) fn host_unavailable_count(&self) -> u64 { self.host_unavailable_count }
}

/// Explicit lifecycle state machine for the lazily allocated export ring (zero heap bytes when
/// [`Self::Inactive`]).
#[derive(Default)]
pub(crate) enum ExportRingState {
    #[default]
    Inactive,
    Active(Box<ExportRing>),
    /// Recording was turned off while capture was `Frozen`; retain captured frames until unfreeze,
    /// `Clear`, re-enable, or explicit [`RingEvent::Release`].
    PreservedWhileFrozen(Box<ExportRing>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RingEvent {
    SetRecording { active: bool, frozen: bool, capacity: usize },
    Release,
    Unfreeze,
    Clear,
}

impl ExportRingState {
    pub(crate) fn step(&mut self, event: RingEvent) {
        match event {
            RingEvent::SetRecording { active: true, capacity, .. } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive => ExportRing::try_new(capacity)
                        .map_or(Self::Inactive, |r| Self::Active(Box::new(r))),
                    Self::Active(ring) | Self::PreservedWhileFrozen(ring) => Self::Active(ring),
                };
            }
            RingEvent::SetRecording { active: false, frozen, .. } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive => Self::Inactive,
                    Self::Active(ring) | Self::PreservedWhileFrozen(ring) => {
                        if frozen { Self::PreservedWhileFrozen(ring) } else { Self::Inactive }
                    }
                };
            }
            RingEvent::Release => *self = Self::Inactive,
            RingEvent::Unfreeze => {
                if matches!(self, Self::PreservedWhileFrozen(_)) {
                    *self = Self::Inactive;
                }
            }
            RingEvent::Clear => match self {
                Self::Inactive => {}
                Self::Active(ring) => ring.clear(),
                Self::PreservedWhileFrozen(_) => *self = Self::Inactive,
            },
        }
    }

    #[inline]
    pub(crate) fn active_mut(&mut self) -> Option<&mut ExportRing> {
        match self {
            Self::Active(ring) => Some(ring),
            Self::Inactive | Self::PreservedWhileFrozen(_) => None,
        }
    }

    #[inline]
    pub(crate) fn readable(&self) -> Option<&ExportRing> {
        match self {
            Self::Active(ring) | Self::PreservedWhileFrozen(ring) => Some(ring),
            Self::Inactive => None,
        }
    }

    #[inline]
    pub(crate) fn is_allocated(&self) -> bool { !matches!(self, Self::Inactive) }
    #[inline]
    pub(crate) fn len(&self) -> usize { self.readable().map_or(0, ExportRing::len) }
}
