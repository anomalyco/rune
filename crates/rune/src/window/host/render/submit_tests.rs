use super::{NativeViewEmptyCache, PRESENT_UNION_MAX_SMALL_WASTE_PX, coalesce_dx12_present_rects};

#[test]
fn coalesce_dx12_present_rects_collapses_low_waste_and_preserves_sparse_rects() {
    // Empty and single-rect lists already use <= 1 RECT.
    assert_eq!(coalesce_dx12_present_rects(&[]), None);
    assert_eq!(coalesce_dx12_present_rects(&[[0, 0, 100, 50]]), None);

    // Adjacent and overlapping rects with low true waste collapse into a single bounding rect.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 50], [100, 0, 200, 50]]),
        Some([0, 0, 200, 50]),
    );
    // Two overlapping 80x80 squares covering [10..130, 10..130]:
    // covered = 6400 + 6400 - 1600 = 11_200; union = 14_400; waste = 3_200 <= 4096.
    assert_eq!(
        coalesce_dx12_present_rects(&[[10, 10, 90, 90], [50, 50, 130, 130]]),
        Some([10, 10, 130, 130]),
    );

    // Duplicate/heavily overlapping rects plus a distant rect must use true covered area so
    // duplicate rects never understate union waste.
    // covered = 10_000 + 400 = 10_400; union = 48_400; waste = 38_000 (> 4096 and > 2_600).
    assert_eq!(
        coalesce_dx12_present_rects(&[
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [0, 0, 100, 100],
            [200, 200, 220, 220],
        ]),
        None,
    );

    // Small absolute waste (<= 4096 px^2) collapses even if relative overhead > 25%.
    assert_eq!(
        coalesce_dx12_present_rects(&[[10, 10, 30, 30], [40, 10, 60, 30]]),
        Some([10, 10, 60, 30]),
    );

    // Exact small-waste boundary: two 1x1 rects separated by PRESENT_UNION_MAX_SMALL_WASTE_PX px
    // in a 1-row strip (covered = 2, union = waste + 2).
    let max_gap = PRESENT_UNION_MAX_SMALL_WASTE_PX as i32;
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 1, 1], [1 + max_gap, 0, 2 + max_gap, 1]]),
        Some([0, 0, 2 + max_gap, 1]),
    );
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 1, 1], [2 + max_gap, 0, 3 + max_gap, 1]]),
        None,
    );

    // Large rects with <= 25% union overhead collapse cleanly.
    // covered = 400*200 + 400*200 = 160_000; union = 400*420 = 168_000; waste = 8_000 <= 40_000.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 400, 200], [0, 220, 400, 420]]),
        Some([0, 0, 400, 420]),
    );

    // Widely separated rects (> 25% overhead AND > 4096 px^2 waste) stay separate.
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 40], [1800, 1000, 1900, 1040]]),
        None,
    );

    // Degenerate rects are ignored; all-degenerate returns None.
    assert_eq!(coalesce_dx12_present_rects(&[[10, 10, 10, 50], [20, 20, 15, 30]]), None);
    assert_eq!(
        coalesce_dx12_present_rects(&[[0, 0, 100, 50], [10, 10, 10, 20]]),
        Some([0, 0, 100, 50]),
    );

    // Extreme i32 coordinates never overflow width/height or area calculations.
    assert_eq!(
        coalesce_dx12_present_rects(&[[i32::MIN, 0, i32::MIN + 10, 10], [i32::MAX - 10, 0, i32::MAX, 10]]),
        None,
    );
}

#[test]
fn native_view_empty_cache_latches_only_after_sync_and_resyncs_on_transitions_or_swap() {
    let mut cache = NativeViewEmptyCache::new(4);

    // Querying without recording (e.g. missing HWND) must NOT latch empty state.
    assert!(cache.needs_sync((1u64, 0u64), true));
    assert!(cache.needs_sync((1, 0), true));

    // Once an empty sync completes cleanly, subsequent steady empty frames skip sync.
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));
    assert!(!cache.needs_sync((1, 0), true));

    // Non-empty frame runs sync and clears the empty-synced latch once recorded.
    assert!(cache.needs_sync((1, 0), false));
    cache.record_synced((1, 0), false);
    assert!(cache.needs_sync((1, 0), false));

    // Transition back to empty runs sync ONCE to hide previously shown views, then skips.
    assert!(cache.needs_sync((1, 0), true));
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));

    // New swap generation (resize / GPU rebind / CPU->GPU handover) runs sync once, then skips.
    assert!(cache.needs_sync((1, 1), true));
    cache.record_synced((1, 1), true);
    assert!(!cache.needs_sync((1, 1), true));

    // Bounded eviction prevents unbounded growth across closed windows.
    for w in 2..=6 {
        assert!(cache.needs_sync((w, 0), true));
        cache.record_synced((w, 0), true);
        assert!(!cache.needs_sync((w, 0), true));
    }
    // Evicted oldest key (1, 0) safely re-syncs once rather than leaking or skipping stale state.
    assert!(cache.needs_sync((1, 0), true));
    cache.record_synced((1, 0), true);
    assert!(!cache.needs_sync((1, 0), true));
}