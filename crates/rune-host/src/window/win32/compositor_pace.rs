//! Per-window and per-overlay bridge between `rune_present::pacing::compositor_clock`
//! (`CompositorPacer` + `FlipSequentialGuard`) and the Windows pacing clock threads
//! (`DCompositionWaitForCompositorClock` on Win11 and per-`HMONITOR` DXGI `WaitForVBlank`
//! fallback on Win10).

use crate::platform::win32::compositor_clock::{
    self, ClockCounters, ClockSubscription,
};
use crate::platform::win32::vblank_clock::{MonitorKey, monitor_key_for_window};
use crate::runtime::Waker;
use crate::time::Instant;
use crate::window::surface::{
    Win, Win32ClockKind, env_win32_compositor_clock_override, resolve_win32_pacer_clock,
};
use rune_present::pacing::compositor_clock::{
    CompositorAdmission, CompositorPacer, CompositorPacerRollback, CompositorSkip,
    FlipSequentialDecision, MAX_CONSECUTIVE_FAILURES,
};

/// Outcome returned by [`Win::gate_compositor_pace`] inside `WindowFrame::gate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CompositorGateOutcome {
    /// Compositor pacing is disabled, hidden, or degraded to `Fallback`: use standard `Slot`.
    Bypass,
    /// Quiet timer wake while idle & rested: step before subscribing so unchanged timers do 0 work.
    DeferredQuiet,
    /// Frame admitted for this tick (or synchronous resize): proceed to `Slot`.
    Admitted { urgent: bool },
    /// Duplicate/early wake in the same tick or mixed-refresh `TargetGap`: skip (`Gate::Skip`).
    Wait,
}

/// Seam over the process-wide Windows pacing clock (Win11 DComp or Win10 per-`HMONITOR` DXGI
/// vblank fallback) so `CompositorPaceInner` is unit-testable off-screen with deterministic
/// counters and subscription tracking.
#[doc(hidden)] pub trait ClockSource: Default {
    type Subscription;
    fn clock_kind(&self) -> Win32ClockKind;
    fn counters(&self, kind: Win32ClockKind, monitor: MonitorKey) -> ClockCounters;
    fn subscribe(
        &self,
        kind: Win32ClockKind,
        monitor: MonitorKey,
        wake: Waker,
    ) -> Option<Self::Subscription>;
}

/// Production zero-sized clock source backed by `platform::win32::{compositor_clock, vblank_clock}`.
#[derive(Default)]
#[doc(hidden)] pub struct GlobalClock;

impl ClockSource for GlobalClock {
    type Subscription = ClockSubscription;

    #[inline]
    fn clock_kind(&self) -> Win32ClockKind {
        compositor_clock::clock_kind()
    }

    #[inline]
    fn counters(&self, kind: Win32ClockKind, monitor: MonitorKey) -> ClockCounters {
        compositor_clock::counters_for_kind(kind, monitor)
    }

    #[inline]
    fn subscribe(
        &self,
        kind: Win32ClockKind,
        monitor: MonitorKey,
        wake: Waker,
    ) -> Option<Self::Subscription> {
        compositor_clock::subscribe_for_kind(kind, monitor, wake)
    }
}

/// Per-surface Windows compositor/vblank pacing controller.
#[doc(hidden)] pub type CompositorPace = CompositorPaceInner<GlobalClock>;

/// Generic core behind [`CompositorPace`] parameterized by [`ClockSource`] for unit tests.
#[doc(hidden)] pub struct CompositorPaceInner<C: ClockSource> {
    #[doc(hidden)] pub clock: C,
    #[doc(hidden)] pub pacer: CompositorPacer,
    #[doc(hidden)] pub subscription: Option<C::Subscription>,
    #[doc(hidden)] pub wake: Option<Waker>,
    #[doc(hidden)] pub active_clock: Win32ClockKind,
    #[doc(hidden)] pub monitor: MonitorKey,
    #[doc(hidden)] pub seen_timeout_seq: u64,
    #[doc(hidden)] pub seen_error_seq: u64,
    #[doc(hidden)] pub pending_rollback: Option<CompositorPacerRollback>,
    #[doc(hidden)] pub current_flip_decision: FlipSequentialDecision,
    #[doc(hidden)] pub current_frame_admitted: bool,
    #[doc(hidden)] pub deferred_quiet: bool,
}

impl<C: ClockSource> Default for CompositorPaceInner<C> {
    fn default() -> Self {
        Self::with_clock(C::default(), None)
    }
}

impl<C: ClockSource> CompositorPaceInner<C> {
    #[doc(hidden)] pub fn with_clock(clock: C, wake: Option<Waker>) -> Self {
        Self {
            clock,
            pacer: CompositorPacer::new(None),
            subscription: None,
            wake,
            active_clock: Win32ClockKind::None,
            monitor: MonitorKey::PRIMARY,
            seen_timeout_seq: 0,
            seen_error_seq: 0,
            pending_rollback: None,
            current_flip_decision: FlipSequentialDecision::PRESERVING,
            current_frame_admitted: false,
            deferred_quiet: false,
        }
    }

    /// Creates an inactive pacer bound to `wake` (`WakeEvent::DisplayTick(slot)`) and seeded
    /// with the window's initial `monitor` so the first same-monitor move/resize hits the cache.
    #[doc(hidden)] pub fn with_wake(wake: Waker, monitor: MonitorKey) -> Self {
        let mut this = Self::with_clock(C::default(), Some(wake));
        this.monitor = monitor;
        this
    }

    /// Creates a pacer configured immediately for `(present_mode, backend, display_hz, monitor)`.
    #[doc(hidden)] pub fn for_surface(
        wake: Option<Waker>,
        present_mode: rune_gpu::PresentMode,
        backend: rune_gpu::Backend,
        display_hz: Option<f64>,
        monitor: MonitorKey,
    ) -> Self {
        let mut this = Self::with_clock(C::default(), wake);
        this.configure_for_surface(present_mode, backend, display_hz, monitor);
        this
    }

    /// Configures or disables compositor/vblank pacing for a newly attached or replaced GPU surface.
    #[doc(hidden)] pub fn configure_for_surface(
        &mut self,
        present_mode: rune_gpu::PresentMode,
        backend: rune_gpu::Backend,
        display_hz: Option<f64>,
        monitor: MonitorKey,
    ) {
        self.configure_for_surface_with_env(
            present_mode,
            backend,
            display_hz,
            monitor,
            env_win32_compositor_clock_override(),
        );
    }

    #[doc(hidden)] pub fn configure_for_surface_with_env(
        &mut self,
        present_mode: rune_gpu::PresentMode,
        backend: rune_gpu::Backend,
        display_hz: Option<f64>,
        monitor: MonitorKey,
        env_compositor_clock: Option<bool>,
    ) {
        self.monitor = monitor;
        self.active_clock = resolve_win32_pacer_clock(
            present_mode,
            backend,
            self.clock.clock_kind(),
            env_compositor_clock,
        );
        self.subscription = None;
        self.pacer.set_display_hz(display_hz);
        self.pacer.reset();
        let c = self.clock.counters(self.active_clock, self.monitor);
        self.seen_timeout_seq = c.timeout_seq;
        self.seen_error_seq = c.error_seq;
        self.pending_rollback = None;
        self.current_flip_decision = self.default_flip_decision();
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    #[inline]
    const fn default_flip_decision(&self) -> FlipSequentialDecision {
        if self.active_clock.allows_preserving_copy_ring() {
            FlipSequentialDecision::PRESERVING
        } else {
            FlipSequentialDecision::FORCE_WHOLE
        }
    }

    /// Disables compositor/vblank pacing and drops any active subscription (e.g. CPU fallback).
    #[doc(hidden)] pub fn disable(&mut self) {
        self.active_clock = Win32ClockKind::None;
        self.subscription = None;
        self.pacer.stop();
        self.pending_rollback = None;
        self.current_flip_decision = FlipSequentialDecision::PRESERVING;
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    #[inline]
    #[doc(hidden)] pub fn is_enabled(&self) -> bool {
        self.active_clock.is_available()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn clock_kind(&self) -> Win32ClockKind {
        self.active_clock
    }

    #[inline]
    #[doc(hidden)] pub const fn monitor(&self) -> MonitorKey {
        self.monitor
    }

    #[inline]
    #[doc(hidden)] pub fn is_enabled_and_usable(&self) -> bool {
        self.is_enabled() && self.pacer.is_usable()
    }

    /// Whether the backing Windows clock is actively driving `DisplayTick` redraws for this
    /// surface (false while idle, paused for `FrameCap`, disabled, or in `Fallback`).
    #[inline]
    #[doc(hidden)] pub fn paced(&self) -> bool {
        self.is_enabled() && self.pacer.is_active() && self.subscription.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn next_tick(&self, now: Instant) -> Option<Instant> {
        self.paced().then(|| self.pacer.tick_after(now))
    }

    #[doc(hidden)] pub fn on_display_changed(&mut self, display_hz: Option<f64>, monitor: MonitorKey) {
        let monitor_changed = self.monitor != monitor;
        self.monitor = monitor;
        self.pacer.set_display_hz(display_hz);
        if monitor_changed && self.active_clock == Win32ClockKind::DxgiVblankFallback {
            // Win10 vblank hubs are keyed per-HMONITOR with independent `tick_seq` counter spaces
            // (and always force `NonPreserving` + whole `Present(0, 0)`), so rebind only this
            // surface's subscription without invalidating other monitors' DXGI factories.
            let was_subscribed = self.subscription.take().is_some();
            self.pacer.reset();
            let c = self.clock.counters(self.active_clock, self.monitor);
            self.seen_timeout_seq = c.timeout_seq;
            self.seen_error_seq = c.error_seq;
            self.pending_rollback = None;
            self.current_frame_admitted = false;
            self.deferred_quiet = false;
            self.current_flip_decision = self.default_flip_decision();
            if was_subscribed && self.is_enabled_and_usable() {
                let _ = self.ensure_subscribed();
            }
        } else {
            // Win11 shares one global DComp clock across all monitors: never reset
            // `FlipSequentialGuard` on monitor moves so mid-vblank moves stay fail-closed.
            self.pacer.recover();
        }
    }

    #[doc(hidden)] pub fn on_surface_reconfigured(
        &mut self,
        display_hz: Option<f64>,
        monitor: MonitorKey,
    ) {
        let monitor_changed = self.monitor != monitor;
        self.monitor = monitor;
        self.pacer.set_display_hz(display_hz);
        if monitor_changed && self.active_clock == Win32ClockKind::DxgiVblankFallback {
            let was_subscribed = self.subscription.take().is_some();
            self.pacer.reset();
            let c = self.clock.counters(self.active_clock, self.monitor);
            self.seen_timeout_seq = c.timeout_seq;
            self.seen_error_seq = c.error_seq;
            self.pending_rollback = None;
            self.current_frame_admitted = false;
            self.deferred_quiet = false;
            if was_subscribed && self.is_enabled_and_usable() {
                let _ = self.ensure_subscribed();
            }
        } else {
            self.pacer.reset_flip_guard();
        }
        self.current_flip_decision = self.default_flip_decision();
    }

    #[doc(hidden)] pub fn admit_once(&mut self) {
        if self.is_enabled() {
            self.pacer.admit_once();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_urgent_admission(&self) -> bool {
        self.is_enabled() && self.pacer.is_urgent()
    }

    #[inline]
    #[doc(hidden)] pub fn defers_start(&self, now: Instant) -> bool {
        self.is_enabled_and_usable() && self.pacer.defers_start(now)
    }

    /// Polls shared clock timeout/error counters and advances [`CompositorPacer`] failure tracking.
    ///
    /// Returns `true` when this poll transitioned the pacer into `Fallback` and dropped its
    /// subscription so the host should immediately fall back to `Slot`/`UnpacedPresent`.
    #[doc(hidden)] pub fn poll_clock_health(&mut self) -> bool {
        if !self.is_enabled_and_usable() {
            return false;
        }
        let c = self.clock.counters(self.active_clock, self.monitor);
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

    /// Subscribes to the backing Windows clock (Win11 DComp or Win10 per-`HMONITOR` DXGI vblank)
    /// if not already subscribed.
    #[doc(hidden)] pub fn ensure_subscribed(&mut self) -> bool {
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
        let c = self.clock.counters(self.active_clock, self.monitor);
        self.seen_timeout_seq = c.timeout_seq;
        self.seen_error_seq = c.error_seq;
        match self.clock.subscribe(self.active_clock, self.monitor, wake) {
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

    /// Claims a frame slot against the backing clock's current `tick_seq` and evaluates
    /// `FlipSequentialGuard` for the admitted frame.
    ///
    /// On Windows 10 (`Win32ClockKind::DxgiVblankFallback`), always forces
    /// `FlipSequentialDecision::FORCE_WHOLE` (`CopyRingTarget::NonPreserving` + whole
    /// `Present(0, 0)`) because `IDXGIOutput::WaitForVBlank` aligns to monitor scanout rather than
    /// DWM's composition commit boundary.
    #[doc(hidden)] pub fn claim_frame(
        &mut self,
        from_display_tick: bool,
        now: Instant,
        display_hz: Option<f64>,
    ) -> CompositorAdmission {
        self.claim_frame_inner(from_display_tick, false, now, display_hz)
    }

    fn claim_frame_inner(
        &mut self,
        from_display_tick: bool,
        bypass_target_gap: bool,
        now: Instant,
        display_hz: Option<f64>,
    ) -> CompositorAdmission {
        self.deferred_quiet = false;
        self.pacer.set_display_hz(display_hz);
        if self.poll_clock_health() || !self.is_enabled_and_usable() {
            self.current_flip_decision = FlipSequentialDecision::FORCE_WHOLE;
            self.current_frame_admitted = false;
            self.pending_rollback = None;
            return CompositorAdmission::Wait(CompositorSkip::Fallback);
        }
        let tick_seq = self.clock.counters(self.active_clock, self.monitor).tick_seq;
        let (mut admission, rollback) = self.pacer.claim(tick_seq, from_display_tick, now);
        if bypass_target_gap && admission == CompositorAdmission::Wait(CompositorSkip::TargetGap) {
            // `TargetGap` is only returned once `tick_seq` has advanced past `last_claimed_tick`.
            // Advance the pacer onto this tick while keeping the pre-claim rollback snapshot
            // (without a latched urgent flag) so `unclaim_frame` stays exact.
            self.pacer.unclaim(rollback);
            self.pacer.admit_once();
            let _ = self.pacer.claim(tick_seq, from_display_tick, now);
            admission = CompositorAdmission::Tick { tick_seq };
        }
        match admission {
            CompositorAdmission::Wait(_) => {
                self.pending_rollback = None;
                self.current_frame_admitted = false;
                if self.pacer.is_active() && !self.ensure_subscribed() {
                    return CompositorAdmission::Wait(CompositorSkip::Fallback);
                }
                admission
            }
            CompositorAdmission::RestedNow
            | CompositorAdmission::Tick { .. }
            | CompositorAdmission::UrgentNow => {
                self.current_flip_decision = if self.active_clock.allows_preserving_copy_ring() {
                    self.pacer.evaluate_flip_guard(Some(tick_seq), now)
                } else {
                    FlipSequentialDecision::FORCE_WHOLE
                };
                self.pending_rollback = Some(rollback);
                self.current_frame_admitted = true;
                admission
            }
        }
    }

    /// Evaluates `FlipSequentialGuard` for a synchronous resize or deferred quiet frame that
    /// bypassed normal `claim_frame`.
    #[doc(hidden)] pub fn begin_unpaced_or_resize_frame(&mut self, now: Instant, display_hz: Option<f64>) {
        self.deferred_quiet = false;
        self.pacer.set_display_hz(display_hz);
        let _ = self.pacer.take_urgent();
        let tick_seq = self.clock.counters(self.active_clock, self.monitor).tick_seq;
        self.current_flip_decision = if self.active_clock.allows_preserving_copy_ring() {
            self.pacer.evaluate_flip_guard(Some(tick_seq), now)
        } else {
            FlipSequentialDecision::FORCE_WHOLE
        };
        self.pending_rollback = None;
        self.current_frame_admitted = true;
    }

    /// Rolls back a tentative frame claim when `Slot` deferred or an unchanged quiet
    /// `DisplayTick` skipped acquiring a drawable.
    #[doc(hidden)] pub fn unclaim_frame(&mut self) {
        if let Some(rollback) = self.pending_rollback.take() {
            self.pacer.unclaim(rollback);
        }
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    /// Records a completed GPU presentation at `at`, sampling the backing clock's **actual**
    /// current tick at presentation time so a slow frame crossing vblank `T -> T + 1` records
    /// `T + 1` (preventing a second preserving/dirty-rect present in tick `T + 1`).
    #[doc(hidden)] pub fn note_presented(&mut self, at: Instant) {
        self.pending_rollback = None;
        self.deferred_quiet = false;
        if self.is_enabled() {
            let actual_tick = self.clock.counters(self.active_clock, self.monitor).tick_seq;
            self.pacer.note_presented(Some(actual_tick), at);
        }
        self.current_frame_admitted = false;
        self.current_flip_decision = self.default_flip_decision();
    }

    /// Whether the currently-prepared frame may use `CopyRingTarget::Preserving` under DX12
    /// `PresentMode::Mailbox` (Win11 1-per-tick DWM-commit-aligned pacing only; always `false`
    /// under Win10 scanout `WaitForVBlank` fallback).
    #[inline]
    #[doc(hidden)] pub fn allows_preserving_copy_ring(&self) -> bool {
        self.active_clock.allows_preserving_copy_ring()
            && self.pacer.is_usable()
            && self.current_frame_admitted
            && self.current_flip_decision.allows_preserving_copy_ring()
    }

    /// Whether the currently-submitted frame must skip `hal.set_present_rects(...)` so DX12
    /// executes a whole `Present(0, 0)` (always `true` under Win10 scanout `WaitForVBlank`
    /// fallback, mid-vblank urgent presents, or unconfirmed fallback).
    #[inline]
    #[doc(hidden)] pub fn forces_whole_present(&self) -> bool {
        self.active_clock.is_available()
            && (!self.active_clock.allows_preserving_copy_ring()
                || !self.pacer.is_usable()
                || !self.current_frame_admitted
                || self.current_flip_decision.force_whole_present_and_reseed)
    }

    /// Schedules the follow-up wake for a non-idle visible frame.
    ///
    /// Returns `true` when the backing clock owns the next wake (caller must skip `request_redraw`
    /// and keep `UnpacedPresent` inert), or `false` when paused for `FrameCap`, covered/minimized,
    /// disabled, or in `Fallback`.
    #[doc(hidden)] pub fn schedule_non_idle(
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

    /// Pauses clock subscription while `FrameCap` (`ambient_fps` / `unfocused_fps`) defers redraws
    /// so the backing worker thread parks at 0 wakeups.
    #[doc(hidden)] pub fn pause_for_frame_cap(&mut self) {
        self.subscription = None;
        self.pacer.coast_immediate();
        self.pending_rollback = None;
        self.deferred_quiet = false;
    }

    /// Immediately unsubscribes on settle-idle (`CoastImmediate`, zero coasting wakes).
    #[doc(hidden)] pub fn coast_immediate(&mut self) {
        self.subscription = None;
        self.pacer.coast_immediate();
        self.pending_rollback = None;
        self.deferred_quiet = false;
    }

    /// Hard stop on hide, minimize, cover, backoff, or drop (immediate unsubscribe).
    #[doc(hidden)] pub fn stop(&mut self) {
        self.subscription = None;
        self.pacer.stop();
        self.pending_rollback = None;
        self.current_frame_admitted = false;
        self.deferred_quiet = false;
    }

    /// Evaluates compositor/vblank admission for [`Win::gate_compositor_pace`].
    ///
    /// Modal resize drags (`(resizing || pending_resize) && in_size_move`) route through
    /// [`Self::claim_frame`] so the first `WM_SIZE` in a vblank tick claims and draws immediately
    /// while subsequent events in the same tick return [`CompositorGateOutcome::Wait`] with the
    /// clock subscribed; the following `DisplayTick` bypasses `CompositorSkip::TargetGap` once
    /// `tick_seq` advances so late-in-vblank drags flush on the very next vblank. Non-modal and
    /// post-drag resizes (`(resizing || pending_resize) && !in_size_move`) stay on immediate
    /// [`Self::begin_unpaced_or_resize_frame`].
    #[doc(hidden)] pub fn gate(
        &mut self,
        hidden: bool,
        resizing: bool,
        pending_resize: bool,
        in_size_move: bool,
        from_display_tick: bool,
        quiet_timer: bool,
        now: Instant,
        display_hz: Option<f64>,
    ) -> CompositorGateOutcome {
        if hidden || !self.is_enabled() {
            return CompositorGateOutcome::Bypass;
        }
        if self.poll_clock_health() || !self.is_enabled_and_usable() {
            return CompositorGateOutcome::Bypass;
        }
        let has_resize = resizing || pending_resize;
        if has_resize && !in_size_move {
            self.begin_unpaced_or_resize_frame(now, display_hz);
            return CompositorGateOutcome::Admitted { urgent: false };
        }
        if !has_resize && quiet_timer && !from_display_tick && self.defers_start(now) {
            self.deferred_quiet = true;
            return CompositorGateOutcome::DeferredQuiet;
        }
        let bypass_target_gap = from_display_tick && has_resize;
        match self.claim_frame_inner(from_display_tick, bypass_target_gap, now, display_hz) {
            CompositorAdmission::Wait(CompositorSkip::Fallback) => CompositorGateOutcome::Bypass,
            CompositorAdmission::Wait(_) => CompositorGateOutcome::Wait,
            adm => CompositorGateOutcome::Admitted {
                urgent: adm.urgent_admitted(),
            },
        }
    }
}

impl Win {
    /// Configures this window's Windows compositor/vblank pacer for its current `config`, GPU
    /// `backend`, and current monitor `HMONITOR`.
    #[doc(hidden)] pub fn configure_compositor_pace(&mut self, backend: rune_gpu::Backend) {
        let hz = self.cached_display_hz();
        let monitor = monitor_key_for_window(&self.window);
        self.native
            .compositor_pace
            .configure_for_surface(self.config.present_mode, backend, hz, monitor);
    }

    /// Polls shared clock health on `WakeEvent::DisplayTick`, returning `true` when the pacer just
    /// degraded to `Fallback` so the host runs a fallback draw without wedging.
    #[doc(hidden)] pub fn poll_compositor_clock_fallback(&mut self) -> bool {
        self.native.compositor_pace.poll_clock_health()
    }

    /// Runs compositor/vblank admission inside `WindowFrame::gate` before checking `win32::Slot`.
    #[doc(hidden)] pub fn gate_compositor_pace(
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
        let pending_resize = self.has_pending_surface_resize();
        let in_size_move =
            (resizing || pending_resize) && crate::platform::win32::in_size_move(&self.window);
        let quiet_timer = self.timer_frame.quiet();
        self.native.compositor_pace.gate(
            false,
            resizing,
            pending_resize,
            in_size_move,
            from_display_tick,
            quiet_timer,
            now,
            hz,
        )
    }

    /// Admits a previously deferred quiet timer frame once quiet-step proves it must draw.
    #[doc(hidden)] pub fn start_deferred_compositor_frame(&mut self, now: Instant) {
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
    #[doc(hidden)] pub fn compositor_paced_mailbox_preserving(&self) -> bool {
        self.native.compositor_pace.allows_preserving_copy_ring()
    }

    /// Whether this window's current frame must skip `hal.set_present_rects(...)` so DX12 calls
    /// whole `Present(0, 0)`.
    #[inline]
    #[doc(hidden)] pub fn compositor_forces_whole_present(&self) -> bool {
        self.native.compositor_pace.forces_whole_present()
    }
}
