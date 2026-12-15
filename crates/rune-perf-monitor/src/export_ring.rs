//! Lazily allocated compact rolling export ring buffer with explicit lifecycle state machine.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{FrameCacheCounts, FrameOutcome, FrameStage};
use rune_perf::live::CacheCounts;
use rune_present::{FrameExecPath, FramePacingCode};

use crate::spans::{
    EXPORT_TOP_SPANS, HostAttribution, HostSpanEntry, nanos_to_us_round, nanos_to_us_round_u64,
};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES, StageAlloc, StageTimes};

mod frame;

pub use frame::{
    EXPORT_FLAG_BREACH, EXPORT_FLAG_HAS_ALLOC, EXPORT_FLAG_HAS_GPU_STATS, EXPORT_FLAG_HOST_VALID,
    EXPORT_FLAG_SATURATED, EXPORT_FLAG_STAGE_VALID, EXPORT_FLAG_TRIGGER_HIT, ExportFrame,
};
pub(crate) use frame::{ExportFrameParts, intern_top_system_into, opt_dur_to_us};

/// Initial geometric chunk size for [`ExportRing::items`].
const INITIAL_EXPORT_CAPACITY: usize = 64;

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

/// Counts of pacing gate skips observed over the active export ring horizon, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GateSkipCounts {
    pub total: u64,
    pub stale: u64,
    pub submit_gap: u64,
    pub target_gap: u64,
    pub drain: u64,
    pub other: u64,
}

impl GateSkipCounts {
    #[inline]
    pub fn record(&mut self, code: FramePacingCode) {
        self.total = self.total.saturating_add(1);
        match code {
            FramePacingCode::SkipStale => self.stale = self.stale.saturating_add(1),
            FramePacingCode::SkipSubmitGap => self.submit_gap = self.submit_gap.saturating_add(1),
            FramePacingCode::SkipTargetGap => self.target_gap = self.target_gap.saturating_add(1),
            FramePacingCode::SkipDrain => self.drain = self.drain.saturating_add(1),
            _ => self.other = self.other.saturating_add(1),
        }
    }
}

/// Export frame plus resolved static interned labels pinned alongside a held peak.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeldExportFrame {
    pub(crate) frame: ExportFrame,
    pub(crate) top_system: Option<&'static str>,
    pub(crate) whole_why: Option<&'static str>,
}

pub(crate) struct AttemptRecord {
    pub(crate) seq: u64,
    pub(crate) epoch: Instant,
    pub(crate) at: Instant,
    pub(crate) outcome: FrameOutcome,
    pub(crate) work: Option<Duration>,
    pub(crate) stages: Option<StageTimes>,
    pub(crate) stage_alloc: Option<StageAlloc>,
    pub(crate) host_attr: HostAttribution,
    pub(crate) input_to_frame: Option<Duration>,
    pub(crate) ui_alloc: Option<ThreadTraffic>,
    pub(crate) cache: Option<FrameCacheCounts>,
    pub(crate) gpu_stats: Option<rune::FrameGpuStats>,
    pub(crate) exec_path: FrameExecPath,
    pub(crate) pacing_code: FramePacingCode,
    pub(crate) paint_passes: u8,
    pub(crate) present_wait: Option<Duration>,
    pub(crate) breached: bool,
    pub(crate) trigger_hit: bool,
    pub(crate) quiet_threshold_us: u32,
}

/// Heap-backed circular export ring grown geometrically (`64 -> 128 -> ... -> capacity`) via
/// fallible `try_reserve_exact`.
pub(crate) struct ExportRing {
    items: Vec<ExportFrame>,
    top_systems: Vec<&'static str>,
    whole_reasons: Vec<&'static str>,
    capacity: usize,
    head: usize,
    len: usize,
    outcome_counts: [u64; 3],
    omitted_quiet_attempts: u64,
    omitted_unchanged: u64,
    omitted_skipped: u64,
    gate_skips: GateSkipCounts,
    memo_cache: CacheCounts,
    paint_cache: CacheCounts,
    host_unavailable_count: u64,
    /// Cumulative exclusive UI-thread TLS allocation traffic (`gross`, `net = alloc - dealloc`)
    /// across all attempted frames since this ring started or last cleared (including omitted
    /// quiet attempts and frames evicted by ring wrap-around, matching `outcome_counts` and
    /// `memo_cache`/`paint_cache`). Reset to zero in [`Self::clear`].
    stage_alloc: StageAlloc,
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
            whole_reasons: Vec::new(),
            capacity,
            head: 0,
            len: 0,
            outcome_counts: [0; 3],
            omitted_quiet_attempts: 0,
            omitted_unchanged: 0,
            omitted_skipped: 0,
            gate_skips: GateSkipCounts::default(),
            memo_cache: CacheCounts::default(),
            paint_cache: CacheCounts::default(),
            host_unavailable_count: 0,
            stage_alloc: StageAlloc::default(),
        })
    }

    pub(crate) fn record_attempt(&mut self, rec: AttemptRecord) -> (Option<HeldExportFrame>, bool) {
        let idx = outcome_index(rec.outcome);
        self.outcome_counts[idx] = self.outcome_counts[idx].saturating_add(1);
        if let Some(sa) = rec.stage_alloc {
            self.stage_alloc.merge(&sa);
        }
        if let Some(c) = rec.cache {
            self.memo_cache = self
                .memo_cache
                .saturating_add(CacheCounts::new(u64::from(c.memo_hits), u64::from(c.memo_misses)));
            self.paint_cache = self
                .paint_cache
                .saturating_add(CacheCounts::new(u64::from(c.paint_hits), u64::from(c.paint_misses)));
        }

        let is_drawn = rec.outcome == FrameOutcome::Drawn;
        let retain = if is_drawn || rec.quiet_threshold_us == 0 {
            true
        } else {
            let threshold = u64::from(rec.quiet_threshold_us);
            let stage_over = rec
                .stages
                .is_some_and(|st| nanos_to_us_round_u64(st.work_exclusive_nanos()) >= threshold);
            let host_over = matches!(
                rec.host_attr,
                HostAttribution::Available(sum) if sum.non_pacing_measured_us() >= threshold
            );
            stage_over || host_over
        };
        if !retain {
            self.omitted_quiet_attempts = self.omitted_quiet_attempts.saturating_add(1);
            match rec.outcome {
                FrameOutcome::Unchanged => {
                    self.omitted_unchanged = self.omitted_unchanged.saturating_add(1);
                }
                _ => {
                    self.omitted_skipped = self.omitted_skipped.saturating_add(1);
                }
            }
            return (None, false);
        }

        let mut flags = 0u16;
        let mut saturated = false;
        if rec.breached {
            flags |= EXPORT_FLAG_BREACH;
        }
        if rec.trigger_hit {
            flags |= EXPORT_FLAG_TRIGGER_HIT;
        }
        let (ui_alloc_bytes, ui_alloc_count, ui_net_alloc_bytes) = match rec.ui_alloc {
            Some(a) => {
                flags |= EXPORT_FLAG_HAS_ALLOC;
                if a.requests > u64::from(u32::MAX) {
                    saturated = true;
                }
                (
                    a.bytes,
                    a.requests.min(u64::from(u32::MAX)) as u32,
                    a.net_bytes(),
                )
            }
            None => (0, 0, 0),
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
        let prev_caps = (
            self.items.capacity(),
            self.top_systems.capacity(),
            self.whole_reasons.capacity(),
        );
        let top_system_idx = intern_top_system_into(&mut self.top_systems, top_system, &mut saturated);
        let top_system_us = if top_system_idx == 0 { 0 } else { top_system_us };
        let runtime_uninstrumented_us = match (rec.stages, rec.host_attr) {
            (Some(st), HostAttribution::Available(sum)) => {
                let rt_ns = st.get(FrameStage::Runtime).as_nanos().min(u128::from(u64::MAX)) as u64;
                nanos_to_us_round(u128::from(rt_ns.saturating_sub(sum.runtime_attributed_ns)))
            }
            _ => 0,
        };
        let work_us = if is_drawn {
            opt_dur_to_us(rec.work, &mut saturated)
        } else {
            None
        };
        let input_to_frame_us = opt_dur_to_us(rec.input_to_frame, &mut saturated);
        let present_wait_us = opt_dur_to_us(rec.present_wait, &mut saturated);
        let (gpu_us, draw_calls, render_passes, damage_pct, whole_why) = match rec.gpu_stats {
            Some(g) => {
                flags |= EXPORT_FLAG_HAS_GPU_STATS;
                (
                    g.gpu_us,
                    g.draw_calls,
                    g.render_passes,
                    Some(g.damage_pct),
                    g.whole_why,
                )
            }
            None => (None, 0, 0, None, None),
        };
        let whole_why_idx =
            intern_top_system_into(&mut self.whole_reasons, whole_why, &mut saturated);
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
            ui_net_alloc_bytes,
            stages_us,
            host_spans,
            host_span_len,
            omitted_host_us,
            runtime_uninstrumented_us,
            top_system_idx,
            top_system_us,
            gpu_us,
            draw_calls,
            render_passes,
            damage_pct,
            exec_path: rec.exec_path,
            whole_why_idx,
            paint_passes: rec.paint_passes,
            pacing_code: rec.pacing_code,
            present_wait_us,
            present_dt_us: None,
            target_lag_us: None,
        });
        self.push(frame);
        let grew = prev_caps
            != (
                self.items.capacity(),
                self.top_systems.capacity(),
                self.whole_reasons.capacity(),
            );
        (
            Some(HeldExportFrame {
                frame,
                top_system,
                whole_why,
            }),
            grew,
        )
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

    /// Backfills an asynchronously completed hardware GPU duration onto the retained frame
    /// matching `seq`, scanning backwards from the newest slot (typically 1–4 frames back).
    pub(crate) fn backfill_gpu_us(&mut self, seq: u64, gpu_us: u32) -> bool {
        let count = self.items.len();
        if self.len == 0 || count == 0 {
            return false;
        }
        for offset in (0..self.len).rev() {
            let idx = (self.head + offset) % count;
            if self.items[idx].seq == seq {
                self.items[idx].set_gpu_us(gpu_us);
                return true;
            }
        }
        false
    }

    /// Backfills asynchronously resolved scanout/present timing onto the retained frame matching `seq`.
    pub(crate) fn backfill_presented_time(
        &mut self,
        seq: u64,
        present_dt_us: Option<u32>,
        target_lag_us: Option<i32>,
    ) -> bool {
        let count = self.items.len();
        if self.len == 0 || count == 0 {
            return false;
        }
        for offset in (0..self.len).rev() {
            let idx = (self.head + offset) % count;
            if self.items[idx].seq == seq {
                self.items[idx].set_presented_time(present_dt_us, target_lag_us);
                return true;
            }
        }
        false
    }

    /// Records one pacing gate-skip classification on this ring's active horizon.
    #[inline]
    pub(crate) fn record_gate_skip(&mut self, code: FramePacingCode) {
        self.gate_skips.record(code);
    }

    #[inline]
    fn with_gate_skips(mut self, gate_skips: GateSkipCounts) -> Self {
        self.gate_skips = gate_skips;
        self
    }

    /// Backfills post-encoded host sub-spans (such as post-frame `FrameStage::A11y` spans)
    /// onto the retained frame matching `seq`.
    pub(crate) fn backfill_host_spans(
        &mut self,
        seq: u64,
        extra: crate::spans::HostSpanSummary,
    ) -> (Option<HeldExportFrame>, bool) {
        let count = self.items.len();
        if self.len == 0 || count == 0 {
            return (None, false);
        }
        let prev_cap = self.top_systems.capacity();
        for offset in (0..self.len).rev() {
            let idx = (self.head + offset) % count;
            if self.items[idx].seq == seq {
                self.items[idx].merge_host_spans(extra, &mut self.top_systems);
                let frame = self.items[idx];
                let top_system = frame.top_system_from(&self.top_systems);
                let whole_why = frame.whole_why_from(&self.whole_reasons);
                let grew = self.top_systems.capacity() != prev_cap;
                return (
                    Some(HeldExportFrame {
                        frame,
                        top_system,
                        whole_why,
                    }),
                    grew,
                );
            }
        }
        (None, false)
    }

    /// Backfills a post-encoded stage duration (such as `Host::a11y_turn`'s `FrameStage::A11y`),
    /// post-encoded UI-thread allocations, and updated total main-thread work/breach flag onto the
    /// retained frame matching `seq` (or the newest frame when `seq` is `None`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn backfill_stage(
        &mut self,
        seq: Option<u64>,
        stage: rune::FrameStage,
        dur: std::time::Duration,
        new_work: Option<std::time::Duration>,
        extra_alloc: Option<ThreadTraffic>,
        breached: bool,
        trigger_hit: bool,
    ) -> Option<HeldExportFrame> {
        let stage_idx = crate::stages::stage_index(stage)?;
        let count = self.items.len();
        if self.len == 0 || count == 0 {
            return None;
        }
        let add_us = nanos_to_us_round(dur.as_nanos());
        for offset in (0..self.len).rev() {
            let idx = (self.head + offset) % count;
            if seq.is_none_or(|s| self.items[idx].seq == s) {
                self.items[idx].add_stage_us(stage_idx, add_us);
                if let Some(work) = new_work {
                    self.items[idx].set_work_and_breach(work, breached, trigger_hit);
                }
                if let Some(alloc) = extra_alloc {
                    self.items[idx].add_ui_alloc(alloc);
                    self.stage_alloc.add_stage_traffic(stage, alloc);
                }
                let frame = self.items[idx];
                let top_system = frame.top_system_from(&self.top_systems);
                let whole_why = frame.whole_why_from(&self.whole_reasons);
                return Some(HeldExportFrame {
                    frame,
                    top_system,
                    whole_why,
                });
            }
        }
        None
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
        self.whole_reasons.clear();
        self.head = 0;
        self.len = 0;
        self.outcome_counts = [0; 3];
        self.omitted_quiet_attempts = 0;
        self.omitted_unchanged = 0;
        self.omitted_skipped = 0;
        self.gate_skips = GateSkipCounts::default();
        self.memo_cache = CacheCounts::default();
        self.paint_cache = CacheCounts::default();
        self.host_unavailable_count = 0;
        self.stage_alloc = StageAlloc::default();
    }

    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.items
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ExportFrame>()),
            )
            .saturating_add(
                self.top_systems
                    .capacity()
                    .saturating_mul(std::mem::size_of::<&'static str>()),
            )
            .saturating_add(
                self.whole_reasons
                    .capacity()
                    .saturating_mul(std::mem::size_of::<&'static str>()),
            )
    }
    #[cfg(test)]
    #[inline]
    pub(crate) fn allocated_capacity(&self) -> usize { self.items.capacity() }
    #[inline]
    pub(crate) fn top_systems(&self) -> &[&'static str] { &self.top_systems }
    #[inline]
    pub(crate) fn whole_reasons(&self) -> &[&'static str] { &self.whole_reasons }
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
    pub(crate) fn omitted_unchanged(&self) -> u64 { self.omitted_unchanged }
    #[inline]
    pub(crate) fn omitted_skipped(&self) -> u64 { self.omitted_skipped }
    #[inline]
    pub(crate) fn gate_skips(&self) -> GateSkipCounts { self.gate_skips }
    #[inline]
    pub(crate) fn memo_cache(&self) -> CacheCounts { self.memo_cache }
    #[inline]
    pub(crate) fn paint_cache(&self) -> CacheCounts { self.paint_cache }
    #[inline]
    pub(crate) fn host_unavailable_count(&self) -> u64 { self.host_unavailable_count }
    /// Cumulative per-stage UI-thread TLS allocation traffic across all attempted frames since
    /// this ring started or last cleared (scope: `"attempts"`, not bounded to retained `items`).
    #[inline]
    pub(crate) fn stage_alloc(&self) -> StageAlloc { self.stage_alloc }
}

/// Explicit lifecycle state machine for the lazily allocated export ring (zero heap bytes when
/// [`Self::Inactive`] or [`Self::Dormant`]).
#[derive(Default)]
pub(crate) enum ExportRingState {
    #[default]
    Inactive,
    Dormant {
        capacity: usize,
        gate_skips: GateSkipCounts,
    },
    Active(Box<ExportRing>),
    PreservedWhileFrozen(Box<ExportRing>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RingEvent {
    SetRecording { active: bool, visible: bool, frozen: bool, capacity: usize },
    HideUnfrozen,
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
                    Self::Inactive => {
                        if capacity == 0 {
                            Self::Inactive
                        } else if visible {
                            ExportRing::try_new(capacity)
                                .map_or(Self::Inactive, |r| Self::Active(Box::new(r)))
                        } else {
                            Self::Dormant {
                                capacity,
                                gate_skips: GateSkipCounts::default(),
                            }
                        }
                    }
                    Self::Dormant { gate_skips, .. } => {
                        if capacity == 0 {
                            Self::Inactive
                        } else if visible {
                            ExportRing::try_new(capacity).map_or(Self::Inactive, |r| {
                                Self::Active(Box::new(r.with_gate_skips(gate_skips)))
                            })
                        } else {
                            Self::Dormant {
                                capacity,
                                gate_skips,
                            }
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
                    Self::Active(ring) if ring.is_empty() => Self::Dormant {
                        capacity: ring.capacity(),
                        gate_skips: ring.gate_skips(),
                    },
                    other => other,
                };
            }
            RingEvent::Show => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Dormant {
                        capacity,
                        gate_skips,
                    } => ExportRing::try_new(capacity).map_or(Self::Inactive, |r| {
                        Self::Active(Box::new(r.with_gate_skips(gate_skips)))
                    }),
                    other => other,
                };
            }
            RingEvent::Release => *self = Self::Inactive,
            RingEvent::Unfreeze { visible } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::PreservedWhileFrozen(_) => Self::Inactive,
                    Self::Active(ring) if !visible && ring.is_empty() => Self::Dormant {
                        capacity: ring.capacity(),
                        gate_skips: ring.gate_skips(),
                    },
                    Self::Dormant {
                        capacity,
                        gate_skips,
                    } if visible => ExportRing::try_new(capacity).map_or(Self::Inactive, |r| {
                        Self::Active(Box::new(r.with_gate_skips(gate_skips)))
                    }),
                    other => other,
                };
            }
            RingEvent::Clear { visible } => {
                let prev = std::mem::take(self);
                *self = match prev {
                    Self::Inactive => Self::Inactive,
                    Self::Dormant { capacity, .. } => Self::Dormant {
                        capacity,
                        gate_skips: GateSkipCounts::default(),
                    },
                    Self::Active(mut ring) => {
                        if visible {
                            ring.clear();
                            Self::Active(ring)
                        } else {
                            Self::Dormant {
                                capacity: ring.capacity(),
                                gate_skips: GateSkipCounts::default(),
                            }
                        }
                    }
                    Self::PreservedWhileFrozen(_) => Self::Inactive,
                };
            }
        }
    }

    #[inline]
    pub(crate) fn record_gate_skip(&mut self, code: FramePacingCode) {
        match self {
            Self::Active(ring) => ring.record_gate_skip(code),
            Self::Dormant { gate_skips, .. } => gate_skips.record(code),
            Self::Inactive | Self::PreservedWhileFrozen(_) => {}
        }
    }

    #[inline]
    pub(crate) fn gate_skips(&self) -> GateSkipCounts {
        match self {
            Self::Active(ring) | Self::PreservedWhileFrozen(ring) => ring.gate_skips(),
            Self::Dormant { gate_skips, .. } => *gate_skips,
            Self::Inactive => GateSkipCounts::default(),
        }
    }

    #[inline]
    pub(crate) fn active_or_materialize_mut(&mut self) -> (Option<&mut ExportRing>, bool) {
        let mut materialized = false;
        if let Self::Dormant {
            capacity,
            gate_skips,
        } = *self
        {
            *self = ExportRing::try_new(capacity).map_or(Self::Inactive, |r| {
                Self::Active(Box::new(r.with_gate_skips(gate_skips)))
            });
            materialized = matches!(self, Self::Active(_));
        }
        let ring = match self {
            Self::Active(ring) => Some(ring.as_mut()),
            Self::Inactive | Self::Dormant { .. } | Self::PreservedWhileFrozen(_) => None,
        };
        (ring, materialized)
    }

    #[inline]
    pub(crate) fn active_mut(&mut self) -> Option<&mut ExportRing> {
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