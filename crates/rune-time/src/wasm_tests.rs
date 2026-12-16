use super::*;

#[test]
fn monotonic_clock_clamps_backward_jumps_and_non_finite_values() {
    let mut clock = MonotonicClock::new();
    assert_eq!(clock.read(-50.0), 0.0);
    assert_eq!(clock.read(-40.0), 10.0);
    assert_eq!(clock.read(3_500.0), 3_550.0);
    // Simulated fake clock installed at a lower origin continues forward from 3_550.0.
    assert_eq!(clock.read(2_000.0), 3_550.0);
    assert_eq!(clock.read(2_016.0), 3_566.0);
    assert_eq!(clock.read(f64::NAN), 3_566.0);
    assert_eq!(clock.read(f64::INFINITY), 3_566.0);
    assert_eq!(clock.read(f64::NEG_INFINITY), 3_566.0);
    assert_eq!(clock.read(2_500.0), 4_050.0);
}

#[test]
fn positive_ms_conversion_preserves_integer_ms_and_handles_edges() {
    assert_eq!(positive_ms_to_duration(0.0), Duration::ZERO);
    assert_eq!(positive_ms_to_duration(-0.0), Duration::ZERO);
    assert_eq!(positive_ms_to_duration(-1.0), Duration::ZERO);
    assert_eq!(positive_ms_to_duration(f64::NAN), Duration::ZERO);
    assert_eq!(positive_ms_to_duration(f64::INFINITY), Duration::ZERO);
    assert_eq!(positive_ms_to_duration(1_234.5), Duration::new(1, 234_500_000));
    assert_eq!(
        positive_ms_to_duration(1_765_843_200_123.0),
        Duration::new(1_765_843_200, 123_000_000),
    );
    assert_eq!(positive_ms_to_duration(1e-6), Duration::from_nanos(1));
    assert_eq!(
        positive_ms_to_duration(TWO_POW_64),
        Duration::new(18_446_744_073_709_551, 616_000_000),
    );
    assert_eq!(
        positive_ms_to_duration((1_u128 << 73) as f64),
        Duration::new(9_444_732_965_739_290_427, 392_000_000),
    );
    assert_eq!(positive_ms_to_duration((1_u128 << 74) as f64), Duration::MAX);
    assert_eq!(positive_ms_to_duration(f64::MAX), Duration::MAX);
}

#[test]
fn wasm_instant_arithmetic_matches_std() {
    let a = Instant::from_duration(Duration::from_millis(1_000));
    let b = a + Duration::from_millis(250);
    assert_eq!(b - a, Duration::from_millis(250));
    assert_eq!(a - b, Duration::ZERO);
    assert_eq!(a.duration_since(b), Duration::ZERO);
    assert_eq!(a.saturating_duration_since(b), Duration::ZERO);
    assert_eq!(a.checked_duration_since(b), None);
    assert_eq!(b.checked_duration_since(a), Some(Duration::from_millis(250)));
    assert_eq!(b.checked_sub(Duration::from_millis(250)), Some(a));
    assert_eq!(a.checked_sub(Duration::from_secs(2)), None);
    assert_eq!(a.checked_add(Duration::MAX), None);
    let mut c = a;
    c += Duration::from_millis(5);
    c -= Duration::from_millis(5);
    assert_eq!(c, a);
    assert!(a < b);
}

#[test]
fn wasm_system_time_handles_pre_epoch_post_epoch_and_bounds() {
    assert_eq!(SystemTime::UNIX_EPOCH, UNIX_EPOCH);
    assert_eq!(SystemTime::from_unix_ms(0.0), UNIX_EPOCH);
    assert_eq!(SystemTime::from_unix_ms(-0.0), UNIX_EPOCH);
    assert_eq!(SystemTime::from_unix_ms(f64::NAN), UNIX_EPOCH);
    assert_eq!(
        SystemTime::from_unix_ms(1_765_843_200_123.0),
        UNIX_EPOCH + Duration::new(1_765_843_200, 123_000_000),
    );
    assert_eq!(
        SystemTime::from_unix_ms(-1.0),
        UNIX_EPOCH - Duration::from_millis(1),
    );

    let pre = UNIX_EPOCH - Duration::new(60, 500_000_000);
    let post = UNIX_EPOCH + Duration::new(60, 500_000_000);
    assert!(pre < UNIX_EPOCH);
    assert!(UNIX_EPOCH < post);
    assert_eq!(post.duration_since(pre).unwrap(), Duration::from_secs(121));
    let err = pre.duration_since(UNIX_EPOCH).unwrap_err();
    assert_eq!(err.duration(), Duration::new(60, 500_000_000));
    assert_eq!(err.to_string(), "second time provided was later than self");

    let mut t = UNIX_EPOCH;
    t += Duration::from_millis(1_500);
    t -= Duration::from_millis(2_000);
    assert_eq!(t, UNIX_EPOCH - Duration::from_millis(500));

    let min = SystemTime::MIN;
    let max = SystemTime::MAX;
    assert_eq!(min.checked_sub(Duration::from_nanos(1)), None);
    assert_eq!(max.checked_add(Duration::from_nanos(1)), None);
    assert_eq!(min.checked_add(Duration::MAX), Some(max));
    assert_eq!(max.checked_sub(Duration::MAX), Some(min));
    assert_eq!(max.duration_since(min).unwrap(), Duration::MAX);
    assert_eq!(min.duration_since(max).unwrap_err().duration(), Duration::MAX);
}

#[test]
fn clock_hooks_install_once() {
    use core::sync::atomic::{AtomicU64, Ordering};

    static MONO_TICKS: AtomicU64 = AtomicU64::new(42);
    fn mono_a() -> f64 {
        MONO_TICKS.load(Ordering::Relaxed) as f64
    }
    fn sys_a() -> f64 {
        1_700_000_000_500.0
    }
    fn mono_b() -> f64 {
        9_999.0
    }
    fn sys_b() -> f64 {
        0.0
    }

    assert!(set_clock_hooks(mono_a, sys_a));
    assert!(!set_clock_hooks(mono_b, sys_b));

    let t0 = Instant::now();
    assert_eq!(t0, Instant::from_duration(Duration::from_millis(42)));
    MONO_TICKS.store(100, Ordering::Relaxed);
    assert_eq!(t0.elapsed(), Duration::from_millis(58));
    assert_eq!(
        SystemTime::now(),
        UNIX_EPOCH + Duration::new(1_700_000_000, 500_000_000),
    );
}
