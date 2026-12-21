use crate::{TextStyle, TextSystem};

#[test]
fn rest_evicts_previous_commit_layouts_while_active_keeps_within_stale_budget() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: shape distinct paragraphs fitting inside PROB_STALE_BYTES on every target.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let count = 70usize;
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    let count = 50usize;
    for i in 0..count {
        let s = format!("Paragraph {i}: verifying active stale LRU retention and rest eviction.");
        let _ = text.layout_rich(&s, &[], style, 1.0, Some(600.0));
    }
    text.end_commit();
    assert_eq!(text.cached_layout_count(), count);

    // Commit 1: replace with one small label (start page).
    let _ = text.layout_rich("Open a Markdown file", &[], style, 1.0, Some(600.0));
    text.end_commit();

    // While active (no rest), entries within PROB_STALE_BYTES stay warm across tab switches.
    assert_eq!(text.cached_layout_count(), count + 1, "previous view fits inside PROB_STALE_BYTES before rest");

    // Once the window rests, layouts unused by the last commit are evicted and tables shrink.
    text.rest();
    assert_eq!(text.cached_layout_count(), 1, "rest keeps only the last commit's layout");
    assert!(text.layouts.capacity() <= 128, "layouts bucket table shrank: {}", text.layouts.capacity());

    // Calling rest again is a no-op and keeps the current screen's layout warm.
    let cap_after_first = text.layouts.capacity();
    text.rest();
    assert_eq!(text.cached_layout_count(), 1);
    assert_eq!(text.layouts.capacity(), cap_after_first);
}

#[test]
fn ascii_line_cache_stays_bounded_and_trims_at_rest() {
    let mut text = TextSystem::default();

    // Small active style counts stay warm across rest.
    for i in 0..10 {
        let _ = text.ascii_line(TextStyle::new(12.0 + i as f32 * 0.25, 400.0), 1.0, false);
    }
    assert_eq!(text.ascii.len(), 10);
    text.rest();
    assert_eq!(text.ascii.len(), 10, "small ascii cache stays warm across rest");

    // Sweeping past 512 distinct styles caps the table instead of growing without bound.
    for i in 0..520 {
        let _ = text.ascii_line(TextStyle::new(10.0 + i as f32 * 0.125, 400.0), 1.0, i % 2 == 0);
        assert!(text.ascii.len() <= 512, "ascii cache exceeded cap: {}", text.ascii.len());
    }

    // Grow above 64 entries, then verify rest clears and shrinks the bucket table.
    for i in 0..100 {
        let _ = text.ascii_line(TextStyle::new(20.0 + i as f32 * 0.125, 500.0), 1.0, false);
    }
    assert!(text.ascii.len() > 64);
    text.rest();
    assert_eq!(text.ascii.len(), 0, "rest clears oversized ascii cache");
    assert!(text.ascii.capacity() <= 64, "ascii bucket table shrank: {}", text.ascii.capacity());
}

#[test]
fn primary_traks_and_axes_stay_bounded_and_trim_at_rest() {
    use rune_core::tok::Family;

    let mut text = TextSystem::default();

    // Small weight counts stay warm across rest.
    for i in 0..12 {
        let w = 300.0 + i as f32 * 25.0;
        let _ = text.primary_trak(Family::Sans, w, false);
        let _ = text.primary_axes(Family::Sans, w, false);
    }
    assert_eq!(text.font_state.primary_traks.len(), 12);
    assert_eq!(text.font_state.primary_axes.len(), 12);
    text.rest();
    assert_eq!(text.font_state.primary_traks.len(), 12);
    assert_eq!(text.font_state.primary_axes.len(), 12);

    // Animated weight sweeps stay bounded at 256 entries.
    for i in 0..300 {
        let w = 300.0 + i as f32 * 1.1;
        let _ = text.primary_trak(Family::Sans, w, false);
        let _ = text.primary_axes(Family::Sans, w, false);
        assert!(text.font_state.primary_traks.len() <= 256);
        assert!(text.font_state.primary_axes.len() <= 256);
    }

    // Grow above 64 entries, then verify rest clears and shrinks both maps.
    for i in 0..100 {
        let w = 100.0 + i as f32 * 2.5;
        let _ = text.primary_trak(Family::Sans, w, true);
        let _ = text.primary_axes(Family::Sans, w, true);
    }
    assert!(text.font_state.primary_traks.len() > 64);
    assert!(text.font_state.primary_axes.len() > 64);
    text.rest();
    assert_eq!(text.font_state.primary_traks.len(), 0);
    assert_eq!(text.font_state.primary_axes.len(), 0);
    assert!(text.font_state.primary_traks.capacity() <= 64, "primary_traks shrank: {}", text.font_state.primary_traks.capacity());
    assert!(text.font_state.primary_axes.capacity() <= 64, "primary_axes shrank: {}", text.font_state.primary_axes.capacity());
}

#[test]
fn stale_cache_retains_dense_inactive_tab_across_commits_and_trims_on_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let pad = "a".repeat(700);
    // 22 entries exceed 256 KiB while fitting comfortably inside STALE_BYTES on every target
    // so inactive tabs return warm.
    let entries: Vec<String> = (0..22).map(|i| format!("entry {i:04} {pad}")).collect();
    for s in &entries {
        text.layout_rich(s, &[], style, 1.0, None);
    }
    let cost_before: usize = text.layouts.values().map(|e| e.cost as usize).sum();
    assert!(cost_before > (1 << 18), "test corpus should exceed 256 KiB: {cost_before}");
    assert!(cost_before < super::STALE_BYTES, "test corpus should fit inside STALE_BYTES: {cost_before}");
    text.end_commit();
    // Second commit hit promotes the viewed tab's working set into the protected SLRU segment.
    for s in &entries {
        text.layout_rich(s, &[], style, 1.0, None);
    }
    text.end_commit();

    // Advance past the two-commit probationary window while another tab is active.
    for _ in 0..5 {
        text.layout_rich("active tab header", &[], style, 1.0, None);
        text.end_commit();
    }
    assert_eq!(text.cached_layout_count(), 23, "all 22 promoted inactive-tab layouts stay cached past 2 commits");

    // Switching back to the inactive tab must hit every layout without reshaping.
    let shaped_before = text.shaped;
    for s in &entries {
        text.layout_rich(s, &[], style, 1.0, None);
    }
    assert_eq!(text.shaped, shaped_before, "warm tab switch reshaped zero entries");
    text.end_commit();

    // Another commit with a single label followed by rest drops every stale layout cleanly.
    text.layout_rich("idle label", &[], style, 1.0, None);
    text.end_commit();
    text.rest();
    assert_eq!(text.cached_layout_count(), 1, "rest trims stale entries back to last commit");
}

#[test]
fn end_commit_skips_shapes_retain_unless_layouts_shrink_and_tracks_bytes() {
    use super::{Cache, Entry, SlruScratch, evict_to, take_shapes_retains};

    // Running byte count stays exact across insert, overwrite, remove, retain, clear, and take.
    let mut cache: Cache<u32> = Cache::default();
    let e1 = Entry::new(1, 0, 10, 1);
    let c1 = e1.cost as u64;
    let e2 = Entry::new(2, 0, 50, 2);
    let c2 = e2.cost as u64;
    cache.insert(1, e1);
    cache.insert(2, e2);
    assert_eq!(cache.total_bytes(), c1 + c2);
    // Overwrite key 1 with a larger cost.
    let e1_big = Entry::new(10, 1, 200, 1);
    let c1_big = e1_big.cost as u64;
    cache.insert(1, e1_big);
    assert_eq!(cache.total_bytes(), c1_big + c2);
    // Remove key 2.
    cache.remove(&2);
    assert_eq!(cache.total_bytes(), c1_big);
    // Insert a stale entry and confirm `evict_to` accounts for `map_bytes()` in its budget.
    let e3 = Entry::new(3, 0, 100, 3);
    let c3 = e3.cost as u64;
    cache.insert(3, e3);
    let map_b = cache.map_bytes();
    assert!(map_b > 0);
    let mut scratch = SlruScratch::default();
    evict_to(&mut cache, 5, (c1_big + c3) as usize + map_b, &mut scratch);
    assert_eq!(cache.len(), 2, "fits inside total byte budget including map_bytes");
    assert_eq!(cache.total_bytes(), c1_big + c3);
    evict_to(&mut cache, 5, (c1_big + c3) as usize, &mut scratch);
    assert_eq!(cache.len(), 1, "map_bytes counted in budget -> oldest stale entry evicted");
    assert!(cache.contains_key(&1));
    assert_eq!(cache.total_bytes(), c1_big);
    // Retain & clear keep total_bytes in sync.
    cache.retain(|_, _| false);
    assert_eq!(cache.total_bytes(), 0);
    cache.insert(9, Entry::new(9, 0, 20, 9));
    let taken = std::mem::take(&mut cache);
    assert_eq!(cache.total_bytes(), 0);
    assert!(taken.total_bytes() > 0);
    cache = taken;
    cache.clear();
    assert_eq!(cache.total_bytes(), 0);

    // Steady-state commits with no supersede/eviction must skip `shapes.retain`.
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    for i in 0..8 {
        text.layout_rich(&format!("steady label {i}"), &[], style, 1.0, None);
    }
    take_shapes_retains();
    text.end_commit();
    assert_eq!(take_shapes_retains(), 0, "no layout removed -> shapes.retain skipped");

    // Reusing the same labels across commits continues skipping `shapes.retain`.
    for _ in 0..3 {
        text.layout_rich("steady label 0", &[], style, 1.0, None);
        text.end_commit();
    }
    assert_eq!(take_shapes_retains(), 0, "within STALE_BYTES -> shapes.retain skipped");
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

    // Superseding a single layout removes its `shapes` entry in O(1) without sweeping `shapes`.
    let gone_shape = crate::shape_key("steady label 1", &[], style, 1.0, false, &[]);
    text.supersede(gone_shape);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 0, "single superseded eviction amortises shapes.retain");
    assert!(!text.shape_index.contains_key(&gone_shape));
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

    // Superseding a shape that IS used this commit removes nothing -> `shapes.retain` skipped.
    let kept_shape = crate::shape_key("steady label 0", &[], style, 1.0, false, &[]);
    text.layout_rich("steady label 0", &[], style, 1.0, None);
    text.supersede(kept_shape);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 0, "used shape retained -> shapes.retain skipped");
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

    // Verify running `layouts.total_bytes()` matches exact sum of entry costs.
    let expected: u64 = text.layouts.values().map(|e| e.cost as u64).sum();
    assert_eq!(text.layouts.total_bytes(), expected);

    // `evict` overflowing `STALE_BYTES` on age == 1 removes >= `SHAPES_RETAIN_DEBT` layouts and runs `shapes.retain`.
    let pad = "x".repeat(4000);
    let sample = text.layout_rich(&format!("bulk 000 {pad}"), &[], style, 1.0, None);
    let entry_cost = super::layout_heap_bytes(&sample);
    drop(sample);
    let bulk_count = super::STALE_BYTES / entry_cost + super::SHAPES_RETAIN_DEBT + 16;
    for i in 1..bulk_count {
        text.layout_rich(&format!("bulk {i:03} {pad}"), &[], style, 1.0, None);
    }
    text.end_commit();
    // Next commit puts the bulk layouts at age == 1 (> STALE_BYTES + SHAPES_RETAIN_DEBT), evicting immediately.
    take_shapes_retains();
    text.layout_rich("tiny", &[], style, 1.0, None);
    text.end_commit();
    assert_eq!(take_shapes_retains(), 1, "stale eviction at age == 1 shrank layouts -> shapes.retain runs");
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
    let expected: u64 = text.layouts.values().map(|e| e.cost as u64).sum();
    assert_eq!(text.layouts.total_bytes(), expected);
}

#[test]
fn layout_live_never_leaves_dangling_shape_after_inplace_rebreak() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "a wrapped label long enough to re-break when drawn live";
    // Commit 0: cache a wrapped layout and drop our `Rc` so `strong_count == 1`.
    drop(text.layout_rich(sample, &[], style, 1.0, Some(120.0)));
    text.end_commit();
    // Commit 1: `layout_live` asks for unwrapped (`None`), which moves & removes the wrapped entry.
    let _live = text.layout_live(sample, style, 1.0);
    assert!(
        text.shape_index.values().all(|k| text.layouts.contains_key(k)),
        "layout_live must not restore a moved-out layout key into shapes",
    );
    text.end_commit();
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
}

#[test]
fn secondary_text_caches_use_dedicated_tighter_stale_budgets() {
    use super::{Entry, STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES};

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        (STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES),
        (16 << 20, 256 << 10, 256 << 10),
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(
        (STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES),
        (384 << 10, 96 << 10, 96 << 10),
    );

    let mut text = TextSystem::default();
    let mut scratch = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0);
    let g = text.generation;

    // Seed each cache above its stale cap (500 * 40 + 1280 = 21,280 B/entry) with independently
    // owned `Rc`s (`strong_count == 1` after `scratch` drops) so none are excluded as pinned.
    let layout_count = (STALE_BYTES / 21_280 + 64) as u64;
    for i in 0..layout_count {
        text.layouts.insert(
            i + 1,
            Entry::new(std::rc::Rc::new(crate::BrokenParagraph::default()), g, 500, 0).with_promoted(true),
        );
    }
    for i in 0..30u64 {
        let s = format!("a{i}\nb");
        let mut para_spec = crate::TextInput::plain(&s, &[], style);
        para_spec.by_paragraph = true;
        let crate::TextLayout::Paragraphs(para) =
            scratch.layout_text(&para_spec, true, 1.0, Some(200.0), crate::Alignment::Start, None)
        else {
            unreachable!("by_paragraph yields TextLayout::Paragraphs");
        };
        text.paragraphs
            .insert(i + 1, Entry::new(para, g, 500, 0).with_promoted(true));
        text.insert_elision(
            i + 1,
            0,
            500,
            super::CachedElision {
                layout: std::rc::Rc::new(crate::BrokenParagraph::default()),
                head: 4,
                tail: 0,
            },
        );
        let run = scratch.run_layout(&crate::Run::new(format!("r{i}")), style, 1.0);
        text.runs.insert(i + 1, Entry::new(run, g, 500, 0));
    }
    drop(scratch);
    assert!(text.layouts.values().all(|e| std::rc::Rc::strong_count(&e.value) == 1));
    assert!(text.paragraphs.values().all(|e| std::rc::Rc::strong_count(&e.value) == 1));
    assert!(text.elisions.values().all(|e| std::rc::Rc::strong_count(&e.value.layout) == 1));
    assert!(text.runs.values().all(|e| std::rc::Rc::strong_count(&e.value) == 1));
    text.end_commit();
    text.end_commit();
    text.end_commit();

    let shared_heap = text.layouts.heap_bytes() + text.paragraphs.heap_bytes();
    assert!(
        shared_heap <= STALE_BYTES && shared_heap > STALE_BYTES * 9 / 10,
        "shared layouts + paragraphs heap_bytes outside STALE_BYTES budget: {shared_heap}",
    );
    assert!(
        text.elisions.heap_bytes() <= STALE_ELISION_BYTES
            && text.elisions.heap_bytes() > STALE_ELISION_BYTES * 8 / 10,
        "elisions heap_bytes outside stale budget: {}",
        text.elisions.heap_bytes(),
    );
    assert!(
        text.runs.heap_bytes() <= STALE_RUN_BYTES
            && text.runs.heap_bytes() > STALE_RUN_BYTES * 8 / 10,
        "runs heap_bytes outside stale budget: {}",
        text.runs.heap_bytes(),
    );
}

#[test]
fn single_line_start_ltr_layout_reuses_rc_and_id_across_wider_widths_and_rebreaks_when_needed() {
    use std::rc::Rc;
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let s = "Short status label";
    let base = ts.layout_rich(s, &[], style, 1.25, Some(500.0));
    let base_id = ts.layout_id(&base).expect("layout_id stamped");
    let adv = base.full_width();
    assert_eq!(base.len(), 1);
    assert_eq!(ts.cached_layout_count(), 1);

    let (shaped0, rebroken0) = (ts.shaped, ts.rebroken);
    for w in [499.0, 450.0, 320.0, adv + 1.0, 700.0] {
        let got = ts.layout_rich(s, &[], style, 1.25, Some(w));
        assert!(Rc::ptr_eq(&got, &base), "width {w} should reuse exact Rc<Layout>");
        assert_eq!(ts.layout_id(&got), Some(base_id), "width {w} should preserve LayoutId");
        assert_eq!((ts.shaped, ts.rebroken), (shaped0, rebroken0), "width {w} must neither shape nor rebreak");
    }
    let unbounded = ts.layout_rich(s, &[], style, 1.25, None);
    assert!(Rc::ptr_eq(&unbounded, &base), "unbounded None should also reuse single-line layout");
    assert_eq!(ts.cached_layout_count(), 1, "reusing single-line layout must not grow cache");

    // Narrowing below advance must re-break into multiple lines!
    let wrapped = ts.layout_rich(s, &[], style, 1.25, Some((adv * 0.5).max(10.0)));
    assert!(!Rc::ptr_eq(&wrapped, &base));
    assert!(wrapped.len() > 1, "narrow width must wrap");
    assert_eq!(ts.rebroken, rebroken0 + 1);

    // Center alignment depends on max_width, so it must NOT reuse across widths.
    let mut ts_align = TextSystem::default();
    let c1 = ts_align.layout_aligned(s, &[], style, 1.0, Some(400.0), crate::Alignment::Center);
    let r0 = ts_align.rebroken;
    let c2 = ts_align.layout_aligned(s, &[], style, 1.0, Some(300.0), crate::Alignment::Center);
    assert!(!Rc::ptr_eq(&c1, &c2), "centered text must re-align when max_width changes");
    assert_eq!(ts_align.rebroken, r0 + 1);

    // RTL start-aligned text anchors to right edge of max_width, so it must NOT reuse across widths.
    let mut ts_rtl = TextSystem::default();
    let rtl_text = "مرحبا بالعالم";
    let r1 = ts_rtl.layout_rich(rtl_text, &[], style, 1.0, Some(400.0));
    let rr0 = ts_rtl.rebroken;
    let r2 = ts_rtl.layout_rich(rtl_text, &[], style, 1.0, Some(300.0));
    assert!(!Rc::ptr_eq(&r1, &r2), "RTL text must re-align when max_width changes");
    assert_eq!(ts_rtl.rebroken, rr0 + 1);

    // Multi-line text with hard newline does not take the single-line fast path.
    let mut ts_nl = TextSystem::default();
    let nl1 = ts_nl.layout_rich("a\nb", &[], style, 1.0, Some(400.0));
    let nr0 = ts_nl.rebroken;
    let nl2 = ts_nl.layout_rich("a\nb", &[], style, 1.0, Some(350.0));
    assert!(!Rc::ptr_eq(&nl1, &nl2));
    assert_eq!(ts_nl.rebroken, nr0 + 1);
}

#[test]
fn layouts_gauge_tracks_active_and_rest_bytes_precisely() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    assert_eq!(text.layouts.gauge_bytes(), 0);
    let _ = text.layout_rich("first layout entry", &[], style, 1.0, None);
    let _ = text.layout_rich("second layout entry", &[], style, 1.0, None);
    text.end_commit();

    let after_first = text.layouts.heap_bytes();
    assert!(after_first > text.layouts.total_bytes() as usize, "gauge must include Cache::map bucket overhead");
    assert_eq!(text.layouts.gauge_bytes(), after_first);
    if procwatch::gauges_enabled() {
        assert!(super::LAYOUTS_GAUGE.get() >= after_first as i64);
    }

    let _ = text.layout_rich("latest commit only", &[], style, 1.0, None);
    text.end_commit();
    let before_rest = text.layouts.heap_bytes();
    assert_eq!(text.layouts.gauge_bytes(), before_rest);

    text.rest();
    let after_rest = text.layouts.heap_bytes();
    assert!(after_rest < before_rest);
    assert_eq!(text.layouts.gauge_bytes(), after_rest);
    if procwatch::gauges_enabled() {
        assert!(super::LAYOUTS_GAUGE.get() >= after_rest as i64);
    }
}

#[test]
fn family_stack_cache_reuses_across_misses_and_invalidates_on_change() {
    use rune_core::tok::Family;

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let _ = text.layout_rich("cold sans one", &[], style, 1.0, None);
    let after_first = text.family_stacks.builds;
    assert_eq!(after_first, 1);

    // Distinct texts with the same family reuse the cached stack without rebuilding.
    let _ = text.layout_rich("cold sans two", &[], style, 1.0, None);
    let _ = text.layout_rich("cold sans three", &[], style, 1.0, None);
    assert_eq!(text.family_stacks.builds, after_first);

    // First mono miss builds the mono stack once; subsequent mono misses reuse it.
    let mono_style = style.family(Family::Mono);
    let _ = text.layout_rich("cold mono one", &[], mono_style, 1.0, None);
    let after_mono = text.family_stacks.builds;
    assert_eq!(after_mono, after_first + 1);
    let _ = text.layout_rich("cold mono two", &[], mono_style, 1.0, None);
    assert_eq!(text.family_stacks.builds, after_mono);

    // Mutating symbol_families invalidates and rebuilds on the next miss.
    text.font_state.symbol_families.push("TestSymbolFallback");
    let _ = text.layout_rich("cold sans four", &[], style, 1.0, None);
    assert_eq!(text.family_stacks.builds, after_mono + 1);

    // rest() drops cached stacks so idle rest holds zero extra bytes.
    let before_rest = text.family_stacks.builds;
    text.rest();
    let _ = text.layout_rich("cold sans five", &[], style, 1.0, None);
    assert_eq!(text.family_stacks.builds, before_rest + 1);
}

#[test]
fn caches_gauge_tracks_glyph_tabular_and_animated_icons_and_trims_unused_anim_slots() {
    static ANIM_ICON: crate::Icon = crate::Icon {
        name: "test-spin",
        view: 24.0,
        body: r#"<rect x="4" y="4" width="16" height="16"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></rect>"#,
    };
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    assert_eq!(text.tabular.gauge_bytes(), 0);
    assert_eq!(text.raster.color_icons.gauge_bytes(), 0);
    assert_eq!(text.raster.animated_icons.gauge_bytes(), 0);

    let layout = text.layout_rich("cached glyph replay", &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(layout.has_inline_mask_stamp());
    if procwatch::gauges_enabled() {
        assert!(super::LAYOUTS_GAUGE.get() >= layout.heap_bytes() as i64);
    }

    // Place an animated icon slot and verify rest() trims it once unused on the next frame.
    let _ = text.icon_kind(&ANIM_ICON);
    let _ = text.animated_icon_quad(&ANIM_ICON, (24, 24.0), [0.0, 0.0], crate::Facing::Upright, 0.0, 0.0, 1);
    assert_eq!(text.raster.animated_icons.slot_count(), 1);
    let anim_before = text.raster.animated_icons.gauge_bytes();
    if procwatch::gauges_enabled() {
        assert!(anim_before > 0);
    }

    // Active (used) slot survives soft trim_unused() (trim(true)).
    text.trim_unused();
    assert_eq!(text.raster.animated_icons.slot_count(), 1, "trim(true) retains active used slot");

    text.begin_frame();
    text.rest();
    assert_eq!(text.raster.animated_icons.slot_count(), 0, "rest() drops unused animated icon slots");
    if procwatch::gauges_enabled() {
        assert!(text.raster.animated_icons.gauge_bytes() < anim_before, "animated icon gauge shrinks after rest()");
    }
    assert!(text.has_animated_icons(), "compiled plan stays cached for IconKind classification");
}

#[cfg(target_os = "windows")]
#[test]
fn rest_releases_direct_write_faces_and_sources_and_reloads_lazily() {
    let mut text = TextSystem::default();
    text.set_font_smoothing(crate::FontSmoothing::DirectWrite);
    text.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
    let style = TextStyle::new(16.0, 400.0);
    let layout = text.layout_rich("Hello DirectWrite", &[], style, 1.0, None);
    // Grab the font blob used by the layout so we can prove DirectWrite's Owner COM ref stays warm
    // across rest (<= 64 faces) and drops cleanly on release_hidden().
    let font_blob = layout
        .lines()
        .flat_map(|line| line.items())
        .find_map(|item| match item {
            crate::PositionedItem::GlyphRun(run) => Some(run.run().font().blob.clone()),
            _ => None,
        })
        .expect("layout has a glyph run");
    let baseline_refs = font_blob.strong_count();

    let mut quads = Vec::new();
    text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());

    let (initial_faces, initial_sources) = text.raster.windows.direct_write_cached_counts();
    let initial_files = text.raster.windows.direct_write_loader_file_count();
    assert!(initial_faces > 0 && initial_faces <= 64 && initial_sources > 0 && initial_files > 0);
    assert!(
        font_blob.strong_count() > baseline_refs,
        "DirectWrite loader holds an Owner reference to the font blob while active",
    );

    // Active trim_unused() and idle rest() both preserve <= 64 warm COM faces and the loader.
    text.trim_unused();
    assert_eq!(text.raster.windows.direct_write_cached_counts(), (initial_faces, initial_sources));
    assert_eq!(text.raster.windows.direct_write_loader_file_count(), initial_files);

    for cycle in 0..3 {
        text.rest();
        assert_eq!(
            text.raster.windows.direct_write_cached_counts(),
            (initial_faces, initial_sources),
            "cycle {cycle}: rest preserves warm <= 64 DirectWrite faces/sources",
        );
        assert_eq!(text.raster.windows.direct_write_loader_file_count(), initial_files);
        assert!(font_blob.strong_count() > baseline_refs);

        // release_hidden() unconditionally retires the loader and releases Owner blob references.
        text.release_hidden();
        assert_eq!(text.raster.windows.direct_write_cached_counts(), (0, 0), "cycle {cycle}: caches cleared");
        assert_eq!(text.raster.windows.direct_write_loader_file_count(), 0, "cycle {cycle}: loader retired");
        assert_eq!(
            font_blob.strong_count(),
            baseline_refs,
            "cycle {cycle}: DirectWrite Owner blob reference must drop on release_hidden",
        );

        text.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
        quads.clear();
        text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
        assert!(!quads.is_empty());
        assert_eq!(text.raster.windows.direct_write_cached_counts(), (initial_faces, initial_sources));
        assert_eq!(
            text.raster.windows.direct_write_loader_file_count(),
            initial_files,
            "cycle {cycle}: GetFileCount() must not grow across release_hidden -> redraw cycles",
        );
        assert!(font_blob.strong_count() > baseline_refs);
    }

    text.release_hidden();
    assert_eq!(text.raster.windows.direct_write_cached_counts(), (0, 0));
    assert_eq!(text.raster.windows.direct_write_loader_file_count(), 0);
    assert_eq!(font_blob.strong_count(), baseline_refs);
}

#[test]
fn touch_kept_layouts_preserves_held_entries_across_end_commit_and_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Commit 0: keep one layout Rc alive (simulating a memo-reused mounted node) and drop 40 others.
    let kept = text.layout_rich("Mounted memoized paragraph that skips layout_text on sibling ticks", &[], style, 1.0, Some(300.0));
    let kept_ptr = std::rc::Rc::as_ptr(&kept);
    for i in 0..40 {
        drop(text.layout_rich(&format!("Transient sibling paragraph {i}"), &[], style, 1.0, Some(300.0)));
    }
    text.end_commit();
    assert_eq!(text.cached_layout_count(), 41);

    // Commit 1: sibling updates without re-entering layout_text for `kept`, then touch_kept_layouts runs.
    drop(text.layout_rich("Streaming token 1", &[], style, 1.0, Some(300.0)));
    text.touch_kept_layouts();
    text.end_commit();

    // Idle rest() keeps `kept` and commit 1's layout while evicting the 40 unheld commit-0 layouts.
    text.rest();
    assert_eq!(text.cached_layout_count(), 2, "rest keeps held touched layout and last-commit layout");
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));

    // Dropping the mounted node's Rc before resizing lets commit 2 re-break `kept` in place with 0 reshapes.
    let shaped_before = text.shaped;
    drop(kept);
    let resized = text.layout_rich("Mounted memoized paragraph that skips layout_text on sibling ticks", &[], style, 1.0, Some(120.0));
    assert_eq!(text.shaped, shaped_before, "post-rest resize must re-break in place without reshaping");
    assert_eq!(std::rc::Rc::as_ptr(&resized), kept_ptr, "post-rest resize must reuse the same Rc allocation");
    assert!(resized.len() > 1);
}

#[test]
fn fonts_gauge_reports_heap_metadata_without_double_counting_shared_collections() {
    assert_eq!(crate::fonts::FONTS_GAUGE.name(), "rune.text.fonts");
    assert_eq!(crate::fonts::FONTS_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut isolated = TextSystem::with_config(
        crate::FontConfig::new()
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    let initial = isolated.fonts_gauge_bytes();
    if procwatch::gauges_enabled() {
        assert!(initial > 0, "isolated TextSystem must report bundled collection metadata on rune.text.fonts");
        assert!(crate::fonts::FONTS_GAUGE.get() >= initial as i64);
    }

    // Adding a custom font increases metadata bytes cleanly without counting raw font file bytes.
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let added = isolated.add_font_bytes(PLEX.to_vec());
    assert!(!added.is_empty());
    let after_add = isolated.fonts_gauge_bytes();
    if procwatch::gauges_enabled() {
        assert!(after_add > initial, "adding a font must grow rune.text.fonts metadata");
        assert!(after_add - initial < PLEX.len(), "gauge must count metadata only, not raw font bytes");
    }

    // Two windows sharing one SharedDefaultFonts must not double-count the shared Collection.
    let shared = crate::system::shared_fonts::SharedDefaultFonts::new();
    let w1 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    let w2 = TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    if procwatch::gauges_enabled() {
        assert!(w1.fonts_gauge_bytes() < initial, "shared collection must be leased once, not per window");
        assert!(w2.fonts_gauge_bytes() < initial, "second shared window must not double-count collection");
    }
    drop((w1, w2, isolated));
}

#[test]
fn end_commit_resets_layout_cx_with_hysteresis_and_ignores_short_paragraphs_and_rebreaks() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // (a) A >16 KiB multi-paragraph document of short lines never shapes >16 KiB at once -> 0 resets.
    super::take_layout_cx_resets();
    let doc: String = (0..400).map(|i| format!("Short editor line {i:03} with ordinary words.\n")).collect();
    assert!(doc.len() > crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES);
    let mut doc_spec = crate::TextInput::plain(&doc, &[], style);
    doc_spec.by_paragraph = true;
    let _ = text.layout_text(&doc_spec, true, 1.0, Some(600.0), crate::Alignment::Start, None);
    for _ in 0..6 {
        text.end_commit();
    }
    assert_eq!(super::take_layout_cx_resets(), 0, "multi-paragraph short lines must not reset layout_cx");

    // (b) Streaming consecutive >16 KiB shapes across commits must not churn layout_cx mid-stream.
    let mut stream = "lorem ipsum dolor sit amet ".repeat(650);
    assert!(stream.len() > crate::layout::shaper_gauge::OVERSIZED_SCRATCH_TEXT_BYTES);
    for i in 0..6 {
        stream.push_str(&format!(" delta{i}"));
        let _ = text.layout_rich(&stream, &[], style, 1.0, Some(600.0));
        text.end_commit();
        assert_eq!(super::take_layout_cx_resets(), 0, "active streaming commit {i} must not reset layout_cx");
    }

    // After 3 quiet commits it still stays warm; the 4th quiet commit resets layout_cx once.
    for quiet in 1..=3 {
        let _ = text.layout_rich("small label", &[], style, 1.0, Some(400.0));
        text.end_commit();
        assert_eq!(super::take_layout_cx_resets(), 0, "quiet commit {quiet} must wait for hysteresis");
    }
    let _ = text.layout_rich("small label", &[], style, 1.0, Some(400.0));
    text.end_commit();
    assert_eq!(super::take_layout_cx_resets(), 1, "4th quiet commit must reset oversized layout_cx");

    // (c) Width-only rebreak of a cached >16 KiB layout must NOT trigger another reset.
    let huge = "lorem ipsum dolor sit amet ".repeat(700);
    let _ = text.layout_rich(&huge, &[], style, 1.0, Some(600.0));
    text.end_commit();
    for _ in 0..4 {
        // Keep the ~740 KiB cached entry live (> 384 KiB stale cap) via cache hit without shaping.
        let _ = text.layout_rich(&huge, &[], style, 1.0, Some(600.0));
        text.end_commit();
    }
    assert_eq!(super::take_layout_cx_resets(), 1, "initial oversized shape resets once after 4 quiet commits");

    let shaped_before = text.shaped;
    let _ = text.layout_rich(&huge, &[], style, 1.0, Some(420.0));
    assert_eq!(text.shaped, shaped_before, "width change should re-break without reshaping");
    for _ in 0..5 {
        text.end_commit();
    }
    assert_eq!(super::take_layout_cx_resets(), 0, "width-only rebreak must not reset layout_cx");

    // (d) Uncached Keep::Owned >16 KiB shape + 4 quiet commits DOES reset layout_cx.
    let owned_spec = crate::TextInput::plain(&huge, &[], style);
    let _ = text.layout_input(&owned_spec, 1.0, Some(500.0), crate::Alignment::Start, super::Keep::Owned);
    text.end_commit();
    for _ in 0..3 {
        text.end_commit();
    }
    assert_eq!(super::take_layout_cx_resets(), 0, "Keep::Owned still respects 4-commit quiet hysteresis");
    text.end_commit();
    assert_eq!(super::take_layout_cx_resets(), 1, "uncached Keep::Owned >16 KiB shape resets after 4 quiet commits");
}

#[test]
fn same_commit_max_content_to_definite_rebreaks_in_place_without_cloning() {
    use std::rc::Rc;

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "A wrapping paragraph probed at MaxContent and then laid out at a definite width in the same commit.";

    // Taffy MaxContent probe: max_width = None, caller drops Rc immediately (strong_count == 1).
    let probe = text.layout_rich(sample, &[], style, 1.0, None);
    let probe_ptr = Rc::as_ptr(&probe);
    let probe_id = text.layout_id(&probe).expect("probe layout stamped");
    assert_eq!(probe.len(), 1);
    assert_eq!(text.cached_layout_count(), 1);
    drop(probe);

    // Same commit: Definite(140.0) moves the unheld MaxContent entry in place with 0 clones.
    let definite = text.layout_rich(sample, &[], style, 1.0, Some(140.0));
    assert_eq!(Rc::as_ptr(&definite), probe_ptr, "same-commit MaxContent -> Definite must reuse exact Rc<Layout>");
    let definite_id = text.layout_id(&definite).expect("fresh layout id");
    assert_ne!(definite_id, probe_id, "in-place rebreak must stamp a fresh LayoutId");
    assert_eq!(text.cached_layout_count(), 1, "moving MaxContent probe must leave only one entry in layouts");
    assert_eq!(text.shaped, 1, "must shape only once");
    assert_eq!(text.rebroken, 1, "must rebreak once in place");
    assert!(definite.len() > 1, "definite width must wrap into multiple lines");
    assert!(text.shape_index.values().all(|k| text.layouts.contains_key(k)));
    let expected_bytes: u64 = text.layouts.values().map(|e| e.cost as u64).sum();
    assert_eq!(text.layouts.total_bytes(), expected_bytes);
    assert_eq!(text.layouts.gauge_bytes(), expected_bytes as usize + text.layouts.map_bytes());

    // Bit-exact match against a cold TextSystem laid out directly at Some(140.0).
    let mut cold = TextSystem::default();
    let reference = cold.layout_rich(sample, &[], style, 1.0, Some(140.0));
    assert_eq!(definite.len(), reference.len());
    assert_eq!(definite.width().to_bits(), reference.width().to_bits());
    assert_eq!(definite.full_width().to_bits(), reference.full_width().to_bits());
    assert_eq!(definite.height().to_bits(), reference.height().to_bits());
    for (a, b) in definite.lines().zip(reference.lines()) {
        assert_eq!(a.text_range(), b.text_range());
        assert_eq!(a.metrics().advance.to_bits(), b.metrics().advance.to_bits());
    }

    // Subsequent MaxContent probe in the same commit re-breaks from Definite without re-shaping.
    let second_probe = text.layout_rich(sample, &[], style, 1.0, None);
    assert_eq!(text.shaped, 1, "follow-up MaxContent probe must not re-shape");
    assert_eq!(second_probe.len(), 1);
    assert_eq!(text.cached_layout_count(), 2);
}

#[test]
fn same_commit_two_definite_widths_keep_both_and_held_max_content_clones_safely() {
    use std::rc::Rc;

    // 1. Two distinct Definite widths in the same commit must NOT clobber the first entry.
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Identical wrapping paragraph placed in two containers of different definite widths.";
    let w1 = text.layout_rich(sample, &[], style, 1.0, Some(220.0));
    let w1_ptr = Rc::as_ptr(&w1);
    drop(w1); // strong_count == 1, yet used == g and constrained -> must NOT be moved!

    let w2 = text.layout_rich(sample, &[], style, 1.0, Some(130.0));
    assert_ne!(Rc::as_ptr(&w2), w1_ptr, "same-commit Definite(w1) -> Definite(w2) must keep both entries");
    assert_eq!(text.cached_layout_count(), 2);
    let rebroken_before = text.rebroken;
    let w1_again = text.layout_rich(sample, &[], style, 1.0, Some(220.0));
    assert_eq!(Rc::as_ptr(&w1_again), w1_ptr, "first definite width stays cached for place_text hit");
    assert_eq!(text.rebroken, rebroken_before);

    // 2. A held MaxContent Rc (strong_count > 1) must still clone safely without mutating the caller.
    let mut held_sys = TextSystem::default();
    let held = held_sys.layout_rich(sample, &[], style, 1.0, None);
    let held_id = held_sys.layout_id(&held).expect("held layout stamped");
    let held_full_w = held.full_width();
    assert_eq!(held.len(), 1);

    let wrapped = held_sys.layout_rich(sample, &[], style, 1.0, Some(130.0));
    assert!(!Rc::ptr_eq(&held, &wrapped), "held MaxContent Rc must not be mutated in place");
    assert_eq!(held.len(), 1, "caller's held MaxContent layout stays intact");
    assert_eq!(held.full_width().to_bits(), held_full_w.to_bits());
    assert_eq!(held_sys.layout_id(&held), Some(held_id));
    assert!(wrapped.len() > 1);
    assert_eq!(held_sys.cached_layout_count(), 2);
}

#[test]
fn cross_commit_remeasure_stabilizes_without_ping_pong_rebreaks() {
    use std::rc::Rc;

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "A wrapping paragraph re-measured across consecutive commits during tab switches or scroll-back.";

    // Commit g: cold MaxContent probe moves into Definite(140.0) in place (1 shape, 1 rebreak, 1 entry).
    let probe = text.layout_rich(sample, &[], style, 1.0, None);
    let ptr = Rc::as_ptr(&probe);
    drop(probe);
    let def0 = text.layout_rich(sample, &[], style, 1.0, Some(140.0));
    assert_eq!(Rc::as_ptr(&def0), ptr);
    assert_eq!((text.shaped, text.rebroken, text.cached_layout_count()), (1, 1, 1));
    drop(def0);
    text.end_commit();

    // Commit g+1: repeat MaxContent probe clones instead of evicting Definite(140.0), so Definite(140.0) hits.
    drop(text.layout_rich(sample, &[], style, 1.0, None));
    assert_eq!(text.rebroken, 2, "repeat MaxContent re-breaks once from Definite without evicting it");
    let def1 = text.layout_rich(sample, &[], style, 1.0, Some(140.0));
    assert_eq!(Rc::as_ptr(&def1), ptr, "prior-commit Definite(140.0) stays cached and hits directly");
    assert_eq!((text.shaped, text.rebroken, text.cached_layout_count()), (1, 2, 2));
    drop(def1);
    text.end_commit();

    // Commit g+2+: both MaxContent and Definite(140.0) hit with 0 extra re-breaks and 0 reshapes!
    for _ in 0..3 {
        let p = text.layout_rich(sample, &[], style, 1.0, None);
        let d = text.layout_rich(sample, &[], style, 1.0, Some(140.0));
        assert_eq!(p.len(), 1);
        assert_eq!(Rc::as_ptr(&d), ptr);
        drop((p, d));
        text.end_commit();
    }
    assert_eq!((text.shaped, text.rebroken), (1, 2), "g+2+ commits must incur zero extra re-breaks");
}

#[test]
fn single_line_wide_hit_clears_unconstrained_and_keep_prepared_preserves_flags() {
    use std::rc::Rc;

    // 1. None -> Some(wide) (single-line fast path) -> Some(narrow) in the same commit must NOT move/restamp wide.
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Short label that fits wide and wraps narrow";
    let probe = text.layout_rich(sample, &[], style, 1.0, None);
    let wide_ptr = Rc::as_ptr(&probe);
    let wide_id = text.layout_id(&probe).expect("probe id");
    drop(probe);

    let wide = text.layout_rich(sample, &[], style, 1.0, Some(500.0));
    assert_eq!(Rc::as_ptr(&wide), wide_ptr, "single-line fast path reuses probe Rc");
    assert_eq!(text.layout_id(&wide), Some(wide_id));
    drop(wide);

    let narrow = text.layout_rich(sample, &[], style, 1.0, Some(80.0));
    assert_ne!(Rc::as_ptr(&narrow), wide_ptr, "narrow wrap must not clobber entry that served Some(wide)");
    assert!(narrow.len() > 1);
    assert_eq!(text.cached_layout_count(), 2);

    // 2. keep_prepared preserves UNCONSTRAINED_BIT and moving preserves prepared_pass().
    let mut prep = TextSystem::default();
    let before = prep.layout_keys();
    let p = prep.layout_rich(sample, &[], style, 1.0, None);
    let p_ptr = Rc::as_ptr(&p);
    drop(p);
    assert_eq!(prep.keep_prepared(&before, 1 << 20), 1);
    let entry_before = prep.layouts.values().next().expect("prepared entry");
    assert!(entry_before.is_unconstrained(), "keep_prepared must preserve UNCONSTRAINED_BIT");
    let pass = entry_before.prepared_pass();
    assert_ne!(pass, 0, "keep_prepared must record non-zero prepared pass");

    // Moving the prepared unconstrained probe to Definite(80.0) in the same commit preserves prepared_pass().
    let moved = prep.layout_rich(sample, &[], style, 1.0, Some(80.0));
    assert_eq!(Rc::as_ptr(&moved), p_ptr, "prepared unconstrained probe still moves in place");
    let entry_after = prep.layouts.values().next().expect("moved entry");
    assert_eq!(entry_after.prepared_pass(), pass, "in-place move must preserve prepared_pass");
    assert!(!entry_after.is_unconstrained());
}

#[test]
fn layouts_gauge_accounts_for_map_capacity_slack_and_shrinks_on_rest() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Populate enough distinct entries to grow Cache::map capacity well past the 64-entry trim floor.
    for i in 0..320 {
        let s = format!("layout capacity slack entry #{i}");
        let _ = text.layout_rich(&s, &[], style, 1.0, None);
    }
    text.end_commit();
    let peak_cap = text.layouts.capacity();
    let peak_map_bytes = text.layouts.map_bytes();
    assert!(peak_cap >= 320);
    assert_eq!(text.layouts.gauge_bytes(), text.layouts.total_bytes() as usize + peak_map_bytes);

    // Next commit uses only one layout; rest() drops stale entries AND shrinks map capacity,
    // reducing both map_bytes() and gauge_bytes().
    let _ = text.layout_rich("single surviving layout", &[], style, 1.0, None);
    text.end_commit();
    text.rest();

    assert_eq!(text.layouts.len(), 1);
    assert!(text.layouts.capacity() < peak_cap, "rest() must shrink sparse Cache::map capacity");
    assert!(text.layouts.map_bytes() < peak_map_bytes);
    assert_eq!(
        text.layouts.gauge_bytes(),
        text.layouts.total_bytes() as usize + text.layouts.map_bytes(),
    );
}

#[cfg(target_os = "windows")]
#[test]
fn soft_trim_retires_direct_write_faces_above_soft_cap() {
    let mut text = TextSystem::default();
    text.set_font_smoothing(crate::FontSmoothing::DirectWrite);
    text.set_glyph_inks(rune_core::color::Color::WHITE, &[]);
    let style = TextStyle::new(16.0, 400.0);
    let layout = text.layout_rich("DirectWrite soft cap", &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());

    let (faces_before, sources_before) = text.raster.windows.direct_write_cached_counts();
    assert!(faces_before > 0 && faces_before <= 64 && sources_before > 0);

    // Seed > 64 cached face entries so soft trim_unused() must retire the DirectWrite loader/faces.
    text.raster.windows.direct_write_insert_dummy_faces_for_test(65);
    assert!(text.raster.windows.direct_write_cached_counts().0 > 64);

    text.trim_unused();
    assert_eq!(text.raster.windows.direct_write_cached_counts(), (0, 0), "soft trim must retire >64 DirectWrite faces");
    assert_eq!(text.raster.windows.direct_write_loader_file_count(), 0, "soft trim must retire DirectWrite loader");

    // Subsequent rasterization lazily recreates the loader and renders cleanly.
    text.release_masks();
    quads.clear();
    text.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());
    assert!(text.raster.windows.direct_write_cached_counts().0 > 0);
}

#[test]
fn active_trim_unused_preserves_color_slots_and_sweeps_blob_cache_while_rest_evicts_unshown() {
    let mut text = TextSystem::default();
    let stale_px = rune_image::pixels::Pixels::new();
    stale_px.set(1, 1, vec![1, 2, 3, 255]);
    let shown_px = rune_image::pixels::Pixels::new();
    shown_px.set(4, 4, vec![9; 64]);
    text.raster.color_pixels = vec![stale_px, shown_px];
    text.raster.color_used = vec![false, true];
    let stale = crate::atlas::GlyphKey::new(1, 0, 1, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let shown = crate::atlas::GlyphKey::new(1, 0, 2, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    text.raster.color_glyphs.insert(stale, crate::atlas::ColorGlyph { index: 1, used: false, left: 0, top: 0, w: 1024, h: 512 });
    text.raster.color_glyphs.insert(shown, crate::atlas::ColorGlyph { index: 2, used: false, left: 0, top: 0, w: 4, h: 4 });
    text.raster.color_bytes = 1024 * 512 * 4 + 64;

    // Active trim_unused() runs blobs::trim_idle() safely while never renumbering live colour slots.
    let epoch0 = text.raster.color_epoch;
    text.trim_unused();
    assert_eq!(text.raster.color_pixels.len(), 2);
    assert_eq!(text.raster.color_epoch, epoch0);

    // Idle rest() evicts the unshown burst while preserving the shown slot without epoch churn on repeat.
    text.rest();
    assert!(!text.raster.color_glyphs.contains_key(&stale));
    assert_eq!(text.raster.color_glyphs[&shown].index, 1);
    assert_eq!(text.raster.color_pixels.len(), 1);
    assert_eq!(text.raster.color_bytes, 64);
    assert_eq!(text.raster.color_epoch, epoch0.wrapping_add(1));

    text.rest();
    assert_eq!(text.raster.color_pixels.len(), 1);
    assert_eq!(text.raster.color_epoch, epoch0.wrapping_add(1));
}
