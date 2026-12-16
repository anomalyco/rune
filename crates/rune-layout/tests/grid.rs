//! CSS Grid solver integration tests (explicit, fr, minmax, auto-fit/fill, spans, dense, uniform, OOF).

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

fn assert_box_finite(b: BoxLayout) {
    assert!(
        b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite(),
        "expected finite BoxLayout, got ({}, {}, {}, {})",
        b.x,
        b.y,
        b.w,
        b.h,
    );
}

#[test]
fn extreme_grid_lines_and_u16_max_spans_do_not_panic_or_oom() {
    const MAX_TRACKS: usize = 4096;
    const MAX_AUX_BYTES: usize = 4 * 1024 * 1024;

    // Extreme signed lines (i16::MIN..=i16::MAX) and u16::MAX spans stay clamped to 4096 tracks.
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let placements = [
        (Line::new(line(i16::MAX), line(i16::MAX)), Line::new(line(i16::MAX), span(u16::MAX))),
        (Line::new(line(i16::MIN), line(i16::MIN)), Line::new(line(i16::MIN), line(i16::MIN))),
        (Line::new(line(1), span(u16::MAX)), Line::new(line(2), line(3))),
        (Line::new(line(2), line(3)), Line::new(span(u16::MAX), line(1))),
        (Line::new(line(i16::MAX), GridPlacement::Auto), Line::new(GridPlacement::Auto, line(i16::MIN))),
        (Line::new(GridPlacement::Auto, span(u16::MAX)), Line::new(GridPlacement::Auto, GridPlacement::Auto)),
    ];
    let mut kids = Vec::new();
    for (i, (col, row)) in placements.into_iter().enumerate() {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_grid_column(col);
        s.set_grid_row(row);
        kids.push(st.sync_node(i as u64 + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_columns(&[(10.0, 0.0), (0.0, 1.0)]);
    gs.set_grid_auto_columns(&[GridTrack::fixed(10.0)]);
    gs.set_grid_auto_rows(&[GridTrack::fixed(10.0), GridTrack::fixed(12.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let info = st.detailed_grid_info(root).expect("detailed grid info");
    assert!(info.columns.positions.len() <= MAX_TRACKS);
    assert!(info.rows.positions.len() <= MAX_TRACKS);
    assert_eq!(info.items.len(), kids.len());
    for it in &info.items {
        assert!(it.column_start >= 1 && it.column_start < it.column_end && it.column_end <= 4097);
        assert!(it.row_start >= 1 && it.row_start < it.row_end && it.row_end <= 4097);
    }
    assert!(st.storage_stats().cold_aux_bytes <= MAX_AUX_BYTES);

    // Oversized explicit track list is clamped to MAX_TRACKS.
    let mut st_exp = LayoutStore::new();
    st_exp.set_retain_grid_info(true);
    st_exp.begin_commit();
    let m = st_exp.begin_children();
    let (only, _) = st_exp.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let rm = st_exp.begin_children();
    st_exp.push_child(only);
    let mut tracks = vec![GridTrack::fixed(1.0); 4200];
    tracks[0] = GridTrack::fixed(2.0);
    let mut gs_exp = LayoutStyle::rune_base(FlexDirection::Row);
    gs_exp.set_grid_column_tracks(&tracks);
    let (root_exp, _) = st_exp.sync_node(1, 0, gs_exp, None, false, rm, false);
    st_exp.finish_flatten();
    st_exp.compute_layout(root_exp, Size::MAX_CONTENT, def_leaf);
    let info_exp = st_exp.detailed_grid_info(root_exp).expect("detailed grid info");
    assert_eq!(info_exp.columns.explicit_tracks, 4096);
    assert_eq!(info_exp.columns.positions.len(), MAX_TRACKS);

    // 4,200-item non-uniform grids terminate at the 4,096-track boundary in both row and column flow.
    for (flow, is_row) in [(GridAutoFlow::Row, true), (GridAutoFlow::Column, false)] {
        let mut st_many = LayoutStore::new();
        st_many.set_retain_grid_info(true);
        st_many.begin_commit();
        let mut many = Vec::with_capacity(4200);
        for i in 0..4200u64 {
            let m = st_many.begin_children();
            let s = LayoutStyle::rune_base(FlexDirection::Row);
            many.push(st_many.sync_node(i + 2, i as u32 + 1, s, None, false, m, false).0);
        }
        let rm = st_many.begin_children();
        for &c in &many { st_many.push_child(c); }
        let mut g = LayoutStyle::rune_base(FlexDirection::Row);
        g.set_grid_auto_flow(flow);
        if is_row {
            g.set_width(length(100.0));
            g.set_grid_columns(&[(0.0, 1.0)]);
            g.set_grid_auto_rows(&[GridTrack::fixed(10.0), GridTrack::fixed(12.0)]);
        } else {
            g.set_height(length(100.0));
            g.set_grid_rows(&[(0.0, 1.0)]);
            g.set_grid_auto_columns(&[GridTrack::fixed(10.0), GridTrack::fixed(12.0)]);
        }
        let (r, _) = st_many.sync_node(1, 0, g, None, false, rm, false);
        st_many.finish_flatten();
        st_many.compute_layout(r, Size::MAX_CONTENT, def_leaf);
        let inf = st_many.detailed_grid_info(r).expect("detailed grid info");
        assert_eq!(inf.items.len(), 4200);
        if is_row {
            assert_eq!(inf.rows.positions.len(), MAX_TRACKS);
        } else {
            assert_eq!(inf.columns.positions.len(), MAX_TRACKS);
        }
        assert!(st_many.storage_stats().cold_aux_bytes <= MAX_AUX_BYTES);
        assert_box_finite(st_many.box_layout(many[0]));
        assert_box_finite(st_many.box_layout(many[4199]));
    }

    // Dense, secondary-locked, and primary-locked loops terminate immediately when a 4,096-track line is full.
    let auto_line = Line::new(GridPlacement::Auto, GridPlacement::Auto);
    let one = Line::new(line(1), line(2));
    let full = Line::new(line(1), span(u16::MAX));
    for (flow, is_row, specs) in [
        (GridAutoFlow::RowDense, true, [(one, full), (one, auto_line), (auto_line, auto_line)]),
        (GridAutoFlow::ColumnDense, false, [(full, one), (auto_line, one), (auto_line, auto_line)]),
        (GridAutoFlow::Row, true, [(full, one), (auto_line, one), (auto_line, one)]),
        (GridAutoFlow::Column, false, [(one, full), (one, auto_line), (one, auto_line)]),
    ] {
        let mut st_blk = LayoutStore::new();
        st_blk.set_retain_grid_info(true);
        st_blk.begin_commit();
        let mut blk_kids = Vec::new();
        for (i, (col, row)) in specs.into_iter().enumerate() {
            let m = st_blk.begin_children();
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_grid_column(col);
            s.set_grid_row(row);
            blk_kids.push(st_blk.sync_node(i as u64 + 2, i as u32 + 1, s, None, false, m, false).0);
        }
        let rm = st_blk.begin_children();
        for &c in &blk_kids { st_blk.push_child(c); }
        let mut g = LayoutStyle::rune_base(FlexDirection::Row);
        g.set_grid_auto_flow(flow);
        g.set_grid_auto_columns(&[GridTrack::fixed(10.0)]);
        g.set_grid_auto_rows(&[GridTrack::fixed(10.0)]);
        if is_row {
            g.set_grid_columns(&[(0.0, 1.0)]);
        } else {
            g.set_grid_rows(&[(0.0, 1.0)]);
        }
        let (r, _) = st_blk.sync_node(1, 0, g, None, false, rm, false);
        st_blk.finish_flatten();
        st_blk.compute_layout(r, Size::MAX_CONTENT, def_leaf);
        let inf = st_blk.detailed_grid_info(r).expect("detailed grid info");
        assert!(inf.columns.positions.len() <= MAX_TRACKS);
        assert!(inf.rows.positions.len() <= MAX_TRACKS);
        assert_eq!(inf.items.len(), 3);
    }
}

fn sync_uniform_in_column(
    st: &mut LayoutStore,
    mut configure: impl FnMut(usize, &mut LayoutStyle),
) -> (SlotId, SlotId, SlotId) {
    st.begin_commit();
    let mut kids = Vec::new();
    let mut grid_dirty = false;
    for i in 0..4usize {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        configure(i, &mut s);
        let (id, d) = st.sync_node(10 + i as u64, 3 + i as u32, s, None, false, m, false);
        grid_dirty |= d;
        kids.push(id);
    }
    let gm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(200.0));
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_auto_rows(&[GridTrack::fixed(40.0)]);
    let (grid, gd) = st.sync_node(2, 1, gs, None, false, gm, grid_dirty);

    let sm = st.begin_children();
    let mut ss = LayoutStyle::rune_base(FlexDirection::Row);
    ss.set_height(length(10.0));
    let (sib, sd) = st.sync_node(3, 2, ss, None, false, sm, false);

    let rm = st.begin_children();
    st.push_child(grid);
    st.push_child(sib);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_width(length(200.0));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, gd || sd);
    st.finish_flatten();
    (root, grid, sib)
}

#[test]
fn uniform_grid_compute_size_bails_out_on_spanning_and_hidden_children() {
    // (a) Full-column-spanning header + 3 cells -> 3 rows of 40 = 120.
    let mut st_span = LayoutStore::new();
    let (root, grid, sib) = sync_uniform_in_column(&mut st_span, |i, s| {
        if i == 0 { s.set_grid_column_full(); }
    });
    st_span.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_span.box_layout(grid).h, 120.0);
    approx(st_span.box_layout(sib).y, 120.0);

    // (b) 4 cells with 2 hidden -> 1 row of 40 = 40.
    let mut st_hid = LayoutStore::new();
    let (root, grid, sib) = sync_uniform_in_column(&mut st_hid, |i, s| {
        if i == 0 || i == 2 { s.set_hidden(true); }
    });
    st_hid.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_hid.box_layout(grid).h, 40.0);
    approx(st_hid.box_layout(sib).y, 40.0);

    // (c) Explicit grid_row: line(4) -> 4 rows of 40 = 160.
    let mut st_row = LayoutStore::new();
    let (root, grid, sib) = sync_uniform_in_column(&mut st_row, |i, s| {
        if i == 3 { s.set_grid_row(Line::new(line(4), GridPlacement::Auto)); }
    });
    st_row.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_row.box_layout(grid).h, 160.0);
    approx(st_row.box_layout(sib).y, 160.0);

    // Warm UniformGrid cache invalidates during ComputeSize when a child flips to spanning or hidden.
    let mut st_warm = LayoutStore::new();
    let (root, grid, sib) = sync_uniform_in_column(&mut st_warm, |_, _| {});
    st_warm.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_warm.box_layout(grid).h, 80.0);
    approx(st_warm.box_layout(sib).y, 80.0);

    let (root, grid, sib) = sync_uniform_in_column(&mut st_warm, |i, s| {
        if i == 0 { s.set_grid_column_full(); }
    });
    st_warm.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_warm.box_layout(grid).h, 120.0);
    approx(st_warm.box_layout(sib).y, 120.0);

    let (root, grid, sib) = sync_uniform_in_column(&mut st_warm, |_, _| {});
    st_warm.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_warm.box_layout(grid).h, 80.0);
    approx(st_warm.box_layout(sib).y, 80.0);

    let (root, grid, sib) = sync_uniform_in_column(&mut st_warm, |i, s| {
        if i == 1 || i == 2 { s.set_hidden(true); }
    });
    st_warm.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st_warm.box_layout(grid).h, 40.0);
    approx(st_warm.box_layout(sib).y, 40.0);
}

#[test]
fn grid_fr_tracks_handle_non_finite_constraints_and_min_gt_max() {
    // min_width (300) wins over max_width (180).
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m0 = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_height(length(20.0));
    let (c0, _) = st.sync_node(2, 1, s0, None, false, m0, false);
    let m1 = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_height(length(20.0));
    let (c1, _) = st.sync_node(3, 2, s1, None, false, m1, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_min_width(length(300.0));
    gs.set_max_width(length(180.0));
    gs.set_grid_column_tracks(&[GridTrack::fr(1.0), GridTrack::fr(1.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(root).w, 300.0);
    approx(st.box_layout(c0).w, 150.0);
    approx(st.box_layout(c1).w, 150.0);

    // Non-finite available space and non-finite min_width/max_width leave root and child boxes finite.
    for (avail_w, min_w, max_w) in [
        (AvailableSpace::Definite(f32::INFINITY), None, None),
        (AvailableSpace::Definite(f32::NEG_INFINITY), None, None),
        (AvailableSpace::Definite(f32::NAN), None, None),
        (AvailableSpace::MaxContent, Some(f32::INFINITY), None),
        (AvailableSpace::MaxContent, Some(f32::INFINITY), Some(180.0)),
        (AvailableSpace::MaxContent, Some(f32::NEG_INFINITY), Some(180.0)),
        (AvailableSpace::MaxContent, Some(f32::NAN), Some(180.0)),
        (AvailableSpace::MaxContent, Some(300.0), Some(f32::NAN)),
    ] {
        let mut st_nf = LayoutStore::new();
        st_nf.begin_commit();
        let m0 = st_nf.begin_children();
        let mut k0 = LayoutStyle::rune_base(FlexDirection::Row);
        k0.set_height(length(20.0));
        let (a, _) = st_nf.sync_node(2, 1, k0, None, false, m0, false);
        let m1 = st_nf.begin_children();
        let mut k1 = LayoutStyle::rune_base(FlexDirection::Row);
        k1.set_width(length(40.0));
        k1.set_height(length(20.0));
        let (b, _) = st_nf.sync_node(3, 2, k1, None, false, m1, false);
        let rm = st_nf.begin_children();
        st_nf.push_child(a);
        st_nf.push_child(b);
        let mut g = LayoutStyle::rune_base(FlexDirection::Row);
        if let Some(mn) = min_w { g.set_min_width(length(mn)); }
        if let Some(mx) = max_w { g.set_max_width(length(mx)); }
        g.set_justify_content(JustifyContent::CENTER);
        g.set_grid_column_tracks(&[GridTrack::fr(1.0), GridTrack::fr(2.0)]);
        let (r, _) = st_nf.sync_node(1, 0, g, None, false, rm, false);
        st_nf.finish_flatten();
        st_nf.compute_layout(r, Size::new(avail_w, AvailableSpace::MaxContent), def_leaf);
        assert_box_finite(st_nf.box_layout(r));
        assert_box_finite(st_nf.box_layout(a));
        assert_box_finite(st_nf.box_layout(b));
        if min_w == Some(300.0) && max_w.is_some_and(f32::is_nan) {
            approx(st_nf.box_layout(r).w, 300.0);
        }
    }

    // Non-finite flex factors do not poison track or child layout.
    let mut st_ff = LayoutStore::new();
    st_ff.begin_commit();
    let mut kids = Vec::new();
    for i in 0..3u64 {
        let m = st_ff.begin_children();
        let mut k = LayoutStyle::rune_base(FlexDirection::Row);
        k.set_height(length(20.0));
        kids.push(st_ff.sync_node(i + 2, i as u32 + 1, k, None, false, m, false).0);
    }
    let rm = st_ff.begin_children();
    for &c in &kids { st_ff.push_child(c); }
    let mut g = LayoutStyle::rune_base(FlexDirection::Row);
    g.set_width(length(200.0));
    g.set_grid_column_tracks(&[
        GridTrack::fr(f32::INFINITY),
        GridTrack::fr(f32::NAN),
        GridTrack::fr(1.0),
    ]);
    let (r, _) = st_ff.sync_node(1, 0, g, None, false, rm, false);
    st_ff.finish_flatten();
    st_ff.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    assert_box_finite(st_ff.box_layout(r));
    for &c in &kids {
        assert_box_finite(st_ff.box_layout(c));
    }

    // Uniform fixed-track grid fast path sanitizes non-finite min/max constraints and keeps min > max.
    for (min_w, max_w) in [
        (Some(f32::INFINITY), None),
        (Some(f32::INFINITY), Some(180.0)),
        (Some(f32::NAN), Some(180.0)),
        (Some(300.0), Some(180.0)),
        (Some(300.0), Some(f32::NAN)),
    ] {
        let mut st_u = LayoutStore::new();
        st_u.begin_commit();
        let m0 = st_u.begin_children();
        let (u0, _) = st_u.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m0, false);
        let m1 = st_u.begin_children();
        let (u1, _) = st_u.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m1, false);
        let rm = st_u.begin_children();
        st_u.push_child(u0);
        st_u.push_child(u1);
        let mut ug = LayoutStyle::rune_base(FlexDirection::Row);
        if let Some(mn) = min_w { ug.set_min_width(length(mn)); }
        if let Some(mx) = max_w { ug.set_max_width(length(mx)); }
        ug.set_justify_content(JustifyContent::CENTER);
        ug.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        ug.set_grid_auto_rows(&[GridTrack::fixed(40.0)]);
        let (ur, _) = st_u.sync_node(1, 0, ug, None, false, rm, false);
        st_u.finish_flatten();
        st_u.compute_layout(ur, Size::MAX_CONTENT, def_leaf);
        assert_box_finite(st_u.box_layout(ur));
        assert_box_finite(st_u.box_layout(u0));
        assert_box_finite(st_u.box_layout(u1));
        if min_w == Some(f32::INFINITY) && max_w.is_none() {
            approx(st_u.box_layout(ur).w, 200.0);
        } else if min_w == Some(300.0) {
            approx(st_u.box_layout(ur).w, 300.0);
        }
    }

    // ComputeSize early return in enter_grid ignores min_width = +inf so max_width = 180 wins.
    for cols in [[(100.0, 0.0), (100.0, 0.0)], [(100.0, 0.0), (120.0, 0.0)]] {
        let mut st_cs = LayoutStore::new();
        st_cs.begin_commit();
        let m0 = st_cs.begin_children();
        let (c0, _) = st_cs.sync_node(10, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m0, false);
        let m1 = st_cs.begin_children();
        let (c1, _) = st_cs.sync_node(11, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m1, false);
        let gm = st_cs.begin_children();
        st_cs.push_child(c0);
        st_cs.push_child(c1);
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_columns(&cols);
        gs.set_grid_auto_rows(&[GridTrack::fixed(40.0)]);
        gs.set_height(length(40.0));
        gs.set_min_width(length(f32::INFINITY));
        gs.set_max_width(length(180.0));
        let (grid, _) = st_cs.sync_node(2, 0, gs, None, false, gm, false);
        let bm = st_cs.begin_children();
        st_cs.push_child(grid);
        let mut bs = LayoutStyle::rune_base(FlexDirection::Row);
        bs.set_display(Display::Block);
        let (blk, _) = st_cs.sync_node(3, 0, bs, None, false, bm, false);
        let sm = st_cs.begin_children();
        let mut ss = LayoutStyle::rune_base(FlexDirection::Row);
        ss.set_width(length(10.0));
        ss.set_height(length(10.0));
        let (sib, _) = st_cs.sync_node(4, 0, ss, None, false, sm, false);
        let rm = st_cs.begin_children();
        st_cs.push_child(blk);
        st_cs.push_child(sib);
        let (root, _) = st_cs.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
        st_cs.finish_flatten();
        st_cs.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        assert_box_finite(st_cs.box_layout(root));
        assert_box_finite(st_cs.box_layout(blk));
        assert_box_finite(st_cs.box_layout(grid));
        approx(st_cs.box_layout(grid).w, 180.0);
        approx(st_cs.box_layout(blk).w, 180.0);
        approx(st_cs.box_layout(sib).x, 180.0);
    }

    // Nested grid child with min_width = +inf and max_width = 180 stays finite in uniform and general parent grids.
    for outer_cols in [[(240.0, 0.0), (240.0, 0.0)], [(240.0, 0.0), (200.0, 0.0)]] {
        let mut st_ng = LayoutStore::new();
        st_ng.begin_commit();
        let m0 = st_ng.begin_children();
        let (gc0, _) = st_ng.sync_node(10, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m0, false);
        let m1 = st_ng.begin_children();
        let (gc1, _) = st_ng.sync_node(11, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m1, false);
        let im = st_ng.begin_children();
        st_ng.push_child(gc0);
        st_ng.push_child(gc1);
        let mut is = LayoutStyle::rune_base(FlexDirection::Row);
        is.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        is.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        is.set_min_width(length(f32::INFINITY));
        is.set_max_width(length(180.0));
        let (inner, _) = st_ng.sync_node(2, 0, is, None, false, im, false);
        let sm = st_ng.begin_children();
        let (sib, _) = st_ng.sync_node(3, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, sm, false);
        let om = st_ng.begin_children();
        st_ng.push_child(inner);
        st_ng.push_child(sib);
        let mut os = LayoutStyle::rune_base(FlexDirection::Row);
        os.set_grid_columns(&outer_cols);
        os.set_grid_auto_rows(&[GridTrack::fixed(60.0)]);
        let (outer, _) = st_ng.sync_node(1, 0, os, None, false, om, false);
        st_ng.finish_flatten();
        st_ng.compute_layout(outer, Size::MAX_CONTENT, def_leaf);
        assert_box_finite(st_ng.box_layout(outer));
        assert_box_finite(st_ng.box_layout(inner));
        assert_box_finite(st_ng.box_layout(gc0));
        assert_box_finite(st_ng.box_layout(gc1));
        assert_box_finite(st_ng.box_layout(sib));
        approx(st_ng.box_layout(inner).w, 180.0);
    }

    // Intrinsic tracks (min-content / auto) sanitize child min_width = +inf before caching.
    for track in [GridTrack::min_content(), GridTrack::auto()] {
        let mut st_it = LayoutStore::new();
        st_it.set_retain_grid_info(true);
        st_it.begin_commit();
        let m_auto = st_it.begin_children();
        let mut s_auto = LayoutStyle::rune_base(FlexDirection::Row);
        s_auto.set_min_width(length(f32::INFINITY));
        let (c_auto, _) = st_it.sync_node(2, 1, s_auto, None, false, m_auto, false);
        let m_pref = st_it.begin_children();
        let mut s_pref = LayoutStyle::rune_base(FlexDirection::Row);
        s_pref.set_width(length(200.0));
        s_pref.set_min_width(length(f32::INFINITY));
        s_pref.set_max_width(length(120.0));
        let (c_pref, _) = st_it.sync_node(3, 2, s_pref, None, false, m_pref, false);
        let m0 = st_it.begin_children();
        let (gc0, _) = st_it.sync_node(10, 3, LayoutStyle::rune_base(FlexDirection::Row), None, false, m0, false);
        let m1 = st_it.begin_children();
        let (gc1, _) = st_it.sync_node(11, 4, LayoutStyle::rune_base(FlexDirection::Row), None, false, m1, false);
        let im = st_it.begin_children();
        st_it.push_child(gc0);
        st_it.push_child(gc1);
        let mut is = LayoutStyle::rune_base(FlexDirection::Row);
        is.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        is.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
        is.set_min_width(length(f32::INFINITY));
        is.set_max_width(length(180.0));
        let (c_nested, _) = st_it.sync_node(4, 0, is, None, false, im, false);
        let rm = st_it.begin_children();
        st_it.push_child(c_auto);
        st_it.push_child(c_pref);
        st_it.push_child(c_nested);
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_grid_column_tracks(&[track, track, track]);
        gs.set_grid_auto_rows(&[GridTrack::auto()]);
        let (root, _) = st_it.sync_node(1, 0, gs, None, false, rm, false);
        st_it.finish_flatten();
        st_it.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            assert!(inp.known_dimensions.width.is_none_or(f32::is_finite));
            assert!(inp.known_dimensions.height.is_none_or(f32::is_finite));
            def_leaf(inp, ctx, s)
        });
        let info = st_it.detailed_grid_info(root).expect("detailed grid info");
        assert_eq!(info.columns.positions.len(), 3);
        assert_eq!(info.rows.positions.len(), 1);
        for pos in info.columns.positions.iter().chain(info.rows.positions.iter()) {
            assert!(pos.start.is_finite() && pos.end.is_finite());
        }
        approx(info.columns.positions[0].end - info.columns.positions[0].start, 0.0);
        approx(info.columns.positions[1].end - info.columns.positions[1].start, 120.0);
        approx(info.columns.positions[2].end - info.columns.positions[2].start, 180.0);
        approx(info.rows.positions[0].end - info.rows.positions[0].start, 30.0);
        for node in [root, c_auto, c_pref, c_nested] {
            assert_box_finite(st_it.box_layout(node));
        }
        approx(st_it.box_layout(c_auto).w, 0.0);
        approx(st_it.box_layout(c_pref).w, 120.0);
        approx(st_it.box_layout(c_nested).w, 180.0);
        approx(st_it.box_layout(root).w, 300.0);
    }
}

#[test]
fn dense_full_span_items_scan_remaining_boundary_minor_tracks() {
    let auto_line = Line::new(GridPlacement::Auto, GridPlacement::Auto);
    let full_span = Line::new(GridPlacement::Auto, span(4096));

    // RowDense: two 4,096-row-spanning items in a 2-column grid land in col 0 and col 1.
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..2u64 {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_grid_column(auto_line);
        s.set_grid_row(full_span);
        kids.push(st.sync_node(i + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut g = LayoutStyle::rune_base(FlexDirection::Row);
    g.set_grid_auto_flow(GridAutoFlow::RowDense);
    g.set_grid_columns(&[(50.0, 0.0), (50.0, 0.0)]);
    g.set_grid_auto_rows(&[GridTrack::fixed(1.0)]);
    let (r, _) = st.sync_node(1, 0, g, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    let info = st.detailed_grid_info(r).expect("detailed grid info");
    assert_eq!(info.columns.positions.len(), 2);
    assert_eq!(info.rows.positions.len(), 4096);
    assert_eq!(info.items.len(), 2);
    assert_eq!((info.items[0].column_start, info.items[0].column_end), (1, 2));
    assert_eq!((info.items[1].column_start, info.items[1].column_end), (2, 3));
    approx(st.box_layout(kids[0]).x, 0.0);
    approx(st.box_layout(kids[1]).x, 50.0);

    // ColumnDense: two 4,096-column-spanning items in a 2-row grid land in row 0 and row 1.
    let mut st_col = LayoutStore::new();
    st_col.set_retain_grid_info(true);
    st_col.begin_commit();
    let mut col_kids = Vec::new();
    for i in 0..2u64 {
        let m = st_col.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_grid_column(full_span);
        s.set_grid_row(auto_line);
        col_kids.push(st_col.sync_node(i + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = st_col.begin_children();
    for &c in &col_kids { st_col.push_child(c); }
    let mut gc = LayoutStyle::rune_base(FlexDirection::Row);
    gc.set_grid_auto_flow(GridAutoFlow::ColumnDense);
    gc.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    gc.set_grid_auto_columns(&[GridTrack::fixed(1.0)]);
    let (rc, _) = st_col.sync_node(1, 0, gc, None, false, rm, false);
    st_col.finish_flatten();
    st_col.compute_layout(rc, Size::MAX_CONTENT, def_leaf);
    let info_col = st_col.detailed_grid_info(rc).expect("detailed grid info");
    assert_eq!(info_col.columns.positions.len(), 4096);
    assert_eq!(info_col.rows.positions.len(), 2);
    assert_eq!(info_col.items.len(), 2);
    assert_eq!((info_col.items[0].row_start, info_col.items[0].row_end), (1, 2));
    assert_eq!((info_col.items[1].row_start, info_col.items[1].row_end), (2, 3));
    approx(st_col.box_layout(col_kids[0]).y, 0.0);
    approx(st_col.box_layout(col_kids[1]).y, 50.0);
}
