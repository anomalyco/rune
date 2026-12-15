#[test]
fn display_link_enables_fallback_pacer_on_all_ios_builds() {
    let src = include_str!("display_link.rs");
    assert!(
        !src.contains("target_abi"),
        "display_link.rs must run the Pacer watchdog on physical iOS devices as well as simulators"
    );
    for hook in [
        "PacingEvent::NativeTick",
        "PacingEvent::Pause",
        "PacingEvent::Resume",
        "PacingEvent::Foreground",
        "PacingEvent::Invalidate",
        "PacingEffect::WatchdogTripped",
        "report.emit_diagnostic",
        "resolve_display_link_period",
    ] {
        assert!(
            src.contains(hook),
            "display_link.rs must keep {hook} wired for native yield, pause/background, and teardown"
        );
    }
}

#[test]
fn display_link_uses_linked_ns_run_loop_common_modes_constant() {
    let src = include_str!("display_link.rs");
    for forbidden in [
        "NSString::from_str(\"kCFRunLoop",
        "NSString::from_str(\"NSRunLoop",
        "ns_string!(\"kCFRunLoop",
        "ns_string!(\"NSRunLoop",
    ] {
        assert!(
            !src.contains(forbidden),
            "display_link.rs must pass the linked Foundation constant instead of constructing {forbidden}...)"
        );
    }
    assert!(
        src.contains("static NSRunLoopCommonModes: &'static NSString;"),
        "display_link.rs must link Foundation's NSRunLoopCommonModes extern static"
    );
    assert!(
        src.contains("forMode: NSRunLoopCommonModes"),
        "display_link.rs must pass NSRunLoopCommonModes directly to addToRunLoop:forMode:"
    );
}

#[test]
fn public_rune_pacing_exposes_post_foreground_watchdog_and_diagnostic_off_ios() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::pacing::{Effect, Event, Pacer, TargetPacer, WATCHDOG_TIMEOUT, WatchdogReason};
    use crate::{DiagnosticCode, tap_diagnostics};

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = tap_diagnostics(move |d| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap_or_else(|e| e.into_inner()).push(d.code());
        }
    });

    let t0 = crate::time::now();
    let mut pacer = Pacer::new();
    let mut target = TargetPacer::default();
    let _ = pacer.step(Event::Resume { now: t0 });
    let _ = pacer.step(Event::NativeTick);
    let paced = target.next_target(t0, 1.0, Some(1.0 + 1.0 / 120.0));
    assert!(paced.from_display_link);
    assert_eq!(target.last_target(), Some(paced.target));

    let _ = pacer.step(Event::Pause);
    let fg = t0 + Duration::from_secs(5);
    assert!(pacer.step(Event::Foreground { now: fg }).is_empty());
    let effects: Vec<_> = pacer.step(Event::Resume { now: fg }).into_iter().collect();
    let attempt = match effects.as_slice() {
        [Effect::ScheduleTimer { attempt, delay }] => {
            assert_eq!(*delay, WATCHDOG_TIMEOUT);
            *attempt
        }
        other => panic!("expected post-foreground watchdog timer, got {other:?}"),
    };
    let trip: Vec<_> = pacer
        .step(Event::TimerFired { attempt, now: fg + WATCHDOG_TIMEOUT })
        .into_iter()
        .collect();
    assert!(trip.iter().any(|e| matches!(
        e,
        Effect::WatchdogTripped(r) if r.reason == WatchdogReason::PostForeground && r.had_native_tick
    )));
    assert_eq!(
        seen.lock().unwrap_or_else(|e| e.into_inner()).as_slice(),
        &[DiagnosticCode::DisplayLinkWatchdogTripped]
    );
}

#[test]
fn resolve_display_link_period_handles_promotion_lpm_hitches_fallbacks_and_invalid_inputs() {
    use super::pacing::{
        DEFAULT_REFRESH_PERIOD_SECS, MAX_TARGET_LEAD_SECS, MIN_REFRESH_PERIOD_SECS,
        resolve_display_link_period,
    };

    let p120 = 1.0 / 120.0;
    let p80 = 1.0 / 80.0;
    let p60 = DEFAULT_REFRESH_PERIOD_SECS;

    // 120 Hz steady ProMotion tick.
    let got_120 = resolve_display_link_period(100.0 + p120, 100.0, p120).expect("120 Hz");
    assert!((got_120 - p120).abs() < 1e-12);

    // 80 Hz adaptive ProMotion tick (targetTimestamp - timestamp overrides nominal 120 Hz duration).
    let got_80 = resolve_display_link_period(100.0 + p80, 100.0, p120).expect("80 Hz");
    assert!((got_80 - p80).abs() < 1e-12);

    // ProMotion Low Power Mode: duration still reports 1/120 s while targetTimestamp - timestamp is 1/60 s.
    let got_lpm = resolve_display_link_period(100.0 + p60, 100.0, p120).expect("LPM 60 Hz");
    assert!((got_lpm - p60).abs() < 1e-12);

    // 3-frame hitch on 120 Hz (25 ms delta) caps cleanly at 1/60 s instead of inflating the threshold.
    let got_hitch = resolve_display_link_period(100.025, 100.0, p120).expect("hitch clamp");
    assert!((got_hitch - p60).abs() < 1e-12);

    // Ultra-fast sub-240 Hz delta clamps up to MIN_REFRESH_PERIOD_SECS (240 Hz).
    let got_fast = resolve_display_link_period(100.0 + 1.0 / 480.0, 100.0, p120).expect("240 Hz clamp");
    assert!((got_fast - MIN_REFRESH_PERIOD_SECS).abs() < 1e-12);

    // Stale post-pause timestamp gap (> MAX_TARGET_LEAD_SECS) or zero/regressed timestamps fall back to duration.
    let got_stale =
        resolve_display_link_period(100.0 + MAX_TARGET_LEAD_SECS + 0.050, 100.0, p120)
            .expect("stale delta falls back to duration");
    assert!((got_stale - p120).abs() < 1e-12);
    let got_zero_ts = resolve_display_link_period(100.008, 0.0, p120).expect("zero timestamp fallback");
    assert!((got_zero_ts - p120).abs() < 1e-12);
    let got_backwards = resolve_display_link_period(99.9, 100.0, p60).expect("regressed target fallback");
    assert!((got_backwards - p60).abs() < 1e-12);
    let got_dur_clamped = resolve_display_link_period(0.0, 0.0, 0.050).expect("large duration clamps to 60 Hz");
    assert!((got_dur_clamped - p60).abs() < 1e-12);

    // Invalid simulator / non-finite / out-of-range inputs return None.
    assert_eq!(resolve_display_link_period(0.0, 0.0, 0.0), None);
    assert_eq!(resolve_display_link_period(-1.0, -2.0, -0.016), None);
    assert_eq!(resolve_display_link_period(f64::NAN, 100.0, f64::NAN), None);
    assert_eq!(resolve_display_link_period(f64::INFINITY, 100.0, f64::INFINITY), None);
    assert_eq!(
        resolve_display_link_period(100.5, 100.0, MAX_TARGET_LEAD_SECS + 0.01),
        None
    );
}
