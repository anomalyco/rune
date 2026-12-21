#![forbid(unsafe_code)]

use crate::{TextStyle, TextSystem};

#[test]
fn shrink_cache_uses_1_25x_hysteresis_and_keeps_layouts_gauge_exact() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Grow `layouts` to a 512-bucket table (`capacity == 448`).
    let mut held = Vec::with_capacity(160);
    for i in 0..320 {
        let layout = text.layout_rich(&format!("cache shrink entry {i:03}"), &[], style, 1.0, None);
        if i < 160 {
            held.push(layout);
        }
    }
    text.end_commit();
    let peak_cap = text.layouts.capacity();
    let peak_map_bytes = text.layouts.map_bytes();
    assert!(
        peak_cap >= 448,
        "320 entries should allocate a 512-bucket table, got cap {peak_cap}",
    );

    // Advance past the active trim age window without re-touching commit 0's entries so
    // `trim_unused()` drops the 160 unheld entries and retains the 160 held ones
    // (`len == 160`, `1.25x == 200 <= 224`).
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let age_commits = super::super::evict::TRIM_MAX_AGE_COMMITS + 1;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let age_commits = 1;
    for _ in 0..age_commits {
        text.touch_kept_layouts();
        text.end_commit();
    }
    text.trim_unused();

    assert_eq!(text.layouts.len(), 160);
    assert!(
        text.layouts.capacity() < peak_cap,
        "1.25x hysteresis must shrink 512-bucket table for 160 live entries (old 2x kept {peak_cap}), got {}",
        text.layouts.capacity(),
    );
    assert!(text.layouts.map_bytes() < peak_map_bytes);
    assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());

    // Repeat trim at the shrunk bucket count must be stable (no thrash).
    let shrunk_cap = text.layouts.capacity();
    text.trim_unused();
    assert_eq!(text.layouts.capacity(), shrunk_cap);
    assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());
    drop(held);
}

#[test]
fn trim_unused_evicts_unreferenced_stale_layouts_while_keeping_held_and_last_commit() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: keep one mounted layout Rc alive and drop enough stale paragraphs to fit cleanly
    // inside each target's STALE_BYTES (desktop 5 MiB / mobile+wasm 384 KiB).
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let stale_count = 300usize;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let stale_count = 56usize;
    let held = text.layout_rich(
        "Mounted memoized label from earlier commit",
        &[],
        style,
        1.0,
        Some(400.0),
    );
    for i in 0..stale_count {
        let s = format!("Stale paragraph {i} from an unmounted view");
        drop(text.layout_rich(&s, &[], style, 1.0, Some(400.0)));
    }
    text.end_commit();
    assert_eq!(text.cached_layout_count(), stale_count + 1);

    // Commit 1: small active view label (does not re-touch `held`, testing `strong_count > 1`).
    drop(text.layout_rich("Current spinner caption", &[], style, 1.0, Some(400.0)));
    text.end_commit();
    assert_eq!(text.cached_layout_count(), stale_count + 2);

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        // Desktop active trim keeps recent unreferenced inactive-tab layouts warm within
        // (STALE_BYTES, TRIM_MAX_AGE_COMMITS) instead of wiping them on every 30 s tick.
        text.trim_unused();
        assert_eq!(
            text.cached_layout_count(),
            stale_count + 2,
            "desktop trim_unused keeps recent stale layouts warm inside STALE_BYTES",
        );
        assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

        // Aging past TRIM_MAX_AGE_COMMITS evicts the unreferenced layouts while preserving
        // the held Rc layout and the latest commit's layout, and shrinks the table.
        for _ in 0..super::super::evict::TRIM_MAX_AGE_COMMITS {
            drop(text.layout_rich("Current spinner caption", &[], style, 1.0, Some(400.0)));
            text.end_commit();
        }
        text.trim_unused();
        assert_eq!(
            text.cached_layout_count(),
            2,
            "aged unreferenced layouts evict while held and last-commit layouts survive",
        );
        assert!(
            text.layouts.capacity() <= 128,
            "layouts bucket table shrank: {}",
            text.layouts.capacity()
        );
        assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

        // Dropping the external Rc lets the next trim_unused reclaim the aged entry too.
        drop(held);
        text.trim_unused();
        assert_eq!(text.cached_layout_count(), 1);

        // An oversized shape (> 16 KiB) puts `layout_cx_scratch` into `Oversized`; desktop
        // `trim_unused()` still resets `layout_cx` back to `Normal` so multi-MiB scratch drops.
        let huge = "x".repeat(crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES + 256);
        drop(text.layout_rich(&huge, &[], style, 1.0, Some(400.0)));
        assert!(text.engine_scratch.is_oversized());
        text.trim_unused();
        assert!(!text.engine_scratch.is_oversized(), "desktop trim_unused must reset oversized layout_cx scratch",);
    }
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    {
        // Mobile/wasm32 active trim drops unreferenced stale layouts immediately.
        text.trim_unused();
        assert_eq!(
            text.cached_layout_count(),
            2,
            "trim_unused keeps held and last-commit layouts"
        );
        assert!(
            text.layouts.capacity() <= 128,
            "layouts bucket table shrank: {}",
            text.layouts.capacity()
        );
        assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

        drop(held);
        text.trim_unused();
        assert_eq!(text.cached_layout_count(), 1);
    }
}
#[test]
fn trim_after_view_close_reclaims_sub_2mib_stale_layouts_and_oversized_scratch_preserving_mounted() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: keep one mounted layout Rc alive and populate ~1.7 MiB of unreferenced stale
    // layouts on desktop (strictly below the 2 MiB STALE_BYTES ceiling including map_bytes).
    let held = text.layout_rich(
        "Mounted memoized label that must survive cold trim",
        &[],
        style,
        1.0,
        Some(400.0),
    );
    let body = "fn render_code_line(idx: usize, payload: &str) -> usize { payload.len() + idx } ";
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let target_stale_bytes: u64 = 1_700_000;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let target_stale_bytes: u64 = 128 << 10;
    let mut i = 0usize;
    while text.cached_layout_bytes() < target_stale_bytes {
        let s = format!("line {i:04}: {body}{body}{body}{body}");
        drop(text.layout_rich(&s, &[], style, 1.0, Some(600.0)));
        i += 1;
    }
    text.end_commit();

    // Commit 1: small active view caption; keep mounted `held` touched across commits.
    let current = text.layout_rich("Current mounted caption", &[], style, 1.0, Some(400.0));
    text.touch_kept_layouts();
    text.end_commit();

    let before_bytes = text.cached_layout_bytes();
    assert!(
        before_bytes >= target_stale_bytes,
        "expected >= {target_stale_bytes} stale bytes before trim, got {before_bytes}",
    );

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        assert!(
            text.layouts.heap_bytes() <= super::super::STALE_BYTES,
            "fixture must stay below desktop 2 MiB STALE_BYTES ({})",
            text.layouts.heap_bytes(),
        );
        // Active soft trim_unused keeps sub-2 MiB recent stale layouts warm.
        text.trim_unused();
        assert_eq!(
            text.cached_layout_bytes(),
            before_bytes,
            "desktop trim_unused must retain sub-2 MiB stale layouts inside STALE_BYTES",
        );
    }

    // Trigger oversized EngineScratch scratch (>16 KiB) in Commit 2, then Commit 3 with
    // only the current caption so the oversized layout is stale and scratch is still Oversized.
    let huge = "x".repeat(crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES + 256);
    drop(text.layout_rich(&huge, &[], style, 1.0, Some(600.0)));
    text.touch_kept_layouts();
    text.end_commit();
    drop(text.layout_rich("Current mounted caption", &[], style, 1.0, Some(400.0)));
    text.touch_kept_layouts();
    text.end_commit();
    assert!(text.engine_scratch.is_oversized(), "oversized shape must arm engine_scratch before cold trim");

    // Explicit post-close cold trim reclaims stale layouts down to <= 512 KiB (0 on mobile/web)
    // and resets oversized LayoutContext scratch immediately while keeping held + current intact.
    text.trim_after_view_close();

    assert!(!text.engine_scratch.is_oversized(), "trim_after_view_close must reset oversized LayoutContext scratch",);
    let after_bytes = text.cached_layout_bytes();
    assert!(
        after_bytes <= (512 << 10) + (64 << 10),
        "trim_after_view_close must reclaim stale layouts down to ~512 KiB floor (before={before_bytes}, after={after_bytes})",
    );
    assert!(
        text.layouts.values().any(|e| std::rc::Rc::ptr_eq(&e.value, &held)),
        "mounted held Rc layout must survive trim_after_view_close",
    );
    assert!(
        text.layouts.values().any(|e| std::rc::Rc::ptr_eq(&e.value, &current)),
        "last-commit layout must survive trim_after_view_close",
    );
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
}

#[test]
fn active_soft_clears_layout_hints_and_aux_caches_attribute_to_caches_gauge() {
    assert_eq!(super::super::PROBE_BYTES, 128 << 10);

    let mut text = TextSystem::default();
    let style = TextStyle {
        features: "'tnum' 1",
        ..TextStyle::new(14.0, 400.0)
    };
    assert_eq!(text.shape_index.gauge_bytes(), 0);
    assert_eq!(text.family_stacks.gauge_bytes(), 0);
    assert_eq!(text.feature_cache.gauge_bytes(), 0);

    let _ = text.content_widths("Probe hint text for active soft trim", &[], style);
    assert!(text.layouts.has_hints(), "content_widths populates LayoutHints");
    let _ = text.layout_rich("0123456789 shaped label", &[], style, 1.0, Some(240.0));
    text.end_commit();

    if procwatch::gauges_enabled() {
        assert_eq!(text.shape_index.gauge_bytes(), text.shape_index.map_bytes());
        assert!(text.shape_index.gauge_bytes() > 0);
        assert_eq!(text.family_stacks.gauge_bytes(), text.family_stacks.heap_bytes());
        assert!(text.family_stacks.gauge_bytes() > 0);
        assert_eq!(text.feature_cache.gauge_bytes(), text.feature_cache.heap_bytes());
        assert!(text.feature_cache.gauge_bytes() > 0);
        let aux_sum = text.shape_index.gauge_bytes()
            + text.family_stacks.gauge_bytes()
            + text.feature_cache.gauge_bytes();
        assert!(super::super::CACHES_GAUGE.get() >= aux_sum as i64);
    }

    // ActiveSoft keeps LayoutHints warm on desktop while still clearing family_stacks,
    // and clears LayoutHints immediately on mobile/web.
    text.trim_unused();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(text.layouts.has_hints(), "desktop ActiveSoft must keep LayoutHints warm");
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert!(!text.layouts.has_hints(), "mobile/web ActiveSoft must clear LayoutHints");
    assert_eq!(text.family_stacks.gauge_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert!(text.feature_cache.gauge_bytes() > 0, "soft trim keeps feature cache warm");
    }

    // ColdTrim clears LayoutHints on all targets.
    text.trim_after_view_close();
    assert!(!text.layouts.has_hints(), "ColdTrim must clear LayoutHints");

    // Repopulate LayoutHints and verify IdleRest drops both LayoutHints and feature_cache.
    let _ = text.content_widths("Probe hint text before idle rest", &[], style);
    assert!(text.layouts.has_hints());
    text.rest();
    assert!(!text.layouts.has_hints(), "IdleRest must clear LayoutHints");
    assert_eq!(text.feature_cache.gauge_bytes(), 0);
    text.release_hidden();
    assert_eq!(text.shape_index.gauge_bytes(), 0);
}

#[test]
fn evict_to_shrinks_oversized_sparse_table_after_large_to_small_transition() {
    use super::super::{Cache, Entry, SlruScratch, evict_to};

    let mut cache: Cache<u32> = Cache::default();
    let budget: usize = 8 << 10;
    // Grow table until `map_bytes()` alone exceeds `budget` (512 buckets > 20 KiB > 8 KiB).
    for i in 0..400u64 {
        cache.insert(i, Entry::new(i as u32, 0, 16, i));
    }
    assert!(
        cache.map_bytes() > budget,
        "large tab must grow map_bytes ({}) above budget ({budget})",
        cache.map_bytes(),
    );

    // Transition to a small 1-entry view on commit 1: stale entries evict AND the sparse table
    // shrinks below `budget` so future commits do not starve at a 0-byte entry budget.
    cache.insert(10_000, Entry::new(1, 1, 16, 10_000));
    let mut scratch = SlruScratch::default();
    evict_to(&mut cache, 1, budget, &mut scratch);
    assert_eq!(cache.len(), 1);
    assert!(cache.contains_key(&10_000));
    assert!(
        cache.map_bytes() < budget,
        "sparse table must shrink below budget after large-to-small eviction: {}",
        cache.map_bytes(),
    );

    // Next commit keeps commit 1's small entry warm inside `budget`.
    cache.insert(10_001, Entry::new(2, 2, 16, 10_001));
    evict_to(&mut cache, 2, budget, &mut scratch);
    assert_eq!(cache.len(), 2, "previous small entry must stay warm once table shrunk");
    assert!(cache.contains_key(&10_000));
    assert!(cache.contains_key(&10_001));
}
#[test]
fn broken_layout_recycle_pool_accounts_gauge_and_clears_on_trim_and_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(15.0, 400.0);
    assert_eq!(text.layouts.recycled_count(), 0);
    assert_eq!(text.layouts.recycled_gauge_bytes(), 0);

    // Commit 0: shape a streaming paragraph and drop the caller's Rc so strong_count == 1.
    let s0 = "Streaming paragraph token zero ".repeat(40);
    let shape0 = crate::shape_key(&s0, &[], style, 1.0, false, &[]);
    let l0 = text.layout_rich(&s0, &[], style, 1.0, Some(360.0));
    drop(l0);
    text.end_commit();

    // Commit 1: supersede `s0` while shaping `s1`; end_commit recycles `s0`'s BrokenParagraph.
    let s1 = format!("{s0}and token one");
    let shape1 = crate::shape_key(&s1, &[], style, 1.0, false, &[]);
    let l1 = text.layout_rich(&s1, &[], style, 1.0, Some(360.0));
    drop(l1);
    text.supersede(shape0);
    text.end_commit();

    assert_eq!(text.layouts.recycled_count(), 1, "single-owner superseded layout must recycle");
    let pooled_bytes = text.layouts.recycled_gauge_bytes();
    assert!(pooled_bytes > 0, "recycled layout buffer must be accounted to LAYOUTS_GAUGE");
    if procwatch::gauges_enabled() {
        assert!(
            super::super::LAYOUTS_GAUGE.get()
                >= (text.layouts.gauge_bytes() + pooled_bytes) as i64,
            "LAYOUTS_GAUGE must include both active cache and recycled pool",
        );
    }

    // Commit 2: shaping `s2` consumes the recycled BrokenParagraph buffer and produces identical
    // metrics to a cold TextSystem.
    let s2 = format!("{s1} and token two");
    let l2 = text.layout_rich(&s2, &[], style, 1.0, Some(360.0));
    assert_eq!(text.layouts.recycled_count(), 0, "cold shape must consume pooled BrokenParagraph");
    assert_eq!(text.layouts.recycled_gauge_bytes(), 0);

    let mut cold = TextSystem::default();
    let reference = cold.layout_rich(&s2, &[], style, 1.0, Some(360.0));
    assert_eq!(l2.len(), reference.len());
    assert_eq!(l2.width().to_bits(), reference.width().to_bits());
    assert_eq!(l2.height().to_bits(), reference.height().to_bits());

    // Advance commit so both `s1` and `s2` are prior-commit entries, then supersede both to
    // populate the recycle pool and verify `trim_unused` / `trim_after_view_close` / `rest` clear it.
    drop(l2);
    text.end_commit();
    let shape2 = crate::shape_key(&s2, &[], style, 1.0, false, &[]);
    text.supersede(shape1);
    text.supersede(shape2);
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 2, "both superseded layouts recycle into LayoutPool");
    assert!(text.layouts.recycled_gauge_bytes() > 0);

    text.trim_unused();
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        assert_eq!(
            text.layouts.recycled_count(),
            2,
            "desktop ActiveSoft must keep bounded LayoutPool warm",
        );
        assert!(text.layouts.recycled_gauge_bytes() > 0);
        text.trim_after_view_close();
        assert_eq!(text.layouts.recycled_count(), 0, "ColdTrim must drop recycled buffers");
        assert_eq!(text.layouts.recycled_gauge_bytes(), 0);
    }
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    {
        assert_eq!(text.layouts.recycled_count(), 0, "mobile/web trim_unused must drop recycled buffers");
        assert_eq!(text.layouts.recycled_gauge_bytes(), 0);
    }

    // Repopulate and verify rest() also drops the pool.
    let s3 = "Rest pool check ".repeat(20);
    let shape3 = crate::shape_key(&s3, &[], style, 1.0, false, &[]);
    drop(text.layout_rich(&s3, &[], style, 1.0, Some(300.0)));
    text.end_commit();
    text.supersede(shape3);
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 1);
    text.rest();
    assert_eq!(text.layouts.recycled_count(), 0, "rest must drop recycled buffers");
    assert_eq!(text.layouts.recycled_gauge_bytes(), 0);
}

#[test]
fn retain_shapes_is_amortised_below_threshold_and_flushes_at_threshold_or_trim() {
    use super::super::{SHAPES_RETAIN_DEBT, take_shapes_retains};

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Populate and promote a warm baseline of layouts, then supersede them one per commit below threshold.
    let total = SHAPES_RETAIN_DEBT + 8;
    let lines: Vec<String> = (0..total)
        .map(|i| format!("streaming line {i} with steady content"))
        .collect();
    let shapes: Vec<u64> = lines
        .iter()
        .map(|s| {
            drop(text.layout_rich(s, &[], style, 1.0, Some(300.0)));
            crate::shape_key(s, &[], style, 1.0, false, &[])
        })
        .collect();
    text.end_commit();
    for s in &lines {
        drop(text.layout_rich(s, &[], style, 1.0, Some(300.0)));
    }
    text.end_commit();
    take_shapes_retains();

    for &sk in &shapes[..SHAPES_RETAIN_DEBT - 1] {
        text.supersede(sk);
        text.end_commit();
    }
    assert_eq!(
        take_shapes_retains(),
        0,
        "fewer than SHAPES_RETAIN_DEBT evictions must not sweep shapes",
    );
    assert!(
        text.shape_index.values().all(|k| text.layouts.contains_key(k)),
        "shapes must stay free of dangling keys even before full retain_shapes flush",
    );

    // Crossing SHAPES_RETAIN_DEBT flushes retain_shapes once and resets debt to 0.
    text.supersede(shapes[SHAPES_RETAIN_DEBT - 1]);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 1, "reaching SHAPES_RETAIN_DEBT must flush retain_shapes");
    assert_eq!(text.shape_index.evict_debt(), 0);

    // A single eviction followed by trim_unused flushes immediately.
    text.supersede(shapes[SHAPES_RETAIN_DEBT]);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 0);
    assert_eq!(text.shape_index.evict_debt(), 1);
    text.trim_unused();
    assert_eq!(take_shapes_retains(), 1, "trim_unused must flush pending shapes evict debt");
    assert_eq!(text.shape_index.evict_debt(), 0);
}

#[test]
fn flushing_evict_debt_repoints_surviving_repeat_probe_and_pool_rejects_oversized_mismatch() {
    use crate::Alignment;

    // 1. Definite layout evicted via O(1) note_evicted while repeat MaxContent probe survives:
    //    flushing evict_debt must repoint shapes[shape] to the surviving repeat probe even though
    //    shapes.map.retain removes 0 dangling entries.
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Definite layout evicted while repeat MaxContent probe survives across amortised debt flush.";
    let spec = crate::TextInput::plain(sample, &[], style);
    let sk = crate::shape_key(sample, &[], style, 1.0, false, &[]);

    // Commit 0: definite width layout (drop Rc so strong_count == 1).
    drop(text.layout_for_spec(&spec, 1.0, Some(220.0), Alignment::Start));
    text.end_commit();

    // Commit 1: repeat MaxContent probe (kept alive this commit), supersede definite width via
    // end_commit -> only the prior-commit definite layout evicts while the commit-1 probe survives.
    let probe = text.layout_for_spec(&spec, 1.0, None, Alignment::Start);
    assert_eq!(text.cached_layout_count(), 2);
    text.supersede(sk);
    text.end_commit();
    assert_eq!(text.cached_layout_count(), 1, "definite layout evicted, repeat probe survives");
    assert!(text.shape_index.evict_debt() > 0);
    drop(probe);

    // Flushing debt via trim_unused repoints shapes[sk] to the surviving repeat probe.
    text.trim_unused();
    assert_eq!(text.shape_index.evict_debt(), 0);
    assert!(
        text.shape_index.contains_key(&sk),
        "flushing evict_debt must repoint surviving repeat probe even when retain removes 0 entries",
    );
    let shaped_before = text.shaped;
    let rebroken = text.layout_for_spec(&spec, 1.0, Some(160.0), Alignment::Start);
    assert_eq!(text.shaped, shaped_before, "repointed repeat probe must re-break with 0 reshapes");
    assert!(rebroken.len() > 1);
    drop(rebroken);

    // 2. Disproportionate buffer rejection (cap > 4 * est.max(5120)) and retained capacity carryover.
    // `clear_taking_shaped` frees boxed `InlineGlyphStorage` on recycle, so wrap narrowly to grow
    // Stage-2 line/item/slice/extra capacity (~86 KiB at 14 px) above `4 * RECYCLE_MIN_EST_BYTES` (20 KiB)
    // while keeping both Stage-2 (~86 KiB) and Stage-1 (~73 KiB) inside `RECYCLE_POOL_MAX_BYTES`.
    let mut ts = TextSystem::default();
    let big = "Long streaming paragraph content ".repeat(140); // 4,620 B (~73 KiB Stage-1)
    let big_shape = crate::shape_key(&big, &[], style, 1.0, false, &[]);
    let big_layout = ts.layout_rich(&big, &[], style, 1.0, Some(40.0));
    ts.glyphs_in_lines_cached(&big_layout, 0..1, [0.0, 0.0], 1.0, false, &mut Vec::new());
    drop(big_layout);
    ts.end_commit();
    ts.supersede(big_shape);
    ts.end_commit();
    assert_eq!(ts.layouts.recycled_count(), 1);
    let big_cap = ts.layouts.recycled_gauge_bytes();
    assert!(big_cap > 64 * 1024);

    // A tiny 12-byte label (4 * max(est, 5120) = 20 KiB) must NOT hijack the ~86 KiB Stage-2 buffer.
    drop(ts.layout_rich("tiny label!!", &[], style, 1.0, None));
    assert_eq!(
        ts.layouts.recycled_count(),
        1,
        "tiny label must reject disproportionate pooled buffer and leave it for big paragraphs",
    );

    // A moderately sized paragraph (1,120 B, est = 45 KiB, 4 * est = 180 KiB) DOES reuse both
    // pooled Stage-2 and Stage-1 buffers and carries forward their retained capacity (>= big_cap).
    let med = "Medium streaming paragraph content ".repeat(32);
    let med_layout = ts.layout_rich(&med, &[], style, 1.0, Some(400.0));
    assert_eq!(ts.layouts.recycled_count(), 0, "proportionate paragraph must reuse pooled buffer");
    assert!(
        ts.layouts.total_bytes() as usize >= big_cap,
        "cached entry must carry forward the recycled buffer's retained capacity estimate",
    );
    drop(med_layout);
}

#[test]
fn byte_bounded_layout_pool_holds_many_slots_respects_byte_cap_and_bypasses_secret() {
    use super::super::pool::{RECYCLE_POOL_MAX_BYTES, RECYCLE_POOL_MAX_SLOTS};

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Supersede 12 distinct small layouts (> old 2-slot cap): all 12 fit inside the byte-bounded pool.
    let mut shapes = Vec::new();
    for i in 0..12 {
        let s = format!("Pooled streaming label {i:02} with ordinary text");
        shapes.push(crate::shape_key(&s, &[], style, 1.0, false, &[]));
        drop(text.layout_rich(&s, &[], style, 1.0, Some(300.0)));
    }
    text.end_commit();
    for &sk in &shapes {
        text.supersede(sk);
    }
    text.end_commit();

    assert_eq!(
        text.layouts.recycled_count(),
        12,
        "byte-bounded LayoutPool must retain more than 2 small buffers",
    );
    let pooled_before_secret = text.layouts.recycled_gauge_bytes();
    assert!(pooled_before_secret > 0 && pooled_before_secret <= RECYCLE_POOL_MAX_BYTES);

    // Keep::Secret must neither consume from nor push into LayoutPool.
    let secret_spec = crate::TextInput::plain("s3cr3t-passphrase-never-pooled", &[], style);
    drop(text.layout_input(
        &secret_spec,
        1.0,
        Some(300.0),
        crate::Alignment::Start,
        crate::Keep::Secret,
    ));
    assert_eq!(
        text.layouts.recycled_count(),
        12,
        "Keep::Secret must bypass LayoutPool",
    );
    assert_eq!(text.layouts.recycled_gauge_bytes(), pooled_before_secret);
    let mut redacted_spec = crate::TextInput::plain("r3d4ct3d-cached-never-pooled", &[], style);
    redacted_spec.redacted = true;
    let red_sk = crate::shape_key(redacted_spec.content, &[], style, 1.0, false, &[]);
    drop(text.layout_input(&redacted_spec, 1.0, Some(300.0), crate::Alignment::Start, crate::Keep::Cached));
    assert_eq!(text.layouts.recycled_count(), 12, "redacted spec must bypass LayoutPool");
    assert_eq!(text.layouts.recycled_gauge_bytes(), pooled_before_secret);
    text.end_commit();
    text.supersede(red_sk);
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 12, "evicted redacted layout must not enter LayoutPool");
    assert_eq!(text.layouts.recycled_gauge_bytes(), pooled_before_secret);
    let plain_then_red = "plain-then-redacted-hit-never-pooled";
    let ptr_sk = crate::shape_key(plain_then_red, &[], style, 1.0, false, &[]);
    let ptr_spec = crate::TextInput::plain(plain_then_red, &[], style);
    drop(text.layout_input(&ptr_spec, 1.0, Some(300.0), crate::Alignment::Start, crate::Keep::Cached));
    let mut ptr_red_spec = crate::TextInput::plain(plain_then_red, &[], style);
    ptr_red_spec.redacted = true;
    drop(text.layout_input(&ptr_red_spec, 1.0, Some(300.0), crate::Alignment::Start, crate::Keep::Cached));
    text.end_commit();
    text.supersede(ptr_sk);
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 11, "evicted layout tainted by redacted hit must not return to LayoutPool");

    // Overflowing RECYCLE_POOL_MAX_BYTES with medium layouts must stay strictly within both caps.
    let body = "overflow pool payload ".repeat(24);
    let mut overflow_shapes = Vec::new();
    for i in 0..(RECYCLE_POOL_MAX_SLOTS + 16) {
        let s = format!("pool_ov_{i:03} {body}");
        overflow_shapes.push(crate::shape_key(&s, &[], style, 1.0, false, &[]));
        drop(text.layout_rich(&s, &[], style, 1.0, Some(400.0)));
    }
    text.end_commit();
    for &sk in &overflow_shapes {
        text.supersede(sk);
    }
    text.end_commit();
    assert!(
        text.layouts.recycled_total_slots() <= RECYCLE_POOL_MAX_SLOTS,
        "combined recycled slots {} exceeded cap {}",
        text.layouts.recycled_total_slots(),
        RECYCLE_POOL_MAX_SLOTS,
    );
    assert!(
        text.layouts.recycled_gauge_bytes() <= RECYCLE_POOL_MAX_BYTES,
        "recycled bytes {} exceeded cap {}",
        text.layouts.recycled_gauge_bytes(),
        RECYCLE_POOL_MAX_BYTES,
    );
}

#[test]
fn evicted_paragraph_layouts_recycle_inner_broken_buffers_without_double_counting() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    // 6 lines (<= LAZY_MIN = 8) shape eagerly into 6 owned inner `Rc<BrokenParagraph>` buffers.
    let doc = (0..6)
        .map(|i| format!("let line_{i} = compute_value({i});"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut spec = crate::TextInput::plain(&doc, &[], style);
    spec.by_paragraph = true;
    spec.by_line = true;

    let tl = text.layout_text(&spec, false, 1.0, Some(480.0), crate::Alignment::Start, None);
    let shape = tl.content_key().expect("ParagraphLayout content key");
    let crate::TextLayout::Paragraphs(pl) = tl else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl.paragraphs.len(), 6);
    assert!(pl.paragraphs.iter().all(|p| p.is_shaped()));
    drop(pl);
    text.end_commit();
    assert_eq!(text.paragraphs.len(), 1);
    assert_eq!(text.layouts.recycled_count(), 0);

    // Supersede the paragraph layout and end commit: its 6 inner `BrokenParagraph` buffers recycle.
    text.supersede(shape);
    text.end_commit();
    assert_eq!(text.paragraphs.len(), 0);
    assert_eq!(text.paragraphs.total_bytes(), 0);
    assert_eq!(text.paragraphs.gauge_bytes(), text.paragraphs.map_bytes());
    assert_eq!(
        text.layouts.recycled_count(),
        6,
        "evicted single-owner ParagraphLayout must recycle its shaped inner BrokenParagraph buffers",
    );
    assert!(text.layouts.recycled_gauge_bytes() > 0);

    // A subsequent layout of matching size consumes one recycled inner buffer from the pool.
    let _reused = text.layout_rich("let next_line = compute_value(9);", &[], style, 1.0, Some(480.0));
    assert_eq!(
        text.layouts.recycled_count(),
        5,
        "new layout must reuse recycled ParagraphLayout inner buffer",
    );
}

#[test]
fn shared_stale_budget_lets_paragraphs_exceed_old_silo_and_slru_resists_one_shot_scans() {
    use super::super::{Cache, Entry, STALE_BYTES, SlruScratch, evict_to};

    // 1. Unit-level 2-segment SLRU scan resistance + protected overflow demotion.
    let mut cache: Cache<u32> = Cache::default();
    let unit_cost = Entry::new(0u32, 0, 200, 0).cost as usize;
    // Budget holds ~10 entries plus map_bytes: 80% protected cap (~8), >= 20% probationary (~2).
    let entry_cap = 10 * unit_cost;
    for k in 0..5u64 {
        let mut e = Entry::new(k as u32, 0, 200, k);
        e.touch(1); // Re-hit in commit 1 -> promoted to protected segment (50% of budget).
        cache.insert(k, e);
    }
    // One-shot scan: 15 distinct probationary entries across commits 2..17 (never re-hit).
    for i in 0..15u64 {
        let k = 100 + i;
        cache.insert(k, Entry::new(k as u32, 2 + i as u32, 200, k));
    }
    let budget = entry_cap + cache.map_bytes();
    let mut scratch = SlruScratch::default();
    evict_to(&mut cache, 20, budget, &mut scratch);

    for k in 0..5u64 {
        assert!(
            cache.contains_key(&k),
            "promoted warm key {k} must survive one-shot scan under SLRU",
        );
        assert!(cache.get(&k).unwrap().is_promoted());
    }
    // Newest scan entries fill the remaining 50% while oldest scan entries evict.
    assert!(cache.contains_key(&114), "newest probationary scan entry survives");
    assert!(!cache.contains_key(&100), "oldest probationary scan entry evicts first");
    assert!(cache.heap_bytes() <= budget, "heap {} exceeded budget {budget}", cache.heap_bytes());

    // Protected overflow (> 80% cap): oldest protected entries demote into probationary so new
    // probationary entries still get their >= 20% foothold.
    let mut ov: Cache<u32> = Cache::default();
    for k in 0..10u64 {
        let mut e = Entry::new(k as u32, 0, 200, k);
        e.touch(1 + k as u32); // 10 promoted entries (ages 20..11 at g=21), exceeds 80% cap (8).
        ov.insert(k, e);
    }
    // 2 fresh probationary entries at age 1.
    ov.insert(50, Entry::new(50, 20, 200, 50));
    ov.insert(51, Entry::new(51, 20, 200, 51));
    let ov_budget = 10 * unit_cost + ov.map_bytes();
    evict_to(&mut ov, 21, ov_budget, &mut scratch);
    assert!(ov.contains_key(&50) && ov.contains_key(&51), "fresh probationary entries keep >=20% window");
    assert!(ov.contains_key(&9), "newest promoted entry stays protected");
    assert!(!ov.contains_key(&0), "oldest promoted entry overflows protected cap and evicts");
    assert!(ov.heap_bytes() <= ov_budget);

    // 2. End-to-end TextSystem: paragraphs share STALE_BYTES (no 512 KiB silo thrash!).
    let mut text = TextSystem::default();
    let mut scratch = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let g = text.generation;
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let (target_entries, old_silo) = (45u64, 512usize << 10); // ~935 KiB > old 512 KiB silo
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let (target_entries, old_silo) = (8u64, 96usize << 10); // ~166 KiB > old 96 KiB silo
    for i in 0..target_entries {
        let s = format!("para {i}\nline two");
        let mut spec = crate::TextInput::plain(&s, &[], style);
        spec.by_paragraph = true;
        let crate::TextLayout::Paragraphs(p) =
            scratch.layout_text(&spec, true, 1.0, Some(240.0), crate::Alignment::Start, None)
        else {
            unreachable!();
        };
        text.paragraphs.insert(i + 1, Entry::new(p, g, 500, 0));
    }
    drop(scratch);
    text.end_commit();
    text.end_commit();
    assert_eq!(
        text.paragraphs.len(),
        target_entries as usize,
        "paragraphs must share STALE_BYTES instead of thrashing at old silo cap",
    );
    assert!(
        text.paragraphs.heap_bytes() > old_silo && text.paragraphs.heap_bytes() <= STALE_BYTES,
        "paragraphs heap {} must exceed old silo {old_silo} while staying <= STALE_BYTES ({STALE_BYTES})",
        text.paragraphs.heap_bytes(),
    );
}
#[test]
fn paragraph_eviction_preserves_shared_ids_keeps_recycled_cap_and_preserves_promoted_on_fill() {
    use super::super::{Cache, Entry, SlruScratch, evict_to};

    // (P2 #4) Evicting an older ParagraphLayout whose unchanged lines are shared by an edited
    // ParagraphLayout must NOT forget LayoutId for those shared lines, while recycling the 1
    // exclusively owned old line.
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc0 = (0..6)
        .map(|i| format!("let shared_{i} = value({i});"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut spec0 = crate::TextInput::plain(&doc0, &[], style);
    spec0.by_paragraph = true;
    spec0.by_line = true;
    let tl0 = text.layout_text(&spec0, false, 1.0, Some(480.0), crate::Alignment::Start, None);
    let shape0 = tl0.content_key().expect("doc0 content key");
    let crate::TextLayout::Paragraphs(pl0) = &tl0 else {
        panic!("expected ParagraphLayout");
    };
    let shared_ids: Vec<_> = pl0.paragraphs[..5]
        .iter()
        .map(|p| text.layout_id(&p.layout).expect("initial LayoutId"))
        .collect();
    text.end_commit();

    // Edit only line 5; lines 0..5 reuse their Rc<BrokenParagraph> from pl0.
    let doc1 = (0..6)
        .map(|i| {
            if i == 5 {
                "let edited_5 = value(99);".to_owned()
            } else {
                format!("let shared_{i} = value({i});")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut spec1 = crate::TextInput::plain(&doc1, &[], style);
    spec1.by_paragraph = true;
    spec1.by_line = true;
    let tl1 = text.layout_text(
        &spec1,
        false,
        1.0,
        Some(480.0),
        crate::Alignment::Start,
        Some(&tl0),
    );
    drop(tl0);
    text.supersede(shape0);
    text.end_commit();

    let crate::TextLayout::Paragraphs(pl1) = &tl1 else {
        panic!("expected ParagraphLayout");
    };
    for (idx, &expected_id) in shared_ids.iter().enumerate() {
        assert_eq!(
            text.layout_id(&pl1.paragraphs[idx].layout),
            Some(expected_id),
            "evicting old ParagraphLayout must preserve LayoutId on shared inner line {idx}",
        );
    }
    assert_eq!(
        text.layouts.recycled_count(),
        1,
        "only the 1 exclusively owned edited line should recycle",
    );
    drop(tl1);

    // (P2 #5a) In-place rebreak must preserve the recycled buffer's retained capacity estimate.
    let mut ts = TextSystem::default();
    let big = "Long streaming paragraph content ".repeat(160); // > 64 KiB real heap bytes
    let big_shape = crate::shape_key(&big, &[], style, 1.0, false, &[]);
    let big_layout = ts.layout_rich(&big, &[], style, 1.0, Some(400.0));
    ts.glyphs_in_lines_cached(&big_layout, 0..1, [0.0, 0.0], 1.0, false, &mut Vec::new());
    drop(big_layout);
    ts.end_commit();
    ts.supersede(big_shape);
    ts.end_commit();
    let big_cap = ts.layouts.recycled_gauge_bytes();
    assert!(big_cap > 64 * 1024);

    let med = "Medium streaming paragraph content ".repeat(70); // reuses big_cap
    drop(ts.layout_rich(&med, &[], style, 1.0, None));
    assert!(ts.layouts.total_bytes() as usize >= big_cap);
    // In-place rebreak from MaxContent (None) to Definite(320.0) keeps retained capacity >= big_cap.
    drop(ts.layout_rich(&med, &[], style, 1.0, Some(320.0)));
    assert!(
        ts.layouts.total_bytes() as usize >= big_cap,
        "in-place rebreak must preserve recycled buffer capacity estimate (>= {big_cap}, got {})",
        ts.layouts.total_bytes(),
    );

    // (P2 #5b) Keep::Owned ParagraphLayout line reusing a larger pooled buffer carries retained
    // capacity back into LayoutPool when evicted.
    let mut owned_ts = TextSystem::default();
    let seed = "Seeded medium line content ".repeat(25); // > 8 KiB real heap bytes
    let seed_shape = crate::shape_key(&seed, &[], style, 1.0, false, &[]);
    let seed_layout = owned_ts.layout_rich(&seed, &[], style, 1.0, Some(480.0));
    owned_ts.glyphs_in_lines_cached(&seed_layout, 0..1, [0.0, 0.0], 1.0, false, &mut Vec::new());
    drop(seed_layout);
    owned_ts.end_commit();
    owned_ts.supersede(seed_shape);
    owned_ts.end_commit();
    let seed_cap = owned_ts.layouts.recycled_gauge_bytes();
    assert!(seed_cap > 8 * 1024);

    let short_para = "short_a\nshort_b";
    let mut p_spec = crate::TextInput::plain(short_para, &[], style);
    p_spec.by_paragraph = true;
    p_spec.by_line = true;
    let p_tl = owned_ts.layout_text(&p_spec, false, 1.0, Some(480.0), crate::Alignment::Start, None);
    let p_shape = p_tl.content_key().expect("para shape");
    assert_eq!(owned_ts.layouts.recycled_count(), 0, "short Keep::Owned line consumed pooled buffer");
    drop(p_tl);
    owned_ts.end_commit();
    owned_ts.supersede(p_shape);
    owned_ts.end_commit();
    assert!(
        owned_ts.layouts.recycled_gauge_bytes() >= seed_cap,
        "recycled Keep::Owned line must preserve retained capacity >= {seed_cap}, got {}",
        owned_ts.layouts.recycled_gauge_bytes(),
    );

    // (P2 #6a) Unused protected headroom (entry_budget - prot_used) goes to probationary.
    let mut headroom: Cache<u32> = Cache::default();
    assert_eq!(Entry::new(0u32, 0, 200, 0).cost, 9_280);
    // 2 promoted entries of 9,280 B each = 18,560 B; budget = 17,000 B -> prot_cap = 13,600 B
    // fits 1 promoted (9,280 B), leaving 7,720 B for probationary (> 3,400 B if prot_cap were used).
    let mut p0 = Entry::new(0, 0, 200, 0);
    p0.touch(2);
    let mut p1 = Entry::new(1, 0, 200, 1);
    p1.touch(1);
    headroom.insert(0, p0);
    headroom.insert(1, p1);
    // Probationary entry costing 6,280 B (125 * 40 + 1280) fits in 7,720 B but NOT in 3,400 B!
    headroom.insert(10, Entry::new(10, 3, 125, 10));
    let h_budget = 17_000 + headroom.map_bytes();
    evict_to(&mut headroom, 5, h_budget, &mut SlruScratch::default());
    assert!(headroom.contains_key(&0), "newest promoted entry stays protected");
    assert!(
        headroom.contains_key(&10),
        "probationary entry must receive unused protected headroom (entry_budget - prot_used)",
    );
    assert!(headroom.heap_bytes() <= h_budget);

    // (P2 #6b) fill_paragraphs preserves PROMOTED_BIT when replacing a partially filled entry.
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");
    let mut fill_ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let doc30: String = (0..30).map(|i| format!("let fill_line_{i:02} = {i};")).collect::<Vec<_>>().join("\n");
    let mut f_spec = crate::TextInput::plain(&doc30, &[], style);
    f_spec.by_paragraph = true;
    f_spec.by_line = true;
    let _ = fill_ts.layout_text(&f_spec, false, 1.0, Some(480.0), crate::Alignment::Start, None);
    fill_ts.end_commit();
    // Re-hit in next commit to promote the waiting ParagraphLayout entry.
    let tl_warm = fill_ts.layout_text(&f_spec, false, 1.0, Some(480.0), crate::Alignment::Start, None);
    let crate::TextLayout::Paragraphs(pl_warm) = tl_warm else {
        panic!("expected ParagraphLayout");
    };
    assert!(pl_warm.waiting());
    assert!(fill_ts.paragraphs.values().next().unwrap().is_promoted());
    let (partial, _) = fill_ts
        .fill_paragraphs(&pl_warm, std::time::Duration::MAX, (0.0, 40.0), 0.0)
        .expect("partial fill");
    assert!(partial.waiting(), "only top rows filled");
    assert!(
        fill_ts.paragraphs.values().next().unwrap().is_promoted(),
        "fill_paragraphs must preserve PROMOTED_BIT on partial-fill replacement",
    );
}

#[test]
fn idle_rest_held_only_evicts_unheld_commit_probes_while_keeping_live_node_rcs() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: one visible wrapped layout (Rc held by a node), an unreferenced MaxContent width
    // probe, and an overscan layout whose Rc was dropped before idle rest.
    let wrapped = "Visible wrapped paragraph that spans multiple lines at narrow width for probing";
    let visible = text.layout_rich(wrapped, &[], style, 1.0, Some(120.0));
    drop(text.layout_rich(wrapped, &[], style, 1.0, None));
    drop(text.layout_rich("Deferred overscan row", &[], style, 1.0, Some(300.0)));
    text.end_commit();
    assert_eq!(text.cached_layout_count(), 3);

    // Standalone rest() keeps last-commit entries; runtime rest_held_only() keeps only Rc > 1.
    text.rest();
    assert_eq!(text.cached_layout_count(), 3);
    text.rest_held_only();
    assert_eq!(
        text.cached_layout_count(),
        1,
        "rest_held_only must retain live held Rc layouts and evict unheld probes/overscan",
    );
    assert!(text.layouts.values().any(|e| std::rc::Rc::ptr_eq(&e.value, &visible)));
    drop(visible);
}
