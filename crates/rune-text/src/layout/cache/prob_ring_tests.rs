//! Unit tests for the 4-bucket [`super::ProbRing`] fast path across `evict_shared_slru`,
//! `touch_kept_layouts`, `end_commit`, `clear()`, `rest()`, and fail-closed overflow recovery.

use std::rc::Rc;

use super::PROB_RING_BUCKET_CAP;
use super::super::evict::{
    PROB_MAX_AGE_COMMITS, PROB_STALE_BYTES, SlruScratch, evict_shared_slru, evict_to,
    take_stale_scans,
};
use super::super::maintenance::take_kept_touch_scans;
use super::super::{Cache, Entry, ShapeIndex};
use crate::{BrokenParagraph, ParagraphLayout, TextStyle, TextSystem};

fn make_entry(used: u32, shape: u64) -> Entry<Rc<BrokenParagraph>> {
    Entry::new(Rc::new(BrokenParagraph::default()), used, 1, shape)
}

#[test]
fn prob_ring_expires_single_hit_layouts_without_scanning_promoted_table() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    assert!(!layouts.prob_ring_is_allocated());
    assert_eq!(layouts.prob_ring_bytes(), 0);
    assert!(!layouts.prob_ring_overflow());

    // Seed 10,000 promoted entries at commit 0; `ProbRing` stays unallocated (`0 B` heap).
    let promoted_count = 10_000u64;
    for i in 1..=promoted_count {
        layouts.insert(i, make_entry(0, i).with_promoted(true));
        shapes.insert(i, i);
    }
    assert!(!layouts.prob_ring_is_allocated());
    assert_eq!(layouts.prob_ring_bytes(), 0);

    let budget = layouts.heap_bytes() + (8 << 20);
    let mut next_key = promoted_count + 1;
    let mut by_gen: Vec<(u32, Vec<u64>)> = Vec::new();

    take_stale_scans();
    for g in 2..12u32 {
        // Insert 10..=50 single-hit probationary layouts per commit (<= 198 KiB across 3 gens,
        // staying strictly under `PROB_STALE_BYTES` on every desktop and mobile/web target).
        let count = 10 + (g % 41) as u64;
        let mut inserted = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let key = next_key;
            next_key += 1;
            layouts.insert(key, make_entry(g, key));
            shapes.insert(key, key);
            inserted.push(key);
        }
        assert!(layouts.prob_ring_is_allocated());
        if procwatch::gauges_enabled() {
            assert_eq!(layouts.prob_ring_gauge_bytes(), layouts.prob_ring_bytes());
        }
        by_gen.push((g, inserted));

        evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, g, budget, None, true, &mut SlruScratch::default());
        assert_eq!(
            take_stale_scans(),
            0,
            "commit {g}: ProbRing must age out probationary layouts with zero scan_stale calls",
        );

        let expected_prob_bytes: u64 = layouts
            .values()
            .filter(|e| !e.is_promoted())
            .map(|e| u64::from(e.cost))
            .sum();
        assert_eq!(layouts.prob_bytes(), expected_prob_bytes);

        for (commit_gen, keys) in &by_gen {
            let expired = g.wrapping_sub(*commit_gen) > PROB_MAX_AGE_COMMITS;
            for &key in keys {
                assert_eq!(
                    layouts.contains_key(&key),
                    !expired,
                    "commit {g}: key {key} from gen {commit_gen} expired={expired}",
                );
                if expired {
                    assert!(!shapes.contains_key(&key));
                }
            }
        }
    }

    // Drain remaining age-0 and age-1 buckets over 2 quiet commits with zero full scans.
    for g in 12..=13u32 {
        evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, g, budget, None, true, &mut SlruScratch::default());
        assert_eq!(take_stale_scans(), 0);
    }
    assert_eq!(layouts.len(), promoted_count as usize);
    assert!(!layouts.has_probationary());
    assert_eq!(layouts.prob_bytes(), 0);
    assert!(!layouts.prob_ring_overflow());
    assert!(layouts.ghost_len() > 0);
}

#[test]
fn prob_ring_skips_promoted_and_removed_entries_lazily() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    let mut rcs = Vec::new();
    for k in 1..=10u64 {
        let rc = Rc::new(BrokenParagraph::default());
        rcs.push(Rc::clone(&rc));
        layouts.insert(k, Entry::new(rc, 0, 1, 100 + k));
        shapes.insert(100 + k, k);
    }
    // Promote 2 entries via `promote_if_same` at commit 0 (keeping `used == 0`), then drop clones.
    layouts.promote_if_same(6, &rcs[5]);
    layouts.promote_if_same(7, &rcs[6]);
    drop(rcs);

    // Promote 5 entries via `get_hit_rc` and remove 1 entry at commit 1; leave keys 9 and 10 raw.
    for k in 1..=5u64 {
        let _ = layouts.get_hit_rc(k, 1).expect("hit");
    }
    assert!(layouts.remove(&8).is_some());

    let budget = layouts.heap_bytes() + (1 << 20);
    take_stale_scans();
    let mut scratch = SlruScratch::default();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 1, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0);
    assert_eq!(layouts.len(), 9);

    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 2, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0);
    for k in 1..=7u64 {
        assert!(layouts.contains_key(&k), "promoted key {k} must survive");
        assert!(layouts.get(&k).unwrap().is_promoted());
    }
    for k in 8..=10u64 {
        assert!(!layouts.contains_key(&k), "removed/unpromoted key {k} must be absent");
    }
    assert!(!layouts.has_probationary());
    assert_eq!(layouts.prob_bytes(), 0);
    assert!(!layouts.prob_ring_overflow());
}

#[test]
fn prob_ring_preserves_pinned_survivor_and_latches_overflow_until_recovered() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    let pinned = Rc::new(BrokenParagraph::default());
    layouts.insert(1, Entry::new(Rc::clone(&pinned), 0, 1, 101));
    layouts.insert(2, make_entry(0, 102));
    shapes.insert(101, 1);
    shapes.insert(102, 2);
    let budget = layouts.heap_bytes() + (1 << 20);

    // Commit 2: `ProbRing` evicts unpinned key 2, preserves pinned key 1, latches overflow, and
    // parks the cleared `Box<ProbRing>` for reuse on the next rebuild (still honestly leased).
    let mut scratch = SlruScratch::default();
    let ring_ptr = layouts.prob_ring_ptr();
    assert_ne!(ring_ptr, 0);
    take_stale_scans();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 2, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0);
    assert!(layouts.contains_key(&1));
    assert!(!layouts.contains_key(&2));
    assert!(layouts.prob_ring_overflow());
    assert!(layouts.prob_ring_is_allocated());
    assert_eq!(layouts.prob_ring_ptr(), ring_ptr);
    assert!(layouts.prob_ring_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(layouts.prob_ring_gauge_bytes(), layouts.prob_ring_bytes());
    }
    assert!(layouts.has_probationary());
    assert_eq!(layouts.oldest_prob_gen(), 0);
    assert_eq!(layouts.prob_bytes(), u64::from(layouts.get(&1).unwrap().cost));

    // Commit 3: overflow falls back to `scan_stale` and keeps the still-pinned entry alive.
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 3, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 1);
    assert!(layouts.contains_key(&1));
    assert!(layouts.prob_ring_overflow());
    assert_eq!(layouts.prob_ring_ptr(), ring_ptr);

    // Dropping the external `Rc` lets commit 4 evict key 1, clear overflow, and free the ring.
    drop(pinned);
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 4, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 1);
    assert_eq!(layouts.len(), 0);
    assert!(!layouts.has_probationary());
    assert_eq!(layouts.prob_bytes(), 0);
    assert!(!layouts.prob_ring_overflow());
    assert!(!layouts.prob_ring_is_allocated());
    assert_eq!(layouts.prob_ring_bytes(), 0);
}

#[test]
fn prob_ring_clears_on_clear_and_rest_without_leaking_surviving_entries() {
    let mut cache: Cache<Rc<BrokenParagraph>> = Cache::default();
    cache.insert(1, make_entry(0, 1));
    assert!(cache.prob_ring_is_allocated());
    assert!(cache.prob_ring_bytes() > 0);
    cache.insert(2, make_entry(4, 2)); // Collide slot 0 to latch overflow.
    assert!(cache.prob_ring_overflow());

    cache.clear();
    assert!(!cache.prob_ring_is_allocated());
    assert_eq!(cache.prob_ring_bytes(), 0);
    assert!(!cache.prob_ring_overflow());
    assert!(!cache.has_probationary());
    assert_eq!(cache.prob_bytes(), 0);

    // `rest()` releases `ProbRing` heap storage and fail-closes when a probationary entry stays.
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let pinned = ts.layout_rich("Pinned across rest", &[], style, 1.0, Some(240.0));
    assert!(ts.layouts.prob_ring_is_allocated());
    ts.end_commit();
    ts.rest();
    assert!(!ts.layouts.prob_ring_is_allocated());
    assert_eq!(ts.layouts.prob_ring_bytes(), 0);
    assert!(ts.layouts.prob_ring_overflow());

    // Once released, the surviving entry still ages out cleanly via fallback scan and recovers.
    drop(pinned);
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 1) {
        ts.end_commit();
    }
    assert_eq!(ts.layouts.len(), 0);
    assert!(!ts.layouts.has_probationary());
    assert!(!ts.layouts.prob_ring_overflow());

    // `rest_held_only()` emptying the cache clears the ring without latching overflow.
    drop(ts.layout_rich("Unheld across rest", &[], style, 1.0, Some(240.0)));
    ts.end_commit();
    ts.rest_held_only();
    assert_eq!(ts.layouts.len(), 0);
    assert!(!ts.layouts.prob_ring_is_allocated());
    assert!(!ts.layouts.prob_ring_overflow());
}

#[test]
fn prob_ring_bucket_collision_and_cap_overflow_fall_back_and_recover() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    // 1. Live bucket collision (`0 & 3 == 4 & 3 == 0`) with tiny bytes (<= PROB_STALE_BYTES).
    layouts.insert(1, make_entry(0, 1));
    layouts.insert(2, make_entry(4, 2));
    shapes.insert(1, 1);
    shapes.insert(2, 2);
    assert!(layouts.prob_ring_overflow());
    assert!(!layouts.prob_ring_is_allocated());

    let budget = layouts.heap_bytes() + (1 << 20);
    take_stale_scans();
    let mut scratch = SlruScratch::default();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 4, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 1, "bucket collision must fall back to scan_stale");
    assert!(!layouts.contains_key(&1));
    assert!(layouts.contains_key(&2));
    assert!(
        !layouts.prob_ring_overflow(),
        "post-eviction scan must rebuild ProbRing for surviving age-0 entry",
    );

    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 6, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0, "recovered ProbRing must evict key 2 without scan_stale");
    assert_eq!(layouts.len(), 0);

    // 2. Per-commit `> 4_096` burst latches overflow on the 4,097th key and recovers on scan.
    // Clear first so shapes 1 and 2 evicted above do not ghost-promote on re-insertion.
    layouts.clear();
    shapes.clear();
    for i in 1..=(PROB_RING_BUCKET_CAP as u64) {
        layouts.insert(i, Entry::new(Rc::new(BrokenParagraph::default()), 0, 0, i));
    }
    assert!(!layouts.prob_ring_overflow());
    let extra = (PROB_RING_BUCKET_CAP as u64) + 1;
    layouts.insert(extra, Entry::new(Rc::new(BrokenParagraph::default()), 0, 0, extra));
    assert!(layouts.prob_ring_overflow());
    assert!(!layouts.prob_ring_is_allocated());

    let burst_budget = layouts.heap_bytes() + (8 << 20);
    take_stale_scans();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 2, burst_budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 1, "> 4,096 burst must fall back to scan_stale");
    assert_eq!(layouts.len(), 0);
    assert!(!layouts.has_probationary());
    assert!(!layouts.prob_ring_overflow());
}

#[test]
fn prob_ring_keeps_touch_kept_layouts_deferred_and_handles_paragraphs_and_demotion() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0 -> 1: establish `Fresh` deferred-touch state with one pinned layout.
    let kept_a = ts.layout_rich("Steady pinned layout A", &[], style, 1.0, Some(260.0));
    ts.end_commit();
    take_kept_touch_scans();
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 1);
    ts.end_commit();

    // Commit 2: add pinned `kept_b` and unpinned `transient`; deferral stays active.
    let kept_b = ts.layout_rich("Newly pinned layout B", &[], style, 1.0, Some(260.0));
    let kept_b_key = kept_b.cache_key.get();
    let transient = ts.layout_rich("Transient layout C", &[], style, 1.0, Some(260.0));
    let transient_key = transient.cache_key.get();
    drop(transient);
    take_stale_scans();
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 0);
    ts.end_commit();
    assert_eq!(take_kept_touch_scans(), 0);
    assert_eq!(take_stale_scans(), 0);

    // Commit 3: `ProbRing` sweep promotes pinned `kept_b` without a full table scan.
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 0);
    assert!(ts.layouts.get(&kept_b_key).unwrap().is_promoted());
    assert!(!ts.layouts.get(&transient_key).unwrap().is_promoted());
    ts.end_commit();
    assert_eq!(take_kept_touch_scans(), 0);
    assert_eq!(take_stale_scans(), 0);

    // Commit 4: releasing `kept_b` keeps it alive (promoted) while `transient` ages out cleanly.
    drop(kept_b);
    ts.touch_kept_layouts();
    ts.end_commit();
    assert_eq!(take_kept_touch_scans(), 0);
    assert_eq!(take_stale_scans(), 0);
    assert!(ts.layouts.contains_key(&kept_b_key));
    assert!(!ts.layouts.contains_key(&transient_key));
    drop(kept_a);

    // Paragraph layout expiry also runs on `ProbRing` with zero `scan_stale` calls.
    let doc = "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;";
    let mut spec = crate::TextInput::plain(doc, &[], style);
    spec.by_paragraph = true;
    spec.by_line = true;
    drop(ts.layout_text(&spec, false, 1.0, Some(400.0), crate::Alignment::Start, None));
    assert_eq!(ts.paragraphs.len(), 1);
    take_stale_scans();
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 1) {
        ts.end_commit();
    }
    assert_eq!(take_stale_scans(), 0);
    assert_eq!(ts.paragraphs.len(), 0);
    assert!(ts.paragraphs.ghost_len() > 0);

    // Latching overflow while deferred forces `end_commit()` to flush the pending kept touch.
    take_kept_touch_scans();
    ts.touch_kept_layouts();
    assert_eq!(take_kept_touch_scans(), 0);
    let cur_g = ts.generation;
    ts.layouts.insert(0xdead_0001, make_entry(cur_g, 0xdead_0001));
    ts.layouts.insert(0xdead_0002, make_entry(cur_g.wrapping_add(4), 0xdead_0002));
    assert!(ts.layouts.prob_ring_overflow());
    ts.end_commit();
    assert_eq!(
        take_kept_touch_scans(),
        1,
        "end_commit() must flush deferred kept touch when ProbRing is latched in overflow",
    );

    // Demoting a kept promoted entry in `evict_to` latches overflow so `evict_shared_slru` sees it.
    let mut cache: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();
    let unit = make_entry(1, 1).cost as usize;
    for k in 1..=6u64 {
        cache.insert(k, make_entry(k as u32, k).with_promoted(true));
        shapes.insert(k, k);
    }
    let tight = 5 * unit + cache.map_bytes();
    let mut scratch = SlruScratch::default();
    evict_to(&mut cache, 10, tight, &mut scratch);
    assert!(!cache.contains_key(&1));
    assert!(!cache.get(&2).expect("demoted key 2 kept").is_promoted());
    assert!(cache.prob_ring_overflow());

    take_stale_scans();
    evict_shared_slru(&mut cache, &mut paragraphs, &mut shapes, 10, tight + 10 * unit, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 1);
    assert!(!cache.contains_key(&2), "demoted over-age entry must evict on fallback scan");
    assert!(!cache.has_probationary());
    assert!(!cache.prob_ring_overflow());
}

#[test]
fn deferred_flush_does_not_promote_unpinned_probationary_entry_in_window() {
    let style = TextStyle::new(14.0, 400.0);
    let setup = || -> (TextSystem, Rc<BrokenParagraph>, u64, u64) {
        let mut ts = TextSystem::default();
        // Commit 0 -> 1: establish `Fresh { last_gen: 1 }` with one promoted layout.
        let kept = ts.layout_rich("Promoted window layout", &[], style, 1.0, Some(260.0));
        let kept_key = kept.cache_key.get();
        ts.end_commit();
        take_kept_touch_scans();
        ts.touch_kept_layouts();
        assert_eq!(take_kept_touch_scans(), 1);
        ts.end_commit();

        // Commit 2: insert an unpinned probationary entry inside the deferred window.
        let transient = ts.layout_rich("Unpinned window transient", &[], style, 1.0, Some(260.0));
        let transient_key = transient.cache_key.get();
        drop(transient);
        ts.touch_kept_layouts();
        ts.end_commit();

        // Commit 3: defer again so `pending_gen = 3` and `transient.used = 2` is in `[1, 3)`.
        ts.touch_kept_layouts();
        ts.end_commit();
        assert_eq!(take_kept_touch_scans(), 0);
        let entry = ts.layouts.get(&transient_key).expect("transient still age 1");
        assert!(!entry.is_promoted());
        assert_eq!(entry.used, 2);
        (ts, kept, kept_key, transient_key)
    };

    // 1. `rest()` flush preserves promoted `kept` (released after end_commit) and evicts `transient`.
    let (mut ts, kept, kept_key, transient_key) = setup();
    drop(kept);
    ts.rest();
    assert_eq!(take_kept_touch_scans(), 1);
    assert!(ts.layouts.contains_key(&kept_key), "promoted entry in window must survive rest()");
    assert!(
        !ts.layouts.contains_key(&transient_key),
        "unpinned probationary entry in [last_gen, pending_gen) must not be promoted across rest()",
    );

    // 2. `end_commit()` overflow flush leaves `transient` unpromoted so SLRU ages it out at gen 4.
    let (mut ts, kept, kept_key, transient_key) = setup();
    let cur_g = ts.generation;
    ts.layouts.insert(0xc011_0001, make_entry(cur_g, 0xc011_0001));
    ts.layouts.insert(0xc011_0002, make_entry(cur_g.wrapping_add(4), 0xc011_0002));
    assert!(ts.layouts.prob_ring_overflow());
    ts.end_commit();
    assert_eq!(take_kept_touch_scans(), 1);
    assert!(ts.layouts.contains_key(&kept_key));
    assert!(
        !ts.layouts.contains_key(&transient_key),
        "unpinned probationary entry in window must evict after overflow flush",
    );
    drop(kept);

    // 3. `end_commit()` budget flush (`prob_bytes > PROB_STALE_BYTES`) also leaves it unpromoted.
    let (mut ts, kept, kept_key, transient_key) = setup();
    let cur_g = ts.generation;
    ts.layouts.insert(
        0xb0d6_0001,
        make_entry(cur_g, 0xb0d6_0001).with_min_cost(PROB_STALE_BYTES + 1),
    );
    assert!(!ts.layouts.prob_ring_overflow());
    ts.end_commit();
    assert_eq!(take_kept_touch_scans(), 1);
    assert!(ts.layouts.contains_key(&kept_key));
    assert!(
        !ts.layouts.contains_key(&transient_key),
        "unpinned probationary entry in window must evict after budget flush",
    );
    drop(kept);
}

#[test]
fn evict_scratch_slru_scratch_and_prob_ring_reuse_and_drain_on_idle_rest() {
    use std::sync::Arc;

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let count = 160usize;
    let texts: Vec<String> = (0..count)
        .map(|i| {
            format!("P{i}: Stage one width resize sharing check across multiple wrapped lines.")
        })
        .collect();

    // Commit 0: break two widths in the same commit while `width_a` stays pinned so both are
    // probationary (`entry.used == g`), `width_a` owns Stage-1, and `held` shares the same
    // `Arc<ShapedParagraph>`. Dropping `width_a` and advancing past `PROB_MAX_AGE_COMMITS` forces
    // `end_commit()` -> `evict_shared_slru` -> `evict_with_ghost_dyn` to populate `shared_evicted`.
    let width_a: Vec<Rc<BrokenParagraph>> = texts
        .iter()
        .map(|t| ts.layout_rich(t, &[], style, 1.0, Some(180.0)))
        .collect();
    let mut held: Vec<Rc<BrokenParagraph>> = texts
        .iter()
        .map(|t| ts.layout_rich(t, &[], style, 1.0, Some(100.0)))
        .collect();
    assert!(Arc::ptr_eq(&width_a[0].shaped, &held[0].shaped));
    drop(width_a);
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 1) {
        ts.end_commit();
    }
    assert_eq!(ts.layouts.len(), count);
    assert!(ts.layouts.evict_scratch_bytes() > 0, "expected shared_evicted scratch to be populated");
    assert_eq!(ts.layouts.evict_scratch_len(), 0);
    for h in &held {
        assert_eq!(
            Arc::strong_count(&h.shaped),
            1,
            "evict_scratch must not retain Arc<ShapedParagraph> past end_commit()",
        );
    }

    // Run 20 alternating-width cycles, clearing `hints` so `spare_width` does not steal the prior
    // width in place and evicting with `budget = 0` so promoted re-breaks flow through both
    // `EvictScratch::shared_evicted` and `SlruScratch` every frame without steady-state growth.
    let widths = [100.0f32, 130.0, 160.0, 190.0];
    let mut peak_scratch_bytes = 0usize;
    let mut peak_slru_bytes = 0usize;
    for cycle in 0..20usize {
        let width = widths[cycle % widths.len()];
        ts.layouts.clear_hints();
        let next: Vec<Rc<BrokenParagraph>> = texts
            .iter()
            .map(|t| ts.layout_rich(t, &[], style, 1.0, Some(width)))
            .collect();
        held = next;
        let g = ts.generation;
        evict_shared_slru(
            &mut ts.layouts,
            &mut ts.paragraphs,
            &mut ts.shape_index,
            g,
            0,
            None,
            true,
            &mut ts.slru_scratch,
        );
        ts.end_commit();

        assert_eq!(ts.layouts.len(), count);
        assert_eq!(ts.layouts.evict_scratch_len(), 0);
        assert_eq!(ts.paragraphs.evict_scratch_len(), 0);
        assert_eq!(ts.slru_scratch.len(), 0);
        if procwatch::gauges_enabled() {
            assert_eq!(ts.layouts.evict_scratch_gauge_bytes(), ts.layouts.evict_scratch_bytes());
            assert_eq!(
                ts.paragraphs.evict_scratch_gauge_bytes(),
                ts.paragraphs.evict_scratch_bytes(),
            );
            assert_eq!(ts.slru_scratch.gauge_bytes(), ts.slru_scratch.heap_bytes());
            assert_eq!(ts.layouts.prob_ring_gauge_bytes(), ts.layouts.prob_ring_bytes());
        }
        if cycle == 2 {
            peak_scratch_bytes = ts.layouts.evict_scratch_bytes();
            peak_slru_bytes = ts.slru_scratch.heap_bytes();
        } else if cycle > 2 {
            assert_eq!(
                ts.layouts.evict_scratch_bytes(),
                peak_scratch_bytes,
                "cycle {cycle}: evict_scratch drifted past steady state",
            );
            assert_eq!(
                ts.slru_scratch.heap_bytes(),
                peak_slru_bytes,
                "cycle {cycle}: slru_scratch drifted past steady state",
            );
        }
    }
    assert!(peak_scratch_bytes > 0);
    assert!(peak_slru_bytes > 0);
    assert!(ts.layouts.evict_scratch_max_cap() >= count && ts.layouts.evict_scratch_max_cap() <= 512);
    assert!(ts.slru_scratch.max_cap() >= count && ts.slru_scratch.max_cap() <= 512);
    for h in &held {
        assert_eq!(
            Arc::strong_count(&h.shaped),
            1,
            "evict_scratch must not retain Arc<ShapedParagraph> past end_commit()",
        );
    }

    // Exercise `paragraphs.evict_scratch` and confirm zero `Rc<ParagraphLayout>` retention.
    let doc = "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;";
    let mut spec = crate::TextInput::plain(doc, &[], style);
    spec.by_paragraph = true;
    spec.by_line = true;
    let para_layout = ts.layout_text(&spec, false, 1.0, Some(300.0), crate::Alignment::Start, None);
    let para_weak = match &para_layout {
        crate::TextLayout::Paragraphs(pl) => Rc::downgrade(pl),
        _ => panic!("expected ParagraphLayout"),
    };
    drop(para_layout);
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 1) {
        ts.end_commit();
    }
    assert!(ts.paragraphs.evict_scratch_bytes() > 0);
    assert_eq!(ts.paragraphs.evict_scratch_len(), 0);
    assert_eq!(para_weak.strong_count(), 0, "evict_scratch must not retain Rc<ParagraphLayout>");

    // Exercise `SlruScratch` with > 64 entries so `ActiveSoft` and `IdleRest` bounds are tested on
    // every target regardless of desktop vs mobile `STALE_BYTES`.
    let mut synth: Cache<u32> = Cache::default();
    let unit = Entry::new(0u32, 0, 100, 0).cost as usize;
    for k in 0..200u64 {
        synth.insert(k, Entry::new(k as u32, 0, 100, k));
    }
    let synth_budget = 10 * unit + synth.map_bytes();
    evict_to(&mut synth, 2, synth_budget, &mut ts.slru_scratch);
    assert_eq!(ts.slru_scratch.len(), 0);
    assert!(ts.slru_scratch.max_cap() >= 200);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.slru_scratch.gauge_bytes(), ts.slru_scratch.heap_bytes());
    }

    // ActiveSoft shrinks retained scratch capacities to at most 64.
    ts.trim_unused();
    assert!(ts.layouts.evict_scratch_max_cap() <= 64);
    assert!(ts.paragraphs.evict_scratch_max_cap() <= 64);
    assert!(ts.slru_scratch.max_cap() <= 64);

    // IdleRest drains all scratch buffers and `ProbRing` to 0 B.
    ts.rest();
    assert_eq!(ts.layouts.evict_scratch_bytes(), 0);
    assert_eq!(ts.paragraphs.evict_scratch_bytes(), 0);
    assert_eq!(ts.slru_scratch.heap_bytes(), 0);
    assert!(!ts.layouts.prob_ring_is_allocated());
    assert_eq!(ts.layouts.prob_ring_bytes(), 0);
    assert!(!ts.paragraphs.prob_ring_is_allocated());
    assert_eq!(ts.paragraphs.prob_ring_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.layouts.evict_scratch_gauge_bytes(), 0);
        assert_eq!(ts.paragraphs.evict_scratch_gauge_bytes(), 0);
        assert_eq!(ts.slru_scratch.gauge_bytes(), 0);
        assert_eq!(ts.layouts.prob_ring_gauge_bytes(), 0);
    }
    drop(held);

    // ColdTrim also drains `SlruScratch` and a parked `ProbRing` to 0 B.
    ts.layouts.clear();
    ts.shape_index.clear();
    let pinned_cold = ts.layout_rich("Pinned cold trim ring", &[], style, 1.0, Some(240.0));
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 1) {
        ts.end_commit();
    }
    assert!(ts.layouts.prob_ring_overflow() && ts.layouts.prob_ring_is_allocated());
    ts.trim_after_view_close();
    assert!(!ts.layouts.prob_ring_is_allocated());
    assert_eq!(ts.layouts.prob_ring_bytes(), 0);
    assert_eq!(ts.slru_scratch.heap_bytes(), 0);
    drop(pinned_cold);

    // Verify `PROB_RING_RETAIN_CAP = 512` retains a 201-entry bucket without shrinking and parks /
    // reuses the same `Box<ProbRing>` allocation across `pinned_survived` -> `ProbTracker` rebuild.
    // Use `text_len = 0` so 201 synthetic entries stay strictly under `PROB_STALE_BYTES` on all
    // targets and exercise the `ProbRing` fast path directly.
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();
    let mut scratch = SlruScratch::default();
    let pinned = Rc::new(BrokenParagraph::default());
    layouts.insert(1, Entry::new(Rc::clone(&pinned), 0, 0, 1));
    shapes.insert(1, 1);
    for k in 2..=201u64 {
        layouts.insert(k, Entry::new(Rc::new(BrokenParagraph::default()), 0, 0, k));
        shapes.insert(k, k);
    }
    let orig_ptr = layouts.prob_ring_ptr();
    assert_ne!(orig_ptr, 0);
    let budget = layouts.heap_bytes() + (8 << 20);
    take_stale_scans();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 2, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0);
    assert!(layouts.prob_ring_overflow());
    assert_eq!(layouts.prob_ring_ptr(), orig_ptr, "pinned survivor must park Box<ProbRing> for reuse");
    assert!(
        layouts.prob_ring_bytes() >= 201 * std::mem::size_of::<u64>(),
        "201-entry bucket must not shrink below PROB_RING_RETAIN_CAP (512)",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(layouts.prob_ring_gauge_bytes(), layouts.prob_ring_bytes());
    }
    drop(pinned);
    layouts.insert(10_000, make_entry(3, 10_000));
    shapes.insert(10_000, 10_000);
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 3, budget, None, true, &mut scratch);
    assert!(!layouts.prob_ring_overflow());
    assert_eq!(layouts.prob_ring_ptr(), orig_ptr, "ProbTracker rebuild must reuse parked Box<ProbRing>");
    layouts.clear();
    assert!(!layouts.prob_ring_is_allocated());
    assert_eq!(layouts.prob_ring_bytes(), 0);
    assert_eq!(layouts.evict_scratch_bytes(), 0);
}
