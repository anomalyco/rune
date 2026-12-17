use super::*;

#[test]
fn a_clock_that_jumps_back_continues_from_its_last_reading() {
    let mut clock = Monotonic::new();
    assert_eq!(clock.read(3500.0), 3500.0);
    // A fake clock installed late starts over near zero; time carries on from 3500.
    assert_eq!(clock.read(2000.0), 3500.0);
    assert_eq!(clock.read(2016.0), 3516.0);
    assert_eq!(clock.read(2016.0), 3516.0);
    assert_eq!(clock.read(f64::NAN), 3516.0);
    // Forward jumps (a fake clock's pause or fast-forward) pass through.
    assert_eq!(clock.read(3016.0), 4516.0);
}

#[test]
fn instants_do_arithmetic_like_std() {
    let a = Instant(Duration::from_millis(1000));
    let b = a + Duration::from_millis(250);
    assert_eq!(b - a, Duration::from_millis(250));
    assert_eq!(a - b, Duration::ZERO);
    assert_eq!(a.checked_duration_since(b), None);
    assert_eq!(b.checked_sub(Duration::from_millis(250)), Some(a));
    assert_eq!(a.checked_sub(Duration::from_secs(2)), None);
    let mut c = a;
    c += Duration::from_millis(5);
    c -= Duration::from_millis(5);
    assert_eq!(c, a);
    assert!(a < b);
}

#[test]
fn raw_ms_recovers_performance_now_with_and_without_fake_clock_jump() {
    let mut clock = Monotonic::new();
    let t0 = clock.read(1234.5);
    assert_eq!(clock.raw_ms(t0), Some(1234.5));

    // After a backward fake-clock jump (1234.5 -> 500.0), monotonic readings carry an offset of
    // 734.5 ms; raw_ms subtracts it so PointerEvent.timeStamp stays in the live page domain.
    let jumped = clock.read(500.0);
    assert_eq!(jumped, 1234.5);
    assert_eq!(clock.raw_ms(jumped), Some(500.0));
    let next = clock.read(516.0);
    assert_eq!(next, 1250.5);
    assert_eq!(clock.raw_ms(next), Some(516.0));

    assert_eq!(clock.raw_ms(0.0), None);
    assert_eq!(clock.raw_ms(f64::NAN), None);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn turn_clock_caches_reads_refreshes_and_returns_to_live_after_drop() {
    use std::cell::Cell;
    use std::rc::Rc;

    let now_ms = Rc::new(Cell::new(1000.0_f64));
    let reads = Rc::new(Cell::new(0_usize));
    let src_ms = Rc::clone(&now_ms);
    let src_reads = Rc::clone(&reads);

    js::with_test_source(
        move || {
            src_reads.set(src_reads.get() + 1);
            src_ms.get()
        },
        || {
            let guard = enter_turn();
            assert_eq!(reads.get(), 1);
            let first = turn_now();
            assert_eq!(first, Instant(Duration::from_millis(1000)));

            for step in 1_u32..=20 {
                now_ms.set(1000.0 + f64::from(step) * 125.0);
                assert_eq!(turn_now(), first);
            }
            assert_eq!(reads.get(), 1);

            now_ms.set(1250.0);
            let refreshed = refresh_turn();
            assert_eq!(reads.get(), 2);
            assert_eq!(refreshed, Instant(Duration::from_millis(1250)));
            assert_eq!(turn_now(), refreshed);
            assert_eq!(reads.get(), 2);

            drop(guard);

            now_ms.set(1500.0);
            assert_eq!(turn_now(), Instant(Duration::from_millis(1500)));
            assert_eq!(reads.get(), 3);

            now_ms.set(1625.0);
            assert_eq!(turn_now(), Instant(Duration::from_millis(1625)));
            assert_eq!(reads.get(), 4);
        },
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn live_instant_now_advances_turn_clock_monotonically_including_across_backward_jump() {
    use std::cell::Cell;
    use std::rc::Rc;

    let now_ms = Rc::new(Cell::new(1000.0_f64));
    let reads = Rc::new(Cell::new(0_usize));
    let src_ms = Rc::clone(&now_ms);
    let src_reads = Rc::clone(&reads);

    js::with_test_source(
        move || {
            src_reads.set(src_reads.get() + 1);
            src_ms.get()
        },
        || {
            let _guard = enter_turn();
            assert_eq!(reads.get(), 1);
            let t0 = turn_now();
            assert_eq!(t0, Instant(Duration::from_millis(1000)));
            assert_eq!(t0.as_raw_page_ms(), Some(1000.0));

            // A live Instant::now() read inside the turn advances the cached turn clock so
            // turn_now() never steps backward behind live measurements in the same turn.
            now_ms.set(1125.0);
            let live = Instant::now();
            assert_eq!(reads.get(), 2);
            assert_eq!(live, Instant(Duration::from_millis(1125)));
            assert_eq!(turn_now(), live);
            assert_eq!(reads.get(), 2);

            // A fake-clock backward jump (Playwright clock.install) keeps Instant::now() and
            // turn_now() monotonic while preserving the raw page domain.
            now_ms.set(250.0);
            let jumped = Instant::now();
            assert_eq!(reads.get(), 3);
            assert_eq!(jumped, live);
            assert_eq!(turn_now(), live);
            assert_eq!(jumped.as_raw_page_ms(), Some(250.0));

            now_ms.set(375.0);
            let after_jump = Instant::now();
            assert_eq!(reads.get(), 4);
            assert_eq!(after_jump, live + Duration::from_millis(125));
            assert_eq!(turn_now(), after_jump);
            assert_eq!(after_jump.as_raw_page_ms(), Some(375.0));
            assert_eq!(reads.get(), 4);
        },
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn nested_turn_clock_guards_are_reentrant_and_monotonic() {
    use std::cell::Cell;
    use std::rc::Rc;

    let now_ms = Rc::new(Cell::new(500.0_f64));
    let reads = Rc::new(Cell::new(0_usize));
    let src_ms = Rc::clone(&now_ms);
    let src_reads = Rc::clone(&reads);

    js::with_test_source(
        move || {
            src_reads.set(src_reads.get() + 1);
            src_ms.get()
        },
        || {
            let outer = enter_turn();
            assert_eq!(reads.get(), 1);
            assert_eq!(turn_now(), Instant(Duration::from_millis(500)));

            now_ms.set(625.0);
            let inner = enter_turn();
            assert_eq!(reads.get(), 2);
            assert_eq!(turn_now(), Instant(Duration::from_millis(625)));

            now_ms.set(750.0);
            let inner_refreshed = refresh_turn();
            assert_eq!(reads.get(), 3);
            assert_eq!(inner_refreshed, Instant(Duration::from_millis(750)));

            // Dropping the inner guard keeps the outer turn cached without stepping backward.
            drop(inner);
            now_ms.set(875.0);
            assert_eq!(turn_now(), inner_refreshed);
            assert_eq!(reads.get(), 3);

            // Dropping the outer guard clears the cache and restores live reads.
            drop(outer);
            assert_eq!(turn_now(), Instant(Duration::from_millis(875)));
            assert_eq!(reads.get(), 4);
        },
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn wait_until_refresh_avoids_delaying_expired_deadline_after_long_turn() {
    use std::cell::Cell;
    use std::rc::Rc;

    let now_ms = Rc::new(Cell::new(1000.0_f64));
    let reads = Rc::new(Cell::new(0_usize));
    let src_ms = Rc::clone(&now_ms);
    let src_reads = Rc::clone(&reads);

    js::with_test_source(
        move || {
            src_reads.set(src_reads.get() + 1);
            src_ms.get()
        },
        || {
            let _guard = enter_turn();
            let turn_start = turn_now();
            let deadline = turn_start + Duration::from_millis(10);
            assert_eq!(reads.get(), 1);

            // Simulate a 20 ms non-redraw turn where the 10 ms deadline has already expired.
            now_ms.set(1020.0);
            assert_eq!(
                deadline.checked_duration_since(turn_now()),
                Some(Duration::from_millis(10)),
            );

            // Refreshing the turn clock before arming WaitUntil sees the live 1020 ms clock so
            // the remaining delay is 0 ms instead of re-delaying an already-expired deadline.
            let start = refresh_turn();
            let delay_ms = deadline
                .checked_duration_since(start)
                .map_or(0, |d| d.as_millis().min(i32::MAX as u128) as i32);
            assert_eq!(reads.get(), 2);
            assert_eq!(delay_ms, 0);
            assert_eq!(turn_now(), start);
        },
    );
}

#[test]
fn normalize_worker_ms_aligns_origins_and_clamps_non_finite() {
    let base = 1_700_000_000_000.0;
    assert_eq!(normalize_worker_ms(base, base, 42.5), 42.5);
    assert_eq!(normalize_worker_ms(base + 500.0, base, 10.0), 510.0);
    assert_eq!(normalize_worker_ms(base, base + 500.0, 512.0), 12.0);
    assert_eq!(normalize_worker_ms(base, base + 500.0, 100.0), 0.0);
    assert_eq!(normalize_worker_ms(base, base, -5.0), 0.0);
    assert!(normalize_worker_ms(base, base, f64::NAN).is_nan());
    assert_eq!(normalize_worker_ms(base, base, f64::INFINITY), f64::INFINITY);
    assert_eq!(normalize_worker_ms(f64::NAN, base, 7.0), 7.0);
    assert_eq!(normalize_worker_ms(f64::MAX, -f64::MAX, 1.0), f64::MAX);
    assert_eq!(normalize_worker_ms(-f64::MAX, f64::MAX, 1.0), 0.0);
}

#[test]
fn monotonic_read_guards_non_finite_overflow_and_clamps_to_duration_range() {
    let mut clock = Monotonic::new();
    assert_eq!(clock.read(f64::NAN), 0.0);
    assert_eq!(clock.read(f64::INFINITY), 0.0);
    assert_eq!(clock.read(f64::NEG_INFINITY), 0.0);
    assert_eq!(clock.read(100.0), 100.0);
    assert_eq!(clock.read(f64::MAX), MAX_MONOTONIC_MS);
    // A huge backward jump keeps `last` and records a finite offset; jumping back up to
    // `f64::MAX` overflows `source + offset` to `+inf`, which must clamp to `MAX_MONOTONIC_MS`.
    assert_eq!(clock.read(-f64::MAX), MAX_MONOTONIC_MS);
    assert_eq!(clock.read(f64::MAX), MAX_MONOTONIC_MS);
    assert_eq!(clock.read(f64::NAN), MAX_MONOTONIC_MS);
    assert_eq!(clock.read(f64::NEG_INFINITY), MAX_MONOTONIC_MS);
}

#[test]
fn ms_to_duration_and_read_source_ms_never_panic_on_extreme_values() {
    assert_eq!(ms_to_duration(f64::NAN), Duration::ZERO);
    assert_eq!(ms_to_duration(f64::INFINITY), Duration::ZERO);
    assert_eq!(ms_to_duration(f64::NEG_INFINITY), Duration::ZERO);
    assert_eq!(ms_to_duration(-1.0), Duration::ZERO);
    assert_eq!(ms_to_duration(-0.0), Duration::ZERO);
    assert_eq!(ms_to_duration(0.0), Duration::ZERO);
    assert_eq!(ms_to_duration(1500.0), Duration::from_millis(1500));
    assert_eq!(ms_to_duration(f64::MAX), Duration::MAX);
    let max_dur = ms_to_duration(MAX_MONOTONIC_MS);
    assert!(max_dur > Duration::ZERO && max_dur < Duration::MAX);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    js::with_test_source(
        || f64::MAX,
        || {
            assert_eq!(read_source_ms(f64::NAN), Instant(Duration::ZERO));
            assert_eq!(read_source_ms(-50.0), Instant(Duration::ZERO));
            assert_eq!(Instant::now(), Instant(max_dur));
            assert_eq!(read_source_ms(f64::INFINITY), Instant(max_dur));
        },
    );
}
