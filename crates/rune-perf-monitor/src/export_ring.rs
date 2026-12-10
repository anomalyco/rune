//! Lazily allocated compact rolling export ring buffer with explicit lifecycle state machine.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameOutcome, FrameStage};

use crate::spans::{
    EXPORT_TOP_SPANS, HostAttribution, HostSpanEntry, MAX_HOST_SPANS, nanos_to_us_round,
    nanos_to_us_round_u64,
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
/// Export frame flag: at least one packed duration, allocation, or system-table field saturated.
pub const EXPORT_FLAG_SATURATED: u16 = 1 << 5;

/// Sentinel for absent `Option<u32>` microsecond fields on [`ExportFrame`].
const NONE_US: u32 = u32::MAX;
/// Maximum 23-bit microsecond value per packed host span (`8,388,607 us` ≈ `8.389 s`).
const MAX_HOST_SPAN_US: u32 = (1 << 23) - 1;
/// Maximum 24-bit microsecond value for packed stage and scalar fields (`16,777,215 us` ≈ `16.777 s`).
const MAX_U24_US: u32 = 0x00FF_FFFF;
/// Initial geometric chunk size for [`ExportRing::items`].
const INITIAL_EXPORT_CAPACITY: usize = 64;

const _: () = assert!(EXPORT_STAGE_COUNT == 18);
const _: () = assert!(EXPORT_STAGE_COUNT <= 32);
const _: () = assert!(MAX_HOST_SPANS <= 16);

#[inline]
fn encode_opt_us(v: Option<u32>, saturated: &mut bool) -> u32 {
    match v {
        Some(us) => {
            if us == NONE_US {
                *saturated = true;
                NONE_US - 1
            } else {
                us
            }
        }
        None => NONE_US,
    }
}

#[inline]
pub(crate) fn opt_dur_to_us(d: Option<Duration>, saturated: &mut bool) -> Option<u32> {
    d.map(|dur| {
        let us = nanos_to_us_round_u64(dur.as_nanos());
        if us >= u64::from(NONE_US) {
            *saturated = true;
            NONE_US - 1
        } else {
            us as u32
        }
    })
}

#[inline]
fn pack_u24(v: u32, saturated: &mut bool) -> [u8; 3] {
    let c = if v > MAX_U24_US {
        *saturated = true;
        MAX_U24_US
    } else {
        v
    };
    [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}

#[inline]
fn unpack_u24(b: [u8; 3]) -> u32 {
    u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16)
}

#[inline]
fn pack_host_span(e: HostSpanEntry, saturated: &mut bool) -> u32 {
    let us = if e.us > MAX_HOST_SPAN_US {
        *saturated = true;
        MAX_HOST_SPAN_US
    } else {
        e.us
    };
    (u32::from(e.stage_idx & 0x1F) << 27) | (u32::from(e.span_id & 0x0F) << 23) | us
}

#[inline]
fn unpack_host_span(raw: u32) -> HostSpanEntry {
    HostSpanEntry {
        stage_idx: ((raw >> 27) & 0x1F) as u8,
        span_id: ((raw >> 23) & 0x0F) as u8,
        us: raw & MAX_HOST_SPAN_US,
    }
}

/// Interns an optional static system name into `table`, returning `0` for `None` or a 1-based
/// index (`1..=255`). Sets `*saturated` and returns `0` if `table` already holds 255 names.
pub(crate) fn intern_top_system_into(
    table: &mut Vec<&'static str>,
    name: Option<&'static str>,
    saturated: &mut bool,
) -> u8 {
    let Some(name) = name else { return 0 };
    if let Some(pos) = table.iter().position(|&s| s == name) {
        return (pos + 1) as u8;
    }
    if table.len() >= usize::from(u8::MAX) {
        *saturated = true;
        return 0;
    }
    table.push(name);
    table.len() as u8
}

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

/// Unpacked inputs for constructing a compact [`ExportFrame`].
pub(crate) struct ExportFrameParts {
    pub(crate) seq: u64,
    pub(crate) at_us: u64,
    pub(crate) outcome: FrameOutcome,
    pub(crate) work_us: Option<u32>,
    pub(crate) pacing_us: u32,
    pub(crate) input_to_frame_us: Option<u32>,
    pub(crate) poll_count: u16,
    pub(crate) flags: u16,
    pub(crate) ui_alloc_bytes: u64,
    pub(crate) ui_alloc_count: u32,
    pub(crate) stages_us: [u32; EXPORT_STAGE_COUNT],
    pub(crate) host_spans: [HostSpanEntry; EXPORT_TOP_SPANS],
    pub(crate) host_span_len: u8,
    pub(crate) omitted_host_us: u32,
    pub(crate) runtime_uninstrumented_us: u32,
    pub(crate) top_system_idx: u8,
    pub(crate) top_system_us: u32,
}

/// Compact microsecond record retained inside the lazy rolling export ring (`<= 144 B`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportFrame {
    pub seq: u64,
    /// Elapsed microseconds since the monitor's monotonic epoch timestamp.
    pub at_us: u64,
    /// Measured CPU frame work (`update + encode`) in microseconds (`NONE_US` = `None`).
    work_us_raw: u32,
    /// Input-to-frame latency in microseconds (`NONE_US` = `None`).
    input_to_frame_us_raw: u32,
    /// Valid only when [`Self::has_alloc`] is true (saturated at `u32::MAX` ≈ 4 GiB/frame).
    ui_alloc_bytes_raw: u32,
    /// Valid only when [`Self::has_alloc`] is true.
    pub ui_alloc_count: u32,
    /// Top non-zero exclusive host sub-span entries packed as `(stage_idx:5 | span_id:4 | us:23)`.
    host_spans_packed: [u32; EXPORT_TOP_SPANS],
    pub poll_count: u16,
    /// Bitmask of `EXPORT_FLAG_*` constants.
    pub flags: u16,
    pub outcome: FrameOutcome,
    /// Number of populated entries in [`Self::host_spans_iter`] (`0..=EXPORT_TOP_SPANS`).
    pub host_span_len: u8,
    /// 1-based index into the ring/export `top_systems` table (`0` = `None`).
    top_system_idx: u8,
    /// Total pacing call time (`DisplayLink + Acquire + Present`) in 24-bit microseconds.
    pacing_us_raw: [u8; 3],
    /// Sum of non-zero measured host sub-span entries beyond [`EXPORT_TOP_SPANS`], in 24-bit us.
    omitted_host_us_raw: [u8; 3],
    /// Rounded residual `(runtime_stage_ns - runtime_attributed_ns)` in 24-bit microseconds.
    runtime_uninstrumented_us_raw: [u8; 3],
    /// Rounded duration of the resolved top system in 24-bit microseconds.
    top_system_us_raw: [u8; 3],
    /// Exclusive Rune [`FrameStage`] durations packed as 18 × 24-bit microsecond slots (`<= 16.78 s`).
    stages_us_raw: [[u8; 3]; EXPORT_STAGE_COUNT],
}
const _: () = assert!(std::mem::size_of::<ExportFrame>() <= 144);

impl ExportFrame {
    pub(crate) fn from_parts(p: ExportFrameParts) -> Self {
        let mut saturated = (p.flags & EXPORT_FLAG_SATURATED) != 0;
        let span_len = usize::from(p.host_span_len).min(EXPORT_TOP_SPANS);
        let mut host_spans_packed = [0u32; EXPORT_TOP_SPANS];
        for (dst, &src) in host_spans_packed[..span_len].iter_mut().zip(&p.host_spans[..span_len]) {
            *dst = pack_host_span(src, &mut saturated);
        }
        let mut stages_us_raw = [[0u8; 3]; EXPORT_STAGE_COUNT];
        for (dst, &us) in stages_us_raw.iter_mut().zip(p.stages_us.iter()) {
            *dst = pack_u24(us, &mut saturated);
        }
        let ui_alloc_bytes_raw = if p.ui_alloc_bytes > u64::from(u32::MAX) {
            saturated = true;
            u32::MAX
        } else {
            p.ui_alloc_bytes as u32
        };
        let work_us_raw = encode_opt_us(p.work_us, &mut saturated);
        let input_to_frame_us_raw = encode_opt_us(p.input_to_frame_us, &mut saturated);
        let pacing_us_raw = pack_u24(p.pacing_us, &mut saturated);
        let omitted_host_us_raw = pack_u24(p.omitted_host_us, &mut saturated);
        let runtime_uninstrumented_us_raw = pack_u24(p.runtime_uninstrumented_us, &mut saturated);
        let top_system_us_raw = pack_u24(p.top_system_us, &mut saturated);
        let mut flags = p.flags;
        if saturated {
            flags |= EXPORT_FLAG_SATURATED;
        }
        Self {
            seq: p.seq,
            at_us: p.at_us,
            work_us_raw,
            input_to_frame_us_raw,
            ui_alloc_bytes_raw,
            ui_alloc_count: p.ui_alloc_count,
            host_spans_packed,
            poll_count: p.poll_count,
            flags,
            outcome: p.outcome,
            host_span_len: p.host_span_len,
            top_system_idx: p.top_system_idx,
            pacing_us_raw,
            omitted_host_us_raw,
            runtime_uninstrumented_us_raw,
            top_system_us_raw,
            stages_us_raw,
        }
    }

    #[inline]
    pub fn stage_valid(&self) -> bool { (self.flags & EXPORT_FLAG_STAGE_VALID) != 0 }
    #[inline]
    pub fn host_valid(&self) -> bool { (self.flags & EXPORT_FLAG_HOST_VALID) != 0 }
    #[inline]
    pub fn is_breach(&self) -> bool { (self.flags & EXPORT_FLAG_BREACH) != 0 }
    #[inline]
    pub fn has_alloc(&self) -> bool { (self.flags & EXPORT_FLAG_HAS_ALLOC) != 0 }
    #[inline]
    pub fn is_saturated(&self) -> bool { (self.flags & EXPORT_FLAG_SATURATED) != 0 }
    #[inline]
    pub fn work_us(&self) -> Option<u32> {
        (self.work_us_raw != NONE_US).then_some(self.work_us_raw)
    }
    #[inline]
    pub fn pacing_us(&self) -> u32 {
        unpack_u24(self.pacing_us_raw)
    }
    #[inline]
    pub fn input_to_frame_us(&self) -> Option<u32> {
        (self.input_to_frame_us_raw != NONE_US).then_some(self.input_to_frame_us_raw)
    }
    #[inline]
    pub fn ui_alloc_bytes(&self) -> u64 {
        u64::from(self.ui_alloc_bytes_raw)
    }
    #[inline]
    pub fn omitted_host_us(&self) -> u32 {
        unpack_u24(self.omitted_host_us_raw)
    }
    #[inline]
    pub fn runtime_uninstrumented_us(&self) -> u32 {
        unpack_u24(self.runtime_uninstrumented_us_raw)
    }
    #[inline]
    pub fn top_system_us(&self) -> u32 {
        unpack_u24(self.top_system_us_raw)
    }
    #[inline]
    pub fn top_system_idx(&self) -> u8 {
        self.top_system_idx
    }
    #[inline]
    pub fn top_system_from(&self, table: &[&'static str]) -> Option<&'static str> {
        self.top_system_idx
            .checked_sub(1)
            .and_then(|i| table.get(usize::from(i)).copied())
    }
    #[inline]
    pub(crate) fn set_top_system_idx(&mut self, idx: u8, saturated: bool) {
        self.top_system_idx = idx;
        if idx == 0 {
            self.top_system_us_raw = [0; 3];
        }
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub fn stage_us(&self, idx: usize) -> u32 {
        self.stages_us_raw.get(idx).copied().map_or(0, unpack_u24)
    }
    #[inline]
    pub fn stages_us(&self) -> [u32; EXPORT_STAGE_COUNT] {
        let mut out = [0u32; EXPORT_STAGE_COUNT];
        for (dst, &raw) in out.iter_mut().zip(self.stages_us_raw.iter()) {
            *dst = unpack_u24(raw);
        }
        out
    }
    #[inline]
    pub fn host_spans_iter(&self) -> impl ExactSizeIterator<Item = HostSpanEntry> + '_ {
        let len = usize::from(self.host_span_len).min(EXPORT_TOP_SPANS);
        self.host_spans_packed[..len]
            .iter()
            .copied()
            .map(unpack_host_span)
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

/// Heap-backed circular export ring grown geometrically (`64 -> 128 -> ... -> capacity`) via
/// fallible `try_reserve_exact`.
pub(crate) struct ExportRing {
    items: Vec<ExportFrame>,
    top_systems: Vec<&'static str>,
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
        let initial = capacity.min(INITIAL_EXPORT_CAPACITY);
        let mut items = Vec::new();
        items.try_reserve_exact(initial).ok()?;
        Some(Self {
            items,
            top_systems: Vec::new(),
            capacity,
            head: 0,
            len: 0,
            outcome_counts: [0; 3],
            omitted_quiet_attempts: 0,
            host_unavailable_count: 0,
        })
    }

    pub(crate) fn record_attempt(
        &mut self,
        rec: AttemptRecord,
    ) -> Option<(ExportFrame, Option<&'static str>)> {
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
        let mut saturated = false;
        if rec.breached {
            flags |= EXPORT_FLAG_BREACH;
        }
        if rec.trigger_hit {
            flags |= EXPORT_FLAG_TRIGGER_HIT;
        }
        let (ui_alloc_bytes, ui_alloc_count) = match rec.ui_alloc {
            Some(a) => {
                flags |= EXPORT_FLAG_HAS_ALLOC;
                if a.requests > u64::from(u32::MAX) {
                    saturated = true;
                }
                (a.bytes, a.requests.min(u64::from(u32::MAX)) as u32)
            }
            None => (0, 0),
        };
        let mut stages_us = [0u32; EXPORT_STAGE_COUNT];
        let pacing_us = if let Some(st) = rec.stages {
            flags |= EXPORT_FLAG_STAGE_VALID;
            if st.other_ns() == u32::MAX || st.known_ns().contains(&u32::MAX) {
                saturated = true;
            }
            for (dst, &ns) in stages_us[..KNOWN_STAGES].iter_mut().zip(st.known_ns().iter()) {
                *dst = nanos_to_us_round(u128::from(ns));
            }
            stages_us[KNOWN_STAGES] = nanos_to_us_round(u128::from(st.other_ns()));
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
        let top_system_idx = intern_top_system_into(&mut self.top_systems, top_system, &mut saturated);
        let top_system_us = if top_system_idx == 0 { 0 } else { top_system_us };
        let runtime_uninstrumented_us = match (rec.stages, rec.host_attr) {
            (Some(st), HostAttribution::Available(sum)) => {
                let rt_ns = st.get(FrameStage::Runtime).as_nanos().min(u128::from(u64::MAX)) as u64;
                nanos_to_us_round(u128::from(rt_ns.saturating_sub(sum.runtime_attributed_ns)))
            }
            _ => 0,
        };
        let work_us = if is_drawn { opt_dur_to_us(rec.work, &mut saturated) } else { None };
        let input_to_frame_us = opt_dur_to_us(rec.input_to_frame, &mut saturated);
        if saturated {
            flags |= EXPORT_FLAG_SATURATED;
        }
        let frame = ExportFrame::from_parts(ExportFrameParts {
            seq: rec.seq,
            at_us: nanos_to_us_round_u64(rec.at.saturating_duration_since(rec.epoch).as_nanos()),
            outcome: rec.outcome,
            work_us,
            pacing_us,
            input_to_frame_us,
            poll_count,
            flags,
            ui_alloc_bytes,
            ui_alloc_count,
            stages_us,
            host_spans,
            host_span_len,
            omitted_host_us,
            runtime_uninstrumented_us,
            top_system_idx,
            top_system_us,
        });
        self.push(frame);
        Some((frame, top_system))
    }

    fn push(&mut self, frame: ExportFrame) {
        if self.items.len() < self.capacity {
            if self.items.len() == self.items.capacity() {
                let floor = self.capacity.min(INITIAL_EXPORT_CAPACITY);
                let target = self
                    .items
                    .capacity()
                    .saturating_mul(2)
                    .clamp(floor, self.capacity);
                let additional = target.saturating_sub(self.items.len());
                if self.items.try_reserve_exact(additional).is_err() {
                    if !self.items.is_empty() {
                        self.capacity = self.items.len();
                        self.items[self.head] = frame;
                        self.head = (self.head + 1) % self.capacity;
                        self.len = self.capacity;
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
        self.top_systems.clear();
        self.head = 0;
        self.len = 0;
        self.outcome_counts = [0; 3];
        self.omitted_quiet_attempts = 0;
        self.host_unavailable_count = 0;
    }

    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.items.capacity().saturating_mul(std::mem::size_of::<ExportFrame>()))
            .saturating_add(self.top_systems.capacity().saturating_mul(std::mem::size_of::<&'static str>()))
    }
    #[cfg(test)]
    #[inline]
    pub(crate) fn allocated_capacity(&self) -> usize { self.items.capacity() }
    #[inline]
    pub(crate) fn top_systems(&self) -> &[&'static str] { &self.top_systems }
    #[inline]
    pub(crate) fn len(&self) -> usize { self.len }
    #[inline]
    pub(crate) fn is_empty(&self) -> bool { self.len == 0 }
    #[inline]
    pub(crate) fn capacity(&self) -> usize { self.capacity }
    #[inline]
    pub(crate) fn outcome_counts(&self) -> [u64; 3] { self.outcome_counts }
    #[inline]
    pub(crate) fn omitted_quiet_attempts(&self) -> u64 { self.omitted_quiet_attempts }
    #[inline]
    pub(crate) fn host_unavailable_count(&self) -> u64 { self.host_unavailable_count }
}

/// Explicit lifecycle state machine for the lazily allocated export ring (zero heap bytes when
/// [`Self::Inactive`] or [`Self::Dormant`]).
#[derive(Default)]
pub(crate) enum ExportRingState {
    #[default]
    Inactive,
    /// Recording is enabled while the ring holds zero recorded frames (e.g. enabled while hidden
    /// or hidden before any frame is recorded); zero heap bytes are retained until shown or the
    /// first frame is recorded.
    Dormant { capacity: usize },
    Active(Box<ExportRing>),
    /// Recording was turned off while capture was `Frozen`; retain captured frames until unfreeze,
    /// `Clear`, re-enable, or explicit [`RingEvent::Release`].
    PreservedWhileFrozen(Box<ExportRing>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RingEvent {
    SetRecording { active: bool, visible: bool, frozen: bool, capacity: usize },
    /// Monitor became hidden while unfrozen: release storage into `Dormant` only if empty
    /// (`len == 0`), preserving any previously recorded frames across hide/show.
    HideUnfrozen,
    /// Monitor became visible: materialize a `Dormant` export ring into `Active`.
    Show,
    Release,
    Unfreeze { visible: bool },
    Clear { visible: bool },
}

impl ExportRingState {
    pub(crate) fn step(&mut self, event: RingEvent) {
        match event {
            RingEvent::SetRecording { active: true, visible, capacity, .. } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive | Self::Dormant { .. } => {
                        if capacity == 0 {
                            Self::Inactive
                        } else if visible {
                            ExportRing::try_new(capacity)
                                .map_or(Self::Inactive, |r| Self::Active(Box::new(r)))
                        } else {
                            Self::Dormant { capacity }
                        }
                    }
                    Self::Active(ring) | Self::PreservedWhileFrozen(ring) => Self::Active(ring),
                };
            }
            RingEvent::SetRecording { active: false, frozen, .. } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive | Self::Dormant { .. } => Self::Inactive,
                    Self::Active(ring) | Self::PreservedWhileFrozen(ring) => {
                        if frozen { Self::PreservedWhileFrozen(ring) } else { Self::Inactive }
                    }
                };
            }
            RingEvent::HideUnfrozen => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Active(ring) if ring.is_empty() => {
                        Self::Dormant { capacity: ring.capacity() }
                    }
                    other => other,
                };
            }
            RingEvent::Show => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Dormant { capacity } => ExportRing::try_new(capacity)
                        .map_or(Self::Inactive, |r| Self::Active(Box::new(r))),
                    other => other,
                };
            }
            RingEvent::Release => *self = Self::Inactive,
            RingEvent::Unfreeze { visible } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::PreservedWhileFrozen(_) => Self::Inactive,
                    Self::Active(ring) if !visible && ring.is_empty() => {
                        Self::Dormant { capacity: ring.capacity() }
                    }
                    Self::Dormant { capacity } if visible => ExportRing::try_new(capacity)
                        .map_or(Self::Inactive, |r| Self::Active(Box::new(r))),
                    other => other,
                };
            }
            RingEvent::Clear { visible } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive => Self::Inactive,
                    Self::Dormant { capacity } => Self::Dormant { capacity },
                    Self::Active(mut ring) => {
                        if visible {
                            ring.clear();
                            Self::Active(ring)
                        } else {
                            Self::Dormant { capacity: ring.capacity() }
                        }
                    }
                    Self::PreservedWhileFrozen(_) => Self::Inactive,
                };
            }
        }
    }

    /// Returns the active export ring, lazily materializing a `Dormant` ring on first record.
    #[inline]
    pub(crate) fn active_or_materialize_mut(&mut self) -> Option<&mut ExportRing> {
        if let Self::Dormant { capacity } = *self {
            *self = ExportRing::try_new(capacity)
                .map_or(Self::Inactive, |r| Self::Active(Box::new(r)));
        }
        match self {
            Self::Active(ring) => Some(ring),
            Self::Inactive | Self::Dormant { .. } | Self::PreservedWhileFrozen(_) => None,
        }
    }

    #[inline]
    pub(crate) fn readable(&self) -> Option<&ExportRing> {
        match self {
            Self::Active(ring) | Self::PreservedWhileFrozen(ring) => Some(ring),
            Self::Inactive | Self::Dormant { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn is_allocated(&self) -> bool {
        matches!(self, Self::Active(_) | Self::PreservedWhileFrozen(_))
    }
    #[inline]
    pub(crate) fn len(&self) -> usize { self.readable().map_or(0, ExportRing::len) }
}
