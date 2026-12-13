use super::{CaLinkState, FrameRateRange};

fn range(min: f32, max: f32, pref: f32) -> FrameRateRange {
    FrameRateRange {
        minimum: min,
        maximum: max,
        preferred: pref,
    }
}

#[test]
fn ca_link_state_pause_invalidates_promotion_range_so_unpause_reasserts() {
    let r120 = range(80.0, 120.0, 120.0);
    let r30 = range(15.0, 30.0, 30.0);
    let mut state = CaLinkState::new(true);

    // First active ProMotion cycle emits once and deduplicates steady ticks.
    assert_eq!(state.set_desired_range(Some(r120)), Some(r120));
    assert_eq!(state.set_desired_range(Some(r120)), None);
    assert!(state.set_paused(false));
    assert_eq!(state.applied_range(), Some(r120));

    // Pausing invalidates the cached non-default range so the next start() re-emits it.
    assert!(state.set_paused(true));
    assert_eq!(state.applied_range(), None);
    assert_eq!(state.set_desired_range(Some(r120)), Some(r120));
    assert_eq!(state.set_desired_range(Some(r120)), None);
    assert!(state.set_paused(false));

    // Pausing followed by Low Power Mode / 60 Hz panel writes DEFAULT to clear the stale vote.
    assert!(state.set_paused(true));
    assert_eq!(state.applied_range(), None);
    assert_eq!(state.set_desired_range(None), Some(FrameRateRange::DEFAULT));
    assert_eq!(state.applied_range(), Some(FrameRateRange::DEFAULT));
    assert_eq!(state.set_desired_range(None), None);
    assert!(state.set_paused(false));

    // Pausing from steady DEFAULT (60 Hz panel) preserves zero range writes on subsequent unpause.
    assert!(state.set_paused(true));
    assert_eq!(state.applied_range(), Some(FrameRateRange::DEFAULT));
    assert_eq!(state.set_desired_range(None), None);
    assert!(state.set_paused(false));

    // Pausing from a bounded sub-60 Hz cap also invalidates so resume re-asserts it.
    assert_eq!(state.set_desired_range(Some(r30)), Some(r30));
    assert!(state.set_paused(true));
    assert_eq!(state.applied_range(), None);
    assert_eq!(state.set_desired_range(Some(r30)), Some(r30));
}

#[test]
fn ca_link_state_focus_reassert_bounce_emits_fresh_promotion_range_while_active() {
    let r120 = range(80.0, 120.0, 120.0);
    let mut state = CaLinkState::new(true);

    // Active 120 Hz stream already holds r120.
    assert_eq!(state.set_desired_range(Some(r120)), Some(r120));
    assert!(state.set_paused(false));
    assert_eq!(state.set_desired_range(Some(r120)), None);

    // Clearing through DEFAULT (as `NativeBackend::reassert_promotion` does on `set_focused(true)`
    // and `sync_promotion(false, None)` does on idle) forces a fresh `setPreferredFrameRateRange:`.
    assert_eq!(state.set_desired_range(None), Some(FrameRateRange::DEFAULT));
    assert_eq!(state.set_desired_range(Some(r120)), Some(r120));
    assert_eq!(state.set_desired_range(Some(r120)), None);

    // After invalidate, neither pause nor reassert emits anything.
    assert!(state.invalidate());
    assert_eq!(state.applied_range(), None);
    assert_eq!(state.set_desired_range(None), None);
    assert_eq!(state.set_desired_range(Some(r120)), None);
}

#[test]
fn ca_actual_period_ns_measures_inter_callback_cadence_and_handles_coalescing() {
    let p60 = 1.0 / 60.0;
    let p120 = 1.0 / 120.0;

    // Single wedged 60 Hz callback (16.67 ms delta across 1 callback) reports ~16.67 ms.
    let wedged = super::ca_actual_period_ns(100.0, 100.0 + p60, 1).expect("60 Hz actual delta");
    assert!((15_000_000..=17_000_000).contains(&wedged));

    // Two healthy 120 Hz callbacks coalesced over 16.67 ms divide cleanly back to ~8.33 ms.
    let coalesced = super::ca_actual_period_ns(100.0, 100.0 + p60, 2).expect("2x 120 Hz ticks");
    assert!((8_000_000..9_000_000).contains(&coalesced));

    // Single healthy 120 Hz callback reports ~8.33 ms.
    let healthy = super::ca_actual_period_ns(100.0, 100.0 + p120, 1).expect("120 Hz actual delta");
    assert!((8_000_000..9_000_000).contains(&healthy));

    // Rejects zero callbacks, reversed/equal/non-positive/non-finite timestamps, and >1 s stalls.
    assert_eq!(super::ca_actual_period_ns(100.0, 100.0 + p60, 0), None);
    assert_eq!(super::ca_actual_period_ns(100.0, 100.0, 1), None);
    assert_eq!(super::ca_actual_period_ns(100.0, 99.0, 1), None);
    assert_eq!(super::ca_actual_period_ns(0.0, p60, 1), None);
    assert_eq!(super::ca_actual_period_ns(f64::NAN, 100.0, 1), None);
    assert_eq!(super::ca_actual_period_ns(100.0, 101.5, 1), None);
}
