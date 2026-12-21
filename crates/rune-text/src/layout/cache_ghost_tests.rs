//! Unit tests for the `rune-text` layout cache recently-evicted `shape_key` ghost ring and
//! desktop `STALE_BYTES` / `IdleRest` / `ColdTrim` budgets.

use std::rc::Rc;

use super::super::pool::{RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};
use super::super::{Cache, CachedElision, Entry, LAYOUTS_GAUGE, ShapeIndex};
use super::{
    PROB_MAX_AGE_COMMITS, PROB_STALE_BYTES, SHAPE_GHOST_CAP, STALE_BYTES, ShapeGhostRing,
    SlruScratch, evict_shared_slru,
};
use crate::{BrokenParagraph, ParagraphLayout, TextStyle, TextSystem};

fn layout_key(text: &TextSystem, s: &str, style: TextStyle, width: Option<f32>) -> u64 {
    crate::layout::hash::plain_layout_keys(s, style, 1.0, width, text.font_state.family_features_hash).2
}

#[test]
fn shape_ghost_ring_is_bounded_and_releases_gauge_on_drop() {
    let mut ring = ShapeGhostRing::default();
    // Shape key 0 (unkeyed runs) is ignored.
    ring.push(0);
    assert_eq!(ring.len(), 0);
    assert!(!ring.contains(0));

    // Fill past SHAPE_GHOST_CAP (4,096): oldest entries overwrite in FIFO ring order with zero growth.
    for k in 1..=(SHAPE_GHOST_CAP as u64 + 128) {
        ring.push(k);
    }
    assert_eq!(ring.len(), SHAPE_GHOST_CAP);
    assert!(!ring.contains(1), "oldest ghost key must be evicted past 4,096 cap");
    assert!(!ring.contains(128));
    assert!(ring.contains(129), "newest 4,096 ghost keys stay tracked");
    assert!(ring.contains(SHAPE_GHOST_CAP as u64 + 128));
    assert!(ring.gauge_bytes() > 0);
}

#[test]
fn ghost_ring_promotes_reshaped_keys_after_probationary_eviction_and_clears_on_rest_and_cold_trim() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    // Budget holds ~8 entries of 100 bytes text (5,280 B each -> 80% prot ~= 6, 20% prob ~= 2).
    let unit = Entry::new(Rc::new(BrokenParagraph::default()), 0, 100, 1).cost as usize;
    // Seed 6 promoted warm entries (keys 1..=6, shapes 101..=106) occupying the ~80% protected cap.
    for k in 1..=6u64 {
        let mut e = Entry::new(Rc::new(BrokenParagraph::default()), 0, 100, 100 + k);
        e.touch(1);
        layouts.insert(k, e);
        shapes.insert(100 + k, k);
    }
    // Insert 5 probationary cyclic-tab entries (keys 10..=14, shapes 210..=214) across commits 2..=6.
    // Probationary only has ~2 slots, so oldest probationary keys (10, 11, 12) evict into ghost ring.
    for i in 0..5u64 {
        let k = 10 + i;
        let shape = 200 + k;
        layouts.insert(k, Entry::new(Rc::new(BrokenParagraph::default()), 2 + i as u32, 100, shape));
        shapes.insert(shape, k);
    }
    let budget = 8 * unit + layouts.map_bytes() + paragraphs.map_bytes();
    let mut scratch = SlruScratch::default();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 8, budget, None, true, &mut scratch);

    assert!(!layouts.contains_key(&10), "oldest probationary key evicted under 20% probationary cap");
    assert!(layouts.ghost_len() >= 3, "evicted probationary shape keys recorded in ghost ring");
    assert!(layouts.ghost_gauge_bytes() > 0);

    // Re-shaping evicted key 10 (shape 210) inserts directly with PROMOTED_BIT = 1.
    layouts.insert(10, Entry::new(Rc::new(BrokenParagraph::default()), 8, 100, 210));
    let promoted = layouts.get(&10).expect("re-shaped entry inserted");
    assert!(
        promoted.is_promoted(),
        "re-shaped layout whose shape_key was recently evicted must promote directly (PROMOTED_BIT = 1)",
    );

    // A brand-new unseen shape key still enters probationary (PROMOTED_BIT = 0).
    layouts.insert(99, Entry::new(Rc::new(BrokenParagraph::default()), 8, 100, 999));
    assert!(!layouts.get(&99).unwrap().is_promoted());

    // ColdTrim (`recycle = false`) clears the ghost ring immediately.
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 9, budget, None, false, &mut scratch);
    assert_eq!(layouts.ghost_len(), 0, "ColdTrim (recycle=false) must clear ghost ring");
    assert_eq!(layouts.ghost_gauge_bytes(), 0);
}

#[test]
fn text_system_rest_and_cold_trim_clear_ghost_ring_and_preserve_target_budgets() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!((STALE_BYTES, super::COLD_TRIM_STALE_BYTES), (16 << 20, 512 << 10));
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(STALE_BYTES, 384 << 10);

    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let pad = "a".repeat(440);
    let unit = Entry::new(Rc::new(BrokenParagraph::default()), 0, 460, 1).cost as usize;
    let overflow_count = (STALE_BYTES / unit + 32) as u64;

    // Shape one real text layout in commit 0, then overflow STALE_BYTES in commit 1 and advance
    // one more commit so the overflow batch enters stale SLRU and evicts the older `victim` into
    // `text.layouts.ghost`.
    let victim = format!("victim-tab-line {pad}");
    let _ = text.layout_rich(&victim, &[], style, 1.0, Some(640.0));
    text.end_commit();
    let victim_key = *text.layouts.keys().next().expect("victim cached");

    let g = text.generation;
    for i in 0..overflow_count {
        text.layouts.insert(
            0x10_0000 + i,
            Entry::new(Rc::new(BrokenParagraph::default()), g, 460, 0x20_0000 + i),
        );
    }
    text.end_commit();
    text.end_commit();
    assert!(!text.layouts.contains_key(&victim_key), "victim evicted past STALE_BYTES");
    assert!(text.layouts.ghost_len() > 0, "SLRU eviction populates TextSystem layout ghost ring");

    // Re-shaping `victim` via real `TextSystem::layout_rich` hits the ghost ring and sets PROMOTED_BIT = 1.
    let _ = text.layout_rich(&victim, &[], style, 1.0, Some(640.0));
    assert!(
        text.layouts.get(&victim_key).expect("victim re-cached").is_promoted(),
        "re-shaping recently evicted layout via TextSystem::layout_rich must set PROMOTED_BIT = 1",
    );

    // IdleRest (`TextSystem::rest`) clears both stale layouts and the ghost ring cleanly.
    text.end_commit();
    text.end_commit();
    text.rest();
    assert_eq!(text.layouts.len(), 0, "IdleRest evicts all stale layouts to 0");
    assert_eq!(text.layouts.ghost_len(), 0, "IdleRest clears ghost ring to 0");
    assert_eq!(text.layouts.ghost_gauge_bytes(), 0);

    // ColdTrim (`TextSystem::trim_after_view_close`) also clears the ghost ring and enforces 512 KiB floor.
    let g2 = text.generation;
    for i in 0..overflow_count {
        text.layouts.insert(
            0x30_0000 + i,
            Entry::new(Rc::new(BrokenParagraph::default()), g2, 460, 0x40_0000 + i),
        );
    }
    text.end_commit();
    text.end_commit();
    assert!(text.layouts.ghost_len() > 0);
    text.trim_after_view_close();
    assert_eq!(text.layouts.ghost_len(), 0, "ColdTrim clears ghost ring to 0");
    assert_eq!(text.layouts.ghost_gauge_bytes(), 0);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(
        text.layouts.heap_bytes() <= super::COLD_TRIM_STALE_BYTES,
        "ColdTrim enforces 512 KiB floor (got {})",
        text.layouts.heap_bytes(),
    );
}

#[test]
fn probationary_single_hit_churn_stays_bounded_and_recycles_into_layout_pool() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let body = "dynamic list row payload with realistic text content ".repeat(4);

    // Continuously churn 500 single-hit unreferenced layouts (5 per commit * 100 commits).
    // Probationary age-out past PROB_MAX_AGE_COMMITS (2 commits) keeps steady-state RAM strictly
    // below 1 MiB (and <= PROB_STALE_BYTES on every target) while recycling evicted Rc<Layout>
    // buffers straight into LayoutPool.
    for commit in 0..100usize {
        for j in 0..5usize {
            let row = format!("row-{commit:03}-{j:02}: {body}");
            drop(text.layout_rich(&row, &[], style, 1.0, Some(360.0)));
        }
        text.end_commit();
        let heap = text.layouts.heap_bytes();
        let cap = PROB_STALE_BYTES.min(1 << 20);
        assert!(
            heap <= cap,
            "commit {commit}: continuous single-hit churn exceeded probationary cap ({heap} B, cap={cap})",
        );
        if commit > PROB_MAX_AGE_COMMITS as usize {
            assert!(
                text.cached_layout_count() <= 15,
                "commit {commit}: entries older than {PROB_MAX_AGE_COMMITS} commits must age out (got {})",
                text.cached_layout_count(),
            );
            assert!(
                text.layouts.recycled_count() > 0
                    && text.layouts.recycled_count() <= RECYCLE_POOL_MAX_SLOTS,
                "commit {commit}: evicted single-hit layouts must recycle into LayoutPool (count={})",
                text.layouts.recycled_count(),
            );
            assert!(
                text.layouts.recycled_gauge_bytes() > 0
                    && text.layouts.recycled_gauge_bytes() <= RECYCLE_POOL_MAX_BYTES,
                "commit {commit}: recycled pool gauge out of bounds ({})",
                text.layouts.recycled_gauge_bytes(),
            );
        }
        assert!(
            text.shape_index.values().all(|k| text.layouts.contains_key(k)),
            "commit {commit}: ShapeIndex must contain zero dangling keys after probationary eviction",
        );
    }

    // Shaping a newly entering list row consumes a recycled BrokenParagraph buffer and matches cold.
    let pooled_before = text.layouts.recycled_count();
    assert!(pooled_before > 0);
    let incoming = format!("incoming-dynamic-row: {body}");
    let reused = text.layout_rich(&incoming, &[], style, 1.0, Some(360.0));
    assert_eq!(
        text.layouts.recycled_count(),
        pooled_before - 1,
        "incoming dynamic list row must consume a recycled BrokenParagraph from LayoutPool",
    );
    let mut cold = TextSystem::default();
    let reference = cold.layout_rich(&incoming, &[], style, 1.0, Some(360.0));
    assert_eq!(reused.len(), reference.len());
    assert_eq!(reused.width().to_bits(), reference.width().to_bits());
    assert_eq!(reused.height().to_bits(), reference.height().to_bits());
    drop(reused);

    // A single-commit burst exceeding PROB_STALE_BYTES trims to <= PROB_STALE_BYTES on age == 1
    // and ages out completely to 0 entries once age > PROB_MAX_AGE_COMMITS.
    let mut burst = TextSystem::default();
    let g = burst.generation;
    let unit = Entry::new(Rc::new(BrokenParagraph::default()), g, 500, 1).cost as usize;
    let burst_count = (PROB_STALE_BYTES / unit + 32) as u64;
    for i in 0..burst_count {
        burst.layouts.insert(
            0x50_0000 + i,
            Entry::new(Rc::new(BrokenParagraph::default()), g, 500, 0x60_0000 + i),
        );
    }
    burst.end_commit();
    assert_eq!(burst.layouts.len(), burst_count as usize, "current commit stays intact");
    burst.end_commit();
    assert!(
        burst.layouts.total_bytes() as usize <= PROB_STALE_BYTES
            && burst.layouts.heap_bytes() <= STALE_BYTES,
        "age-1 single-hit burst must clamp entry bytes to PROB_STALE_BYTES (entries={} > {PROB_STALE_BYTES}, heap={})",
        burst.layouts.total_bytes(),
        burst.layouts.heap_bytes(),
    );
    for _ in 0..PROB_MAX_AGE_COMMITS {
        burst.end_commit();
    }
    assert_eq!(
        burst.layouts.len(),
        0,
        "unreferenced single-hit burst must age out completely after PROB_MAX_AGE_COMMITS commits",
    );
    assert_eq!(burst.layouts.total_bytes(), 0);
}

#[test]
fn protected_multi_hit_and_ghost_promoted_working_set_survives_single_hit_churn() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // 1. Create a ghost-promoted real layout: shape once, age it out past PROB_MAX_AGE_COMMITS
    //    into ShapeGhostRing, then re-shape so it inserts directly with PROMOTED_BIT = 1.
    let ghost_line = "Ghost-promoted cyclic tab heading that returns after brief churn";
    let ghost_key = layout_key(&text, ghost_line, style, Some(400.0));
    drop(text.layout_rich(ghost_line, &[], style, 1.0, Some(400.0)));
    text.end_commit();
    for _ in 0..=PROB_MAX_AGE_COMMITS {
        text.end_commit();
    }
    assert!(
        !text.layouts.contains_key(&ghost_key),
        "single-hit tab line ages out into ghost ring after PROB_MAX_AGE_COMMITS commits",
    );
    assert!(text.layouts.ghost_len() > 0);
    drop(text.layout_rich(ghost_line, &[], style, 1.0, Some(400.0)));
    assert!(
        text.layouts
            .get(&ghost_key)
            .expect("ghost-promoted line cached")
            .is_promoted(),
        "re-shaping ghost-ring key must promote straight into protected SLRU",
    );

    // 2. Create a multi-hit (hits >= 2) real layout promoted across two commits.
    let warm_line = "Warm multi-hit document heading preserved across list churn";
    let warm_key = layout_key(&text, warm_line, style, Some(400.0));
    drop(text.layout_rich(warm_line, &[], style, 1.0, Some(400.0)));
    text.end_commit();
    drop(text.layout_rich(warm_line, &[], style, 1.0, Some(400.0)));
    assert!(
        text.layouts
            .get(&warm_key)
            .expect("warm line cached")
            .is_promoted(),
        "second-commit hit must promote entry into protected SLRU",
    );

    // 3. Seed a promoted working set larger than PROB_STALE_BYTES while inside STALE_BYTES.
    let g = text.generation;
    let unit = Entry::new(Rc::new(BrokenParagraph::default()), g, 500, 1).cost as usize;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let warm_target_bytes = PROB_STALE_BYTES + (1 << 20);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let warm_target_bytes = PROB_STALE_BYTES + (32 << 10);
    let warm_count = (warm_target_bytes / unit) as u64;
    for i in 0..warm_count {
        text.layouts.insert(
            0x80_0000 + i,
            Entry::new(Rc::new(BrokenParagraph::default()), g, 500, 0x70_0000 + i).with_promoted(true),
        );
    }
    text.end_commit();
    assert!(
        text.layouts.heap_bytes() > PROB_STALE_BYTES && text.layouts.heap_bytes() < STALE_BYTES,
        "promoted working set must exceed PROB_STALE_BYTES while fitting inside STALE_BYTES ({})",
        text.layouts.heap_bytes(),
    );

    // 4. Churn 500 single-hit unreferenced rows across 100 commits.
    for commit in 0..100usize {
        for j in 0..5usize {
            let row = format!("churn-row-{commit:03}-{j:02} transient dynamic list item");
            drop(text.layout_rich(&row, &[], style, 1.0, Some(320.0)));
        }
        text.end_commit();
        assert!(text.layouts.heap_bytes() <= STALE_BYTES);
    }

    // 5. Every promoted and ghost-promoted working-set entry must survive with zero reshapes.
    assert!(text.layouts.contains_key(&warm_key));
    assert!(text.layouts.contains_key(&ghost_key));
    for i in 0..warm_count {
        let entry = text
            .layouts
            .get(&(0x80_0000 + i))
            .expect("promoted working-set entry must survive single-hit churn");
        assert!(entry.is_promoted());
    }
    let shaped_before = text.shaped;
    drop(text.layout_rich(warm_line, &[], style, 1.0, Some(400.0)));
    drop(text.layout_rich(ghost_line, &[], style, 1.0, Some(400.0)));
    assert_eq!(
        text.shaped, shaped_before,
        "revisiting protected multi-hit and ghost-promoted entries must reshape zero layouts",
    );
}

#[test]
fn probationary_eviction_keeps_l1_cache_shape_index_and_layouts_gauge_exact() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: pin one single-hit layout externally, share one across layouts + elisions
    // (cross-cache LayoutTracker dedup), and populate 12 unreferenced single-hit layouts that
    // also hit L1Cache in the same commit (must NOT promote!).
    let pinned_text = "Externally pinned single-hit layout";
    let pinned = text.layout_rich(pinned_text, &[], style, 1.0, Some(300.0));
    let pinned_key = layout_key(&text, pinned_text, style, Some(300.0));

    let shared_text = "Shared layout across layouts and elisions";
    let shared = text.layout_rich(shared_text, &[], style, 1.0, Some(300.0));
    let (_, shared_shape, shared_key) = crate::layout::hash::plain_layout_keys(
        shared_text,
        style,
        1.0,
        Some(300.0),
        text.font_state.family_features_hash,
    );
    text.insert_elision(
        0xBEEF,
        shared_shape,
        shared_text.len(),
        CachedElision {
            layout: Rc::clone(&shared),
            head: 12,
            tail: 0,
        },
    );
    drop(shared);

    let mut evict_texts = Vec::with_capacity(12);
    let mut evict_keys = Vec::with_capacity(12);
    for i in 0..12usize {
        let s = format!("l1-evict-row-{i:02} single-hit transient list row");
        let a = text.layout_rich(&s, &[], style, 1.0, Some(300.0));
        let b = text.layout_rich(&s, &[], style, 1.0, Some(300.0));
        assert!(Rc::ptr_eq(&a, &b), "same-commit repeat hits L1Cache");
        let k = layout_key(&text, &s, style, Some(300.0));
        assert!(
            !text.layouts.get(&k).expect("cached").is_promoted(),
            "same-commit L1 hit must not promote a single-hit entry",
        );
        drop((a, b));
        evict_texts.push(s);
        evict_keys.push(k);
    }
    let g0 = text.generation;
    assert!(
        text.layouts.get_hit_rc(evict_keys[0], g0).is_some(),
        "L1Cache serves warm same-commit hit before eviction",
    );
    text.end_commit();

    // Advance past PROB_MAX_AGE_COMMITS so the 12 unreferenced single-hit layouts age out.
    for step in 0..=PROB_MAX_AGE_COMMITS {
        let tick = format!("active-header-tick-{step}");
        drop(text.layout_rich(&tick, &[], style, 1.0, Some(300.0)));
        text.end_commit();
    }

    for &k in &evict_keys {
        assert!(!text.layouts.contains_key(&k), "aged-out single-hit entry must evict");
        assert!(
            text.layouts.get_hit_rc(k, g0).is_none(),
            "L1Cache must be invalidated for probationary-evicted keys",
        );
    }
    assert!(
        text.layouts.contains_key(&pinned_key),
        "externally pinned single-hit layout must never evict",
    );
    assert!(
        text.layouts.contains_key(&shared_key),
        "layout shared with elisions (strong_count > 1) must stay pinned",
    );
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
    assert!(text.layouts.recycled_count() > 0);

    // Verify exact running bytes, cross-cache LayoutTracker dedup, and LAYOUTS_GAUGE.
    let expected_bytes: u64 = text.layouts.values().map(|e| e.cost as u64).sum();
    assert_eq!(text.layouts.total_bytes(), expected_bytes);
    if procwatch::gauges_enabled() {
        assert_eq!(text.layouts.tracked_active_bytes(), expected_bytes as usize);
        assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());
        assert!(
            LAYOUTS_GAUGE.get()
                >= (text.layouts.gauge_bytes() + text.layouts.recycled_gauge_bytes()) as i64,
            "LAYOUTS_GAUGE must cover both active layouts and recycled LayoutPool without undercount",
        );
    }
    assert_eq!(text.layouts.detached_count(), 0);
    assert_eq!(text.layouts.detached_gauge_bytes(), 0);

    // Re-requesting an evicted key cleanly reshapes (never hits stale L1) and ghost-promotes.
    let shaped_before = text.shaped;
    let reshaped = text.layout_rich(&evict_texts[0], &[], style, 1.0, Some(300.0));
    assert_eq!(text.shaped, shaped_before + 1);
    assert!(
        text.layouts
            .get(&evict_keys[0])
            .expect("reshaped entry cached")
            .is_promoted(),
    );
    drop(reshaped);

    // Dropping the external pin lets `pinned` age out cleanly on subsequent commits.
    drop(pinned);
    for _ in 0..=PROB_MAX_AGE_COMMITS {
        text.end_commit();
    }
    assert!(!text.layouts.contains_key(&pinned_key));
    if procwatch::gauges_enabled() {
        assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());
    }
    assert_eq!(text.layouts.detached_count(), 0);
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
}

#[test]
fn oversized_probationary_entry_never_starves_promoted_working_set() {
    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();

    // 15 MiB promoted entry + 3 MiB oversized single-hit probationary entry (3 MiB > PROB_STALE_BYTES)
    // under a 16 MiB entry budget: the oversized probationary entry cannot fit in `prob_cap`, so
    // `SlruPlan::build` must reserve 0 B for it and keep the 15 MiB promoted entry intact.
    layouts.insert(
        1,
        Entry::new(Rc::new(BrokenParagraph::default()), 0, 1, 1001)
            .with_min_cost(15 << 20)
            .with_promoted(true),
    );
    layouts.insert(
        2,
        Entry::new(Rc::new(BrokenParagraph::default()), 1, 1, 2002).with_min_cost(3 << 20),
    );
    let budget = (16 << 20) + layouts.map_bytes() + paragraphs.map_bytes();
    evict_shared_slru(
        &mut layouts,
        &mut paragraphs,
        &mut shapes,
        2,
        budget,
        None,
        true,
        &mut SlruScratch::default(),
    );

    let kept = layouts
        .get(&1)
        .expect("15 MiB promoted entry must not be starved by an oversized 3 MiB probationary entry");
    assert!(kept.is_promoted(), "surviving 15 MiB entry must stay promoted");
    assert!(
        !layouts.contains_key(&2),
        "oversized 3 MiB probationary entry exceeding PROB_STALE_BYTES must evict",
    );
}

#[test]
fn evicted_probationary_paragraphs_record_ghost_shapes_and_promote_on_revisit() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = (0..6)
        .map(|i| format!("let ghost_para_line_{i} = compute({i});"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut spec = crate::TextInput::plain(&doc, &[], style);
    spec.by_paragraph = true;
    spec.by_line = true;

    // Shape once (probationary), drop external Rc, and age out past PROB_MAX_AGE_COMMITS.
    drop(text.layout_text(&spec, false, 1.0, Some(480.0), crate::Alignment::Start, None));
    assert_eq!(text.paragraphs.len(), 1);
    text.end_commit();
    for _ in 0..=PROB_MAX_AGE_COMMITS {
        text.end_commit();
    }
    assert_eq!(
        text.paragraphs.len(),
        0,
        "single-hit unreferenced paragraph layout must age out past PROB_MAX_AGE_COMMITS",
    );
    assert!(
        text.paragraphs.ghost_len() > 0,
        "evicted probationary paragraph shape key must be recorded in paragraphs ghost ring",
    );

    // Revisiting the evicted paragraph layout hits the ghost ring and promotes directly.
    drop(text.layout_text(&spec, false, 1.0, Some(480.0), crate::Alignment::Start, None));
    let revisited = text
        .paragraphs
        .values()
        .next()
        .expect("revisited paragraph cached");
    assert!(
        revisited.is_promoted(),
        "re-shaping recently evicted paragraph must promote straight into protected SLRU",
    );

    // ColdTrim and IdleRest both clear `paragraphs`'s ghost ring cleanly.
    text.end_commit();
    text.trim_after_view_close();
    assert_eq!(text.paragraphs.ghost_len(), 0, "ColdTrim must clear paragraphs ghost ring");

    let doc2 = "let rest_para_a = 1;\nlet rest_para_b = 2;";
    let mut spec2 = crate::TextInput::plain(doc2, &[], style);
    spec2.by_paragraph = true;
    spec2.by_line = true;
    drop(text.layout_text(&spec2, false, 1.0, Some(480.0), crate::Alignment::Start, None));
    text.end_commit();
    for _ in 0..=PROB_MAX_AGE_COMMITS {
        text.end_commit();
    }
    assert!(text.paragraphs.ghost_len() > 0);
    text.rest();
    assert_eq!(text.paragraphs.ghost_len(), 0, "IdleRest must clear paragraphs ghost ring");
}

#[test]
fn evict_shared_slru_skips_scan_stale_when_all_live_and_still_evicts_past_prob_age() {
    use super::take_stale_scans;

    let mut layouts: Cache<Rc<BrokenParagraph>> = Cache::default();
    let mut paragraphs: Cache<Rc<crate::ParagraphLayout>> = Cache::default();
    let mut shapes = ShapeIndex::default();
    // Commit 1: insert 20 entries at generation 1 and set budget to 4 entries + map_bytes so
    // `layouts.heap_bytes() > budget` while 1 stale entry still fits cleanly inside entry_budget.
    let unit = Entry::new(Rc::new(BrokenParagraph::default()), 1, 100, 1).cost as usize;
    for i in 0..20u64 {
        let key = i + 1;
        let shape = 1000 + key;
        layouts.insert(key, Entry::new(Rc::new(BrokenParagraph::default()), 1, 100, shape));
        shapes.insert(shape, key);
    }
    let budget = 4 * unit + layouts.map_bytes();
    assert!(layouts.heap_bytes() > budget);

    // Commit 1 end: all entries have `used == 1`, `oldest_prob_gen == 1` (`age == 0 <= 2`) ->
    // `max_stale == 0` -> skips `scan_stale` completely in O(1)!
    take_stale_scans();
    let mut scratch = SlruScratch::default();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 1, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0, "all-current-gen commit must skip scan_stale in O(1)");
    assert_eq!(layouts.len(), 20);

    // Commit 2: touch all 20 entries via `get_hit_rc` (promotes them & sets `used_gen == 2`).
    for i in 0..20u64 {
        let _ = layouts.get_hit_rc(i + 1, 2).expect("warm hit");
    }
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 2, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0, "re-hit commit within PROB_MAX_AGE_COMMITS must skip scan_stale");
    assert_eq!(layouts.len(), 20);

    // Commit 4 (`age = 4 - 1 = 3 > PROB_MAX_AGE_COMMITS`): touch all 20 entries again; `ProbRing`
    // drains the stale bucket lazily and clears `has_probationary` with zero `scan_stale` calls.
    for i in 0..20u64 {
        let _ = layouts.get_hit_rc(i + 1, 4).expect("warm hit");
    }
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 4, budget, None, true, &mut scratch);
    assert_eq!(
        take_stale_scans(),
        0,
        "ProbRing clears has_probationary after promotion without scan_stale",
    );
    assert!(!layouts.has_probationary());

    for i in 0..20u64 {
        let _ = layouts.get_hit_rc(i + 1, 5).expect("warm hit");
    }
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, 5, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0, "steady promoted live cache must skip scan_stale in O(1)");
    assert_eq!(layouts.len(), 20);

    // Insert one new probationary entry at commit 6 and leave it untouched: commits
    // `6..=6 + PROB_MAX_AGE_COMMITS` keep it (`age <= PROB_MAX_AGE_COMMITS`); the next commit
    // (`age == PROB_MAX_AGE_COMMITS + 1`) evicts it!
    layouts.insert(999, Entry::new(Rc::new(BrokenParagraph::default()), 6, 100, 9999));
    shapes.insert(9999, 999);
    let last_keep = 6 + PROB_MAX_AGE_COMMITS;
    for g in 6..=last_keep {
        for i in 0..20u64 {
            let _ = layouts.get_hit_rc(i + 1, g).expect("warm hit");
        }
        evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, g, budget, None, true, &mut scratch);
        assert!(layouts.contains_key(&999), "probationary entry must survive at commit {g}");
    }
    let evict_gen = last_keep + 1;
    for i in 0..20u64 {
        let _ = layouts.get_hit_rc(i + 1, evict_gen).expect("warm hit");
    }
    take_stale_scans();
    evict_shared_slru(&mut layouts, &mut paragraphs, &mut shapes, evict_gen, budget, None, true, &mut scratch);
    assert_eq!(take_stale_scans(), 0, "ProbRing evicts expired single-hit entry without scan_stale");
    assert!(
        !layouts.contains_key(&999),
        "probationary entry must evict once age crosses PROB_MAX_AGE_COMMITS",
    );
    assert_eq!(layouts.len(), 20);
}

#[test]
fn probationary_age_1_recycles_layout_pool_across_digit_tick() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(12.0, 400.0);

    // Commit 0: shape a 9-char counter label (`"slot-0 #9"`).
    let first = text.layout_rich("slot-0 #9", &[], style, 1.0, None);
    let first_ptr = Rc::as_ptr(&first);
    drop(first);
    text.end_commit();

    // Commit 1 (`age == 1 <= PROB_MAX_AGE_COMMITS`): still retained; commit 2 (`age == 2`)
    // evicts the single-hit probationary entry into `LayoutPool` and records its shape ghost.
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 0);
    text.end_commit();
    assert_eq!(
        text.layouts.recycled_count(),
        1,
        "PROB_MAX_AGE_COMMITS=1 must recycle single-hit probationary layouts after 1 unused commit",
    );
    assert!(text.layouts.ghost_len() >= 1);

    // Commit 3: crossing `#9 -> #10` reuses the exact pooled `Rc<BrokenParagraph>` box and matches a
    // cold shape bit-for-bit.
    let second = text.layout_rich("slot-0 #10", &[], style, 1.0, None);
    assert_eq!(text.layouts.recycled_count(), 0);
    assert_eq!(Rc::as_ptr(&second), first_ptr);
    let mut cold = TextSystem::default();
    let reference = cold.layout_rich("slot-0 #10", &[], style, 1.0, None);
    assert_eq!(second.width().to_bits(), reference.width().to_bits());
    assert_eq!(second.height().to_bits(), reference.height().to_bits());
    drop(second);
}

#[test]
fn promote_layout_preserves_single_hit_entry_past_prob_max_age_and_updates_prob_bytes() {
    use crate::TextLayout;

    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);

    let kept = text.layout_rich("Parked tab heading stays warm", &[], style, 1.0, Some(320.0));
    let dropped = text.layout_rich("Transient scroll row ages out", &[], style, 1.0, Some(320.0));
    let kept_key = kept.cache_key.get();
    let dropped_key = dropped.cache_key.get();
    assert_ne!(kept_key, 0);
    assert_ne!(dropped_key, 0);
    assert_ne!(kept_key, dropped_key);

    let kept_cost = text.layouts.get(&kept_key).expect("kept cached").cost as u64;
    let dropped_cost = text.layouts.get(&dropped_key).expect("dropped cached").cost as u64;
    assert_eq!(text.layouts.prob_bytes(), kept_cost + dropped_cost);
    assert!(!text.layouts.get(&kept_key).unwrap().is_promoted());
    assert!(!text.layouts.get(&dropped_key).unwrap().is_promoted());

    let kept_layout = TextLayout::Single(Rc::clone(&kept));
    let kept_used = text.layouts.get(&kept_key).unwrap().used;
    text.promote_layout(&kept_layout);
    // Repeated promotion, unstamped Rc, and mismatched Rc sharing the same cache key are no-ops.
    text.promote_layout(&kept_layout);
    text.promote_layout(&TextLayout::Single(Rc::new(BrokenParagraph::default())));
    let stale_other = Rc::new(BrokenParagraph::default());
    stale_other.cache_key.set(dropped_key);
    text.promote_layout(&TextLayout::Single(stale_other));

    assert!(text.layouts.get(&kept_key).unwrap().is_promoted());
    assert_eq!(
        text.layouts.get(&kept_key).unwrap().used,
        kept_used,
        "promote_layout must not advance entry.used",
    );
    assert_eq!(
        text.layouts.prob_bytes(),
        dropped_cost,
        "prob_bytes must subtract the promoted entry cost exactly once",
    );
    assert!(!text.layouts.get(&dropped_key).unwrap().is_promoted());

    drop(kept_layout);
    drop(kept);
    drop(dropped);
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 2) {
        text.end_commit();
    }
    assert!(
        text.layouts.contains_key(&kept_key),
        "promoted single-hit layout must survive past PROB_MAX_AGE_COMMITS",
    );
    assert!(
        !text.layouts.contains_key(&dropped_key),
        "unpromoted single-hit layout must still evict past PROB_MAX_AGE_COMMITS",
    );
    assert_eq!(text.layouts.prob_bytes(), 0);
    assert!(!text.layouts.has_probationary());

    text.rest();
    assert!(!text.layouts.contains_key(&kept_key), "rest() must still reclaim promoted stale layout");
}