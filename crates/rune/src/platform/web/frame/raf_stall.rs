//! Zero-churn `requestAnimationFrame` stall watchdog and `Stalled` lifecycle helpers for
//! `platform::web`.
//!
//! When a visible, unoccluded canvas's armed rAF goes undelivered past [`WEB_RAF_STALL`] (for
//! example in a backgrounded Electron `<webview>` whose `document.visibilityState` stays
//! `"visible"`), [`Running::promote_raf_stall_if_due`] transitions `Armed -> Stalled { dirty: true }`
//! and runs the same pause/unseen-rest side effects as `Occluded(true)` without altering
//! `rt.live_visible()`. At most one `Wake::SyncTimer` watchdog timer stays in flight at a time,
//! while `Wake::App` / `SyncGroup` / `ResumeTimeReached` / `about_to_wait` also promote inline so
//! incoming wakes do not depend on `setTimeout` under Chromium's 1 Hz background-tab clamp.

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_window::event_loop::{ActiveEventLoop, EventLoopProxy};
use rune_window::window::Window;

use crate::platform::web::app::WebAppExt as _;
use crate::time::Instant;
use crate::window::RestEvent;

use super::super::{
    Browser, Running, Wake, after, panic_hook,
    web_math::{
        self,
        raf_wake::{
            WEB_RAF_STALL, WebRafEffect, WebRafEvent, check_web_raf_stall,
            request_web_redraw_capped, step_web_raf, web_raf_stall_remaining,
            web_timer_wake_covered,
        },
    },
};

thread_local! {
    static WATCHDOG_ARMED: Cell<bool> = const { Cell::new(false) };
}

/// Clears the single in-flight watchdog latch when the browser event loop exits.
pub(in crate::platform::web) fn clear_watchdog() {
    WATCHDOG_ARMED.with(|armed| armed.set(false));
}

/// Outcome of checking whether a canvas's armed rAF crossed [`WEB_RAF_STALL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::platform::web) struct StallPromotion {
    /// True only on the transition `Armed -> Stalled { dirty: true }`.
    pub(in crate::platform::web) entered: bool,
    /// True if an enter-stall `on_rest` hook requested quit/unmount.
    pub(in crate::platform::web) should_end: bool,
}

fn ceil_watchdog_delay(delay: Duration) -> Duration {
    let extra = u128::from(delay.subsec_nanos() % 1_000_000 != 0);
    let ms = delay
        .as_millis()
        .saturating_add(extra)
        .clamp(1, i32::MAX as u128) as u64;
    Duration::from_millis(ms)
}

fn arm_watchdog(proxy: &EventLoopProxy<Wake>, delay: Duration) {
    if panic_hook::is_panicked() || WATCHDOG_ARMED.with(Cell::get) {
        return;
    }
    WATCHDOG_ARMED.with(|armed| armed.set(true));
    let proxy = proxy.clone();
    after(ceil_watchdog_delay(delay), move || {
        proxy.send_event(Wake::SyncTimer).ok();
    });
}

fn arm_watchdog_if_visible(
    proxy: &EventLoopProxy<Wake>,
    hidden: bool,
    suspended: bool,
    delay: Duration,
) {
    if !hidden && !suspended {
        arm_watchdog(proxy, delay);
    }
}

impl Running {
    /// Records a redraw request at `now` and arms the shared stall watchdog when entering `Armed`
    /// on a visible, non-suspended canvas.
    #[inline]
    pub(in crate::platform::web) fn note_redraw_requested_at(&mut self, now: Instant) -> bool {
        let was_armed = self.raf_wake.is_armed();
        let req = step_web_raf(&mut self.raf_wake, WebRafEvent::RequestRedraw { now })
            .into_iter()
            .any(|e| e == WebRafEffect::RequestRedraw);
        if !was_armed && self.raf_wake.is_armed() {
            arm_watchdog_if_visible(
                &self.proxy,
                !self.shared.is_visible(),
                self.suspended,
                WEB_RAF_STALL,
            );
        }
        req
    }

    /// Requests a redraw gated by [`Self::frame_cap`] at `now` and arms the shared stall watchdog
    /// when entering `Armed` on a visible, non-suspended canvas.
    #[inline]
    pub(in crate::platform::web) fn note_redraw_requested_capped(&mut self, now: Instant) -> bool {
        let was_armed = self.raf_wake.is_armed();
        let req = request_web_redraw_capped(&mut self.raf_wake, &mut self.frame_cap, now)
            .into_iter()
            .any(|e| e == WebRafEffect::RequestRedraw);
        if !was_armed && self.raf_wake.is_armed() {
            arm_watchdog_if_visible(
                &self.proxy,
                !self.shared.is_visible(),
                self.suspended,
                WEB_RAF_STALL,
            );
        }
        req
    }

    /// Records `WindowEvent::RedrawRequested` and restores frame pacing, `CoveredTrim`, reveal
    /// tracks, and full repaint state when recovering from `WebRafPhase::Stalled`.
    #[inline]
    pub(in crate::platform::web) fn note_redraw_delivered_and_recover(&mut self) {
        let recovered = step_web_raf(&mut self.raf_wake, WebRafEvent::RedrawDelivered)
            .into_iter()
            .any(|e| e == WebRafEffect::RecoveredFromStall);
        if !recovered {
            return;
        }
        self.frame_touch.mark_full();
        self.last_presented = None;
        if self.shared.is_visible() && !self.suspended {
            self.frame_cap.reset_timing();
            self.reset_covered_trim();
            self.app.rt_mut().settle_reveal();
            self.reconfigure_webgpu_surface();
        }
    }

    /// Promotes `Armed -> Stalled { dirty: true }` at `now` when overdue on a visible,
    /// non-suspended canvas, running enter-stall pause and unseen-rest side effects once without
    /// mutating `rt.live_visible()`.
    pub(in crate::platform::web) fn promote_raf_stall_if_due(
        &mut self,
        hidden: bool,
        window: &Window,
        now: Instant,
    ) -> StallPromotion {
        if !check_web_raf_stall(&mut self.raf_wake, hidden, self.suspended, now) {
            return StallPromotion { entered: false, should_end: false };
        }
        let _island = self.panic_target.enter();
        let _phase = panic_hook::enter_phase(crate::PanicPhase::Update);
        self.frame_cap.clear_deferred();
        // Clear motion/caret wakes directly; keep live_visible() for apply_visibility's latch.
        let _ = web_math::in_canvas::machine::pause_motion_wake(self.app.rt_mut());
        let _ = self.step_rest(RestEvent::Unseen);
        let _ = self.unconfigure_webgpu_surface();
        let mut should_end = self.flush_pending_unseen_rest(window);
        self.frame_touch.mark_full();
        self.last_presented = None;
        self.commit_requests(window);
        should_end |= self.take_quit_or_consent();
        StallPromotion { entered: true, should_end }
    }

    /// Runs one immediate `covered_wake` (plus due in-canvas child wakes, `CoveredTrim` when dirty,
    /// and request commit) right after entering `Stalled` so wakes or timers that arrived before
    /// `WEB_RAF_STALL` elapsed are processed without waiting for another event.
    pub(in crate::platform::web) fn run_stalled_catch_up_wake(
        &mut self,
        window: &Window,
        now: Instant,
    ) -> bool {
        let _island = self.panic_target.enter();
        let _phase = panic_hook::enter_phase(crate::PanicPhase::Poll);
        let primary_dirty = self.app.covered_wake()
            || self.app.rt().needs_commit()
            || self.app.rt().live_pending();
        self.app.rt_mut().schedule_pending_wakes();
        if primary_dirty {
            self.note_covered_dirty();
        } else {
            self.commit_requests(window);
            if self.take_quit_or_consent() {
                return true;
            }
        }
        self.finish_covered_timer_wake(window, now, primary_dirty)
    }

    /// Promotes an overdue armed rAF and, when it just entered `Stalled`, runs
    /// [`Self::run_stalled_catch_up_wake`]. Returns `true` if the canvas requested quit/unmount.
    pub(in crate::platform::web) fn check_and_catch_up_raf_stall(
        &mut self,
        hidden: bool,
        window: &Window,
        now: Instant,
    ) -> bool {
        let stall = self.promote_raf_stall_if_due(hidden, window, now);
        if stall.should_end {
            return true;
        }
        stall.entered && self.run_stalled_catch_up_wake(window, now)
    }
}

impl Browser {
    /// Handles the single `Wake::SyncTimer` watchdog wake: promotes every overdue `Armed` canvas
    /// (running its immediate catch-up `covered_wake`), then re-arms at most one timer for the
    /// earliest remaining still-`Armed` canvas (or none when idle/covered/stalled).
    pub(in crate::platform::web) fn on_raf_stall_watchdog(&mut self, event_loop: &ActiveEventLoop) {
        clear_watchdog();
        if panic_hook::is_panicked()
            || self.terminal.failed()
            || self.shared.quitting.load(Ordering::Acquire)
        {
            return;
        }
        let now = crate::time::turn_now();
        let primary_end = if let Some(window) = self.window.as_ref()
            && let Some(r) = &mut *self.running.borrow_mut()
        {
            r.check_and_catch_up_raf_stall(!self.shared.is_visible(), window, now)
        } else {
            false
        };
        if primary_end {
            self.retire_primary_or_end(event_loop);
            if event_loop.exiting() {
                return;
            }
        }
        self.islands.check_raf_stalls(now);
        if self.islands.should_exit_loop() {
            event_loop.exit();
            return;
        }
        self.sync_raf_stall_watchdog(now);
    }

    /// Ensures one watchdog timer is armed for the earliest remaining visible, non-suspended
    /// `Armed` canvas when none is currently in flight.
    pub(in crate::platform::web) fn sync_raf_stall_watchdog(&self, now: Instant) {
        if panic_hook::is_panicked()
            || self.terminal.failed()
            || self.shared.quitting.load(Ordering::Acquire)
            || WATCHDOG_ARMED.with(Cell::get)
        {
            return;
        }
        let primary = self.running.try_borrow().ok().and_then(|running| {
            let r = running.as_ref()?;
            web_raf_stall_remaining(r.raf_wake, !self.shared.is_visible(), r.suspended, now)
        });
        let islands = self.islands.earliest_raf_stall_remaining(now);
        if let Some(delay) = [primary, islands].into_iter().flatten().min() {
            arm_watchdog(&self.proxy, delay);
        }
    }

    /// Promotes any overdue primary rAF before classifying a `ResumeTimeReached` turn.
    /// Returns `(covered, primary_due, should_end)`.
    pub(in crate::platform::web) fn prepare_primary_timer_wake(
        &mut self,
        now: Instant,
    ) -> (bool, bool, bool) {
        let hidden = !self.shared.is_visible();
        let Some(window) = self.window.as_ref() else {
            return (false, false, false);
        };
        let mut running = self.running.borrow_mut();
        let Some(r) = &mut *running else {
            return (false, false, false);
        };
        let stall = r.promote_raf_stall_if_due(hidden, window, now);
        if stall.should_end {
            return (true, false, true);
        }
        let covered = web_timer_wake_covered(r.raf_wake, hidden, r.suspended);
        let primary_due = covered && (stall.entered || r.covered_primary_timer_due(now));
        (covered, primary_due, false)
    }
}
