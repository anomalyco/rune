#![forbid(unsafe_code)]

use std::sync::Arc;

use super::super::LAYOUTS_GAUGE;
use super::super::evict::PROB_MAX_AGE_COMMITS;
use super::super::tracker::shaped_heap_bytes;
use super::{CULLED_SHAPE_ACTIVE_SOFT_BYTES, CULLED_SHAPE_MAX_BYTES, CULLED_SHAPE_MAX_ENTRIES};
use crate::{Alignment, FontConfig, Keep, TextInput, TextLayout, TextStyle, TextSystem, shape_key};

fn isolated_text_system() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(false),
    )
}

#[test]
fn park_and_rebreak_1000_rows_zero_reshapes_and_exact_layouts_gauge() {
    let mut ts = isolated_text_system();
    let style = TextStyle::new(13.0, 400.0);
    let rows: Vec<String> = (0..1_000usize)
        .map(|i| format!("row {i:04} steady harbor"))
        .collect();

    assert!(!ts.layouts.culled_shapes_allocated());
    assert_eq!(ts.layouts.culled_shapes_len(), 0);
    assert_eq!(ts.layouts.culled_shapes_bytes(), 0);

    let mut laid = Vec::with_capacity(rows.len());
    let mut expected_stage1 = 0usize;
    for s in &rows {
        let l = ts.layout_rich(s, &[], style, 1.0, Some(400.0));
        assert_ne!(l.cache_shape_key.get(), 0);
        expected_stage1 += shaped_heap_bytes(&l.shaped);
        laid.push(l);
    }
    let shaped_after_pass1 = ts.shaped;
    assert!(shaped_after_pass1 >= 1_000);
    assert!(
        expected_stage1 < CULLED_SHAPE_MAX_BYTES,
        "1000 short Stage-1 paragraphs ({expected_stage1} B) must fit inside cap ({CULLED_SHAPE_MAX_BYTES} B)",
    );

    // Park every row as it scrolls offscreen (dropping the caller's Rc).
    for l in laid {
        ts.park_culled_layout(TextLayout::Single(l));
    }
    assert_eq!(ts.layouts.culled_shapes_len(), 1_000);

    // Cache hit removes any duplicate parked entry; re-parking the same Arc refreshes LRU.
    let dup = ts.layout_rich(&rows[0], &[], style, 1.0, Some(400.0));
    assert_eq!(ts.layouts.culled_shapes_len(), 999);
    let dup_sk = dup.cache_shape_key.get();
    let dup_shaped = Arc::clone(&dup.shaped);
    ts.park_culled_layout(TextLayout::Single(dup));
    ts.layouts.park_culled_shape(dup_sk, dup_shaped);
    assert_eq!(ts.layouts.culled_shapes_len(), 1_000);

    // Age out all 1,000 unreferenced probationary entries from `ts.layouts`.
    for _ in 0..=(PROB_MAX_AGE_COMMITS + 2) {
        ts.end_commit();
    }
    assert_eq!(
        ts.layouts.len(),
        0,
        "all unreferenced probationary layouts must evict from layouts cache",
    );
    assert_eq!(
        ts.layouts.culled_shapes_len(),
        1_000,
        "all 1,000 parked Stage-1 shapes must survive layouts SLRU eviction",
    );

    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.layouts.tracked_active_bytes(),
            expected_stage1,
            "LayoutTracker active bytes must match exact deduplicated Stage-1 footprint",
        );
        assert_eq!(ts.layouts.detached_gauge_bytes(), 0);
        assert_eq!(
            ts.layouts.culled_shapes_bytes(),
            expected_stage1 + ts.layouts.culled_shapes_map_bytes(),
        );
        let accounted = ts.layouts.gauge_bytes()
            + ts.layouts.culled_shapes_map_bytes()
            + ts.layouts.recycled_gauge_bytes();
        assert!(
            LAYOUTS_GAUGE.get() >= accounted as i64,
            "LAYOUTS_GAUGE ({}) must cover layouts + culled map + recycled ({accounted})",
            LAYOUTS_GAUGE.get(),
        );
    }

    // Re-request every row: move-on-hit re-breaks Stage-2 with zero reshapes.
    let rebroken_before = ts.rebroken;
    let mut laid2 = Vec::with_capacity(rows.len());
    for s in &rows {
        laid2.push(ts.layout_rich(s, &[], style, 1.0, Some(400.0)));
    }
    assert_eq!(
        ts.shaped, shaped_after_pass1,
        "re-laying out 1,000 parked rows must perform 0 reshapes",
    );
    assert_eq!(
        ts.rebroken,
        rebroken_before + 1_000,
        "every parked row must re-break from CulledShapeCache",
    );
    assert_eq!(
        ts.layouts.culled_shapes_len(),
        0,
        "take-on-hit must drain all consumed entries from CulledShapeCache",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(ts.layouts.gauge_bytes(), ts.layouts.heap_bytes());
        assert_eq!(ts.layouts.detached_gauge_bytes(), 0);
    }

    // Park again and verify `rest()` releases `CulledShapeCache` back to `None` (`0 B`).
    for l in laid2.drain(..16) {
        ts.park_culled_layout(TextLayout::Single(l));
    }
    assert_eq!(ts.layouts.culled_shapes_len(), 16);
    ts.rest();
    assert!(!ts.layouts.culled_shapes_allocated());
    assert_eq!(ts.layouts.culled_shapes_len(), 0);
    assert_eq!(ts.layouts.culled_shapes_bytes(), 0);
    assert_eq!(ts.layouts.culled_shapes_map_bytes(), 0);
    drop(laid2);
}

#[test]
fn secret_live_superseded_and_lru_cap_enforced() {
    let mut ts = isolated_text_system();
    let style = TextStyle::new(13.0, 400.0);

    // 1. Keep::Secret must never be parked or recycled into LayoutPool.
    let secret = ts.layout_input(
        &TextInput::plain("top secret password", &[], style),
        1.0,
        Some(300.0),
        Alignment::Start,
        Keep::Secret,
    );
    assert_eq!(secret.cache_shape_key.get(), 0);
    ts.park_culled_layout(TextLayout::Single(secret));
    assert!(!ts.layouts.culled_shapes_allocated());
    assert_eq!(ts.layouts.recycled_count(), 0);

    // 2. Redacted specs must never be parked or recycled.
    let mut redacted_in = TextInput::plain("redacted token", &[], style);
    redacted_in.redacted = true;
    let redacted = ts.layout_for_spec(&redacted_in, 1.0, Some(300.0), Alignment::Start);
    assert_eq!(redacted.cache_shape_key.get(), 0);
    ts.park_culled_layout(TextLayout::Single(redacted));
    assert!(!ts.layouts.culled_shapes_allocated());
    assert_eq!(ts.layouts.recycled_count(), 0);

    // 3. `layout_live` stays unstamped on misses, warm unconstrained hits, and single-line
    //    cross-width hits without clearing the shared cached paragraph's `cache_shape_key`.
    let live = ts.layout_live("12:34:56.789", style, 1.0);
    assert_eq!(live.cache_shape_key.get(), 0);
    ts.park_culled_layout(TextLayout::Single(live));
    assert!(!ts.layouts.culled_shapes_allocated());

    let cached_unconstrained = ts.layout_rich("shared live label", &[], style, 1.0, None);
    let cached_sk = cached_unconstrained.cache_shape_key.get();
    assert_ne!(cached_sk, 0);
    let live_warm = ts.layout_live("shared live label", style, 1.0);
    assert_eq!(live_warm.cache_shape_key.get(), 0);
    assert_eq!(cached_unconstrained.cache_shape_key.get(), cached_sk);
    ts.park_culled_layout(TextLayout::Single(live_warm));
    assert!(!ts.layouts.culled_shapes_allocated());
    drop(cached_unconstrained);

    let cached_wide = ts.layout_rich("shared wide label", &[], style, 1.0, Some(320.0));
    let wide_sk = cached_wide.cache_shape_key.get();
    assert_ne!(wide_sk, 0);
    let live_cross = ts.layout_live("shared wide label", style, 1.0);
    assert_eq!(live_cross.cache_shape_key.get(), 0);
    assert_eq!(cached_wide.cache_shape_key.get(), wide_sk);
    ts.park_culled_layout(TextLayout::Single(live_cross));
    assert!(!ts.layouts.culled_shapes_allocated());
    drop(cached_wide);

    // 4. `layout_grid_spec` entries stay unstamped and never enter CulledShapeCache.
    let grid = ts.layout_grid_spec(
        &TextInput::plain("grid cell text", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    assert_eq!(grid.cache_shape_key.get(), 0);
    ts.park_culled_layout(TextLayout::Single(grid));
    assert!(!ts.layouts.culled_shapes_allocated());

    // 5. `supersede()` + `end_commit()` removes parked entry and drops allocation when empty.
    let text_sup = "superseded row alpha";
    let sup_layout = ts.layout_rich(text_sup, &[], style, 1.0, Some(300.0));
    let raw_sk = shape_key(text_sup, &[], style, 1.0, false, &[]);
    assert_ne!(sup_layout.cache_shape_key.get(), 0);
    ts.park_culled_layout(TextLayout::Single(sup_layout));
    assert_eq!(ts.layouts.culled_shapes_len(), 1);
    ts.supersede(raw_sk);
    ts.end_commit();
    assert_eq!(ts.layouts.culled_shapes_len(), 0);
    assert!(!ts.layouts.culled_shapes_allocated());

    // 6. `trim_after_view_close()` (ColdTrim) and `drop_shaped()` clear completely to `None`.
    let sample = ts.layout_rich("steady sample paragraph", &[], style, 1.0, Some(300.0));
    let sample_shaped = Arc::clone(&sample.shaped);
    ts.park_culled_layout(TextLayout::Single(sample));
    assert_eq!(ts.layouts.culled_shapes_len(), 1);
    ts.trim_after_view_close();
    assert!(!ts.layouts.culled_shapes_allocated());

    ts.layouts.park_culled_shape(42, Arc::clone(&sample_shaped));
    assert_eq!(ts.layouts.culled_shapes_len(), 1);
    ts.drop_shaped();
    assert!(!ts.layouts.culled_shapes_allocated());

    // 7. LRU cap (entries and bytes) evicts oldest entries first and retains newest.
    let total = (CULLED_SHAPE_MAX_ENTRIES as u64) + 64;
    for k in 1..=total {
        ts.layouts.park_culled_shape(k, Arc::clone(&sample_shaped));
    }
    assert!(ts.layouts.culled_shapes_len() <= CULLED_SHAPE_MAX_ENTRIES);
    assert!(ts.layouts.culled_shapes_bytes() <= CULLED_SHAPE_MAX_BYTES);
    assert!(
        ts.layouts.take_culled_shape(1).is_none(),
        "oldest LRU entry must have been evicted",
    );
    assert!(
        ts.layouts.take_culled_shape(total).is_some(),
        "newest LRU entry must be retained",
    );

    // 8. `ActiveSoft` (`trim_unused`) enforces `CULLED_SHAPE_ACTIVE_SOFT_BYTES`.
    ts.trim_unused();
    assert!(ts.layouts.culled_shapes_bytes() <= CULLED_SHAPE_ACTIVE_SOFT_BYTES);

    // 9. `rest_held_only()` clears to `None` and releases `sample_shaped` from tracker.
    drop(sample_shaped);
    ts.rest_held_only();
    assert!(!ts.layouts.culled_shapes_allocated());
    assert_eq!(ts.layouts.culled_shapes_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.layouts.detached_gauge_bytes(), 0);
    }
}
