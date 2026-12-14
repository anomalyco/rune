use super::*;

#[test]
fn remount_interval_differences_include_cross_boundary_reasons_once() {
    let before = RemountBlockerCounts {
        cross_boundary: 9,
        cross_boundary_reasons: CrossBoundaryCounts {
            layout_read: 9,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut after = before;
    after.cross_boundary += 3;
    after.cross_boundary_reasons.layout_read += 1;
    after.cross_boundary_reasons.shadow_check += 2;

    let delta = after.checked_delta_since(&before).unwrap();
    assert_eq!(delta.cross_boundary_reasons.layout_read, 1);
    assert_eq!(delta.cross_boundary_reasons.shadow_check, 2);
    assert_eq!(delta.cross_boundary, 3);
    assert_eq!(delta.total(), 3);

    // A subcounter reset can be hidden by growth in another category.
    after.cross_boundary_reasons.layout_read = 8;
    after.cross_boundary_reasons.shadow_check = 4;
    assert!(!after.is_monotonic_from(&before));
    assert!(after.checked_delta_since(&before).is_none());
}

#[test]
fn pacing_snapshot_monotonicity_and_delta_preserve_drain_gauges_and_diff_counters() {
    let mut before = PacingFastPathSnapshot::new().with_producer(7);
    before.hw_period_us = 8_333;
    before.effective_period_us = 8_333;
    before.drain_floor_us = 16_666;
    before.drain_plateau_us = 16_666;
    before.drain_last_pre_skip_lag_us = 25_000;
    before.drain_last_post_skip_lag_us = 16_666;
    before.drain_probes_improved = 2;
    before.drain_probes_unchanged = 3;
    before.drain_probes_inconclusive = 1;
    before.drain_floor_latches = 1;

    // Decreasing drain gauges stays monotonic while counters accumulate deltas.
    let mut after = before;
    after.drain_floor_us = 8_333;
    after.drain_plateau_us = 0;
    after.drain_last_pre_skip_lag_us = 16_666;
    after.drain_last_post_skip_lag_us = 100;
    after.drain_probes_improved += 3;
    after.drain_probes_unchanged += 1;
    after.drain_probes_inconclusive += 2;
    after.drain_floor_latches += 1;

    assert!(after.is_monotonic_from(&before));
    let delta = after.checked_delta_since(&before).unwrap();
    assert_eq!(delta.drain_floor_us, 8_333);
    assert_eq!(delta.drain_plateau_us, 0);
    assert_eq!(delta.drain_last_pre_skip_lag_us, 16_666);
    assert_eq!(delta.drain_last_post_skip_lag_us, 100);
    assert_eq!(delta.drain_probes_improved, 3);
    assert_eq!(delta.drain_probes_unchanged, 1);
    assert_eq!(delta.drain_probes_inconclusive, 2);
    assert_eq!(delta.drain_floor_latches, 1);

    // Regressing any monotonic drain counter invalidates continuity.
    let regressions: [fn(&mut PacingFastPathSnapshot); 4] = [
        |s| s.drain_probes_improved -= 4,
        |s| s.drain_probes_unchanged -= 2,
        |s| s.drain_probes_inconclusive -= 3,
        |s| s.drain_floor_latches -= 2,
    ];
    for regress in regressions {
        let mut bad = after;
        regress(&mut bad);
        assert!(!bad.is_monotonic_from(&before));
        assert!(bad.checked_delta_since(&before).is_none());
    }
}

#[test]
fn pacing_snapshot_tracks_watchdog_phase_shifts_and_signed_tick_gauges() {
    let mut before = PacingFastPathSnapshot::new().with_producer(11);
    before.watchdog_rebuilds = 1;
    before.ca_target_phase_shifts = 4;
    before.last_tick_age_us = 950;
    before.last_raw_lead_us = 1_500;
    before.last_tick_interval_us = 16_667;

    // Decreasing gauges (including negative `last_raw_lead_us`) preserves monotonicity while
    // cumulative counters diff cleanly.
    let mut after = before;
    after.watchdog_rebuilds += 2;
    after.ca_target_phase_shifts += 5;
    after.last_tick_age_us = 210;
    after.last_raw_lead_us = -700;
    after.last_tick_interval_us = 8_333;

    assert!(after.is_monotonic_from(&before));
    let delta = after.checked_delta_since(&before).unwrap();
    assert_eq!(delta.watchdog_rebuilds, 2);
    assert_eq!(delta.ca_target_phase_shifts, 5);
    assert_eq!(delta.last_tick_age_us, 210);
    assert_eq!(delta.last_raw_lead_us, -700);
    assert_eq!(delta.last_tick_interval_us, 8_333);

    // Regressing either monotonic counter invalidates continuity.
    let regressions: [fn(&mut PacingFastPathSnapshot); 2] = [
        |s| s.watchdog_rebuilds -= 3,
        |s| s.ca_target_phase_shifts -= 6,
    ];
    for regress in regressions {
        let mut bad = after;
        regress(&mut bad);
        assert!(!bad.is_monotonic_from(&before));
        assert!(bad.checked_delta_since(&before).is_none());
    }
}
