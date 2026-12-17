//! Per-window render and wake scheduling for the headless inspect loop.

use std::time::Duration;

use super::super::windows::{HostedWindow, WindowPool};
use super::dispatch::HeadlessInspectBridge;
use crate::frame::clock::FrameClock;
use crate::time::Instant;

#[doc(hidden)] pub fn poll_hidden_window(win: &mut HostedWindow, clock: &mut FrameClock, now: Instant) {
    if !win.inspect.host.virtual_clock_enabled() {
        let gap = now.saturating_duration_since(clock.last()).as_secs_f64();
        if gap > 0.0 {
            win.app.rt_mut().clock += gap;
        }
        clock.hold(now);
    }
    win.app.with_driver(&mut |rt, app| {
        if rt.has_pending_clipboard() || rt.stale() {
            rt.hidden_timer_frame(app);
            let wake_clock = rt.polled_at();
            rt.drain_hidden_input(app, wake_clock);
        } else {
            rt.hidden_wake(app);
        }
        if rt.has_pending_input() {
            rt.hidden_timer_frame(app);
        }
    });
}

#[doc(hidden)] pub fn window_needs_immediate_render(win: &HostedWindow) -> bool {
    if win.finished() || !win.visible() {
        return false;
    }
    let rt = win.app.rt();
    win.inspect.presented_frame == 0
        || win.inspect.redraw
        || win.inspect.woken
        || win.inspect.host.has_pending_virtual_dt()
        || rt.has_pending_input()
        || rt.has_pending_clipboard()
        || rt.has_pending_frame_captures()
        || rt.stale()
}

#[doc(hidden)] pub fn window_needs_immediate_work(win: &HostedWindow) -> bool {
    if win.finished() {
        return false;
    }
    if !win.visible() {
        return win.inspect.woken;
    }
    window_needs_immediate_render(win)
}

#[doc(hidden)] pub fn window_wants_paced_ticks(win: &HostedWindow) -> bool {
    if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
        return false;
    }
    let rt = win.app.rt();
    rt.animating
        || win.app.compositor_animating()
        || win.inspect.compositor_animating
        || win.frame_anim.is_some()
        || win.app.overlay_fading()
        || rt.wake_deadline().is_some_and(|due| due <= rt.clock)
}

fn timer_wake_instant(win: &HostedWindow, clock: &FrameClock) -> Option<Instant> {
    if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
        return None;
    }
    let rt = win.app.rt();
    let due = rt.wake_deadline()?;
    let wait_s = (due - rt.clock).max(0.0);
    let dur = Duration::try_from_secs_f64(wait_s).ok()?;
    clock.last().checked_add(dur)
}

#[doc(hidden)] pub fn window_should_render_now(
    win: &HostedWindow,
    clock: &FrameClock,
    next_tick: Option<Instant>,
    now: Instant,
) -> bool {
    if window_needs_immediate_render(win) {
        return true;
    }
    if !win.inspect.host.virtual_clock_enabled() {
        if next_tick.is_some_and(|t| now >= t) {
            return true;
        }
        if timer_wake_instant(win, clock).is_some_and(|t| now >= t) {
            return true;
        }
    }
    false
}

#[doc(hidden)] pub fn sanitize_tick_dur(fps: f64) -> Duration {
    const MIN: Duration = Duration::from_micros(100);
    const MAX: Duration = Duration::from_secs(3600);
    if fps.is_finite() && fps > 0.0 {
        Duration::try_from_secs_f64(1.0 / fps)
            .unwrap_or(MAX)
            .clamp(MIN, MAX)
    } else {
        Duration::from_secs_f64(1.0 / 60.0)
    }
}

#[doc(hidden)] pub fn next_paced_tick(prev: Option<Instant>, now: Instant, tick_dur: Duration) -> Instant {
    match prev.and_then(|t| t.checked_add(tick_dur)) {
        Some(next) if next > now => next,
        _ => now.checked_add(tick_dur).unwrap_or(now),
    }
}

#[doc(hidden)] pub fn compute_next_deadline(
    pool: &WindowPool,
    bridge: &HeadlessInspectBridge,
    clocks: &[FrameClock],
    next_ticks: &[Option<Instant>],
    wall_start: Instant,
    run_deadline: Option<Instant>,
) -> Option<Instant> {
    let mut earliest = bridge.next_deadline();
    let mut consider = |candidate: Option<Instant>| {
        if let Some(t) = candidate {
            earliest = Some(match earliest {
                Some(cur) => cur.min(t),
                None => t,
            });
        }
    };
    consider(run_deadline);
    if let Some(cleanup_t) = pool.cleanup_deadline()
        && let Ok(dur) = Duration::try_from_secs_f64(cleanup_t.max(0.0))
    {
        consider(wall_start.checked_add(dur));
    }
    for (i, win) in pool.windows.iter().enumerate() {
        if win.finished() || !win.visible() || win.inspect.host.virtual_clock_enabled() {
            continue;
        }
        consider(next_ticks.get(i).copied().flatten());
        if let Some(clock) = clocks.get(i) {
            consider(timer_wake_instant(win, clock));
        }
    }
    earliest
}
