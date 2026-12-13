//! Per-window and per-overlay bridge between `rune_present::pacing::compositor_clock`
//! (`CompositorPacer` + `FlipSequentialGuard`) and the shared Win11 compositor-clock thread
//! (`crate::platform::win32::compositor_clock`).

use crate::platform::win32::compositor_clock::{
    self, ClockCounters, ClockSubscription,
};
use crate::runtime::Waker;
use crate::time::Instant;
use crate::window::surface::{
    Win, env_win32_compositor_clock_override, should_use_win32_compositor_pacer,
};
use rune_present::pacing::compositor_clock::{
    CompositorAdmission, CompositorPacer, CompositorPacerRollback, CompositorSkip,
    FlipSequentialDecision, MAX_CONSECUTIVE_FAILURES,
};

/// Outcome returned by [`Win::gate_compositor_pace`] inside `WindowFrame::gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum CompositorGateOutcome {
    /// Compositor pacing is disabled, hidden, or degraded to `Fallback`: use standard `Slot`.
    Bypass,
    /// Quiet timer wake while idle & rested: step before subscribing so unchanged timers do 0 work.
    DeferredQuiet,
    /// Frame admitted for this tick (or synchronous resize): proceed to `Slot`.
    Admitted { urgent: bool },
    /// Duplicate/early wake in the same tick or mixed-refresh `TargetGap`: skip (`Gate::Skip`).
    Wait,
}

/// Seam over the process-wide Win11 compositor clock so `CompositorPaceInner` is unit-testable
/// off-screen with deterministic counters and subscription tracking.
pub(super) trait ClockSource: Default {
    type Subscription;
    fn is_supported(&self) -> bool;
    fn counters(&self) -> ClockCounters;
    fn subscribe(&self, wake: Waker) -> Option<Self::Subscription>;
}

/// Production zero-sized clock source backed by `platform::win32::compositor_clock`.
#[derive(Default)]
pub(crate) struct GlobalClock;

impl ClockSource for GlobalClock {
    type Subscription = ClockSubscription;

    #[inline]
    fn is_supported(&self) -> bool {
        compositor_clock::is_supported()
    }

    #[inline]
    fn counters(&self) -> ClockCounters {
        compositor_clock::counters()
    }

    #[inline]
    fn subscribe(&self, wake: Waker) -> Option<Self::Subscription> {
        compositor_clock::subscribe(wake)
    }
}

/// Per-surface Win11 compositor-clock pacing controller.
pub(crate) type CompositorPace = CompositorPaceInner<GlobalClock>;

/// Generic core behind [`CompositorPace`] parameterized by [`ClockSource`] for unit tests.
pub(crate) struct CompositorPaceInner<C: ClockSource> {
    clock: C,
    pacer: CompositorPacer,
    subscription: Option<C::Subscription>,
    wake: Option<Waker>,
    enabled: bool,
    seen_timeout_seq: u64,
    seen_error_seq: u64,
    pending_rollback: Option<CompositorPacerRollback>,
    current_flip_decision: FlipSequentialDecision,
    current_frame_tick: Option<u64>,
    current_frame_admitted: bool,
    deferred_quiet: bool,
}

impl<C: ClockSource> Default for CompositorPaceInner<C> {
    fn default() -> Self {
        Self::with_clock(C::default(), None)
    }
}

impl<C: ClockSource> CompositorPaceInner<C> {
    pub(super) fn with_clock(clock: C, wake: Option<Waker>) -> Self {
        Self {
            clock,
            pacer: CompositorPacer::new(None),
            subscription: None,
            wake,
            enabled: false,
            seen_timeout_seq: 0,
            seen_error_seq: 0,
            pending_rollback: None,
            current_flip_decision: FlipSequentialDecision::PRESERVING,
            current_frame_tick: None,
            current_frame_admitted: false,
            deferred_quiet: false,
        }
    }

    /// Creates an inactive pacer bound to `wake` (`WakeEvent::DisplayTick(slot)`).
    pub(crate) fn with_wake(wake: Waker) -> Self {
        Self::with_clock(C::default(), Some(wake))
    }

    /// Creates a pacer configured immediately for `(present_mode, backend, display_hz)`.
    pub(crate) fn for_surface(
        wake: Option<Waker>,
        present_mode: wgpu::PresentMode,
        backend: wgpu::Backend,
        display_hz: Option<f64>,
    ) -> Self {
        let mut this = Self::with_clock(C::default(), wake);
        this.configure_for_surface(present_mode, backend, display_hz);
        this
    }

    /// Configures or disables compositor pacing for a newly attached or replaced GPU surface.
    pub(crate) fn configure_for_surface(
        &mut self,
        present_mode: wgpu::PresentMode,
        backend: wgpu::Backend,
        display_hz: Option<f64>,
    ) {
        self.configure_for_surface_with_env(
            present_mode,
            backend,
            display_hz,
            env_win32_compositor_clock_override(),
        );
    }

    pub(super) fn configure_for_surface_with_env(
        &mut self,
        present_mode: wgpu::PresentMode,
        backend: wgpu::Backend,
        display_hz: Option<f64>,
        env_compositor_clock: Option<bool>,
    ) {
        self.enabled = should_use_win32_compositor_pacer(
            present_mode,
            backend,
            self.clock.is_supported(),
            env_compositor_clock,
        );
        self.subscription = None;
        self.pacer.set_display_hz(display_hz);
        self.pacer.reset();
        let c = self.clock.counters();
        self.seen_timeout_seq = c.timeout_seq;
        self.seen_error_seq = c.error_seq;
        self.pending_rollback = None;
        self.current_flip_decision = FlipSequentialDecision::PRESERVING;
        self.current_frame_tick = None;
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    /// Disables compositor pacing and drops any active subscription (e.g. CPU fallback).
    pub(crate) fn disable(&mut self) {
        self.enabled = false;
        self.subscription = None;
        self.pacer.stop();
        self.pending_rollback = None;
        self.current_flip_decision = FlipSequentialDecision::PRESERVING;
        self.current_frame_tick = None;
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[inline]
    pub(crate) fn is_enabled_and_usable(&self) -> bool {
        self.enabled && self.pacer.is_usable()
    }

    /// Whether the shared compositor clock is actively driving `DisplayTick` redraws for this
    /// surface (false while idle, paused for `FrameCap`, disabled, or in `Fallback`).
    #[inline]
    pub(crate) fn paced(&self) -> bool {
        self.enabled && self.pacer.is_active() && self.subscription.is_some()
    }

    #[inline]
    pub(crate) fn next_tick(&self, now: Instant) -> Option<Instant> {
        self.paced().then(|| self.pacer.tick_after(now))
    }

    pub(crate) fn on_display_changed(&mut self, display_hz: Option<f64>) {
        self.pacer.set_display_hz(display_hz);
        self.pacer.recover();
    }

    pub(crate) fn on_surface_reconfigured(&mut self, display_hz: Option<f64>) {
        self.pacer.set_display_hz(display_hz);
        self.pacer.reset_flip_guard();
        self.current_flip_decision = FlipSequentialDecision::PRESERVING;
    }

    pub(crate) fn admit_once(&mut self) {
        if self.enabled {
            self.pacer.admit_once();
        }
    }

    #[inline]
    pub(crate) fn has_urgent_admission(&self) -> bool {
        self.enabled && self.pacer.is_urgent()
    }

    #[inline]
    pub(crate) fn defers_start(&self, now: Instant) -> bool {
        self.is_enabled_and_usable() && self.pacer.defers_start(now)
    }

    /// Polls shared clock timeout/error counters and advances [`CompositorPacer`] failure tracking.
    ///
    /// Returns `true` when this poll transitioned the pacer into `Fallback` and dropped its
    /// subscription so the host should immediately fall back to `Slot`/`UnpacedPresent`.
    pub(crate) fn poll_clock_health(&mut self) -> bool {
        if !self.enabled || !self.pacer.is_usable() {
            return false;
        }
        let c = self.clock.counters();
        let new_timeouts = c.timeout_seq.saturating_sub(self.seen_timeout_seq);
        let new_errors = c.error_seq.saturating_sub(self.seen_error_seq);
        self.seen_timeout_seq = c.timeout_seq;
        self.seen_error_seq = c.error_seq;
        let mut degraded = false;
        for _ in 0..new_timeouts.min(u64::from(MAX_CONSECUTIVE_FAILURES)) {
            degraded |= self.pacer.on_clock_timeout();
        }
        for _ in 0..new_errors.min(u64::from(MAX_CONSECUTIVE_FAILURES)) {
            degraded |= self.pacer.on_clock_error();
        }
        if degraded {
            self.subscription = None;
            self.pending_rollback = None;
            self.deferred_quiet = false;
            self.current_flip_decision = FlipSequentialDecision::FORCE_WHOLE;
        }
        degraded
    }

    /// Subscribes to the shared Win11 compositor clock if not already subscribed.
    pub(crate) fn ensure_subscribed(&mut self) -> bool {
        if !self.is_enabled_and_usable() {
            self.subscription = None;
            return false;
        }
        if self.subscription.is_some() {
            self.pacer.activate();
            return true;
        }
        let Some(wake) = self.wake.as_ref().cloned() else {
            return false;
        };
        let c = self.clock.counters();
        self.seen_timeout_seq = c.timeout_seq;
        self.seen_error_seq = c.error_seq;
        match self.clock.subscribe(wake) {
            Some(sub) => {
                self.subscription = Some(sub);
                self.pacer.activate();
                true
            }
            None => {
                self.pacer.stop();
                false
            }
        }
    }

    /// Claims a frame slot against the shared clock's current `tick_seq` and evaluates
    /// `FlipSequentialGuard` for the admitted frame.
    pub(crate) fn claim_frame(
        &mut self,
        from_display_tick: bool,
        now: Instant,
        display_hz: Option<f64>,
    ) -> CompositorAdmission {
        self.deferred_quiet = false;
        self.pacer.set_display_hz(display_hz);
        if self.poll_clock_health() || !self.is_enabled_and_usable() {
            self.current_flip_decision = FlipSequentialDecision::FORCE_WHOLE;
            self.current_frame_admitted = false;
            self.current_frame_tick = None;
            self.pending_rollback = None;
            return CompositorAdmission::Wait(CompositorSkip::Fallback);
        }
        let tick_seq = self.clock.counters().tick_seq;
        let (admission, rollback) = self.pacer.claim(tick_seq, from_display_tick, now);
        match admission {
            CompositorAdmission::Wait(_) => {
                self.pending_rollback = None;
                self.current_frame_admitted = false;
                self.current_frame_tick = None;
                if self.pacer.is_active() && !self.ensure_subscribed() {
                    return CompositorAdmission::Wait(CompositorSkip::Fallback);
                }
                admission
            }
            CompositorAdmission::RestedNow
            | CompositorAdmission::Tick { .. }
            | CompositorAdmission::UrgentNow => {
                self.current_flip_decision = self.pacer.evaluate_flip_guard(Some(tick_seq), now);
                self.current_frame_tick = Some(tick_seq);
                self.pending_rollback = Some(rollback);
                self.current_frame_admitted = true;
                admission
            }
        }
    }

    /// Evaluates `FlipSequentialGuard` for a synchronous resize or deferred quiet frame that
    /// bypassed normal `claim_frame`.
    pub(crate) fn begin_unpaced_or_resize_frame(&mut self, now: Instant, display_hz: Option<f64>) {
        self.deferred_quiet = false;
        self.pacer.set_display_hz(display_hz);
        let _ = self.pacer.take_urgent();
        let tick_seq = self.clock.counters().tick_seq;
        self.current_flip_decision = self.pacer.evaluate_flip_guard(Some(tick_seq), now);
        self.current_frame_tick = Some(tick_seq);
        self.pending_rollback = None;
        self.current_frame_admitted = true;
    }

    /// Rolls back a tentative frame claim when `Slot` deferred or an unchanged quiet
    /// `DisplayTick` skipped acquiring a drawable.
    pub(crate) fn unclaim_frame(&mut self) {
        if let Some(rollback) = self.pending_rollback.take() {
            self.pacer.unclaim(rollback);
        }
        self.current_frame_admitted = false;
        self.current_frame_tick = None;
        self.deferred_quiet = false;
    }

    /// Records a completed GPU presentation at `at`.
    pub(crate) fn note_presented(&mut self, at: Instant) {
        self.pending_rollback = None;
        self.deferred_quiet = false;
        if self.enabled {
            let tick = self.current_frame_tick.take();
            self.pacer.note_presented(tick, at);
        } else {
            self.current_frame_tick = None;
        }
        self.current_frame_admitted = false;
        self.current_flip_decision = FlipSequentialDecision::PRESERVING;
    }

    /// Whether the currently-prepared frame may use `CopyRingTarget::Preserving` under DX12
    /// `PresentMode::Mailbox` (1-per-tick compositor-clock paced with no mid-vblank overwrite).
    #[inline]
    pub(crate) fn allows_preserving_copy_ring(&self) -> bool {
        self.enabled
            && self.pacer.is_usable()
            && self.current_frame_admitted
            && self.current_flip_decision.allows_preserving_copy_ring()
    }

    /// Whether the currently-submitted frame must skip `hal.set_present_rects(...)` so DX12
    /// executes a whole `Present(0, 0)` (mid-vblank urgent present or unconfirmed fallback).
    #[inline]
    pub(crate) fn forces_whole_present(&self) -> bool {
        self.enabled
            && (!self.pacer.is_usable()
                || !self.current_frame_admitted
                || self.current_flip_decision.force_whole_present_and_reseed)
    }

    /// Schedules the follow-up wake for a non-idle visible frame.
    ///
    /// Returns `true` when the shared compositor clock owns the next wake (caller must skip
    /// `request_redraw` and keep `UnpacedPresent` inert), or `false` when paused for `FrameCap`,
    /// covered/minimized, disabled, or in `Fallback`.
    pub(crate) fn schedule_non_idle(
        &mut self,
        cap_defers: bool,
        uncovered_and_unminimized: bool,
    ) -> bool {
        if !self.is_enabled_and_usable() {
            return false;
        }
        if cap_defers || !uncovered_and_unminimized {
            self.pause_for_frame_cap();
            return false;
        }
        self.ensure_subscribed()
    }

    /// Pauses compositor-clock subscription while `FrameCap` (`ambient_fps` / `unfocused_fps`)
    /// defers redraws so the shared thread parks at 0 wakeups.
    pub(crate) fn pause_for_frame_cap(&mut self) {
        self.subscription = None;
        self.pacer.coast_immediate();
        self.pending_rollback = None;
        self.deferred_quiet = false;
    }

    /// Immediately unsubscribes on settle-idle (`CoastImmediate`, zero coasting wakes).
    pub(crate) fn coast_immediate(&mut self) {
        self.subscription = None;
        self.pacer.coast_immediate();
        self.pending_rollback = None;
        self.deferred_quiet = false;
    }

    /// Hard stop on hide, minimize, cover, backoff, or drop (immediate unsubscribe).
    pub(crate) fn stop(&mut self) {
        self.subscription = None;
        self.pacer.stop();
        self.pending_rollback = None;
        self.current_frame_admitted = false;
        self.current_frame_tick = None;
        self.deferred_quiet = false;
    }
}

impl Win {
    /// Configures this window's Win11 compositor-clock pacer for its current `config` and GPU
    /// `backend`.
    pub(in crate::window) fn configure_compositor_pace(&mut self, backend: wgpu::Backend) {
        let hz = self.cached_display_hz();
        self.native
            .compositor_pace
            .configure_for_surface(self.config.present_mode, backend, hz);
    }

    /// Polls shared clock health on `WakeEvent::DisplayTick`, returning `true` when the pacer just
    /// degraded to `Fallback` so the host runs a fallback draw without wedging.
    pub(in crate::window) fn poll_compositor_clock_fallback(&mut self) -> bool {
        self.native.compositor_pace.poll_clock_health()
    }

    /// Runs compositor-clock admission inside `WindowFrame::gate` before checking `win32::Slot`.
    pub(in crate::window) fn gate_compositor_pace(
        &mut self,
        hidden: bool,
        resizing: bool,
        from_display_tick: bool,
        now: Instant,
    ) -> CompositorGateOutcome {
        if hidden || !self.native.compositor_pace.is_enabled() {
            return CompositorGateOutcome::Bypass;
        }
        if self.native.compositor_pace.poll_clock_health()
            || !self.native.compositor_pace.is_enabled_and_usable()
        {
            return CompositorGateOutcome::Bypass;
        }
        let hz = self.cached_display_hz();
        if resizing {
            self.native
                .compositor_pace
                .begin_unpaced_or_resize_frame(now, hz);
            return CompositorGateOutcome::Admitted { urgent: false };
        }
        if self.timer_frame.quiet()
            && !from_display_tick
            && self.native.compositor_pace.defers_start(now)
        {
            self.native.compositor_pace.deferred_quiet = true;
            return CompositorGateOutcome::DeferredQuiet;
        }
        match self
            .native
            .compositor_pace
            .claim_frame(from_display_tick, now, hz)
        {
            CompositorAdmission::Wait(CompositorSkip::Fallback) => CompositorGateOutcome::Bypass,
            CompositorAdmission::Wait(_) => CompositorGateOutcome::Wait,
            adm => CompositorGateOutcome::Admitted {
                urgent: adm.urgent_admitted(),
            },
        }
    }

    /// Admits a previously deferred quiet timer frame once quiet-step proves it must draw.
    pub(in crate::window) fn start_deferred_compositor_frame(&mut self, now: Instant) {
        if self.native.compositor_pace.deferred_quiet {
            let hz = self.cached_display_hz();
            self.native
                .compositor_pace
                .begin_unpaced_or_resize_frame(now, hz);
        }
    }

    /// Whether this window's current frame may use `CopyRingTarget::Preserving` under DX12
    /// `PresentMode::Mailbox`.
    #[inline]
    pub(in crate::window) fn compositor_paced_mailbox_preserving(&self) -> bool {
        self.native.compositor_pace.allows_preserving_copy_ring()
    }

    /// Whether this window's current frame must skip `hal.set_present_rects(...)` so DX12 calls
    /// whole `Present(0, 0)`.
    #[inline]
    pub(in crate::window) fn compositor_forces_whole_present(&self) -> bool {
        self.native.compositor_pace.forces_whole_present()
    }
}

#[cfg(test)]
#[path = "compositor_pace_tests.rs"]
mod tests;