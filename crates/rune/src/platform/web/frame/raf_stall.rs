//! Single-slot cancellable `requestAnimationFrame` stall watchdog and `Stalled` lifecycle helpers
//! for `platform::web`.
//!
//! When a visible, unoccluded, non-suspended canvas's armed rAF goes undelivered past
//! [`WEB_RAF_STALL`] (for example in a backgrounded Electron `<webview>` whose
//! `document.visibilityState` stays `"visible"`), [`Running::promote_raf_stall_if_due`]
//! transitions `Armed -> Stalled { dirty: true }` and performs wake-only handling (clearing
//! deferred frame-cap state and pausing motion/caret wakes without altering `rt.live_visible()`,
//! stepping unseen rest, evicting caches, or unconfiguring the WebGPU surface). Destructive rest
//! and surface teardown remain reserved for confirmed `Occluded(true)` or `document.hidden`.
//!
//! At most one cancellable `Wake::SyncTimer` watchdog timer stays in flight at a time, while
//! incoming wakes (`Wake::App`, `Wake::SyncGroup`, `ResumeTimeReached`, `about_to_wait`, and
//! island wake paths) also promote inline so active streams do not depend on `setTimeout` while
//! Chromium throttles background timers.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_core::time::web_timers::OneShotTimer;
use rune_window::event_loop::{ActiveEventLoop, EventLoopProxy};
use rune_window::window::Window;

use crate::platform::web::app::WebAppExt as _;
use crate::time::Instant;

use super::super::{
    Browser, Running, Wake, panic_hook,
    web_math::{
        self,
        raf_wake::{
            WEB_RAF_STALL, WebRafEffect, WebRafEvent, check_web_raf_stall,
            request_web_redraw_capped, step_web_raf, web_raf_stall_remaining,
            web_raf_watchdog_delay, web_timer_wake_covered,
        },
    },
};

/// Retry delay when a timer wake or `about_to_wait` finds `Running` already borrowed by a
/// re-entrant callback, avoiding both dropped wakes and a tight zero-delay spin.
pub(in crate::platform::web) const BUSY_BORROW_RETRY: Duration = Duration::from_millis(16);

/// Owned in-flight stall watchdog backed by [`OneShotTimer`] (opaque JS timer ID +
/// registration-time `clearTimeout` for fake-clock compatibility) paired with a `panic_hook`
/// cleanup guard so fatal panic or `rune::web::shutdown()` also cancels it.
struct RafStallWatchdog {
    timer: Rc<Cell<Option<OneShotTimer>>>,
    _cleanup: panic_hook::CleanupGuard,
}

impl Drop for RafStallWatchdog {
    fn drop(&mut self) {
        drop(self.timer.take());
    }
}

thread_local! {
    static WATCHDOG: Cell<Option<RafStallWatchdog>> = const { Cell::new(None) };
}

fn watchdog_is_armed() -> bool {
    WATCHDOG.with(|cell| {
        let active = cell.take();
        let armed = active.is_some();
        cell.set(active);
        armed
    })
}

/// Cancels and drops any in-flight stall watchdog timer when the browser event loop exits.
pub(in crate::platform::web) fn clear_watchdog() {
    drop(WATCHDOG.with(Cell::take));
}

fn ceil_watchdog_delay_ms(delay: Duration) -> i32 {
    let extra = u128::from(delay.subsec_nanos() % 1_000_000 != 0);
    delay.as_millis().saturating_add(extra).clamp(1, i32::MAX as u128) as i32
}

fn arm_watchdog(proxy: &EventLoopProxy<Wake>, delay: Duration) {
    if panic_hook::is_panicked() || watchdog_is_armed() {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let ms = ceil_watchdog_delay_ms(delay);
    let proxy = proxy.clone();
    let Some(timer) = OneShotTimer::timeout(window.as_ref(), ms, move || {
        if !panic_hook::is_panicked() {
            proxy.send_event(Wake::SyncTimer).ok();
        }
    }) else {
        return;
    };
    if !timer.is_pending() || panic_hook::is_panicked() {
        return;
    }
    let timer_slot = Rc::new(Cell::new(Some(timer)));
    let cleanup_slot = Rc::clone(&timer_slot);
    let cleanup = panic_hook::register_cleanup(move || {
        drop(cleanup_slot.take());
        WATCHDOG.try_with(Cell::take).ok();
    });
    let prev = WATCHDOG.with(|cell| {
        cell.replace(Some(RafStallWatchdog { timer: timer_slot, _cleanup: cleanup }))
    });
    drop(prev);
}

fn arm_watchdog_if_active(proxy: &EventLoopProxy<Wake>, hidden: bool, suspended: bool, quitting: bool) {
    if !hidden && !suspended && !quitting {
        arm_watchdog(proxy, WEB_RAF_STALL);
    }
}

impl Running {
    /// Records a redraw request at `now` and arms the shared stall watchdog when entering `Armed`
    /// on an active, visible, non-suspended canvas.
    #[inline]
    pub(in crate::platform::web) fn note_redraw_requested_at(&mut self, now: Instant) -> bool {
        let was_armed = self.raf_wake.is_armed();
        let req = step_web_raf(&mut self.raf_wake, WebRafEvent::RequestRedraw { now })
            .into_iter()
            .any(|e| e == WebRafEffect::RequestRedraw);
        if !was_armed && self.raf_wake.is_armed() {
            arm_watchdog_if_active(
                &self.proxy,
                !self.shared.is_visible(),
                self.suspended,
                self.shared.quitting.load(Ordering::Acquire),
            );
        }
        req
    }

    /// Requests a redraw gated by [`Self::frame_cap`] at `now` and arms the shared stall watchdog
    /// when entering `Armed` on an active, visible, non-suspended canvas.
    #[inline]
    pub(in crate::platform::web) fn note_redraw_requested_capped(&mut self, now: Instant) -> bool {
        let was_armed = self.raf_wake.is_armed();
        let req = request_web_redraw_capped(&mut self.raf_wake, &mut self.frame_cap, now)
            .into_iter()
            .any(|e| e == WebRafEffect::RequestRedraw);
        if !was_armed && self.raf_wake.is_armed() {
            arm_watchdog_if_active(
                &self.proxy,
                !self.shared.is_visible(),
                self.suspended,
                self.shared.quitting.load(Ordering::Acquire),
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
        }
    }

    /// Promotes `Armed -> Stalled { dirty: true }` at `now` when overdue on a visible,
    /// non-suspended canvas. Wake-only: clears deferred frame-cap state and pauses motion/caret
    /// wakes without mutating `rt.live_visible()` or running destructive rest/surface cleanup.
    /// Returns `true` only on the transition into `Stalled`.
    pub(in crate::platform::web) fn promote_raf_stall_if_due(
        &mut self,
        hidden: bool,
        now: Instant,
    ) -> bool {
        if !check_web_raf_stall(&mut self.raf_wake, hidden, self.suspended, now) {
            return false;
        }
        self.frame_cap.clear_deferred();
        // Clear motion/caret wakes directly; keep live_visible() for apply_visibility's latch.
        let _ = web_math::in_canvas::machine::pause_motion_wake(self.app.rt_mut());
        true
    }

    /// Runs one immediate `covered_wake` (plus due in-canvas child wakes, soft `CoveredTrim` when
    /// dirty, and request commit) right after entering `Stalled` so wakes or timers that arrived
    /// before `WEB_RAF_STALL` elapsed are processed without waiting for another event.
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
        self.promote_raf_stall_if_due(hidden, now) && self.run_stalled_catch_up_wake(window, now)
    }
}

impl Browser {
    /// Handles the single `Wake::SyncTimer` watchdog wake: promotes overdue active `Armed`
    /// canvases (skipping only a quitting/terminal primary so surviving independent islands still
    /// get checked), then re-arms at most one timer for the earliest remaining `Armed` canvas.
    pub(in crate::platform::web) fn on_raf_stall_watchdog(&mut self, event_loop: &ActiveEventLoop) {
        clear_watchdog();
        if panic_hook::is_panicked() || event_loop.exiting() {
            return;
        }
        let now = crate::time::turn_now();
        let primary_quitting = self.shared.quitting.load(Ordering::Acquire) || self.terminal.failed();
        let primary_end = if !primary_quitting
            && let Some(window) = self.window.as_ref()
            && let Ok(mut running) = self.running.try_borrow_mut()
            && let Some(r) = &mut *running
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
        self.sync_raf_stall_watchdog(now, event_loop.exiting());
    }

    /// Ensures one watchdog timer is armed for the earliest remaining active, visible,
    /// non-suspended `Armed` canvas (primary or surviving independent island) when none is in
    /// flight and the browser loop is not exiting.
    pub(in crate::platform::web) fn sync_raf_stall_watchdog(&self, now: Instant, exiting: bool) {
        if panic_hook::is_panicked() || exiting || watchdog_is_armed() {
            return;
        }
        let primary_quitting = self.shared.quitting.load(Ordering::Acquire) || self.terminal.failed();
        let primary = self.running.try_borrow().ok().and_then(|running| {
            let r = running.as_ref()?;
            web_raf_stall_remaining(r.raf_wake, !self.shared.is_visible(), r.suspended, now)
        });
        let islands = self.islands.earliest_raf_stall_remaining(now);
        if let Some(delay) = web_raf_watchdog_delay([(primary_quitting, primary), (false, islands)]) {
            arm_watchdog(&self.proxy, delay);
        }
    }

    /// Promotes any overdue primary rAF before classifying a `ResumeTimeReached` turn.
    /// Returns `None` when `self.running` is already borrowed, or `Some((covered, primary_due))`.
    fn prepare_primary_timer_wake(&mut self, now: Instant) -> Option<(bool, bool)> {
        let hidden = !self.shared.is_visible();
        let mut running = self.running.try_borrow_mut().ok()?;
        let Some(r) = &mut *running else {
            return Some((false, false));
        };
        let entered = r.promote_raf_stall_if_due(hidden, now);
        let covered = web_timer_wake_covered(r.raf_wake, hidden, r.suspended);
        let primary_due = covered && (entered || r.covered_primary_timer_due(now));
        Some((covered, primary_due))
    }

    /// Handles the primary canvas's `ResumeTimeReached` wake without panicking if `self.running`
    /// is already borrowed by a re-entrant callback. When busy, leaves deadlines unconsumed so
    /// `about_to_wait` reschedules after [`BUSY_BORROW_RETRY`]. Returns `true` when the caller
    /// should stop processing this turn (primary retired or loop exiting).
    pub(in crate::platform::web) fn resume_primary_timer(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: Instant,
    ) -> bool {
        let ready_end = if let Some(window) = self.window.as_ref() {
            let Ok(mut running) = self.running.try_borrow_mut() else {
                return false;
            };
            running
                .as_mut()
                .is_some_and(|r| r.poll_first_ready_fallback(window, now))
        } else {
            false
        };
        if ready_end {
            self.retire_primary_or_end(event_loop);
            return true;
        }
        let Some((covered, primary_due)) = self.prepare_primary_timer_wake(now) else {
            return false;
        };
        let should_end = if covered {
            if primary_due {
                self.covered_wake(event_loop);
                if event_loop.exiting() {
                    return true;
                }
            }
            if let Some(window) = self.window.as_ref()
                && let Ok(mut running) = self.running.try_borrow_mut()
                && let Some(r) = &mut *running
            {
                r.finish_covered_timer_wake(window, now, primary_due)
            } else {
                false
            }
        } else if let Some(window) = self.window.as_ref()
            && let Ok(mut running) = self.running.try_borrow_mut()
            && let Some(r) = &mut *running
        {
            r.handle_visible_timer_wake(window, now)
        } else {
            false
        };
        if should_end {
            self.retire_primary_or_end(event_loop);
            return true;
        }
        false
    }
}
