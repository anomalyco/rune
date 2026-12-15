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