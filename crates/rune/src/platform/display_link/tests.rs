#![allow(deprecated)] // CVTime/CVTimeFlags tests for the macOS 12–13 CVDisplayLink fallback.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use objc2_core_video::{CVTime, CVTimeFlags};

use super::backend::{create_cv_link, detach_cv_link, host_clock_frequency, on_ca_tick};
use super::callback::Callback;
use super::timing::{millihertz_period_ns, nominal_period_ns, target_time};
use super::{LAST_FAILURE, failure, pacing};

#[test]
fn target_time_converts_future_and_past_host_timestamps() {
    let t = crate::time::now();
    let ms = |n| t + Duration::from_millis(n);
    assert_eq!(target_time(t, 100, 116, 1000.0), ms(16));
    assert_eq!(target_time(ms(32), 132, 116, 1000.0), ms(16));
}

#[test]
fn nominal_and_monitor_refresh_periods_seed_the_display_rate() {
    let ns_120 = nominal_period_ns(CVTime {
        timeValue: 1,
        timeScale: 120,
        flags: 0,
    })
    .unwrap();
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);
    let ns_ntsc = nominal_period_ns(CVTime {
        timeValue: 1001,
        timeScale: 60000,
        flags: 0,
    })
    .unwrap();
    assert!((1.0 / Duration::from_nanos(ns_ntsc).as_secs_f64() - 59.94).abs() < 0.01);
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 1,
            timeScale: 120,
            flags: CVTimeFlags::IsIndefinite.0
        }),
        None
    );
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 0,
            timeScale: 120,
            flags: 0
        }),
        None
    );
    assert_eq!(
        nominal_period_ns(CVTime {
            timeValue: 1,
            timeScale: 0,
            flags: 0
        }),
        None
    );
    assert_eq!(millihertz_period_ns(120_000), Some(ns_120));
    assert_eq!(millihertz_period_ns(0), None);
}

#[test]
fn callback_coasting_refreshes_target_silently_and_wakes_once_on_expiry() {
    let cb = Callback::new(Arc::new(|| {}), 1_000_000_000.0);
    // Active mode coalesces wakes until take_target consumes them.
    assert!(cb.on_tick(100, 10));
    assert!(!cb.on_tick(200, 20));
    assert_eq!(cb.take_target(), (200, 20));
    assert!(cb.on_tick(300, 30));

    // Coasting for 3 ticks keeps refreshing target without waking until tick 3.
    cb.arm_coast(3);
    assert!(!cb.coast_expired());
    assert!(!cb.on_tick(400, 40));
    assert!(!cb.coast_expired());
    assert!(!cb.on_tick(500, 50));
    assert!(!cb.coast_expired());
    assert!(
        cb.on_tick(600, 60),
        "final coasting tick sends one wake to stop"
    );
    assert!(cb.coast_expired());
    assert!(
        !cb.on_tick(700, 70),
        "further ticks after expiry send no extra wakes"
    );

    // Resuming Active before stop_expired preserves the fresh target and re-arms wakes.
    cb.arm_active();
    assert!(!cb.coast_expired());
    assert_eq!(cb.take_target(), (700, 70));
    assert_eq!(
        cb.take_target(),
        (0, 0),
        "consuming twice without a new tick returns (0, 0)"
    );
    assert!(
        cb.on_tick(800, 80),
        "next active tick wakes cleanly with no lost wake"
    );
}

#[test]
fn callback_concurrent_on_tick_and_take_target_never_tears_snapshot() {
    let cb = Arc::new(Callback::new(Arc::new(|| {}), 1_000_000_000.0));
    let writer_cb = Arc::clone(&cb);
    let writer = std::thread::spawn(move || {
        for i in 1..=20_000u64 {
            writer_cb.on_tick(i * 1000 + 24, i * 1000);
        }
    });
    let mut last_fired = 0u64;
    while !writer.is_finished() {
        let (target, fired) = cb.take_target();
        if target != 0 {
            assert_eq!(
                target,
                fired + 24,
                "target and fired_at must come from the same tick"
            );
            assert!(
                fired >= last_fired,
                "tick timestamps must not move backwards"
            );
            last_fired = fired;
        }
    }
    writer.join().unwrap();
    let (target, fired) = cb.take_target();
    if target != 0 {
        assert_eq!(target, fired + 24, "final snapshot must stay coherent");
    }
}

#[test]
fn failure_and_pacing_tolerate_poisoned_last_failure_mutex() {
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = LAST_FAILURE.lock().unwrap();
            panic!("poison last_failure");
        }))
        .is_err()
    );
    assert!(LAST_FAILURE.is_poisoned());
    let _ = failure();
    let _ = pacing(None, true);
    LAST_FAILURE.clear_poison();
}

#[test]
fn detach_cv_link_is_safe_and_idempotent_while_stopped() {
    let cb = Box::new(Callback::new(Arc::new(|| {}), host_clock_frequency()));
    let Ok(link) = create_cv_link(&cb) else {
        // Headless Mac / all displays asleep: CoreVideo has no active CGDisplay to attach.
        return;
    };
    detach_cv_link(&link);
    detach_cv_link(&link);
    drop(link);
    drop(cb);
}

#[test]
fn on_ca_tick_updates_period_coalesces_wakes_and_coasts_cleanly() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let cb = Callback::new(
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
        host_clock_frequency(),
    );
    let period_120 = 1.0 / 120.0;
    on_ca_tick(&cb, 100.0, 100.0 + period_120, period_120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let ns_120 = cb.period_ns.load(Ordering::Relaxed);
    assert!((1.0 / Duration::from_nanos(ns_120).as_secs_f64() - 120.0).abs() < 0.01);

    // Coalesced second active tick updates target without an extra wake.
    on_ca_tick(
        &cb,
        100.0 + period_120,
        100.0 + 2.0 * period_120,
        period_120,
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    let (target_bits, fired_bits) = cb.take_target();
    assert_eq!(f64::from_bits(target_bits), 100.0 + 2.0 * period_120);
    assert!(f64::from_bits(fired_bits) > 0.0);

    // Coasting suppresses wakes until the final tick expires.
    cb.arm_coast(2);
    on_ca_tick(&cb, 101.0, 101.0 + period_120, period_120);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(!cb.coast_expired());
    on_ca_tick(
        &cb,
        101.0 + period_120,
        101.0 + 2.0 * period_120,
        period_120,
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert!(cb.coast_expired());
}
