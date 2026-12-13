//! Zero-allocation fixed-slot host sub-span accumulator and explicit attempt state machine.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameGate, FrameStage, FrameStageEvent, StageBoundary};

use crate::stages::{KNOWN_STAGES, stage_index};

mod machine;
mod merge;

use machine::{HostSpanScratch, ScratchEvent, StepResult};
pub(crate) use merge::merge_summaries;

/// Maximum number of host-registered sub-span descriptors per [`HostSpanTable`].
pub const MAX_HOST_SPANS: usize = 16;
/// Maximum nesting depth of simultaneous open host sub-spans within a single frame attempt.
pub const MAX_SPAN_DEPTH: usize = 16;
/// Maximum number of top non-zero `(stage, span)` entries retained per exported frame.
pub const EXPORT_TOP_SPANS: usize = 8;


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
#[non_exhaustive]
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

/// Immutable descriptor table of trusted, caller-supplied static host sub-span identifiers.
///
/// Names are exported verbatim in capture JSON; callers must supply compile-time constant
/// identifiers and never pass leaked runtime strings or user data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSpanTable {
    names: &'static [&'static str],
}

impl HostSpanTable {
    /// Returns an empty table with zero registered host sub-spans.
    pub const fn empty() -> Self { Self { names: &[] } }

    /// Validates and constructs an immutable table from trusted static, unique, non-empty names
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
#[non_exhaustive]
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
    /// Exact saturating sum of exclusive host-span nanoseconds inside [`FrameStage::Runtime`],
    /// computed before top-8 truncation or microsecond rounding.
    pub runtime_attributed_ns: u64,
    /// Total exclusive nanoseconds attributed to host spans in non-pacing stages (including `"other"`).
    pub(crate) non_pacing_attributed_ns: u64,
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

    #[inline]
    pub(crate) fn non_pacing_measured_us(&self) -> u64 {
        nanos_to_us_round_u64(u128::from(self.non_pacing_attributed_ns))
    }
}

/// Host sub-span attribution result drained once when a matching `Encoded` frame arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAttribution {
    Available(HostSpanSummary),
    Unavailable(HostSpanInvalidReason),
}

/// Non-copyable opaque token identifying one open host sub-span entry on a specific window monitor.
#[derive(Debug, Eq, PartialEq)]
pub struct HostSpanToken {
    pub(super) monitor_id: u64,
    pub(super) generation: u64,
    pub(super) seq: u64,
    pub(super) entry_id: u32,
    pub(super) depth: u8,
}

#[cfg(test)]
impl HostSpanToken {
    pub(crate) fn duplicate_for_test(&self) -> Self {
        Self {
            monitor_id: self.monitor_id,
            generation: self.generation,
            seq: self.seq,
            entry_id: self.entry_id,
            depth: self.depth,
        }
    }
}

/// Cloneable, thread-safe window-bound handle for recording host sub-spans inside a frame.
///
/// Never holds its internal mutex across user closures, so re-entrant
/// [`crate::WindowMonitor::observe`] calls inside [`Self::record_host_span`] succeed without
/// contention. Performs zero clock reads when the window's [`FrameGate`] is disabled, outside an
/// active redraw attempt, or after its owning [`crate::WindowMonitor`] has been dropped.
#[derive(Clone)]
pub struct HostSpanHandle {
    gate: FrameGate,
    scratch: Arc<Mutex<HostSpanScratch>>,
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
    token: Option<HostSpanToken>,
    clock: C,
}

impl<C: Fn() -> Instant> Drop for SpanGuard<'_, C> {
    fn drop(&mut self) {
        let Some(token) = self.token.take() else { return };
        if !self.handle.gate.enabled() {
            return;
        }
        let active = self.handle.try_lock().is_some_and(|s| s.is_token_active(&token));
        if !active {
            return;
        }
        self.handle.exit_span_unchecked(token, (self.clock)());
    }
}

impl HostSpanHandle {
    pub(crate) fn new(gate: FrameGate, table: HostSpanTable) -> Self {
        Self { gate, scratch: Arc::new(Mutex::new(HostSpanScratch::new(table))) }
    }

    #[inline]
    fn try_lock(&self) -> Option<MutexGuard<'_, HostSpanScratch>> {
        match self.scratch.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// Returns whether the bound window's [`FrameGate`] is currently enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool { self.gate.enabled() }

    /// Measures `f()` under host sub-span `id`, popping cleanly on unwind without holding any lock
    /// across `f()`. Performs zero clock reads when disabled, outside a redraw attempt, or detached.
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
        let _guard = token.map(|tok| SpanGuard { handle: self, token: Some(tok), clock: move || end });
        f()
    }

    /// Low-level deterministic span entry. Returns `Some(token)` when active and accepted.
    pub fn enter_span_at(&self, id: HostSpanId, at: Instant) -> Option<HostSpanToken> {
        if !self.gate.enabled() {
            return None;
        }
        let mut s = self.try_lock()?;
        match s.step(ScratchEvent::SpanEnter { at, id }) {
            StepResult::Entered(token) => Some(token),
            _ => None,
        }
    }

    /// Low-level deterministic span exit consuming a token from [`Self::enter_span_at`].
    pub fn exit_span_at(&self, token: HostSpanToken, at: Instant) {
        if self.gate.enabled() {
            self.exit_span_unchecked(token, at);
        }
    }

    /// Increments the active attempt's saturating `poll()` pass counter. No-op when disabled.
    #[inline]
    pub fn note_poll_pass(&self) {
        if self.gate.enabled() && let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::NotePollPass);
        }
    }

    /// Records a trusted, caller-supplied static system identifier timing sample, keeping strictly
    /// the slowest raw-nanosecond entry (ignores empty names).
    ///
    /// `name` is exported verbatim in capture JSON; pass compile-time constant identifiers only,
    /// never leaked runtime strings or user data.
    #[inline]
    pub fn record_system_sample(&self, name: &'static str, dur: Duration) {
        if !name.is_empty() && self.gate.enabled() && let Some(mut s) = self.try_lock() {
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

    #[cfg(test)]
    pub(crate) fn is_accum_allocated(&self) -> bool {
        self.try_lock().is_some_and(|s| s.bufs.accum_ns.is_some())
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
        if !self.try_lock().is_some_and(|s| s.is_collecting()) {
            return f();
        }
        let token = self.enter_span_at(id, clock());
        let _guard = token.map(|tok| SpanGuard { handle: self, token: Some(tok), clock });
        f()
    }

    fn exit_span_unchecked(&self, token: HostSpanToken, at: Instant) {
        if let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::SpanExit { at, token });
        }
    }

    pub(crate) fn reset(&self) {
        if let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::Reset);
        }
    }

    pub(crate) fn release_scratch(&self) {
        if let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::ReleaseScratch);
        }
    }

    pub(crate) fn detach(&self) {
        if let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::Detach);
        }
    }

    pub(crate) fn table(&self) -> HostSpanTable {
        self.try_lock().map_or_else(HostSpanTable::empty, |s| s.bufs.table)
    }

    pub(crate) fn set_table(&self, table: HostSpanTable) -> bool {
        if let Some(mut s) = self.try_lock() {
            if s.bufs.table == table {
                return false;
            }
            let _ = s.step(ScratchEvent::SetTable(table));
            return true;
        }
        false
    }

    pub(crate) fn on_stage(&self, event: &FrameStageEvent) -> Option<(Option<u64>, HostSpanSummary)> {
        self.on_stage_parts(event.at(), event.stage(), event.boundary(), event.seq())
    }

    pub(crate) fn on_stage_parts(
        &self,
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    ) -> Option<(Option<u64>, HostSpanSummary)> {
        let mut s = self.try_lock()?;
        match s.step(ScratchEvent::Stage {
            at,
            stage,
            boundary,
            seq,
        }) {
            StepResult::PostA11yClosed { seq, summary } => Some((seq, summary)),
            _ => None,
        }
    }

    pub(crate) fn on_interrupted(&self) {
        if let Some(mut s) = self.try_lock() {
            let _ = s.step(ScratchEvent::Interrupted);
        }
    }

    pub(crate) fn take_for_encoded(&self, seq: u64) -> HostAttribution {
        let Some(mut s) = self.try_lock() else {
            return HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt);
        };
        match s.step(ScratchEvent::Encoded { seq }) {
            StepResult::Drained(attr) => attr,
            _ => HostAttribution::Unavailable(HostSpanInvalidReason::NoAttempt),
        }
    }
}
