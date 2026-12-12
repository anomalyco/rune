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
    let stale_count = 80usize;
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
        assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));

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
        assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));

        // Dropping the external Rc lets the next trim_unused reclaim the aged entry too.
        drop(held);
        text.trim_unused();
        assert_eq!(text.cached_layout_count(), 1);

        // An oversized shape (> 16 KiB) puts `layout_cx_scratch` into `Oversized`; desktop
        // `trim_unused()` still resets `layout_cx` back to `Normal` so multi-MiB scratch drops.
        let huge = "x".repeat(super::super::evict::LAYOUT_CX_RESET_TEXT_BYTES + 256);
        drop(text.layout_rich(&huge, &[], style, 1.0, Some(400.0)));
        assert_ne!(
            text.layout_cx_scratch,
            super::super::LayoutCxScratch::Normal
        );
        text.trim_unused();
        assert_eq!(
            text.layout_cx_scratch,
            super::super::LayoutCxScratch::Normal,
            "desktop trim_unused must reset oversized layout_cx scratch",
        );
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
        assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));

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

    // Trigger oversized parley::LayoutContext scratch (>16 KiB) in Commit 2, then Commit 3 with
    // only the current caption so the oversized layout is stale and scratch is still Oversized.
    let huge = "x".repeat(super::super::evict::LAYOUT_CX_RESET_TEXT_BYTES + 256);
    drop(text.layout_rich(&huge, &[], style, 1.0, Some(600.0)));
    text.touch_kept_layouts();
    text.end_commit();
    drop(text.layout_rich("Current mounted caption", &[], style, 1.0, Some(400.0)));
    text.touch_kept_layouts();
    text.end_commit();
    assert_ne!(
        text.layout_cx_scratch,
        super::super::LayoutCxScratch::Normal,
        "oversized shape must arm LayoutCxScratch::Oversized before cold trim",
    );

    // Explicit post-close cold trim reclaims stale layouts down to <= 512 KiB (0 on mobile/web)
    // and resets oversized LayoutContext scratch immediately while keeping held + current intact.
    text.trim_after_view_close();

    assert_eq!(
        text.layout_cx_scratch,
        super::super::LayoutCxScratch::Normal,
        "trim_after_view_close must reset oversized LayoutContext scratch",
    );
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
    assert!(text.shapes.values().all(|k| text.layouts.contains_key(k)));
}

#[test]
fn active_soft_clears_layout_hints_and_aux_caches_attribute_to_caches_gauge() {
    assert_eq!(super::super::PROBE_BYTES, 128 << 10);

    let mut text = TextSystem::default();
    let style = TextStyle {
        features: "'tnum' 1",
        ..TextStyle::new(14.0, 400.0)
    };
    assert_eq!(text.shapes.gauge_bytes(), 0);
    assert_eq!(text.family_stacks.gauge_bytes(), 0);
    assert_eq!(text.feature_cache.gauge_bytes(), 0);

    let _ = text.content_widths("Probe hint text for active soft trim", &[], style);
    assert!(text.layouts.has_hints(), "content_widths populates LayoutHints");
    let _ = text.layout_rich("0123456789 shaped label", &[], style, 1.0, Some(240.0));
    text.end_commit();

    if procwatch::gauges_enabled() {
        assert_eq!(text.shapes.gauge_bytes(), text.shapes.map_bytes());
        assert!(text.shapes.gauge_bytes() > 0);
        assert_eq!(text.family_stacks.gauge_bytes(), text.family_stacks.heap_bytes());
        assert!(text.family_stacks.gauge_bytes() > 0);
        assert_eq!(text.feature_cache.gauge_bytes(), text.feature_cache.heap_bytes());
        assert!(text.feature_cache.gauge_bytes() > 0);
        let aux_sum = text.shapes.gauge_bytes()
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
    assert_eq!(text.shapes.gauge_bytes(), 0);
}

#[test]
fn evict_to_shrinks_oversized_sparse_table_after_large_to_small_transition() {
    use super::super::{Cache, Entry, evict_to};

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
    evict_to(&mut cache, 1, budget);
    assert_eq!(cache.len(), 1);
    assert!(cache.contains_key(&10_000));
    assert!(
        cache.map_bytes() < budget,
        "sparse table must shrink below budget after large-to-small eviction: {}",
        cache.map_bytes(),
    );

    // Next commit keeps commit 1's small entry warm inside `budget`.
    cache.insert(10_001, Entry::new(2, 2, 16, 10_001));
    evict_to(&mut cache, 2, budget);
    assert_eq!(cache.len(), 2, "previous small entry must stay warm once table shrunk");
    assert!(cache.contains_key(&10_000));
    assert!(cache.contains_key(&10_001));
}
#[test]
fn parley_layout_recycle_pool_accounts_gauge_and_clears_on_trim_and_rest() {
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

    // Commit 1: supersede `s0` while shaping `s1`; end_commit recycles `s0`'s Layout<Ink>.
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

    // Commit 2: shaping `s2` consumes the recycled Layout<Ink> buffer and produces identical
    // metrics to a cold TextSystem.
    let s2 = format!("{s1} and token two");
    let l2 = text.layout_rich(&s2, &[], style, 1.0, Some(360.0));
    assert_eq!(text.layouts.recycled_count(), 0, "cold shape must consume pooled Layout<Ink>");
    assert_eq!(text.layouts.recycled_gauge_bytes(), 0);

    let mut cold = TextSystem::default();
    let reference = cold.layout_rich(&s2, &[], style, 1.0, Some(360.0));
    assert_eq!(l2.len(), reference.len());
    assert_eq!(l2.width().to_bits(), reference.width().to_bits());
    assert_eq!(l2.height().to_bits(), reference.height().to_bits());

    // Advance commit so both `s1` and `s2` are prior-commit entries, then supersede both to fill
    // the 2-slot recycle pool and verify `trim_unused` and `rest` clear it.
    drop(l2);
    text.end_commit();
    let shape2 = crate::shape_key(&s2, &[], style, 1.0, false, &[]);
    text.supersede(shape1);
    text.supersede(shape2);
    text.end_commit();
    assert_eq!(text.layouts.recycled_count(), 2, "recycle pool caps at 2 slots");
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

    // Populate a warm baseline of layouts, then supersede them one per commit below threshold.
    let total = SHAPES_RETAIN_DEBT + 8;
    let shapes: Vec<u64> = (0..total)
        .map(|i| {
            let s = format!("streaming line {i} with steady content");
            drop(text.layout_rich(&s, &[], style, 1.0, Some(300.0)));
            crate::shape_key(&s, &[], style, 1.0, false, &[])
        })
        .collect();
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
        text.shapes.values().all(|k| text.layouts.contains_key(k)),
        "shapes must stay free of dangling keys even before full retain_shapes flush",
    );

    // Crossing SHAPES_RETAIN_DEBT flushes retain_shapes once and resets debt to 0.
    text.supersede(shapes[SHAPES_RETAIN_DEBT - 1]);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 1, "reaching SHAPES_RETAIN_DEBT must flush retain_shapes");
    assert_eq!(text.shapes.evict_debt(), 0);

    // A single eviction followed by trim_unused flushes immediately.
    text.supersede(shapes[SHAPES_RETAIN_DEBT]);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 0);
    assert_eq!(text.shapes.evict_debt(), 1);
    text.trim_unused();
    assert_eq!(take_shapes_retains(), 1, "trim_unused must flush pending shapes evict debt");
    assert_eq!(text.shapes.evict_debt(), 0);
}

#[test]
fn flushing_evict_debt_repoints_surviving_repeat_probe_and_pool_rejects_oversized_mismatch() {
    use parley::Alignment;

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
    assert!(text.shapes.evict_debt() > 0);
    drop(probe);

    // Flushing debt via trim_unused repoints shapes[sk] to the surviving repeat probe.
    text.trim_unused();
    assert_eq!(text.shapes.evict_debt(), 0);
    assert!(
        text.shapes.contains_key(&sk),
        "flushing evict_debt must repoint surviving repeat probe even when retain removes 0 entries",
    );
    let shaped_before = text.shaped;
    let rebroken = text.layout_for_spec(&spec, 1.0, Some(160.0), Alignment::Start);
    assert_eq!(text.shaped, shaped_before, "repointed repeat probe must re-break with 0 reshapes");
    assert!(rebroken.len() > 1);
    drop(rebroken);

    // 2. Disproportionate buffer rejection (cap > 4 * est.max(4096)) and retained capacity carryover.
    let mut ts = TextSystem::default();
    let big = "Long streaming paragraph content ".repeat(100); // ~3,300 B -> ~133 KB est
    let big_shape = crate::shape_key(&big, &[], style, 1.0, false, &[]);
    drop(ts.layout_rich(&big, &[], style, 1.0, Some(400.0)));
    ts.end_commit();
    ts.supersede(big_shape);
    ts.end_commit();
    assert_eq!(ts.layouts.recycled_count(), 1);
    let big_cap = ts.layouts.recycled_gauge_bytes();
    assert!(big_cap > 64 * 1024);

    // A tiny 12-byte label (4 * max(est, 4096) = 16 KiB << 133 KiB) must NOT hijack the big buffer.
    drop(ts.layout_rich("tiny label!!", &[], style, 1.0, None));
    assert_eq!(
        ts.layouts.recycled_count(),
        1,
        "tiny label must reject disproportionate pooled buffer and leave it for big paragraphs",
    );

    // A moderately sized paragraph (~45 KB est, so 4 * 45 KB = 180 KB >= 133 KB) DOES reuse the
    // big buffer and carries forward its true retained capacity estimate (>= big_cap).
    let med = "Medium streaming paragraph content ".repeat(32);
    let med_layout = ts.layout_rich(&med, &[], style, 1.0, Some(400.0));
    assert_eq!(ts.layouts.recycled_count(), 0, "proportionate paragraph must reuse pooled buffer");
    assert!(
        ts.layouts.total_bytes() as usize >= big_cap,
        "cached entry must carry forward the recycled buffer's retained capacity estimate",
    );
    drop(med_layout);
}
