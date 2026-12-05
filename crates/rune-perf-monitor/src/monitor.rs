//! Per-window live performance monitor and borrowed read-only snapshot.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;
use rune::{
    FrameCacheCounts, FrameEncoded, FrameGate, FrameObservation, FrameOutcome, FrameStage,
    SurfaceCounts,
};
use rune_perf::live::{
    BinRange, BudgetVerdict, CacheCounts, LATENCY_WINDOW, LatencyHistogram, Quantile,
};

use crate::activity::{Activity, ActivityTracker};
use crate::config::{ConfigError, MonitorConfig};
use crate::export::{CaptureExport, ExportMeta, build_export};
use crate::export_ring::{AttemptRecord, ExportRing, ExportRingState, RingEvent};
use crate::process::ProcessHistory;
use crate::spans::{HostAttribution, HostSpanHandle, HostSpanTable};
use crate::stages::{ALL_STAGES, AttemptReducer, KNOWN_STAGES, StageTimes};

const PLOT_CAPACITY: usize = 180;
const BREACH_CAPACITY: usize = 16;

/// Number of fixed app-defined cache slots available via [`WindowMonitor::record_cache`].
pub const APP_CACHE_SLOTS: usize = 8;

/// Capture mode of a [`WindowMonitor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Live,
    ArmedTrigger,
    Frozen,
}

/// Explicit capture control commands for [`WindowMonitor::control`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Arm,
    Freeze,
    Resume,
    Clear,
}

/// Sample-count readiness for budget evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Warming { seen: u16, needed: u16 },
    Ready,
}

/// Rolling render cache hit/miss totals across the 1,000-frame stats window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheSummary {
    pub memo: CacheCounts,
    pub paint: CacheCounts,
}

/// One recorded `Drawn` frame sample retained in plot/breach/peak storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSample {
    pub seq: u64,
    pub at: Instant,
    pub work: Option<Duration>,
    pub stages: Option<StageTimes>,
    pub input_to_frame: Option<Duration>,
    pub ui_alloc: Option<ThreadTraffic>,
    pub cache: Option<FrameCacheCounts>,
    pub rolling_p995: Option<BinRange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Visibility {
    Hidden,
    Visible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureState {
    Live,
    ArmedTrigger,
    Frozen { frozen_at: Instant },
}

impl CaptureState {
    fn public(self) -> Capture {
        match self {
            Self::Live => Capture::Live,
            Self::ArmedTrigger => Capture::ArmedTrigger,
            Self::Frozen { .. } => Capture::Frozen,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct HeldPeak {
    sample: FrameSample,
    expires_at: Instant,
}

/// Heap-allocated fixed-capacity ring buffer with zero steady-state allocations and no large
/// stack temporary on construction.
struct Ring<T> {
    items: Box<[Option<T>]>,
    head: usize,
    len: usize,
}

impl<T: Copy> Ring<T> {
    fn new(capacity: usize) -> Self {
        Self { items: vec![None; capacity].into_boxed_slice(), head: 0, len: 0 }
    }

    fn push(&mut self, value: T) {
        let cap = self.items.len();
        if self.len == cap {
            self.items[self.head] = Some(value);
            self.head = (self.head + 1) % cap;
        } else {
            let idx = (self.head + self.len) % cap;
            self.items[idx] = Some(value);
            self.len += 1;
        }
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn iter(&self) -> RingIter<'_, T> {
        RingIter { ring: self, offset: 0 }
    }
}

struct RingIter<'a, T> {
    ring: &'a Ring<T>,
    offset: usize,
}

impl<'a, T> Iterator for RingIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        let cap = self.ring.items.len();
        while self.offset < self.ring.len {
            let idx = (self.ring.head + self.offset) % cap;
            self.offset += 1;
            if let Some(item) = self.ring.items[idx].as_ref() {
                return Some(item);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct StatsWindowSlot {
    stages: Option<StageTimes>,
    cache: Option<FrameCacheCounts>,
    input_to_frame: Option<Duration>,
    ui_alloc_bytes: Option<u64>,
    breached: bool,
}

/// Rolling 1,000-frame stage-attribution and cache-count window locked in step with
/// [`LatencyHistogram`]. Allocated directly on the heap via `Vec::into_boxed_slice`.
struct StatsWindow {
    slots: Box<[StatsWindowSlot]>,
    head: usize,
    len: usize,
    eligible_count: usize,
    sum_known_ns: [u128; KNOWN_STAGES],
    sum_other_ns: u128,
    breach_known_ns: [u128; KNOWN_STAGES],
    cache_summary: FrameCacheSummary,
    alloc_sum_bytes: u128,
    alloc_count: usize,
}

impl StatsWindow {
    fn new() -> Self {
        Self {
            slots: vec![StatsWindowSlot::default(); LATENCY_WINDOW].into_boxed_slice(),
            head: 0,
            len: 0,
            eligible_count: 0,
            sum_known_ns: [0; KNOWN_STAGES],
            sum_other_ns: 0,
            breach_known_ns: [0; KNOWN_STAGES],
            cache_summary: FrameCacheSummary::default(),
            alloc_sum_bytes: 0,
            alloc_count: 0,
        }
    }

    fn push(
        &mut self,
        stages: Option<StageTimes>,
        cache: Option<FrameCacheCounts>,
        input_to_frame: Option<Duration>,
        ui_alloc_bytes: Option<u64>,
        breached: bool,
    ) {
        let cap = self.slots.len();
        let next = StatsWindowSlot { stages, cache, input_to_frame, ui_alloc_bytes, breached };
        if self.len == cap {
            let old = self.slots[self.head];
            self.sub_slot(old);
            self.slots[self.head] = next;
            self.head = (self.head + 1) % cap;
        } else {
            let idx = (self.head + self.len) % cap;
            self.slots[idx] = next;
            self.len += 1;
        }
        self.add_slot(next);
    }

    fn add_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache {
            self.cache_summary.memo = self
                .cache_summary
                .memo
                .saturating_add(CacheCounts::new(u64::from(c.memo_hits), u64::from(c.memo_misses)));
            self.cache_summary.paint = self
                .cache_summary
                .paint
                .saturating_add(CacheCounts::new(u64::from(c.paint_hits), u64::from(c.paint_misses)));
        }
        if let Some(bytes) = slot.ui_alloc_bytes {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_add(u128::from(bytes));
            self.alloc_count += 1;
        }
        let Some(times) = slot.stages else { return };
        self.eligible_count += 1;
        for (i, d) in times.known_slice().iter().enumerate() {
            let ns = d.as_nanos();
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_add(ns);
            if slot.breached {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_add(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_add(times.other().as_nanos());
    }

    fn sub_slot(&mut self, slot: StatsWindowSlot) {
        if let Some(c) = slot.cache {
            self.cache_summary.memo = self
                .cache_summary
                .memo
                .saturating_sub(CacheCounts::new(u64::from(c.memo_hits), u64::from(c.memo_misses)));
            self.cache_summary.paint = self
                .cache_summary
                .paint
                .saturating_sub(CacheCounts::new(u64::from(c.paint_hits), u64::from(c.paint_misses)));
        }
        if let Some(bytes) = slot.ui_alloc_bytes {
            self.alloc_sum_bytes = self.alloc_sum_bytes.saturating_sub(u128::from(bytes));
            self.alloc_count = self.alloc_count.saturating_sub(1);
        }
        let Some(times) = slot.stages else { return };
        self.eligible_count = self.eligible_count.saturating_sub(1);
        for (i, d) in times.known_slice().iter().enumerate() {
            let ns = d.as_nanos();
            self.sum_known_ns[i] = self.sum_known_ns[i].saturating_sub(ns);
            if slot.breached {
                self.breach_known_ns[i] = self.breach_known_ns[i].saturating_sub(ns);
            }
        }
        self.sum_other_ns = self.sum_other_ns.saturating_sub(times.other().as_nanos());
    }

    fn mean_alloc_bytes(&self) -> Option<f64> {
        (self.alloc_count > 0).then(|| self.alloc_sum_bytes as f64 / self.alloc_count as f64)
    }

    fn input_to_frame_p95(&self) -> Option<Duration> {
        let cap = self.slots.len();
        let mut vals: Vec<_> = (0..self.len)
            .filter_map(|o| self.slots[(self.head + o) % cap].input_to_frame)
            .collect();
        if vals.is_empty() { return None; }
        vals.sort_unstable();
        Some(vals[Quantile::P95.rank(vals.len()).saturating_sub(1).min(vals.len() - 1)])
    }

    fn mean_stages(&self) -> Option<StageTimes> {
        if self.eligible_count == 0 {
            return None;
        }
        Some(StageTimes::from_mean_nanos(
            &self.sum_known_ns,
            self.sum_other_ns,
            self.eligible_count,
        ))
    }

    fn dominant_breach_stage(&self) -> Option<FrameStage> {
        let mut best: Option<(FrameStage, u128)> = None;
        for (idx, &stage) in ALL_STAGES.iter().enumerate() {
            if matches!(
                stage,
                FrameStage::Redraw
                    | FrameStage::DisplayLink
                    | FrameStage::Acquire
                    | FrameStage::Present
            ) {
                continue;
            }
            let ns = self.breach_known_ns[idx];
            if ns == 0 {
                continue;
            }
            if best.is_none_or(|(_, prev)| ns > prev) {
                best = Some((stage, ns));
            }
        }
        best.map(|(s, _)| s)
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.eligible_count = 0;
        self.sum_known_ns = [0; KNOWN_STAGES];
        self.sum_other_ns = 0;
        self.breach_known_ns = [0; KNOWN_STAGES];
        self.cache_summary = FrameCacheSummary::default();
        self.alloc_sum_bytes = 0;
        self.alloc_count = 0;
    }
}

/// Per-window live performance monitor owned by one window instance.
pub struct WindowMonitor {
    config: MonitorConfig,
    gate: FrameGate,
    visibility: Visibility,
    capture: CaptureState,
    attempt: AttemptReducer,
    spans: HostSpanHandle,
    last_host_attribution: Option<HostAttribution>,
    export_ring: ExportRingState,
    epoch: Option<Instant>,
    latency: Box<LatencyHistogram>,
    frames: Ring<FrameSample>,
    recent_breaches: Ring<FrameSample>,
    held_peak: Option<HeldPeak>,
    stats_window: StatsWindow,
    app_caches: [CacheCounts; APP_CACHE_SLOTS],
    pending_app_cache: CacheCounts,
    activity: ActivityTracker,
}

impl WindowMonitor {
    /// Creates a new monitor starting hidden (gate disabled) in [`Capture::Live`] mode.
    pub fn new(config: MonitorConfig) -> Result<Self, ConfigError> {
        config.validate()?;
        let gate = FrameGate::new(false);
        let spans = HostSpanHandle::new(gate.clone(), HostSpanTable::empty());
        Ok(Self {
            config,
            gate,
            visibility: Visibility::Hidden,
            capture: CaptureState::Live,
            attempt: AttemptReducer::default(),
            spans,
            last_host_attribution: None,
            export_ring: ExportRingState::Inactive,
            epoch: None,
            latency: Box::new(LatencyHistogram::new(config.work_budget)),
            frames: Ring::new(PLOT_CAPACITY),
            recent_breaches: Ring::new(BREACH_CAPACITY),
            held_peak: None,
            stats_window: StatsWindow::new(),
            app_caches: [CacheCounts::default(); APP_CACHE_SLOTS],
            pending_app_cache: CacheCounts::default(),
            activity: ActivityTracker::default(),
        })
    }

    /// Builder attaching an immutable allowlisted [`HostSpanTable`] before recording begins.
    pub fn with_host_span_table(mut self, table: HostSpanTable) -> Self {
        self.set_host_span_table(table);
        self
    }

    /// Replaces the active allowlisted [`HostSpanTable`]. Resets in-flight span scratch and clears
    /// retained export frames when the table changes so dictionary indices stay consistent.
    pub fn set_host_span_table(&mut self, table: HostSpanTable) {
        if self.spans.set_table(table) {
            self.last_host_attribution = None;
            self.export_ring.step(RingEvent::Clear);
        }
    }

    /// Returns the active [`HostSpanTable`].
    pub fn host_span_table(&self) -> HostSpanTable { self.spans.table() }
    /// Returns a cloneable window-bound [`HostSpanHandle`] for zero-allocation sub-span recording.
    pub fn host_spans(&self) -> HostSpanHandle { self.spans.clone() }
    /// Returns the most recently drained [`HostAttribution`].
    pub fn last_host_attribution(&self) -> Option<HostAttribution> { self.last_host_attribution }

    /// Lazily allocates (`active && export_capacity > 0`) or drops (`!active`) the export ring.
    /// Dropping is deferred while [`Capture::Frozen`] until unfreeze or [`Self::release_export_ring`].
    pub fn set_export_recording(&mut self, active: bool) {
        let frozen = matches!(self.capture, CaptureState::Frozen { .. });
        let capacity = self.config.export_capacity;
        self.export_ring.step(RingEvent::SetRecording { active, frozen, capacity });
    }

    /// Unconditionally drops the rolling export ring and frees its heap memory.
    pub fn release_export_ring(&mut self) { self.export_ring.step(RingEvent::Release); }
    /// Number of frame attempts currently retained in the rolling export ring (`0` when inactive).
    pub fn export_frame_count(&self) -> usize { self.export_ring.len() }
    /// Whether the rolling export ring currently holds allocated heap storage.
    pub fn is_export_ring_allocated(&self) -> bool { self.export_ring.is_allocated() }

    /// Captures an owned, `Send + 'static` export snapshot at `rune::time::now()` (or freeze instant).
    pub fn capture_export(&self, meta: ExportMeta, process: Option<&ProcessHistory>, process_status: &'static str) -> CaptureExport {
        self.capture_export_at(rune::time::now(), meta, process, process_status)
    }

    /// Deterministic-clock variant of [`Self::capture_export`] evaluated at monotonic instant `at`.
    pub fn capture_export_at(&self, at: Instant, meta: ExportMeta, process: Option<&ProcessHistory>, process_status: &'static str) -> CaptureExport {
        build_export(self, at, meta, process, process_status)
    }

    /// Returns a clone of the [`FrameGate`] controlling producer collection for this window.
    pub fn gate(&self) -> FrameGate {
        self.gate.clone()
    }

    /// Updates whether any performance UI is visible for this window.
    pub fn set_visible(&mut self, visible: bool) {
        let next = if visible { Visibility::Visible } else { Visibility::Hidden };
        if self.visibility == next {
            return;
        }
        self.visibility = next;
        if next == Visibility::Visible && !matches!(self.capture, CaptureState::Frozen { .. }) {
            self.attempt.reset();
            self.spans.reset();
            self.activity.reset();
        }
        self.sync_gate();
    }

    /// Processes one [`FrameObservation`] from `rune`'s `on_frame_observation_when` callback.
    pub fn observe(&mut self, event: FrameObservation<'_>) {
        if matches!(self.capture, CaptureState::Frozen { .. }) {
            return;
        }
        match event {
            FrameObservation::Stage(stage_ev) => {
                self.attempt.on_stage(stage_ev);
                self.spans.on_stage(stage_ev);
            }
            FrameObservation::Interrupted => {
                self.attempt.on_interrupted();
                self.spans.on_interrupted();
            }
            FrameObservation::Encoded(enc) => {
                self.observe_encoded(enc);
            }
            _ => {}
        }
    }

    /// Applies a capture control command (`Arm`, `Freeze`, `Resume`, `Clear`) at caller-provided
    /// monotonic instant `at` (pins `Freeze` strictly to `at` without jumping backwards on idle
    /// windows or reading an implicit clock).
    pub fn control(&mut self, control: Control, at: Instant) {
        match control {
            Control::Arm => {
                if matches!(self.capture, CaptureState::Frozen { .. }) {
                    self.attempt.reset();
                    self.spans.reset();
                    self.activity.reset();
                    self.export_ring.step(RingEvent::Unfreeze);
                }
                self.capture = CaptureState::ArmedTrigger;
            }
            Control::Freeze => {
                if !matches!(self.capture, CaptureState::Frozen { .. }) {
                    self.capture = CaptureState::Frozen { frozen_at: at };
                }
            }
            Control::Resume => {
                if matches!(self.capture, CaptureState::Frozen { .. }) {
                    self.attempt.reset();
                    self.spans.reset();
                    self.activity.reset();
                    self.export_ring.step(RingEvent::Unfreeze);
                }
                self.capture = CaptureState::Live;
            }
            Control::Clear => {
                self.attempt.reset();
                self.spans.reset();
                self.last_host_attribution = None;
                self.export_ring.step(RingEvent::Clear);
                self.epoch = None;
                self.latency.clear();
                self.frames.clear();
                self.recent_breaches.clear();
                self.held_peak = None;
                self.stats_window.clear();
                self.app_caches = [CacheCounts::default(); APP_CACHE_SLOTS];
                self.pending_app_cache = CacheCounts::default();
                self.activity.reset();
                if let CaptureState::Frozen { frozen_at } = &mut self.capture {
                    *frozen_at = at;
                }
            }
        }
        self.sync_gate();
    }

    /// Records a real lifecycle rest signal (`App::on_rest`). Never requests a frame.
    pub fn rest(&mut self, at: Instant) {
        if matches!(self.capture, CaptureState::Frozen { .. }) {
            return;
        }
        self.activity.on_rest(at);
    }

    /// Feeds coarse presentation totals from [`rune::SurfaceStats::read`] at presentation cadence.
    pub fn surface(&mut self, at: Instant, totals: SurfaceCounts) {
        if matches!(self.capture, CaptureState::Frozen { .. }) {
            return;
        }
        self.activity.on_surface(at, totals);
    }

    /// Accumulates app-defined cache hit/miss counts into fixed slot `0..APP_CACHE_SLOTS`
    /// (ignored when frozen or out of range). Never allocates.
    pub fn record_cache(&mut self, slot: usize, counts: CacheCounts) {
        if self.visibility == Visibility::Hidden
            || matches!(self.capture, CaptureState::Frozen { .. })
        {
            return;
        }
        if let Some(dest) = self.app_caches.get_mut(slot) {
            *dest = dest.saturating_add(counts);
            self.pending_app_cache = self.pending_app_cache.saturating_add(counts);
        }
    }

    /// Produces a borrowed, allocation-free snapshot evaluated at `at`.
    pub fn snapshot(&self, at: Instant) -> WindowSnapshot<'_> {
        let eval_at = match self.capture {
            CaptureState::Frozen { frozen_at } => frozen_at,
            _ => at,
        };
        WindowSnapshot { monitor: self, eval_at }
    }

    pub(crate) fn config_ref(&self) -> &MonitorConfig { &self.config }
    pub(crate) fn epoch(&self) -> Option<Instant> { self.epoch }
    pub(crate) fn export_ring_ref(&self) -> Option<&ExportRing> { self.export_ring.readable() }
    pub(crate) fn mean_alloc_bytes(&self) -> Option<f64> { self.stats_window.mean_alloc_bytes() }
    pub(crate) fn input_to_frame_p95(&self) -> Option<Duration> { self.stats_window.input_to_frame_p95() }
    pub(crate) fn total_app_cache(&self) -> CacheCounts {
        self.app_caches.iter().copied().fold(CacheCounts::default(), CacheCounts::saturating_add)
    }

    fn sync_gate(&self) {
        let active = self.visibility == Visibility::Visible
            && !matches!(self.capture, CaptureState::Frozen { .. });
        self.gate.set_enabled(active);
    }

    #[cfg(test)]
    pub(crate) fn observe_stage_parts(
        &mut self,
        at: Instant,
        stage: FrameStage,
        boundary: rune::StageBoundary,
        seq: Option<u64>,
    ) {
        if matches!(self.capture, CaptureState::Frozen { .. }) {
            return;
        }
        self.attempt.on_stage_parts(at, stage, boundary, seq);
        self.spans.on_stage_parts(at, stage, boundary, seq);
    }

    fn observe_encoded(&mut self, enc: &FrameEncoded) {
        self.observe_encoded_parts(
            enc.at(),
            enc.seq(),
            enc.outcome(),
            enc.update_ms(),
            enc.encode_ms(),
            enc.input_to_frame(),
            enc.cache_counts(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_encoded_parts(
        &mut self,
        at: Instant,
        seq: u64,
        outcome: FrameOutcome,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        input_to_frame: Option<Duration>,
        cache: Option<FrameCacheCounts>,
    ) {
        if matches!(self.capture, CaptureState::Frozen { .. }) {
            return;
        }
        let epoch = *self.epoch.get_or_insert(at);
        self.activity.on_outcome(at, outcome);
        let (stages, ui_alloc) = self.attempt.take_for_encoded(seq);
        let host_attr = self.spans.take_for_encoded(seq);
        self.last_host_attribution = Some(host_attr);
        let app_cache_delta = std::mem::take(&mut self.pending_app_cache);

        let is_drawn = outcome == FrameOutcome::Drawn;
        let work = if is_drawn { frame_work_parts(update_ms, encode_ms) } else { None };
        let breached = is_drawn && work.is_some_and(|w| w >= self.config.work_budget);
        let trigger_hit = self.capture == CaptureState::ArmedTrigger && breached;

        if let Some(ring) = self.export_ring.active_mut() {
            let quiet_threshold_us = self.config.quiet_attempt_threshold_us;
            ring.record_attempt(AttemptRecord {
                seq, epoch, at, outcome, work, stages, host_attr, input_to_frame,
                ui_alloc, cache, app_cache_delta, breached, trigger_hit, quiet_threshold_us,
            });
        }

        if !is_drawn {
            return;
        }

        let rolling_p995 = if let Some(w) = work {
            self.latency.push(w);
            self.stats_window.push(
                stages,
                cache,
                input_to_frame,
                ui_alloc.map(|a| a.bytes),
                breached,
            );
            self.latency.quantile(Quantile::P995)
        } else {
            None
        };

        let sample = FrameSample {
            seq,
            at,
            work,
            stages,
            input_to_frame,
            ui_alloc,
            cache,
            rolling_p995,
        };

        self.frames.push(sample);

        if breached {
            self.recent_breaches.push(sample);
        }

        if let Some(w) = work {
            let replace_peak = match self.held_peak {
                None => true,
                Some(peak) if at >= peak.expires_at => true,
                Some(peak) => peak.sample.work.is_none_or(|prev| w >= prev),
            };
            if replace_peak {
                self.held_peak = Some(HeldPeak {
                    sample,
                    expires_at: at + self.config.peak_hold,
                });
            }
        }

        if self.capture == CaptureState::ArmedTrigger && breached {
            self.capture = CaptureState::Frozen { frozen_at: at };
            self.sync_gate();
        }
    }
}

fn frame_work_parts(update_ms: Option<f64>, encode_ms: Option<f64>) -> Option<Duration> {
    let (u, e) = update_ms.zip(encode_ms)?;
    if !u.is_finite() || !e.is_finite() || u < 0.0 || e < 0.0 {
        return None;
    }
    let total_ms = u + e;
    if !total_ms.is_finite() || total_ms < 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(total_ms / 1000.0).ok()
}

/// Borrowed, zero-clone snapshot of a [`WindowMonitor`].
pub struct WindowSnapshot<'a> {
    monitor: &'a WindowMonitor,
    eval_at: Instant,
}

impl<'a> WindowSnapshot<'a> {
    pub fn capture(&self) -> Capture {
        self.monitor.capture.public()
    }

    pub fn readiness(&self) -> Readiness {
        let seen = self.monitor.latency.len().min(usize::from(u16::MAX)) as u16;
        let needed = self.monitor.config.minimum_samples;
        if seen >= needed {
            Readiness::Ready
        } else {
            Readiness::Warming { seen, needed }
        }
    }

    /// Exact P99.5 budget compliance verdict against `MonitorConfig::minimum_samples`.
    pub fn verdict(&self) -> BudgetVerdict {
        self.monitor.latency.verdict(usize::from(self.monitor.config.minimum_samples))
    }

    pub fn activity(&self) -> Activity {
        self.monitor.activity.classify(self.eval_at, &self.monitor.config)
    }

    pub fn latency(&self) -> &'a LatencyHistogram {
        &self.monitor.latency
    }

    pub fn frames(&self) -> impl Iterator<Item = &'a FrameSample> + 'a {
        self.monitor.frames.iter()
    }

    pub fn recent_breaches(&self) -> impl Iterator<Item = &'a FrameSample> + 'a {
        self.monitor.recent_breaches.iter()
    }

    pub fn held_peak(&self) -> Option<&'a FrameSample> {
        let peak = self.monitor.held_peak.as_ref()?;
        if self.eval_at < peak.expires_at {
            Some(&peak.sample)
        } else {
            None
        }
    }

    pub fn worst(&self) -> Option<&'a FrameSample> {
        let mut best: Option<(&'a FrameSample, Duration)> = None;
        for sample in self.monitor.frames.iter() {
            let Some(w) = sample.work else { continue };
            if best.is_none_or(|(_, prev)| w > prev) {
                best = Some((sample, w));
            }
        }
        best.map(|(s, _)| s)
    }

    pub fn mean_stages(&self) -> Option<StageTimes> {
        self.monitor.stats_window.mean_stages()
    }

    pub fn dominant_breach_stage(&self) -> Option<FrameStage> {
        self.monitor.stats_window.dominant_breach_stage()
    }

    pub fn eligible_stage_frames(&self) -> usize {
        self.monitor.stats_window.eligible_count
    }

    /// Rolling memo and paint-keep cache hit/miss totals across the 1,000-frame stats window.
    pub fn cache_summary(&self) -> FrameCacheSummary {
        self.monitor.stats_window.cache_summary
    }

    /// Accumulated app-defined cache hit/miss counts for `slot` (`0..APP_CACHE_SLOTS`).
    pub fn app_cache(&self, slot: usize) -> CacheCounts {
        self.monitor.app_caches.get(slot).copied().unwrap_or_default()
    }
}
