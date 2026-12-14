#![forbid(unsafe_code)]

use crate::prelude::*;
use crate::{BaselineLayoutStore, CacheOverflowPool, CompactCache, LayoutStore, NO_OVERFLOW};
use taffy::tree::{Baselines, LayoutInput, LayoutOutput, RequestedAxis, RunMode, SizingMode};

fn assert_box_bits_eq(actual: BoxLayout, expected: BoxLayout, label: &str) {
    assert_eq!(
        [actual.x, actual.y, actual.w, actual.h].map(f32::to_bits),
        [expected.x, expected.y, expected.w, expected.h].map(f32::to_bits),
        "{label}: box rect mismatch (actual={actual:?}, expected={expected:?})"
    );
    assert_eq!(
        actual.inset.map(f32::to_bits),
        expected.inset.map(f32::to_bits),
        "{label}: inset mismatch (actual={actual:?}, expected={expected:?})"
    );
}

#[test]
fn parent_width_resize_hits_compact_cache_for_fixed_leaves_and_recomputes_percent_and_aspect_children() {
    // Part 1: Fixed-width container + fixed-size leaves + fixed-content leaves under live
    // viewport width resize must hit CompactCache with zero CacheOverflowPool allocations.
    let mut fixed_store = LayoutStore::new();
    let mut root_st = CompactStyle::rune_base(FlexDirection::Column);
    root_st.set_width(percent(1.0));
    root_st.set_height(percent(1.0));

    let mut card_st = CompactStyle::rune_base(FlexDirection::Row);
    card_st.set_width(length(240.0));
    card_st.set_height(length(32.0));
    card_st.set_padding_all(4.0);

    let mut fixed_leaf_st = CompactStyle::rune_base(FlexDirection::Row);
    fixed_leaf_st.set_width(length(64.0));
    fixed_leaf_st.set_height(length(20.0));

    let auto_leaf_st = CompactStyle::rune_base(FlexDirection::Row);

    fixed_store.begin_commit();
    let mut card_slots = Vec::new();
    let mut leaf_slots = Vec::new();
    let mut next_idx = 1u32;
    let mut next_key = 10u64;
    for _ in 0..8 {
        let cm = fixed_store.begin_children();
        let lm1 = fixed_store.begin_children();
        let (l1, _) = fixed_store.sync_node(
            next_key,
            next_idx,
            fixed_leaf_st.clone(),
            Some(next_key),
            false,
            lm1,
            false,
        );
        next_key += 1;
        next_idx += 1;
        let lm2 = fixed_store.begin_children();
        let (l2, _) = fixed_store.sync_node(
            next_key,
            next_idx,
            auto_leaf_st.clone(),
            Some(next_key),
            false,
            lm2,
            false,
        );
        next_key += 1;
        next_idx += 1;
        fixed_store.push_child(l1);
        fixed_store.push_child(l2);
        let (card, _) =
            fixed_store.sync_node(next_key, next_idx, card_st.clone(), None, false, cm, true);
        next_key += 1;
        next_idx += 1;
        leaf_slots.push(l1);
        leaf_slots.push(l2);
        card_slots.push(card);
    }
    let rm = fixed_store.begin_children();
    for &c in &card_slots {
        fixed_store.push_child(c);
    }
    let (mut fixed_root, _) = fixed_store.sync_node(1, 0, root_st.clone(), None, false, rm, true);
    fixed_store.end_commit(&mut fixed_root, |_, _| {});

    let measure_fixed = |inputs, _ctx: Option<usize>, style: &CompactStyle| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size {
            width: 48.0,
            height: 16.0,
        })
    };

    let room0 = Size {
        width: AvailableSpace::Definite(800.0),
        height: AvailableSpace::Definite(600.0),
    };
    fixed_store.compute_layout(fixed_root, room0, measure_fixed);
    let baseline_cards: Vec<_> = card_slots.iter().map(|&s| fixed_store.box_layout(s)).collect();
    let baseline_leaves: Vec<_> = leaf_slots.iter().map(|&s| fixed_store.box_layout(s)).collect();
    let overflow_after_first = fixed_store.storage_stats().cold_cache_bytes;

    for w in [820.0, 840.0, 880.0, 920.0, 960.0] {
        let mut leaf_calls = 0usize;
        fixed_store.compute_layout(
            fixed_root,
            Size {
                width: AvailableSpace::Definite(w),
                height: AvailableSpace::Definite(600.0),
            },
            |inputs, ctx, style| {
                leaf_calls += 1;
                measure_fixed(inputs, ctx, style)
            },
        );
        assert_eq!(
            leaf_calls, 0,
            "width resize to {w} must hit CompactCache on fixed containers/leaves without re-measuring"
        );
        assert_eq!(
            fixed_store.last_computed_nodes(),
            1,
            "only root should recompute at width {w}; all fixed cards must hit cache"
        );
        assert_eq!(
            fixed_store.storage_stats().cold_cache_bytes,
            overflow_after_first,
            "width resize to {w} must allocate 0 new CacheOverflowPool entries"
        );
        for (i, &s) in card_slots.iter().enumerate() {
            assert_box_bits_eq(fixed_store.box_layout(s), baseline_cards[i], "fixed card");
        }
        for (i, &s) in leaf_slots.iter().enumerate() {
            assert_box_bits_eq(fixed_store.box_layout(s), baseline_leaves[i], "fixed leaf");
        }
    }

    // Direct flex-row fixed-content leaves under a resizing viewport width must also hit
    // CompactCache on both ComputeSize and PerformLayout with 0 CacheOverflowPool allocations.
    let mut row_leaf_store = LayoutStore::new();
    let mut row_root_st = CompactStyle::rune_base(FlexDirection::Row);
    row_root_st.set_width(percent(1.0));
    row_root_st.set_height(length(40.0));
    row_root_st.set_align_items(AlignItems::FLEX_START);
    row_leaf_store.begin_commit();
    let mut direct_leaves = Vec::new();
    for i in 0..16u64 {
        let lm = row_leaf_store.begin_children();
        let (ls, _) = row_leaf_store.sync_node(
            10 + i,
            (i + 1) as u32,
            fixed_leaf_st.clone(),
            Some(10 + i),
            false,
            lm,
            false,
        );
        direct_leaves.push(ls);
    }
    let rrm = row_leaf_store.begin_children();
    for &ls in &direct_leaves {
        row_leaf_store.push_child(ls);
    }
    let (mut row_root, _) = row_leaf_store.sync_node(1, 0, row_root_st, None, false, rrm, true);
    row_leaf_store.end_commit(&mut row_root, |_, _| {});
    row_leaf_store.compute_layout_with_parent_independent_measure(row_root, room0, measure_fixed);
    let row_overflow_after_first = row_leaf_store.storage_stats().cold_cache_bytes;
    assert!(
        row_leaf_store.cache_overflows.live_count() <= 1,
        "only the overflowing row root (16 * 64 > 800) may spill overflow_br to ColdFinalOutput"
    );
    for w in [820.0, 860.0, 900.0, 940.0] {
        let mut calls = 0usize;
        row_leaf_store.compute_layout_with_parent_independent_measure(
            row_root,
            Size {
                width: AvailableSpace::Definite(w),
                height: AvailableSpace::Definite(40.0),
            },
            |inputs, ctx, style| {
                calls += 1;
                measure_fixed(inputs, ctx, style)
            },
        );
        assert_eq!(calls, 0, "direct fixed leaves in resizing flex row must hit cache at width={w}");
        assert_eq!(
            row_leaf_store.storage_stats().cold_cache_bytes,
            row_overflow_after_first,
            "direct fixed leaves must allocate 0 new overflow entries at width={w}"
        );
    }

    // Part 2: Children whose size, padding, border, block margin, aspect_ratio, flex_basis, or
    // inset depend on parent width must recompute bit-identically to upstream Taffy.
    let child_styles: Vec<(&str, CompactStyle)> = vec![
        ("pct-width", CompactStyle::from_style(Style {
            size: Size { width: percent(0.5), height: length(20.0) },
            ..Style::DEFAULT
        })),
        ("pct-pad-top", CompactStyle::from_style(Style {
            size: Size { width: length(100.0), height: auto() },
            padding: Rect { left: length(0.0), right: length(0.0), top: percent(0.05), bottom: length(0.0) },
            ..Style::DEFAULT
        })),
        ("pct-pad-left", CompactStyle::from_style(Style {
            size: Size { width: auto(), height: length(24.0) },
            padding: Rect { left: percent(0.1), right: length(0.0), top: length(0.0), bottom: length(0.0) },
            ..Style::DEFAULT
        })),
        ("pct-border-top", CompactStyle::from_style(Style {
            size: Size { width: length(100.0), height: auto() },
            border: Rect { left: length(0.0), right: length(0.0), top: percent(0.02), bottom: length(0.0) },
            ..Style::DEFAULT
        })),
        ("pct-margin-block", CompactStyle::from_style(Style {
            display: Display::Block,
            size: Size { width: length(80.0), height: length(20.0) },
            margin: Rect { left: length(0.0), right: length(0.0), top: percent(0.05), bottom: percent(0.02) },
            ..Style::DEFAULT
        })),
        ("aspect-ratio", CompactStyle::from_style(Style {
            size: Size { width: percent(0.25), height: auto() },
            aspect_ratio: Some(2.0),
            ..Style::DEFAULT
        })),
        ("pct-flex-basis", CompactStyle::from_style(Style {
            flex_basis: percent(0.3),
            size: Size { width: auto(), height: length(20.0) },
            ..Style::DEFAULT
        })),
        ("pct-inset-rel", CompactStyle::from_style(Style {
            position: Position::Relative,
            size: Size { width: length(60.0), height: length(20.0) },
            inset: Rect { left: percent(0.1), right: auto(), top: auto(), bottom: auto() },
            ..Style::DEFAULT
        })),
    ];

    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    // Build both under a Flex Row parent (exercises flex_basis + inset) and a Block parent
    // (exercises block vertical % margin collapsing).
    let row_parent_st = CompactStyle::from_style(Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        size: Size { width: percent(1.0), height: auto() },
        ..Style::DEFAULT
    });
    let block_parent_st = CompactStyle::from_style(Style {
        display: Display::Block,
        size: Size { width: percent(1.0), height: auto() },
        ..Style::DEFAULT
    });

    comp.begin_commit();
    base.begin_commit();
    let mut comp_kids = Vec::new();
    let mut base_kids = Vec::new();
    for (i, (_name, st)) in child_styles.iter().enumerate() {
        let key = 100 + i as u64;
        let idx = (i + 2) as u32;
        let cm = comp.begin_children();
        let (cs, _) = comp.sync_node(key, idx, st.clone(), Some(key), false, cm, false);
        let bm = base.begin_children();
        let (bs, _) = base.sync_node(key, idx, st.clone(), Some(key), false, bm, false);
        comp_kids.push(cs);
        base_kids.push(bs);
    }
    let cm_row = comp.begin_children();
    let bm_row = base.begin_children();
    for i in 0..child_styles.len() {
        if i != 4 {
            comp.push_child(comp_kids[i]);
            base.push_child(base_kids[i]);
        }
    }
    let (c_row, _) = comp.sync_node(2, 1, row_parent_st.clone(), None, false, cm_row, true);
    let (b_row, _) = base.sync_node(2, 1, row_parent_st, None, false, bm_row, true);

    let cm_blk = comp.begin_children();
    comp.push_child(comp_kids[4]);
    let (c_blk, _) = comp.sync_node(3, 99, block_parent_st.clone(), None, false, cm_blk, true);
    let bm_blk = base.begin_children();
    base.push_child(base_kids[4]);
    let (b_blk, _) = base.sync_node(3, 99, block_parent_st, None, false, bm_blk, true);

    let cm_root = comp.begin_children();
    comp.push_child(c_row);
    comp.push_child(c_blk);
    let (mut c_root, _) = comp.sync_node(1, 0, root_st.clone(), None, false, cm_root, true);
    comp.end_commit(&mut c_root, |_, _| {});

    let bm_root = base.begin_children();
    base.push_child(b_row);
    base.push_child(b_blk);
    let (mut b_root, _) = base.sync_node(1, 0, root_st, None, false, bm_root, true);
    base.end_commit(&mut b_root, |_, _| {});

    let measure_any = |inputs, _ctx: Option<usize>, style: &CompactStyle| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size {
            width: 30.0,
            height: 14.0,
        })
    };

    for w in [400.0, 640.0, 960.0, 520.0] {
        let room = Size {
            width: AvailableSpace::Definite(w),
            height: AvailableSpace::Definite(400.0),
        };
        comp.compute_layout_with_parent_independent_measure(c_root, room, measure_any);
        base.compute_layout(b_root, room, measure_any);
        assert_box_bits_eq(comp.box_layout(c_root), base.box_layout(b_root), "root");
        assert_box_bits_eq(comp.box_layout(c_row), base.box_layout(b_row), "row");
        assert_box_bits_eq(comp.box_layout(c_blk), base.box_layout(b_blk), "block");
        for (i, (name, _)) in child_styles.iter().enumerate() {
            assert_box_bits_eq(
                comp.box_layout(comp_kids[i]),
                base.box_layout(base_kids[i]),
                &format!("{name} @ width={w}"),
            );
        }
    }
}

#[test]
fn parent_height_resize_hits_cache_for_fixed_leaves_and_recomputes_percent_height_leaves() {
    let mut comp = LayoutStore::new();
    let mut base = BaselineLayoutStore::new();

    let mut root_st = CompactStyle::rune_base(FlexDirection::Row);
    root_st.set_width(percent(1.0));
    root_st.set_height(percent(1.0));
    root_st.set_align_items(AlignItems::FLEX_START);

    let mut fixed_st = CompactStyle::rune_base(FlexDirection::Row);
    fixed_st.set_width(length(100.0));
    fixed_st.set_height(length(24.0));

    let mut pct_h_st = CompactStyle::rune_base(FlexDirection::Row);
    pct_h_st.set_width(length(100.0));
    pct_h_st.set_height(percent(0.5));

    comp.begin_commit();
    base.begin_commit();
    let cm1 = comp.begin_children();
    let (c_fixed, _) = comp.sync_node(10, 1, fixed_st.clone(), Some(10), false, cm1, false);
    let cm2 = comp.begin_children();
    let (c_pct, _) = comp.sync_node(11, 2, pct_h_st.clone(), Some(11), false, cm2, false);
    let cmr = comp.begin_children();
    comp.push_child(c_fixed);
    comp.push_child(c_pct);
    let (mut c_root, _) = comp.sync_node(1, 0, root_st.clone(), None, false, cmr, true);
    comp.end_commit(&mut c_root, |_, _| {});

    let bm1 = base.begin_children();
    let (b_fixed, _) = base.sync_node(10, 1, fixed_st, Some(10), false, bm1, false);
    let bm2 = base.begin_children();
    let (b_pct, _) = base.sync_node(11, 2, pct_h_st, Some(11), false, bm2, false);
    let bmr = base.begin_children();
    base.push_child(b_fixed);
    base.push_child(b_pct);
    let (mut b_root, _) = base.sync_node(1, 0, root_st, None, false, bmr, true);
    base.end_commit(&mut b_root, |_, _| {});

    let measure_leaf = |inputs, _ctx: Option<usize>, style: &CompactStyle| {
        crate::compute_leaf_layout(inputs, style, |_, _| Size {
            width: 50.0,
            height: 20.0,
        })
    };

    comp.compute_layout_with_parent_independent_measure(
        c_root,
        Size {
            width: AvailableSpace::Definite(400.0),
            height: AvailableSpace::Definite(400.0),
        },
        measure_leaf,
    );
    base.compute_layout(
        b_root,
        Size {
            width: AvailableSpace::Definite(400.0),
            height: AvailableSpace::Definite(400.0),
        },
        measure_leaf,
    );
    assert_box_bits_eq(comp.box_layout(c_fixed), base.box_layout(b_fixed), "fixed h=400");
    assert_box_bits_eq(comp.box_layout(c_pct), base.box_layout(b_pct), "pct h=400");

    for h in [500.0, 620.0, 320.0] {
        let mut fixed_calls = 0usize;
        let room = Size {
            width: AvailableSpace::Definite(400.0),
            height: AvailableSpace::Definite(h),
        };
        comp.compute_layout_with_parent_independent_measure(c_root, room, |inputs, ctx, style| {
            if ctx == Some(1) {
                fixed_calls += 1;
            }
            measure_leaf(inputs, ctx, style)
        });
        base.compute_layout(b_root, room, measure_leaf);
        assert_eq!(
            fixed_calls, 0,
            "fixed-height leaf must hit cache when only parent_size.height changes to {h}"
        );
        assert_box_bits_eq(
            comp.box_layout(c_fixed),
            base.box_layout(b_fixed),
            &format!("fixed h={h}"),
        );
        assert_box_bits_eq(
            comp.box_layout(c_pct),
            base.box_layout(b_pct),
            &format!("pct h={h}"),
        );
        assert_eq!(comp.box_layout(c_pct).h, h * 0.5);
    }
}
#[test]
fn generic_compute_layout_does_not_mask_custom_parent_dependent_leaf_measurer() {
    let mut store = LayoutStore::new();
    let mut root_st = CompactStyle::rune_base(FlexDirection::Row);
    root_st.set_width(percent(1.0));
    root_st.set_height(percent(1.0));
    root_st.set_align_items(AlignItems::FLEX_START);

    // Leaf style itself has no `%` properties, so style alone looks parent-independent,
    // but the custom measurer directly reads `inputs.parent_size.{width, height}`.
    let mut leaf_st = CompactStyle::rune_base(FlexDirection::Row);
    leaf_st.set_width(length(100.0));
    leaf_st.set_height(length(24.0));

    store.begin_commit();
    let lm = store.begin_children();
    let (leaf, _) = store.sync_node(10, 1, leaf_st, Some(10), false, lm, false);
    let rm = store.begin_children();
    store.push_child(leaf);
    let (mut root, _) = store.sync_node(1, 0, root_st, None, false, rm, true);
    store.end_commit(&mut root, |_, _| {});

    let mut seen_parents: Vec<Size<Option<f32>>> = Vec::new();
    for (w, h) in [(400.0, 300.0), (520.0, 300.0), (520.0, 420.0)] {
        seen_parents.clear();
        store.compute_layout(
            root,
            Size {
                width: AvailableSpace::Definite(w),
                height: AvailableSpace::Definite(h),
            },
            |inputs, _, _| {
                seen_parents.push(inputs.parent_size);
                let base = inputs.parent_size.width.unwrap_or(0.0) * 0.25
                    + inputs.parent_size.height.unwrap_or(0.0) * 0.1;
                let mut out = LayoutOutput::from_outer_size(Size { width: 100.0, height: 24.0 });
                out.baselines = Baselines::from_first(Some(base));
                out
            },
        );
        assert!(
            seen_parents.contains(&Size { width: Some(w), height: Some(h) }),
            "generic compute_layout must re-invoke custom leaf measurer at ({w}, {h}), got {seen_parents:?}"
        );
        assert_eq!(store.first_baseline(leaf), Some(w * 0.25 + h * 0.1));
    }
}

#[test]
fn compute_size_lookup_compares_both_canonicalized_parent_axes() {
    let make_input = |kd_w: Option<f32>, pw: Option<f32>, ph: Option<f32>, axis: RequestedAxis| LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::InherentSize,
        axis,
        known_dimensions: Size { width: kd_w, height: None },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size { width: pw, height: ph },
        available_space: Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        },
        vertical_margins_are_collapsible: Line::FALSE,
    };

    // 1. Height-dependent node (`ignore_parent_h = false`) must MISS on parent height change
    //    for both inline m0 and overflow slot 1, while still respecting RequestedAxis::Both.
    let mut pool = CacheOverflowPool::new();
    let mut ov = NO_OVERFLOW;
    let mut cache = CompactCache::new();

    let in_m0 = make_input(Some(100.0), Some(800.0), Some(400.0), RequestedAxis::Both);
    let out_m0 = LayoutOutput::from_outer_size(Size { width: 100.0, height: 200.0 });
    cache.store_masked(&mut ov, &mut pool, &in_m0, out_m0.clone(), false, false);
    assert_eq!(ov, NO_OVERFLOW);

    // Same parent height with narrower RequestedAxis::Vertical hits m0.
    let q_vert = make_input(Some(100.0), Some(800.0), Some(400.0), RequestedAxis::Vertical);
    assert_eq!(cache.get_masked(ov, &pool, &q_vert, false, false), Some(out_m0.clone()));

    // Different parent height MUST MISS m0 when ignore_parent_h is false.
    let q_h500 = make_input(Some(100.0), Some(800.0), Some(500.0), RequestedAxis::Both);
    assert_eq!(cache.get_masked(ov, &pool, &q_h500, false, false), None);

    // Store a second ComputeSize entry (allocating overflow slot 1) and verify height mismatch
    // misses overflow slot 1 too.
    let out_ov = LayoutOutput::from_outer_size(Size { width: 100.0, height: 250.0 });
    cache.store_masked(&mut ov, &mut pool, &q_h500, out_ov.clone(), false, false);
    assert_ne!(ov, NO_OVERFLOW);
    assert_eq!(cache.get_masked(ov, &pool, &q_h500, false, false), Some(out_ov.clone()));
    let q_h600 = make_input(Some(100.0), Some(800.0), Some(600.0), RequestedAxis::Both);
    assert_eq!(cache.get_masked(ov, &pool, &q_h600, false, false), None);

    // 2. Width-invariant, height-dependent node (`ignore_parent_w = true, ignore_parent_h = false`):
    //    hits across parent width changes, misses across parent height changes.
    let mut ov2 = NO_OVERFLOW;
    let mut cache2 = CompactCache::new();
    cache2.store_masked(&mut ov2, &mut pool, &in_m0, out_m0.clone(), true, false);
    let q_w960_h400 = make_input(Some(100.0), Some(960.0), Some(400.0), RequestedAxis::Vertical);
    assert_eq!(cache2.get_masked(ov2, &pool, &q_w960_h400, true, false), Some(out_m0.clone()));
    let q_w960_h500 = make_input(Some(100.0), Some(960.0), Some(500.0), RequestedAxis::Both);
    assert_eq!(cache2.get_masked(ov2, &pool, &q_w960_h500, true, false), None);

    // 3. Height-invariant node (`ignore_parent_h = true`) hits across all parent heights.
    let mut ov3 = NO_OVERFLOW;
    let mut cache3 = CompactCache::new();
    cache3.store_masked(&mut ov3, &mut pool, &in_m0, out_m0.clone(), true, true);
    assert_eq!(cache3.get_masked(ov3, &pool, &q_w960_h500, true, true), Some(out_m0));
}

#[test]
fn compact_cache_overflow_br_elides_cold_when_equal_and_preserves_signed_zero_bits() {
    let final_in = LayoutInput {
        run_mode: RunMode::PerformLayout,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size { width: Some(120.0), height: None },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size { width: Some(300.0), height: Some(200.0) },
        available_space: Size {
            width: AvailableSpace::Definite(300.0),
            height: AvailableSpace::Definite(200.0),
        },
        vertical_margins_are_collapsible: Line::FALSE,
    };

    let mut pool = CacheOverflowPool::new();
    let mut ov = NO_OVERFLOW;
    let mut cache = CompactCache::new();

    // 1. overflow_br == size (bit-exact): stays inline with zero cold_final allocation.
    let eq_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 120.0, height: 48.0 },
        Rect { left: 0.0, top: 0.0, right: 120.0, bottom: 48.0 },
        Baselines::from_first(Some(12.0)),
    );
    cache.store(&mut ov, &mut pool, &final_in, eq_out.clone());
    assert_eq!(ov, NO_OVERFLOW, "overflow_br == size must not allocate cold_final");
    assert_eq!(pool.live_count(), 0);
    let got_eq = cache.get(ov, &pool, &final_in).expect("hit");
    assert_eq!(got_eq, eq_out);
    assert_eq!(got_eq.scrollable_overflow_rect.right.to_bits(), 120.0_f32.to_bits());
    assert_eq!(got_eq.scrollable_overflow_rect.bottom.to_bits(), 48.0_f32.to_bits());

    // 2. overflow_br != size: spills exact overflow_br into cold_final.
    let diff_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 120.0, height: 48.0 },
        Rect { left: 0.0, top: 0.0, right: 185.5, bottom: 92.25 },
        Baselines::from_first(Some(12.0)),
    );
    cache.store(&mut ov, &mut pool, &final_in, diff_out.clone());
    assert_ne!(ov, NO_OVERFLOW, "overflow_br != size must allocate cold_final");
    assert_eq!(pool.live_count(), 1);
    let got_diff = cache.get(ov, &pool, &final_in).expect("hit");
    assert_eq!(got_diff, diff_out);
    assert_eq!(got_diff.scrollable_overflow_rect.right.to_bits(), 185.5_f32.to_bits());
    assert_eq!(got_diff.scrollable_overflow_rect.bottom.to_bits(), 92.25_f32.to_bits());

    // 3. Signed-zero mismatch (-0.0 vs +0.0) in overflow_br MUST spill and preserve exact bit pattern.
    let neg_zero_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 0.0, height: 0.0 },
        Rect { left: 0.0, top: 0.0, right: -0.0, bottom: 0.0 },
        Baselines::NONE,
    );
    cache.store(&mut ov, &mut pool, &final_in, neg_zero_out);
    assert_ne!(ov, NO_OVERFLOW, "-0.0 overflow_br vs +0.0 size must preserve bits in cold_final");
    assert_eq!(pool.live_count(), 1);
    let got_nz = cache.get(ov, &pool, &final_in).expect("hit");
    assert_eq!(got_nz.size.width.to_bits(), 0.0_f32.to_bits());
    assert_eq!(got_nz.scrollable_overflow_rect.right.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(got_nz.scrollable_overflow_rect.bottom.to_bits(), 0.0_f32.to_bits());

    // 4. Signed-zero mismatch in overflow_lt (-0.0 vs +0.0) also preserves exact bits.
    let neg_lt_out = LayoutOutput::from_sizes_and_baselines(
        Size { width: 10.0, height: 20.0 },
        Rect { left: -0.0, top: 0.0, right: 10.0, bottom: 20.0 },
        Baselines::NONE,
    );
    cache.store(&mut ov, &mut pool, &final_in, neg_lt_out);
    assert_ne!(ov, NO_OVERFLOW);
    let got_nlt = cache.get(ov, &pool, &final_in).expect("hit");
    assert_eq!(got_nlt.scrollable_overflow_rect.left.to_bits(), (-0.0_f32).to_bits());

    // 5. Leaf-style LayoutOutput::from_outer_size (overflow_br == ZERO with non-zero size)
    //    also stays inline with zero cold_final allocation and exact Rect::ZERO round-trip.
    let leaf_out = LayoutOutput::from_outer_size(Size { width: 120.0, height: 48.0 });
    cache.store(&mut ov, &mut pool, &final_in, leaf_out.clone());
    assert_eq!(ov, NO_OVERFLOW, "from_outer_size leaf must not allocate cold_final");
    assert_eq!(pool.live_count(), 0);
    let got_leaf = cache.get(ov, &pool, &final_in).expect("hit");
    assert_eq!(got_leaf, leaf_out);
    assert_eq!(got_leaf.scrollable_overflow_rect, Rect::ZERO);

    // 6. Overwriting back to overflow_br == size releases/avoids cold_final cleanly.
    cache.store(&mut ov, &mut pool, &final_in, eq_out.clone());
    assert_eq!(ov, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 0);
    assert_eq!(cache.get(ov, &pool, &final_in), Some(eq_out));
}
