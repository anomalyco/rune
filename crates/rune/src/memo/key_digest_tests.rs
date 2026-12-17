use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use super::*;
use crate::{Cx, Env, Pixels, Runtime, col, el, text};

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
        false, false,
        None,
        LayoutRects::default(),
    )
}

struct CountingKey<'a> {
    key: &'a str,
    conversions: &'a Cell<usize>,
}

impl IntoMemoKey for CountingKey<'_> {
    fn memo_key_str(&self) -> &str {
        self.key
    }

    fn into_rc_str(self) -> Rc<str> {
        self.conversions.set(self.conversions.get() + 1);
        Rc::from(self.key)
    }
}

#[test]
fn el_key_el_and_node_sizes_stay_pinned_and_flatten_shares_rc_key() {
    assert_eq!(
        std::mem::size_of::<crate::el::ElKey>(),
        std::mem::size_of::<Option<String>>(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<Option<El>>(), 160);
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    }

    // Passing `Rc<str>` to `El::key` and flattening into `Node::key` moves/shares the exact `Rc`.
    let shared: Rc<str> = Rc::from("shared-node-key");
    let before = crate::tooling::test_alloc::allocs();
    let e = el().key(Rc::clone(&shared));
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "El::key(Rc<str>) must perform 0 heap allocations",
    );
    assert!(Rc::ptr_eq(&e.key.shared_rc().unwrap(), &shared));

    let mut rt = Runtime::new(
        Rc::clone(&shared),
        |k: &Rc<str>, _: &mut Cx<Rc<str>>| el().key(k).size(20.0, 20.0),
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let node = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared-node-key"))
        .expect("flattened node");
    assert!(
        Rc::ptr_eq(&node.key.shared_rc().unwrap(), &shared),
        "Node::key must share the Rc<str> moved from ElKey without copying",
    );
}

#[test]
fn into_memo_key_supports_all_string_types_and_skips_conversion_on_hits() {
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::Off);

    let memo_conv = Cell::new(0usize);
    let hash_conv = Cell::new(0usize);
    let reg_conv = Cell::new(0usize);
    let regw_conv = Cell::new(0usize);

    let owned_string = String::from("owned-string");
    let ref_string = String::from("ref-string");
    let mut mut_string = String::from("mut-str");
    let cow_owned: Cow<'_, str> = Cow::Owned(String::from("cow-owned"));
    let cow_ref: Cow<'_, str> = Cow::Owned(String::from("cow-ref"));
    let cow_borrowed: Cow<'_, str> = Cow::Borrowed("cow-borrowed");
    let rc_key: Rc<str> = Rc::from("rc-key");
    let rc_ref_key: Rc<str> = Rc::from("rc-ref-key");
    let arc_key: Arc<str> = Arc::from("arc-key");
    let arc_ref_key: Arc<str> = Arc::from("arc-ref-key");
    let box_key: Box<str> = Box::from("box-key");

    // Pass 1: misses convert each key once.
    let g = enter_cache(cache);
    let m1 = memo(CountingKey { key: "k-memo", conversions: &memo_conv }, 1u32, el);
    let mh1 = memo_with_hash(CountingKey { key: "k-hash", conversions: &hash_conv }, 2, el);
    let r1 = region(CountingKey { key: "k-region", conversions: &reg_conv }, el);
    let rw1 = region_with(CountingKey { key: "k-region-w", conversions: &regw_conv }, 3u32, el);
    drop(memo("lit-str", 0u32, el));
    drop(memo(mut_string.as_mut_str(), 0u32, el));
    drop(memo(owned_string, 0u32, el));
    drop(memo(&ref_string, 0u32, el));
    drop(memo(cow_owned, 0u32, el));
    drop(memo(&cow_ref, 0u32, el));
    drop(memo(cow_borrowed, 0u32, el));
    drop(memo(rc_key, 0u32, el));
    drop(memo(&rc_ref_key, 0u32, el));
    drop(memo(arc_key, 0u32, el));
    drop(memo(&arc_ref_key, 0u32, el));
    drop(memo(box_key, 0u32, el));
    cache = g.finish().0;

    assert_eq!(memo_conv.get(), 1);
    assert_eq!(hash_conv.get(), 1);
    assert_eq!(reg_conv.get(), 1);
    assert_eq!(regw_conv.get(), 1);

    // Pass 2: cache hits must never invoke `IntoMemoKey::into_rc_str` and must reuse the same `Rc<str>`.
    let g = enter_cache(cache);
    let m2 = memo(CountingKey { key: "k-memo", conversions: &memo_conv }, 1u32, el);
    let mh2 = memo_with_hash(CountingKey { key: "k-hash", conversions: &hash_conv }, 2, el);
    let r2 = region(CountingKey { key: "k-region", conversions: &reg_conv }, el);
    let rw2 = region_with(CountingKey { key: "k-region-w", conversions: &regw_conv }, 3u32, el);
    cache = g.finish().0;

    assert_eq!(memo_conv.get(), 1, "memo hit must not convert key");
    assert_eq!(hash_conv.get(), 1, "memo_with_hash hit must not convert key");
    assert_eq!(reg_conv.get(), 1, "region hit must not convert key");
    assert_eq!(regw_conv.get(), 1, "region_with hit must not convert key");
    assert_eq!(m2.key.as_deref(), Some("k-memo"));
    assert_eq!(mh2.key.as_deref(), Some("k-hash"));
    assert_eq!(r2.key.as_deref(), Some("k-region"));
    assert_eq!(rw2.key.as_deref(), Some("k-region-w"));
    assert!(Rc::ptr_eq(&m1.key.shared_rc().unwrap(), &m2.key.shared_rc().unwrap()));
    assert!(Rc::ptr_eq(&mh1.key.shared_rc().unwrap(), &mh2.key.shared_rc().unwrap()));
    assert!(Rc::ptr_eq(&r1.key.shared_rc().unwrap(), &r2.key.shared_rc().unwrap()));
    assert!(Rc::ptr_eq(&rw1.key.shared_rc().unwrap(), &rw2.key.shared_rc().unwrap()));
    assert_eq!(cache.hits, 4);
}

#[test]
fn memo_region_and_cached_hits_perform_zero_heap_allocations() {
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::Off);

    let owned_key = String::from("steady-string-ref-key");
    let rc_key: Rc<str> = Rc::from("steady-rc-owned-key");
    let rc_ref_key: Rc<str> = Rc::from("steady-rc-ref-key");
    let arc_ref_key: Arc<str> = Arc::from("steady-arc-ref-key");
    let d_plain = digest("steady-cached-plain");
    let d_keyed = digest("steady-cached-keyed");
    let reg_ver = hash_of(&(0x7265_6769_6f6e_0001u64, ()));

    let run_pass = |cache: MemoCache, outer_ver: u32, measure: bool| -> (MemoCache, usize, usize) {
        let g = enter_cache(cache);
        let before = if measure {
            crate::tooling::test_alloc::allocs()
        } else {
            0
        };
        let e1 = memo("steady-str-key", 1u32, el);
        let e2 = memo(&owned_key, 2u32, el);
        let e3 = memo(Cow::Borrowed("steady-cow-key"), 3u32, el);
        let e4 = memo(Rc::clone(&rc_key), 4u32, el);
        let e5 = memo(&rc_ref_key, 4u32, el);
        let e6 = memo(&arc_ref_key, 5u32, el);
        let e7 = memo_with_hash("steady-hash-key", 99, el);
        let e8 = memo("steady-outer", 6u32, || {
            col().child(memo("steady-inner", 7u32, el))
        });
        let mut reg_slot = Some("steady-region-inner-key");
        let e9 = memo_inner(&mut reg_slot, reg_ver, true, &mut || el());
        #[cfg(not(debug_assertions))]
        let e9_pub = region("steady-region-pub-key", el);
        let e10 = cached(d_plain, el);
        let e11 = cached(d_keyed, || el().key("cached-root-key"));
        let delta = if measure {
            crate::tooling::test_alloc::allocs() - before
        } else {
            0
        };
        // Also measure a nested prefixed memo hit (`"prefixed-parent/nested-leaf"`) when its
        // enclosing parent misses and re-runs its closure. `nested-prime` runs first so the
        // parent's freshly pushed `s.nested` Vec already has capacity before measuring `nested-leaf`.
        let mut nested_delta = 0usize;
        let e12 = memo("prefixed-parent", outer_ver, || {
            let prime = memo("nested-prime", 0u32, el);
            let b = if measure {
                crate::tooling::test_alloc::allocs()
            } else {
                0
            };
            let leaf = memo("nested-leaf", 0u32, el);
            if measure {
                nested_delta = crate::tooling::test_alloc::allocs() - b;
            }
            assert_eq!(leaf.key.as_deref(), Some("nested-leaf"));
            col().children([prime, leaf])
        });
        assert_eq!(e1.key.as_deref(), Some("steady-str-key"));
        assert_eq!(e2.key.as_deref(), Some("steady-string-ref-key"));
        assert_eq!(e3.key.as_deref(), Some("steady-cow-key"));
        assert_eq!(e4.key.as_deref(), Some("steady-rc-owned-key"));
        assert_eq!(e5.key.as_deref(), Some("steady-rc-ref-key"));
        assert_eq!(e6.key.as_deref(), Some("steady-arc-ref-key"));
        assert_eq!(e7.key.as_deref(), Some("steady-hash-key"));
        assert_eq!(e8.key.as_deref(), Some("steady-outer"));
        assert_eq!(e9.key.as_deref(), Some("steady-region-inner-key"));
        #[cfg(not(debug_assertions))]
        assert_eq!(e9_pub.key.as_deref(), Some("steady-region-pub-key"));
        assert_eq!(e10.key.as_deref(), None);
        assert_eq!(e11.key.as_deref(), Some("cached-root-key"));
        assert_eq!(e12.key.as_deref(), Some("prefixed-parent"));
        drop((e1, e2, e3, e4, e5, e6, e7, e8, e9, e10, e11, e12));
        #[cfg(not(debug_assertions))]
        drop(e9_pub);
        (g.finish().0, delta, nested_delta)
    };

    // Pass 1: populate cache; Pass 2: warm OnceLocks, id_scratch, and scratch capacities.
    (cache, _, _) = run_pass(cache, 0, false);
    (cache, _, _) = run_pass(cache, 1, false);

    // Pass 3: steady-state reuse across top-level, nested prefixed, region, and cached() hits.
    let (cache, allocs, nested_allocs) = run_pass(cache, 2, true);
    assert_eq!(allocs, 0, "steady memo/region/cached hits must perform 0 heap allocations");
    assert_eq!(
        nested_allocs, 0,
        "nested prefixed memo hit must reuse id_scratch with 0 heap allocations",
    );
    assert_eq!(cache.digest_entries.len(), 2);
}

#[test]
fn cached_digest_key_isolates_virtual_rows_scopes_retained_and_duplicate_occ() {
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::Off);
    let d = digest("shared-block");
    let row_a = virtual_row_tag("list", "r0");
    let row_b = virtual_row_tag("list", "r1");
    let builds = Cell::new(0usize);
    let bump = || {
        builds.set(builds.get() + 1);
        text("block")
    };

    let run = |cache: MemoCache, b_ver: u32| -> MemoCache {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        // Duplicate occurrences at root scope: occ 0, 1, 2.
        drop(cached(d, &bump));
        drop(cached(d, &bump));
        drop(cached(d, &bump));
        // Distinct virtual rows with the same digest.
        drop(in_virtual_row(row_a, || cached(d, &bump)));
        drop(in_virtual_row(row_b, || cached(d, &bump)));
        // Distinct named scopes with the same digest.
        drop(memo("scope-a", 0u32, || cached(d, &bump)));
        drop(memo("scope-b", b_ver, || cached(d, &bump)));
        // Distinct retained regions with the same digest.
        drop(in_retained_region(1, || cached(d, &bump)));
        drop(in_retained_region(2, || cached(d, &bump)));
        // Nested cached inside cached using the exact same digest.
        drop(cached(d, || {
            builds.set(builds.get() + 1);
            col().child(cached(d, &bump))
        }));
        let mut next = g.finish().0;
        next.keep_since(since, 0.0);
        next
    };

    cache = run(cache, 0);
    assert_eq!(cache.entries.len(), 2, "only scope-a and scope-b live in string entries");
    assert_eq!(
        cache.digest_entries.len(),
        11,
        "3 root occs + 2 vrows + 2 scopes + 2 retained + outer/inner nested = 11 distinct DigestKeys",
    );
    let builds_pass1 = builds.get();
    assert_eq!(builds_pass1, 11);

    // Pass 2: every single entry hits with zero rebuilds, and keep_nested_rows keeps nested digests live.
    cache = run(cache, 0);
    assert_eq!(builds.get(), builds_pass1, "all 11 digest entries must hit");
    assert_eq!(cache.live_len(), 13);

    // Pass 3: scope-a hits (closure skipped) while scope-b misses (version bumped).
    // scope-b's nested cached() must still hit because pure_counts is scoped per-scope.
    cache = run(cache, 1);
    assert_eq!(
        builds.get(),
        builds_pass1,
        "scope-b's nested cached() must reuse its entry even when scope-a hits",
    );

    // Named memos inside distinct cached() scopes must not collide and must strip `\0` publicly.
    // Also verify `"tab"` and `"tab/"` keep distinct scope separators in `ensure_digest_prefix`.
    let g = enter_cache(cache);
    let a = cached(digest("wrap-a"), || memo("inner", 1u32, || text("A")));
    let b = cached(digest("wrap-b"), || memo("inner", 2u32, || text("B")));
    let c = memo("outer", 0u32, || {
        cached(digest("wrap-c"), || memo("inner", 3u32, || text("C")))
    });
    let t1 = memo("tab", 0u32, || {
        cached(digest("sep"), || memo("leaf", 1u32, || text("T1")))
    });
    let t2 = memo("tab/", 0u32, || {
        cached(digest("sep"), || memo("leaf", 2u32, || text("T2")))
    });
    cache = g.finish().0;
    let mut inner_identities: Vec<&str> = cache
        .entries
        .values()
        .filter_map(|e| e.built.identity.as_ref().map(|(id, _)| id.as_ref()))
        .collect();
    inner_identities.sort_unstable();
    assert!(inner_identities.contains(&"inner"));
    assert!(inner_identities.contains(&"outer/inner"));
    assert!(inner_identities.iter().all(|id| !id.contains('\0')));
    let sep_leaves = cache
        .entries
        .keys()
        .filter(|id| id.ends_with("/leaf") && (id.starts_with("tab/\0") || id.starts_with("tab//\0")))
        .count();
    assert_eq!(sep_leaves, 2, "\"tab\" and \"tab/\" must produce distinct digest prefixes");
    drop((a, b, c, t1, t2));
}

#[test]
fn evict_prefix_trailing_slash_matches_nested_digest_entries_exactly() {
    let mut cache = MemoCache::default();
    let d1 = digest("ev-d1");
    let d2 = digest("ev-d2");
    let d3 = digest("ev-d3");
    let d4 = digest("ev-d4");

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab", 0u32, || {
        col().child(cached(d1, || col().child(cached(d2, || text("deep")))))
    }));
    drop(memo("tab-other", 0u32, || cached(d3, || text("other"))));
    drop(cached(d4, || text("top")));
    cache = g.finish().0;
    cache.keep_since(since, 0.0);
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.digest_entries.len(), 4);

    // Non-matching suffix-like prefix "ab/" must not evict "tab"'s digest children.
    cache.evict_prefix("ab/");
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.digest_entries.len(), 4);

    // Trailing-slash "tab/" keeps "tab" itself, evicts "tab"'s nested digest children (d1, d2),
    // and leaves "tab-other" (d3) and top-level (d4) intact.
    cache.evict_prefix("tab/");
    assert!(cache.entries.contains_key("tab"), "\"tab\" does not start with \"tab/\"");
    assert!(cache.entries.contains_key("tab-other"));
    assert_eq!(cache.digest_entries.len(), 2, "tab/'s nested d1 and d2 evicted, d3 and d4 kept");

    // Prefix without trailing slash "tab" evicts both "tab" and "tab-other" and d3, keeping d4.
    cache.evict_prefix("tab");
    assert!(cache.entries.is_empty());
    assert_eq!(cache.digest_entries.len(), 1, "only top-level d4 survives evict_prefix(\"tab\")");
}

#[test]
fn cached_digest_entries_follow_keep_since_evict_prefix_rest_and_gauges() {
    use super::retention::{MEMO_COLD_GAUGE, MEMO_LIVE_GAUGE};

    let mut cache = MemoCache::default();
    let d1 = digest("d1");
    let d2 = digest("d2");
    let d3 = digest("d3");
    let d4 = digest("d4");

    // Pass 1: build nested cached() under tab-a, tab-b, and top-level.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(memo("tab-a", 0u32, || {
        col().child(cached(d1, || col().child(cached(d2, || text("deep")))))
    }));
    drop(memo("tab-b", 0u32, || cached(d3, || text("branch-b"))));
    drop(cached(d4, || text("top-level")));
    cache = g.finish().0;
    cache.keep_since(since, 0.0);
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.digest_entries.len(), 4);
    assert_eq!(cache.len(), 6);
    assert_eq!(cache.live_len(), 6);

    // evict_prefix("tab-a") removes tab-a AND both nested digest entries (d1, d2).
    cache.evict_prefix("tab-a");
    assert!(!cache.entries.contains_key("tab-a"));
    assert!(cache.entries.contains_key("tab-b"));
    assert_eq!(cache.digest_entries.len(), 2, "d1 and d2 evicted, d3 and d4 kept");

    // Even if tab-b is removed first (simulating parent-first cold eviction), evict_prefix("tab-b")
    // still drops d3 via owner_path while preserving top-level d4.
    cache.entries.remove("tab-b");
    cache.evict_prefix("tab-b");
    assert_eq!(cache.digest_entries.len(), 1, "orphaned d3 dropped, top-level d4 kept");

    // Unmount d4 while building a new live cached() entry: d4 transitions live -> cold,
    // allocating EntryCold for cold grace metadata.
    let entry_cold_alloc = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<EntryCold>();
    let live_d4 = cache.gauges.live_bytes();
    let d5 = digest("d5");
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d5, || text("active-cached")));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 3, 16);
    assert_eq!(cache.digest_entries.len(), 2);
    assert_eq!(cache.live_len(), 1);
    if procwatch::gauges_enabled() {
        assert!(cache.gauges.live_bytes() > 0);
        assert_eq!(cache.gauges.cold_bytes(), live_d4 + entry_cold_alloc);
        assert_eq!(cache.cold_bytes() as usize, cache.gauges.cold_bytes());
        assert!(MEMO_LIVE_GAUGE.get() >= cache.gauges.live_bytes() as i64);
        assert!(MEMO_COLD_GAUGE.get() >= (live_d4 + entry_cold_alloc) as i64);
    }

    // Warm hit revives cold d4 immediately (cold -> live) and collapses EntryCold back to Cold::NONE.
    let live_d5 = cache.gauges.live_bytes();
    let g = enter_cache(cache);
    drop(cached(d4, || text("top-level")));
    cache = g.finish().0;
    assert!(
        cache.digest_entries.values().all(|e| e.cold.is_empty()),
        "reviving a plain digest leaf collapses EntryCold back to Cold::NONE",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.cold_bytes(), 0);
        assert_eq!(cache.gauges.live_bytes(), live_d5 + live_d4);
    }

    // Move d4 back to cold and verify rest() flushes cold digest entries while keeping live d5.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d5, || text("active-cached")));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, 3, 16);
    assert_eq!(cache.digest_entries.len(), 2);
    cache.rest();
    assert_eq!(cache.digest_entries.len(), 1, "rest() flushes cold digest entries");
    assert_eq!(cache.gauges.cold_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_bytes(), live_d5);
    }

    // has_pixels detects pixel handles inside digest_entries and evicts them immediately on unmount.
    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let d_px = digest("d-pixels");
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d_px, || el().size(4.0, 4.0).pixels(&px)));
    cache = g.finish().0;
    cache.keep_since(since, 0.0);
    assert!(cache.has_pixels());

    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d5, || text("active-cached")));
    cache = g.finish().0;
    cache.keep_since(since, 0.0);
    assert!(!cache.has_pixels(), "pixel-bearing digest entry drops immediately on unmount");

    // clear() empties both maps and zeroes gauges.
    cache.clear();
    assert!(cache.is_empty());
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.gauges.live_bytes(), 0);
    assert_eq!(cache.gauges.cold_bytes(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_unused_age_expires_cold_digest_entries_and_reconciles_gauges() {
    use super::cold_age::COLD_MAX_AGE_SECS;

    let mut cache = MemoCache::default();
    let d_cold = digest("age-cold");
    let d_live = digest("age-live");

    // Build d_cold at t = 10.0.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d_cold, || text("cold-digest")));
    cache = g.finish().0;
    cache.keep_since(since, 10.0);

    // Unmount d_cold and mount d_live at t = 10.0 -> d_cold is stamped at 10.0.
    let since = cache.next_pass();
    let g = enter_cache(cache);
    drop(cached(d_live, || text("live-digest")));
    cache = g.finish().0;
    cache.keep_since(since, 10.0);
    let live_bytes = cache.gauges.live_bytes();
    assert_eq!(cache.digest_entries.len(), 2);

    // Just below COLD_MAX_AGE_SECS (10.0 + 14.999): cold digest entry stays warm.
    cache.trim_unused(10.0 + COLD_MAX_AGE_SECS - 0.001);
    assert_eq!(cache.digest_entries.len(), 2, "cold digest < 15 s stays cached");

    // At COLD_MAX_AGE_SECS (10.0 + 15.0): cold digest expires, live digest stays, gauges match.
    cache.trim_unused(10.0 + COLD_MAX_AGE_SECS);
    assert_eq!(cache.digest_entries.len(), 1, "cold digest >= 15 s expires on trim_unused");
    assert_eq!(cache.live_len(), 1);
    assert_eq!(cache.gauges.cold_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.gauges.live_bytes(), live_bytes);
    }
}

#[cfg(debug_assertions)]
#[test]
fn memo_enclosing_cached_verifies_under_strict_and_warn_modes_without_polluting_digests() {
    struct State {
        rev: u64,
        label: &'static str,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let _ = s.tick;
        let label = s.label;
        col().children([
            cached(digest("top-pure"), || text("top-stable").key("c-top")),
            memo("outer-wrap", s.rev, || {
                cached(digest("nested-pure"), || text(label).key("c-nested"))
            }),
        ])
    }

    // Clean hit under STRICT passes with 0 warnings and keeps digest_entries / counts exact.
    let mut rt = Runtime::new(
        State { rev: 1, label: "stable", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt.frame(0.0);
    let (hits0, misses0) = rt.core().commit.memo_counts();
    let len0 = rt.core().commit.memo_len();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    let (hits1, misses1) = rt.core().commit.memo_counts();
    assert!(rt.stale_memo_reuses().is_empty());
    assert_eq!(hits1, hits0 + 2, "top-level cached + outer memo hit");
    assert_eq!(misses1, misses0, "verification probe must not record misses");
    assert_eq!(rt.core().commit.memo_len(), len0, "verification probe must not add entries");

    // Stale label inside cached() under reused outer memo triggers WARN without cache corruption.
    let mut warn_rt = Runtime::new(
        State { rev: 2, label: "old-val", tick: 0 },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    warn_rt.verify_memos(MemoVerifyMode::WARN);
    warn_rt.frame(0.0);
    warn_rt.update(|s, _| {
        s.label = "new-val";
        s.tick += 1;
    });
    warn_rt.frame(1.0 / 60.0);
    let warnings = warn_rt.stale_memo_reuses();
    assert_eq!(warnings.len(), 1, "expected 1 stale warning: {warnings:?}");
    assert!(
        warnings[0].contains("\"outer-wrap\"")
            && warnings[0].contains("old-val")
            && warnings[0].contains("new-val"),
        "unexpected warning: {}",
        warnings[0],
    );

    // Same drift panics immediately under STRICT mode.
    rt.update(|s, _| {
        s.label = "drifted";
        s.tick += 1;
    });
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.frame(1.0 / 60.0);
    }));
    assert!(panicked.is_err(), "STRICT mode must panic on stale memo enclosing cached()");
}

#[test]
fn named_memo_inside_virtual_rows_isolates_rows_and_tabs_without_exposing_prefix() {
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::Off);
    let tab_a_r0 = virtual_row_tag("tab-a/rows", "r0");
    let tab_a_r1 = virtual_row_tag("tab-a/rows", "r1");
    let tab_b_r0 = virtual_row_tag("tab-b/rows", "r0");
    let builds = Cell::new(0usize);

    let run = |cache: MemoCache| -> (MemoCache, Vec<Option<String>>) {
        let since = cache.next_pass();
        let g = enter_cache(cache);
        let mut keys = Vec::new();
        for (tag, label) in [(tab_a_r0, "A0"), (tab_a_r1, "A1"), (tab_b_r0, "B0")] {
            let built = in_virtual_row(tag, || {
                memo("card", 1u32, || {
                    builds.set(builds.get() + 1);
                    col().child(memo("inner", 2u32, || text(label)))
                })
            });
            keys.push(built.key.as_deref().map(str::to_owned));
        }
        // Combined retained_region + virtual_row also stays isolated.
        let r1 = in_retained_region(1, || {
            in_virtual_row(tab_a_r0, || {
                memo("card", 1u32, || {
                    builds.set(builds.get() + 1);
                    text("R1")
                })
            })
        });
        let r2 = in_retained_region(2, || {
            in_virtual_row(tab_a_r0, || {
                memo("card", 1u32, || {
                    builds.set(builds.get() + 1);
                    text("R2")
                })
            })
        });
        keys.push(r1.key.as_deref().map(str::to_owned));
        keys.push(r2.key.as_deref().map(str::to_owned));
        let mut next = g.finish().0;
        next.keep_since(since, 0.0);
        (next, keys)
    };

    let (next, keys1) = run(cache);
    cache = next;
    assert_eq!(builds.get(), 5, "all 5 virtual-row/retained scoped named memos must build independently");
    assert_eq!(cache.entries.len(), 8, "3 outer + 3 inner + 2 retained-virtual entries");
    assert!(
        keys1.iter().all(|k| k.as_deref() == Some("card")),
        "element keys stay unprefixed: {keys1:?}",
    );
    let mut public_ids: Vec<&str> = cache
        .entries
        .values()
        .filter_map(|e| e.built.identity.as_ref().map(|(id, _)| id.as_ref()))
        .collect();
    public_ids.sort_unstable();
    assert!(
        public_ids.iter().all(|id| !id.contains('\0')),
        "public memo identities must strip internal \\0v/\\0r segments: {public_ids:?}",
    );
    assert_eq!(public_ids.iter().filter(|&&id| id == "card").count(), 5);
    assert_eq!(public_ids.iter().filter(|&&id| id == "card/inner").count(), 3);

    // Repeat pass hits every single entry with zero rebuilds and still returns unprefixed keys.
    let (next, keys2) = run(cache);
    cache = next;
    assert_eq!(builds.get(), 5, "repeat pass must reuse every virtual-row named memo");
    assert_eq!(keys2, keys1);

    // `evict_prefix("card")` still matches and clears every `\0v.../card` entry.
    cache.evict_prefix("card");
    assert!(cache.entries.is_empty(), "evict_prefix must evict virtual-row prefixed memos");
}
