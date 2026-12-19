//! Per-window live performance monitor and borrowed read-only snapshot.

use std::time::Duration;

use procwatch::alloc::ThreadTraffic;
use rune::time::Instant;

mod backfill;
mod snapshot;

pub use snapshot::WindowSnapshot;

#[cfg(test)]
use rune::{FrameOutcome, FrameStage};
use rune::{FrameCacheCounts, FrameGate, FrameObservation, FrameSkip, SurfaceCounts};
use rune_perf::live::{BinRange, CacheCounts, LatencyHistogram};

use crate::activity::ActivityTracker;
use crate::config::{ConfigError, MonitorConfig};
use crate::export::{CaptureExport, ExportMeta, build_export, gauge_breakdown};
use crate::export_ring::{ExportRing, ExportRingState, HeldExportFrame, RingEvent};
use crate::fast_paths::{FastPathObserver, FastPathsReport};
use crate::process::ProcessHistory;
use crate::spans::{HostAttribution, HostSpanHandle, HostSpanSummary, HostSpanTable};
use crate::stages::{AttemptReducer, StageTimes};
use crate::stats_window::{Ring, StatsWindow};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

/// Counts of UI-thread `Skipped` frame attempts that cleared pending, latched, or post-latch
/// input (`FrameEncoded::retired_input`), broken down by [`FrameSkip`] reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RetiredInputSkipCounts {
    pub total: u64,
    pub timeout: u64,
    pub covered: u64,
    pub surface: u64,
    pub other: u64,
}

impl RetiredInputSkipCounts {
    #[inline]
    pub(super) fn record(&mut self, reason: Option<FrameSkip>) {
        self.total = self.total.saturating_add(1);
        match reason {
            Some(FrameSkip::Timeout) => self.timeout = self.timeout.saturating_add(1),
            Some(FrameSkip::Covered) => self.covered = self.covered.saturating_add(1),
            Some(FrameSkip::Surface) => self.surface = self.surface.saturating_add(1),
            _ => self.other = self.other.saturating_add(1),
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CaptureState {
    Live,
    ArmedTrigger,
    Frozen {
        frozen_at: Instant,
        gauges: Box<[(&'static str, u64)]>,
    },
}

impl CaptureState {
    fn public(&self) -> Capture {
        match self {
            Self::Live => Capture::Live,
            Self::ArmedTrigger => Capture::ArmedTrigger,
            Self::Frozen { .. } => Capture::Frozen,
        }
    }

    #[inline]
    pub(super) fn is_frozen(&self) -> bool {
        matches!(self, Self::Frozen { .. })
    }
}

/// Explicit outcome class of the most recently encoded frame attempt on this window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LastAttempt {
    #[default]
    None,
    Drawn(u64),
    Undrawn(u64),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HeldPeak {
    pub(super) sample: FrameSample,
    pub(super) host_spans: Option<HostSpanSummary>,
    pub(super) export_frame: Option<HeldExportFrame>,
    pub(super) expires_at: Instant,
}

/// Per-window live performance monitor owned by one window instance.
pub struct WindowMonitor {
    pub(super) config: MonitorConfig,
    gate: FrameGate,
    visibility: Visibility,
    pub(super) capture: CaptureState,
    pub(super) attempt: AttemptReducer,
    pub(super) spans: HostSpanHandle,
    pub(super) last_host_attribution: Option<HostAttribution>,
    pub(super) last_drawn_host_attribution: Option<HostAttribution>,
    pub(super) last_attempt: LastAttempt,
    pub(super) frame_host_spans: Ring<(u64, Option<HostSpanSummary>)>,
    last_refresh_hz: Option<f64>,
    fast_paths: Option<Box<FastPathObserver>>,
    pub(super) gpu_meta: Option<Box<rune::GpuMeta>>,
    pub(super) export_ring: ExportRingState,
    pub(crate) trace: Option<Box<crate::chrome_trace::ChromeTraceRecorder>>,
    pub(super) epoch: Option<Instant>,
    pub(super) latency: Box<LatencyHistogram>,
    pub(super) frames: Ring<FrameSample>,
    pub(super) recent_breaches: Ring<FrameSample>,
    pub(super) held_peak: Option<HeldPeak>,
    pub(super) stats_window: StatsWindow,
    pub(super) retired_input_skips: RetiredInputSkipCounts,
    app_caches: [CacheCounts; APP_CACHE_SLOTS],
    pub(super) activity: ActivityTracker,
    gauge: procwatch::Lease,
    last_gauge_bytes: usize,
}

impl Drop for WindowMonitor {
    fn drop(&mut self) {
        self.spans.detach();
    }
}

impl WindowMonitor {
    /// Creates a new monitor starting hidden (gate disabled) in [`Capture::Live`] mode.
    pub fn new(config: MonitorConfig) -> Result<Self, ConfigError> {
        static MONITOR_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.perf.monitor");
        config.validate()?;
        let gate = FrameGate::new(false);
        let spans = HostSpanHandle::new(gate.clone(), HostSpanTable::empty());
        let mut monitor = Self {
            config,
            gate,
            visibility: Visibility::Hidden,
            capture: CaptureState::Live,
            attempt: AttemptReducer::default(),
            spans,
            last_host_attribution: None,
            last_drawn_host_attribution: None,
            last_attempt: LastAttempt::None,
            frame_host_spans: Ring::new(PLOT_CAPACITY),
            last_refresh_hz: None,
            fast_paths: None,
            gpu_meta: None,
            export_ring: ExportRingState::Inactive,
            trace: None,
            epoch: None,
            latency: Box::new(LatencyHistogram::new(config.work_budget)),
            frames: Ring::new(PLOT_CAPACITY),
            recent_breaches: Ring::new(BREACH_CAPACITY),
            held_peak: None,
            stats_window: StatsWindow::new(),
            retired_input_skips: RetiredInputSkipCounts::default(),
            app_caches: [CacheCounts::default(); APP_CACHE_SLOTS],
            activity: ActivityTracker::default(),
            gauge: procwatch::Lease::empty(&MONITOR_GAUGE),
            last_gauge_bytes: 0,
        };
        monitor.sync_gauge();
        Ok(monitor)
    }

    /// Approximate Rust-heap bytes currently retained by this monitor (histogram, frame/breach
    /// rings, rolling stats window, opt-in export ring, and frozen gauge snapshot).
    pub fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        let export_bytes = self
            .export_ring
            .readable()
            .map_or(0, ExportRing::retained_bytes);
        let frozen_bytes = self.frozen_gauges().map_or(0, |g| {
            g.len().saturating_mul(size_of::<(&'static str, u64)>())
        });
        let fast_path_bytes = self
            .fast_paths
            .as_ref()
            .map_or(0, |_| size_of::<FastPathObserver>());
        let gpu_meta_bytes = self.gpu_meta.as_deref().map_or(0, |m| {
            size_of::<rune::GpuMeta>()
                .saturating_add(m.adapter_name.len())
                .saturating_add(m.driver.len())
                .saturating_add(m.driver_info.len())
                .saturating_add(m.surface_format.len())
        });
        size_of::<LatencyHistogram>()
            .saturating_add(self.frames.retained_bytes())
            .saturating_add(self.frame_host_spans.retained_bytes())
            .saturating_add(self.recent_breaches.retained_bytes())
            .saturating_add(self.stats_window.retained_bytes())
            .saturating_add(export_bytes)
            .saturating_add(self.trace.as_deref().map_or(0, |t| {
                size_of::<crate::chrome_trace::ChromeTraceRecorder>()
                    .saturating_add(t.retained_bytes())
            }))
            .saturating_add(frozen_bytes)
            .saturating_add(fast_path_bytes)
            .saturating_add(gpu_meta_bytes)
    }

    fn reserve_rings(&mut self) {
        self.frames.reserve_full();
        if !self.spans.table().is_empty() {
            self.frame_host_spans.reserve_full();
        }
        self.recent_breaches.reserve_full();
        self.stats_window.reserve_full();
    }

    #[inline]
    pub(crate) fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let bytes = self.retained_bytes();
        if bytes != self.last_gauge_bytes {
            self.last_gauge_bytes = bytes;
            self.gauge.set(bytes);
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn cached_gauge_bytes(&self) -> usize {
        self.last_gauge_bytes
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
            self.last_drawn_host_attribution = None;
            self.frame_host_spans = Ring::new(PLOT_CAPACITY);
            if !table.is_empty() && self.visibility == Visibility::Visible {
                self.frame_host_spans.reserve_full();
            }
            self.export_ring.step(RingEvent::Clear {
                visible: self.visibility == Visibility::Visible,
            });
            if let Some(peak) = &mut self.held_peak {
                peak.host_spans = None;
                peak.export_frame = None;
            }
            self.sync_gauge();
        }
    }

    /// Returns the active [`HostSpanTable`].
    pub fn host_span_table(&self) -> HostSpanTable {
        self.spans.table()
    }
    /// Returns a cloneable window-bound [`HostSpanHandle`] for zero-allocation sub-span recording.
    pub fn host_spans(&self) -> HostSpanHandle {
        self.spans.clone()
    }
    /// Returns the most recently drained [`HostAttribution`].
    pub fn last_host_attribution(&self) -> Option<HostAttribution> {
        self.last_host_attribution
    }
    /// Returns the most recently drained `Drawn` frame's [`HostAttribution`] (never overwritten
    /// by `Unchanged` or `Skipped` attempts).
    pub fn last_drawn_host_attribution(&self) -> Option<HostAttribution> {
        self.last_drawn_host_attribution
    }
    /// Returns the host sub-span summary pinned alongside the active held peak at `at`.
    pub fn held_peak_host_spans(&self, at: Instant) -> Option<HostSpanSummary> {
        let eval_at = self.frozen_at().unwrap_or(at);
        self.held_peak
            .as_ref()
            .filter(|p| eval_at < p.expires_at)
            .and_then(|p| p.host_spans)
    }
    /// Returns the retained host sub-span summary for exact frame sequence `seq`, if any.
    pub fn host_spans_for_seq(&self, seq: u64) -> Option<HostSpanSummary> {
        if let Some(peak) = &self.held_peak
            && peak.sample.seq == seq
        {
            return peak.host_spans;
        }
        self.frame_host_spans
            .iter()
            .fold(
                None,
                |acc, &(s, sum)| if s == seq { Some(sum) } else { acc },
            )
            .flatten()
    }
    /// Returns the host sub-span summary matching the current worst frame in the rolling ring.
    pub fn worst_host_spans(&self) -> Option<HostSpanSummary> {
        let seq = self.worst_sample()?.seq;
        self.host_spans_for_seq(seq)
    }
    /// Most recently reported display refresh rate (Hz) from `FrameEncoded::refresh_hz`.
    pub fn display_hz(&self) -> Option<f64> {
        self.last_refresh_hz
    }
    /// Returns the most recently recorded `Drawn` [`FrameSample`] in the live plot ring in O(1).
    pub fn latest_frame(&self) -> Option<&FrameSample> {
        self.frames.last()
    }

    /// Lazily allocates (`active && export_capacity > 0`) or drops (`!active`) the export ring.
    /// Dropping is deferred while [`Capture::Frozen`] until unfreeze or [`Self::release_export_ring`].
    pub fn set_export_recording(&mut self, active: bool) {
        let visible = self.visibility == Visibility::Visible;
        if active && visible {
            self.reserve_rings();
        }
        self.export_ring.step(RingEvent::SetRecording {
            active,
            visible,
            frozen: self.capture.is_frozen(),
            capacity: self.config.export_capacity,
        });
        self.sync_gauge();
    }

    /// Unconditionally drops the rolling export ring (and idle span scratch) to free heap memory.
    pub fn release_export_ring(&mut self) {
        self.export_ring.step(RingEvent::Release);
        self.spans.release_scratch();
        if self.visibility == Visibility::Hidden && !self.capture.is_frozen() {
            self.fast_paths = None;
            self.gpu_meta = None;
        }
        self.sync_gauge();
    }
    /// Number of frame attempts currently retained in the rolling export ring (`0` when inactive).
    pub fn export_frame_count(&self) -> usize {
        self.export_ring.len()
    }
    /// Whether the rolling export ring currently holds allocated heap storage.
    pub fn is_export_ring_allocated(&self) -> bool {
        self.export_ring.is_allocated()
    }

    /// Captures an owned, `Send + Sync + 'static` export snapshot at `rune::time::now()` (or the
    /// pinned freeze instant). `process_status` is a trusted caller-supplied static identifier
    /// exported verbatim in capture JSON (never pass leaked runtime strings or user data).
    pub fn capture_export(
        &self,
        meta: ExportMeta,
        process: Option<&ProcessHistory>,
        process_status: &'static str,
    ) -> CaptureExport {
        self.capture_export_at(rune::time::now(), meta, process, process_status)
    }

    /// Deterministic-clock variant of [`Self::capture_export`] evaluated at monotonic instant `at`.
    /// `process_status` must be a trusted compile-time static identifier.
    pub fn capture_export_at(
        &self,
        at: Instant,
        meta: ExportMeta,
        process: Option<&ProcessHistory>,
        process_status: &'static str,
    ) -> CaptureExport {
        build_export(self, at, meta, process, process_status)
    }

    /// Returns a clone of the [`FrameGate`] controlling producer collection for this window.
    pub fn gate(&self) -> FrameGate {
        self.gate.clone()
    }

    fn reset_live_trackers(&mut self) {
        self.attempt.reset();
        self.spans.reset();
        self.activity.reset();
    }

    fn reset_live_fast_paths(&mut self) {
        if let Some(obs) = &mut self.fast_paths {
            obs.reset_live();
        }
    }

    pub(super) fn enter_frozen(&mut self, at: Instant) {
        // Sync `rune.perf.monitor` before snapshotting gauges so any trigger-frame ring growth is
        // accurately reflected in frozen exports.
        self.sync_gauge();
        if let Some(obs) = &mut self.fast_paths {
            obs.freeze();
        }
        self.capture = CaptureState::Frozen {
            frozen_at: at,
            gauges: gauge_breakdown().into_boxed_slice(),
        };
        // Re-sync after storing the boxed gauge snapshot so triggered freezes report it accurately.
        self.sync_gauge();
    }

    /// Updates whether any performance UI is visible for this window.
    pub fn set_visible(&mut self, visible: bool) {
        let next = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        if self.visibility == next {
            return;
        }
        self.visibility = next;
        if !self.capture.is_frozen() {
            self.reset_live_fast_paths();
            if next == Visibility::Visible {
                self.reset_live_trackers();
            }
        }
        if next == Visibility::Visible {
            self.export_ring.step(RingEvent::Show);
            self.reserve_rings();
            self.sync_gauge();
        } else if !self.capture.is_frozen() {
            self.export_ring.step(RingEvent::HideUnfrozen);
            self.sync_gauge();
        }
        self.sync_gate();
    }

    /// Processes one [`FrameObservation`] from `rune`'s `on_frame_observation_when` callback.
    pub fn observe(&mut self, event: FrameObservation<'_>) {
        if self.capture.is_frozen() {
            return;
        }
        let mut trace_grew = false;
        if let Some(trace) = self.trace.as_deref_mut() {
            let prev_cap = trace.ring_allocated_capacity();
            trace.observe_ref(&event);
            trace_grew = trace.ring_allocated_capacity() != prev_cap;
        }
        match event {
            FrameObservation::Stage(stage_ev) => {
                if let Some(post) = self.attempt.on_stage(stage_ev) {
                    self.record_post_frame_a11y(post.seq, post.dur, post.ui_alloc);
                }
                if let Some((target_seq, summary)) = self.spans.on_stage(stage_ev) {
                    self.record_post_frame_a11y_spans(target_seq, summary);
                }
            }
            FrameObservation::Interrupted => {
                self.attempt.on_interrupted();
                self.spans.on_interrupted();
            }
            FrameObservation::FastPaths(fp) => self.observe_fast_paths(fp),
            FrameObservation::GpuTime(gt) => self.observe_gpu_time(gt),
            FrameObservation::GpuMeta(meta) => self.observe_gpu_meta(meta),
            FrameObservation::PresentedTime(pt) => self.observe_presented_time(pt),
            FrameObservation::GateSkip(code) => self.observe_gate_skip(code),
            FrameObservation::Encoded(enc) => {
                if let Some(hz) = enc.refresh_hz().filter(|hz| hz.is_finite() && *hz > 0.0) {
                    self.last_refresh_hz = Some(hz);
                }
                self.observe_encoded_full(backfill::EncodedInput {
                    at: enc.at(),
                    present_returned: enc.present_returned(),
                    presents_at: enc.presents_at(),
                    seq: enc.seq(),
                    outcome: enc.outcome(),
                    skipped: enc.skipped(),
                    update_ms: enc.update_ms(),
                    encode_ms: enc.encode_ms(),
                    input_to_frame: enc.input_to_frame(),
                    retired_input: enc.retired_input(),
                    cache: enc.cache_counts(),
                    gpu_stats: enc.gpu_stats(),
                    exec_path: enc.exec_path(),
                    pacing_code: enc.pacing_code(),
                    paint_passes: enc.paint_passes(),
                });
            }
            _ => {}
        }
        if trace_grew {
            self.sync_gauge();
        }
    }

    /// Applies a capture control command (`Arm`, `Freeze`, `Resume`, `Clear`) at caller-provided
    /// monotonic instant `at` (pins `Freeze` strictly to `at` without jumping backwards on idle
    /// windows or reading an implicit clock).
    pub fn control(&mut self, control: Control, at: Instant) {
        let visible = self.visibility == Visibility::Visible;
        match control {
            Control::Arm | Control::Resume => {
                if self.capture.is_frozen() {
                    self.reset_live_trackers();
                    self.export_ring.step(RingEvent::Unfreeze { visible });
                }
                self.reset_live_fast_paths();
                self.capture = if control == Control::Arm {
                    CaptureState::ArmedTrigger
                } else {
                    CaptureState::Live
                };
            }
            Control::Freeze => {
                if !self.capture.is_frozen() {
                    self.enter_frozen(at);
                }
            }
            Control::Clear => {
                self.reset_live_trackers();
                self.last_host_attribution = None;
                self.last_drawn_host_attribution = None;
                self.last_attempt = LastAttempt::None;
                self.frame_host_spans.clear();
                self.export_ring.step(RingEvent::Clear { visible });
                if let Some(trace) = self.trace.as_deref_mut() {
                    trace.clear();
                }
                self.epoch = None;
                self.latency.clear();
                self.frames.clear();
                self.recent_breaches.clear();
                self.held_peak = None;
                self.stats_window.clear();
                self.retired_input_skips = RetiredInputSkipCounts::default();
                self.app_caches = [CacheCounts::default(); APP_CACHE_SLOTS];
                if self.capture.is_frozen() {
                    self.fast_paths = None;
                    self.enter_frozen(at);
                } else {
                    self.reset_live_fast_paths();
                }
            }
        }
        self.sync_gate();
        self.sync_gauge();
    }

    /// Records a real lifecycle rest signal (`App::on_rest`). Never requests a frame.
    pub fn rest(&mut self, at: Instant) {
        if !self.capture.is_frozen() {
            self.activity.on_rest(at);
        }
    }

    /// Feeds coarse presentation totals from [`rune::SurfaceStats::read`] at presentation cadence.
    pub fn surface(&mut self, at: Instant, totals: SurfaceCounts) {
        if !self.capture.is_frozen() {
            self.activity.on_surface(at, totals);
        }
    }

    /// Accumulates app-defined cache hit/miss counts into fixed slot `0..APP_CACHE_SLOTS`
    /// (ignored when frozen or out of range). Never allocates.
    pub fn record_cache(&mut self, slot: usize, counts: CacheCounts) {
        if self.visibility == Visibility::Hidden || self.capture.is_frozen() {
            return;
        }
        if let Some(dest) = self.app_caches.get_mut(slot) {
            *dest = dest.saturating_add(counts);
        }
    }

    /// Produces a borrowed, allocation-free snapshot evaluated at `at`.
    pub fn snapshot(&self, at: Instant) -> WindowSnapshot<'_> {
        WindowSnapshot {
            monitor: self,
            eval_at: self.frozen_at().unwrap_or(at),
        }
    }

    pub(crate) fn config_ref(&self) -> &MonitorConfig {
        &self.config
    }
    pub(crate) fn epoch(&self) -> Option<Instant> {
        self.epoch
    }
    pub(crate) fn frozen_at(&self) -> Option<Instant> {
        match &self.capture {
            CaptureState::Frozen { frozen_at, .. } => Some(*frozen_at),
            _ => None,
        }
    }
    pub(crate) fn frozen_gauges(&self) -> Option<&[(&'static str, u64)]> {
        match &self.capture {
            CaptureState::Frozen { gauges, .. } => Some(gauges),
            _ => None,
        }
    }
    pub(crate) fn held_peak_export(&self, eval_at: Instant) -> Option<HeldExportFrame> {
        self.held_peak
            .as_ref()
            .filter(|p| eval_at < p.expires_at)
            .and_then(|p| p.export_frame)
    }
    pub(crate) fn export_ring_ref(&self) -> Option<&ExportRing> {
        self.export_ring.readable()
    }
    pub(crate) fn export_gate_skips(&self) -> crate::export_ring::GateSkipCounts {
        self.export_ring.gate_skips()
    }
    pub(crate) fn stats_window_len(&self) -> usize {
        self.stats_window.len()
    }
    pub(crate) fn mean_alloc_bytes(&self) -> Option<f64> {
        self.stats_window.mean_alloc_bytes()
    }
    /// Rolling P95 dispatch-to-encode input latency across drawn frames in the stats window
    /// that carried an `input_to_frame` sample. Pinned while [`Capture::Frozen`] and reset on
    /// [`Control::Clear`].
    pub fn input_to_frame_p95(&self) -> Option<Duration> {
        self.stats_window.input_to_frame_p95()
    }

    /// Counts of UI-thread `Skipped` frame attempts that cleared pending, latched, or post-latch
    /// input (`FrameEncoded::retired_input`), by [`FrameSkip`] reason. Pinned while
    /// [`Capture::Frozen`] and reset on [`Control::Clear`].
    pub fn retired_input_skips(&self) -> RetiredInputSkipCounts {
        self.retired_input_skips
    }
    fn worst_sample(&self) -> Option<&FrameSample> {
        self.frames
            .iter()
            .fold(None, |best, s| match (best, s.work) {
                (Some(b), Some(w)) if b.work.is_some_and(|bw| bw >= w) => Some(b),
                (_, Some(_)) => Some(s),
                _ => best,
            })
    }

    pub(crate) fn total_app_cache(&self) -> CacheCounts {
        self.app_caches
            .iter()
            .copied()
            .fold(CacheCounts::default(), CacheCounts::saturating_add)
    }

    pub(crate) fn fast_paths_report(&self) -> Option<FastPathsReport> {
        let obs = self.fast_paths.as_deref()?;
        if self.capture.is_frozen() {
            obs.frozen_report()
        } else {
            obs.live_report()
        }
    }

    pub(crate) fn observe_fast_paths(&mut self, fp: &rune::FrameFastPaths) {
        if self.capture.is_frozen() {
            return;
        }
        let newly_boxed = self.fast_paths.is_none();
        self.fast_paths
            .get_or_insert_with(FastPathObserver::boxed)
            .observe(fp);
        if newly_boxed {
            self.sync_gauge();
        }
    }

    pub(crate) fn sync_gate(&self) {
        let trace_active = self
            .trace
            .as_deref()
            .is_some_and(crate::chrome_trace::ChromeTraceRecorder::is_recording);
        let active = self.visibility == Visibility::Visible || trace_active;
        self.gate.set_enabled(active && !self.capture.is_frozen());
    }

    #[cfg(test)]
    pub(crate) fn observe_stage_parts(
        &mut self,
        at: Instant,
        stage: FrameStage,
        boundary: rune::StageBoundary,
        seq: Option<u64>,
    ) {
        if self.capture.is_frozen() {
            return;
        }
        if let Some(post) = self.attempt.on_stage_parts(at, stage, boundary, seq) {
            self.record_post_frame_a11y(post.seq, post.dur, post.ui_alloc);
        }
        if let Some((target_seq, summary)) = self.spans.on_stage_parts(at, stage, boundary, seq) {
            self.record_post_frame_a11y_spans(target_seq, summary);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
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
        self.observe_encoded_with_gpu(
            at,
            seq,
            outcome,
            update_ms,
            encode_ms,
            input_to_frame,
            cache,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(crate) fn observe_encoded_with_gpu(
        &mut self,
        at: Instant,
        seq: u64,
        outcome: FrameOutcome,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        input_to_frame: Option<Duration>,
        cache: Option<FrameCacheCounts>,
        gpu_stats: Option<rune::FrameGpuStats>,
    ) {
        self.observe_encoded_full(backfill::EncodedInput {
            at,
            present_returned: None,
            presents_at: None,
            seq,
            outcome,
            skipped: None,
            update_ms,
            encode_ms,
            input_to_frame,
            retired_input: false,
            cache,
            gpu_stats,
            exec_path: rune_present::FrameExecPath::Unknown,
            pacing_code: rune_present::FramePacingCode::Unknown,
            paint_passes: 1,
        });
    }
}