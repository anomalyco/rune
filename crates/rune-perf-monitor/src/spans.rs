//! Zero-allocation fixed-slot host sub-span accumulator and explicit attempt state machine.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameGate, FrameStage, FrameStageEvent, StageBoundary};

use crate::stages::{KNOWN_STAGES, MAX_STACK_DEPTH, stage_index};

/// Maximum number of host-registered sub-span descriptors per [`HostSpanTable`].
pub const MAX_HOST_SPANS: usize = 16;
/// Maximum nesting depth of simultaneous open host sub-spans within a single frame attempt.
pub const MAX_SPAN_DEPTH: usize = 16;
/// Maximum number of top non-zero `(stage, span)` entries retained per exported frame.
pub const EXPORT_TOP_SPANS: usize = 8;

const STAGE_ACCUM_SLOTS: usize = KNOWN_STAGES + 1;
const OTHER_STAGE_SLOT: usize = KNOWN_STAGES;

/// Rounds nanoseconds to microseconds, saturating at `u32::MAX` (~71.5 minutes).
#[inline]
pub(crate) fn nanos_to_us_round(ns: u128) -> u32 {
    (ns.saturating_add(500) / 1_000).min(u128::from(u32::MAX)) as u32
}

/// Rounds nanoseconds to microseconds, saturating at `u64::MAX`.
#[inline]
pub(crate) fn nanos_to_us_round_u64(ns: u128) -> u64 {
    (ns.saturating_add(500) / 1_000).min(u128::from(u64::MAX)) as u64
}

#[inline]
fn stage_slot_index(stage: FrameStage) -> usize {
    stage_index(stage).unwrap_or(OTHER_STAGE_SLOT)
}

/// Compact identifier for a host sub-span slot registered in a [`HostSpanTable`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct HostSpanId(u8);

impl HostSpanId {
    /// Returns `Some(HostSpanId)` when `index < MAX_HOST_SPANS`.
    #[inline]
    pub const fn new(index: u8) -> Option<Self> {
        if (index as usize) < MAX_HOST_SPANS { Some(Self(index)) } else { None }
    }

    /// Zero-based slot index (`0..MAX_HOST_SPANS`).
    #[inline]
    pub const fn index(self) -> usize { self.0 as usize }

    /// Raw `u8` slot index (`0..MAX_HOST_SPANS`).
    #[inline]
    pub const fn raw(self) -> u8 { self.0 }
}

/// Validation error returned by [`HostSpanTable::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSpanError {
    EmptyTable,
    TooManySpans { count: usize, max: usize },
    EmptyName { index: usize },
    DuplicateName { first: usize, duplicate: usize },
}

impl fmt::Display for HostSpanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTable => f.write_str("host span table must contain at least one name"),
            Self::TooManySpans { count, max } => {
                write!(f, "host span table has {count} entries, exceeding max {max}")
            }
            Self::EmptyName { index } => write!(f, "host span name at index {index} is empty"),
            Self::DuplicateName { first, duplicate } => {
                write!(f, "duplicate host span name at indices {first} and {duplicate}")
            }
        }
    }
}

impl std::error::Error for HostSpanError {}

/// Immutable descriptor table of compile-time allowlisted host sub-span names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSpanTable {
    names: &'static [&'static str],
}

impl HostSpanTable {
    /// Returns an empty table with zero registered host sub-spans.
    pub const fn empty() -> Self { Self { names: &[] } }

    /// Validates and constructs an immutable table from static, unique, non-empty names
    /// (`1..=MAX_HOST_SPANS`).
    pub fn new(names: &'static [&'static str]) -> Result<Self, HostSpanError> {
        if names.is_empty() {
            return Err(HostSpanError::EmptyTable);
        }
        if names.len() > MAX_HOST_SPANS {
            return Err(HostSpanError::TooManySpans { count: names.len(), max: MAX_HOST_SPANS });
        }
        for (i, &name) in names.iter().enumerate() {
            if name.is_empty() {
                return Err(HostSpanError::EmptyName { index: i });
            }
            for (j, &earlier) in names[..i].iter().enumerate() {
                if earlier == name {
                    return Err(HostSpanError::DuplicateName { first: j, duplicate: i });
                }
            }
        }
        Ok(Self { names })
    }

    #[inline]
    pub const fn names(&self) -> &'static [&'static str] { self.names }
    #[inline]
    pub const fn len(&self) -> usize { self.names.len() }
    #[inline]
    pub const fn is_empty(&self) -> bool { self.names.is_empty() }
    #[inline]
    pub fn name(&self, id: HostSpanId) -> Option<&'static str> { self.names.get(id.index()).copied() }
    #[inline]
    pub fn name_by_index(&self, idx: usize) -> Option<&'static str> { self.names.get(idx).copied() }
    #[inline]
    pub const fn contains(&self, id: HostSpanId) -> bool { id.index() < self.names.len() }
}

/// Reason host sub-span attribution could not be produced for a frame attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostSpanInvalidReason {
    NoAttempt,
    Interrupted,
    SequenceMismatch,
    NonMonotonicTimestamp,
    SpanDepthOverflow,
    StageDepthOverflow,
    UnknownSpan,
    UnbalancedSpan,
    UnbalancedStage,
}

/// One finalized non-zero exclusive `(stage, host_span)` duration entry rounded to microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSpanEntry {
    pub stage_idx: u8,
    pub span_id: u8,
    pub us: u32,
}

/// Compact finalized host sub-span summary for one completed frame attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSpanSummary {
    pub entries: [HostSpanEntry; EXPORT_TOP_SPANS],
    pub len: u8,
    /// Sum of non-zero rounded host-span entries beyond [`EXPORT_TOP_SPANS`], in microseconds.
    pub omitted_us: u32,
    /// Total exclusive microseconds attributed to host spans per known Rune [`FrameStage`].
    pub stage_attributed_us: [u32; KNOWN_STAGES],
    /// Number of `poll()` follow-up passes noted inside the attempt (saturating).
    pub poll_count: u16,
    /// Slowest individual system sample recorded during the attempt, if any.
    pub top_system: Option<&'static str>,
    /// Rounded duration of [`Self::top_system`] in microseconds.
    pub top_system_us: u32,
}

impl HostSpanSummary {
    #[inline]
    pub fn entries(&self) -> &[HostSpanEntry] {
        &self.entries[..usize::from(self.len).min(EXPORT_TOP_SPANS)]
    }

    #[inline]
    pub fn runtime_attributed_us(&self) -> u32 {
        stage_index(FrameStage::Runtime).map_or(0, |idx| self.stage_attributed_us[idx])
    }

    #[inline]
    pub fn total_measured_us(&self) -> u64 {
        let mut sum = u64::from(self.omitted_us);
        for entry in self.entries() {
            sum = sum.saturating_add(u64::from(entry.us));
        }
        sum
    }
}

/// Host sub-span attribution result drained once when an `Encoded` frame arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAttribution {
    Available(HostSpanSummary),
    Unavailable(HostSpanInvalidReason),
}

/// Opaque token identifying one open host sub-span entry in a specific attempt generation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostSpanToken {
    generation: u64,
    seq: u64,
    depth: u8,
}

#[derive(Clone, Copy, Debug)]
struct OpenSpan {
    id: HostSpanId,
    /// Stage depth where this span opened; charging pauses while any nested Rune stage runs.
    stage_depth: usize,
}

#[derive(Clone, Copy, Debug)]
struct Collecting {
    generation: u64,
    seq: u64,
    stage_depth: usize,
    last_ts: Instant,
    span_depth: usize,
    dirty_stages: u32,
    poll_count: u16,
    top_system: Option<&'static str>,
    top_system_us: u32,
}

impl Collecting {
    #[inline]
    fn charge(&mut self, at: Instant, bufs: &mut ScratchBuffers) {
        if at <= self.last_ts {
            return;
        }
        let delta_ns = at.saturating_duration_since(self.last_ts).as_nanos();
        self.last_ts = at;
        if delta_ns == 0 || self.span_depth == 0 || self.stage_depth == 0 {
            return;
        }
        let top_span = bufs.span_stack[self.span_depth - 1];
        if top_span.stage_depth != self.stage_depth {
            return;
        }
        let stage_slot = stage_slot_index(bufs.stage_stack[self.stage_depth - 1]);
        let span_idx = top_span.id.index();
        bufs.accum_ns[stage_slot][span_idx] =
            bufs.accum_ns[stage_slot][span_idx].saturating_add(delta_ns);
        self.dirty_stages |= 1u32 << stage_slot;
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum ScratchState {
    #[default]
    Idle,
    Collecting(Collecting),
    Closed { seq: u64, summary: HostSpanSummary },
    Invalid { seq: u64, reason: HostSpanInvalidReason },
}

#[derive(Clone, Copy, Debug)]
enum ScratchEvent {
    Reset,
    SetTable(HostSpanTable),
    Stage { at: Instant, stage: FrameStage, boundary: StageBoundary, seq: Option<u64> },
    Interrupted,
    SpanEnter { at: Instant, id: HostSpanId },
    SpanExit { at: Instant, token: HostSpanToken },
    NotePollPass,
    SystemSample { name: &'static str, dur: Duration },
    Encoded { seq: u64 },
}

#[derive(Clone, Copy, Debug)]
enum StepResult {
    None,
    Entered(HostSpanToken),
    Drained(HostAttribution),
}

struct ScratchBuffers {
    next_generation: u64,
    table: HostSpanTable,
    stage_stack: [FrameStage; MAX_STACK_DEPTH],
    span_stack: [OpenSpan; MAX_SPAN_DEPTH],
    accum_ns: Box<[[u128; MAX_HOST_SPANS]; STAGE_ACCUM_SLOTS]>,
}

impl ScratchBuffers {
    fn new(table: HostSpanTable) -> Self {
        Self {
            next_generation: 0,
            table,
            stage_stack: [FrameStage::Redraw; MAX_STACK_DEPTH],
            span_stack: [OpenSpan { id: HostSpanId(0), stage_depth: 0 }; MAX_SPAN_DEPTH],
            accum_ns: Box::new([[0u128; MAX_HOST_SPANS]; STAGE_ACCUM_SLOTS]),
        }
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    fn clear_dirty(&mut self, mut dirty_stages: u32) {
        while dirty_stages != 0 {
            let slot = dirty_stages.trailing_zeros() as usize;
            dirty_stages &= dirty_stages - 1;
            if slot < STAGE_ACCUM_SLOTS {
                self.accum_ns[slot] = [0u128; MAX_HOST_SPANS];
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
            || (cand.us == prev.us && (cand.stage_idx, cand.span_id) < (prev.stage_idx, prev.span_id));
        if better { pos -= 1; } else { break; }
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
    let span_count = bufs.table.len();
    let mut dirty = c.dirty_stages;

    while dirty != 0 {
        let slot = dirty.trailing_zeros() as usize;
        dirty &= dirty - 1;
        if slot >= STAGE_ACCUM_SLOTS {
            continue;
        }
        let mut stage_sum_ns = 0u128;
        for (span_idx, ns_slot) in bufs.accum_ns[slot].iter_mut().enumerate().take(span_count) {
            let ns = std::mem::take(ns_slot);
            if ns == 0 {
                continue;
            }
            stage_sum_ns = stage_sum_ns.saturating_add(ns);
            let us = nanos_to_us_round(ns);
            if us > 0 {
                let entry = HostSpanEntry { stage_idx: slot as u8, span_id: span_idx as u8, us };
                insert_top_entry(&mut entries, &mut len, &mut omitted_us, entry);
            }
        }
        if slot < KNOWN_STAGES && stage_sum_ns > 0 {
            stage_attributed_us[slot] = nanos_to_us_round(stage_sum_ns);
        }
    }

    HostSpanSummary {
        entries,
        len: len as u8,
        omitted_us,
        stage_attributed_us,
        poll_count: c.poll_count,
        top_system: c.top_system,
        top_system_us: c.top_system_us,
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

/// Single explicit transition function for per-attempt host sub-span attribution.
fn step(state: &mut ScratchState, event: ScratchEvent, bufs: &mut ScratchBuffers) -> StepResult {
    match event {
        ScratchEvent::Reset | ScratchEvent::SetTable(_) => {
            if let ScratchState::Collecting(c) = *state {
                bufs.clear_dirty(c.dirty_stages);
            }
            if let ScratchEvent::SetTable(table) = event {
                bufs.table = table;
            }
            let _ = bufs.alloc_generation();
            *state = ScratchState::Idle;
            StepResult::None
        }
        ScratchEvent::Stage { at, stage, boundary, seq } => {
            let Some(seq) = seq else { return StepResult::None };
            if stage == FrameStage::Redraw && boundary == StageBoundary::Begin {
                if let ScratchState::Collecting(c) = *state {
                    bufs.clear_dirty(c.dirty_stages);
                }
                bufs.stage_stack[0] = FrameStage::Redraw;
                *state = ScratchState::Collecting(Collecting {
                    generation: bufs.alloc_generation(),
                    seq,
                    stage_depth: 1,
                    last_ts: at,
                    span_depth: 0,
                    dirty_stages: 0,
                    poll_count: 0,
                    top_system: None,
                    top_system_us: 0,
                });
                return StepResult::None;
            }
            let ScratchState::Collecting(mut c) = *state else { return StepResult::None };
            if c.seq != seq {
                return invalidate(state, bufs, c, HostSpanInvalidReason::SequenceMismatch);
            }
            if at < c.last_ts {
                return invalidate(state, bufs, c, HostSpanInvalidReason::NonMonotonicTimestamp);
            }
            c.charge(at, bufs);
            match boundary {
                StageBoundary::Begin => {
                    if c.stage_depth >= MAX_STACK_DEPTH {
                        return invalidate(state, bufs, c, HostSpanInvalidReason::StageDepthOverflow);
                    }
                    bufs.stage_stack[c.stage_depth] = stage;
                    c.stage_depth += 1;
                    *state = ScratchState::Collecting(c);
                }
                StageBoundary::End => {
                    if c.stage_depth == 0 || bufs.stage_stack[c.stage_depth - 1] != stage {
                        return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedStage);
                    }
                    if c.span_depth > 0 && bufs.span_stack[c.span_depth - 1].stage_depth >= c.stage_depth {
                        return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
                    }
                    c.stage_depth -= 1;
                    if c.stage_depth == 0 {
                        if c.span_depth != 0 {
                            return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
                        }
                        let seq = c.seq;
                        let summary = finalize_summary(c, bufs);
                        *state = ScratchState::Closed { seq, summary };
                    } else {
                        *state = ScratchState::Collecting(c);
                    }
                }
            }
            StepResult::None
        }
        ScratchEvent::Interrupted => {
            match *state {
                ScratchState::Collecting(c) => {
                    bufs.clear_dirty(c.dirty_stages);
                    *state = ScratchState::Invalid { seq: c.seq, reason: HostSpanInvalidReason::Interrupted };
                }
                ScratchState::Closed { seq, .. } => {
                    *state = ScratchState::Invalid { seq, reason: HostSpanInvalidReason::Interrupted };
                }
                ScratchState::Idle | ScratchState::Invalid { .. } => {}
            }
            StepResult::None
        }
        ScratchEvent::SpanEnter { at, id } => {
            let ScratchState::Collecting(mut c) = *state else { return StepResult::None };
            if !bufs.table.contains(id) {
                return invalidate(state, bufs, c, HostSpanInvalidReason::UnknownSpan);
            }
            if c.span_depth >= MAX_SPAN_DEPTH {
                return invalidate(state, bufs, c, HostSpanInvalidReason::SpanDepthOverflow);
            }
            c.charge(at, bufs);
            bufs.span_stack[c.span_depth] = OpenSpan { id, stage_depth: c.stage_depth };
            let token = HostSpanToken { generation: c.generation, seq: c.seq, depth: c.span_depth as u8 };
            c.span_depth += 1;
            *state = ScratchState::Collecting(c);
            StepResult::Entered(token)
        }
        ScratchEvent::SpanExit { at, token } => {
            let ScratchState::Collecting(mut c) = *state else { return StepResult::None };
            if token.generation != c.generation || token.seq != c.seq {
                return StepResult::None;
            }
            if c.span_depth == 0 || c.span_depth - 1 != usize::from(token.depth) {
                return invalidate(state, bufs, c, HostSpanInvalidReason::UnbalancedSpan);
            }
            c.charge(at, bufs);
            c.span_depth -= 1;
            *state = ScratchState::Collecting(c);
            StepResult::None
        }
        ScratchEvent::NotePollPass => {
            if let ScratchState::Collecting(c) = state {
                c.poll_count = c.poll_count.saturating_add(1);
            }
            StepResult::None
        }
        ScratchEvent::SystemSample { name, dur } => {
            if let ScratchState::Collecting(c) = state {
                let us = nanos_to_us_round(dur.as_nanos());
                if us > c.top_system_us {
                    c.top_system = Some(name);
                    c.top_system_us = us;
                }
            }
            StepResult::None
        }
        ScratchEvent::Encoded { seq } => {
            let attr = match std::mem::take(state) {
                ScratchState::Closed { seq: s, summary } if s == seq => HostAttribution::Available(summary),
                ScratchState::Closed { .. } => HostAttribution::Unavailable(HostSpanInvalidReason::SequenceMismatch),
                ScratchState::Invalid { seq: s, reason } if s == seq => HostAttribution::Unavailable(reason),
                ScratchState::Invalid { .. } => HostAttribution::Unavailable(HostSpanInvalidReason::SequenceMismatch),
                ScratchState::Collecting(c) => {
                    bufs.clear_dirty(c.dirty_stages);
                    let r = if c.seq == seq {
                        HostSpanInvalidReason::UnbalancedStage
                    } else {
                        HostSpanInvalidReason::SequenceMismatch
                    };
                    HostAttribution::Unavailable(r)
                }
                ScratchState::Idle => HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt),
            };
            StepResult::Drained(attr)
        }
    }
}

struct HostSpanScratch {
    state: ScratchState,
    bufs: ScratchBuffers,
}

impl HostSpanScratch {
    fn new(table: HostSpanTable) -> Self {
        Self { state: ScratchState::Idle, bufs: ScratchBuffers::new(table) }
    }

    #[inline]
    fn step(&mut self, event: ScratchEvent) -> StepResult {
        step(&mut self.state, event, &mut self.bufs)
    }

    #[inline]
    fn is_collecting(&self) -> bool {
        matches!(self.state, ScratchState::Collecting(_))
    }

    #[inline]
    fn is_token_active(&self, token: HostSpanToken) -> bool {
        matches!(
            self.state,
            ScratchState::Collecting(c) if c.generation == token.generation && c.seq == token.seq
        )
    }
}

/// Cloneable single-thread window-bound handle for recording host sub-spans inside a frame.
///
/// Never holds a `RefCell` borrow across user closures, so re-entrant
/// [`crate::WindowMonitor::observe`] calls inside [`Self::record_host_span`] succeed without
/// contention. Performs zero clock reads whenever the window's [`FrameGate`] is disabled.
#[derive(Clone)]
pub struct HostSpanHandle {
    gate: FrameGate,
    scratch: Rc<RefCell<HostSpanScratch>>,
}

impl fmt::Debug for HostSpanHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostSpanHandle")
            .field("enabled", &self.gate.enabled())
            .finish_non_exhaustive()
    }
}

struct SpanGuard<'a, C: Fn() -> Instant> {
    handle: &'a HostSpanHandle,
    token: HostSpanToken,
    clock: C,
}

impl<C: Fn() -> Instant> Drop for SpanGuard<'_, C> {
    fn drop(&mut self) {
        if !self.handle.gate.enabled() {
            return;
        }
        let active = self.handle.scratch.try_borrow().is_ok_and(|s| s.is_token_active(self.token));
        if !active {
            return;
        }
        self.handle.exit_span_unchecked(self.token, (self.clock)());
    }
}

impl HostSpanHandle {
    pub(crate) fn new(gate: FrameGate, table: HostSpanTable) -> Self {
        Self { gate, scratch: Rc::new(RefCell::new(HostSpanScratch::new(table))) }
    }

    /// Returns whether the bound window's [`FrameGate`] is currently enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool { self.gate.enabled() }

    /// Measures `f()` under host sub-span `id`, popping cleanly on unwind without holding any
    /// borrow across `f()`. Performs zero clock reads when disabled or outside a redraw attempt.
    #[inline]
    pub fn record_host_span<R>(&self, id: HostSpanId, f: impl FnOnce() -> R) -> R {
        self.record_host_span_inner(id, rune::time::now, f)
    }

    /// Deterministic-clock variant of [`Self::record_host_span`] using caller-supplied instants.
    pub fn record_host_span_at<R>(
        &self,
        id: HostSpanId,
        start: Instant,
        end: Instant,
        f: impl FnOnce() -> R,
    ) -> R {
        if !self.gate.enabled() {
            return f();
        }
        let token = self.enter_span_at(id, start);
        let _guard = token.map(|tok| SpanGuard { handle: self, token: tok, clock: move || end });
        f()
    }

    /// Low-level deterministic span entry. Returns `Some(token)` when active and accepted.
    pub fn enter_span_at(&self, id: HostSpanId, at: Instant) -> Option<HostSpanToken> {
        if !self.gate.enabled() {
            return None;
        }
        let Ok(mut scratch) = self.scratch.try_borrow_mut() else { return None };
        match scratch.step(ScratchEvent::SpanEnter { at, id }) {
            StepResult::Entered(token) => Some(token),
            _ => None,
        }
    }

    /// Low-level deterministic span exit paired with a token from [`Self::enter_span_at`].
    pub fn exit_span_at(&self, token: HostSpanToken, at: Instant) {
        if self.gate.enabled() {
            self.exit_span_unchecked(token, at);
        }
    }

    /// Increments the active attempt's saturating `poll()` pass counter. No-op when disabled.
    #[inline]
    pub fn note_poll_pass(&self) {
        if self.gate.enabled() && let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::NotePollPass);
        }
    }

    /// Records an allowlisted static system timing sample, keeping strictly the slowest entry.
    #[inline]
    pub fn record_system_sample(&self, name: &'static str, dur: Duration) {
        if self.gate.enabled() && let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::SystemSample { name, dur });
        }
    }

    #[cfg(test)]
    pub(crate) fn record_host_span_with_clock<R, C: Fn() -> Instant>(
        &self,
        id: HostSpanId,
        clock: C,
        f: impl FnOnce() -> R,
    ) -> R {
        self.record_host_span_inner(id, clock, f)
    }

    #[inline]
    fn record_host_span_inner<R, C: Fn() -> Instant>(
        &self,
        id: HostSpanId,
        clock: C,
        f: impl FnOnce() -> R,
    ) -> R {
        if !self.gate.enabled() {
            return f();
        }
        if !self.scratch.try_borrow().is_ok_and(|s| s.is_collecting()) {
            return f();
        }
        let token = self.enter_span_at(id, clock());
        let _guard = token.map(|tok| SpanGuard { handle: self, token: tok, clock });
        f()
    }

    fn exit_span_unchecked(&self, token: HostSpanToken, at: Instant) {
        if let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::SpanExit { at, token });
        }
    }

    pub(crate) fn reset(&self) {
        if let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::Reset);
        }
    }

    pub(crate) fn table(&self) -> HostSpanTable {
        self.scratch.try_borrow().map_or_else(|_| HostSpanTable::empty(), |s| s.bufs.table)
    }

    pub(crate) fn set_table(&self, table: HostSpanTable) -> bool {
        if let Ok(mut s) = self.scratch.try_borrow_mut() {
            if s.bufs.table == table {
                return false;
            }
            let _ = s.step(ScratchEvent::SetTable(table));
            return true;
        }
        false
    }

    pub(crate) fn on_stage(&self, event: &FrameStageEvent) {
        self.on_stage_parts(event.at(), event.stage(), event.boundary(), event.seq());
    }

    pub(crate) fn on_stage_parts(
        &self,
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    ) {
        if let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::Stage { at, stage, boundary, seq });
        }
    }

    pub(crate) fn on_interrupted(&self) {
        if let Ok(mut s) = self.scratch.try_borrow_mut() {
            let _ = s.step(ScratchEvent::Interrupted);
        }
    }

    pub(crate) fn take_for_encoded(&self, seq: u64) -> HostAttribution {
        let Ok(mut s) = self.scratch.try_borrow_mut() else {
            return HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt);
        };
        match s.step(ScratchEvent::Encoded { seq }) {
            StepResult::Drained(attr) => attr,
            _ => HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt),
        }
    }
}