//! Per-surface frame counts and spin-rate guard.
//!
//! Pure counters, rolling per-second rates, and spin state machine live in `rune-present`; this
//! module keeps the host `window::Missed -> SurfaceFailure` conversion and `winit::StartCause`
//! deadline-sleep check.

pub(crate) use rune_present::timing::surface_stats::read;
pub use rune_present::timing::surface_stats::{Pacing, SurfaceCounts, SurfaceStats};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rune_present::timing::surface_stats::{SurfaceFailure, SurfaceMeter};

/// Maps an internal surface-acquisition miss to `rune-present`'s failure category.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) const fn failure_from_missed(missed: crate::window::Missed) -> SurfaceFailure {
    match missed {
        crate::window::Missed::Occluded => SurfaceFailure::Occluded,
        crate::window::Missed::Timeout => SurfaceFailure::Timeout,
        crate::window::Missed::Outdated | crate::window::Missed::Unconfigured => {
            SurfaceFailure::Outdated
        }
    }
}

/// Whether the loop turned on a deadline that was still ahead when it slept: an overdue one
/// turns it at once, as a poll does.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn slept(cause: winit::event::StartCause) -> bool {
    matches!(
        cause,
        winit::event::StartCause::ResumeTimeReached { start, requested_resume }
            if requested_resume > start
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn surface_configure_count_tracks_totals_rates_summary_and_runtime_visibility() {
        use crate::{Env, Runtime, el};

        let mut meter = SurfaceMeter::new("main", Arc::default());
        let start = meter.started();
        let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
        rt.core_mut().host.surface_stats = Some(meter.shared());

        assert_eq!(rt.surface_stats().unwrap().totals.configures, 0);

        meter.configured();
        meter.configured();
        let immediate = rt.surface_stats().expect("attached surface stats");
        assert_eq!(
            immediate.totals.configures, 2,
            "configures publish immediately to totals"
        );
        assert_eq!(
            immediate.per_second.configures, 0,
            "rates wait for a whole second"
        );
        assert!(
            immediate.summary().contains("2 configures"),
            "{}",
            immediate.summary()
        );

        assert!(meter.tick_at(start + Duration::from_secs(1)).is_none());
        let rolled = meter.shared().lock().unwrap().clone();
        assert_eq!(rolled.totals.configures, 2);
        assert_eq!(rolled.per_second.configures, 2);

        for _ in 0..60 {
            meter.redraw(true);
            meter.presented();
        }
        assert!(meter.tick_at(start + Duration::from_secs(2)).is_none());
        let steady = meter.shared().lock().unwrap().clone();
        assert_eq!(steady.totals.configures, 2);
        assert_eq!(steady.per_second.configures, 0);

        let stale = steady.aged(start + Duration::from_secs(5));
        assert_eq!(stale.totals.configures, 2);
        assert_eq!(stale.per_second.configures, 0);
    }
}
