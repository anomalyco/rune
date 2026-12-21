//! Parity and edge-case tests for `CulledColumnCache`, `step_uniform_culled_run`, and `cleared_runs`.

use rune_layout::prelude::*;
use rune_layout::{ScrollCullTarget, compute_leaf_layout};

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn add_node(st: &mut LayoutStore, key: u64, idx: u32, s: LayoutStyle, kids: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, s, None, false, m, false).0
}

fn assert_bit_eq(label: &str, a: BoxLayout, b: BoxLayout) {
    assert!(a.bit_eq(&b), "{label}: {a:?} != {b:?}");
}

fn assert_size_bit_eq(label: &str, a: Size<f32>, b: Size<f32>) {
    assert!(
        a.width.to_bits() == b.width.to_bits() && a.height.to_bits() == b.height.to_bits(),
        "{label}: {a:?} != {b:?}",
    );
}

fn build_viewport_scene(
    count: u32,
    root_w: f32,
    vp_h: f32,
    reverse_slots: bool,
    mut make_list: impl FnMut(&mut LayoutStyle),
    mut make_row: impl FnMut(u32) -> LayoutStyle,
) -> (
    LayoutStore,
    SlotId,
    SlotId,
    SlotId,
    Vec<SlotId>,
    Vec<SlotId>,
) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = vec![SlotId(0); count as usize];
    let mut leaves = vec![SlotId(0); count as usize];
    for step in 0..count {
        let i = if reverse_slots {
            count - 1 - step
        } else {
            step
        };
        let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_size(Size::new(length(32.0), length(10.0)));
        let leaf = add_node(&mut st, 20_000 + i as u64, 2_000 + step, leaf_s, &[]);
        let row = add_node(&mut st, 1_000 + i as u64, 10 + step, make_row(i), &[leaf]);
        leaves[i as usize] = leaf;
        rows[i as usize] = row;
    }
    let mut list_s = LayoutStyle::rune_base(FlexDirection::Column);
    list_s.set_width(percent(1.0));
    make_list(&mut list_s);
    let list = add_node(&mut st, 3, 2, list_s, &rows);
    let mut vp_s = LayoutStyle::rune_base(FlexDirection::Column);
    vp_s.set_width(percent(1.0));
    vp_s.set_grow(1.0);
    vp_s.set_min_height(length(0.0));
    vp_s.set_overflow(Overflow::Clip, Overflow::Scroll);
    let vp = add_node(&mut st, 2, 1, vp_s, &[list]);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(root_w), length(vp_h)));
    let root = add_node(&mut st, 1, 0, root_s, &[vp]);
    st.finish_flatten();
    (st, root, vp, list, rows, leaves)
}

fn uniform_row() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(percent(1.0));
    s.set_height(length(34.0));
    s.set_pad_left(12.0);
    s.set_pad_right(12.0);
    s.set_gap(10.0, 0.0);
    s
}

#[test]
fn relayout_width_toggle_matches_unculled_boxes_prev_boxes_and_written_bits() {
    let count = 96u32;
    for reverse in [false, true] {
        let label = if reverse {
            "reverse_slots"
        } else {
            "ascending_slots"
        };
        let (mut culled, c_root, c_vp, c_list, c_rows, c_leaves) =
            build_viewport_scene(count, 960.0, 300.0, reverse, |_| {}, |_| uniform_row());
        let (mut plain, p_root, _p_vp, p_list, p_rows, p_leaves) =
            build_viewport_scene(count, 960.0, 300.0, reverse, |_| {}, |_| uniform_row());

        for &(width, scroll_y) in &[
            (960.0, 0.0),
            (1280.0, 0.0),
            (960.0, 1200.0),
            (1280.0, 1200.0),
        ] {
            culled.clear_box_written();
            plain.clear_box_written();
            let mut cr = culled.style(c_root).clone();
            cr.set_size(Size::new(length(width), length(300.0)));
            culled.set_style_and_mark_ancestors(c_root, cr, []);
            let mut pr = plain.style(p_root).clone();
            pr.set_size(Size::new(length(width), length(300.0)));
            plain.set_style_and_mark_ancestors(p_root, pr, []);

            let pins = if scroll_y > 0.0 {
                vec![5, 80, 999]
            } else {
                vec![]
            };
            culled.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                c_list,
                c_vp,
                scroll_y,
                0.0,
                false,
                pins.clone(),
            )]);
            culled.compute_layout(c_root, Size::MAX_CONTENT, def_leaf);
            plain.compute_layout(p_root, Size::MAX_CONTENT, def_leaf);

            let res = culled.scroll_cull_targets()[0].result.expect(label);
            assert!(res.culled_count > 50, "{label} w={width} sy={scroll_y}");
            assert_eq!(
                culled.boxes_clean_since_apply(),
                plain.boxes_clean_since_apply()
            );
            assert_eq!(culled.has_any_box_written(), plain.has_any_box_written());
            assert_bit_eq(label, culled.box_layout(c_list), plain.box_layout(p_list));
            assert_size_bit_eq(
                label,
                culled.content_size(c_list),
                plain.content_size(p_list),
            );

            let mut c_cur = culled.prev_boxes_cursor();
            let mut p_cur = plain.prev_boxes_cursor();
            for i in 0..count as usize {
                assert_bit_eq(
                    label,
                    culled.box_layout(c_rows[i]),
                    plain.box_layout(p_rows[i]),
                );
                assert_eq!(
                    culled.is_box_written(c_rows[i]),
                    plain.is_box_written(p_rows[i]),
                    "{label} written row {i} w={width} sy={scroll_y}",
                );
                assert_bit_eq(
                    label,
                    culled.prev_box_layout(c_rows[i]),
                    plain.prev_box_layout(p_rows[i]),
                );
                assert_bit_eq(
                    label,
                    c_cur.prev_box_layout(c_rows[i]),
                    p_cur.prev_box_layout(p_rows[i]),
                );
                let in_active = (i as u32) == 0
                    || ((i as u32) >= res.active_start && (i as u32) < res.active_end)
                    || pins.contains(&(i as u32));
                if !in_active {
                    assert!(
                        !culled.has_cached_layout(c_rows[i]),
                        "{label} row {i} must stay uncached"
                    );
                } else {
                    assert_bit_eq(
                        label,
                        culled.box_layout(c_leaves[i]),
                        plain.box_layout(p_leaves[i]),
                    );
                }
            }
        }
    }
}

#[test]
fn interleaved_prev_boxes_bounded_insert_and_tail_overflow_parity() {
    let count = 90u32;
    let build = |arm: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut raw = Vec::with_capacity(count as usize);
        for i in 0..count {
            raw.push(add_node(
                &mut st,
                1_000 + i as u64,
                10 + i,
                uniform_row(),
                &[],
            ));
        }
        // Swap adjacent blocks of 3 (bounded insert <= 8) and move last 25 rows to front (tail > 16).
        let mut rows = Vec::with_capacity(count as usize);
        rows.extend_from_slice(&raw[65..90]);
        for chunk in raw[..65].chunks(3) {
            rows.extend(chunk.iter().rev().copied());
        }
        let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
        ls.set_width(percent(1.0));
        let list = add_node(&mut st, 3, 2, ls, &rows);
        let mut vp_s = LayoutStyle::rune_base(FlexDirection::Column);
        vp_s.set_size(Size::new(length(500.0), length(200.0)));
        vp_s.set_overflow(Overflow::Clip, Overflow::Scroll);
        let vp = add_node(&mut st, 2, 1, vp_s, &[list]);
        st.finish_flatten();
        if arm {
            st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                list,
                vp,
                0.0,
                0.0,
                false,
                vec![],
            )]);
        }
        st.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
        st.clear_box_written();
        let mut wide = st.style(vp).clone();
        wide.set_size(Size::new(length(760.0), length(200.0)));
        st.set_style_and_mark_ancestors(vp, wide, []);
        if arm {
            st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                list,
                vp,
                0.0,
                0.0,
                false,
                vec![],
            )]);
        }
        st.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
        (st, rows)
    };
    let (culled, c_rows) = build(true);
    let (plain, p_rows) = build(false);
    let mut c_cur = culled.prev_boxes_cursor();
    let mut p_cur = plain.prev_boxes_cursor();
    for i in 0..count as usize {
        assert_bit_eq(
            "interleaved box",
            culled.box_layout(c_rows[i]),
            plain.box_layout(p_rows[i]),
        );
        assert_eq!(
            culled.is_box_written(c_rows[i]),
            plain.is_box_written(p_rows[i])
        );
        assert_bit_eq(
            "interleaved prev",
            culled.prev_box_layout(c_rows[i]),
            plain.prev_box_layout(p_rows[i]),
        );
        assert_bit_eq(
            "interleaved cur",
            c_cur.prev_box_layout(c_rows[i]),
            p_cur.prev_box_layout(p_rows[i]),
        );
    }
}

#[test]
fn pct_margin_mixed_styles_align_change_and_rearm_parity() {
    let count = 80u32;
    let make_pct_row = |_: u32| {
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_width(percent(1.0));
        s.set_height(length(20.0));
        s.set_margin(Rect {
            left: length(0.0),
            right: length(0.0),
            top: percent(0.02),
            bottom: percent(0.01),
        });
        s
    };
    let (mut culled, c_root, c_vp, c_list, c_rows, _) =
        build_viewport_scene(count, 400.0, 160.0, false, |_| {}, make_pct_row);
    let (mut plain, p_root, _p_vp, p_list, p_rows, _) =
        build_viewport_scene(count, 400.0, 160.0, false, |_| {}, make_pct_row);
    for w in [400.0, 800.0, 300.0] {
        let mut cr = culled.style(c_root).clone();
        cr.set_size(Size::new(length(w), length(160.0)));
        culled.set_style_and_mark_ancestors(c_root, cr, []);
        let mut pr = plain.style(p_root).clone();
        pr.set_size(Size::new(length(w), length(160.0)));
        plain.set_style_and_mark_ancestors(p_root, pr, []);
        culled.set_scroll_cull_targets(vec![ScrollCullTarget::new(
            c_list,
            c_vp,
            0.0,
            0.0,
            false,
            vec![],
        )]);
        culled.compute_layout(c_root, Size::MAX_CONTENT, def_leaf);
        plain.compute_layout(p_root, Size::MAX_CONTENT, def_leaf);
        assert_bit_eq(
            "pct list",
            culled.box_layout(c_list),
            plain.box_layout(p_list),
        );
        assert_bit_eq(
            "pct last",
            culled.box_layout(c_rows[79]),
            plain.box_layout(p_rows[79]),
        );
    }

    // Disarming cull, running a full layout to populate caches, then re-arming clears them again.
    culled.clear_scroll_cull_targets();
    culled.mark_dirty_and_ancestors(c_list, [c_vp, c_root]);
    culled.compute_layout(c_root, Size::MAX_CONTENT, def_leaf);
    assert!(culled.has_cached_layout(c_rows[70]));
    culled.mark_dirty_and_ancestors(c_list, [c_vp, c_root]);
    culled.set_scroll_cull_targets(vec![ScrollCullTarget::new(
        c_list,
        c_vp,
        0.0,
        0.0,
        false,
        vec![],
    )]);
    culled.compute_layout(c_root, Size::MAX_CONTENT, def_leaf);
    assert!(!culled.has_cached_layout(c_rows[70]));

    // Mixed styles across width and `align_items` changes.
    let make_mixed = |i: u32| {
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_width(length(if i % 3 == 0 { 120.0 } else { 200.0 }));
        s.set_height(length(if i % 2 == 0 { 18.0 } else { 26.0 }));
        s
    };
    let (mut cm, cm_root, cm_vp, cm_list, cm_rows, _) =
        build_viewport_scene(count, 400.0, 160.0, false, |_| {}, make_mixed);
    let (mut pm, pm_root, pm_vp, pm_list, pm_rows, _) =
        build_viewport_scene(count, 400.0, 160.0, false, |_| {}, make_mixed);
    for (w, align) in [
        (400.0, AlignItems::FLEX_START),
        (600.0, AlignItems::CENTER),
        (600.0, AlignItems::FLEX_END),
    ] {
        let mut cl = cm.style(cm_list).clone();
        cl.set_align_items(align);
        cm.set_style_and_mark_ancestors(cm_list, cl, [cm_vp, cm_root]);
        let mut pl = pm.style(pm_list).clone();
        pl.set_align_items(align);
        pm.set_style_and_mark_ancestors(pm_list, pl, [pm_vp, pm_root]);
        let mut cr = cm.style(cm_root).clone();
        cr.set_size(Size::new(length(w), length(160.0)));
        cm.set_style_and_mark_ancestors(cm_root, cr, []);
        let mut pr = pm.style(pm_root).clone();
        pr.set_size(Size::new(length(w), length(160.0)));
        pm.set_style_and_mark_ancestors(pm_root, pr, []);
        cm.set_scroll_cull_targets(vec![ScrollCullTarget::new(
            cm_list,
            cm_vp,
            0.0,
            0.0,
            false,
            vec![],
        )]);
        cm.compute_layout(cm_root, Size::MAX_CONTENT, def_leaf);
        pm.compute_layout(pm_root, Size::MAX_CONTENT, def_leaf);
        assert_bit_eq("mixed list", cm.box_layout(cm_list), pm.box_layout(pm_list));
        assert_bit_eq(
            "mixed row 75",
            cm.box_layout(cm_rows[75]),
            pm.box_layout(pm_rows[75]),
        );
    }
}

#[test]
fn overflow_rect_border_crossing_zero_and_zero_size_rows_parity() {
    let cases: [(&str, bool, f32, f32, f32, f32, f32, f32); 5] = [
        ("scroll_zero_h", true, 4.0, 8.0, 200.0, 0.0, 0.0, 0.0),
        ("scroll_zero_w", true, 4.0, 8.0, 0.0, 16.0, 2.0, 0.0),
        (
            "non_scroll_pad_border",
            false,
            6.0,
            12.0,
            180.0,
            20.0,
            4.0,
            -30.0,
        ),
        (
            "scroll_neg_margin_left_hidden",
            true,
            4.0,
            0.0,
            40.0,
            20.0,
            2.0,
            -100.0,
        ),
        (
            "scroll_border_top_and_pad",
            true,
            20.0,
            6.0,
            160.0,
            12.0,
            0.0,
            0.0,
        ),
    ];
    for (name, is_scroll, border_top, pad_top, rw, rh, gap, margin_left) in cases {
        let count = 80u32;
        let run = |arm: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut rows = Vec::with_capacity(count as usize);
            for i in 0..count {
                let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                rs.set_size(Size::new(length(rw), length(rh)));
                rs.set_margin_left(margin_left);
                rows.push(add_node(&mut st, 1_000 + i as u64, 10 + i, rs, &[]));
            }
            let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
            ls.set_size(Size::new(length(300.0), length(120.0)));
            ls.set_border([border_top, 4.0, 4.0, 4.0]);
            ls.set_pad_top(pad_top);
            ls.set_pad_bottom(6.0);
            ls.set_pad_right(8.0);
            ls.set_gap(0.0, gap);
            ls.set_overflow(
                Overflow::Visible,
                if is_scroll {
                    Overflow::Scroll
                } else {
                    Overflow::Visible
                },
            );
            let list = add_node(&mut st, 1, 0, ls, &rows);
            st.finish_flatten();
            if arm {
                st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                    list,
                    list,
                    600.0,
                    0.0,
                    false,
                    vec![],
                )]);
            }
            st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
            // Run a second pass to verify `cleared_runs` hit produces identical output.
            st.mark_dirty_and_ancestors(list, []);
            if arm {
                st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                    list,
                    list,
                    600.0,
                    0.0,
                    false,
                    vec![],
                )]);
            }
            st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
            (st, list, rows)
        };
        let (culled, cl, cr) = run(true);
        let (plain, pl, pr) = run(false);
        assert_bit_eq(name, culled.box_layout(cl), plain.box_layout(pl));
        assert_size_bit_eq(name, culled.content_size(cl), plain.content_size(pl));
        for i in [0usize, 1, 39, 79] {
            assert_bit_eq(name, culled.box_layout(cr[i]), plain.box_layout(pr[i]));
        }
    }
}

#[test]
fn pin_unpin_and_nested_culled_column_parity() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut inner_rows = Vec::with_capacity(70);
    for i in 0..70u32 {
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_size(Size::new(length(200.0), length(16.0)));
        inner_rows.push(add_node(&mut st, 50_000 + i as u64, 5_000 + i, rs, &[]));
    }
    let mut inner_list_s = LayoutStyle::rune_base(FlexDirection::Column);
    inner_list_s.set_size(Size::new(length(200.0), length(100.0)));
    inner_list_s.set_overflow(Overflow::Clip, Overflow::Scroll);
    let inner_list = add_node(&mut st, 40_000, 4_000, inner_list_s, &inner_rows);

    let mut outer_rows = Vec::with_capacity(80);
    for i in 0..80u32 {
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_size(Size::new(length(300.0), length(100.0)));
        let kids: &[SlotId] = if i == 0 { &[inner_list] } else { &[] };
        outer_rows.push(add_node(&mut st, 1_000 + i as u64, 10 + i, rs, kids));
    }
    let mut outer_list_s = LayoutStyle::rune_base(FlexDirection::Column);
    outer_list_s.set_size(Size::new(length(300.0), length(200.0)));
    outer_list_s.set_overflow(Overflow::Clip, Overflow::Scroll);
    let outer_list = add_node(&mut st, 1, 0, outer_list_s, &outer_rows);
    st.finish_flatten();

    // Pass 1: pin row 50 inside outer culled range; inner list also culls.
    st.set_scroll_cull_targets(vec![
        ScrollCullTarget::new(outer_list, outer_list, 0.0, 0.0, false, vec![50]),
        ScrollCullTarget::new(inner_list, inner_list, 0.0, 0.0, false, vec![]),
    ]);
    st.compute_layout(outer_list, Size::MAX_CONTENT, def_leaf);
    assert!(
        st.scroll_cull_targets()[0]
            .result
            .expect("outer")
            .culled_count
            > 60
    );
    assert!(
        st.scroll_cull_targets()[1]
            .result
            .expect("inner")
            .culled_count
            > 40
    );
    assert!(st.has_cached_layout(outer_rows[50]));
    assert!(!st.has_cached_layout(outer_rows[51]));
    assert!(!st.has_cached_layout(inner_rows[60]));

    // Pass 2: unpin row 50; its cache must be cleared while `cleared_runs` re-merges.
    st.mark_dirty_and_ancestors(outer_list, []);
    st.set_scroll_cull_targets(vec![
        ScrollCullTarget::new(outer_list, outer_list, 0.0, 0.0, false, vec![]),
        ScrollCullTarget::new(inner_list, inner_list, 0.0, 0.0, false, vec![]),
    ]);
    st.compute_layout(outer_list, Size::MAX_CONTENT, def_leaf);
    assert!(!st.has_cached_layout(outer_rows[50]));
    assert_eq!(st.box_layout(outer_rows[50]).y, 5000.0);
}
