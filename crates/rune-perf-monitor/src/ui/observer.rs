//! Per-window frame observer handle and shared multi-window process memory multiplexer.
//!
//! Multiple open windows share one [`PerfProcessFeed`] (`ProcessSampler` + `ProcessHistory`),
//! keeping the off-UI-thread memory worker subscribed only while at least one visible window is
//! un-frozen.

mod frame;
mod process;

pub use process::{MEMORY_SAMPLE_INTERVAL, PerfProcessFeed};

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use rune::time::Instant;
use rune::{FrameGate, Waker};

use crate::ui::PerfSpanEntry;
use crate::ui::dock::PerfLayout;
use crate::ui::memory_section::MemoryShapes;
use crate::ui::ring::{CeilState, LiveRing};
use crate::ui::snapshot::dur_ms;
use crate::ui::stage_section::StageShapes;
use crate::{
    FastPathsReport, HostAttribution, HostSpanHandle, HostSpanSummary, HostSpanTable,
    MonitorConfig, WindowMonitor, WindowSnapshot,
};

/// Mode-matched host sub-span summaries captured on panel publication and freeze.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PublishedHostSpans {
    pub has_table: bool,
    pub avg_spans: Vec<PerfSpanEntry<'static>>,
    pub avg_top_system: Option<(&'static str, u32)>,
    pub spike_spans: Vec<PerfSpanEntry<'static>>,
    pub spike_top_system: Option<(&'static str, u32)>,
}

/// Selects the active spike frame's exact sequence host spans matching `donut::pick_worst_spike`
/// (never falling back to a different frame's spans or rolling average spans).
fn pick_spike_host_spans(snap: &WindowSnapshot<'_>) -> Option<HostSpanSummary> {
    match (snap.held_peak(), snap.worst()) {
        (None, Some(_)) => snap.worst_host_spans(),
        (Some(_), None) => snap.held_peak_host_spans(),
        (Some(a), Some(b)) => {
            let aw = a.work.map(dur_ms).filter(|v| v.is_finite()).unwrap_or(-1.0);
            let bw = b.work.map(dur_ms).filter(|v| v.is_finite()).unwrap_or(-1.0);
            if bw > aw {
                snap.worst_host_spans()
            } else if aw > bw || a.stages.is_some() {
                snap.held_peak_host_spans()
            } else {
                snap.worst_host_spans()
            }
        }
        (None, None) => None,
    }
}

pub(crate) fn extract_published_host_spans(
    monitor: &WindowMonitor,
    at: Instant,
) -> Option<PublishedHostSpans> {
    let table = monitor.host_span_table();
    let snap = monitor.snapshot(at);
    let avg_summary = match snap
        .last_drawn_host_attribution()
        .or_else(|| monitor.last_host_attribution())
    {
        Some(HostAttribution::Available(sum)) => Some(sum),
        _ => None,
    };
    let spike_summary = pick_spike_host_spans(&snap);
    let has_table = !table.is_empty();
    if !has_table && avg_summary.is_none() && spike_summary.is_none() {
        return None;
    }
    let to_entries = |sum: Option<HostSpanSummary>| match sum {
        Some(s) => (
            PerfSpanEntry::from_host_summary(&s, &table),
            s.top_system.map(|name| (name, s.top_system_us)),
        ),
        None => (Vec::new(), None),
    };
    let (avg_spans, avg_top_system) = to_entries(avg_summary);
    let (spike_spans, spike_top_system) = to_entries(spike_summary);
    Some(PublishedHostSpans {
        has_table,
        avg_spans,
        avg_top_system,
        spike_spans,
        spike_top_system,
    })
}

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

/// Active frame work budget (ms) for live ceiling tracking: uses live display vsync when
/// `FrameEncoded::refresh_hz` has reported a positive finite refresh rate, else `work_budget`.
#[inline]
pub(crate) fn active_budget_ms(core: &MonitorCore) -> f32 {
    match core
        .monitor
        .display_hz()
        .filter(|hz| hz.is_finite() && *hz > 0.0)
    {
        Some(hz) => (1_000.0 / hz.round().clamp(1.0, 1_000.0)) as f32,
        None => dur_ms(core.config.work_budget) as f32,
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
    /// freeze instant while [`crate::Capture::Frozen`]).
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

    /// Most recently reported display refresh rate (Hz), if known.
    #[inline]
    pub fn display_hz(&self) -> Option<f64> {
        self.core.monitor.display_hz()
    }

    /// Converts the most recently available `Drawn` [`crate::HostSpanSummary`] into
    /// [`PerfSpanEntry`] rows suitable for [`super::PerfAttribution::spans`].
    pub fn recent_host_spans(&self) -> Vec<PerfSpanEntry<'static>> {
        match self
            .core
            .monitor
            .last_drawn_host_attribution()
            .or_else(|| self.core.monitor.last_host_attribution())
        {
            Some(HostAttribution::Available(summary)) => {
                PerfSpanEntry::from_host_summary(&summary, &self.core.monitor.host_span_table())
            }
            _ => Vec::new(),
        }
    }
}

/// Observer-owned passive `El::shape_with_rev` state for Column 2 (waterfall bars + hairline)
/// and Column 3 (memory sparkline + composition bar), scoped per docked full layout
/// (`BottomFull` vs `RightFull`) so simultaneous bottom/right views backed by one
/// [`PerfObserverHandle`] keep independent shape specs and revision cells while paint-time reads
/// stay decoupled from [`MonitorCore`]'s `RefCell`.
struct HudShapes {
    stages: [StageShapes; 2],
    memory: [MemoryShapes; 2],
}

impl HudShapes {
    fn new() -> Self {
        Self {
            stages: [StageShapes::new(), StageShapes::new()],
            memory: [MemoryShapes::new(), MemoryShapes::new()],
        }
    }

    #[inline]
    const fn slot(layout: PerfLayout) -> usize {
        if layout.is_right() { 1 } else { 0 }
    }
}

/// Cloneable UI-thread handle binding `App::on_frame_observation_when` directly to one window's
/// [`super::PerfPanelState`] and its passive `El::shape_with_rev` HUD vector charts.
#[derive(Clone)]
pub struct PerfObserverHandle {
    pub(super) core: Rc<RefCell<MonitorCore>>,
    drawn_gen: Rc<Cell<u64>>,
    hud_shapes: Rc<HudShapes>,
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
            hud_shapes: Rc::new(HudShapes::new()),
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

    /// Most recently reported display refresh rate (Hz), if known.
    pub fn display_hz(&self) -> Option<f64> {
        self.core.try_borrow().ok()?.monitor.display_hz()
    }

    /// Converts the most recently available `Drawn` [`crate::HostSpanSummary`] into
    /// [`PerfSpanEntry`] rows.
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

    /// Passive `El::shape_with_rev` state for Column 2's Budget Waterfall shapes in `layout`.
    #[inline]
    pub(crate) fn stage_shapes(&self, layout: PerfLayout) -> &StageShapes {
        &self.hud_shapes.stages[HudShapes::slot(layout)]
    }

    /// Passive `El::shape_with_rev` state for Column 3's memory sparkline and composition bar
    /// in `layout`.
    #[inline]
    pub(crate) fn memory_shapes(&self, layout: PerfLayout) -> &MemoryShapes {
        &self.hud_shapes.memory[HudShapes::slot(layout)]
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
}
