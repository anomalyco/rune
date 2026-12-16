//! CSS Grid solver integration tests (explicit, fr, minmax, auto-fit/fill, spans, dense, uniform, OOF).

#![cfg(feature = "css-grid")]

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

#[test]
fn grid_fixed_and_fr_and_gap() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..3u64 {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_height(length(30.0));
        kids.push(st.sync_node(i + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(420.0));
    gs.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0), (0.0, 2.0)]);
    gs.set_gap(10.0, 0.0);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Remaining after 100 + 2*10 = 300 -> 100 + 200.
    approx(st.box_layout(kids[0]).w, 100.0);
    approx(st.box_layout(kids[1]).w, 100.0);
    approx(st.box_layout(kids[2]).w, 200.0);
    approx(st.box_layout(kids[1]).x, 110.0);
    approx(st.box_layout(kids[2]).x, 220.0);
}

#[test]
fn grid_auto_fit_vs_auto_fill() {
    for (fit, expected_w) in [(true, 600.0), (false, 200.0)] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let m = st.begin_children();
        let mut cs = LayoutStyle::rune_base(FlexDirection::Row);
        cs.set_height(length(40.0));
        let (child, _) = st.sync_node(2, 1, cs, None, false, m, false);
        let rm = st.begin_children();
        st.push_child(child);
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_width(length(600.0));
        if fit { gs.set_auto_fit_columns(200.0); } else { gs.set_auto_fill_columns(200.0); }
        let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
        st.finish_flatten();
        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        approx(st.box_layout(child).w, expected_w);
    }
}

#[test]
fn grid_full_column_span_and_dense_auto_placement() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    // Header spanning 1 / -1 across 3 columns
    let m = st.begin_children();
    let mut hs = LayoutStyle::rune_base(FlexDirection::Row);
    hs.set_grid_column_full();
    hs.set_height(length(25.0));
    let (hdr, _) = st.sync_node(2, 1, hs, None, false, m, false);

    // Item spanning 2 cols, then 1 col, then 1 col
    let m = st.begin_children();
    let mut a = LayoutStyle::rune_base(FlexDirection::Row);
    a.set_grid_column(Line::new(GridPlacement::Line(GridLine(2)), GridPlacement::Span(2)));
    a.set_height(length(20.0));
    let (ca, _) = st.sync_node(3, 2, a, None, false, m, false);

    let m = st.begin_children();
    let mut b = LayoutStyle::rune_base(FlexDirection::Row);
    b.set_height(length(20.0));
    let (cb, _) = st.sync_node(4, 3, b, None, false, m, false);

    let rm = st.begin_children();
    st.push_child(hdr);
    st.push_child(ca);
    st.push_child(cb);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(300.0));
    gs.set_equal_columns(3);
    gs.set_grid_auto_flow(GridAutoFlow::RowDense);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(hdr).w, 300.0);
    approx(st.box_layout(hdr).y, 0.0);
    approx(st.box_layout(ca).x, 100.0);
    approx(st.box_layout(ca).w, 200.0);
    approx(st.box_layout(ca).y, 25.0);
    // Dense backfills column 0 of row 1!
    approx(st.box_layout(cb).x, 0.0);
    approx(st.box_layout(cb).y, 25.0);
}

#[test]
fn grid_intrinsic_auto_min_max_fit_content_and_multi_span() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (c1, _) = st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, m, false);
    let m = st.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_grid_place(0, 2, 1, 1);
    s2.set_width(length(200.0));
    s2.set_height(length(10.0));
    let (c2, _) = st.sync_node(3, 2, s2, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c1);
    st.push_child(c2);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_column_tracks(&[GridTrack::auto(), GridTrack::auto()]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| if ctx == Some(1) { Size::new(60.0, 20.0) } else { Size::ZERO })
    });
    // Col 0 gets 60 from c1; c2 spans 200 -> 140 extra split 70/70 -> col0=130, col1=70!
    approx(st.box_layout(root).w, 200.0);
    approx(st.box_layout(c1).w, 130.0);
    approx(st.box_layout(c2).w, 200.0);
    approx(st.box_layout(root).h, 30.0);
}

#[test]
fn grid_fit_content_track() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (c, _) = st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, m, false);
    let rm = st.begin_children();
    st.push_child(c);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(500.0));
    gs.set_grid_column_tracks(&[GridTrack::fit_content_px(150.0), GridTrack::fr(1.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, avail| {
            if ctx == Some(1) {
                match avail.width {
                    AvailableSpace::MinContent => Size::new(80.0, 20.0),
                    _ => Size::new(300.0, 20.0),
                }
            } else {
                Size::ZERO
            }
        })
    });
    approx(st.box_layout(c).w, 150.0);
}

#[test]
fn grid_oof_child_and_detailed_grid_info() {
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let m = st.begin_children();
    let mut oof = LayoutStyle::rune_base(FlexDirection::Row);
    oof.set_absolute_inset(Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: length(0.0) });
    oof.set_grid_column(Line::new(line(2), line(4)));
    oof.set_grid_row(Line::new(line(1), line(2)));
    let (abs_c, _) = st.sync_node(2, 1, oof, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(abs_c);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(300.0), length(100.0)));
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let al = st.box_layout(abs_c);
    approx(al.x, 100.0);
    approx(al.w, 200.0);
    approx(al.y, 0.0);
    approx(al.h, 50.0);
    let info = st.detailed_grid_info(root).expect("detailed grid info");
    assert_eq!(info.columns.explicit_tracks, 3);
    assert_eq!(info.rows.explicit_tracks, 2);
}

#[test]
fn uniform_grid_incremental_dirty_only_touches_dirty_cell() {
    let mut st = LayoutStore::new();
    let build = |st: &mut LayoutStore, dirty_hash: u64| {
        st.begin_commit();
        let mut kids = Vec::new();
        let mut any_dirty = false;
        for i in 0..4u64 {
            let m = st.begin_children();
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_align_self(Some(AlignSelf::START));
            s.set_justify_self(Some(JustifySelf::START));
            let h = if i == 2 { dirty_hash } else { 1 };
            let (id, d) = st.sync_node(i + 2, i as u32 + 1, s, Some(h), false, m, false);
            any_dirty |= d;
            kids.push(id);
        }
        let rm = st.begin_children();
        for &c in &kids { st.push_child(c); }
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        gs.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
        let (root, _) = st.sync_node(1, 0, gs, None, false, rm, any_dirty);
        st.finish_flatten();
        (root, kids)
    };
    let (root, kids) = build(&mut st, 1);
    let mut calls = 0usize;
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx.is_some() { calls += 1; }
        compute_leaf_layout(inp, s, |_, _| Size::new(20.0, 10.0))
    });
    assert_eq!(calls, 4);
    approx(st.box_layout(kids[2]).x, 0.0);
    approx(st.box_layout(kids[2]).y, 50.0);

    // Dirty only cell 2 -> only cell 2 is re-measured!
    let (root, _) = build(&mut st, 2);
    calls = 0;
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx.is_some() { calls += 1; }
        compute_leaf_layout(inp, s, |_, _| Size::new(30.0, 12.0))
    });
    assert_eq!(calls, 1);
    approx(st.box_layout(kids[2]).w, 30.0);
}
#[test]
fn grid_column_flow_auto_rows_negative_lines_and_baseline() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_height(length(30.0));
    let (a, _) = st.sync_node(2, 1, s1, Some(1), false, m, false);
    let m = st.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_height(length(16.0));
    let (b, _) = st.sync_node(3, 2, s2, Some(2), false, m, false);
    let m = st.begin_children();
    let mut s3 = LayoutStyle::rune_base(FlexDirection::Row);
    s3.set_grid_column(Line::new(line(-2), line(-1)));
    s3.set_align_self(Some(AlignSelf::STRETCH));
    let (c, _) = st.sync_node(4, 3, s3, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    st.push_child(c);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(200.0));
    gs.set_equal_columns(2);
    gs.set_grid_rows(&[(40.0, 0.0)]);
    gs.set_grid_auto_rows(&[GridTrack::fixed(25.0), GridTrack::fixed(35.0)]);
    gs.set_align_items(AlignItems::BASELINE);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
        out.baselines.first = match ctx { Some(1) => Some(22.0), Some(2) => Some(10.0), _ => None };
        out
    });
    approx(st.box_layout(a).y, 0.0);
    approx(st.box_layout(b).y, 12.0);
    // `c` is in column -2..-1 (col index 1 = x 100), row 1 (auto_rows[0] = 25).
    approx(st.box_layout(c).x, 100.0);
    approx(st.box_layout(c).y, 40.0);
    approx(st.box_layout(c).h, 25.0);
    approx(st.box_layout(root).h, 65.0);

    // Column flow + dense
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let m = st2.begin_children();
    let mut k1 = LayoutStyle::rune_base(FlexDirection::Row);
    k1.set_grid_row(Line::new(line(2), line(3)));
    let (c1, _) = st2.sync_node(2, 1, k1, None, false, m, false);
    let m = st2.begin_children();
    let (c2, _) = st2.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let rm = st2.begin_children();
    st2.push_child(c1);
    st2.push_child(c2);
    let mut gs2 = LayoutStyle::rune_base(FlexDirection::Row);
    gs2.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    gs2.set_grid_auto_columns(&[GridTrack::fixed(80.0)]);
    gs2.set_grid_auto_flow(GridAutoFlow::ColumnDense);
    let (r2, _) = st2.sync_node(1, 0, gs2, None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(r2, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(c1).x, 0.0);
    approx(st2.box_layout(c1).y, 50.0);
    approx(st2.box_layout(c2).x, 0.0);
    approx(st2.box_layout(c2).y, 0.0);
}

#[test]
fn grid_auto_width_fr_hugs_content_and_respects_expansion_space() {
    let make_grid = |parent_w: f32,
                     align: AlignItems,
                     min_w: Option<f32>,
                     max_w: Option<f32>,
                     leaves: [(f32, f32); 2]| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut items = Vec::new();
        for i in 0..2u32 {
            let lm = st.begin_children();
            let ls = LayoutStyle::rune_base(FlexDirection::Row);
            let (leaf, _) = st.sync_node(u64::from(10 + i), 10 + i, ls, Some(1), false, lm, false);
            let im = st.begin_children();
            st.push_child(leaf);
            let mut is = LayoutStyle::rune_base(FlexDirection::Row);
            is.set_min_width(length(leaves[i as usize].0));
            is.set_height(length(28.0));
            is.set_flex_grow(1.0);
            items.push(st.sync_node(u64::from(4 + i), 4 + i, is, None, false, im, false).0);
        }
        let gm = st.begin_children();
        for &c in &items {
            st.push_child(c);
        }
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_height(length(28.0));
        gs.set_equal_columns(2);
        if let Some(v) = min_w {
            gs.set_min_width(length(v));
        }
        if let Some(v) = max_w {
            gs.set_max_width(length(v));
        }
        let (grid, _) = st.sync_node(2, 1, gs, None, false, gm, false);
        let rm = st.begin_children();
        st.push_child(grid);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_size(Size::new(length(parent_w), length(320.0)));
        rs.set_align_items(align);
        let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
        st.finish_flatten();

        st.compute_layout(root, Size::new(AvailableSpace::Definite(parent_w), AvailableSpace::Definite(320.0)), |inp, ctx, s| {
            compute_leaf_layout(inp, s, |_, avail| {
                let Some(idx) = ctx else { return Size::ZERO };
                let (min_c, max_c) = leaves[idx - 10];
                let w = match avail.width {
                    AvailableSpace::MinContent => min_c,
                    _ => max_c,
                };
                Size::new(w, 14.0)
            })
        });
        (st.box_layout(grid), st.box_layout(items[0]), st.box_layout(items[1]))
    };

    // Unstretched auto-width equal_columns(2) hugs 2 * 28 = 56 inside a 640 pt column.
    let (g, i0, i1) = make_grid(640.0, AlignItems::FLEX_START, None, None, [(28.0, 14.0), (28.0, 14.0)]);
    approx(g.w, 56.0);
    approx(g.h, 28.0);
    approx(i0.w, 28.0);
    approx(i1.w, 28.0);

    // Asymmetric intrinsic max-content widths equalize to the wider item (2 * 80 = 160).
    let (g, i0, i1) = make_grid(640.0, AlignItems::FLEX_START, None, None, [(10.0, 20.0), (15.0, 80.0)]);
    approx(g.w, 160.0);
    approx(i0.w, 80.0);
    approx(i1.w, 80.0);

    // Explicit max_width clamps the indefinite fr expansion.
    let (g, i0, i1) = make_grid(640.0, AlignItems::FLEX_START, None, Some(40.0), [(10.0, 50.0), (10.0, 50.0)]);
    approx(g.w, 40.0);
    approx(i0.w, 20.0);
    approx(i1.w, 20.0);

    // Stretched grid has a definite inner width and still expands 1fr tracks to fill 640 pt.
    let (g, i0, i1) = make_grid(640.0, AlignItems::STRETCH, None, None, [(28.0, 14.0), (28.0, 14.0)]);
    approx(g.w, 640.0);
    approx(i0.w, 320.0);
    approx(i1.w, 320.0);
}

#[test]
fn grid_auto_tracks_stretch_to_min_size_and_block_fr_uses_max_content() {
    // Indefinite auto-track grid stretches auto tracks to satisfy min_width.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..2u32 {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_min_width(length(40.0));
        s.set_height(length(20.0));
        kids.push(st.sync_node(u64::from(10 + i), 10 + i, s, None, false, m, false).0);
    }
    let gm = st.begin_children();
    for &c in &kids {
        st.push_child(c);
    }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_column_tracks(&[GridTrack::AUTO, GridTrack::AUTO]);
    gs.set_min_width(length(200.0));
    let (grid, _) = st.sync_node(2, 1, gs, None, false, gm, false);
    let rm = st.begin_children();
    st.push_child(grid);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_size(Size::new(length(640.0), length(200.0)));
    rs.set_align_items(AlignItems::FLEX_START);
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::new(AvailableSpace::Definite(640.0), AvailableSpace::Definite(200.0)), def_leaf);
    approx(st.box_layout(grid).w, 200.0);
    approx(st.box_layout(kids[0]).w, 100.0);
    approx(st.box_layout(kids[1]).w, 100.0);

    // Inline MinContent keeps fr_size = 0 while block MinContent maps to MaxContent (CSS Grid §11.7).
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let mut rows = Vec::new();
    for i in 0..2u32 {
        let m = st2.begin_children();
        let s = LayoutStyle::rune_base(FlexDirection::Row);
        rows.push(st2.sync_node(u64::from(20 + i), 20 + i, s, Some(1), false, m, false).0);
    }
    let gm = st2.begin_children();
    for &c in &rows {
        st2.push_child(c);
    }
    let mut gs2 = LayoutStyle::rune_base(FlexDirection::Row);
    gs2.set_width(length(100.0));
    gs2.set_equal_rows(2);
    let (grid2, _) = st2.sync_node(3, 0, gs2, None, false, gm, false);
    st2.finish_flatten();
    st2.compute_layout(grid2, Size::new(AvailableSpace::Definite(100.0), AvailableSpace::MinContent), |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, avail| {
            let h = match avail.height {
                AvailableSpace::MinContent => 10.0,
                _ => if ctx == Some(20) { 18.0 } else { 30.0 },
            };
            Size::new(50.0, h)
        })
    });
    approx(st2.box_layout(grid2).h, 60.0);
    approx(st2.box_layout(rows[0]).h, 30.0);
    approx(st2.box_layout(rows[1]).h, 30.0);

    let mut st3 = LayoutStore::new();
    st3.begin_commit();
    let mut cols = Vec::new();
    for i in 0..2u32 {
        let m = st3.begin_children();
        cols.push(st3.sync_node(u64::from(30 + i), 30 + i, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, m, false).0);
    }
    let gm = st3.begin_children();
    for &c in &cols {
        st3.push_child(c);
    }
    let mut gs3 = LayoutStyle::rune_base(FlexDirection::Row);
    gs3.set_equal_columns(2);
    let (grid3, _) = st3.sync_node(4, 0, gs3, None, false, gm, false);
    st3.finish_flatten();
    st3.compute_layout(grid3, Size::MIN_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, avail| {
            let w = match avail.width {
                AvailableSpace::MinContent => if ctx == Some(30) { 15.0 } else { 25.0 },
                _ => 80.0,
            };
            Size::new(w, 20.0)
        })
    });
    approx(st3.box_layout(grid3).w, 40.0);
    approx(st3.box_layout(cols[0]).w, 15.0);
    approx(st3.box_layout(cols[1]).w, 25.0);
}

#[test]
fn grid_auto_min_definite_width_honors_min_width_zero_issue_8669() {
    let run_case = |tracks: [GridTrack; 2], set_min_zero: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let child_style = || {
            let mut s = LayoutStyle::rune_base(FlexDirection::Column);
            if set_min_zero {
                s.set_min_width(length(0.0));
            }
            s
        };
        let m0 = st.begin_children();
        let (c00, _) = st.sync_node(2, 1, child_style(), Some(1), false, m0, false);
        let m1 = st.begin_children();
        let (c01, _) = st.sync_node(3, 2, child_style(), Some(1), false, m1, false);
        let m2 = st.begin_children();
        let (c10, _) = st.sync_node(4, 3, child_style(), Some(1), false, m2, false);
        let rm = st.begin_children();
        st.push_child(c00);
        st.push_child(c01);
        st.push_child(c10);
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_width(length(470.0));
        gs.set_grid_column_tracks(&tracks);
        gs.set_gap(8.0, 12.0);
        let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
        st.finish_flatten();

        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            compute_leaf_layout(inp, s, |_, _| match ctx {
                Some(1) => Size::new(150.0, 20.0),
                Some(2) => Size::new(158.34, 20.0),
                Some(3) => Size::new(427.98, 20.0),
                _ => Size::ZERO,
            })
        });
        (st.box_layout(c00), st.box_layout(c01), st.box_layout(c10))
    };

    // `1fr` (= `minmax(auto, 1fr)`) + `min_w(0.0)` shares `(470 - 8) / 2 = 231` equally.
    let (c00, c01, c10) = run_case([GridTrack::fr(1.0), GridTrack::fr(1.0)], true);
    approx(c00.w, 231.0);
    approx(c01.w, 231.0);
    approx(c01.x, 239.0);
    approx(c10.w, 231.0);
    approx(c10.y, 32.0);

    // `1fr` + unset `min_width` keeps automatic content-based minimum (`427.98` / `158.34`).
    let (c00, c01, c10) = run_case([GridTrack::fr(1.0), GridTrack::fr(1.0)], false);
    approx(c00.w, 427.98);
    approx(c01.w, 158.34);
    approx(c10.w, 427.98);

    // `minmax(0, 1fr)` without `min_w(0.0)` still shares `231` / `231`.
    let zero_fr = minmax(GridTrack::fixed(0.0), GridTrack::fr(1.0));
    let (c00, c01, c10) = run_case([zero_fr, zero_fr], false);
    approx(c00.w, 231.0);
    approx(c01.w, 231.0);
    approx(c10.w, 231.0);

    // `minmax(min-content, 1fr)` with `min_w(0.0)` still enforces `min-content` (`427.98` / `158.34`).
    let min_fr = minmax(GridTrack::min_content(), GridTrack::fr(1.0));
    let (c00, c01, c10) = run_case([min_fr, min_fr], true);
    approx(c00.w, 427.98);
    approx(c01.w, 158.34);
    approx(c10.w, 427.98);
}

#[test]
fn grid_auto_min_preferred_width_scroll_container_and_zero_fr_row() {
    // Definite `w(120.0)` + `min_w(0.0)` keeps `120.0`; sibling gets `80.0` in a 200 pt 2-col grid.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m0 = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Column);
    s0.set_width(length(120.0));
    s0.set_min_width(length(0.0));
    s0.set_height(length(20.0));
    let (c0, _) = st.sync_node(2, 1, s0, None, false, m0, false);
    let m1 = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Column);
    s1.set_min_width(length(0.0));
    s1.set_height(length(20.0));
    let (c1, _) = st.sync_node(3, 2, s1, Some(1), false, m1, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(200.0));
    gs.set_equal_columns(2);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| if ctx == Some(2) { Size::new(300.0, 20.0) } else { Size::ZERO })
    });
    approx(st.box_layout(c0).w, 120.0);
    approx(st.box_layout(c1).w, 80.0);
    approx(st.box_layout(c1).x, 120.0);

    // Scroll container (`Overflow::Hidden`) has `0.0` automatic minimum under `Size::MIN_CONTENT`.
    let mut st_sc = LayoutStore::new();
    st_sc.begin_commit();
    let ma = st_sc.begin_children();
    let mut sa = LayoutStyle::rune_base(FlexDirection::Column);
    sa.set_overflow(Overflow::Hidden, Overflow::Hidden);
    let (ca, _) = st_sc.sync_node(2, 1, sa, Some(1), false, ma, false);
    let mf = st_sc.begin_children();
    let mut sf = LayoutStyle::rune_base(FlexDirection::Column);
    sf.set_overflow(Overflow::Hidden, Overflow::Hidden);
    let (cf, _) = st_sc.sync_node(3, 2, sf, Some(1), false, mf, false);
    let rm_sc = st_sc.begin_children();
    st_sc.push_child(ca);
    st_sc.push_child(cf);
    let mut g_sc = LayoutStyle::rune_base(FlexDirection::Row);
    g_sc.set_grid_column_tracks(&[GridTrack::AUTO, GridTrack::fr(1.0)]);
    let (r_sc, _) = st_sc.sync_node(1, 0, g_sc, None, false, rm_sc, false);
    st_sc.finish_flatten();
    st_sc.compute_layout(r_sc, Size::MIN_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| match ctx {
            Some(1) => Size::new(180.0, 40.0),
            Some(2) => Size::new(220.0, 40.0),
            _ => Size::ZERO,
        })
    });
    approx(st_sc.box_layout(r_sc).w, 0.0);
    approx(st_sc.box_layout(ca).w, 0.0);
    approx(st_sc.box_layout(cf).w, 0.0);

    // `0fr` row collapses to `0.0` with `Overflow::Hidden` on `c_sc` and `min_height(0.0)` on `c_sib`.
    let mut st_row = LayoutStore::new();
    st_row.begin_commit();
    let m_sc = st_row.begin_children();
    let mut s_sc = LayoutStyle::rune_base(FlexDirection::Column);
    s_sc.set_overflow(Overflow::Hidden, Overflow::Hidden);
    let (c_sc, _) = st_row.sync_node(2, 1, s_sc, Some(1), false, m_sc, false);
    let m_sib = st_row.begin_children();
    let mut s_sib = LayoutStyle::rune_base(FlexDirection::Column);
    s_sib.set_min_height(length(0.0));
    let (c_sib, _) = st_row.sync_node(3, 2, s_sib, Some(1), false, m_sib, false);
    let rm_row = st_row.begin_children();
    st_row.push_child(c_sc);
    st_row.push_child(c_sib);
    let mut g_row = LayoutStyle::rune_base(FlexDirection::Row);
    g_row.set_width(length(200.0));
    g_row.set_equal_columns(2);
    g_row.set_grid_row_tracks(&[GridTrack::fr(0.0)]);
    let (r_row, _) = st_row.sync_node(1, 0, g_row, None, false, rm_row, false);
    st_row.finish_flatten();
    st_row.compute_layout(r_row, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| match ctx {
            Some(1) => Size::new(50.0, 90.0),
            Some(2) => Size::new(50.0, 120.0),
            _ => Size::ZERO,
        })
    });
    approx(st_row.box_layout(r_row).h, 0.0);
    approx(st_row.box_layout(c_sc).h, 0.0);
    approx(st_row.box_layout(c_sib).h, 0.0);
}

#[test]
fn grid_percent_child_with_min_width_zero_does_not_claim_full_grid_width() {
    // CSS Grid §11.5: percentage widths resolve as `auto` during intrinsic track sizing,
    // so a direct `width: 100%; min-width: 0` child gets `231` (not `470`) in a 470 pt 2-col grid.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m0 = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Column);
    s0.set_width(percent(1.0));
    s0.set_min_width(length(0.0));
    let (c0, _) = st.sync_node(2, 1, s0, Some(1), false, m0, false);
    let m1 = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Column);
    s1.set_min_width(length(0.0));
    let (c1, _) = st.sync_node(3, 2, s1, Some(1), false, m1, false);
    let m2 = st.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Column);
    s2.set_width(percent(1.0));
    let (c2, _) = st.sync_node(4, 3, s2, Some(1), false, m2, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    st.push_child(c2);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(470.0));
    gs.set_equal_columns(2);
    gs.set_gap(8.0, 12.0);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| match ctx {
            Some(1) => Size::new(427.98, 20.0),
            Some(2) => Size::new(158.34, 20.0),
            Some(3) => Size::new(120.0, 20.0),
            _ => Size::ZERO,
        })
    });
    approx(st.box_layout(c0).w, 231.0);
    approx(st.box_layout(c1).w, 231.0);
    approx(st.box_layout(c1).x, 239.0);
    approx(st.box_layout(c2).w, 231.0);
    approx(st.box_layout(c2).y, 32.0);
}

#[test]
fn grid_mixed_span_commits_non_flex_before_flex_tracks() {
    // CSS Grid §11.5: non-flex-spanning items commit before flex-spanning items,
    // so `[auto, auto, 1fr]` at 160 pt with 100 pt items across 1..=2 and 2..=3 gives `[50, 50, 60]`.
    for reverse in [false, true] {
        let mut st = LayoutStore::new();
        st.set_retain_grid_info(true);
        st.begin_commit();
        let ma = st.begin_children();
        let mut sa = LayoutStyle::rune_base(FlexDirection::Row);
        sa.set_grid_place(0, 2, 0, 1);
        sa.set_size(Size::new(length(100.0), length(20.0)));
        let (a, _) = st.sync_node(2, 1, sa, None, false, ma, false);
        let mb = st.begin_children();
        let mut sb = LayoutStyle::rune_base(FlexDirection::Row);
        sb.set_grid_place(1, 2, 1, 1);
        sb.set_size(Size::new(length(100.0), length(20.0)));
        let (b, _) = st.sync_node(3, 2, sb, None, false, mb, false);
        let rm = st.begin_children();
        if reverse {
            st.push_child(b);
            st.push_child(a);
        } else {
            st.push_child(a);
            st.push_child(b);
        }
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_width(length(160.0));
        gs.set_grid_column_tracks(&[GridTrack::AUTO, GridTrack::AUTO, GridTrack::fr(1.0)]);
        let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
        st.finish_flatten();

        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        let info = st.detailed_grid_info(root).expect("grid info");
        assert_eq!(info.columns.positions.len(), 3);
        approx(info.columns.positions[0].end - info.columns.positions[0].start, 50.0);
        approx(info.columns.positions[1].end - info.columns.positions[1].start, 50.0);
        approx(info.columns.positions[2].end - info.columns.positions[2].start, 60.0);
        approx(st.box_layout(a).x, 0.0);
        approx(st.box_layout(b).x, 50.0);
    }
}
