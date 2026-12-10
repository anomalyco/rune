//! Per-window frame observer handle and shared multi-window process memory multiplexer.
//!
//! Multiple open windows share one [`PerfProcessFeed`] (`ProcessSampler` + `ProcessHistory`),
//! keeping the off-UI-thread memory worker subscribed only while at least one visible window is
//! un-frozen.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameGate, FrameObservation, FrameOutcome, Shape, Waker};

use crate::ui::PerfSpanEntry;
use crate::ui::charts::{ChartOpts, PerfChartKind, build_live_shape};
use crate::ui::ring::{CeilEvent, CeilState, LiveBar, LiveRing, step_ceil};
use crate::ui::snapshot::{ProcessMetrics, dur_ms};
use crate::ui::theme::PerfTheme;
use crate::{
    Capture, FastPathsReport, HostAttribution, HostSpanHandle, HostSpanTable, MemorySample,
    MonitorConfig, ProcessHistory, ProcessSampler, SamplingLease, WindowMonitor, WindowSnapshot,
};

/// Minimum spacing between shared OS process memory worker requests (`1 Hz`).
pub const MEMORY_SAMPLE_INTERVAL: Duration = Duration::from_millis(1_000);

/// Minimum spacing between passive live bar chart (`El::shape_with_rev`) revision bumps during
/// continuous high-refresh drawing. Set below one 120 Hz refresh period (7 ms vs 8.33 ms) so
/// 60 Hz and 120 Hz ProMotion displays step smoothly 1 bar per drawn frame without 33↔50 ms
/// beat judder or multi-bar jumps, while still coalescing uncapped >150 Hz synthetic bursts.
pub(crate) const LIVE_CHART_PACE: Duration = Duration::from_millis(7);

/// Common monotonic process launch origin shared across per-window frame and shared process
/// memory projections so `at_ms` and `last_rest_reclaim_at_ms` align on one timeline.
#[inline]
pub fn launch_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(rune::time::now)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SelfDraw {
    #[default]
    Normal,
    IgnoreNextUnprompted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WakeSlot {
    #[default]
    Synced,
    CancelPending,
}

/// Explicit pacing state machine for passive `El::shape_with_rev` live bar chart bumps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LiveChartPace {
    /// No bar pushed since creation or explicit reset.
    #[default]
    Idle,
    /// Last revision bump happened at `last_bump` and all pushed bars are reflected.
    Paced { last_bump: Instant },
    /// One or more bars arrived within `LIVE_CHART_PACE` of `last_bump` and await the next
    /// 33 ms slot or an explicit flush (`Publish`, `Clear`, ceiling step, or freeze).
    Pending { last_bump: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveChartEvent {
    BarPushed { now: Instant, immediate: bool },
    PublishFlush { now: Instant },
    Reset,
}

/// Advances [`LiveChartPace`], returning `true` when `drawn_gen` must bump.
pub(super) fn step_live_chart_pace(state: &mut LiveChartPace, event: LiveChartEvent) -> bool {
    match (*state, event) {
        (_, LiveChartEvent::Reset) => {
            *state = LiveChartPace::Idle;
            true
        }
        (LiveChartPace::Idle, LiveChartEvent::BarPushed { now, .. }) => {
            *state = LiveChartPace::Paced { last_bump: now };
            true
        }
        (
            LiveChartPace::Paced { last_bump } | LiveChartPace::Pending { last_bump },
            LiveChartEvent::BarPushed { now, immediate },
        ) => {
            if immediate || now.saturating_duration_since(last_bump) >= LIVE_CHART_PACE {
                *state = LiveChartPace::Paced { last_bump: now };
                true
            } else {
                *state = LiveChartPace::Pending { last_bump };
                false
            }
        }
        (LiveChartPace::Pending { .. }, LiveChartEvent::PublishFlush { now }) => {
            *state = LiveChartPace::Paced { last_bump: now };
            true
        }
        (
            LiveChartPace::Idle | LiveChartPace::Paced { .. },
            LiveChartEvent::PublishFlush { .. },
        ) => false,
    }
}

pub(super) struct MonitorCore {
    pub(super) config: MonitorConfig,
    pub(super) monitor: WindowMonitor,
    pub(super) origin: Instant,
    pub(super) live_ring: LiveRing,
    pub(super) ceil_state: CeilState,
    pub(super) live_chart_pace: LiveChartPace,
    pub(super) raw_gen: u64,
    pub(super) self_draw: SelfDraw,
    waker: Option<Waker>,
}

/// Borrowed read-only guard over a window's underlying [`WindowMonitor`] evaluated at a fixed
/// monotonic instant, without cloning frame or breach rings.
///
/// Dropping this guard releases the internal `RefCell` borrow; avoid holding it across calls to
/// [`PerfObserverHandle::observe`] or mutating methods on [`super::PerfPanelState`].
pub struct WindowMonitorSnapshot<'a> {
    core: Ref<'a, MonitorCore>,
    at: Instant,
}

impl WindowMonitorSnapshot<'_> {
    /// Returns the zero-clone [`WindowSnapshot`] evaluated at the requested instant (or the pinned
    /// freeze instant while [`Capture::Frozen`]).
    #[inline]
    pub fn snapshot(&self) -> WindowSnapshot<'_> {
        self.core.monitor.snapshot(self.at)
    }

    /// Shared monotonic launch-origin timestamp for computing aligned frame and memory `at_ms`.
    #[inline]
    pub fn origin(&self) -> Instant {
        self.core.origin
    }

    /// Converts `sample_at` into non-negative milliseconds elapsed since [`Self::origin`].
    #[inline]
    pub fn at_ms(&self, sample_at: Instant) -> f64 {
        dur_ms(sample_at.saturating_duration_since(self.core.origin))
    }

    /// Active validated [`MonitorConfig`] (`work_budget`, `minimum_samples`, etc.).
    #[inline]
    pub fn config(&self) -> &MonitorConfig {
        &self.core.config
    }

    /// Active hysteresis-smoothed Y-axis ceiling rung in milliseconds.
    #[inline]
    pub fn ceil_ms(&self) -> f32 {
        self.core.ceil_state.rung_ms()
    }

    /// Read-only reference to the underlying [`WindowMonitor`].
    #[inline]
    pub fn monitor(&self) -> &WindowMonitor {
        &self.core.monitor
    }

    /// Most recently drained [`HostAttribution`] for host sub-span attribution.
    #[inline]
    pub fn last_host_attribution(&self) -> Option<HostAttribution> {
        self.core.monitor.last_host_attribution()
    }

    /// Active allowlisted [`HostSpanTable`] registered on this window monitor.
    #[inline]
    pub fn host_span_table(&self) -> HostSpanTable {
        self.core.monitor.host_span_table()
    }

    /// Observed interval aggregate for cumulative remount and GPU upload fast-path counters.
    #[inline]
    pub fn fast_paths(&self) -> Option<FastPathsReport> {
        self.snapshot().fast_paths()
    }

    /// Converts the most recently available [`crate::HostSpanSummary`] into [`PerfSpanEntry`] rows
    /// suitable for [`super::PerfAttribution::spans`].
    pub fn recent_host_spans(&self) -> Vec<PerfSpanEntry<'static>> {
        match self.core.monitor.last_host_attribution() {
            Some(HostAttribution::Available(summary)) => {
                PerfSpanEntry::from_host_summary(&summary, &self.core.monitor.host_span_table())
            }
            _ => Vec::new(),
        }
    }
}

/// Cloneable UI-thread handle binding `App::on_frame_observation_when` directly to one window's
/// [`PerfPanelState`] and its passive `El::shape_with_rev` bar charts.
#[derive(Clone)]
pub struct PerfObserverHandle {
    pub(super) core: Rc<RefCell<MonitorCore>>,
    drawn_gen: Rc<Cell<u64>>,
    spans: HostSpanHandle,
}

impl std::fmt::Debug for PerfObserverHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PerfObserverHandle")
            .field("drawn_gen", &self.drawn_gen.get())
            .finish_non_exhaustive()
    }
}

impl PerfObserverHandle {
    pub(super) fn from_monitor(config: MonitorConfig, monitor: WindowMonitor) -> Self {
        let budget_ms = dur_ms(config.work_budget) as f32;
        let spans = monitor.host_spans();
        Self {
            core: Rc::new(RefCell::new(MonitorCore {
                config,
                monitor,
                origin: launch_origin(),
                live_ring: LiveRing::new(),
                ceil_state: CeilState::new(budget_ms),
                live_chart_pace: LiveChartPace::Idle,
                raw_gen: 0,
                self_draw: SelfDraw::Normal,
                waker: None,
            })),
            drawn_gen: Rc::new(Cell::new(0)),
            spans,
        }
    }

    /// Returns a clone of the window's [`FrameGate`] for `App::on_frame_observation_when`.
    pub fn gate(&self) -> FrameGate {
        self.core.borrow().monitor.gate()
    }

    /// Returns the window's zero-allocation [`HostSpanHandle`].
    pub fn host_spans(&self) -> HostSpanHandle {
        self.spans.clone()
    }

    /// Installs or clears the optional [`Waker`] notified on trigger freeze or ceiling step-up.
    pub fn set_waker(&self, waker: Option<Waker>) {
        if let Ok(mut core) = self.core.try_borrow_mut() {
            core.waker = waker;
        }
    }

    /// Returns the shared monotonic launch-origin timestamp used for `at_ms` projections.
    #[inline]
    pub fn launch_origin(&self) -> Instant {
        self.core
            .try_borrow()
            .map_or_else(|_| launch_origin(), |c| c.origin)
    }

    /// Borrows a read-only [`WindowMonitorSnapshot`] evaluated at `at` (or `None` if currently
    /// mutably borrowed during re-entrant observation).
    pub fn window_snapshot(&self, at: Instant) -> Option<WindowMonitorSnapshot<'_>> {
        let core = self.core.try_borrow().ok()?;
        Some(WindowMonitorSnapshot { core, at })
    }

    /// Invokes `f` with a borrowed zero-clone [`WindowSnapshot`] evaluated at `at` and the
    /// shared launch-origin timestamp, returning `None` on re-entrant mutable borrow.
    pub fn with_window_snapshot<R>(
        &self,
        at: Instant,
        f: impl FnOnce(&WindowSnapshot<'_>, Instant) -> R,
    ) -> Option<R> {
        let core = self.core.try_borrow().ok()?;
        let snap = core.monitor.snapshot(at);
        Some(f(&snap, core.origin))
    }

    /// Returns the most recently drained [`HostAttribution`], or `None` if unavailable.
    pub fn last_host_attribution(&self) -> Option<HostAttribution> {
        self.core.try_borrow().ok()?.monitor.last_host_attribution()
    }

    /// Returns the active allowlisted [`HostSpanTable`] (empty on re-entrant borrow).
    pub fn host_span_table(&self) -> HostSpanTable {
        self.core
            .try_borrow()
            .map_or_else(|_| HostSpanTable::empty(), |c| c.monitor.host_span_table())
    }

    /// Converts the most recently available [`crate::HostSpanSummary`] into [`PerfSpanEntry`] rows.
    pub fn recent_host_spans(&self) -> Vec<PerfSpanEntry<'static>> {
        self.window_snapshot(launch_origin())
            .map(|g| g.recent_host_spans())
            .unwrap_or_default()
    }

    /// Opaque pointer identity distinguishing independent window monitor instances in `memo`.
    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Rc::as_ptr(&self.core).addr()
    }

    /// Passive live bar revision cell passed to `El::shape_with_rev`.
    pub(crate) fn drawn_gen(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.drawn_gen)
    }

    pub(crate) fn budget_ms(&self) -> f32 {
        self.core
            .try_borrow()
            .map_or(crate::ui::ring::DEFAULT_BUDGET_MS, |c| {
                dur_ms(c.config.work_budget) as f32
            })
    }

    #[inline]
    pub(super) fn bump_drawn_gen(&self) {
        self.drawn_gen.set(self.drawn_gen.get().wrapping_add(1));
    }

    /// Resets live chart pacing and bumps `drawn_gen` immediately (on clear or resume).
    #[inline]
    pub(super) fn reset_live_chart_pace(&self, core: &mut MonitorCore) {
        if step_live_chart_pace(&mut core.live_chart_pace, LiveChartEvent::Reset) {
            self.bump_drawn_gen();
        }
    }

    /// Flushes any bars buffered within the current 33 ms pacing window on snapshot publish.
    #[inline]
    pub(super) fn flush_live_chart_pace(&self, now: Instant) {
        if let Ok(mut core) = self.core.try_borrow_mut()
            && step_live_chart_pace(
                &mut core.live_chart_pace,
                LiveChartEvent::PublishFlush { now },
            )
        {
            self.bump_drawn_gen();
        }
    }

    /// Feeds one [`FrameObservation`] from `App::on_frame_observation_when` on the UI thread.
    ///
    /// Performs zero allocations and never mutates the live bar ring while frozen.
    pub fn observe(&self, event: FrameObservation<'_>) {
        let Ok(mut core) = self.core.try_borrow_mut() else {
            return;
        };
        let FrameObservation::Encoded(enc) = event else {
            core.monitor.observe(event);
            return;
        };
        let has_input = enc.input_to_frame().is_some();
        let is_drawn = enc.outcome() == FrameOutcome::Drawn;
        let at = enc.at();
        let was_frozen = core.monitor.snapshot(at).capture() == Capture::Frozen;
        let prev_ceil = core.ceil_state.rung_ms();

        core.monitor.observe(event);
        let wake = self.finish_encoded(&mut core, at, is_drawn, has_input, was_frozen, prev_ceil);
        drop(core);
        if let Some(wake) = wake {
            wake();
        }
    }

    fn finish_encoded(
        &self,
        core: &mut MonitorCore,
        at: Instant,
        is_drawn: bool,
        has_input: bool,
        was_frozen: bool,
        prev_ceil: f32,
    ) -> Option<Waker> {
        if was_frozen {
            step_ceil(&mut core.ceil_state, CeilEvent::Frozen);
            return None;
        }
        let just_froze = !was_frozen && core.monitor.snapshot(at).capture() == Capture::Frozen;
        let is_unprompted_self_draw =
            core.self_draw == SelfDraw::IgnoreNextUnprompted && !has_input && !just_froze;
        if is_drawn && let Some(sample) = core.monitor.latest_frame().copied() {
            let bar = LiveBar::from_sample(&sample);
            let budget_ms = dur_ms(core.config.work_budget) as f32;
            let breaches_or_spikes = bar.work_ms_pos().is_some_and(|ms| ms > budget_ms || ms > prev_ceil);
            if !is_unprompted_self_draw || breaches_or_spikes {
                core.live_ring.push(bar);
                let latest_p995 = bar.p995_ms_opt();
                let raw_rung = core.live_ring.raw_ceil_rung(budget_ms, latest_p995);
                step_ceil(
                    &mut core.ceil_state,
                    CeilEvent::Sample { raw_rung, now: at },
                );
                let ceil_changed = core.ceil_state.rung_ms() != prev_ceil;
                if step_live_chart_pace(
                    &mut core.live_chart_pace,
                    LiveChartEvent::BarPushed {
                        now: at,
                        immediate: just_froze || ceil_changed,
                    },
                ) {
                    self.bump_drawn_gen();
                }
            }
        }
        let ceil_stepped_up = core.ceil_state.rung_ms() > prev_ceil;
        if core.self_draw == SelfDraw::IgnoreNextUnprompted {
            if is_drawn {
                core.self_draw = SelfDraw::Normal;
                if !has_input && !just_froze && !ceil_stepped_up {
                    return None;
                }
            } else if !has_input {
                return None;
            }
        }

        core.raw_gen = core.raw_gen.wrapping_add(1);
        (just_froze || ceil_stepped_up)
            .then(|| core.waker.clone())
            .flatten()
    }

    /// Paints a live frame bar chart into Rune's recycled [`Shape`] buffer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_live_chart(
        &self,
        kind: PerfChartKind,
        budget_ms: f32,
        theme: &PerfTheme,
        size: [f32; 2],
        scale: f32,
        opts: &ChartOpts,
        shape: Shape,
    ) -> Shape {
        let Ok(core) = self.core.try_borrow() else {
            return shape;
        };
        build_live_shape(
            kind,
            &core.live_ring,
            budget_ms,
            core.ceil_state.rung_ms(),
            theme,
            size,
            scale,
            opts,
            shape,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_encoded_parts_for_test(
        &self,
        at: Instant,
        seq: u64,
        outcome: FrameOutcome,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        input_to_frame: Option<Duration>,
        cache: Option<rune::FrameCacheCounts>,
    ) {
        let mut core = self.core.borrow_mut();
        let has_input = input_to_frame.is_some();
        let is_drawn = outcome == FrameOutcome::Drawn;
        let was_frozen = core.monitor.snapshot(at).capture() == Capture::Frozen;
        let prev_ceil = core.ceil_state.rung_ms();
        core.monitor.observe_encoded_parts(
            at,
            seq,
            outcome,
            update_ms,
            encode_ms,
            input_to_frame,
            cache,
        );
        let wake = self.finish_encoded(&mut core, at, is_drawn, has_input, was_frozen, prev_ceil);
        drop(core);
        if let Some(wake) = wake {
            wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn observe_fast_paths_for_test(&self, fp: &rune::FrameFastPaths) {
        self.core.borrow_mut().monitor.observe_fast_paths(fp);
    }

    #[cfg(test)]
    pub(crate) fn observe_stage_parts_for_test(
        &self,
        at: Instant,
        stage: rune::FrameStage,
        boundary: rune::StageBoundary,
        seq: Option<u64>,
    ) {
        self.core
            .borrow_mut()
            .monitor
            .observe_stage_parts(at, stage, boundary, seq);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SamplingMode {
    #[default]
    Auto,
    #[cfg(test)]
    Manual,
}

/// Shared multi-window multiplexer over one [`ProcessSampler`] and one [`ProcessHistory`].
///
/// Construct one `PerfProcessFeed` per application process and pass `&mut feed` to each open
/// window's [`PerfPanelState::poll`]. The underlying OS memory worker stays active only while at
/// least one visible, un-frozen panel holds a [`SamplingLease`].
#[derive(Debug)]
pub struct PerfProcessFeed {
    sampler: ProcessSampler,
    history: ProcessHistory,
    origin: Instant,
    revision: u64,
    last_sample_at: Option<Instant>,
    last_request_at: Option<Instant>,
    mode: SamplingMode,
}

impl Default for PerfProcessFeed {
    fn default() -> Self {
        Self {
            sampler: ProcessSampler::default(),
            history: ProcessHistory::default(),
            origin: launch_origin(),
            revision: 0,
            last_sample_at: None,
            last_request_at: None,
            mode: SamplingMode::default(),
        }
    }
}

impl PerfProcessFeed {
    /// Creates a new idle feed with zero active leases.
    pub fn new() -> Self {
        Self::default()
    }

    /// Deterministic test feed that keeps real `ProcessSampler` lease refcounting without
    /// spawning the background OS memory worker thread inside `request_if_due`.
    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        Self {
            mode: SamplingMode::Manual,
            ..Self::default()
        }
    }

    /// Wraps an existing [`ProcessSampler`] with a fresh [`ProcessHistory`].
    pub fn from_sampler(sampler: ProcessSampler) -> Self {
        Self {
            sampler,
            ..Self::default()
        }
    }

    /// Overrides the monotonic launch origin used when projecting memory timestamps.
    #[inline]
    pub fn with_origin(mut self, origin: Instant) -> Self {
        self.origin = origin;
        self
    }

    /// Shared monotonic launch origin used when projecting memory timestamps.
    #[inline]
    pub fn origin(&self) -> Instant {
        self.origin
    }

    /// Shared [`ProcessSampler`] handle.
    #[inline]
    pub fn sampler(&self) -> &ProcessSampler {
        &self.sampler
    }

    /// Read-only view of the bounded shared [`ProcessHistory`].
    #[inline]
    pub fn history(&self) -> &ProcessHistory {
        &self.history
    }

    /// Mutable access to [`ProcessHistory`] (e.g. `set_export_recording`).
    #[inline]
    pub fn history_mut(&mut self) -> &mut ProcessHistory {
        &mut self.history
    }

    /// Number of currently active [`SamplingLease`] handles across all windows.
    #[inline]
    pub fn active_leases(&self) -> usize {
        self.sampler.active_leases()
    }

    /// Monotonic revision bumped whenever a new memory sample, rest reclaim, or clear is recorded.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Pushes a synthetic or externally read [`MemorySample`], deduplicating by timestamp.
    pub fn push_sample(&mut self, sample: MemorySample) -> bool {
        if self.last_sample_at.is_some_and(|prev| sample.at <= prev) {
            return false;
        }
        self.last_sample_at = Some(sample.at);
        self.history.push(sample);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Non-blocking copy of the sampler's latest completed read into [`ProcessHistory`].
    pub fn ingest_latest(&mut self) -> bool {
        let Some(sample) = self.sampler.latest() else {
            return false;
        };
        self.push_sample(sample)
    }

    /// Requests one off-thread memory sample at most once per [`MEMORY_SAMPLE_INTERVAL`].
    pub fn request_if_due(&mut self, lease: &SamplingLease, now: Instant) -> bool {
        if cfg!(target_arch = "wasm32") || self.mode != SamplingMode::Auto {
            return false;
        }
        let due = self
            .last_request_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MEMORY_SAMPLE_INTERVAL);
        if due {
            self.last_request_at = Some(now);
            lease.request();
            true
        } else {
            false
        }
    }

    /// Records a signed resident memory delta around a bracketed lifecycle rest reclaim.
    pub fn record_rest_reclaim(&mut self, at: Instant, before_rss: u64, after_rss: u64) {
        self.history.record_rest_reclaim(at, before_rss, after_rss);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Clears retained process history and resets sampling request cadence.
    pub fn clear(&mut self) {
        self.history.clear();
        self.last_sample_at = None;
        self.last_request_at = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Projects the current process history into an immutable [`ProcessMetrics`] using
    /// [`Self::origin`] (shared with [`launch_origin`] by default).
    pub fn metrics(&self) -> ProcessMetrics {
        ProcessMetrics::from_history_with_origin(&self.history, self.origin, self.revision)
    }
}
