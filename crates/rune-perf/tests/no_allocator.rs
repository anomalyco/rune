//! A binary without `procwatch::alloc::Counting` installed: allocation figures stay unknown.

use std::time::Duration;

#[test]
fn allocation_bytes_are_unknown_without_the_counting_allocator() {
    for _ in 0..3 {
        drop(std::hint::black_box(vec![0u8; 64]));
        assert_eq!(rune_perf::take_allocated_bytes(), None);
    }
}

#[test]
fn live_reducers_work_without_counting_allocator_and_do_not_touch_watermark() {
    let mut hist = rune_perf::live::LatencyHistogram::new(Duration::from_millis(5));
    let mut trend = rune_perf::live::RssTrend::default();
    for i in 0..250u64 {
        hist.push(Duration::from_micros(1_000 + i * 10));
        trend.push(Duration::from_secs(i), 100_000_000 + i * 1024);
    }
    assert!(hist.quantile(rune_perf::live::Quantile::P995).is_some());
    assert!(trend.bytes_per_second().is_some());
    assert_eq!(rune_perf::take_allocated_bytes(), None);
}
