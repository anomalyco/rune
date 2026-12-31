//! Step-before-acquire helpers that keep macOS off-thread `stall_present` armed across pure-CPU
//! runtime work (event/press handlers, `view()` construction, layout, text shaping, and CPU paint)
//! and revoke it right before touching the Metal surface, drawable, or shared GPU renderer state.

#![forbid(unsafe_code)]

use std::time::Duration;

use crate::time::Instant;
#[cfg(target_os = "macos")]
use super::*;

/// Pure eligibility gate for running `WindowFrame::step_runtime` before acquiring a drawable while
/// a macOS `stall_present` lease is active (`Gate::PreStepped`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) struct StallPrestepGate {
    pub stall_active: bool,
    pub hidden: bool,
    pub live_resize: bool,
    pub resizing: bool,
    pub window_frame_pending: bool,
    pub frame_moving: bool,
    pub native_blocking: bool,
    pub virtual_clock: bool,
    pub has_compositor: bool,
    pub live_visible: bool,
    pub surface_matches: bool,
    pub pose_only: bool,
    pub needs_reblend: bool,
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
impl StallPrestepGate {
    #[inline]
    pub(crate) const fn eligible(self) -> bool {
        self.stall_active
            && !self.hidden
            && !self.live_resize
            && !self.resizing
            && !self.window_frame_pending
            && !self.frame_moving
            && !self.native_blocking
            && !self.virtual_clock
            && !self.has_compositor
            && self.live_visible
            && self.surface_matches
            && !self.pose_only
            && !self.needs_reblend
    }
}

/// Computes the post-stall motion sample instant after a `stall_present` worker drew during a
/// slow pre-acquire runtime step.
///
/// Because `revoke_stall_present_for_draw` joins any in-flight worker turn before `after` is
/// captured, every worker frame in the revoked epoch started at `<= after` and sampled at
/// `<= after + worker_lead`. Taking `max(next_tick, after + worker_lead)` keeps the first
/// main-thread frame back monotonic with what the worker already put on screen.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[inline]
pub(crate) fn stall_resample_target(
    stepped_to: Instant,
    after: Instant,
    next_tick: Option<Instant>,
    worker_lead: Duration,
) -> Option<Instant> {
    let target = next_tick.unwrap_or(after).max(after + worker_lead);
    (target > stepped_to).then_some(target)
}

/// Whether `Host::drain` / `Host::apply_window_tx_in_turn` may keep an active `stall_present`
/// lease armed after running pure-CPU app updates or wakes so a slow `view()` on the resulting
/// frame stays covered until right before GPU/surface access.
#[inline]
pub(crate) const fn drain_keeps_stall_present(
    poll_only: bool,
    has_compositor: bool,
    has_pending_captures: bool,
    has_pending_after_presented: bool,
) -> bool {
    poll_only && !has_compositor && !has_pending_captures && !has_pending_after_presented
}

#[cfg(target_os = "macos")]
impl WindowFrame<'_> {
    /// Whether this `Gate::Draw` candidate should step the runtime before acquiring a drawable so
    /// an active `stall_present` worker can keep presenting if a handler or `view()` blocks.
    pub(super) fn can_prestep_for_stall(
        &self,
        window_frame_pending: bool,
        frame_moving: bool,
        native_blocking: bool,
    ) -> bool {
        if !self.host.stall_present_active() {
            return false;
        }
        let Some(l) = self.host.win.as_ref() else {
            return false;
        };
        StallPrestepGate {
            stall_active: true,
            hidden: self.state.hidden,
            live_resize: self.state.live_resize,
            resizing: self.resizing,
            window_frame_pending,
            frame_moving,
            native_blocking,
            virtual_clock: self.host.virtual_clock_enabled(),
            has_compositor: self.host.app.has_compositor(),
            live_visible: self.host.app.rt().live_visible(),
            surface_matches: self.quiet_surface_matches_window(l),
            pose_only: self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly,
            needs_reblend: self.window_needs_reblend(),
        }
        .eligible()
    }

    /// Runs the pure-CPU runtime step while `stall_present` remains armed, then revokes the lease
    /// (and re-samples motion if the worker drew) before `host_step` reblends or acquires.
    pub(super) fn run_prestep_for_stall(&mut self, tracing: bool) -> StepInfo {
        let _work_interval = self
            .work_interval_budget()
            .and_then(crate::frame::work_interval::begin);
        if let Some(l) = self.host.win.as_mut() {
            l.backoff_step(BackoffEvent::Lapsed);
            Self::apply_macos_native_paint_flags(
                self.state.hidden,
                tracing,
                l,
                self.host.app.rt_mut(),
            );
            if self.host.frame_reports.wanted() {
                self.host.frame_reports.set_refresh(display_hz(l));
            }
        }
        let started = crate::time::now();
        self.state.now = Some(started);
        let at = self.state.target.unwrap_or(started);
        let now_secs = self.host.frame_secs(at);
        self.host.step_opacity(now_secs, true);
        let mut info = self.step_runtime();
        self.finish_stall_guarded_step(&mut info);
        // Safe to touch `CAMetalLayer` transaction state now that the lease is revoked.
        if let Some(l) = self.host.win.as_mut() {
            let live = crate::platform::macos::in_live_resize(&l.window);
            l.set_live_resize(macos_live_resize_transaction(self.state.hidden, live));
        }
        // Record pre-acquire step duration and clear `now` so `acquire()` stamps a post-acquire
        // timestamp without leaking drawable waits into `update_ms` / `encode_ms`, and so
        // `latch_post_acquire_live_if_needed` latches live publications arriving during acquire.
        self.state.quiet_step = Some(started.elapsed());
        self.state.now = None;
        info
    }

    /// Revokes any active `stall_present` lease after a pre-acquire runtime step. When the worker
    /// actually presented while the step was blocked, advances already-running motion to the
    /// current display target (without re-running `poll()`, handlers, or `view()`) so the first
    /// main-thread frame back does not snap backward to the pre-stall pose.
    pub(super) fn finish_stall_guarded_step(&mut self, info: &mut StepInfo) {
        let Some(worker_lead) = self.host.revoke_stall_present_for_draw() else {
            return;
        };
        if self.state.hidden
            || self.host.virtual_clock_enabled()
            || !self.host.app.rt().animating
        {
            return;
        }
        let after = crate::time::now();
        let next_tick = self
            .host
            .win
            .as_ref()
            .and_then(|l| l.native.pacing.as_ref())
            .map(|p| p.tick_after(after));
        let Some(resample_at) =
            stall_resample_target(self.host.clock.last(), after, next_tick, worker_lead)
        else {
            return;
        };
        if let Some((animating, extra_dt)) = self
            .host
            .app
            .clock_resample_after_stall(&mut self.host.clock, resample_at)
        {
            self.state.ran_loop_step = false;
            self.state.clear_looped();
            self.state.frame_time = Some(resample_at);
            self.state.target = Some(resample_at);
            info.runtime_animating = animating;
            info.animating = animating;
            info.dt += extra_dt;
            info.presents_at = Some(resample_at);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    use super::*;
    use crate::window::host::stall_present::{StallLeaseCore, TurnOutcome, WorkerWake};

    fn eligible_gate() -> StallPrestepGate {
        StallPrestepGate {
            stall_active: true,
            live_visible: true,
            surface_matches: true,
            ..StallPrestepGate::default()
        }
    }

    #[test]
    fn prestep_gate_rejects_every_unsafe_condition() {
        assert!(eligible_gate().eligible());
        assert!(!StallPrestepGate { stall_active: false, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { hidden: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { live_resize: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { resizing: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { window_frame_pending: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { frame_moving: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { native_blocking: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { virtual_clock: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { has_compositor: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { live_visible: false, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { surface_matches: false, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { pose_only: true, ..eligible_gate() }.eligible());
        assert!(!StallPrestepGate { needs_reblend: true, ..eligible_gate() }.eligible());
    }

    #[test]
    fn resample_target_stays_monotonic_past_worker_lead_and_next_tick() {
        let base = crate::time::now();
        let stepped_to = base + Duration::from_millis(33);
        let after = base + Duration::from_millis(167);
        let lead = Duration::from_millis(14);

        // Next vsync is sooner than `after + lead`: clamp to `after + lead` so we never snap
        // behind a worker frame that started just before `after`.
        assert_eq!(
            stall_resample_target(stepped_to, after, Some(base + Duration::from_millis(168)), lead),
            Some(after + lead),
        );
        // Next vsync is further ahead than `after + lead`: follow the display-link target.
        let next = base + Duration::from_millis(184);
        assert_eq!(
            stall_resample_target(stepped_to, after, Some(next), lead),
            Some(next),
        );
        // Unpaced: uses `after + lead`.
        assert_eq!(
            stall_resample_target(stepped_to, after, None, lead),
            Some(after + lead),
        );
        // Already stepped at or past the candidate target: no resample needed.
        assert_eq!(
            stall_resample_target(after + lead, after, None, lead),
            None,
        );
        assert_eq!(
            stall_resample_target(after + lead + Duration::from_millis(5), after, None, lead),
            None,
        );
    }

    #[test]
    fn drain_keeps_stall_present_only_for_pure_cpu_updates() {
        assert!(drain_keeps_stall_present(true, false, false, false));
        assert!(!drain_keeps_stall_present(false, false, false, false));
        assert!(!drain_keeps_stall_present(true, true, false, false));
        assert!(!drain_keeps_stall_present(true, false, true, false));
        assert!(!drain_keeps_stall_present(true, false, false, true));
    }

    #[test]
    fn worker_presents_during_blocked_prestep_and_joins_before_acquire() {
        let core = Arc::new(StallLeaseCore::<()>::new());
        let worker_core = Arc::clone(&core);
        let (drew_tx, drew_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_done = Arc::new(AtomicBool::new(false));
        let worker_done_flag = Arc::clone(&worker_done);

        let handle = std::thread::spawn(move || {
            if let WorkerWake::Run { epoch, .. } = worker_core.wait_next() {
                drew_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                worker_done_flag.store(true, Ordering::Release);
                worker_core.finish_turn(
                    epoch,
                    TurnOutcome::Disarm {
                        wrote_gpu: true,
                        record: None,
                    },
                );
            }
        });

        // Arm before the simulated blocking handler/view step; do not revoke until it finishes.
        let _epoch = core.arm((), crate::time::now());
        drew_rx.recv_timeout(Duration::from_secs(2)).expect("worker ran during CPU step");
        let revoker_core = Arc::clone(&core);
        let revoker = std::thread::spawn(move || revoker_core.revoke());
        release_tx.send(()).unwrap();
        let outcome = revoker.join().unwrap();
        assert!(worker_done.load(Ordering::Acquire), "revoke must wait for in-flight turn");
        assert!(outcome.drew_any);
        let _ = core.begin_shutdown();
        handle.join().unwrap();
    }
}
