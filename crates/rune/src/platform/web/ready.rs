//! First-readiness (`App::on_ready` / `WebIsland::on_ready`) and initial covered poll lifecycle
//! for [`Running`](super::Running).
//!
//! Ensures web apps and islands mounted covered (offscreen, hidden tab, or `display: none` /
//! `0x0`) still run `on_ready` and an initial covered `AppSpec::poll` without configuring a
//! WebGPU swapchain, allocating a CPU backing store, or marking `web.first.presented`.

use crate::platform::web::app::WebAppExt as _;
use std::time::Duration;

use rune_window::window::Window;

use crate::time::Instant;

use super::{
    Running, after, panic_hook,
    web_math::{
        self,
        ready::{WebFirstReadyEffect, WebFirstReadyEvent},
    },
};

impl Running {
    /// Whether this canvas is currently covered (hidden tab, `0x0` / `display: none` suspended,
    /// or `IntersectionObserver` occluded).
    #[inline]
    pub(super) fn is_covered_now(&self) -> bool {
        web_math::web_surface_covered(
            self.is_doc_hidden(),
            self.suspended,
            self.raf_wake.is_occluded(),
        )
    }

    /// Pending `READY_FALLBACK` deadline while waiting for Frame 0, or `None` once fired/disarmed.
    #[inline]
    pub(super) fn first_ready_deadline(&self) -> Option<Instant> {
        self.first_ready.deadline()
    }

    /// Folds [`Self::first_ready_deadline`] into `earliest` when it arrives sooner.
    #[inline]
    pub(super) fn fold_first_ready_deadline(&self, earliest: &mut Option<Instant>) {
        if let Some(at) = self.first_ready_deadline()
            && earliest.is_none_or(|best| at < best)
        {
            *earliest = Some(at);
        }
    }

    /// Disarms `first_ready` on close, quit, or unmount so `on_ready` never runs for a retired
    /// canvas (including any queued zero-delay task).
    pub(super) fn disarm_first_ready(&mut self) {
        self.ready_alive.set(false);
        let _ = self.first_ready.step(WebFirstReadyEvent::Disarm);
        self.on_ready = None;
    }

    /// Schedules `App::on_ready` / `WebIsland::on_ready` once in a zero-delay browser task so
    /// input arriving with Frame 0 is handled first and `self.running` is never borrowed when the
    /// callback runs.
    pub(super) fn fire_on_ready_once(&mut self) {
        self.window_handle.set_ready(true);
        let Some(mut ready) = self.on_ready.take() else {
            return;
        };
        let handle = self.window_handle.clone();
        let target = self.panic_target.clone();
        let alive = self.ready_alive.clone();
        after(Duration::ZERO, move || {
            if !alive.get() {
                return;
            }
            let _island = target.enter();
            let _phase = panic_hook::enter_phase(crate::PanicPhase::Update);
            ready(&handle);
        });
    }

    /// Runs one initial covered `AppSpec::poll` pass when this canvas has not yet polled or
    /// presented, arming initial wakes while keeping the GPU surface unconfigured, CPU backing
    /// unallocated, and `self.presented == false`. Returns `(polled_now, should_end)`.
    pub(super) fn run_initial_covered_poll(&mut self, window: &Window) -> (bool, bool) {
        if self.presented || self.initial_covered_polled || self.app.rt().stats.commits > 0 {
            return (false, false);
        }
        self.initial_covered_polled = true;
        let _island = self.panic_target.enter();
        let _phase = panic_hook::enter_phase(crate::PanicPhase::Poll);
        let dirty = self.app.covered_wake();
        self.app.rt_mut().schedule_pending_wakes();
        if dirty || self.app.rt().needs_commit() || self.app.rt().live_pending() {
            self.note_covered_dirty();
        }
        self.commit_requests(window);
        let should_end = self.take_quit_or_consent();
        if should_end {
            self.disarm_first_ready();
        }
        (true, should_end)
    }

    /// Initializes [`Self::first_ready`] right after startup. When `start_covered` is true, runs
    /// the initial covered poll and schedules `on_ready` without drawing or configuring the GPU
    /// surface. Returns `true` if the initial covered poll asked to quit/unmount.
    pub(super) fn init_first_ready(
        &mut self,
        now: Instant,
        start_covered: bool,
        window: &Window,
    ) -> bool {
        let run_ready = self
            .first_ready
            .step(WebFirstReadyEvent::Opened {
                now,
                covered: start_covered,
            })
            .into_iter()
            .any(|e| e == WebFirstReadyEffect::RunOnReady);
        if !run_ready {
            return false;
        }
        self.note_covered_dirty();
        let (_, should_end) = self.run_initial_covered_poll(window);
        if should_end {
            return true;
        }
        self.fire_on_ready_once();
        false
    }

    /// Steps [`Self::first_ready`] when Frame 0 draws and presents, scheduling `on_ready` only
    /// if it has not already fired while covered.
    pub(super) fn on_first_frame_presented(&mut self) {
        if self
            .first_ready
            .step(WebFirstReadyEvent::Drawn)
            .into_iter()
            .any(|e| e == WebFirstReadyEffect::RunOnReady)
        {
            self.fire_on_ready_once();
        }
    }

    /// Steps [`Self::first_ready`] when a redraw attempt skips or misses for coverage before
    /// Frame 0 presents. Returns `(polled_now, should_end)`.
    pub(super) fn on_covered_frame_skipped(
        &mut self,
        window: &Window,
        already_stepped: bool,
    ) -> (bool, bool) {
        let run_ready = self
            .first_ready
            .step(WebFirstReadyEvent::SkippedCovered)
            .into_iter()
            .any(|e| e == WebFirstReadyEffect::RunOnReady);
        if !run_ready {
            return (false, false);
        }
        self.note_covered_dirty();
        let (polled_now, should_end) = if already_stepped {
            (false, false)
        } else {
            self.run_initial_covered_poll(window)
        };
        if should_end {
            return (polled_now, true);
        }
        self.fire_on_ready_once();
        (polled_now, false)
    }

    /// Drains an expired `READY_FALLBACK` deadline at `now` (`about_to_wait` /
    /// `ResumeTimeReached`). Clears any suppressed armed `rAF` so newly scheduled `WaitUntil`
    /// poll timers never starve behind `WebRafPhase::Armed -> WaitOnly`. Returns `true` if the
    /// initial covered poll asked to quit/unmount.
    pub(super) fn poll_first_ready_fallback(&mut self, window: &Window, now: Instant) -> bool {
        let run_ready = self
            .first_ready
            .step(WebFirstReadyEvent::Tick { now })
            .into_iter()
            .any(|e| e == WebFirstReadyEffect::RunOnReady);
        if !run_ready {
            return false;
        }
        web_math::ready::on_first_ready_fallback_raf(&mut self.raf_wake);
        let (_, should_end) = self.run_initial_covered_poll(window);
        if should_end {
            return true;
        }
        self.fire_on_ready_once();
        false
    }

    /// Finishes a covered `Wake::Start` / `Wake::Ready` turn after `start_app` already ran the
    /// initial covered poll, avoiding a duplicate `AppSpec::poll` via `apply_app_wake`.
    pub(super) fn finish_covered_start_wake(
        &mut self,
        window: &Window,
        had_updates: bool,
        dirty: bool,
    ) -> bool {
        if had_updates {
            self.app.rt_mut().schedule_pending_wakes();
        }
        if dirty {
            self.note_covered_dirty();
        }
        self.commit_requests(window);
        self.take_quit_or_consent()
    }
}
