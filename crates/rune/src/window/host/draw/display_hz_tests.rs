//! TTL-cached `display_hz` state-machine tests (`DisplayHzEntry` / `DISPLAY_HZ_TTL`).

use std::time::Duration;

use crate::window::surface::win::{
    DISPLAY_HZ_TTL, DisplayHzEntry, DisplayHzEvent, DisplayHzOutcome,
};

#[test]
fn display_hz_caches_within_refresh_ttl_and_resamples_after_expiry() {
    let t0 = crate::time::now();
    let scale = 1.25f64.to_bits();
    let mut entry = DisplayHzEntry::default();

    // Cold entry misses and requests an OS sample.
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0,
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Sample,
    );

    // Sampled 120 Hz hits for the full `REFRESH_TTL` (1 s) without re-querying the OS.
    assert_eq!(
        entry.step(DisplayHzEvent::Sampled {
            hz: Some(120.0),
            scale_bits: scale,
            monitor_id: Some(0x1001),
            now: t0,
        }),
        DisplayHzOutcome::Hit(Some(120.0)),
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + DISPLAY_HZ_TTL - Duration::from_millis(1),
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Hit(Some(120.0)),
    );

    // At `>= DISPLAY_HZ_TTL`, expires cleanly and triggers one re-sample.
    let t1 = t0 + DISPLAY_HZ_TTL;
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t1,
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Sample,
    );

    // Unknown/virtual display (`None`) is also cached for `DISPLAY_HZ_TTL` so it does not spam
    // `EnumDisplaySettingsExW` every frame.
    assert_eq!(
        entry.step(DisplayHzEvent::Sampled {
            hz: None,
            scale_bits: scale,
            monitor_id: Some(0x1001),
            now: t1,
        }),
        DisplayHzOutcome::Hit(None),
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t1 + Duration::from_millis(500),
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Hit(None),
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t1 + DISPLAY_HZ_TTL,
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Sample,
    );
}

#[test]
fn display_hz_invalidates_immediately_on_scale_factor_change() {
    let t0 = crate::time::now();
    let scale_1x = 1.0f64.to_bits();
    let scale_15x = 1.5f64.to_bits();
    let mut entry = DisplayHzEntry::default();

    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(60.0),
        scale_bits: scale_1x,
        monitor_id: Some(0x2001),
        now: t0,
    });

    // Scale change invalidates immediately even 1 ms after sampling.
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + Duration::from_millis(1),
            scale_bits: scale_15x,
            monitor_check: None,
        }),
        DisplayHzOutcome::Sample,
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Sampled {
            hz: Some(144.0),
            scale_bits: scale_15x,
            monitor_id: Some(0x2002),
            now: t0 + Duration::from_millis(1),
        }),
        DisplayHzOutcome::Hit(Some(144.0)),
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + Duration::from_millis(20),
            scale_bits: scale_15x,
            monitor_check: None,
        }),
        DisplayHzOutcome::Hit(Some(144.0)),
    );
}

#[test]
fn display_hz_invalidates_on_monitor_change_and_explicit_invalidate() {
    let t0 = crate::time::now();
    let scale = 1.0f64.to_bits();
    let mut entry = DisplayHzEntry::default();

    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(60.0),
        scale_bits: scale,
        monitor_id: Some(0xAAA1),
        now: t0,
    });

    // Focus/resize on the SAME monitor keeps the cached rate without re-querying.
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + Duration::from_millis(16),
            scale_bits: scale,
            monitor_check: Some(Some(0xAAA1)),
        }),
        DisplayHzOutcome::Hit(Some(60.0)),
    );

    // Moving to a DIFFERENT monitor at the same DPI scale invalidates immediately.
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + Duration::from_millis(32),
            scale_bits: scale,
            monitor_check: Some(Some(0xBBB2)),
        }),
        DisplayHzOutcome::Sample,
    );

    // Explicit invalidation (move, resize, scale change, or WM_DISPLAYCHANGE) clears immediately.
    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(240.0),
        scale_bits: scale,
        monitor_id: Some(0xBBB2),
        now: t0 + Duration::from_millis(32),
    });
    assert_eq!(
        entry.step(DisplayHzEvent::Invalidate),
        DisplayHzOutcome::Sample
    );
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + Duration::from_millis(33),
            scale_bits: scale,
            monitor_check: None,
        }),
        DisplayHzOutcome::Sample,
    );
}

#[test]
fn display_hz_matches_monitor_checks_handle_and_scale_without_ttl_expiry() {
    let t0 = crate::time::now();
    let scale = 1.0f64.to_bits();
    let other_scale = 1.25f64.to_bits();
    let mut entry = DisplayHzEntry::default();

    assert!(!entry.matches_monitor(0x1001, scale));

    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(144.0),
        scale_bits: scale,
        monitor_id: Some(0x1001),
        now: t0,
    });
    assert!(entry.matches_monitor(0x1001, scale));
    assert!(!entry.matches_monitor(0x2002, scale));
    assert!(!entry.matches_monitor(0x1001, other_scale));

    // A sample without a monitor handle (or after invalidation) never matches.
    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(144.0),
        scale_bits: scale,
        monitor_id: None,
        now: t0,
    });
    assert!(!entry.matches_monitor(0x1001, scale));

    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(144.0),
        scale_bits: scale,
        monitor_id: Some(0x1001),
        now: t0,
    });
    assert!(entry.matches_monitor(0x1001, scale));
    let _ = entry.step(DisplayHzEvent::Invalidate);
    assert!(!entry.matches_monitor(0x1001, scale));

    // TTL expiry stays lazy: `matches_monitor` does not clear the entry until `Query` observes it.
    let _ = entry.step(DisplayHzEvent::Sampled {
        hz: Some(144.0),
        scale_bits: scale,
        monitor_id: Some(0x1001),
        now: t0,
    });
    assert!(entry.matches_monitor(0x1001, scale));
    assert_eq!(
        entry.step(DisplayHzEvent::Query {
            now: t0 + DISPLAY_HZ_TTL,
            scale_bits: scale,
            monitor_check: Some(Some(0x1001)),
        }),
        DisplayHzOutcome::Sample,
    );
    assert!(!entry.matches_monitor(0x1001, scale));
}
