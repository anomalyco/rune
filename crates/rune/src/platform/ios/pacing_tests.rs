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