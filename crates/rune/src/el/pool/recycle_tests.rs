use super::*;
use crate::el::{col, pool, row, text, text_fmt};
use crate::tooling::test_alloc::allocs;

#[test]
fn recycle_children_1_to_4_leaves_is_zero_alloc_and_single_borrow() {
    pool::clear_pool();
    let long_a = "alpha-leaf-longer-than-twenty-two-bytes-01";
    let long_b = "bravo-leaf-longer-than-twenty-two-bytes-02";
    let long_c = "charlie-leaf-longer-than-twenty-two-bytes-03";
    let long_d = "delta-leaf-longer-than-twenty-two-bytes-04";

    for count in 1..=4usize {
        let make_row = || {
            let mut r = row();
            for label in [long_a, long_b, long_c, long_d].into_iter().take(count) {
                r = r.child(text(label));
            }
            r
        };
        drop(make_row());
        assert!(pool::children_pool_len() >= 1);
        assert!(pool::text_spec_pool_len() >= count);
        assert!(pool::exact_str_pool_len() >= count);

        reset_pool_park_borrows();
        let before = allocs();
        for _ in 0..32 {
            drop(make_row());
        }
        let delta = allocs() - before;
        assert_eq!(delta, 0, "warm {count}-leaf row build+drop must allocate 0 bytes");
        assert_eq!(
            pool_park_borrows(),
            32,
            "each {count}-leaf row drop must take exactly 1 EL_POOL park borrow"
        );
        assert_eq!(
            pool::pool_bytes(),
            pool::recomputed_pool_bytes(),
            "O(1) retained_bytes() must match full-scan sum after {count}-leaf recycling"
        );
    }
}

#[test]
fn recycle_children_batched_keeps_o1_retained_bytes_exact_through_trim_and_clear() {
    pool::clear_pool();
    let make_nested = || {
        col().children((0..8).map(|i| {
            row()
                .child(text_fmt(format_args!("nested-row-{i:04}-payload-beyond-inline")))
                .child(text_fmt(format_args!("nested-val-{i:04}-payload-beyond-inline")))
        }))
    };
    drop(make_nested());

    reset_pool_park_borrows();
    let before = allocs();
    drop(make_nested());
    assert_eq!(allocs() - before, 0, "warm nested container recycle must allocate 0 bytes");
    assert_eq!(pool_park_borrows(), 1, "nested container must park under 1 EL_POOL borrow");
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());

    pool::trim_pool();
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }
    pool::clear_pool();
    assert_eq!(pool::pool_bytes(), 0);
    assert_eq!(pool::recomputed_pool_bytes(), 0);
    assert_eq!(pool::pool_gauge_bytes(), 0);
    assert_eq!(scratch_heap_bytes(), 0);
}

#[test]
fn recycle_large_flat_container_is_zero_alloc_and_chunk_flushed_when_warm() {
    const LABEL: &str = "grid-cell-payload-beyond-inline-22b";
    const COUNT: usize = 4_000;
    let make_grid = |count: usize| col().children((0..count).map(|_| row().child(text(LABEL))));

    // 1,023 children + 1 root = 1,024 harvested child buffers fits in a single EL_POOL borrow;
    // 1,024 children + 1 root = 1,025 triggers one mid-walk flush plus the final flush.
    pool::clear_pool();
    let exact = make_grid(1_023);
    reset_pool_park_borrows();
    drop(exact);
    assert_eq!(pool_park_borrows(), 1, "1,024 harvested buffers must fit in 1 EL_POOL borrow");

    let one_over = make_grid(1_024);
    reset_pool_park_borrows();
    drop(one_over);
    assert_eq!(pool_park_borrows(), 2, "1,025 harvested buffers must flush in 2 EL_POOL borrows");

    // Warm EL_POOL buckets and TLS scratch up to the 1,024-entry chunk cap on a 4,000-cell flat
    // container (matching `grid_13k_virt`'s mounted window).
    pool::clear_pool();
    drop(make_grid(COUNT));
    let scratch_after_warm = scratch_heap_bytes();
    assert!(scratch_after_warm > 0);
    assert!(scratch_after_warm <= pool::max_retained_scratch_bytes());
    assert_eq!(pool::children_pool_len(), COUNT);
    assert_eq!(pool::large_children_pool_len(), 1);
    assert_eq!(pool::text_spec_pool_len(), COUNT);
    assert_eq!(pool::exact_str_pool_len(), COUNT);

    // Dropping another 4,000-cell flat container must neither grow scratch past 1,024 nor
    // `shrink_to(1_024)` on exit (0 allocations or reallocations).
    let grid = make_grid(COUNT);
    reset_pool_park_borrows();
    let before_drop = allocs();
    drop(grid);
    assert_eq!(
        allocs() - before_drop,
        0,
        "warm {COUNT}-cell flat container drop must perform 0 allocs/reallocs"
    );
    assert_eq!(
        pool_park_borrows(),
        (COUNT + 1).div_ceil(1_024) as u64,
        "4,001 harvested child buffers must flush in 1,024-entry chunks"
    );
    assert_eq!(scratch_heap_bytes(), scratch_after_warm);
    assert_eq!(pool::pool_bytes(), pool::recomputed_pool_bytes());
    if procwatch::gauges_enabled() {
        assert_eq!(pool::pool_gauge_bytes(), pool::pool_bytes());
    }

    pool::clear_pool();
}