//! Explicit per-attempt host sub-span state machine and lazy nanosecond scratch buffers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameStage, StageBoundary};

use super::{
    EXPORT_TOP_SPANS, HostAttribution, HostSpanEntry, HostSpanId, HostSpanInvalidReason,
    HostSpanSummary, HostSpanTable, HostSpanToken, MAX_HOST_SPANS, MAX_SPAN_DEPTH,
    nanos_to_us_round,
};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES, MAX_STACK_DEPTH, stage_index};

const OTHER_STAGE_SLOT: usize = KNOWN_STAGES;

static NEXT_MONITOR_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_monitor_id() -> u64 {
    loop {
        let id = NEXT_MONITOR_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[inline]
fn stage_slot_index(stage: FrameStage) -> usize {
    stage_index(stage).unwrap_or(OTHER_STAGE_SLOT)
}

#[inline]
fn is_pacing_stage_idx(idx: usize) -> bool {
    matches!(idx, 1 | 2 | 14) // DisplayLink, Acquire, Present
}

#[derive(Clone, Copy, Debug)]
struct OpenSpan {
    id: HostSpanId,
    /// Stage depth where this span opened; charging pauses while any nested Rune stage runs.
    stage_depth: u8,
    entry_id: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<OpenSpan>() == 8);

#[derive(Clone, Copy, Debug)]
struct Collecting {
    generation: u64,
    seq: u64,
    stage_depth: u8,
    last_ts: Instant,
    span_depth: u8,
    next_entry_id: u32,
    dirty_stages: u32,
    poll_count: u16,
    top_system: Option<&'static str>,
    top_system_ns: u64,
}

impl Collecting {
    #[inline]
    fn charge(&mut self, at: Instant, bufs: &mut ScratchBuffers) {
        if at <= self.last_ts {
            return;
        }
        let delta_ns = at.saturating_duration_since(self.last_ts).as_nanos();
        self.last_ts = at;
        if delta_ns == 0 || self.span_depth == 0 || self.stage_depth == 0 || bufs.table.is_empty() {
            return;
        }
        let top_span = bufs.span_stack[usize::from(self.span_depth - 1)];
        if top_span.stage_depth != self.stage_depth {
            return;
        }
        let stage_slot = stage_slot_index(bufs.stage_stack[usize::from(self.stage_depth - 1)]);
        let span_idx = top_span.id.index();
        let add = delta_ns.min(u128::from(u64::MAX)) as u64;
        let accum = bufs
            .accum_ns
            .get_or_insert_with(|| Box::new([[0u64; MAX_HOST_SPANS]; EXPORT_STAGE_COUNT]));
        accum[stage_slot][span_idx] = accum[stage_slot][span_idx].saturating_add(add);
        self.dirty_stages |= 1u32 << stage_slot;
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum ScratchState {
    #[default]
    Idle,
    Collecting(Collecting),
    Closed {
        seq: u64,
        summary: HostSpanSummary,
    },
    /// Collecting post-Redraw `FrameStage::A11y` host spans after `Redraw::End` closed `base`.
    PostA11y {
        base: HostSpanSummary,
        collecting: Collecting,
    },
    Invalid {
        seq: u64,
        reason: HostSpanInvalidReason,
    },
    Detached,
}

pub(super) enum ScratchEvent {
    Reset,
    SetTable(HostSpanTable),
    ReleaseScratch,
    Detach,
    Stage {
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    },
    Interrupted,
    SpanEnter {
        at: Instant,
        id: HostSpanId,
    },
    SpanExit {
        at: Instant,
        token: HostSpanToken,
    },
    NotePollPass,
    SystemSample {
        name: &'static str,
        dur: Duration,
    },
    Encoded {
        seq: u64,
    },
}

pub(super) enum StepResult {
    None,
    Entered(HostSpanToken),
    Drained(HostAttribution),
}

pub(super) struct ScratchBuffers {
    monitor_id: u64,
    next_generation: u64,
    pub(super) table: HostSpanTable,
    stage_stack: [FrameStage; MAX_STACK_DEPTH],
    span_stack: [OpenSpan; MAX_SPAN_DEPTH],
    /// Lazily allocated on first active host span charge (0 B when hidden or empty table).
    pub(super) accum_ns: Option<Box<[[u64; MAX_HOST_SPANS]; EXPORT_STAGE_COUNT]>>,
}

impl ScratchBuffers {
    fn new(table: HostSpanTable) -> Self {
        Self {
            monitor_id: alloc_monitor_id(),
            next_generation: 0,
            table,
            stage_stack: [FrameStage::Redraw; MAX_STACK_DEPTH],
            span_stack: [OpenSpan {
                id: HostSpanId(0),
                stage_depth: 0,
                entry_id: 0,
            }; MAX_SPAN_DEPTH],
            accum_ns: None,
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    fn clear_dirty(&mut self, mut dirty_stages: u32) {
        let Some(accum) = self.accum_ns.as_mut() else {
            return;
        };
        while dirty_stages != 0 {
            let slot = dirty_stages.trailing_zeros() as usize;
            dirty_stages &= dirty_stages - 1;
            if slot < EXPORT_STAGE_COUNT {
                accum[slot] = [0u64; MAX_HOST_SPANS];
            }
        }
    }
}

fn insert_top_entry(
    entries: &mut [HostSpanEntry; EXPORT_TOP_SPANS],
    len: &mut usize,
    omitted_us: &mut u32,
    cand: HostSpanEntry,
) {
    let mut pos = *len;
    while pos > 0 {
        let prev = entries[pos - 1];
        let better = cand.us > prev.us
            || (cand.us == prev.us
                && (cand.stage_idx, cand.span_id) < (prev.stage_idx, prev.span_id));
        if better {
            pos -= 1;
        } else {
            break;
        }
    }
    if pos >= EXPORT_TOP_SPANS {
        *omitted_us = omitted_us.saturating_add(cand.us);
        return;
    }
    if *len == EXPORT_TOP_SPANS {
        *omitted_us = omitted_us.saturating_add(entries[EXPORT_TOP_SPANS - 1].us);
    } else {
        *len += 1;
    }
    for i in (pos + 1..*len).rev() {
        entries[i] = entries[i - 1];
    }
    entries[pos] = cand;
}

fn finalize_summary(c: Collecting, bufs: &mut ScratchBuffers) -> HostSpanSummary {
    let mut entries = [HostSpanEntry::default(); EXPORT_TOP_SPANS];
    let mut len = 0usize;
    let mut omitted_us = 0u32;
    let mut stage_attributed_us = [0u32; KNOWN_STAGES];
    let mut runtime_attributed_ns = 0u64;
    let mut non_pacing_attributed_ns = 0u64;
    let runtime_slot = stage_index(FrameStage::Runtime);
    let span_count = bufs.table.len();
    let mut dirty = c.dirty_stages;

    if let Some(accum) = bufs.accum_ns.as_mut() {
        while dirty != 0 {
            let slot = dirty.trailing_zeros() as usize;
            dirty &= dirty - 1;
            if slot >= EXPORT_STAGE_COUNT {
                continue;
            }
            let mut stage_sum_ns = 0u64;
            for (span_idx, ns_slot) in accum[slot].iter_mut().enumerate().take(span_count) {
                let ns = std::mem::take(ns_slot);
                if ns == 0 {
                    continue;
                }
                stage_sum_ns = stage_sum_ns.saturating_add(ns);
                let us = nanos_to_us_round(u128::from(ns));
                if us > 0 {
                    let entry = HostSpanEntry {
                        stage_idx: slot as u8,
                        span_id: span_idx as u8,
                        us,
                    };
                    insert_top_entry(&mut entries, &mut len, &mut omitted_us, entry);
                }
            }
            if stage_sum_ns > 0 {
                if slot < KNOWN_STAGES {
                    stage_attributed_us[slot] = nanos_to_us_round(u128::from(stage_sum_ns));
                }
                if runtime_slot == Some(slot) {
                    runtime_attributed_ns = runtime_attributed_ns.saturating_add(stage_sum_ns);
                }
                if !is_pacing_stage_idx(slot) {
                    non_pacing_attributed_ns =
                        non_pacing_attributed_ns.saturating_add(stage_sum_ns);
                }
            }
        }
    }

    HostSpanSummary {
        entries,
        len: len as u8,
        omitted_us,
        stage_attributed_us,
        runtime_attributed_ns,
        non_pacing_attributed_ns,
        poll_count: c.poll_count,
        top_system: c.top_system,
        top_system_us: nanos_to_us_round(u128::from(c.top_system_ns)),
    }
}

fn invalidate(
    state: &mut ScratchState,
    bufs: &mut ScratchBuffers,
    c: Collecting,
    reason: HostSpanInvalidReason,
) -> StepResult {
    bufs.clear_dirty(c.dirty_stages);
    *state = ScratchState::Invalid { seq: c.seq, reason };
    StepResult::None
}

fn merge_summaries(mut base: HostSpanSummary, extra: HostSpanSummary) -> HostSpanSummary {
    let mut len = usize::from(base.len).min(EXPORT_TOP_SPANS);
    let mut omitted_us = base.omitted_us.saturating_add(extra.omitted_us);
    for entry in extra.entries() {
        let mut merged_existing = false;
        for slot in &mut base.entries[..len] {
            if slot.stage_idx == entry.stage_idx && slot.span_id == entry.span_id {
                slot.us = slot.us.saturating_add(entry.us);
                merged_existing = true;
                break;
            }
        }
        if merged_existing {
            // Re-sort small fixed array (`<= 8`) descending by `us`, tie-break ascending by key.
            let mut i = len;
            while i > 1 {
                let mut swapped = false;
                for j in 1..i {
                    let a = base.entries[j - 1];
                    let b = base.entries[j];
                    let b_better = b.us > a.us
                        || (b.us == a.us && (b.stage_idx, b.span_id) < (a.stage_idx, a.span_id));
                    if b_better {
                        base.entries.swap(j - 1, j);
                        swapped = true;
                    }
                }
                if !swapped {
                    break;
                }
                i -= 1;
            }
        } else {
            insert_top_entry(&mut base.entries, &mut len, &mut omitted_us, *entry);
        }
    }
    base.len = len as u8;
    base.omitted_us = omitted_us;
    for (dst, &src) in base
        .stage_attributed_us
        .iter_mut()
        .zip(extra.stage_attributed_us.iter())
    {
        *dst = dst.saturating_add(src);
    }
    base.runtime_attributed_ns = base
        .runtime_attributed_ns
        .saturating_add(extra.runtime_attributed_ns);
    base.non_pacing_attributed_ns = base
        .non_pacing_attributed_ns
        .saturating_add(extra.non_pacing_attributed_ns);
    base.poll_count = base.poll_count.saturating_add(extra.poll_count);
    if extra.top_system.is_some() && extra.top_system_us > base.top_system_us {
        base.top_system = extra.top_system;
        base.top_system_us = extra.top_system_us;
    }
    base
}

/// Single explicit transition function for per-attempt host sub-span attribution.
fn step(state: &mut ScratchState, event: ScratchEvent, bufs: &mut ScratchBuffers) -> StepResult {
    if matches!(*state, ScratchState::Detached) {
        return match event {
            ScratchEvent::Encoded { .. } => StepResult::Drained(HostAttribution::Unavailable(
                HostSpanInvalidReason::NoAttempt,
            )),
            _ => StepResult::None,
        };
    }
    match event {
        ScratchEvent::Detach => {
            bufs.accum_ns = None;
            let _ = bufs.alloc_generation();
            *state = ScratchState::Detached;
            StepResult::None
        }
        ScratchEvent::ReleaseScratch => {
            if matches!(*state, ScratchState::Idle) {
                bufs.accum_ns = None;
            }
            StepResult::None
        }
        ScratchEvent::Reset | ScratchEvent::SetTable(_) => {
            match *state {
                ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. } => {
                    bufs.clear_dirty(c.dirty_stages);
                }
                _ => {}
            }
            if let ScratchEvent::SetTable(table) = event {
                bufs.table = table;
                if table.is_empty() {
                    bufs.accum_ns = None;
                }
            }
            let _ = bufs.alloc_generation();
            *state = ScratchState::Idle;
            StepResult::None
        }
        ScratchEvent::Stage {
            at,
            stage,
            boundary,
            seq,
        } => {
            if stage == FrameStage::A11y
                && boundary == StageBoundary::Begin
                && let ScratchState::Closed {
                    seq: closed_seq,
                    summary,
                } = *state
                && seq.is_none_or(|s| s == closed_seq)
            {
                bufs.stage_stack[0] = FrameStage::A11y;
                *state = ScratchState::PostA11y {
                    base: summary,
                    collecting: Collecting {
                        generation: bufs.alloc_generation(),
                        seq: closed_seq,
                        stage_depth: 1,
                        last_ts: at,
                        span_depth: 0,
                        next_entry_id: 1,
                        dirty_stages: 0,
                        poll_count: 0,
                        top_system: None,
                        top_system_ns: 0,
                    },
                };
                return StepResult::None;
            }
            if stage == FrameStage::Redraw && boundary == StageBoundary::Begin {
                let Some(seq) = seq else {
                    return StepResult::None;
                };
                match *state {
                    ScratchState::Collecting(c)
                    | ScratchState::PostA11y { collecting: c, .. } => {
                        bufs.clear_dirty(c.dirty_stages);
                    }
                    _ => {}
                }
                bufs.stage_stack[0] = FrameStage::Redraw;
                *state = ScratchState::Collecting(Collecting {
                    generation: bufs.alloc_generation(),
                    seq,
                    stage_depth: 1,
                    last_ts: at,
                    span_depth: 0,
                    next_entry_id: 1,
                    dirty_stages: 0,
                    poll_count: 0,
                    top_system: None,
                    top_system_ns: 0,
                });
                return StepResult::None;
            }
            let (base, mut c) = match *state {
                ScratchState::Collecting(c) => {
                    let Some(seq) = seq else {
                        return StepResult::None;
                    };
                    if c.seq != seq {
                        return invalidate(
                            state,
                            bufs,
                            c,
                            HostSpanInvalidReason::SequenceMismatch,
                        );
                    }
                    (None, c)
                }
                ScratchState::PostA11y { base, collecting } => {
                    if let Some(seq) = seq
                        && seq != collecting.seq
                    {
                        return invalidate(
                            state,
                            bufs,
                            collecting,
                            HostSpanInvalidReason::SequenceMismatch,
                        );
                    }
                    (Some(base), collecting)
                }
                _ => return StepResult::None,
            };
            if at < c.last_ts {
                return invalidate(state, bufs, c, HostSpanInvalidReason::NonMonotonicTimestamp);
            }
            c.charge(at, bufs);
            match boundary {
                StageBoundary::Begin => {
                    if usize::from(c.stage_depth) >= MAX_STACK_DEPTH {
                        return invalidate(
                            state,
                            bufs,
                            c,
                            HostSpanInvalidReason::StageDepthOverflow,
                        );
                    }
                    bufs.stage_stack[usize::from(c.stage_depth)] = stage;
                    c.stage_depth += 1;
                    *state = match base {
                        Some(base) => ScratchState::PostA11y {
                            base,
                            collecting: c,
                        },
                        None => ScratchState::Collecting(c),
                    };
                }
                StageBoundary::End => {
                    if c.stage_depth == 0
                        || bufs.stage_stack[usize::from(c.stage_depth - 1)] != stage
                    {
                        return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedStage);
                    }
                    if c.span_depth > 0
                        && bufs.span_stack[usize::from(c.span_depth - 1)].stage_depth
                            >= c.stage_depth
                    {
                        return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
                    }
                    c.stage_depth -= 1;
                    if c.stage_depth == 0 {
                        if c.span_depth != 0 {
                            return invalidate(
                                state,
                                bufs,
                                c,
                                HostSpanInvalidReason::UnbalancedSpan,
                            );
                        }
                        let seq = c.seq;
                        let part = finalize_summary(c, bufs);
                        let summary = match base {
                            Some(base) => merge_summaries(base, part),
                            None => part,
                        };
                        *state = ScratchState::Closed { seq, summary };
                    } else {
                        *state = match base {
                            Some(base) => ScratchState::PostA11y {
                                base,
                                collecting: c,
                            },
                            None => ScratchState::Collecting(c),
                        };
                    }
                }
            }
            StepResult::None
        }
        ScratchEvent::Interrupted => {
            match *state {
                ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. } => {
                    bufs.clear_dirty(c.dirty_stages);
                    *state = ScratchState::Invalid {
                        seq: c.seq,
                        reason: HostSpanInvalidReason::Interrupted,
                    };
                }
                ScratchState::Closed { seq, .. } => {
                    *state = ScratchState::Invalid {
                        seq,
                        reason: HostSpanInvalidReason::Interrupted,
                    };
                }
                ScratchState::Idle | ScratchState::Invalid { .. } | ScratchState::Detached => {}
            }
            StepResult::None
        }
        ScratchEvent::SpanEnter { at, id } => {
            let (base, mut c) = match *state {
                ScratchState::Collecting(c) => (None, c),
                ScratchState::PostA11y { base, collecting } => (Some(base), collecting),
                _ => return StepResult::None,
            };
            if !bufs.table.contains(id) {
                return invalidate(state, bufs, c, HostSpanInvalidReason::UnknownSpan);
            }
            if usize::from(c.span_depth) >= MAX_SPAN_DEPTH {
                return invalidate(state, bufs, c, HostSpanInvalidReason::SpanDepthOverflow);
            }
            if at < c.last_ts {
                return invalidate(state, bufs, c, HostSpanInvalidReason::NonMonotonicTimestamp);
            }
            c.charge(at, bufs);
            let entry_id = c.next_entry_id;
            c.next_entry_id = c.next_entry_id.wrapping_add(1).max(1);
            bufs.span_stack[usize::from(c.span_depth)] = OpenSpan {
                id,
                stage_depth: c.stage_depth,
                entry_id,
            };
            let token = HostSpanToken {
                monitor_id: bufs.monitor_id,
                generation: c.generation,
                seq: c.seq,
                entry_id,
                depth: c.span_depth,
            };
            c.span_depth += 1;
            *state = match base {
                Some(base) => ScratchState::PostA11y {
                    base,
                    collecting: c,
                },
                None => ScratchState::Collecting(c),
            };
            StepResult::Entered(token)
        }
        ScratchEvent::SpanExit { at, token } => {
            let (base, mut c) = match *state {
                ScratchState::Collecting(c) => (None, c),
                ScratchState::PostA11y { base, collecting } => (Some(base), collecting),
                _ => return StepResult::None,
            };
            if token.monitor_id != bufs.monitor_id
                || token.generation != c.generation
                || token.seq != c.seq
            {
                return StepResult::None;
            }
            if c.span_depth == 0 || c.span_depth - 1 != token.depth {
                return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
            }
            let top = bufs.span_stack[usize::from(c.span_depth - 1)];
            if top.entry_id != token.entry_id || top.stage_depth != c.stage_depth {
                return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
            }
            if at < c.last_ts {
                return invalidate(state, bufs, c, HostSpanInvalidReason::NonMonotonicTimestamp);
            }
            c.charge(at, bufs);
            c.span_depth -= 1;
            *state = match base {
                Some(base) => ScratchState::PostA11y {
                    base,
                    collecting: c,
                },
                None => ScratchState::Collecting(c),
            };
            StepResult::None
        }
        ScratchEvent::NotePollPass => {
            match state {
                ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. } => {
                    c.poll_count = c.poll_count.saturating_add(1);
                }
                _ => {}
            }
            StepResult::None
        }
        ScratchEvent::SystemSample { name, dur } => {
            if !name.is_empty() {
                match state {
                    ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. } => {
                        let ns = dur.as_nanos().min(u128::from(u64::MAX)) as u64;
                        if ns > c.top_system_ns {
                            c.top_system = Some(name);
                            c.top_system_ns = ns;
                        }
                    }
                    _ => {}
                }
            }
            StepResult::None
        }
        ScratchEvent::Encoded { seq } => {
            // Leave state untouched on sequence mismatch so the rightful attempt's Encoded succeeds.
            let attr = match *state {
                ScratchState::Closed { seq: s, summary } if s == seq => {
                    *state = ScratchState::Idle;
                    HostAttribution::Available(summary)
                }
                ScratchState::Invalid { seq: s, reason } if s == seq => {
                    *state = ScratchState::Idle;
                    HostAttribution::Unavailable(reason)
                }
                ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. }
                    if c.seq == seq =>
                {
                    bufs.clear_dirty(c.dirty_stages);
                    *state = ScratchState::Idle;
                    HostAttribution::Unavailable(HostSpanInvalidReason::UnbalancedStage)
                }
                ScratchState::Closed { .. }
                | ScratchState::Invalid { .. }
                | ScratchState::Collecting(_)
                | ScratchState::PostA11y { .. } => {
                    HostAttribution::Unavailable(HostSpanInvalidReason::SequenceMismatch)
                }
                ScratchState::Idle | ScratchState::Detached => {
                    HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt)
                }
            };
            StepResult::Drained(attr)
        }
    }
}

pub(super) struct HostSpanScratch {
    state: ScratchState,
    pub(super) bufs: ScratchBuffers,
}

impl HostSpanScratch {
    pub(super) fn new(table: HostSpanTable) -> Self {
        Self {
            state: ScratchState::Idle,
            bufs: ScratchBuffers::new(table),
        }
    }

    #[inline]
    pub(super) fn step(&mut self, event: ScratchEvent) -> StepResult {
        step(&mut self.state, event, &mut self.bufs)
    }

    #[inline]
    pub(super) fn is_collecting(&self) -> bool {
        matches!(
            self.state,
            ScratchState::Collecting(_) | ScratchState::PostA11y { .. }
        )
    }

    #[inline]
    pub(super) fn is_token_active(&self, token: &HostSpanToken) -> bool {
        self.bufs.monitor_id == token.monitor_id
            && matches!(
                self.state,
                ScratchState::Collecting(c) | ScratchState::PostA11y { collecting: c, .. }
                    if c.generation == token.generation && c.seq == token.seq
            )
    }
}
