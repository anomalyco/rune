//! Per-window performance panel controller executing [`super::lifecycle::PanelEffect`] values from
//! [`super::lifecycle::step_lifecycle`].
//!
//! Zero idle overhead invariant: when hidden or dropped, [`PerfPanelState`] holds zero
//! [`SamplingLease`] handles, disables its [`FrameGate`], and schedules zero redraw wakes.

use std::any::TypeId;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::time::Instant;
use rune::{FrameGate, StateAccess, SurfaceCounts, Tx, TxHandler, WakeKey};
use rune_perf::live::CacheCounts;

use crate::ui::charts::StageMode;
use crate::ui::dock::PerfLayout;
use crate::ui::lifecycle::{CaptureLease, PanelEvent, PanelLifecycle};
use crate::ui::observer::{
    PerfObserverHandle, PerfProcessFeed, PublishedHostSpans, WakeSlot, WindowMonitorSnapshot,
};
use crate::ui::ring::LiveBar;
use crate::ui::snapshot::{PanelSnapshot, ProcessStatus};
use crate::ui::{PerfAction, PerfSpanEntry};
use crate::{
    Capture, CaptureExport, ConfigError, ExportMeta, FastPathsReport, HostAttribution,
    HostSpanHandle, HostSpanTable, MonitorConfig, ProcessHistory, SamplingLease, WindowMonitor,
    WindowSnapshot,
};

mod drive;

/// Keyed wake slot shared by trailing-flush and idle-settle deadlines.
pub const PERF_WAKE_KEY: WakeKey = WakeKey::new(0x7065_7266_5f77_616b);

/// Result returned by [`PerfPanelState::poll_with_clock`] for callers managing timers explicitly.
#[must_use = "apply wake_at/cancel_wake to Tx via PanelPollOutcome::apply_tx"]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanelPollOutcome {
    pub changed: bool,
    pub wake_at: Option<f64>,
    pub cancel_wake: bool,
}

impl PanelPollOutcome {
    /// Applies wake/cancel requests onto `tx` and returns `self.changed`.
    pub fn apply_tx(self, tx: &mut Tx) -> bool {
        if let Some(due) = self.wake_at {
            tx.wake_at_key(PERF_WAKE_KEY, due);
        } else if self.cancel_wake {
            tx.cancel_wake(PERF_WAKE_KEY);
        }
        self.changed
    }
}

trait ActionCallbackOps: 'static {
    fn call(&self, state: StateAccess<'_>, action: PerfAction, tx: &mut Tx);
}

const _: Option<&dyn ActionCallbackOps> = None;

struct TypedActionCallback<S: 'static, F> {
    callback: F,
    _state: PhantomData<fn(&mut S)>,
}

impl<S: 'static, F: Fn(&mut S, PerfAction, &mut Tx) + 'static> ActionCallbackOps
    for TypedActionCallback<S, F>
{
    fn call(&self, state: StateAccess<'_>, action: PerfAction, tx: &mut Tx) {
        (self.callback)(state.downcast::<S>(), action, tx);
    }
}

fn assert_state_is<S: 'static>(state: StateAccess<'_>) {
    state.downcast::<S>();
}

#[derive(Clone, Copy)]
struct StateGuard {
    type_id: TypeId,
    assert_state: fn(StateAccess<'_>),
}

struct ActionEntry {
    guard: StateGuard,
    callback: Rc<dyn ActionCallbackOps>,
}

/// Type-erased indirection slot owned by [`PerfPanelState`] holding the latest `on_action`
/// callback passed to [`super::PerfPanel::view`], so memoized column and dock buttons always
/// invoke the current closure without invalidating cached subtrees.
#[derive(Clone, Default)]
pub(crate) struct ActionSink {
    slot: Rc<RefCell<Option<ActionEntry>>>,
}

impl ActionSink {
    #[inline]
    pub(crate) fn set<S: 'static>(
        &self,
        on_action: impl Fn(&mut S, PerfAction, &mut Tx) + 'static,
    ) {
        self.set_erased(ActionEntry {
            guard: StateGuard {
                type_id: TypeId::of::<S>(),
                assert_state: assert_state_is::<S>,
            },
            callback: Rc::new(TypedActionCallback::<S, _> {
                callback: on_action,
                _state: PhantomData,
            }),
        });
    }

    #[inline(never)]
    fn set_erased(&self, entry: ActionEntry) {
        let old = self.slot.borrow_mut().replace(entry);
        drop(old);
    }

    #[inline]
    pub(crate) fn clear(&self) {
        let old = self.slot.try_borrow_mut().ok().and_then(|mut slot| slot.take());
        drop(old);
    }

    #[inline(never)]
    fn dispatch(
        &self,
        expected: Option<StateGuard>,
        mut state: StateAccess<'_>,
        action: PerfAction,
        tx: &mut Tx,
    ) {
        let Some(expected) = expected else {
            return;
        };
        (expected.assert_state)(state.reborrow());
        let cb = self.slot.borrow().as_ref().and_then(|entry| {
            (entry.guard.type_id == expected.type_id).then(|| Rc::clone(&entry.callback))
        });
        if let Some(cb) = cb {
            cb.call(state, action, tx);
        }
    }

    #[inline(never)]
    pub(crate) fn press_handler(&self, action: PerfAction) -> TxHandler {
        let sink = self.clone();
        let expected = self.slot.borrow().as_ref().map(|entry| entry.guard);
        TxHandler::from_erased(move |state: StateAccess<'_>, tx: &mut Tx| {
            sink.dispatch(expected, state, action, tx);
        })
    }

    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Rc::as_ptr(&self.slot).addr()
    }
}

/// Per-window performance monitor UI state.
///
/// Dropping `PerfPanelState` immediately disables its [`FrameGate`] and releases its
/// [`SamplingLease`], guaranteeing zero lingering background timers or worker threads.
pub struct PerfPanelState {
    observer: PerfObserverHandle,
    action_sink: ActionSink,
    lifecycle: PanelLifecycle,
    fast_paths: Option<Rc<FastPathsReport>>,
    host_spans: Option<Rc<PublishedHostSpans>>,
    lease: Option<SamplingLease>,
    wake_slot: WakeSlot,
    layout: PerfLayout,
    stage_mode: StageMode,
}

impl Drop for PerfPanelState {
    fn drop(&mut self) {
        self.lease = None;
        self.action_sink.clear();
        if let Ok(mut core) = self.observer.core.try_borrow_mut() {
            core.monitor.set_visible(false);
        }
    }
}

impl Default for PerfPanelState {
    fn default() -> Self {
        Self::new(MonitorConfig::default()).unwrap_or_else(|err| {
            unreachable!("MonitorConfig::default() must always be valid: {err:?}")
        })
    }
}

impl PerfPanelState {
    /// Creates a hidden performance panel state validated against `config`.
    pub fn new(config: MonitorConfig) -> Result<Self, ConfigError> {
        let monitor = WindowMonitor::new(config)?;
        Ok(Self {
            observer: PerfObserverHandle::from_monitor(config, monitor),
            action_sink: ActionSink::default(),
            lifecycle: PanelLifecycle::default(),
            fast_paths: None,
            host_spans: None,
            lease: None,
            wake_slot: WakeSlot::Synced,
            layout: PerfLayout::default(),
            stage_mode: StageMode::default(),
        })
    }

    /// Builder setting the initial docked [`PerfLayout`].
    #[inline]
    pub fn with_layout(mut self, layout: PerfLayout) -> Self {
        self.layout = layout;
        self
    }

    #[inline]
    fn with_monitor<R>(&self, f: impl FnOnce(&mut WindowMonitor) -> R) -> R {
        f(&mut self.observer.core.borrow_mut().monitor)
    }

    /// Builder attaching an allowlisted [`HostSpanTable`] for sub-span attribution.
    pub fn with_host_span_table(self, table: HostSpanTable) -> Self {
        self.with_monitor(|m| m.set_host_span_table(table));
        self
    }

    /// Builder overriding the monotonic launch origin used for projected frame `at_ms` values.
    pub fn with_origin(self, origin: Instant) -> Self {
        self.observer.core.borrow_mut().origin = origin;
        self
    }

    /// Cloneable UI-thread handle to register with `App::on_frame_observation_when`.
    #[inline]
    pub fn observer(&self) -> PerfObserverHandle {
        self.observer.clone()
    }

    #[inline]
    pub(crate) fn action_sink(&self) -> ActionSink {
        self.action_sink.clone()
    }

    /// Cloneable [`FrameGate`] for this window.
    #[inline]
    pub fn gate(&self) -> FrameGate {
        self.observer.gate()
    }

    /// Cloneable zero-allocation [`HostSpanHandle`] for this window.
    #[inline]
    pub fn host_spans(&self) -> HostSpanHandle {
        self.observer.host_spans()
    }

    /// Current explicit [`PanelLifecycle`] state.
    #[inline]
    pub fn lifecycle(&self) -> &PanelLifecycle {
        &self.lifecycle
    }

    /// Returns `true` when the panel is currently visible or showing a seeded preview.
    #[inline]
    pub fn is_visible(&self) -> bool {
        !matches!(self.lifecycle, PanelLifecycle::Hidden { .. })
    }

    /// Returns `true` while this window currently owns an active [`SamplingLease`].
    #[inline]
    pub fn has_active_lease(&self) -> bool {
        self.lease.is_some()
    }

    /// Returns `true` while visible and still in the `250 ms` warmup publication phase.
    #[inline]
    pub fn is_warming(&self) -> bool {
        matches!(&self.lifecycle, PanelLifecycle::Visible { published, .. } if published.is_warming())
    }

    /// Returns `true` while visible and in the `1000 ms` steady publication phase.
    #[inline]
    pub fn is_steady(&self) -> bool {
        matches!(&self.lifecycle, PanelLifecycle::Visible { published, .. } if published.is_steady())
    }

    /// Returns `true` when capture is currently frozen.
    pub fn is_frozen(&self) -> bool {
        match &self.lifecycle {
            PanelLifecycle::Seeded { snapshot, .. } => snapshot.window.capture == Capture::Frozen,
            _ => self
                .observer
                .core
                .try_borrow()
                .is_ok_and(|c| c.monitor.frozen_at().is_some()),
        }
    }

    /// Returns `true` when a live bar chart may use passive `El::shape_with_rev`.
    pub(crate) fn allows_live_bars(&self) -> bool {
        matches!(self.lifecycle, PanelLifecycle::Visible { .. }) && !self.is_frozen()
    }

    /// Current docked layout.
    #[inline]
    pub fn layout(&self) -> PerfLayout {
        self.layout
    }

    /// Sets the docked layout.
    #[inline]
    pub fn set_layout(&mut self, layout: PerfLayout) {
        self.layout = layout;
    }

    /// Current stage attribution mode (`Avg` or `Spike`).
    #[inline]
    pub fn stage_mode(&self) -> StageMode {
        self.stage_mode
    }

    /// Sets the stage attribution mode (`Avg` or `Spike`).
    #[inline]
    pub fn set_stage_mode(&mut self, mode: StageMode) {
        self.stage_mode = mode;
    }

    /// Monotonic publication revision (`0` before the first visible snapshot).
    pub fn pub_rev(&self) -> u64 {
        match &self.lifecycle {
            PanelLifecycle::Hidden { counters, .. } | PanelLifecycle::Visible { counters, .. } => {
                counters.pub_rev
            }
            PanelLifecycle::Seeded { pub_rev, .. } => *pub_rev,
        }
    }

    /// Active Y-axis ceiling rung in milliseconds.
    pub fn ceil_ms(&self) -> f32 {
        self.observer.core.borrow().ceil_state.rung_ms()
    }

    /// Returns a copy of retained [`LiveRing`] bars in oldest-to-newest order.
    pub fn live_ring_bars(&self) -> Vec<LiveBar> {
        self.observer.core.borrow().live_ring.to_vec()
    }

    /// Copies retained [`LiveRing`] bars into `dst` with zero heap allocation.
    pub fn copy_live_ring_into(&self, dst: &mut crate::ui::ring::LiveRing) {
        self.observer.core.borrow().live_ring.copy_into(dst);
    }

    /// Returns `true` when displaying a deterministic seeded preview snapshot.
    #[inline]
    pub fn is_seeded(&self) -> bool {
        matches!(self.lifecycle, PanelLifecycle::Seeded { .. })
    }

    /// Shared monotonic launch-origin timestamp for aligned frame and memory `at_ms` values.
    #[inline]
    pub fn launch_origin(&self) -> Instant {
        self.observer.launch_origin()
    }

    #[inline]
    fn if_live<T>(&self, f: impl FnOnce() -> Option<T>) -> Option<T> {
        (!self.is_seeded()).then(f).flatten()
    }

    /// Borrows a read-only [`WindowMonitorSnapshot`] evaluated at `at` (`None` when seeded).
    pub fn window_snapshot(&self, at: Instant) -> Option<WindowMonitorSnapshot<'_>> {
        self.if_live(|| self.observer.window_snapshot(at))
    }

    /// Invokes `f` with a zero-clone [`WindowSnapshot`] and launch origin (`None` when seeded).
    pub fn with_window_snapshot<R>(
        &self,
        at: Instant,
        f: impl FnOnce(&WindowSnapshot<'_>, Instant) -> R,
    ) -> Option<R> {
        self.if_live(|| self.observer.with_window_snapshot(at, f))
    }

    /// Most recently drained [`HostAttribution`] (`None` when seeded or unavailable).
    pub fn last_host_attribution(&self) -> Option<HostAttribution> {
        self.if_live(|| self.observer.last_host_attribution())
    }

    /// Live host sub-span rows converted for [`super::PerfAttribution::spans`] (empty when seeded).
    pub fn recent_host_spans(&self) -> Vec<PerfSpanEntry<'static>> {
        self.if_live(|| Some(self.observer.recent_host_spans()))
            .unwrap_or_default()
    }

    /// Most recently reported display refresh rate (Hz) (`None` when seeded or unknown).
    pub fn display_hz(&self) -> Option<f64> {
        self.if_live(|| self.observer.display_hz())
    }

    pub(crate) fn published_host_spans(&self) -> Option<&PublishedHostSpans> {
        self.host_spans.as_deref()
    }

    /// Most recently published fast-path counter aggregate on this panel's publication cadence.
    pub fn fast_paths(&self) -> Option<FastPathsReport> {
        self.fast_paths.as_deref().copied()
    }

    /// Most recently published immutable [`PanelSnapshot`], if any.
    pub fn snapshot(&self) -> Option<Rc<PanelSnapshot>> {
        match &self.lifecycle {
            PanelLifecycle::Hidden { retained, .. } => retained.clone(),
            PanelLifecycle::Visible { published, .. } => published.snapshot().cloned(),
            PanelLifecycle::Seeded { snapshot, .. } => Some(Rc::clone(snapshot)),
        }
    }

    /// Enables or disables the lazily allocated export frame ring on the underlying monitor.
    pub fn set_export_recording(&mut self, active: bool) {
        self.with_monitor(|m| m.set_export_recording(active));
    }

    /// Drops the export frame ring and idle host-span scratch to reclaim heap memory immediately.
    pub fn release_export_ring(&mut self) {
        self.with_monitor(WindowMonitor::release_export_ring);
    }

    /// Opens the panel, enables the [`FrameGate`], acquires a [`SamplingLease`] (unless frozen),
    /// and publishes the initial snapshot.
    pub fn show(
        &mut self,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
    ) -> PanelPollOutcome {
        self.poll_displayed(true, feed, now, clock, true)
    }

    /// Sets panel visibility (`true` opens via [`Self::show`]; `false` hides and drops leases).
    pub fn set_visible(
        &mut self,
        visible: bool,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
    ) -> PanelPollOutcome {
        if visible {
            return self.show(feed, now, clock);
        }
        let changed = self.is_visible();
        self.hide(Some(feed.history()));
        PanelPollOutcome {
            changed,
            wake_at: None,
            cancel_wake: self.take_cancel_wake(),
        }
    }

    /// Hides the panel immediately, dropping any active [`SamplingLease`] and disabling the gate.
    pub fn hide(&mut self, history: Option<&ProcessHistory>) {
        let needs_history = matches!(
            self.lifecycle,
            PanelLifecycle::Visible {
                capture_lease: CaptureLease::Frozen {
                    retained_history: None,
                    ..
                },
                ..
            }
        );
        let fallback_history = needs_history
            .then(|| history.cloned().map(Box::new))
            .flatten();
        self.action_sink.clear();
        self.step_non_publish(PanelEvent::Hide { fallback_history }, None);
    }

    /// Closes the panel immediately, dropping leases, disabling the gate, and freeing retained
    /// process history.
    pub fn close(&mut self) {
        self.fast_paths = None;
        self.host_spans = None;
        self.action_sink.clear();
        self.step_non_publish(PanelEvent::Close, None);
    }

    /// Convenience wrapper around [`Self::poll_with_clock`] applying wake/cancel effects to `tx`.
    pub fn poll(
        &mut self,
        feed: &mut PerfProcessFeed,
        tx: &mut Tx,
        now: Instant,
        app_changed: bool,
    ) -> bool {
        self.poll_with_clock(feed, now, tx.clock(), app_changed)
            .apply_tx(tx)
    }

    /// Advances warmup/steady publication, trailing-flush/idle-settle timers, and 1 Hz process
    /// memory polling while visible. When hidden, performs zero sampling and schedules zero wakes.
    pub fn poll_with_clock(
        &mut self,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
        app_changed: bool,
    ) -> PanelPollOutcome {
        self.poll_displayed(self.is_visible(), feed, now, clock, app_changed)
    }

    /// Forwards a real lifecycle rest signal (`App::on_rest`). Never schedules a redraw wake.
    pub fn on_rest(&mut self, at: Instant, tx: Option<&mut Tx>) {
        self.step_non_publish(PanelEvent::Rest, Some(at));
        if let Some(tx) = tx
            && self.take_cancel_wake()
        {
            tx.cancel_wake(PERF_WAKE_KEY);
        }
    }

    /// Feeds coarse presentation totals from [`rune::SurfaceStats::read`].
    pub fn surface(&mut self, at: Instant, totals: SurfaceCounts) {
        self.with_monitor(|m| m.surface(at, totals));
    }

    /// Accumulates host-defined cache hit/miss counts into slot `0..crate::APP_CACHE_SLOTS`.
    pub fn record_cache(&mut self, slot: usize, counts: CacheCounts) {
        self.with_monitor(|m| m.record_cache(slot, counts));
    }

    /// Applies built-in UI state intents, returning `Some(action)` for host-owned copy/export actions.
    pub fn apply_action(
        &mut self,
        action: PerfAction,
        at: Instant,
        feed: &PerfProcessFeed,
    ) -> Option<PerfAction> {
        match action {
            PerfAction::SetLayout(layout) => self.layout = layout,
            PerfAction::SetStageMode(mode) => self.stage_mode = mode,
            PerfAction::Control(cmd) => self.control(cmd, at, feed),
            PerfAction::Close => self.close(),
            PerfAction::CopySummary | PerfAction::ExportTrace => return Some(action),
        }
        None
    }

    /// Installs a deterministic frozen [`PanelSnapshot`] for headless snapshots or stories.
    ///
    /// Releases any active [`SamplingLease`], disables the [`FrameGate`], and cancels wakes.
    pub fn install_seeded(&mut self, snapshot: Rc<PanelSnapshot>) {
        self.install_seeded_with_fast_paths(snapshot, None);
    }

    /// Installs a deterministic frozen [`PanelSnapshot`] with an optional [`FastPathsReport`].
    pub fn install_seeded_with_fast_paths(
        &mut self,
        snapshot: Rc<PanelSnapshot>,
        fast_paths: Option<FastPathsReport>,
    ) {
        self.fast_paths = fast_paths.map(Rc::new);
        self.host_spans = None;
        self.step_non_publish(PanelEvent::InstallSeeded(snapshot), None);
    }

    /// Captures an owned `rune.perf.v1` [`CaptureExport`] at `rune::time::now()`.
    pub fn capture_export(&self, meta: ExportMeta, feed: &PerfProcessFeed) -> CaptureExport {
        self.capture_export_at(rune::time::now(), meta, feed)
    }

    /// Deterministic-clock variant of [`Self::capture_export`].
    pub fn capture_export_at(
        &self,
        at: Instant,
        meta: ExportMeta,
        feed: &PerfProcessFeed,
    ) -> CaptureExport {
        let retained_hist = match &self.lifecycle {
            PanelLifecycle::Visible {
                capture_lease:
                    CaptureLease::Frozen {
                        retained_history, ..
                    },
                ..
            }
            | PanelLifecycle::Hidden {
                retained_history, ..
            } => retained_history.as_deref(),
            _ => None,
        };
        let history = retained_hist.unwrap_or_else(|| feed.history());
        let status = if cfg!(target_arch = "wasm32") {
            ProcessStatus::Unsupported
        } else if history.samples().next().is_some() {
            ProcessStatus::Available
        } else {
            ProcessStatus::Waiting
        };
        self.observer.core.borrow().monitor.capture_export_at(
            at,
            meta,
            Some(history),
            status.as_str(),
        )
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
