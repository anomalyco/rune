use std::collections::VecDeque;
use std::time::Duration;

use super::{BinRange, BudgetVerdict, LATENCY_WINDOW, LatencyHistogram, Quantile, RssTrend};

fn exact_quantile(window: &VecDeque<Duration>, q: Quantile) -> Option<Duration> {
    if window.is_empty() {
        return None;
    }
    let mut sorted: Vec<Duration> = window.iter().copied().collect();
    sorted.sort_unstable();
    let rank = q.rank(sorted.len());
    Some(sorted[rank - 1])
}

fn contains(range: BinRange, d: Duration) -> bool {
    d >= range.lower && range.upper_exclusive.is_none_or(|u| d < u)
}

#[test]
fn latency_histogram_matches_exact_sorted_nearest_rank_through_evictions() {
    let budget = Duration::from_millis(5);
    let mut hist = LatencyHistogram::new(budget);
    let mut reference = VecDeque::with_capacity(LATENCY_WINDOW);

    assert!(hist.is_empty());
    assert_eq!(hist.len(), 0);
    assert_eq!(hist.mean(), None);
    assert_eq!(hist.max(), None);
    assert_eq!(hist.quantile(Quantile::P50), None);
    assert_eq!(hist.verdict(200), BudgetVerdict::Warming { count: 0, target: 200 });

    // Deterministic pseudo-random stream covering fine, coarse, ties, edges, and overflow.
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for step in 0..1_350usize {
        let d = match step % 23 {
            0 => Duration::ZERO,
            1 => Duration::from_nanos(49_999),
            2 => Duration::from_micros(50),
            3 => Duration::from_nanos(9_999_999),
            4 => Duration::from_millis(10),
            5 => Duration::from_nanos(64_999_999),
            6 => Duration::from_millis(65),
            7 => Duration::from_millis(600),
            8 => Duration::from_micros(4_999),
            9 => Duration::from_millis(5),
            _ => Duration::from_micros(next_u64() % 20_000),
        };
        hist.push(d);
        if reference.len() == LATENCY_WINDOW {
            reference.pop_front();
        }
        reference.push_back(d);

        // Verify at key boundaries and periodically across the full eviction window.
        if matches!(step + 1, 1 | 2 | 199 | 200 | 201 | 999 | 1_000 | 1_001 | 1_350) || step % 37 == 0 {
            assert_eq!(hist.len(), reference.len());
            for q in [Quantile::P50, Quantile::P95, Quantile::P99, Quantile::P995] {
                let expected = exact_quantile(&reference, q).unwrap();
                let range = hist.quantile(q).unwrap();
                assert!(
                    contains(range, expected),
                    "step={step} q={q:?} expected={expected:?} not in {range:?}"
                );
            }
            let expected_max = reference.iter().copied().max();
            assert_eq!(hist.max(), expected_max);
            let expected_breaches = reference.iter().filter(|&&v| v >= budget).count();
            assert_eq!(hist.breaches(), expected_breaches);
            let sum: u128 = reference.iter().map(Duration::as_nanos).sum();
            let avg = sum / (reference.len() as u128);
            assert_eq!(
                hist.mean(),
                Some(Duration::new((avg / 1_000_000_000) as u64, (avg % 1_000_000_000) as u32))
            );
        }
    }

    hist.clear();
    assert!(hist.is_empty());
    assert_eq!(hist.breaches(), 0);
    assert_eq!(hist.max(), None);
    assert_eq!(hist.mean(), None);
    assert_eq!(hist.quantile(Quantile::P995), None);
}

#[test]
fn latency_histogram_bin_edges_and_overflow_bounds() {
    let cases = [
        (Duration::ZERO, Duration::ZERO, Some(Duration::from_micros(50))),
        (Duration::from_nanos(49_999), Duration::ZERO, Some(Duration::from_micros(50))),
        (Duration::from_micros(50), Duration::from_micros(50), Some(Duration::from_micros(100))),
        (Duration::from_nanos(9_999_999), Duration::from_micros(9_950), Some(Duration::from_millis(10))),
        (Duration::from_millis(10), Duration::from_millis(10), Some(Duration::from_millis(11))),
        (Duration::from_nanos(64_999_999), Duration::from_millis(64), Some(Duration::from_millis(65))),
        (Duration::from_millis(65), Duration::from_millis(65), None),
        (Duration::from_millis(600), Duration::from_millis(65), None),
    ];
    for (sample, lower, upper_exclusive) in cases {
        let mut h = LatencyHistogram::new(Duration::from_millis(5));
        h.push(sample);
        assert_eq!(
            h.quantile(Quantile::P995),
            Some(BinRange { lower, upper_exclusive }),
            "sample={sample:?}"
        );
        assert_eq!(h.max(), Some(sample));
    }
}

#[test]
fn latency_histogram_exact_verdict_inside_bin_and_five_vs_six_breaches() {
    // Budget falls strictly inside bin [5.00 ms, 5.05 ms).
    let budget = Duration::from_micros(5_025);
    let mut h = LatencyHistogram::new(budget);
    // 995 samples at 5.010 ms (same bin as budget, but strictly below budget).
    for _ in 0..995 {
        h.push(Duration::from_micros(5_010));
    }
    // 5 samples at 5.030 ms (same bin as budget, at/above budget).
    for _ in 0..5 {
        h.push(Duration::from_micros(5_030));
    }
    assert_eq!(h.len(), 1_000);
    assert_eq!(h.breaches(), 5);
    // At n=1,000, rank 995 is still below budget (1000 - 5 == 995).
    assert_eq!(h.verdict(200), BudgetVerdict::Calm);

    // Push a 6th breach (evicts one 5.010 ms sample): now 6 breaches -> rank 995 breaches!
    h.push(Duration::from_micros(5_030));
    assert_eq!(h.breaches(), 6);
    assert_eq!(h.verdict(200), BudgetVerdict::Breach);

    // Warming and a single-frame breach coexist cleanly.
    let mut warming = LatencyHistogram::new(Duration::from_millis(5));
    warming.push(Duration::from_millis(12));
    assert_eq!(warming.breaches(), 1);
    assert_eq!(warming.verdict(200), BudgetVerdict::Warming { count: 1, target: 200 });
}

#[test]
fn latency_histogram_evicts_exact_max() {
    let mut h = LatencyHistogram::new(Duration::from_millis(5));
    h.push(Duration::from_millis(600));
    for _ in 0..999 {
        h.push(Duration::from_millis(2));
    }
    assert_eq!(h.max(), Some(Duration::from_millis(600)));
    // Next push evicts the 600 ms stall.
    h.push(Duration::from_millis(3));
    assert_eq!(h.max(), Some(Duration::from_millis(3)));
}

#[test]
fn rss_trend_computes_exact_slopes_on_irregular_timestamps() {
    let mut trend = RssTrend::new(Duration::from_secs(30), Duration::from_secs(2));
    assert_eq!(trend.bytes_per_second(), None);

    // Fewer than 3 points or insufficient span -> None.
    trend.push(Duration::from_secs(0), 100_000_000);
    trend.push(Duration::from_millis(500), 100_500_000);
    assert_eq!(trend.bytes_per_second(), None);
    trend.push(Duration::from_millis(1_500), 101_500_000);
    assert_eq!(trend.bytes_per_second(), None);

    // Exact +1,000,000 bytes/s on irregular timestamps spanning >= 2 s.
    trend.push(Duration::from_millis(3_250), 103_250_000);
    let slope = trend.bytes_per_second().unwrap();
    assert!((slope - 1_000_000.0).abs() < 1e-6, "slope={slope}");

    // Out-of-order older timestamp is ignored.
    trend.push(Duration::from_millis(2_000), 999_999_999);
    let slope2 = trend.bytes_per_second().unwrap();
    assert!((slope2 - 1_000_000.0).abs() < 1e-6, "slope2={slope2}");

    // Duplicate timestamp replaces the latest sample in place.
    trend.push(Duration::from_millis(3_250), 103_250_000);
    assert_eq!(trend.len(), 4);

    // Flat samples return exact 0.0.
    let mut flat = RssTrend::default();
    for s in [0, 1, 3, 5] {
        flat.push(Duration::from_secs(s), 512 << 20);
    }
    assert_eq!(flat.bytes_per_second(), Some(0.0));

    // Negative slope (-2 MiB/s).
    let mut falling = RssTrend::default();
    let base = 500u64 << 20;
    for s in [0, 2, 7] {
        falling.push(Duration::from_secs(s), base - s * (2 << 20));
    }
    let neg = falling.bytes_per_second().unwrap();
    assert!((neg + (2u64 << 20) as f64).abs() < 1e-3, "neg={neg}");

    // Long gap evicts stale entries beyond horizon.
    falling.push(Duration::from_secs(100), base);
    assert_eq!(falling.len(), 1);
    assert_eq!(falling.bytes_per_second(), None);

    falling.clear();
    assert!(falling.is_empty());
}
#[test]
fn live_reducers_allocate_zero_bytes_and_preserve_take_allocated_bytes_watermark() {
    // Establish baseline for take_allocated_bytes() on this thread.
    let _ = crate::take_allocated_bytes();
    let known_alloc = std::hint::black_box(vec![0u8; 256]);
    drop(known_alloc);

    let before_reqs = procwatch::alloc::thread_allocations();
    let mut hist = LatencyHistogram::new(Duration::from_millis(5));
    let mut trend = RssTrend::default();
    for i in 0..1_200u64 {
        hist.push(Duration::from_micros(500 + (i % 50) * 150));
        let _ = std::hint::black_box(hist.quantile(Quantile::P995));
        let _ = std::hint::black_box(hist.verdict(200));
        if i % 50 == 0 {
            trend.push(Duration::from_secs(i / 50), 100_000_000 + i * 4096);
            let _ = std::hint::black_box(trend.bytes_per_second());
        }
    }
    let _ = std::hint::black_box(hist.mean());
    let _ = std::hint::black_box(hist.max());
    hist.clear();
    trend.clear();
    assert_eq!(procwatch::alloc::thread_allocations(), before_reqs);

    // take_allocated_bytes() must still see the 256-byte allocation made before live reducer calls.
    assert_eq!(crate::take_allocated_bytes(), Some(256));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn non_macos_rss_never_substitutes_for_footprint_growth_incident() {
    use crate::incident::Detector;
    let mut detector = Detector::default();
    for minute in 0..7u64 {
        let mut u = procwatch::Usage::default();
        u.resident = Some((100 + minute * 100) << 20);
        u.resident_peak = u.resident;
        u.private_commit = u.resident;
        u.anonymous_resident = u.resident;
        // footprint remains None off macOS.
        assert!(detector.process(minute * 60_000, u).is_empty());
    }
}

#[test]
fn cache_counts_computes_exact_hit_rates_and_returns_none_when_empty() {
    use super::CacheCounts;

    assert_eq!(CacheCounts::default().total(), 0);
    assert_eq!(CacheCounts::default().hit_rate(), None);

    let c = CacheCounts::new(99, 1);
    assert_eq!(c.total(), 100);
    assert!((c.hit_rate().unwrap() - 0.99).abs() < 1e-12);

    let sum = c.saturating_add(CacheCounts::new(1, 0));
    assert_eq!(sum, CacheCounts::new(100, 1));
    assert_eq!(sum.saturating_sub(c), CacheCounts::new(1, 0));
    assert_eq!(CacheCounts::new(u64::MAX, 1).total(), u64::MAX);
    let half = CacheCounts::new(u64::MAX, u64::MAX).hit_rate().unwrap();
    assert!((half - 0.5).abs() < 1e-12, "half={half}");
}

#[test]
fn rss_trend_preserves_precision_above_f64_exact_integer_limit() {
    let mut trend = RssTrend::default();
    let base = (1u64 << 54) + 123;
    trend.push(Duration::from_secs(0), base);
    trend.push(Duration::from_secs(1), base + 1);
    trend.push(Duration::from_secs(3), base + 3);
    let slope = trend.bytes_per_second().unwrap();
    assert!((slope - 1.0).abs() < 1e-9, "slope={slope}");
}

#[test]
fn latency_histogram_compact_size_and_u32_ns_saturation_eviction() {
    assert!(
        std::mem::size_of::<LatencyHistogram>() <= 4_736,
        "LatencyHistogram grew to {} B",
        std::mem::size_of::<LatencyHistogram>()
    );
    let mut h = LatencyHistogram::new(Duration::from_millis(5));
    let sat = Duration::from_nanos(u64::from(u32::MAX));
    h.push(Duration::from_secs(10));
    assert_eq!(h.max(), Some(sat));
    assert_eq!(h.mean(), Some(sat));
    assert_eq!(h.breaches(), 1);
    // Evicting the saturated sample leaves exact zero drift in mean, max, and breaches.
    for _ in 0..LATENCY_WINDOW {
        h.push(Duration::from_millis(2));
    }
    assert_eq!(h.len(), LATENCY_WINDOW);
    assert_eq!(h.breaches(), 0);
    assert_eq!(h.max(), Some(Duration::from_millis(2)));
    assert_eq!(h.mean(), Some(Duration::from_millis(2)));

    // Breach parity holds even when both budget and sample exceed u32::MAX ns (4.295 s).
    let mut long_budget = LatencyHistogram::new(Duration::from_secs(5));
    long_budget.push(Duration::from_secs(6));
    assert_eq!(long_budget.breaches(), 1);
    assert_eq!(long_budget.verdict(1), BudgetVerdict::Breach);
    for _ in 0..LATENCY_WINDOW {
        long_budget.push(Duration::from_secs(1));
    }
    assert_eq!(long_budget.breaches(), 0);
    assert_eq!(long_budget.verdict(1), BudgetVerdict::Calm);
}
