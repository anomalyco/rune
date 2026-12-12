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
    // inside each target's STALE_BYTES (desktop 2 MiB / mobile+wasm 384 KiB).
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

    // ActiveSoft clears LayoutHints and family_stacks on desktop as well as mobile/web.
    text.trim_unused();
    assert!(!text.layouts.has_hints(), "ActiveSoft must clear LayoutHints on desktop");
    assert_eq!(text.family_stacks.gauge_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert!(text.feature_cache.gauge_bytes() > 0, "soft trim keeps feature cache warm");
    }

    // Idle rest drops feature_cache; release_hidden drops shapes to 0 B.
    text.rest();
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
