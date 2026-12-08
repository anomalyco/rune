//! Baseline "must not change" and bounded-cache tests for `OutlineStore`.

use super::*;
use crate::outline::build::Built;

fn key(glyph: u32) -> Key {
    Key { font: 1, index: 0, glyph, coords: 0, skew: 0, hinted: 0 }
}

fn built_dummy(tag: u32) -> Built {
    // Minimal valid-shaped record: header texel + 1 band entry + 2 curve texels = 4 texels.
    Built {
        texels: vec![[1, 1, 0, 0], [2, 1, 0, 0], [tag, 0, 0, 0], [0, 0, 0, 0]],
        bbox: [0.0, 0.0, 100.0, 100.0],
        upem: 1000.0,
    }
}

#[test]
fn outlines_and_empty_glyphs_cache_and_reset_when_unpinned() {
    let mut store = OutlineStore::default();
    let mut calls = 0usize;

    // Real outline builds once and stays cached.
    let g1 = match store.glyph(key(1), || { calls += 1; Some(built_dummy(42)) }) {
        Found::Outline(g) => g,
        _ => panic!("expected Outline"),
    };
    let g1_again = match store.glyph(key(1), || { calls += 1; Some(built_dummy(99)) }) {
        Found::Outline(g) => g,
        _ => panic!("expected cached Outline"),
    };
    assert_eq!(calls, 1);
    assert_eq!(g1.record, g1_again.record);
    assert_eq!(g1.bbox, g1_again.bbox);

    // Empty glyph (None) caches so repeated lookups do not rebuild.
    assert!(matches!(store.glyph(key(2), || { calls += 1; None }), Found::Empty));
    assert!(matches!(store.glyph(key(2), || { calls += 1; None }), Found::Empty));
    assert_eq!(calls, 2);

    // Limit to 1 row (1024 texels), fill it until Found::Full, then verify pinned vs unpinned begin_frame.
    store.limit_rows(1);
    let mut hit_full = false;
    for i in 10..400u32 {
        if matches!(store.glyph(key(i), || Some(built_dummy(i))), Found::Full) {
            hit_full = true;
            break;
        }
    }
    assert!(hit_full, "store must report Full once row limit is exhausted");
    assert!(!store.begin_frame(true), "pinned frame must not reset full store");
    assert!(store.begin_frame(false), "unpinned frame must reset full store");
    assert!(!store.has_records(), "reset store has no records");
    assert_eq!(store.empty_glyphs, 0);
    assert!(matches!(store.glyph(key(1), || Some(built_dummy(7))), Found::Outline(_)));
}

#[test]
fn failed_none_glyph_lookups_stay_bounded_without_evicting_live_outlines() {
    let mut store = OutlineStore::default();

    // Insert a handful of real GPU outlines first.
    let mut live_records = Vec::new();
    for i in 0..8u32 {
        let Found::Outline(g) = store.glyph(key(i), || Some(built_dummy(i + 1))) else {
            panic!("expected Outline for {i}");
        };
        live_records.push((i, g.record));
    }

    // Flood with far more distinct None lookups than MAX_EMPTY_GLYPHS.
    for i in 0..(MAX_EMPTY_GLYPHS as u32 * 3 + 123) {
        assert!(matches!(store.glyph(key(100_000 + i), || None), Found::Empty));
        assert!(store.empty_glyphs <= MAX_EMPTY_GLYPHS, "empty_glyphs exceeded cap: {}", store.empty_glyphs);
        assert!(store.glyphs.len() <= MAX_GLYPHS, "glyphs.len() exceeded MAX_GLYPHS: {}", store.glyphs.len());
    }

    // None pruning must never set full or invalidate live GPU outlines.
    assert!(!store.full, "pruning None misses must not force a full GPU texture reset");
    for &(i, record) in &live_records {
        let mut rebuilt = false;
        let Found::Outline(g) = store.glyph(key(i), || { rebuilt = true; Some(built_dummy(999)) }) else {
            panic!("live outline {i} disappeared");
        };
        assert!(!rebuilt, "live outline {i} must remain cached");
        assert_eq!(g.record, record);
    }

    // Fresh None lookup after pruning is still cached on repeat.
    let mut misses = 0usize;
    let fresh = key(9_999_999);
    assert!(matches!(store.glyph(fresh, || { misses += 1; None }), Found::Empty));
    assert!(matches!(store.glyph(fresh, || { misses += 1; None }), Found::Empty));
    assert_eq!(misses, 1, "fresh None lookup must still be cached");
}

#[test]
fn total_glyph_entry_cap_stops_unbounded_growth_and_resets_cleanly() {
    let mut store = OutlineStore::default();
    // Fill store up to MAX_GLYPHS using compact 4-texel dummy outlines (32768 * 4 = 131072 texels < 2M budget).
    for i in 0..MAX_GLYPHS as u32 {
        assert!(
            matches!(store.glyph(key(i), || Some(built_dummy(i))), Found::Outline(_)),
            "outline {i} must fit below MAX_GLYPHS"
        );
    }
    assert_eq!(store.glyphs.len(), MAX_GLYPHS);
    let used_before = store.used;

    // A None lookup at MAX_GLYPHS returns Empty without exceeding MAX_GLYPHS.
    assert!(matches!(store.glyph(key(MAX_GLYPHS as u32 + 1), || None), Found::Empty));
    assert_eq!(store.glyphs.len(), MAX_GLYPHS);

    // An Outline lookup at MAX_GLYPHS returns Full without leaking texels, and marks full.
    assert!(matches!(store.glyph(key(MAX_GLYPHS as u32 + 2), || Some(built_dummy(1))), Found::Full));
    assert_eq!(store.used, used_before, "rejected outline at MAX_GLYPHS must not leak texels");
    assert!(store.begin_frame(false), "next unpinned frame resets full store");
    assert_eq!(store.glyphs.len(), 0);
}

#[test]
fn trim_unused_shrinks_post_overflow_outline_texels_and_tables() {
    let mut store = OutlineStore::default();
    let big = Built {
        texels: vec![[1, 0, 0, 0]; WIDTH as usize * 64],
        bbox: [0.0, 0.0, 10.0, 10.0],
        upem: 1000.0,
    };
    for i in 0..4u32 {
        assert!(matches!(
            store.glyph(key(i), || Some(Built { texels: big.texels.clone(), ..big })),
            Found::Outline(_),
        ));
    }
    let peak_cap = store.texels.capacity();
    assert!(peak_cap >= WIDTH as usize * 256);

    // Simulate overflow reset leaving texels allocated at peak capacity with used == 1.
    store.full = true;
    assert!(store.begin_frame(false));
    store.dirty = None;
    store.trim_unused();
    assert_eq!(store.texels.capacity(), 0, "empty post-reset outline store frees texels");
    assert_eq!(store.used, 0);

    // Re-grow, reset, add one tiny glyph, and verify 2x-hysteresis shrink preserves the glyph.
    for i in 0..4u32 {
        assert!(matches!(
            store.glyph(key(10 + i), || Some(Built { texels: big.texels.clone(), ..big })),
            Found::Outline(_),
        ));
    }
    store.full = true;
    assert!(store.begin_frame(false));
    store.dirty = None;
    let Found::Outline(g) = store.glyph(key(99), || Some(built_dummy(7))) else {
        panic!("small glyph must fit after reset");
    };
    let expected = store.texel(g.record);
    store.trim_unused();
    assert!(
        store.texels.capacity() <= 32 * WIDTH as usize * 2,
        "post-reset outline texels shrunk: cap={}",
        store.texels.capacity(),
    );
    assert_eq!(store.texel(g.record), expected);

    // Lowering max_rows + begin_frame clamps pending dirty rows so take_dirty cannot out-of-bounds.
    let mut limited = OutlineStore::default();
    assert!(matches!(
        limited.glyph(key(200), || Some(Built { texels: big.texels.clone(), ..big })),
        Found::Outline(_),
    ));
    limited.limit_rows(16);
    assert!(limited.begin_frame(false));
    if let Some((y0, bytes)) = limited.take_dirty() {
        assert_eq!(y0, 0);
        assert!(bytes.len() <= 16 * WIDTH as usize * 16);
    }
}

#[test]
fn outline_gauge_tracks_texel_capacity_across_grow_and_release() {
    let mut store = OutlineStore::default();
    assert_eq!(store.gauge.bytes(), 0);
    let built = Built { texels: vec![[1, 0, 0, 0]; 16], bbox: [0.0; 4], upem: 1000.0 };
    assert!(matches!(store.glyph(key(900), || Some(built)), Found::Outline(_)));
    let expected = store.texels.capacity() * std::mem::size_of::<[u32; 4]>();
    assert!(expected > 0);
    assert_eq!(store.gauge.bytes(), expected);
    if procwatch::gauges_enabled() {
        assert!(OUTLINE_GAUGE.get() >= expected as i64);
    }

    store.release();
    assert_eq!(store.gauge.bytes(), 0);
}
