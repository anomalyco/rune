//! macOS frame work-interval policy and turn scoping for `rune-host`.
//!
//! Builds on `rune_window::platform::macos::work_interval` (`os_workgroup_interval_t`) so
//! frame-leading event handlers and visible draws share one deadline-backed interval per turn,
//! finishing after draws (including deferred display ticks) and before idle housekeeping.
//!
//! Enabled by default on macOS; set `RUNE_WORK_INTERVAL=0` (or `false`/`off`/`no`) to disable.

use std::time::Duration;

use crate::time::Instant;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub use winit::platform::macos::work_interval::{
    WORK_INTERVAL_ENV, duration_to_ticks, parse_enabled,
};

/// Fallback refresh period (60 Hz) when no display-link or monitor period is known yet.
#[doc(hidden)]
pub const DEFAULT_REFRESH_PERIOD: Duration = Duration::from_nanos(16_666_667);

/// Lower bound on a frame's CPU work-interval budget so late-phase frames still pass a strictly
/// positive `deadline > start` to `os_workgroup_interval_start`.
#[doc(hidden)]
pub const MIN_BUDGET: Duration = Duration::from_millis(1);

/// Upper bound on a frame's CPU work-interval budget (half of a 60 Hz frame), leaving the rest of
/// the refresh period for GPU execution and WindowServer compositing.
#[doc(hidden)]
pub const MAX_BUDGET: Duration = Duration::from_nanos(8_333_333);

/// Converts a cached display refresh rate in Hz into a frame period, ignoring non-finite or
/// out-of-range values.
#[inline]
#[doc(hidden)]
pub fn period_from_hz(hz: Option<f64>) -> Option<Duration> {
    let hz = hz.filter(|&v| v.is_finite() && (1.0..=1000.0).contains(&v))?;
    Some(Duration::from_secs_f64(1.0 / hz))
}

/// Computes the CPU work-interval budget for a visible frame from the display's refresh period and
/// optional display-link target timestamp.
///
/// Uses half the refresh period (capped at [`MAX_BUDGET`]) so the CPU finishes with headroom for
/// GPU work and compositing, and tightens to the remaining time before `target` on late-phase
/// callbacks (floored at [`MIN_BUDGET`]).
#[inline]
#[doc(hidden)]
pub fn frame_budget(
    refresh_period: Option<Duration>,
    target: Option<Instant>,
    now: Instant,
) -> Duration {
    let period = refresh_period
        .filter(|p| !p.is_zero())
        .unwrap_or(DEFAULT_REFRESH_PERIOD);
    let half = period / 2;
    let budget = match target {
        Some(t) => half.min(t.saturating_duration_since(now)),
        None => half,
    };
    budget.clamp(MIN_BUDGET, MAX_BUDGET)
}

/// Returns whether a `WindowEvent` should open the turn-scoped macOS work interval before its
/// handler runs.
///
/// Excludes teardown, origin-only moves, occlusion-entered, and `RedrawRequested` (which enters
/// `host_step::run_step` directly: it stays inside any interval an earlier handler opened, and
/// otherwise lets `run_step` skip `Gate::Skip` frames and tighten the budget to the display-link
/// target timestamp).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)]
pub fn window_event_leads_to_frame(event: &winit::event::WindowEvent) -> bool {
    use winit::event::WindowEvent;
    !matches!(
        event,
        WindowEvent::ActivationTokenDone { .. }
            | WindowEvent::Destroyed
            | WindowEvent::Moved(_)
            | WindowEvent::Occluded(true)
            | WindowEvent::RedrawRequested
    )
}

/// Returns whether a slot-targeted `WakeEvent` should open the turn-scoped macOS work interval
/// before its handler runs.
///
/// `DisplayTick` and `FrameSlot` are intentionally left to `host_step::run_step` when no earlier
/// handler opened a turn interval, preserving `Gate::Skip` exclusion, stale-ticket rejection, and
/// late-phase display-link target tightening; when an earlier handler did open one, their draws
/// still execute inside it before [`finish_turn`].
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)]
pub fn wake_event_leads_to_frame(event: &crate::window::WakeEvent) -> bool {
    use crate::window::WakeEvent;
    matches!(
        event,
        WakeEvent::App(_)
            | WakeEvent::Live(_)
            | WakeEvent::Window(_, _)
            | WakeEvent::ReleaseFirstPresent(_)
            | WakeEvent::Frame(_, _)
            | WakeEvent::OuterFrame(_, _, _)
            | WakeEvent::Zoom(_)
            | WakeEvent::FullScreen(_, _)
            | WakeEvent::ColorScheme(_, _)
            | WakeEvent::WindowBackdrop(_, _)
            | WakeEvent::WindowTransparent(_, _)
            | WakeEvent::SystemChrome(_, _)
            | WakeEvent::EdrChanged(_)
    )
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::Cell;
    use std::marker::PhantomData;
    use std::time::Duration;

    use winit::platform::macos::work_interval as platform;

    thread_local! {
        /// Tracks whether [`begin_turn`] owns the currently active interval on this thread so
        /// [`finish_turn`] never closes an independently scoped [`WorkIntervalGuard`].
        static TURN_ACTIVE: Cell<bool> = const { Cell::new(false) };
    }

    /// RAII guard that finishes a frame-scoped macOS work interval on drop.
    #[doc(hidden)]
    pub struct WorkIntervalGuard {
        _not_send: PhantomData<*const ()>,
    }

    impl Drop for WorkIntervalGuard {
        fn drop(&mut self) {
            platform::finish();
        }
    }

    /// Begins a frame-scoped macOS work interval with the given CPU `budget`, or returns `None`
    /// when the interval is still initializing off-thread, disabled, unavailable, or already
    /// active (including when [`begin_turn`] already opened the turn's interval or during a
    /// re-entrant nested frame draw).
    #[doc(hidden)]
    pub fn begin(budget: Duration) -> Option<WorkIntervalGuard> {
        // Construct lazily via `then` (not `then_some`) so a `false` return never drops a guard
        // and prematurely calls `platform::finish()` on an already-active interval.
        platform::begin(budget).then(|| WorkIntervalGuard { _not_send: PhantomData })
    }

    /// Begins a turn-scoped macOS work interval ahead of a frame-leading callback.
    ///
    /// Does nothing when an interval is already active, still initializing off-thread (starting
    /// background warm-up on the first call), disabled, or unavailable. Pair with [`finish_turn`]
    /// after the turn's draws and before idle housekeeping.
    #[doc(hidden)]
    pub fn begin_turn(budget: Duration) {
        if TURN_ACTIVE.try_with(Cell::get).unwrap_or(true) {
            return;
        }
        if platform::begin(budget) {
            let _res = TURN_ACTIVE.try_with(|c| c.set(true));
        }
    }

    /// Finishes the turn-scoped macOS work interval opened by [`begin_turn`], if any.
    #[doc(hidden)]
    pub fn finish_turn() {
        if TURN_ACTIVE.try_with(|c| c.replace(false)).unwrap_or(false) {
            platform::finish();
        }
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use native::{WorkIntervalGuard, begin, begin_turn, finish_turn};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_from_hz_validates_range() {
        assert_eq!(period_from_hz(None), None);
        assert_eq!(period_from_hz(Some(0.0)), None);
        assert_eq!(period_from_hz(Some(-60.0)), None);
        assert_eq!(period_from_hz(Some(f64::NAN)), None);
        assert_eq!(period_from_hz(Some(f64::INFINITY)), None);
        assert_eq!(period_from_hz(Some(2000.0)), None);
        let p60 = period_from_hz(Some(60.0)).unwrap();
        assert!((p60.as_secs_f64() - 1.0 / 60.0).abs() < 1e-6);
        let p120 = period_from_hz(Some(120.0)).unwrap();
        assert!((p120.as_secs_f64() - 1.0 / 120.0).abs() < 1e-6);
    }

    #[test]
    fn frame_budget_uses_half_period_and_clamps_to_target_and_bounds() {
        let now = crate::time::now();
        // Unknown or zero period falls back to half of 60 Hz (MAX_BUDGET).
        assert_eq!(frame_budget(None, None, now), MAX_BUDGET);
        assert_eq!(frame_budget(Some(Duration::ZERO), None, now), MAX_BUDGET);
        // 60 Hz -> ~8.33 ms; 120 Hz -> ~4.17 ms; 30 Hz -> capped at MAX_BUDGET.
        assert_eq!(frame_budget(Some(Duration::from_nanos(16_666_667)), None, now), MAX_BUDGET);
        assert_eq!(
            frame_budget(Some(Duration::from_nanos(8_333_334)), None, now),
            Duration::from_nanos(4_166_667),
        );
        assert_eq!(frame_budget(Some(Duration::from_millis(33)), None, now), MAX_BUDGET);
        // Distant target keeps half-period; near target tightens; past target floors at MIN_BUDGET.
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now + Duration::from_millis(15)), now),
            MAX_BUDGET,
        );
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now + Duration::from_millis(3)), now),
            Duration::from_millis(3),
        );
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(now), now),
            MIN_BUDGET,
        );
        let earlier = now.checked_sub(Duration::from_millis(5)).unwrap_or(now);
        assert_eq!(
            frame_budget(Some(DEFAULT_REFRESH_PERIOD), Some(earlier), now),
            MIN_BUDGET,
        );
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[test]
    fn window_event_classification_matches_frame_leading_handlers() {
        use winit::dpi::{PhysicalPosition, PhysicalSize};
        use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
        use winit::window::Theme;

        assert!(window_event_leads_to_frame(&WindowEvent::Focused(true)));
        assert!(window_event_leads_to_frame(&WindowEvent::Resized(PhysicalSize::new(800, 600))));
        assert!(window_event_leads_to_frame(&WindowEvent::ThemeChanged(Theme::Dark)));
        assert!(window_event_leads_to_frame(&WindowEvent::Occluded(false)));
        assert!(window_event_leads_to_frame(&WindowEvent::CloseRequested));
        assert!(window_event_leads_to_frame(&WindowEvent::MouseInput {
            device_id: DeviceId(0),
            state: ElementState::Pressed,
            button: MouseButton::Left,
            time: None,
        }));

        assert!(!window_event_leads_to_frame(&WindowEvent::Destroyed));
        assert!(!window_event_leads_to_frame(&WindowEvent::Moved(PhysicalPosition::new(10, 20))));
        assert!(!window_event_leads_to_frame(&WindowEvent::Occluded(true)));
        assert!(!window_event_leads_to_frame(&WindowEvent::RedrawRequested));
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[test]
    fn wake_event_classification_matches_frame_leading_handlers() {
        use crate::window::WakeEvent;

        assert!(wake_event_leads_to_frame(&WakeEvent::App(0)));
        assert!(wake_event_leads_to_frame(&WakeEvent::Live(0)));
        assert!(wake_event_leads_to_frame(&WakeEvent::ReleaseFirstPresent(0)));
        assert!(wake_event_leads_to_frame(&WakeEvent::Zoom(0)));
        assert!(wake_event_leads_to_frame(&WakeEvent::EdrChanged(0)));
        assert!(wake_event_leads_to_frame(&WakeEvent::WindowTransparent(0, true)));

        assert!(!wake_event_leads_to_frame(&WakeEvent::DisplayTick(0)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::FrameSlot(0, 1)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::Flash(0, None)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::Position(0, (0, 0))));
        assert!(!wake_event_leads_to_frame(&WakeEvent::Level(0, true)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::KeepAwake(0, true)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::A11y(0)));
        assert!(!wake_event_leads_to_frame(&WakeEvent::MemoryWarning));
        assert!(!wake_event_leads_to_frame(&WakeEvent::QuitCleanup));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_turn_interval_nests_frame_guard_without_early_finish() {
        if !parse_enabled(rune_core::env::var(WORK_INTERVAL_ENV).as_deref()) {
            return;
        }
        winit::platform::macos::work_interval::warm();
        let deadline = crate::time::now() + Duration::from_secs(5);
        let mut ready_guard = None;
        while ready_guard.is_none() {
            assert!(
                crate::time::now() < deadline,
                "timed out waiting for background work interval initialization",
            );
            ready_guard = begin(Duration::from_millis(8));
            if ready_guard.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // `finish_turn` must not close an independently owned `WorkIntervalGuard`.
        finish_turn();
        assert!(begin(Duration::from_millis(8)).is_none());
        drop(ready_guard);

        // Once a turn interval is open, nested frame guards are `None` so they keep it open until
        // `finish_turn` runs after draws.
        begin_turn(Duration::from_millis(8));
        assert!(begin(Duration::from_millis(4)).is_none());
        begin_turn(Duration::from_millis(4));
        assert!(begin(Duration::from_millis(4)).is_none());
        finish_turn();
        // A subsequent standalone frame draw can acquire its own guard again.
        let guard = begin(Duration::from_millis(4)).expect("interval should be free after finish_turn");
        drop(guard);
    }
}
