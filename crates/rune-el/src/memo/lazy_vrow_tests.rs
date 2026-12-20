use std::cell::Cell;

use super::*;
use crate::memo::{
    as_next_build, enter, hash_of, in_retained_region, in_virtual_row, memo, virtual_row_tag,
};
use crate::runtime::ViewportMetrics;
use crate::runtime::layout_read::LayoutRects;
use crate::{Env, SystemAccent, col, text};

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
        true, false,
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

#[test]
fn nested_memo_and_cached_isolate_retained_region_and_virtual_row_scopes() {
    let row_a = virtual_row_tag("list", "a");
    let row_b = virtual_row_tag("list", "b");
    let d_same = digest("same-body");
    let d_wrap = digest("wrap-body");
    let d_root = digest("root-body");
    let cached_builds = Cell::new(0usize);

    let g = enter_test_scope(MemoCache::default());
    let (h0, h1, h2) = (Cell::new(0u64), Cell::new(0u64), Cell::new(0u64));
    drop(memo("outer", 1u32, || {
        h0.set(build_scope().unwrap().0);
        col()
            .child(memo("plain", 1u32, || text("p")))
            .child(in_retained_region(1, || {
                h1.set(build_scope().unwrap().0);
                col()
                    .child(memo("item", 1u32, || text("r1")))
                    .child(cached(d_same, || {
                        cached_builds.set(cached_builds.get() + 1);
                        text("c1")
                    }))
            }))
            .child(in_retained_region(2, || {
                h2.set(build_scope().unwrap().0);
                col()
                    .child(memo("item", 2u32, || text("r2")))
                    .child(cached(d_same, || {
                        cached_builds.set(cached_builds.get() + 1);
                        text("c2")
                    }))
            }))
            .child(in_virtual_row(row_a, || memo("row", 1u32, || text("va"))))
            .child(in_virtual_row(row_b, || memo("row", 2u32, || text("vb"))))
            .child(in_retained_region(1, || {
                in_virtual_row(row_a, || memo("both", 1u32, || text("b1")))
            }))
            .child(in_retained_region(10, || {
                cached(d_wrap, || memo("dleaf", 1u32, || text("dl1")))
            }))
            .child(in_retained_region(11, || {
                cached(d_wrap, || memo("dleaf", 2u32, || text("dl2")))
            }))
    }));
    // Same retained_region / virtual_row as parent must not emit duplicate delta segments.
    drop(in_retained_region(3, || {
        memo("reg", 1u32, || memo("child", 1u32, || text("rc")))
    }));
    drop(in_virtual_row(row_a, || {
        memo("vpar", 1u32, || memo("vchild", 1u32, || text("vc")))
    }));
    // Root cached() initialized via descendant in retained region 30 must not pollute its own prefix.
    drop(cached(d_root, || {
        col()
            .child(in_retained_region(30, || memo("m", 1u32, || text("m30"))))
            .child(memo("m", 2u32, || text("m0")))
    }));
    let (cache, _) = g.finish();

    assert_ne!(h0.get(), h1.get());
    assert_ne!(h0.get(), h2.get());
    assert_ne!(h1.get(), h2.get());
    assert_eq!(cached_builds.get(), 2);

    assert!(cache.entries.contains_key("outer/plain"));
    assert!(cache.entries.contains_key("outer/\0r1/item"));
    assert!(cache.entries.contains_key("outer/\0r2/item"));
    assert!(cache.entries.contains_key(format!("outer/\0v{row_a}/row").as_str()));
    assert!(cache.entries.contains_key(format!("outer/\0v{row_b}/row").as_str()));
    assert!(cache.entries.contains_key(format!("outer/\0r1/\0v{row_a}/both").as_str()));
    assert!(cache.entries.contains_key("\0r3/reg/child"));
    assert!(cache.entries.contains_key(format!("\0v{row_a}/vpar/vchild").as_str()));
    assert_eq!(cache.entries.keys().filter(|k| k.ends_with("/dleaf")).count(), 2);
    assert_eq!(cache.entries.keys().filter(|k| k.ends_with("/m")).count(), 2);
    assert!(cache.entries.keys().any(|k| k.ends_with("/\0r30/m")));
    assert!(cache.entries.keys().any(|k| k.ends_with("/m") && !k.contains("\0r30")));

    // Public memo identities strip all embedded \0r / \0v / digest segments.
    for e in cache.entries.values() {
        let (pub_id, _) = e.built.identity.as_ref().expect("named memo has identity");
        assert!(!pub_id.contains('\0'), "leaked internal segment in {pub_id:?}");
    }
    assert_eq!(cache.entries["outer/plain"].built.identity.as_ref().unwrap().0.as_ref(), "outer/plain");
    assert_eq!(cache.entries["outer/\0r1/item"].built.identity.as_ref().unwrap().0.as_ref(), "outer/item");
    assert_eq!(
        cache.entries[format!("outer/\0r1/\0v{row_a}/both").as_str()]
            .built
            .identity
            .as_ref()
            .unwrap()
            .0
            .as_ref(),
        "outer/both",
    );

    // Pass 2: bumping outer's version still reuses both region-scoped cached() entries.
    let g2 = enter_test_scope(cache);
    drop(memo("outer", 2u32, || {
        col()
            .child(in_retained_region(1, || {
                cached(d_same, || {
                    cached_builds.set(cached_builds.get() + 1);
                    text("c1")
                })
            }))
            .child(in_retained_region(2, || {
                cached(d_same, || {
                    cached_builds.set(cached_builds.get() + 1);
                    text("c2")
                })
            }))
    }));
    let _ = g2.finish();
    assert_eq!(cached_builds.get(), 2);
}

#[test]
fn keep_nested_rows_preserves_child_virtual_row_when_parent_is_zero() {
    let row_a = virtual_row_tag("list", "row-a");
    let child_key = format!("outer/\0v{row_a}/child");
    let grand_key = format!("outer/\0v{row_a}/child/grand");
    let d_inner = digest("nested-vrow-cached");

    let g1 = enter_test_scope(MemoCache::default());
    drop(memo("outer", 1u32, || {
        in_virtual_row(row_a, || {
            col()
                .child(memo("child", 1u32, || memo("grand", 1u32, || text("g"))))
                .child(cached(d_inner, || text("d")))
        })
    }));
    let (cache1, _) = g1.finish();
    assert_eq!(cache1.entries["outer"].virtual_row, 0);
    assert_eq!(cache1.entries[child_key.as_str()].virtual_row, row_a);
    assert_eq!(cache1.entries[grand_key.as_str()].virtual_row, row_a);
    assert!(cache1.digest_entries.values().all(|e| e.virtual_row == row_a));

    // Reuse outer (virtual_row == 0): nested entries must keep row_a rather than resetting to 0.
    let g2 = enter_test_scope(cache1);
    drop(memo("outer", 1u32, || panic!("outer should reuse")));
    let (cache2, _) = g2.finish();
    assert_eq!(cache2.entries["outer"].virtual_row, 0);
    assert_eq!(cache2.entries[child_key.as_str()].virtual_row, row_a);
    assert_eq!(cache2.entries[grand_key.as_str()].virtual_row, row_a);
    assert!(cache2.digest_entries.values().all(|e| e.virtual_row == row_a));

    // Reuse outer row A containing inner row B: B must stay tagged as B rather than A.
    let row_b = virtual_row_tag("inner-list", "row-b");
    assert_ne!(row_a, row_b);
    let outer_a_key = format!("\0v{row_a}/outer-a");
    let inner_b_key = format!("\0v{row_a}/outer-a/\0v{row_b}/inner-b");
    let g3 = enter_test_scope(MemoCache::default());
    drop(in_virtual_row(row_a, || {
        memo("outer-a", 1u32, || {
            in_virtual_row(row_b, || memo("inner-b", 1u32, || text("b")))
        })
    }));
    let (cache3, _) = g3.finish();
    assert_eq!(cache3.entries[outer_a_key.as_str()].virtual_row, row_a);
    assert_eq!(cache3.entries[inner_b_key.as_str()].virtual_row, row_b);

    let g4 = enter_test_scope(cache3);
    drop(in_virtual_row(row_a, || {
        memo("outer-a", 1u32, || panic!("outer-a should reuse"))
    }));
    let (cache4, _) = g4.finish();
    assert_eq!(cache4.entries[outer_a_key.as_str()].virtual_row, row_a);
    assert_eq!(cache4.entries[inner_b_key.as_str()].virtual_row, row_b);
}

#[test]
fn as_next_build_clears_pure_counts_for_cached_reuse() {
    let d = digest("reused-across-next-build");
    let builds = Cell::new(0usize);

    let g = enter_test_scope(MemoCache::default());
    drop(cached(d, || {
        builds.set(builds.get() + 1);
        text("v")
    }));
    as_next_build(|| {
        drop(cached(d, || {
            builds.set(builds.get() + 1);
            text("v")
        }));
    });
    let (cache, _) = g.finish();
    assert_eq!(builds.get(), 1);
    assert_eq!(cache.digest_entries.len(), 1);
}

#[test]
fn in_virtual_row_lazy_bytes_matches_str_hash_and_lazy_tags() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let list_path = "root/grid/13k";
    let seed = virtual_list_seed(list_path);
    let keys = [
        "",
        "0",
        "r0-c0",
        "0123456789abcdef",
        "0123456789012345678901",
        "01234567890123456789012",
        "exact-24-byte-key-012345",
        "exact-25-byte-key-0123456",
        "café-row-π-🦀",
        "a-very-long-row-key-exceeding-24-bytes-with-unicode-é🦀-tail",
    ];

    for &k in &keys {
        let mut fx_str = rune_core::fx::FxHasher::with_seed(seed);
        k.hash(&mut fx_str);
        let mut fx_bytes = rune_core::fx::FxHasher::with_seed(seed);
        vrow::hash_str_bytes(&mut fx_bytes, k.as_bytes());
        assert_eq!(fx_bytes.finish(), fx_str.finish(), "FxHasher mismatch for {k:?}");

        let mut def_str = DefaultHasher::new();
        k.hash(&mut def_str);
        let mut def_bytes = DefaultHasher::new();
        vrow::hash_str_bytes(&mut def_bytes, k.as_bytes());
        assert_eq!(def_bytes.finish(), def_str.finish(), "DefaultHasher mismatch for {k:?}");
    }

    let guard = enter_test_scope(MemoCache::default());
    for &k in &keys {
        let expected = virtual_row_tag(list_path, k);
        let from_str = in_virtual_row_lazy(seed, k, || build_scope_pass().expect("active scope").2);
        let from_bytes = in_virtual_row_lazy_bytes(seed, k.as_bytes(), || {
            build_scope_pass().expect("active scope").2
        });
        assert_eq!(from_str, expected, "str lazy tag mismatch for {k:?}");
        assert_eq!(from_bytes, expected, "bytes lazy tag mismatch for {k:?}");
    }
    let _ = guard.finish();
}
