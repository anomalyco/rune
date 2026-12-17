use std::rc::Rc;

use crate::Alignment;
use rune_core::tok::Family;

use super::super::{CACHES_GAUGE, LAYOUTS_GAUGE, LayoutTracker};
use super::{
    GRID_COLD_TRIM_BYTES, GRID_COLD_TRIM_ENTRIES, GRID_MAX_BYTES, GRID_MAX_ENTRIES,
    GridLayoutCache,
};
use crate::{FontConfig, BrokenParagraph, TextInput, TextStyle, TextSystem};

const HEBREW: [&str; 27] = [
    "א", "ב", "ג", "ד", "ה", "ו", "ז", "ח", "ט", "י", "ך", "כ", "ל", "ם", "מ", "ן", "נ", "ס", "ע",
    "ף", "פ", "ץ", "צ", "ק", "ר", "ש", "ת",
];

fn isolated_text_system() -> TextSystem {
    TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(false),
    )
}

#[test]
fn grid_layout_cache_reuses_repeated_lines_and_pinned_cells_with_zero_reshapes() {
    let mut ts = isolated_text_system();
    let style = TextStyle {
        family: Family::Named("Menlo"),
        ..TextStyle::new(13.0, 400.0).lh(18.0)
    };
    let lines: Vec<String> = (0..16)
        .map(|i| format!("row-{i:02} | terminal output line"))
        .collect();

    let mut first_line = None;
    let mut first_cell = None;
    for r in 0..50usize {
        let line_input = TextInput::plain(&lines[r % lines.len()], &[], style);
        let l = ts.layout_grid_spec(&line_input, 2.0, None, Alignment::Start);
        assert!(ts.layout_id(&l).is_none());
        if r == 0 {
            first_line = Some(l);
        }
        for c in 0..170usize {
            let cell_input = TextInput::plain(HEBREW[(r + c) % HEBREW.len()], &[], style);
            let cell = ts.layout_grid_spec(&cell_input, 2.0, None, Alignment::Start);
            assert!(ts.layout_id(&cell).is_none());
            if r == 0 && c == 0 {
                first_cell = Some(cell);
            }
        }
    }

    let shaped_first = ts.shaped;
    assert!(
        shaped_first <= 64,
        "expected <= 64 unique shapes for 16 lines + 27 Hebrew cells, got {shaped_first}",
    );
    assert_eq!(ts.cached_layout_count(), 0);

    // Second pass: 50 lines + 8,500 cell lookups must hit `grid_layouts` with zero reshapes.
    let first_line = first_line.expect("first line layout");
    let first_cell = first_cell.expect("first cell layout");
    for r in 0..50usize {
        let line_input = TextInput::plain(&lines[r % lines.len()], &[], style);
        let l = ts.layout_grid_spec(&line_input, 2.0, None, Alignment::Start);
        assert!(ts.layout_id(&l).is_none());
        if r == 0 {
            assert!(Rc::ptr_eq(&l, &first_line));
        }
        for c in 0..170usize {
            let cell_input = TextInput::plain(HEBREW[(r + c) % HEBREW.len()], &[], style);
            let cell = ts.layout_grid_spec(&cell_input, 2.0, None, Alignment::Start);
            assert!(ts.layout_id(&cell).is_none());
            if r == 0 && c == 0 {
                assert!(Rc::ptr_eq(&cell, &first_cell));
            }
        }
    }
    assert_eq!(
        ts.shaped, shaped_first,
        "repeated lines and 8,500 cell lookups must perform zero reshapes",
    );
    assert_eq!(ts.cached_layout_count(), 0);
}

#[test]
fn grid_layout_cache_keeps_redacted_text_uncached() {
    let mut ts = isolated_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let secret = TextInput {
        redacted: true,
        ..TextInput::plain("super-secret-token", &[], style)
    };

    let a = ts.layout_grid_spec(&secret, 1.0, None, Alignment::Start);
    let shaped_after_first = ts.shaped;
    let b = ts.layout_grid_spec(&secret, 1.0, None, Alignment::Start);

    assert_eq!(ts.grid_layouts.len(), 0);
    assert_eq!(ts.cached_layout_count(), 0);
    assert!(!Rc::ptr_eq(&a, &b));
    assert!(ts.shaped > shaped_after_first);
}

#[test]
fn grid_layout_cache_invalidates_on_font_and_epoch_mutations() {
    let mut ts = isolated_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let input = TextInput::plain("epoch invalidation probe", &[], style);

    let mut prev = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert_eq!(ts.grid_layouts.len(), 1);

    // 1. set_families
    assert!(ts.set_families("monospace", "ui-monospace"));
    assert_eq!(ts.grid_layouts.len(), 0);
    let next = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert!(!Rc::ptr_eq(&prev, &next));
    prev = next;

    // 2. set_language
    let ja = crate::Language::parse("ja").ok();
    assert!(ts.set_language(ja));
    assert_eq!(ts.grid_layouts.len(), 0);
    let next = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert!(!Rc::ptr_eq(&prev, &next));
    prev = next;

    // 3. set_emoji_family
    assert!(ts.set_emoji_family(Some("Noto Color Emoji")));
    assert_eq!(ts.grid_layouts.len(), 0);
    let next = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert!(!Rc::ptr_eq(&prev, &next));
    prev = next;

    // 4. set_script_fallback
    assert!(ts.set_script_fallback(*b"Hebr", "SBL Hebrew"));
    assert_eq!(ts.grid_layouts.len(), 0);
    let next = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert!(!Rc::ptr_eq(&prev, &next));
    prev = next;

    // 5. set_family_features
    assert!(ts.set_family_features("Inter", "'tnum' 1"));
    assert_eq!(ts.grid_layouts.len(), 0);
    let next = ts.layout_grid_spec(&input, 1.0, None, Alignment::Start);
    assert!(!Rc::ptr_eq(&prev, &next));
}

#[test]
fn grid_layout_cache_enforces_entry_byte_caps_and_clock_wrap() {
    // Entry cap eviction (tiny synthetic layouts so entry count trips before byte cap).
    let mut entry_cache = GridLayoutCache::with_tracker(LayoutTracker::shared());
    for k in 0..(GRID_MAX_ENTRIES as u64 + 32) {
        entry_cache.insert(k, 0, 0, Rc::new(BrokenParagraph::default()));
        assert!(entry_cache.len() <= GRID_MAX_ENTRIES);
    }
    assert!(entry_cache.len() <= GRID_MAX_ENTRIES * 3 / 4 + 32);

    // Byte cap eviction (synthetic large text_len trips byte cap before entry cap).
    let mut byte_cache = GridLayoutCache::with_tracker(LayoutTracker::shared());
    for k in 0..80u64 {
        byte_cache.insert(k, 2_000, 0, Rc::new(BrokenParagraph::default()));
        assert!(byte_cache.heap_bytes() <= GRID_MAX_BYTES);
    }
    assert!(byte_cache.len() < 80);

    // Retained-capacity floor (`min_cost`) is charged before enforcing GRID_MAX_BYTES.
    let mut floor_cache = GridLayoutCache::with_tracker(LayoutTracker::shared());
    let recycled_floor = 128 << 10;
    for k in 0..32u64 {
        floor_cache.insert(k, 0, recycled_floor, Rc::new(BrokenParagraph::default()));
        assert!(floor_cache.heap_bytes() <= GRID_MAX_BYTES);
    }
    assert!(floor_cache.len() < 32);
    assert!(floor_cache.heap_bytes() >= recycled_floor);

    // Clock wrap rebases cleanly without losing LRU order.
    let mut wrap_cache = GridLayoutCache::with_tracker(LayoutTracker::shared());
    let a = Rc::new(BrokenParagraph::default());
    let b = Rc::new(BrokenParagraph::default());
    let c = Rc::new(BrokenParagraph::default());
    wrap_cache.insert(1, 0, 0, Rc::clone(&a));
    wrap_cache.insert(2, 0, 0, Rc::clone(&b));
    wrap_cache.insert(3, 0, 0, Rc::clone(&c));
    wrap_cache.set_clock_for_test(u32::MAX - 1);
    assert!(Rc::ptr_eq(&wrap_cache.get(1).expect("hit 1"), &a));
    assert!(Rc::ptr_eq(&wrap_cache.get(2).expect("hit 2 after rebase"), &b));
    assert!(Rc::ptr_eq(&wrap_cache.get(3).expect("hit 3 after rebase"), &c));
}

#[test]
fn grid_layout_cache_three_tier_trim_and_layouts_gauge_accounting() {
    let mut ts = isolated_text_system();
    let style = TextStyle::new(14.0, 400.0);

    for i in 0..600usize {
        let s = format!("ephemeral grid row {i:04} with payload padding for byte budget");
        let _ = ts.layout_grid_spec(&TextInput::plain(&s, &[], style), 1.0, None, Alignment::Start);
    }
    let held = ts.layout_grid_spec(
        &TextInput::plain("mounted grid row", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    assert!(ts.grid_layouts.len() > 1);
    assert_eq!(ts.cached_layout_count(), 0);
    assert!(ts.private_cache_bytes() >= ts.grid_layouts.heap_bytes() as u64);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.grid_layouts.gauge_bytes(), ts.grid_layouts.heap_bytes());
        assert!(LAYOUTS_GAUGE.get() >= ts.grid_layouts.heap_bytes() as i64);
    }

    // ActiveSoft: bounded on desktop, mounted-only on mobile/web.
    ts.trim_unused();
    assert!(ts.grid_layouts.len() <= GRID_MAX_ENTRIES);
    assert!(ts.grid_layouts.heap_bytes() <= GRID_MAX_BYTES);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(ts.grid_layouts.len(), 1);
    let held_hit = ts.layout_grid_spec(
        &TextInput::plain("mounted grid row", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    assert!(Rc::ptr_eq(&held_hit, &held));
    drop(held_hit);

    // ColdTrim: retains mounted, evicts unheld LRU down to cold watermarks, shrinks capacity.
    ts.trim_after_view_close();
    assert!(ts.grid_layouts.len() <= GRID_COLD_TRIM_ENTRIES.max(1));
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(ts.grid_layouts.heap_bytes() <= GRID_COLD_TRIM_BYTES);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(ts.grid_layouts.len(), 1);

    // IdleRest: retains only mounted (`strong_count > 1`).
    ts.rest();
    assert_eq!(ts.grid_layouts.len(), 1);

    // DetachedWeak handoff when cleared while `held` stays alive externally.
    ts.drop_shaped();
    assert_eq!(ts.grid_layouts.len(), 0);
    if procwatch::gauges_enabled() {
        assert!(ts.grid_layouts.detached_bytes() > 0);
    }
    drop(held);
    ts.rest();
    assert_eq!(ts.grid_layouts.len(), 0);
    assert_eq!(ts.grid_layouts.capacity(), 0);
    assert_eq!(ts.grid_layouts.map_bytes(), 0);
    assert_eq!(ts.grid_layouts.heap_bytes(), 0);
    assert_eq!(ts.grid_layouts.detached_bytes(), 0);

    // LocalMeasurer and release_hidden shrink empty tables back to 0.
    let held2 = ts.layout_grid_spec(
        &TextInput::plain("local measurer mounted", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    let _ = ts.layout_grid_spec(
        &TextInput::plain("local measurer unheld", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    ts.trim_unused_local();
    assert_eq!(ts.grid_layouts.len(), 1);
    drop(held2);
    ts.trim_unused_local();
    assert_eq!(ts.grid_layouts.len(), 0);
    assert_eq!(ts.grid_layouts.capacity(), 0);

    let _ = ts.layout_grid_spec(
        &TextInput::plain("before release_hidden", &[], style),
        1.0,
        None,
        Alignment::Start,
    );
    ts.release_hidden();
    assert_eq!(ts.grid_layouts.len(), 0);
    assert_eq!(ts.grid_layouts.capacity(), 0);
    assert_eq!(ts.grid_layouts.heap_bytes(), 0);
}

#[test]
fn family_named_stack_and_active_family_ids_cache_with_caches_gauge() {
    let mut ts = isolated_text_system();
    let style = TextStyle {
        family: Family::Named("Menlo"),
        ..TextStyle::new(13.0, 400.0)
    };

    let _ = ts.layout_grid_spec(&TextInput::plain("named one", &[], style), 1.0, None, Alignment::Start);
    let builds_after_first = ts.family_stacks.builds;
    assert_eq!(ts.family_stacks.named_len(), 1);

    // Subsequent distinct misses with the same Family::Named reuse the cached stack.
    let _ = ts.layout_grid_spec(&TextInput::plain("named two", &[], style), 1.0, None, Alignment::Start);
    let _ = ts.layout_grid_spec(&TextInput::plain("named three", &[], style), 1.0, None, Alignment::Start);
    assert_eq!(ts.family_stacks.builds, builds_after_first);

    // active_family_ids caches resolved FamilyId slices in O(1).
    let ids1 = ts.active_family_ids(Family::Named("Menlo"), false);
    let ids2 = ts.active_family_ids(Family::Named("Menlo"), false);
    assert!(Rc::ptr_eq(&ids1, &ids2));
    assert_eq!(ts.font_state.active_ids.named_ids_len(), 1);

    if procwatch::gauges_enabled() {
        assert_eq!(ts.font_state.active_ids.gauge_bytes(), ts.font_state.active_ids.heap_bytes());
        assert!(ts.font_state.active_ids.gauge_bytes() > 0);
        assert!(crate::fonts::FONTS_GAUGE.get() >= ts.font_state.active_ids.gauge_bytes() as i64);
        assert_eq!(ts.family_stacks.gauge_bytes(), ts.family_stacks.heap_bytes());
        assert!(ts.family_stacks.gauge_bytes() > 0);
        assert!(CACHES_GAUGE.get() >= ts.family_stacks.gauge_bytes() as i64);
    }

    // Named caches stay bounded at 32 entries.
    const TEST_FAMILIES: [&str; 40] = [
        "TestNamed00", "TestNamed01", "TestNamed02", "TestNamed03", "TestNamed04",
        "TestNamed05", "TestNamed06", "TestNamed07", "TestNamed08", "TestNamed09",
        "TestNamed10", "TestNamed11", "TestNamed12", "TestNamed13", "TestNamed14",
        "TestNamed15", "TestNamed16", "TestNamed17", "TestNamed18", "TestNamed19",
        "TestNamed20", "TestNamed21", "TestNamed22", "TestNamed23", "TestNamed24",
        "TestNamed25", "TestNamed26", "TestNamed27", "TestNamed28", "TestNamed29",
        "TestNamed30", "TestNamed31", "TestNamed32", "TestNamed33", "TestNamed34",
        "TestNamed35", "TestNamed36", "TestNamed37", "TestNamed38", "TestNamed39",
    ];
    for &name in &TEST_FAMILIES {
        let _ = ts.active_family_ids(Family::Named(name), false);
        assert!(ts.font_state.active_ids.named_ids_len() <= 32);
    }

    // rest() drops all cached stacks and FamilyId slices back to 0 B.
    ts.rest();
    assert_eq!(ts.family_stacks.named_len(), 0);
    assert_eq!(ts.font_state.active_ids.named_ids_len(), 0);
    assert_eq!(ts.font_state.active_ids.gauge_bytes(), 0);
    assert_eq!(ts.family_stacks.heap_bytes(), 0);
    assert_eq!(ts.family_stacks.gauge_bytes(), 0);
}
