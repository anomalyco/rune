//! Tests for parent-first cohort cascade eviction and shared-digest `Rc` refcount protection
//! in [`MemoCache::keep_since`].

use std::rc::Rc;

use super::super::*;
use crate::{Env, col, el, text};

fn enter_cache(cache: MemoCache) -> Guard {
    enter(
        cache,
        Env::new(true, 1.0),
        crate::SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
        None,
        LayoutRects::default(),
    )
}

fn assert_cold_gauge_exact(cache: &MemoCache) {
    if procwatch::gauges_enabled() {
        assert_eq!(
            cache.gauges.cold_bytes(),
            cache.cold_bytes() as usize,
            "MEMO_COLD_GAUGE must match exact cold_bytes()",
        );
    }
}

#[test]
fn parent_first_cascade_frees_evicted_children_under_count_and_byte_caps() {
    // 1. Entry-count cap: 4 depth-0 sibling rows each with 3 nested digest leaves (16 cold entries).
    //    Capping to 8 entries evicts 2 complete rows + their 6 unshared leaves, leaving 2 intact
    //    rows + 6 leaves, and every evicted child's `Rc<Built>` drops to strong_count == 0.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for r in 0..4u64 {
        drop(memo(format!("row-{r}"), 0u32, move || {
            col().children(
                (0..3u64)
                    .map(move |l| cached((r + 1, l + 100), move || text(format!("leaf {r}:{l}")))),
            )
        }));
    }
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 64);
    let leaf_weaks: Vec<(super::super::key::DigestKey, _)> = cache
        .digest_entries
        .iter()
        .map(|(&dk, e)| (dk, Rc::downgrade(&e.built.0)))
        .collect();
    assert_eq!(cache.entries.len(), 4);
    assert_eq!(leaf_weaks.len(), 12);

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other-tab", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 8);

    assert_eq!(
        cache.entries.len() - 1 + cache.digest_entries.len(),
        8,
        "count-cap cascade hits exact max_cold == 8",
    );
    let surviving_rows = (0..4u64)
        .filter(|r| cache.entries.contains_key(format!("row-{r}").as_str()))
        .count();
    assert_eq!(
        surviving_rows, 2,
        "parent-first cascade keeps 2 intact sibling rows instead of evicting all 4 parents",
    );
    let mut evicted_leaves = 0usize;
    for (dk, weak) in &leaf_weaks {
        if !cache.digest_entries.contains_key(dk) {
            assert!(
                weak.upgrade().is_none(),
                "evicted leaf digest must drop to strong_count == 0 (never pinned by surviving parent)",
            );
            evicted_leaves += 1;
        }
    }
    assert_eq!(
        evicted_leaves, 6,
        "all 6 leaves of the 2 evicted rows dropped cleanly"
    );
    assert_cold_gauge_exact(&cache);

    // 2. Byte-cap pressure across 6 sibling depth-0 rows (~2 KiB leaf each): capping to 9 KiB
    //    cascades evicted rows with their leaves, freeing every evicted leaf's `Rc<Built>`.
    let mut cache = MemoCache::default();
    let since = cache.next_pass();
    let g = enter_cache(cache);
    for r in 0..6u64 {
        drop(memo(format!("srow-{r}"), 0u32, move || {
            col().child(cached((r + 10, 1), || text("z".repeat(2048))))
        }));
    }
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);
    let byte_weaks: Vec<(super::super::key::DigestKey, _)> = cache
        .digest_entries
        .iter()
        .map(|(&dk, e)| (dk, Rc::downgrade(&e.built.0)))
        .collect();

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("other-tab", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 9 * 1024);

    assert!(cache.cold_bytes() <= 9 * 1024);
    let surviving_rows = (0..6u64)
        .filter(|r| cache.entries.contains_key(format!("srow-{r}").as_str()))
        .count();
    assert!(
        surviving_rows >= 2,
        "byte-cap cascade preserves intact sibling depth-0 rows (survived={surviving_rows})",
    );
    for (dk, weak) in &byte_weaks {
        if !cache.digest_entries.contains_key(dk) {
            assert!(
                weak.upgrade().is_none(),
                "byte-evicted leaf digest must drop to strong_count == 0",
            );
        }
    }
    assert_cold_gauge_exact(&cache);
}

#[test]
fn shared_digest_pinned_by_surviving_younger_parent_is_not_cascade_evicted() {
    let mut cache = MemoCache::default();

    // Commit 1: older parent `p1` builds unshared leaf `(100, 1)` and shared digest `(999, 999)`.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("p1", 0u32, || {
        col().children([
            cached((100, 1), || text("u".repeat(2048))),
            cached((999, 999), || text("s".repeat(2048))),
        ])
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);

    let u1_key = cache
        .digest_entries
        .keys()
        .copied()
        .find(|dk| dk.h1 == 100 && dk.h2 == 1)
        .expect("unshared leaf key in p1");
    let shared_key = cache
        .digest_entries
        .keys()
        .copied()
        .find(|dk| dk.h1 == 999 && dk.h2 == 999)
        .expect("shared digest key in p1");
    let shared_placeholder = cache.digest_entries[&shared_key].built.placeholder(None);
    let u1_weak = Rc::downgrade(&cache.digest_entries[&u1_key].built.0);
    let shared_weak = Rc::downgrade(&cache.digest_entries[&shared_key].built.0);

    // Commit 2: younger parent `p2` embeds a placeholder referencing the same `shared_key`
    // `BuiltRc` (strong_count = 3: cache + p1.built + p2.built) plus its own unshared leaf.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("p2", 0u32, move || {
        col().children([
            cached((200, 2), || text("v".repeat(2048))),
            shared_placeholder,
        ])
    }));
    cache = g.finish().0;
    cache.keep_since_with_byte_budget(since, 32, 64, 64 * 1024);
    assert_eq!(Rc::strong_count(&cache.digest_entries[&u1_key].built.0), 2);
    assert_eq!(
        Rc::strong_count(&cache.digest_entries[&shared_key].built.0),
        3
    );

    // Commit 3: unmount `p2` too so all 5 entries are cold:
    // {p1, u1, shared} (cold_since = 2) and {p2, u2} (cold_since = 3).
    // Cap to 3 cold entries: `p1` + `u1` evict, while `shared` stays pinned by surviving `p2`
    // (`strong_count == 2` after dropping `p1`) so cascade skips it and keeps gauges exact.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 32, 3);

    assert!(!cache.entries.contains_key("p1"), "older parent p1 evicted");
    assert!(
        !cache.digest_entries.contains_key(&u1_key),
        "unshared child u1 cascade-evicted"
    );
    assert!(
        u1_weak.upgrade().is_none(),
        "unshared child u1 dropped to strong_count == 0"
    );

    assert!(
        cache.entries.contains_key("p2"),
        "younger parent p2 survived"
    );
    assert!(
        cache.digest_entries.contains_key(&shared_key),
        "shared digest pinned by surviving p2 must stay cached and accounted",
    );
    assert_eq!(
        Rc::strong_count(&cache.digest_entries[&shared_key].built.0),
        2,
        "shared digest refcount dropped from 3 -> 2 (cache + surviving p2)",
    );
    assert!(
        shared_weak.upgrade().is_some(),
        "shared digest Built stays alive for p2"
    );
    assert_cold_gauge_exact(&cache);
}

#[test]
fn memo_gauges_track_tables_cached_closures_and_keep_eviction_telemetry_independent() {
    use super::{MEMO_LIVE_GAUGE, entry_cold_bytes};

    let mut cache = MemoCache::default();
    cache.flattened.reserve(64);
    cache.flattened_lists.reserve(32);
    cache.flattened_siblings.reserve(32);
    cache.pure_counts.reserve(32);
    cache.split_scratch.reserve(256);
    cache.sync_gauges();
    if procwatch::gauges_enabled() {
        let tables_before = cache.gauges.table_bytes();
        let flat_entry = std::mem::size_of::<(u64, crate::runtime::memo_reuse::FlattenedMemo)>();
        assert!(tables_before >= 64 * flat_entry);
        assert!(MEMO_LIVE_GAUGE.get() >= tables_before as i64);
        cache.rest();
        assert!(cache.gauges.table_bytes() <= tables_before);
    }

    let payload = [7u8; 512];
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("memo-small", 0u32, || el().on_press(|_: &mut ()| {})));
    drop(memo("memo-large", 0u32, || {
        el().on_press(move |_: &mut ()| {
            std::hint::black_box(payload);
        })
    }));
    // Outer wrapper sharing inner memo's `Rc<Shared>` must not double-count inner closures.
    drop(memo("memo-wrap", 0u32, || {
        memo("memo-inner", 0u32, || {
            col().child(el().on_press(move |_: &mut ()| {
                std::hint::black_box(payload);
            }))
        })
    }));
    cache = g.finish().0;
    cache.keep_since(since, f64::NAN);

    // Cold-eviction structural byte accounting stays independent of diagnostic closure extras.
    let small_struct = entry_cold_bytes(&cache.entries["memo-small"]);
    let large_struct = entry_cold_bytes(&cache.entries["memo-large"]);
    assert_eq!(small_struct, large_struct);

    if procwatch::gauges_enabled() {
        let extra_large = cache
            .gauges
            .closure_extra_for(cache.entries["memo-large"].built.id);
        let extra_inner = cache
            .gauges
            .closure_extra_for(cache.entries["memo-wrap/memo-inner"].built.id);
        let extra_wrap = cache
            .gauges
            .closure_extra_for(cache.entries["memo-wrap"].built.id);
        assert!(
            extra_large >= 448,
            "512 B capture excess expected >= 448 (got {extra_large})",
        );
        assert!(extra_inner >= 448);
        assert_eq!(
            extra_wrap, 0,
            "wrapper sharing inner Rc<Shared> must not double-count",
        );
        assert_eq!(cache.gauges.live_closure_bytes(), extra_large + extra_inner);
        assert_eq!(cache.gauges.cold_closure_bytes(), 0);

        // Moving memos cold transfers cached closure attribution from live to cold without re-walking.
        let since2 = cache.next_pass();
        let g2 = enter_cache(cache);
        drop(memo("memo-small", 0u32, || el().on_press(|_: &mut ()| {})));
        cache = g2.finish().0;
        cache.keep_since(since2, f64::NAN);
        assert_eq!(cache.gauges.live_closure_bytes(), 0);
        assert_eq!(cache.gauges.cold_closure_bytes(), extra_large + extra_inner);
        assert_eq!(cache.gauges.cold_bytes(), cache.cold_bytes() as usize);
    }
}
