//! Per-window performance panel controller executing [`PanelEffect`] values from
//! [`super::lifecycle::step_lifecycle`].
//!
//! Zero idle overhead invariant: when hidden or dropped, [`PerfPanelState`] holds zero
//! [`SamplingLease`] handles, disables its [`FrameGate`], and schedules zero redraw wakes.

use std::rc::Rc;

use rune::machine::Effects;
use rune::time::Instant;
use rune::{FrameGate, SurfaceCounts, Tx, WakeKey};
use rune_perf::live::CacheCounts;

use crate::ui::charts::StageMode;
use crate::ui::dock::PerfLayout;
use crate::ui::lifecycle::{CaptureLease, PanelEffect, PanelEvent, PanelLifecycle, step_lifecycle};
use crate::ui::observer::{
    PerfObserverHandle, PerfProcessFeed, SelfDraw, WakeSlot, WindowMonitorSnapshot,
};
use crate::ui::ring::{CeilEvent, LiveBar, base_ceil_for_budget, step_ceil};
use crate::ui::snapshot::{PanelSnapshot, ProcessStatus, dur_ms, project_snapshot_with_origin};
use crate::ui::{PerfAction, PerfSpanEntry};
use crate::{
    Capture, CaptureExport, ConfigError, Control, ExportMeta, HostAttribution, HostSpanHandle,
    HostSpanTable, MonitorConfig, ProcessHistory, SamplingLease, WindowMonitor, WindowSnapshot,
};

/// Keyed wake slot shared by trailing-flush and idle-settle deadlines so re-arming replaces the
/// prior deadline in place and hiding, freezing, or idling cancels cleanly without orphaned wakes.
pub const PERF_WAKE_KEY: WakeKey = WakeKey::new(0x7065_7266_5f77_616b);

/// Result returned by [`PerfPanelState::poll_with_clock`] for callers managing timers explicitly.
#[must_use = "apply wake_at/cancel_wake to Tx via PanelPollOutcome::apply_tx"]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanelPollOutcome {
    /// Whether visible panel snapshot state changed and requires a view rebuild.
    pub changed: bool,
    /// Optional keyed wake deadline (`Tx::wake_at_key(PERF_WAKE_KEY, due)`).
    pub wake_at: Option<f64>,
    /// Whether any prior [`PERF_WAKE_KEY`] wake must be cancelled (`Tx::cancel_wake`).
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

/// Per-window performance monitor UI state.
///
/// Dropping `PerfPanelState` immediately disables its [`FrameGate`] and releases its
/// [`SamplingLease`], guaranteeing zero lingering background timers or worker threads.
pub struct PerfPanelState {
    observer: PerfObserverHandle,
    lifecycle: PanelLifecycle,
    lease: Option<SamplingLease>,
    wake_slot: WakeSlot,
    layout: PerfLayout,
    stage_mode: StageMode,
}

impl Drop for PerfPanelState {
    fn drop(&mut self) {
        self.lease = None;
        if let Ok(mut core) = self.observer.core.try_borrow_mut() {
            core.monitor.set_visible(false);
        }
    }
}

impl Default for PerfPanelState {
    fn default() -> Self {
        let config = MonitorConfig::default();
        let monitor = match WindowMonitor::new(config) {
            Ok(m) => m,
            Err(err) => {
                #[allow(clippy::unreachable)]
                {
                    unreachable!("MonitorConfig::default() must always be valid: {err:?}");
                }
            }
        };
        Self {
            observer: PerfObserverHandle::from_monitor(config, monitor),
            lifecycle: PanelLifecycle::default(),
            lease: None,
            wake_slot: WakeSlot::Synced,
            layout: PerfLayout::default(),
            stage_mode: StageMode::default(),
        }
    }
}

impl PerfPanelState {
    /// Creates a hidden performance panel state validated against `config`.
    ///
    /// Starts with zero active leases, disabled [`FrameGate`], and [`PerfLayout::BottomTape`].
    pub fn new(config: MonitorConfig) -> Result<Self, ConfigError> {
        let monitor = WindowMonitor::new(config)?;
        Ok(Self {
            observer: PerfObserverHandle::from_monitor(config, monitor),
            lifecycle: PanelLifecycle::default(),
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

    /// Builder attaching an allowlisted [`HostSpanTable`] for sub-span attribution.
    pub fn with_host_span_table(self, table: HostSpanTable) -> Self {
        self.observer
            .core
            .borrow_mut()
            .monitor
            .set_host_span_table(table);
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
        if let PanelLifecycle::Seeded { snapshot, .. } = &self.lifecycle {
            return snapshot.window.capture == Capture::Frozen;
        }
        self.observer
            .core
            .try_borrow()
            .is_ok_and(|c| c.monitor.frozen_at().is_some())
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

    /// Borrows a read-only [`WindowMonitorSnapshot`] evaluated at `at` (`None` when seeded).
    pub fn window_snapshot(&self, at: Instant) -> Option<WindowMonitorSnapshot<'_>> {
        (!self.is_seeded()).then(|| self.observer.window_snapshot(at)).flatten()
    }

    /// Invokes `f` with a zero-clone [`WindowSnapshot`] and launch origin (`None` when seeded).
    pub fn with_window_snapshot<R>(&self, at: Instant, f: impl FnOnce(&WindowSnapshot<'_>, Instant) -> R) -> Option<R> {
        (!self.is_seeded()).then(|| self.observer.with_window_snapshot(at, f)).flatten()
    }

    /// Most recently drained [`HostAttribution`] (`None` when seeded or unavailable).
    pub fn last_host_attribution(&self) -> Option<HostAttribution> {
        (!self.is_seeded()).then(|| self.observer.last_host_attribution()).flatten()
    }

    /// Live host sub-span rows converted for [`super::PerfAttribution::spans`] (empty when seeded).
    pub fn recent_host_spans(&self) -> Vec<PerfSpanEntry<'static>> {
        if self.is_seeded() { Vec::new() } else { self.observer.recent_host_spans() }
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
        self.observer
            .core
            .borrow_mut()
            .monitor
            .set_export_recording(active);
    }

    /// Drops the export frame ring and idle host-span scratch to reclaim heap memory immediately.
    pub fn release_export_ring(&mut self) {
        self.observer
            .core
            .borrow_mut()
            .monitor
            .release_export_ring();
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
            self.show(feed, now, clock)
        } else {
            let was_visible = self.is_visible();
            self.hide(Some(feed.history()));
            let cancel = self.wake_slot == WakeSlot::CancelPending;
            self.wake_slot = WakeSlot::Synced;
            PanelPollOutcome {
                changed: was_visible,
                wake_at: None,
                cancel_wake: cancel,
            }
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
        let fallback_history = if needs_history {
            history.cloned().map(Box::new)
        } else {
            None
        };
        let fx = step_lifecycle(&mut self.lifecycle, PanelEvent::Hide { fallback_history });
        self.run_non_publish_effects(fx, None);
    }

    /// Closes the panel immediately, dropping leases, disabling the gate, and freeing retained
    /// process history.
    pub fn close(&mut self) {
        let fx = step_lifecycle(&mut self.lifecycle, PanelEvent::Close);
        self.run_non_publish_effects(fx, None);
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
        let displayed = self.is_visible();
        self.poll_displayed(displayed, feed, now, clock, app_changed)
    }

    fn poll_displayed(
        &mut self,
        displayed: bool,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
        app_changed: bool,
    ) -> PanelPollOutcome {
        if matches!(self.lifecycle, PanelLifecycle::Seeded { .. }) {
            return PanelPollOutcome::default();
        }
        let mut outcome = PanelPollOutcome::default();
        if self.wake_slot == WakeSlot::CancelPending {
            self.wake_slot = WakeSlot::Synced;
            outcome.cancel_wake = true;
        }
        if !displayed && matches!(self.lifecycle, PanelLifecycle::Hidden { .. }) {
            return outcome;
        }

        let (capture, raw_gen, ceil_ms) = {
            let core = self.observer.core.borrow();
            (
                core.monitor.snapshot(now).capture(),
                core.raw_gen,
                core.ceil_state.rung_ms(),
            )
        };
        if capture != Capture::Frozen
            && let Some(lease) = &self.lease
        {
            feed.ingest_latest();
            feed.request_if_due(lease, now);
        }
        let needs_frozen_fallback = match &self.lifecycle {
            PanelLifecycle::Visible {
                capture_lease: CaptureLease::Live,
                ..
            } => capture == Capture::Frozen,
            PanelLifecycle::Hidden {
                retained,
                retained_history,
                ..
            } => {
                displayed
                    && capture == Capture::Frozen
                    && (retained.is_none() || retained_history.is_none())
            }
            PanelLifecycle::Visible {
                capture_lease: CaptureLease::Frozen { .. },
                ..
            }
            | PanelLifecycle::Seeded { .. } => false,
        };
        let fallback_process = needs_frozen_fallback.then(|| feed.metrics());
        let fallback_history = needs_frozen_fallback.then(|| Box::new(feed.history().clone()));

        let fx = step_lifecycle(
            &mut self.lifecycle,
            PanelEvent::Poll {
                displayed,
                app_changed,
                clock,
                now,
                capture,
                raw_gen,
                ceil_ms,
                proc_rev: feed.revision(),
                fallback_process,
                fallback_history,
            },
        );
        self.run_poll_effects(fx, feed, now, clock, &mut outcome);
        outcome
    }

    /// Forwards a real lifecycle rest signal (`App::on_rest`). Never schedules a redraw wake.
    pub fn on_rest(&mut self, at: Instant, tx: Option<&mut Tx>) {
        let fx = step_lifecycle(&mut self.lifecycle, PanelEvent::Rest);
        self.run_non_publish_effects(fx, Some(at));
        if let Some(tx) = tx
            && self.wake_slot == WakeSlot::CancelPending
        {
            self.wake_slot = WakeSlot::Synced;
            tx.cancel_wake(PERF_WAKE_KEY);
        }
    }

    /// Feeds coarse presentation totals from [`rune::SurfaceStats::read`].
    pub fn surface(&mut self, at: Instant, totals: SurfaceCounts) {
        self.observer.core.borrow_mut().monitor.surface(at, totals);
    }

    /// Accumulates host-defined cache hit/miss counts into slot `0..crate::APP_CACHE_SLOTS`.
    pub fn record_cache(&mut self, slot: usize, counts: CacheCounts) {
        self.observer
            .core
            .borrow_mut()
            .monitor
            .record_cache(slot, counts);
    }

    /// Applies an explicit capture [`Control`] command (`Arm`, `Freeze`, `Resume`, `Clear`).
    ///
    /// Releases the [`SamplingLease`] immediately on [`Control::Freeze`] and re-acquires it on
    /// [`Control::Resume`] / [`Control::Arm`] while visible.
    pub fn control(&mut self, cmd: Control, at: Instant, feed: &PerfProcessFeed) {
        let capture_after = {
            let mut core = self.observer.core.borrow_mut();
            core.monitor.control(cmd, at);
            if cmd == Control::Clear {
                let base = base_ceil_for_budget(dur_ms(core.config.work_budget) as f32);
                core.live_ring.clear();
                step_ceil(&mut core.ceil_state, CeilEvent::Clear { base_ceil: base });
                self.observer.reset_live_chart_pace(&mut core);
            } else if cmd == Control::Resume {
                self.observer.reset_live_chart_pace(&mut core);
            }
            core.raw_gen = core.raw_gen.wrapping_add(1);
            core.monitor.snapshot(at).capture()
        };
        let entering_frozen = capture_after == Capture::Frozen
            && matches!(
                self.lifecycle,
                PanelLifecycle::Visible {
                    capture_lease: CaptureLease::Live,
                    ..
                }
            );
        let fallback_process = entering_frozen.then(|| feed.metrics());
        let fallback_history = entering_frozen.then(|| Box::new(feed.history().clone()));
        let fx = step_lifecycle(
            &mut self.lifecycle,
            PanelEvent::ControlApplied {
                capture_after,
                fallback_process,
                fallback_history,
            },
        );
        for effect in fx {
            match effect {
                PanelEffect::DropLease => {
                    self.lease = None;
                    self.observer.core.borrow_mut().self_draw = SelfDraw::Normal;
                }
                PanelEffect::AcquireLease => {
                    if self.lease.is_none() {
                        self.lease = Some(feed.sampler().subscribe());
                    }
                }
                PanelEffect::SetGateVisible(vis) => {
                    let mut core = self.observer.core.borrow_mut();
                    core.monitor.set_visible(vis);
                    if !vis {
                        core.self_draw = SelfDraw::Normal;
                    }
                }
                PanelEffect::CancelWake => self.wake_slot = WakeSlot::CancelPending,
                _ => {}
            }
        }
    }

    /// Applies built-in UI state intents (`SetLayout`, `SetStageMode`, `Control`, `Close`).
    ///
    /// Returns `Some(action)` for host-owned intents ([`PerfAction::CopySummary`] and
    /// [`PerfAction::ExportTrace`]) so the host drives its own clipboard and file save dialogs.
    pub fn apply_action(
        &mut self,
        action: PerfAction,
        at: Instant,
        feed: &PerfProcessFeed,
    ) -> Option<PerfAction> {
        match action {
            PerfAction::SetLayout(layout) => {
                self.layout = layout;
                None
            }
            PerfAction::SetStageMode(mode) => {
                self.stage_mode = mode;
                None
            }
            PerfAction::Control(cmd) => {
                self.control(cmd, at, feed);
                None
            }
            PerfAction::Close => {
                self.close();
                None
            }
            PerfAction::CopySummary | PerfAction::ExportTrace => Some(action),
        }
    }

    /// Installs a deterministic frozen [`PanelSnapshot`] for headless snapshots or stories.
    ///
    /// Releases any active [`SamplingLease`], disables the [`FrameGate`], and cancels wakes.
    pub fn install_seeded(&mut self, snapshot: Rc<PanelSnapshot>) {
        let fx = step_lifecycle(&mut self.lifecycle, PanelEvent::InstallSeeded(snapshot));
        self.run_non_publish_effects(fx, None);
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
            ProcessStatus::Unsupported.as_str()
        } else if history.samples().next().is_some() {
            ProcessStatus::Available.as_str()
        } else {
            ProcessStatus::Waiting.as_str()
        };
        self.observer
            .core
            .borrow()
            .monitor
            .capture_export_at(at, meta, Some(history), status)
    }

    fn run_non_publish_effects(&mut self, fx: Effects<PanelEffect>, rest_at: Option<Instant>) {
        for effect in fx {
            match effect {
                PanelEffect::SetGateVisible(vis) => {
                    let mut core = self.observer.core.borrow_mut();
                    core.monitor.set_visible(vis);
                    if !vis {
                        core.self_draw = SelfDraw::Normal;
                    }
                }
                PanelEffect::DropLease => {
                    self.lease = None;
                    self.observer.core.borrow_mut().self_draw = SelfDraw::Normal;
                }
                PanelEffect::NoteRest => {
                    if let Some(at) = rest_at {
                        self.observer.core.borrow_mut().monitor.rest(at);
                    }
                }
                PanelEffect::CancelWake => {
                    self.wake_slot = WakeSlot::CancelPending;
                }
                PanelEffect::AcquireLease
                | PanelEffect::Publish { .. }
                | PanelEffect::WakeAt(_)
                | PanelEffect::SuppressNextSelfDraw => {}
            }
        }
    }

    fn run_poll_effects(
        &mut self,
        fx: Effects<PanelEffect>,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
        outcome: &mut PanelPollOutcome,
    ) {
        for effect in fx {
            match effect {
                PanelEffect::SetGateVisible(vis) => {
                    let mut core = self.observer.core.borrow_mut();
                    core.monitor.set_visible(vis);
                    if !vis {
                        core.self_draw = SelfDraw::Normal;
                    }
                }
                PanelEffect::AcquireLease => {
                    if self.lease.is_none() {
                        let lease = feed.sampler().subscribe();
                        feed.request_if_due(&lease, now);
                        self.lease = Some(lease);
                    }
                }
                PanelEffect::DropLease => {
                    self.lease = None;
                    self.observer.core.borrow_mut().self_draw = SelfDraw::Normal;
                }
                PanelEffect::WakeAt(due) => {
                    outcome.wake_at = Some(due);
                    outcome.cancel_wake = false;
                }
                PanelEffect::CancelWake => {
                    if outcome.wake_at.is_none() {
                        outcome.cancel_wake = true;
                    }
                }
                PanelEffect::SuppressNextSelfDraw => {
                    self.observer.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted;
                }
                PanelEffect::NoteRest => {
                    self.observer.core.borrow_mut().monitor.rest(now);
                }
                PanelEffect::Publish {
                    next_win_rev,
                    has_new_win,
                    settle_due,
                    only_settle,
                    self_only_draw,
                } => {
                    let process = match &self.lifecycle {
                        PanelLifecycle::Visible {
                            capture_lease:
                                CaptureLease::Frozen {
                                    retained_process, ..
                                },
                            ..
                        } => retained_process.clone(),
                        _ => feed.metrics(),
                    };
                    let (snap, raw_gen) = {
                        let core = self.observer.core.borrow();
                        let s = project_snapshot_with_origin(
                            &core.monitor,
                            now,
                            core.origin,
                            next_win_rev,
                            core.ceil_state.rung_ms(),
                            process,
                        );
                        (Rc::new(s), core.raw_gen)
                    };
                    if only_settle
                        && let PanelLifecycle::Visible { published, .. } = &self.lifecycle
                        && published
                            .snapshot()
                            .is_some_and(|prev| prev.window.activity == snap.window.activity)
                    {
                        let settle_fx =
                            step_lifecycle(&mut self.lifecycle, PanelEvent::SettleNoChange);
                        self.apply_post_publish_effects(settle_fx, outcome);
                        continue;
                    }
                    let pub_fx = step_lifecycle(
                        &mut self.lifecycle,
                        PanelEvent::Published {
                            snapshot: snap,
                            now,
                            clock,
                            raw_gen,
                            win_rev: next_win_rev,
                            has_new_win,
                            settle_due,
                            self_only_draw,
                        },
                    );
                    self.observer.flush_live_chart_pace(now);
                    outcome.changed = true;
                    self.apply_post_publish_effects(pub_fx, outcome);
                }
            }
        }
    }

    fn apply_post_publish_effects(
        &mut self,
        fx: Effects<PanelEffect>,
        outcome: &mut PanelPollOutcome,
    ) {
        for effect in fx {
            match effect {
                PanelEffect::WakeAt(due) => {
                    outcome.wake_at = Some(due);
                    outcome.cancel_wake = false;
                }
                PanelEffect::CancelWake => {
                    if outcome.wake_at.is_none() {
                        outcome.cancel_wake = true;
                    }
                }
                PanelEffect::SuppressNextSelfDraw => {
                    self.observer.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted;
                }
                _ => {}
            }
        }
    }
}
