use super::*;
use crate::memo::{enter, hash_of, in_virtual_row, memo, virtual_row_tag};
use crate::runtime::ViewportMetrics;
use crate::runtime::layout_read::LayoutRects;
use crate::{Env, SystemAccent, text};

fn enter_test_scope(cache: MemoCache) -> crate::memo::Guard {
    enter(
        cache,
        Env::new(true, 1.0),
        SystemAccent::default(),
        false,
        false,
        false,
        0,
        false,
        [0; 6],
        (800.0, 600.0),
        ViewportMetrics::from_window_size((800.0, 600.0)),
        true,
        None,
        LayoutRects::default(),
    )
}

#[test]
fn lazy_virtual_row_tag_matches_virtual_row_tag_with_zero_work_on_plain_rows() {
    let list_path = "root/scroll/list";
    let seed = virtual_list_seed(list_path);
    let keys = [
        "",
        "r0",
        "row-12345",
        "exact-24-byte-key-012345",
        "a-very-long-row-key-exceeding-24-bytes-for-eager-fallback",
        "café-row-π",
    ];

    // 1. Plain rows calling no memo burn 0 lazy hashes and 0 SCOPES RefCell borrows.
    let guard = enter_test_scope(MemoCache::default());
    LAZY_VROW_HASHES.with(|c| c.set(0));
    SCOPES.with(|cell| {
        let _hold_scopes = cell.borrow_mut();
        for i in 0..128 {
            let k = keys[i % 4];
            let val = in_virtual_row_lazy(seed, k, || i * 2);
            assert_eq!(val, i * 2);
        }
    });
    assert_eq!(
        LAZY_VROW_HASHES.with(|c| c.get()),
        0,
        "plain virtual rows without memo() must run 0 lazy hashes"
    );

    // 2. Materializing inside a row produces bit-exact `virtual_row_tag(list_path, key)`
    //    and caches the tag across subsequent calls in the same row.
    for &k in &keys {
        let expected = virtual_row_tag(list_path, k);
        LAZY_VROW_HASHES.with(|c| c.set(0));
        let (t1, t2) = in_virtual_row_lazy(seed, k, || {
            let (_, _, a) = build_scope_pass().expect("active scope");
            let (_, _, b) = build_scope_pass().expect("active scope");
            (a, b)
        });
        assert_eq!(t1, expected, "lazy tag mismatch for key {k:?}");
        assert_eq!(t2, expected, "cached tag mismatch for key {k:?}");
        assert_eq!(
            LAZY_VROW_HASHES.with(|c| c.get()),
            1,
            "key {k:?} must hash at most once per row across multiple reads"
        );
    }

    // 3. Nested virtual lists + memo() inside rows preserve exact tags and restore outer row.
    let inner_path = "root/scroll/list/outer-1/inner";
    let inner_seed = virtual_list_seed(inner_path);
    let expected_outer = virtual_row_tag(list_path, "outer-1");
    let expected_inner = virtual_row_tag(inner_path, "inner-9");
    let (outer_before, inner_tag, outer_after) = in_virtual_row_lazy(seed, "outer-1", || {
        drop(memo("cell", 1u32, || text("outer")));
        let a = build_scope_pass().unwrap().2;
        let b = in_virtual_row_lazy(inner_seed, "inner-9", || {
            drop(memo("cell", 2u32, || text("inner")));
            build_scope_pass().unwrap().2
        });
        let c = build_scope_pass().unwrap().2;
        (a, b, c)
    });
    assert_eq!(outer_before, expected_outer);
    assert_eq!(inner_tag, expected_inner);
    assert_eq!(outer_after, expected_outer);

    // 4. Nested `memo::enter` resets virtual row to 0 and restores outer row on finish AND on
    //    caught `SCOPES` borrow-panic unwind.
    let (nested_vrow, restored_vrow, after_panic_vrow) = in_virtual_row_lazy(seed, "outer-2", || {
        let inner_guard = enter_test_scope(MemoCache::default());
        let inner_v = build_scope_pass().unwrap().2;
        let _ = inner_guard.finish();
        let after_v = build_scope_pass().unwrap().2;
        let panicked = SCOPES.with(|cell| {
            let _hold = cell.borrow_mut();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _g = enter_test_scope(MemoCache::default());
            }))
            .is_err()
        });
        assert!(panicked, "re-entrant SCOPES.borrow_mut must panic");
        let after_p = build_scope_pass().unwrap().2;
        (inner_v, after_v, after_p)
    });
    let expected_outer2 = virtual_row_tag(list_path, "outer-2");
    assert_eq!(nested_vrow, 0);
    assert_eq!(restored_vrow, expected_outer2);
    assert_eq!(
        after_panic_vrow, expected_outer2,
        "caught panic during memo::enter must restore outer virtual row tag"
    );

    // 5. Explicit `in_virtual_row(tag, ..)` parity and `hash_of` sanity.
    let explicit = virtual_row_tag(list_path, "explicit");
    assert_eq!(explicit, hash_of(&(list_path, "explicit")).max(1));
    assert_eq!(
        in_virtual_row(explicit, || build_scope_pass().unwrap().2),
        explicit
    );
    assert_eq!(build_scope_pass().unwrap().2, 0);

    let (cache, _) = guard.finish();
    assert!(cache.entries.values().any(|e| e.virtual_row == expected_outer));
    assert!(cache.entries.values().any(|e| e.virtual_row == expected_inner));
}