use super::{
    MAX_QUERIES, OcclusionTracker, QUERY_BYTES, QueryKind, RESOLVE_ALIGNMENT, occlusion_copy_span,
    scale_mach_ticks_to_ns, timestamp_period_for_device, validate_pass_timestamp_writes,
    validate_query_index, validate_query_set_count,
};

#[test]
fn query_set_constants_match_webgpu() {
    assert_eq!(MAX_QUERIES, 4096);
    assert_eq!(QUERY_BYTES, 8);
    assert_eq!(RESOLVE_ALIGNMENT, 256);
}

#[test]
fn validate_query_set_count_accepts_bounds_and_rejects_zero_or_overflow() {
    assert_eq!(validate_query_set_count(1, "occ"), Ok(8));
    assert_eq!(validate_query_set_count(4, "occ"), Ok(32));
    assert_eq!(validate_query_set_count(MAX_QUERIES, "occ"), Ok(4096 * 8));

    let zero = validate_query_set_count(0, "empty").unwrap_err();
    assert!(zero.contains("empty") && zero.contains("greater than 0"), "{zero}");

    let too_many = validate_query_set_count(MAX_QUERIES + 1, "big").unwrap_err();
    assert!(too_many.contains("big") && too_many.contains("exceeds maximum"), "{too_many}");

    assert!(validate_query_set_count(u32::MAX, "max").is_err());
}

#[test]
fn validate_query_index_checks_kind_and_bounds() {
    assert_eq!(
        validate_query_index(QueryKind::Timestamp, QueryKind::Timestamp, 4, 0, "write_timestamp"),
        Ok(0),
    );
    assert_eq!(
        validate_query_index(QueryKind::Timestamp, QueryKind::Timestamp, 4, 3, "write_timestamp"),
        Ok(24),
    );
    assert_eq!(
        validate_query_index(
            QueryKind::Occlusion,
            QueryKind::Occlusion,
            MAX_QUERIES,
            MAX_QUERIES - 1,
            "begin_occlusion_query",
        ),
        Ok(u64::from(MAX_QUERIES - 1) * 8),
    );

    let wrong_kind =
        validate_query_index(QueryKind::Occlusion, QueryKind::Timestamp, 4, 0, "write_timestamp")
            .unwrap_err();
    assert!(
        wrong_kind.contains("Occlusion") && wrong_kind.contains("Timestamp"),
        "{wrong_kind}"
    );

    let oob =
        validate_query_index(QueryKind::Timestamp, QueryKind::Timestamp, 4, 4, "write_timestamp")
            .unwrap_err();
    assert!(oob.contains("out of bounds"), "{oob}");

    assert!(
        validate_query_index(
            QueryKind::Timestamp,
            QueryKind::Timestamp,
            0,
            0,
            "write_timestamp",
        )
        .is_err()
    );
    assert!(
        validate_query_index(
            QueryKind::Timestamp,
            QueryKind::Timestamp,
            4,
            u32::MAX,
            "write_timestamp",
        )
        .is_err()
    );
}

#[test]
fn validate_pass_timestamp_writes_handles_all_boundary_cases() {
    assert_eq!(
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, Some(0), Some(1), "render"),
        Ok(true),
    );
    assert_eq!(
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, Some(3), None, "render"),
        Ok(true),
    );
    assert_eq!(
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, None, Some(2), "compute"),
        Ok(true),
    );
    assert_eq!(
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, None, None, "render"),
        Ok(false),
    );

    let wrong_kind =
        validate_pass_timestamp_writes(QueryKind::Occlusion, 4, Some(0), Some(1), "render")
            .unwrap_err();
    assert!(wrong_kind.contains("Timestamp") && wrong_kind.contains("Occlusion"), "{wrong_kind}");

    let bad_begin =
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, Some(4), Some(1), "render")
            .unwrap_err();
    assert!(bad_begin.contains("beginning_of_pass_write_index"), "{bad_begin}");

    let bad_end =
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, Some(0), Some(4), "compute")
            .unwrap_err();
    assert!(bad_end.contains("end_of_pass_write_index"), "{bad_end}");

    let same =
        validate_pass_timestamp_writes(QueryKind::Timestamp, 4, Some(2), Some(2), "render")
            .unwrap_err();
    assert!(same.contains("must differ"), "{same}");
}

#[test]
fn occlusion_copy_span_computes_aligned_bytes_and_rejects_overflow() {
    assert_eq!(occlusion_copy_span(0, 0), Some((0, 0)));
    assert_eq!(occlusion_copy_span(0, 1), Some((0, 8)));
    assert_eq!(occlusion_copy_span(3, 5), Some((24, 40)));
    assert_eq!(
        occlusion_copy_span(0, MAX_QUERIES),
        Some((0, (MAX_QUERIES as usize) * 8)),
    );
    assert_eq!(
        occlusion_copy_span(MAX_QUERIES - 1, 1),
        Some((((MAX_QUERIES - 1) as usize) * 8, 8)),
    );
    // On 64-bit targets `u32::MAX * 8` fits in u64, and `src + len` fits too; check exact math.
    if usize::BITS == 64 {
        assert_eq!(
            occlusion_copy_span(u32::MAX, 1),
            Some((u32::MAX as usize * 8, 8)),
        );
    }
}

#[test]
fn occlusion_tracker_enforces_lifecycle_bounds_and_single_use_per_pass() {
    let mut tracker = OcclusionTracker::new(130);

    // Ending before starting fails.
    assert!(tracker.end().unwrap_err().contains("no occlusion query"));

    // Start and end across multiple bitset words (0, 63, 64, 129).
    for idx in [0u32, 63, 64, 129] {
        assert_eq!(tracker.begin(idx), Ok(idx as usize * 8));
        // Nested start while active fails without disturbing active query.
        let nested = tracker.begin(1).unwrap_err();
        assert!(nested.contains("still active"), "{nested}");
        assert_eq!(tracker.end(), Ok(idx as usize * 8));
        // Double end fails.
        assert!(tracker.end().is_err());
    }

    // Reusing an index within the same pass fails.
    let reused = tracker.begin(64).unwrap_err();
    assert!(reused.contains("already used"), "{reused}");

    // Failed nested attempt for index 1 must NOT have marked index 1 as used.
    assert_eq!(tracker.begin(1), Ok(8));
    assert_eq!(tracker.end(), Ok(8));

    // Out-of-bounds index fails.
    assert!(tracker.begin(130).unwrap_err().contains("out of bounds"));
    assert!(tracker.begin(u32::MAX).unwrap_err().contains("out of bounds"));

    // Clean pass finish returns None.
    assert_eq!(tracker.finish(), None);
}

#[test]
fn occlusion_tracker_reports_unclosed_query_once_on_finish() {
    let mut tracker = OcclusionTracker::new(MAX_QUERIES);
    assert_eq!(tracker.begin(MAX_QUERIES - 1), Ok((MAX_QUERIES as usize - 1) * 8));
    assert_eq!(
        tracker.finish(),
        Some((MAX_QUERIES - 1, (MAX_QUERIES as usize - 1) * 8)),
    );
    // Subsequent finish (e.g. Drop after invalidate) does not double-report.
    assert_eq!(tracker.finish(), None);
}

#[test]
fn scale_mach_ticks_to_ns_matches_apple_silicon_intel_and_overflow_bounds() {
    // Intel Macs: 1 / 1 (ticks are already nanoseconds).
    assert_eq!(scale_mach_ticks_to_ns(0, 1, 1), 0);
    assert_eq!(scale_mach_ticks_to_ns(123_456_789, 1, 1), 123_456_789);

    // Apple Silicon Macs: 24 MHz clock -> timebase 125 / 3 ns per tick.
    assert_eq!(scale_mach_ticks_to_ns(24_000_000, 125, 3), 1_000_000_000);
    assert_eq!(scale_mach_ticks_to_ns(3, 125, 3), 125);

    // 128-bit intermediate never overflows even for u64::MAX ticks and u32::MAX numer.
    let large = scale_mach_ticks_to_ns(u64::MAX, 125, 3);
    assert_eq!(large, (u128::from(u64::MAX) * 125) / 3);
    assert_eq!(
        scale_mach_ticks_to_ns(u64::MAX, u32::MAX, u32::MAX),
        u128::from(u64::MAX),
    );

    // Zero numerator or denominator falls back safely to 1:1 without panicking.
    assert_eq!(scale_mach_ticks_to_ns(42, 0, 3), 42);
    assert_eq!(scale_mach_ticks_to_ns(42, 125, 0), 42);
    assert_eq!(scale_mach_ticks_to_ns(42, 0, 0), 42);
}

#[test]
fn timestamp_period_matches_wgpu_hal_metal_conventions() {
    assert_eq!(timestamp_period_for_device("Apple M1"), 1.0);
    assert_eq!(timestamp_period_for_device("Apple M3 Max"), 1.0);
    assert_eq!(timestamp_period_for_device("Apple M4 Pro"), 1.0);
    assert_eq!(timestamp_period_for_device("AMD Radeon Pro 5500M"), 1.0);
    assert_eq!(timestamp_period_for_device("Apple Paravirtual device"), 1.0);
    assert_eq!(timestamp_period_for_device("Intel(R) UHD Graphics 630"), 83.333);
    assert_eq!(timestamp_period_for_device("Intel Iris Plus Graphics"), 83.333);
}