use super::*;

#[test]
fn what_the_last_two_commits_used_outlives_the_budget() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();
    let mut b = Budget::new(100);
    for k in ["a", "b", "c"] {
        b.insert(k, (), 60);
    }
    assert_eq!(b.map.len(), 3, "all three are on screen");
    commit();
    assert!(b.get("c").is_some());
    commit();
    b.insert("d", (), 60);
    // a and b are two commits old; c was used last commit.
    let mut left: Vec<_> = b.map.keys().copied().collect();
    left.sort();
    assert_eq!(left, ["c", "d"]);
    assert_eq!(b.bytes, 120);
    commit();
    commit();
    b.insert("e", (), 10);
    let mut left: Vec<_> = b.map.keys().copied().collect();
    left.sort();
    assert_eq!(left, ["d", "e"], "the least recently used go until under three quarters");
    assert_eq!(b.bytes, 70);
}

#[test]
fn stale_entries_evict_by_commit_age_while_active_entries_stay_warm() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();
    let mut b = Budget::new(1024);
    // Below half budget (512 B): stale entries stay warm without sweeping.
    assert!(!b.insert("stale", (), 300));
    assert!(!b.insert("active", (), 200));
    for step in 0..(STALE_COMMITS + SWEEP_INTERVAL) {
        commit();
        if step == STALE_COMMITS / 2 {
            assert!(b.get("active").is_some(), "active entry touched mid-window stays warm");
        }
    }
    assert!(!b.insert("bump", (), 100));
    assert!(b.peek("stale").is_some(), "below half budget, stale entry is not swept");
    assert_eq!(b.bytes(), 600);

    // Once above half budget (600 > 512), the next insert sweeps entries older than STALE_COMMITS.
    assert!(b.insert("fresh", (), 40));
    assert!(b.peek("stale").is_none(), "entry older than STALE_COMMITS is reclaimed above half budget");
    assert!(b.peek("active").is_some(), "recently touched entry stays cached");
    assert!(b.peek("bump").is_some());
    assert!(b.peek("fresh").is_some());
    assert_eq!(b.bytes(), 340);
}

#[test]
fn budget_with_gauge_tracks_insert_remove_rest_and_drop() {
    static TEST_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget");
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);
    let check_global = |expected: i64| {
        if procwatch::gauges_enabled() {
            assert_eq!(TEST_G.get(), expected);
        }
    };
    {
        let mut b = Budget::with_gauge(512, &TEST_G);
        assert_eq!(b.gauge_bytes(), 0);
        b.insert("a", (), 120);
        b.insert("b", (), 80);
        assert!(b.table_bytes() > 0, "populated map must report bucket table capacity");
        let expected = 200 + b.table_bytes();
        assert_eq!(b.gauge_bytes(), expected);
        check_global(expected as i64);
        assert!(b.remove("a"));
        let expected = 80 + b.table_bytes();
        assert_eq!(b.gauge_bytes(), expected);
        check_global(expected as i64);
        rt.invalidate();
        rt.frame(0.01);
        b.rest();
        assert_eq!(b.table_bytes(), 0, "empty rest() must release bucket table capacity");
        assert_eq!(b.gauge_bytes(), 0);
        check_global(0);
        b.insert("c", (), 50);
        let expected = 50 + b.table_bytes();
        assert_eq!(b.gauge_bytes(), expected);
        check_global(expected as i64);
    }
    check_global(0);
}

#[test]
fn same_commit_overflow_skips_repeated_fruitless_evict_scans() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();

    let mut b = Budget::new(1024);
    // Insert 500 entries (50 KiB >> 1 KiB limit) in the same commit.
    for i in 0..500u32 {
        b.insert(i, (), 100);
    }
    assert_eq!(b.map.len(), 500, "entries used in the current commit stay live");
    assert_eq!(b.evict_scans, 1, "fruitless same-commit evict scan must run at most once");

    // Advance two commits so those 500 entries become evictable; next insert evicts cleanly.
    commit();
    commit();
    assert!(b.insert(999, (), 100));
    assert_eq!(b.evict_scans, 2, "eviction resumes on a later commit");
    assert!(b.bytes() <= 1024, "stale entries evicted under budget: {}", b.bytes());
}

#[test]
fn budget_shrinks_sparse_capacity_with_hysteresis_on_evict_remove_trim_and_rest() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();

    // 1. Budget eviction shrinks map capacity after dropping cold entries.
    let mut b = Budget::new(32 * 1024);
    for i in 0..256u32 {
        b.insert(i, (), 100);
    }
    let peak_cap = b.capacity();
    assert!(peak_cap >= 256);
    commit();
    commit();
    assert!(b.insert(999, (), 28 * 1024));
    assert_eq!(b.map.len(), 1);
    assert!(b.capacity() < peak_cap, "evict must shrink sparse map (peak={peak_cap}, now={})", b.capacity());

    // 2. remove() respects 4x hysteresis and releases empty map capacity to 0.
    let mut b2 = Budget::new(64 * 1024);
    for i in 0..128u32 {
        b2.insert(i, (), 16);
    }
    let cap_before = b2.capacity();
    for i in 0..10u32 {
        assert!(b2.remove(&i));
    }
    assert!(
        (cap_before.saturating_sub(10)..=cap_before).contains(&b2.capacity()),
        "small removals stay inside hysteresis band (before={cap_before}, after={})",
        b2.capacity(),
    );
    for i in 10..128u32 {
        assert!(b2.remove(&i));
    }
    assert!(
        b2.capacity() <= 16,
        "emptying a large map shrinks to <= 16 floor (got {})",
        b2.capacity()
    );
    b2.rest();
    assert_eq!(b2.capacity(), 0, "rest() releases empty map capacity to 0");

    // 3. trim_unused() sweeps entries older than STALE_COMMITS even below half budget and shrinks slack.
    let mut b3 = Budget::new(64 * 1024);
    for i in 0..128u32 {
        b3.insert(i, (), 64);
    }
    let cap_b3 = b3.capacity();
    for _ in 0..=STALE_COMMITS {
        commit();
    }
    b3.insert(999, (), 64);
    b3.trim_unused();
    assert_eq!(b3.map.len(), 1, "stale entries evicted on trim_unused");
    assert!(b3.peek(&999).is_some(), "fresh entry kept warm on trim_unused");
    assert!(b3.capacity() < cap_b3, "trim_unused shrinks sparse map (before={cap_b3}, after={})", b3.capacity());

    // 4. rest() releases empty map capacity to 0.
    commit();
    b3.rest();
    assert!(b3.map.is_empty());
    assert_eq!(b3.capacity(), 0, "rest() must shrink empty budget map to 0");
}

#[test]
fn shared_budget_trim_unused_preserves_sibling_live_commit_after_hit_overwrite() {
    std::thread::spawn(|| {
        let mut rt_a = rune::Runtime::new(
            (),
            |_: &(), _: &mut rune::Cx<()>| rune::el(),
            (10.0, 10.0),
            rune::Env::default(),
        );
        let mut rt_b = rune::Runtime::new(
            (),
            |_: &(), _: &mut rune::Cx<()>| rune::el(),
            (10.0, 10.0),
            rune::Env::default(),
        );
        let mut b = Budget::new(64 * 1024);

        // Seed a stale entry on an earlier commit that neither window keeps live.
        rt_a.invalidate();
        rt_a.frame(0.01);
        b.insert(2u32, (), 64);

        // Window A displays shared entry 1 on its live commit.
        rt_a.invalidate();
        rt_a.frame(0.01);
        b.insert(1u32, (), 64);

        // Window B hits entry 1 (overwriting `slot.commit` with B's commit), then hits it
        // again on a second commit before advancing past STALE_COMMITS without touching it.
        rt_b.invalidate();
        rt_b.frame(0.01);
        assert!(b.get(&1u32).is_some());
        rt_b.invalidate();
        rt_b.frame(0.01);
        assert!(b.get(&1u32).is_some());

        for _ in 0..=STALE_COMMITS {
            rt_b.invalidate();
            rt_b.frame(0.01);
        }

        b.trim_unused();
        assert!(
            b.peek(&1u32).is_some(),
            "shared entry still displayed by Window A must survive Window B's stale sweep"
        );
        assert!(b.peek(&2u32).is_none(), "abandoned entry must be evicted by trim_unused");

        // Once Window A moves to a new commit without touching entry 1, trim_unused reclaims it.
        rt_a.invalidate();
        rt_a.frame(0.01);
        b.trim_unused();
        assert!(
            b.peek(&1u32).is_none(),
            "entry must evict once Window A's old commit is no longer live"
        );
    })
    .join()
    .unwrap();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wall_clock_trim_unused_evicts_abandoned_at_zero_commit_delta_and_protects_live_siblings() {
    std::thread::spawn(|| {
        let mut rt_a = rune::Runtime::new(
            (),
            |_: &(), _: &mut rune::Cx<()>| rune::el(),
            (10.0, 10.0),
            rune::Env::default(),
        );
        let mut rt_b = rune::Runtime::new(
            (),
            |_: &(), _: &mut rune::Cx<()>| rune::el(),
            (10.0, 10.0),
            rune::Env::default(),
        );
        let mut shared = Budget::new(64 * 1024);

        let before_insert = rune::time::now();
        // Commit 1 on A: insert an entry that A will abandon.
        rt_a.invalidate();
        rt_a.frame(0.01);
        shared.insert("abandoned", (), 128);

        // Commit on B: B displays a static shared entry.
        rt_b.invalidate();
        rt_b.frame(0.01);
        shared.insert("sibling_live", (), 128);

        // Commit 2 on A: A touches its active entry and hits B's entry (populating prev_live).
        rt_a.invalidate();
        rt_a.frame(0.01);
        shared.insert("current", (), 128);
        assert!(shared.get("sibling_live").is_some());

        // Commit 3 on A: A stops touching "sibling_live" and enters a long loop-only animation
        // (zero further commits).
        rt_a.invalidate();
        rt_a.frame(0.01);
        shared.insert("active_now", (), 128);
        let after_insert = rune::time::now();

        // Before 15 s: abandoned entries stay warm.
        shared.trim_unused_at_wall(before_insert + Duration::from_secs(14));
        assert!(shared.peek("abandoned").is_some());
        assert!(shared.peek("current").is_some());
        assert!(shared.peek("sibling_live").is_some());
        assert!(shared.peek("active_now").is_some());

        // At >= 15 s with zero additional commits: abandoned entries evict, while current
        // commit ("active_now") and sibling's live commit ("sibling_live" via prev_live) stay.
        shared.trim_unused_at_wall(after_insert + STALE_WALL_AGE);
        assert!(shared.peek("abandoned").is_none(), "abandoned entry must evict at 15 s wall age");
        assert!(shared.peek("current").is_none(), "superseded non-live entry must evict at 15 s");
        assert!(shared.peek("active_now").is_some(), "current commit entry must never evict");
        assert!(
            shared.peek("sibling_live").is_some(),
            "sibling window live commit must survive wall-clock trim_unused"
        );

        // Once B moves to a new commit without touching "sibling_live", wall-clock trim reclaims it.
        rt_b.invalidate();
        rt_b.frame(0.01);
        shared.trim_unused_at_wall(after_insert + STALE_WALL_AGE + Duration::from_secs(5));
        assert!(shared.peek("sibling_live").is_none(), "entry must evict once sibling's commit is no longer live");

        // Per-runtime budget: previous-commit entry evicts at >= 15 s with zero further commits
        // while current-commit entry survives.
        static PER_RT_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget.per_rt");
        let mut per_rt = Budget::per_runtime_with_gauge(64 * 1024, &PER_RT_G);
        rt_a.invalidate();
        rt_a.frame(0.01);
        per_rt.insert("old_tab", (), 256);
        rt_a.invalidate();
        rt_a.frame(0.01);
        per_rt.insert("live_tab", (), 256);
        let t1 = rune::time::now();
        per_rt.trim_unused_at_wall(t1 + STALE_WALL_AGE);
        assert!(per_rt.peek("old_tab").is_none(), "per-runtime abandoned entry must evict at 15 s");
        assert!(per_rt.peek("live_tab").is_some(), "per-runtime current entry must stay warm");
        assert_eq!(per_rt.gauge_bytes(), 256 + per_rt.table_bytes());

        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        assert_eq!(STALE_WALL_AGE, Duration::from_secs(60));
        #[cfg(any(target_os = "ios", target_os = "android"))]
        assert_eq!(STALE_WALL_AGE, Duration::from_secs(15));

        // Hit-refresh test: touching at t = 10 s keeps an entry alive past STALE_WALL_AGE + 5 s
        // after insert and evicts it at STALE_WALL_AGE + 11 s (>= STALE_WALL_AGE from refresh).
        let mut hit_b = Budget::new(64 * 1024);
        let t0 = rune::time::now();
        rt_a.invalidate();
        rt_a.frame(0.01);
        hit_b.insert_at_wall("refreshed", (), 128, t0);
        hit_b.insert_at_wall("untouched", (), 128, t0);
        rt_a.invalidate();
        rt_a.frame(0.01);
        assert!(hit_b.get_at_wall("refreshed", t0 + Duration::from_secs(10)).is_some());
        rt_a.invalidate();
        rt_a.frame(0.01);
        hit_b.insert_at_wall("active", (), 128, t0 + Duration::from_secs(11));

        hit_b.trim_unused_at_wall(t0 + STALE_WALL_AGE + Duration::from_secs(5));
        assert!(hit_b.peek("untouched").is_none(), "untouched entry evicts past STALE_WALL_AGE");
        assert!(hit_b.peek("refreshed").is_some(), "entry refreshed at t = 10 s stays warm");
        assert!(hit_b.peek("active").is_some());

        hit_b.trim_unused_at_wall(t0 + STALE_WALL_AGE + Duration::from_secs(11));
        assert!(hit_b.peek("refreshed").is_none(), "refreshed entry evicts >= STALE_WALL_AGE from hit");
        assert!(hit_b.peek("active").is_some());
    })
    .join()
    .unwrap();
}

#[test]
fn get_skips_wall_clock_on_miss_and_reads_on_every_hit() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    commit();

    let mut b = Budget::new(1024);
    b.insert("a", 1u32, 64);
    b.insert("b", 2u32, 64);

    let mut wall_calls = 0usize;
    assert_eq!(
        b.get_inner("missing", || {
            wall_calls += 1;
            now_wall()
        }),
        None
    );
    assert_eq!(wall_calls, 0, "miss must not invoke wall clock");

    let used_before = b.map.get("a").unwrap().used;
    assert_eq!(
        b.get_inner("a", || {
            wall_calls += 1;
            now_wall()
        }),
        Some(&1)
    );
    assert_eq!(wall_calls, 1, "same-commit hit must refresh wall clock");
    assert!(b.map.get("a").unwrap().used > used_before, "same-commit hit must advance LRU clock");

    assert_eq!(
        b.get_inner("a", || {
            wall_calls += 1;
            now_wall()
        }),
        Some(&1)
    );
    assert_eq!(wall_calls, 2, "repeat same-commit hit must refresh wall clock");

    commit();
    assert_eq!(
        b.get_inner("a", || {
            wall_calls += 1;
            now_wall()
        }),
        Some(&1)
    );
    assert_eq!(wall_calls, 3, "cross-commit hit must refresh wall clock");
    assert_eq!(
        b.get_inner("missing", || {
            wall_calls += 1;
            now_wall()
        }),
        None
    );
    assert_eq!(wall_calls, 3, "miss after commit advance must not invoke wall clock");
    assert_eq!(b.get("missing"), None);
    assert_eq!(b.get("b"), Some(&2));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn get_at_wall_refreshes_same_commit_hit_and_prevents_premature_eviction() {
    std::thread::spawn(|| {
        let mut rt = rune::Runtime::new(
            (),
            |_: &(), _: &mut rune::Cx<()>| rune::el(),
            (10.0, 10.0),
            rune::Env::default(),
        );
        rt.invalidate();
        rt.frame(0.01);

        let t0 = rune::time::now();
        // Equivalent to insert@0s -> same-commit hit@55s -> sweep@61s on desktop (60s TTL).
        let hit_wall = t0 + STALE_WALL_AGE - Duration::from_secs(5);
        let sweep_wall = t0 + STALE_WALL_AGE + Duration::from_secs(1);

        let mut b = Budget::new(1024);
        b.insert_at_wall("hit", 1u32, 64, t0);
        b.insert_at_wall("untouched", 2u32, 64, t0);
        assert_eq!(b.get_at_wall("missing", hit_wall), None);
        assert_eq!(b.get_at_wall("hit", hit_wall), Some(&1));
        assert_eq!(b.map.get("hit").unwrap().touched_at.0, hit_wall);

        // Advance commit so the insert commit is no longer live, then sweep past t0 + STALE_WALL_AGE.
        rt.invalidate();
        rt.frame(0.01);
        b.trim_unused_at_wall(sweep_wall);
        assert!(b.peek("untouched").is_none(), "untouched entry evicts past STALE_WALL_AGE from insert");
        assert!(b.peek("hit").is_some(), "same-commit hit 6 s earlier must not evict prematurely");

        b.trim_unused_at_wall(hit_wall + STALE_WALL_AGE);
        assert!(b.peek("hit").is_none(), "hit entry evicts once STALE_WALL_AGE passes since its hit");
    })
    .join()
    .unwrap();
}

#[test]
fn rest_evict_oversized_and_rest_clear_drop_live_entries_and_shrink_idempotently() {
    std::thread::spawn(|| {
        static OVERSIZED_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget.rest_oversized");
        static CLEAR_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget.rest_clear");
        let mut rt =
            rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);

        let limit = 3 << 20;
        let small = 512usize;
        let oversized = 4 << 20;
        let mut b = Budget::with_gauge(limit, &OVERSIZED_G);
        b.insert("small", (), small);
        b.insert("exact", (), limit);
        b.insert("oversized", (), oversized);
        assert_eq!(b.map.len(), 3, "active commit retains oversized entries alongside small ones");

        // Plain `rest()` keeps all live entries regardless of single-entry weight.
        b.rest();
        assert_eq!(b.map.len(), 3);

        // `rest_evict_oversized()` drops entries strictly above `limit` and keeps small/exact live entries.
        b.rest_evict_oversized();
        assert!(b.peek("oversized").is_none(), "entry > limit must evict at idle rest");
        assert!(b.peek("small").is_some(), "entry < limit must stay warm at idle rest");
        assert!(b.peek("exact").is_some(), "entry == limit must stay warm at idle rest");
        assert_eq!(b.bytes(), small + limit);
        assert_eq!(b.gauge_bytes(), small + limit + b.table_bytes());
        if procwatch::gauges_enabled() {
            assert_eq!(OVERSIZED_G.get(), b.gauge_bytes() as i64);
        }

        // Per-runtime variant drops oversized current-commit entries while keeping small ones.
        let mut pr = Budget::per_runtime_with_gauge(limit, &CLEAR_G);
        pr.insert("small", (), small);
        pr.insert("huge", (), oversized);
        pr.rest_evict_oversized();
        assert!(pr.peek("small").is_some());
        assert!(pr.peek("huge").is_none());
        pr.rest_clear();
        assert_eq!((pr.bytes(), pr.capacity(), pr.gauge_bytes()), (0, 0, 0));

        // `rest_clear()` drops even small live current-commit entries, zeroes table capacity, and is idempotent.
        let mut c = Budget::with_gauge(1024, &CLEAR_G);
        c.insert("live", (), 64);
        assert!(c.capacity() > 0 && c.gauge_bytes() > 0);
        c.rest_clear();
        assert_eq!((c.bytes(), c.capacity(), c.gauge_bytes()), (0, 0, 0));
        if procwatch::gauges_enabled() {
            assert_eq!(CLEAR_G.get(), 0);
        }
        let allocs_before = procwatch::alloc::thread_allocations();
        c.rest_clear();
        assert_eq!(procwatch::alloc::thread_allocations(), allocs_before);
        assert_eq!((c.bytes(), c.capacity(), c.gauge_bytes()), (0, 0, 0));
    })
    .join()
    .unwrap();
}
