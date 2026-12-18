//! Integration tests for CSS Grid track bounds, `set_grid_cell` clamping, `take_box_placement`
//! display preservation, sparse multi-span intrinsic sizing, staggered `fit-content` distribution,
//! negative baselines, and non-finite box-edge sanitization.

#[cfg(feature = "css-grid")]
use rune_layout::compute_leaf_layout;
use rune_layout::length::MAX_GRID_TRACKS;
use rune_layout::prelude::*;

#[cfg(feature = "css-grid")]
fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

#[cfg(feature = "css-grid")]
fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

#[cfg(feature = "css-grid")]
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

#[cfg(feature = "css-grid")]
fn assert_box_and_inset_finite(b: BoxLayout) {
    assert_box_finite(b);
    assert!(
        b.inset.iter().all(|v| v.is_finite()),
        "expected finite BoxLayout inset, got {:?}",
        b.inset,
    );
}

fn explicit_len(def: Option<&TrackDef>) -> usize {
    match def {
        Some(TrackDef::Explicit(tracks)) => tracks.len(),
        other => panic!("expected TrackDef::Explicit, got {other:?}"),
    }
}

#[test]
fn set_grid_cell_clamps_i16_boundary_and_usize_max_without_overflow_or_negative_lines() {
    let cases = [
        0usize,
        1,
        7,
        (i16::MAX as usize) - 2,
        (i16::MAX as usize) - 1,
        i16::MAX as usize,
        (i16::MAX as usize) + 1,
        u16::MAX as usize,
        usize::MAX / 2,
        usize::MAX,
    ];
    for col in cases {
        let mut cell = LayoutStyle::rune_base(FlexDirection::Row);
        cell.set_grid_cell(col);
        let mut placed = LayoutStyle::rune_base(FlexDirection::Row);
        placed.set_grid_place(col, 1, 0, 1);

        let expected = (col.min(i16::MAX as usize - 1) + 1) as i16;
        assert!(expected >= 1);
        assert_eq!(
            cell.grid_column(),
            Line::new(GridPlacement::Line(GridLine(expected)), GridPlacement::Span(1)),
        );
        assert_eq!(
            cell.grid_row(),
            Line::new(GridPlacement::Line(GridLine(1)), GridPlacement::Span(1)),
        );
        assert_eq!(cell.grid_column(), placed.grid_column());
        assert_eq!(cell.grid_row(), placed.grid_row());
    }
}

#[cfg(feature = "css-grid")]
#[test]
fn track_builders_and_repeat_count_cap_at_max_grid_tracks_without_oom() {
    assert_eq!(MAX_GRID_TRACKS, 4096);
    assert_eq!(evenly_sized_tracks(0).len(), 1);
    assert_eq!(evenly_sized_tracks(1).len(), 1);
    assert_eq!(evenly_sized_tracks(usize::MAX).len(), MAX_GRID_TRACKS);

    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_equal_columns(0);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.cols.as_ref())), 1);
    s.set_equal_columns(usize::MAX);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.cols.as_ref())), MAX_GRID_TRACKS);
    s.set_equal_rows(0);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.rows.as_ref())), 1);
    s.set_equal_rows(usize::MAX);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.rows.as_ref())), MAX_GRID_TRACKS);

    let over = MAX_GRID_TRACKS + 512;
    let pairs = vec![(10.0, 1.0); over];
    let tracks = vec![GridTrack::fixed(5.0); over];
    s.set_grid_columns(&pairs);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.cols.as_ref())), MAX_GRID_TRACKS);
    s.set_grid_rows(&pairs);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.rows.as_ref())), MAX_GRID_TRACKS);
    s.set_grid_column_tracks(&tracks);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.cols.as_ref())), MAX_GRID_TRACKS);
    s.set_grid_row_tracks(&tracks);
    assert_eq!(explicit_len(s.grid_style().and_then(|g| g.rows.as_ref())), MAX_GRID_TRACKS);
    s.set_grid_auto_columns(&tracks);
    assert_eq!(s.grid_style().map_or(0, |g| g.auto_cols().len()), MAX_GRID_TRACKS);
    s.set_grid_auto_rows(&tracks);
    assert_eq!(s.grid_style().map_or(0, |g| g.auto_rows().len()), MAX_GRID_TRACKS);

    // `repeat(Count(u16::MAX), ...)` and oversized `Style` auto tracks stop at `MAX_GRID_TRACKS`.
    let mut raw = Style::DEFAULT;
    raw.display = Display::Grid;
    raw.grid_template_columns = vec![repeat(
        RepetitionCount::Count(u16::MAX),
        vec![GridTrack::fixed(2.0), GridTrack::fixed(3.0)],
    )];
    raw.grid_template_rows = vec![
        repeat(RepetitionCount::Count(u16::MAX), Vec::new()),
        GridTemplateComponent::Single(GridTrack::fixed(9.0)),
    ];
    raw.grid_auto_columns = vec![GridTrack::fixed(6.0); over];
    raw.grid_auto_rows = vec![GridTrack::fixed(7.0); over];
    let from_raw = LayoutStyle::from_style(raw);
    let gs = from_raw.grid_style().expect("grid style");
    assert_eq!(explicit_len(gs.cols.as_ref()), MAX_GRID_TRACKS);
    assert_eq!(explicit_len(gs.rows.as_ref()), 1);
    assert_eq!(gs.auto_cols().len(), MAX_GRID_TRACKS);
    assert_eq!(gs.auto_rows().len(), MAX_GRID_TRACKS);

    // Only single-track `minmax(fixed >= 0, fr > 0)` and equal `fixed >= 0` lower to `AutoRepeat`.
    let mut valid_fit = Style::DEFAULT;
    valid_fit.grid_template_columns =
        vec![repeat(RepetitionCount::AutoFit, vec![minmax(GridTrack::fixed(80.0), GridTrack::fr(1.5))])];
    valid_fit.grid_template_rows =
        vec![repeat(RepetitionCount::AutoFill, vec![GridTrack::fixed(40.0)])];
    let vf = LayoutStyle::from_style(valid_fit);
    let vf_gs = vf.grid_style().expect("valid auto-repeat");
    assert!(matches!(
        vf_gs.cols,
        Some(TrackDef::AutoRepeat { mode: AutoRepeatMode::AutoFit, min_px, share })
            if min_px == 80.0 && share == 1.5
    ));
    assert!(matches!(
        vf_gs.rows,
        Some(TrackDef::AutoRepeat { mode: AutoRepeatMode::AutoFill, min_px, share })
            if min_px == 40.0 && share == 0.0
    ));

    let rejected = [
        GridTrack::fr(1.0),
        GridTrack::percent(0.5),
        minmax(GridTrack::fixed(40.0), GridTrack::fixed(80.0)),
        minmax(GridTrack::fixed(-10.0), GridTrack::fr(1.0)),
        minmax(GridTrack::fixed(40.0), GridTrack::fr(0.0)),
        GridTrack::fixed(f32::INFINITY),
        GridTrack::fixed(f32::NAN),
        GridTrack {
            min_val: 40.0,
            max_val: f32::NAN,
            min_tag: TrackTag::Fixed,
            max_tag: TrackTag::Fr,
        },
        GridTrack {
            min_val: 40.0,
            max_val: f32::INFINITY,
            min_tag: TrackTag::Fixed,
            max_tag: TrackTag::Fr,
        },
    ];
    for track in rejected {
        for mode in [RepetitionCount::AutoFit, RepetitionCount::AutoFill] {
            let mut st = Style::DEFAULT;
            st.grid_template_columns = vec![repeat(mode, vec![track])];
            let compact = LayoutStyle::from_style(st);
            assert_eq!(
                explicit_len(compact.grid_style().and_then(|g| g.cols.as_ref())),
                1,
                "track {track:?} with {mode:?} must stay explicit",
            );
        }
    }

    // Uniform grids still allow > MAX_GRID_TRACKS implicit rows when backed by `auto_rows`.
    let count = MAX_GRID_TRACKS + 100;
    let mut store = LayoutStore::new();
    store.begin_commit();
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let m = store.begin_children();
        let (id, _) = store.sync_node(
            i as u64 + 2,
            i as u32 + 1,
            LayoutStyle::rune_base(FlexDirection::Row),
            None,
            false,
            m,
            false,
        );
        kids.push(id);
    }
    let last = kids[count - 1];
    let rm = store.begin_children();
    for &c in &kids {
        store.push_child(c);
    }
    let mut ug = LayoutStyle::rune_base(FlexDirection::Row);
    ug.set_grid_column_tracks(&[GridTrack::fixed(20.0)]);
    ug.set_grid_auto_rows(&[GridTrack::fixed(2.0)]);
    let (root, _) = store.sync_node(1, 0, ug, None, false, rm, false);
    store.finish_flatten();
    store.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(store.box_layout(root).h, count as f32 * 2.0);
    approx(store.box_layout(last).y, (count - 1) as f32 * 2.0);
}

#[test]
fn take_box_placement_preserves_block_flow_root_and_grid_across_inline_and_cold_hidden_states() {
    for disp in [Display::Flex, Display::Block, Display::FlowRoot, Display::Grid] {
        // Inline visible & hidden.
        for hidden in [false, true] {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_display(disp);
            if hidden {
                s.set_hidden(true);
            }
            assert!(s.is_inline_only());
            let mut outer = s.take_box_placement();
            assert!(s.is_inline_only() && outer.is_inline_only());
            assert_eq!(s.display(), disp);
            assert!(!s.is_hidden());
            if hidden {
                assert_eq!(outer.display(), Display::None);
                outer.set_hidden(false);
                assert_eq!(outer.display(), Display::Flex);
            } else {
                assert_eq!(outer.display(), Display::Flex);
            }
        }

        // Cold `BoxModel` (both collapsing back to inline and staying cold via retained border).
        for keep_cold in [false, true] {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_display(disp);
            s.set_margin_left(12.0);
            s.set_size(Size::new(length(100.0), length(50.0)));
            if keep_cold {
                s.set_border([2.0; 4]);
            }
            s.set_hidden(true);
            assert!(!s.is_inline_only());
            let mut outer = s.take_box_placement();
            assert_eq!(outer.display(), Display::None);
            assert_eq!(outer.margin().left, LengthPercentageAuto::length(12.0));
            assert_eq!(s.display(), disp);
            assert!(!s.is_hidden());
            assert_eq!(s.is_inline_only(), !keep_cold);
            assert_eq!(s.margin().left, LengthPercentageAuto::ZERO);
            assert_eq!(s.flex_grow(), 1.0);
            assert_eq!(s.flex_basis(), Dimension::ZERO);
            outer.set_hidden(false);
            assert_eq!(outer.display(), Display::Flex);
        }
    }

    // Hidden style with auto grid tracks still promotes to `Display::Grid` (`was_grid`).
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_auto_columns(&[GridTrack::fixed(75.0)]);
    gs.set_hidden(true);
    let outer = gs.take_box_placement();
    assert_eq!(outer.display(), Display::None);
    assert_eq!(gs.display(), Display::Grid);
}

#[cfg(feature = "css-grid")]
#[test]
fn multi_span_4096_intrinsic_skip_and_staggered_fit_content_distribution() {
    // Sparse spans `{1, 4096}` skip intermediate empty spans while sizing all 4,096 auto columns.
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let m0 = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_grid_place(0, 1, 0, 1);
    s0.set_size(Size::new(length(10.0), length(10.0)));
    let (c0, _) = st.sync_node(2, 1, s0, None, false, m0, false);
    let m1 = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_grid_column(Line::new(line(1), span(MAX_GRID_TRACKS as u16)));
    s1.set_grid_row(Line::new(line(2), span(1)));
    s1.set_size(Size::new(length(4106.0), length(10.0)));
    let (c1, _) = st.sync_node(3, 2, s1, None, false, m1, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_display(Display::Grid);
    gs.set_grid_auto_columns(&[GridTrack::AUTO]);
    gs.set_grid_auto_rows(&[GridTrack::AUTO]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let info = st.detailed_grid_info(root).expect("grid info");
    assert_eq!(info.columns.positions.len(), MAX_GRID_TRACKS);
    approx(info.columns.positions[0].end - info.columns.positions[0].start, 11.0);
    approx(info.columns.positions[1].end - info.columns.positions[1].start, 1.0);
    approx(
        info.columns.positions[MAX_GRID_TRACKS - 1].end
            - info.columns.positions[MAX_GRID_TRACKS - 1].start,
        1.0,
    );
    approx(st.box_layout(root).w, 4106.0);
    approx(st.box_layout(c1).w, 4106.0);

    // 511 halving `fit-content` tracks + 1 `auto` track require 10 clamping passes (> old cap 8).
    const BITS: usize = 9;
    let total_tracks = 1usize << BITS;
    let total_width = total_tracks as f32 * 16.0;
    let mut tracks = Vec::with_capacity(total_tracks);
    let mut expected = Vec::with_capacity(total_tracks);
    let mut cum = 0.0f32;
    let mut share = 16.0f32;
    for p in 0..BITS {
        let group = 1usize << (BITS - 1 - p);
        let cap = cum + 1.0;
        for _ in 0..group {
            tracks.push(GridTrack::fit_content_px(cap));
            expected.push(cap);
        }
        cum += share;
        share -= 1.0;
    }
    tracks.push(GridTrack::AUTO);
    expected.push(cum + share);

    let mut st_fc = LayoutStore::new();
    st_fc.set_retain_grid_info(true);
    st_fc.begin_commit();
    let mc = st_fc.begin_children();
    let mut sp = LayoutStyle::rune_base(FlexDirection::Row);
    sp.set_grid_place(0, total_tracks, 0, 1);
    let (spanner, _) = st_fc.sync_node(2, 1, sp, Some(1), false, mc, false);
    let rm = st_fc.begin_children();
    st_fc.push_child(spanner);
    let mut gfc = LayoutStyle::rune_base(FlexDirection::Row);
    gfc.set_grid_column_tracks(&tracks);
    gfc.set_grid_rows(&[(20.0, 0.0)]);
    let (r_fc, _) = st_fc.sync_node(1, 0, gfc, None, false, rm, false);
    st_fc.finish_flatten();
    st_fc.compute_layout(r_fc, Size::MAX_CONTENT, |inp, ctx, style| {
        compute_leaf_layout(inp, style, |_, avail| {
            if ctx == Some(1) {
                let w = match avail.width {
                    AvailableSpace::MaxContent => total_width,
                    _ => 0.0,
                };
                Size::new(w, 20.0)
            } else {
                Size::ZERO
            }
        })
    });
    let info_fc = st_fc.detailed_grid_info(r_fc).expect("fit-content grid info");
    assert_eq!(info_fc.columns.positions.len(), total_tracks);
    for (i, (&exp, pos)) in expected.iter().zip(info_fc.columns.positions.iter()).enumerate() {
        let got = pos.end - pos.start;
        assert!((got - exp).abs() <= 1e-2, "col {i}: expected {exp}, got {got}");
    }
    approx(st_fc.box_layout(r_fc).w, total_width);
}

#[cfg(feature = "css-grid")]
#[test]
fn grid_negative_baseline_and_non_finite_box_edges_stay_exact_and_finite() {
    // Negative baselines align to their true max (`-4.0`, not `0.0`); non-finite baselines fall back.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let make = |st: &mut LayoutStore, key: u64, idx: u32, h: f32, align: Option<AlignSelf>, scroll: bool, col: usize, row: usize| {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_height(length(h));
        s.set_grid_place(col, 1, row, 1);
        if let Some(a) = align {
            s.set_align_self(Some(a));
        }
        if scroll {
            s.set_overflow(Overflow::Scroll, Overflow::Scroll);
        }
        st.sync_node(key, idx, s, Some(key), false, m, false).0
    };
    let a = make(&mut st, 2, 1, 20.0, None, false, 0, 0);
    let b = make(&mut st, 3, 2, 20.0, None, false, 1, 0);
    let c = make(&mut st, 4, 3, 10.0, Some(AlignSelf::START), false, 0, 1);
    let d = make(&mut st, 5, 4, 12.0, None, false, 0, 2);
    let e = make(&mut st, 6, 5, 20.0, None, false, 1, 2);
    let f = make(&mut st, 7, 6, 15.0, None, true, 0, 3);
    let g = make(&mut st, 8, 7, 20.0, None, false, 1, 3);
    let rm = st.begin_children();
    for k in [a, b, c, d, e, f, g] {
        st.push_child(k);
    }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_width(length(200.0));
    gs.set_equal_columns(2);
    gs.set_grid_rows(&[(40.0, 0.0), (30.0, 0.0), (40.0, 0.0), (40.0, 0.0)]);
    gs.set_align_items(AlignItems::BASELINE);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, style| {
        let mut out = compute_leaf_layout(inp, style, |_, _| Size::ZERO);
        out.baselines.first = match ctx {
            Some(1) => Some(-10.0),
            Some(2) => Some(-4.0),
            Some(4) => Some(f32::NAN),
            Some(5) => Some(f32::INFINITY),
            Some(6) => Some(-8.0),
            Some(7) => Some(f32::NEG_INFINITY),
            _ => None,
        };
        out
    });
    approx(st.box_layout(a).y, 6.0);
    approx(st.box_layout(b).y, 0.0);
    approx(st.first_baseline(root).expect("root first baseline"), -4.0);
    approx(st.box_layout(c).y, 40.0);
    approx(st.box_layout(d).y, 78.0);
    approx(st.box_layout(e).y, 70.0);
    approx(st.box_layout(f).y, 130.0);
    approx(st.box_layout(g).y, 110.0);

    // General grid sanitizes non-finite padding, border, margin, inset, and non-positive scrollbar.
    for bad_sw in [-8.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut st_g = LayoutStore::new();
        st_g.begin_commit();
        let m0 = st_g.begin_children();
        let mut k0 = LayoutStyle::rune_base(FlexDirection::Row);
        k0.set_pad_left(f32::NAN);
        k0.set_border([f32::INFINITY, f32::NAN, f32::NEG_INFINITY, 2.0]);
        k0.set_margin(Rect {
            left: length(f32::NAN),
            right: length(10.0),
            top: length(f32::INFINITY),
            bottom: length(f32::NEG_INFINITY),
        });
        k0.set_position(Position::Relative);
        k0.set_inset(Rect {
            left: length(f32::NAN),
            right: length(12.0),
            top: length(f32::INFINITY),
            bottom: length(5.0),
        });
        k0.set_overflow(Overflow::Scroll, Overflow::Scroll);
        k0.set_scrollbar_width(bad_sw);
        let (n0, _) = st_g.sync_node(2, 1, k0, None, false, m0, false);

        let m1 = st_g.begin_children();
        let mut k1 = LayoutStyle::rune_base(FlexDirection::Row);
        k1.set_position(Position::Relative);
        k1.set_inset(Rect {
            left: LengthPercentageAuto::AUTO,
            right: length(f32::INFINITY),
            top: LengthPercentageAuto::AUTO,
            bottom: length(f32::NAN),
        });
        let (n1, _) = st_g.sync_node(3, 2, k1, None, false, m1, false);

        let rm = st_g.begin_children();
        st_g.push_child(n0);
        st_g.push_child(n1);
        let mut gg = LayoutStyle::rune_base(FlexDirection::Row);
        gg.set_size(Size::new(length(120.0), length(40.0)));
        gg.set_equal_columns(2);
        gg.set_grid_rows(&[(40.0, 0.0)]);
        gg.set_pad_left(f32::NAN);
        gg.set_pad_right(10.0);
        gg.set_pad_top(f32::INFINITY);
        gg.set_border([0.0, f32::NEG_INFINITY, 0.0, 10.0]);
        gg.set_overflow(Overflow::Scroll, Overflow::Scroll);
        gg.set_scrollbar_width(bad_sw);
        let (rg, _) = st_g.sync_node(1, 0, gg, None, false, rm, false);
        st_g.finish_flatten();
        st_g.compute_layout(rg, Size::MAX_CONTENT, def_leaf);

        assert_box_finite(st_g.box_layout(rg));
        let b0 = st_g.box_layout(n0);
        let b1 = st_g.box_layout(n1);
        assert_box_and_inset_finite(b0);
        assert_box_and_inset_finite(b1);
        approx(b0.x, 10.0);
        approx(b0.y, 0.0);
        approx(b0.w, 40.0);
        approx(b0.h, 40.0);
        approx(b0.inset[0], 2.0);
        approx(b0.inset[1], 0.0);
        approx(b0.inset[2], 0.0);
        approx(b0.inset[3], 0.0);
        approx(b1.x, 60.0);
        approx(b1.w, 50.0);
    }

    // Uniform grid fast path sanitizes non-finite container/child box edges and scrollbar width.
    let mut st_u = LayoutStore::new();
    st_u.begin_commit();
    let m0 = st_u.begin_children();
    let mut u0s = LayoutStyle::rune_base(FlexDirection::Row);
    u0s.set_padding_all(f32::NAN);
    u0s.set_border([f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::INFINITY]);
    u0s.set_margin(Rect {
        left: length(f32::NAN),
        right: length(f32::INFINITY),
        top: length(f32::NEG_INFINITY),
        bottom: length(f32::NAN),
    });
    u0s.set_inset(Rect {
        left: length(f32::NAN),
        right: length(10.0),
        top: length(f32::NEG_INFINITY),
        bottom: length(5.0),
    });
    u0s.set_overflow(Overflow::Scroll, Overflow::Scroll);
    u0s.set_scrollbar_width(-6.0);
    let (u0, _) = st_u.sync_node(2, 1, u0s, None, false, m0, false);

    let m1 = st_u.begin_children();
    let mut u1s = LayoutStyle::rune_base(FlexDirection::Row);
    u1s.set_size(Size::new(length(20.0), length(10.0)));
    u1s.set_margin_left(5.0);
    u1s.set_margin_right(f32::NAN);
    u1s.set_inset(Rect {
        left: LengthPercentageAuto::AUTO,
        right: length(f32::INFINITY),
        top: LengthPercentageAuto::AUTO,
        bottom: length(f32::NAN),
    });
    u1s.set_overflow(Overflow::Scroll, Overflow::Scroll);
    u1s.set_scrollbar_width(f32::NAN);
    let (u1, _) = st_u.sync_node(3, 2, u1s, None, false, m1, false);

    let rm = st_u.begin_children();
    st_u.push_child(u0);
    st_u.push_child(u1);
    let mut ug = LayoutStyle::rune_base(FlexDirection::Row);
    ug.set_grid_columns(&[(50.0, 0.0), (50.0, 0.0)]);
    ug.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
    ug.set_pad_left(f32::NAN);
    ug.set_pad_right(6.0);
    ug.set_pad_top(f32::INFINITY);
    ug.set_pad_bottom(4.0);
    ug.set_border([f32::NEG_INFINITY, 2.0, f32::NAN, 3.0]);
    let (ru, _) = st_u.sync_node(1, 0, ug, None, false, rm, false);
    st_u.finish_flatten();
    st_u.compute_layout(ru, Size::MAX_CONTENT, def_leaf);

    let br = st_u.box_layout(ru);
    let bu0 = st_u.box_layout(u0);
    let bu1 = st_u.box_layout(u1);
    assert_box_finite(br);
    assert_box_and_inset_finite(bu0);
    assert_box_and_inset_finite(bu1);
    approx(br.w, 111.0);
    approx(br.h, 34.0);
    approx(bu0.x, 3.0);
    approx(bu0.y, 0.0);
    approx(bu0.w, 50.0);
    approx(bu0.h, 30.0);
    assert_eq!(bu0.inset, [0.0; 4]);
    approx(bu1.x, 58.0);
    approx(bu1.y, 0.0);
    approx(bu1.w, 20.0);
    approx(bu1.h, 10.0);
    assert_eq!(bu1.inset, [0.0; 4]);
}

#[test]
fn from_style_ref_caps_oversized_templates_and_auto_tracks_preserving_prefix() {
    let over = MAX_GRID_TRACKS + 512;
    let mut raw = Style::DEFAULT;
    raw.display = Display::Grid;
    raw.grid_template_columns = (0..over)
        .map(|i| GridTemplateComponent::Single(GridTrack::fixed(i as f32 + 1.0)))
        .collect();
    raw.grid_template_rows = vec![repeat(
        RepetitionCount::Count(u16::MAX),
        vec![GridTrack::fixed(2.0), GridTrack::fixed(3.0)],
    )];
    raw.grid_auto_columns = (0..over).map(|i| GridTrack::fixed(i as f32 + 10.0)).collect();
    raw.grid_auto_rows = (0..over).map(|i| GridTrack::fixed(i as f32 + 20.0)).collect();

    let from_ref = LayoutStyle::from_style_ref(&raw);
    let from_trait = LayoutStyle::from(&raw);
    assert_eq!(raw.grid_template_columns.len(), over);
    assert_eq!(raw.grid_auto_columns.len(), over);
    assert_eq!(raw.grid_auto_rows.len(), over);
    assert_eq!(from_ref, from_trait);
    assert_eq!(from_ref.display(), Display::Grid);

    let gs = from_ref.grid_style().expect("grid style");
    match gs.cols.as_ref() {
        Some(TrackDef::Explicit(cols)) => {
            assert_eq!(cols.len(), MAX_GRID_TRACKS);
            assert_eq!(cols[0], GridTrack::fixed(1.0));
            assert_eq!(cols[MAX_GRID_TRACKS - 1], GridTrack::fixed(MAX_GRID_TRACKS as f32));
        }
        other => panic!("expected explicit cols, got {other:?}"),
    }
    assert_eq!(explicit_len(gs.rows.as_ref()), MAX_GRID_TRACKS);
    assert_eq!(gs.auto_cols().len(), MAX_GRID_TRACKS);
    assert_eq!(gs.auto_cols()[0], GridTrack::fixed(10.0));
    assert_eq!(
        gs.auto_cols()[MAX_GRID_TRACKS - 1],
        GridTrack::fixed(MAX_GRID_TRACKS as f32 + 9.0),
    );
    assert_eq!(gs.auto_rows().len(), MAX_GRID_TRACKS);
    assert_eq!(gs.auto_rows()[0], GridTrack::fixed(20.0));
    assert_eq!(
        gs.auto_rows()[MAX_GRID_TRACKS - 1],
        GridTrack::fixed(MAX_GRID_TRACKS as f32 + 19.0),
    );
    assert_eq!(from_ref, LayoutStyle::from_style(raw));
}

#[cfg(feature = "css-grid")]
#[test]
fn grid_measure_sanitizes_each_edge_before_summing() {
    // Definite-size items in auto tracks: `NaN` left margin must not discard the `10 px` right
    // margin (matching placement), and non-finite padding/border edges must not discard valid
    // opposite edges.
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let mc0 = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_size(Size::new(length(20.0), length(12.0)));
    s0.set_margin(Rect {
        left: length(f32::NAN),
        right: length(10.0),
        top: length(f32::INFINITY),
        bottom: length(5.0),
    });
    let (c0, _) = st.sync_node(2, 1, s0, None, false, mc0, false);

    let mc1 = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_box_sizing(BoxSizing::ContentBox);
    s1.set_size(Size::new(length(20.0), length(12.0)));
    s1.set_pad_left(f32::NAN);
    s1.set_pad_right(4.0);
    s1.set_pad_top(f32::NAN);
    s1.set_pad_bottom(2.0);
    s1.set_border([1.0, f32::INFINITY, f32::NAN, 3.0]);
    s1.set_margin(Rect {
        left: length(f32::NAN),
        right: length(10.0),
        top: length(f32::INFINITY),
        bottom: length(5.0),
    });
    let (c1, _) = st.sync_node(3, 2, s1, None, false, mc1, false);

    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_column_tracks(&[GridTrack::AUTO, GridTrack::AUTO]);
    gs.set_grid_auto_rows(&[GridTrack::AUTO]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, _, _| {
        LayoutOutput::from_outer_size(inp.known_dimensions.unwrap_or(Size::ZERO))
    });

    let info = st.detailed_grid_info(root).expect("grid info");
    approx(info.columns.positions[0].end - info.columns.positions[0].start, 30.0);
    approx(info.columns.positions[1].end - info.columns.positions[1].start, 37.0);
    approx(info.rows.positions[0].end - info.rows.positions[0].start, 20.0);
    approx(st.box_layout(root).w, 67.0);
    approx(st.box_layout(root).h, 20.0);
    approx(st.box_layout(c0).x, 0.0);
    approx(st.box_layout(c0).w, 20.0);
    approx(st.box_layout(c0).h, 12.0);
    approx(st.box_layout(c1).x, 30.0);
    approx(st.box_layout(c1).w, 27.0);
    approx(st.box_layout(c1).h, 15.0);

    // Auto-sized leaf in a definite `100 px` column and `auto` row: both `known_dimensions.width`
    // and cross-axis `available_space.width` must subtract the valid `10 px` right margin.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let mc2 = st2.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_margin(Rect {
        left: length(f32::NAN),
        right: length(10.0),
        top: length(0.0),
        bottom: length(0.0),
    });
    let (c2, _) = st2.sync_node(2, 1, s2, Some(1), false, mc2, false);
    let rm2 = st2.begin_children();
    st2.push_child(c2);
    let mut gs2 = LayoutStyle::rune_base(FlexDirection::Row);
    gs2.set_width(length(100.0));
    gs2.set_grid_column_tracks(&[GridTrack::fixed(100.0)]);
    gs2.set_grid_auto_rows(&[GridTrack::AUTO]);
    let (root2, _) = st2.sync_node(1, 0, gs2, None, false, rm2, false);
    st2.finish_flatten();

    let mut seen = None;
    st2.compute_layout(root2, Size::MAX_CONTENT, |inp, ctx, style| {
        if ctx == Some(1) && inp.run_mode == RunMode::ComputeSize {
            seen = Some((inp.known_dimensions.width, inp.available_space.width));
        }
        compute_leaf_layout(inp, style, |known, _| Size::new(known.width.unwrap_or(0.0), 15.0))
    });
    let (kw, aw) = seen.expect("measured auto-sized grid child");
    approx(kw.expect("known stretched width"), 90.0);
    match aw {
        AvailableSpace::Definite(w) => approx(w, 90.0),
        other => panic!("expected definite cross-axis available width, got {other:?}"),
    }
    approx(st2.box_layout(c2).w, 90.0);
    approx(st2.box_layout(c2).h, 15.0);
    approx(st2.box_layout(root2).w, 100.0);
    approx(st2.box_layout(root2).h, 15.0);
}

#[cfg(feature = "css-grid")]
#[test]
fn zero_min_auto_repeat_retains_zero_min_and_bounds_repetitions() {
    // Fixed `0 px` auto-fill: repetition count uses the `1 px` floor and caps at `MAX_GRID_TRACKS`,
    // while every uncollapsed track retains `0 px` width instead of being inflated to `1 px`.
    let mut raw_fixed = Style::DEFAULT;
    raw_fixed.display = Display::Grid;
    raw_fixed.size.width = length(100_000.0);
    raw_fixed.grid_template_columns =
        vec![repeat(RepetitionCount::AutoFill, vec![GridTrack::fixed(0.0)])];
    raw_fixed.grid_template_rows = vec![GridTemplateComponent::Single(GridTrack::fixed(10.0))];

    let mut st_fixed = LayoutStore::new();
    st_fixed.set_retain_grid_info(true);
    st_fixed.begin_commit();
    let mc_fixed = st_fixed.begin_children();
    let (child_fixed, _) = st_fixed.sync_node(
        2,
        1,
        LayoutStyle::rune_base(FlexDirection::Row),
        None,
        false,
        mc_fixed,
        false,
    );
    let rm = st_fixed.begin_children();
    st_fixed.push_child(child_fixed);
    let (root_fixed, _) =
        st_fixed.sync_node(1, 0, LayoutStyle::from_style(raw_fixed), None, false, rm, false);
    st_fixed.finish_flatten();
    st_fixed.compute_layout(root_fixed, Size::MAX_CONTENT, def_leaf);

    let info_fixed = st_fixed.detailed_grid_info(root_fixed).expect("fixed auto-fill grid info");
    assert_eq!(info_fixed.columns.positions.len(), MAX_GRID_TRACKS);
    assert!(info_fixed.columns.collapsed_tracks.is_empty());
    assert!(info_fixed.columns.positions.iter().all(|p| (p.end - p.start).abs() <= 1e-4));
    approx(st_fixed.box_layout(child_fixed).w, 0.0);

    // `minmax(0 px, 1fr)` auto-fill under `max-width: 8 px` and indefinite width: repetition count
    // is `floor(8 / 1) = 8`, yet all uncollapsed tracks stay `0 px` wide (not `1 px`).
    let mut raw_fr = Style::DEFAULT;
    raw_fr.display = Display::Grid;
    raw_fr.max_size.width = length(8.0);
    raw_fr.grid_template_columns = vec![repeat(
        RepetitionCount::AutoFill,
        vec![minmax(GridTrack::fixed(0.0), GridTrack::fr(1.0))],
    )];
    raw_fr.grid_template_rows = vec![GridTemplateComponent::Single(GridTrack::fixed(10.0))];

    let mut st_fr = LayoutStore::new();
    st_fr.set_retain_grid_info(true);
    st_fr.begin_commit();
    let mc = st_fr.begin_children();
    let (child, _) = st_fr.sync_node(
        2,
        1,
        LayoutStyle::rune_base(FlexDirection::Row),
        None,
        false,
        mc,
        false,
    );
    let rm_fr = st_fr.begin_children();
    st_fr.push_child(child);
    let (root_fr, _) =
        st_fr.sync_node(1, 0, LayoutStyle::from_style(raw_fr), None, false, rm_fr, false);
    st_fr.finish_flatten();
    st_fr.compute_layout(root_fr, Size::MAX_CONTENT, def_leaf);

    let info_fr = st_fr.detailed_grid_info(root_fr).expect("minmax auto-fill grid info");
    assert_eq!(info_fr.columns.positions.len(), 8);
    assert!(info_fr.columns.collapsed_tracks.is_empty());
    assert!(info_fr.columns.positions.iter().all(|p| (p.end - p.start).abs() <= 1e-4));
    approx(st_fr.box_layout(root_fr).w, 0.0);
    approx(st_fr.box_layout(child).w, 0.0);
}

#[test]
fn grid_auto_track_setters_update_axes_independently_clamp_clear_and_match_from_style_ref() {
    let mut s = LayoutStyle::default();
    s.set_grid_auto_columns(&[]);
    assert!(s.grid_style().is_none());
    s.set_grid_auto_rows(&[]);
    assert!(s.grid_style().is_none());

    let cols1 = [GridTrack::fixed(40.0), GridTrack::fr(1.0)];
    let rows1 = [
        GridTrack::fixed(24.0),
        GridTrack::AUTO,
        GridTrack::fixed(36.0),
    ];
    let cols2 = [GridTrack::fixed(80.0)];

    s.set_grid_auto_columns(&cols1);
    let (cols_ptr, box_ptr) = {
        let g = s.grid_style().expect("grid style after auto cols");
        assert_eq!(g.auto_cols(), cols1.as_slice());
        assert!(g.auto_rows().is_empty());
        assert!(g.auto_tracks.is_some());
        (
            g.auto_cols().as_ptr(),
            g.auto_tracks.as_deref().map(core::ptr::from_ref),
        )
    };

    s.set_grid_auto_rows(&rows1);
    let rows_ptr = {
        let g = s.grid_style().expect("grid style after auto rows");
        assert_eq!(g.auto_cols(), cols1.as_slice());
        assert_eq!(g.auto_cols().as_ptr(), cols_ptr);
        assert_eq!(g.auto_tracks.as_deref().map(core::ptr::from_ref), box_ptr);
        assert_eq!(g.auto_rows(), rows1.as_slice());
        g.auto_rows().as_ptr()
    };

    s.set_grid_auto_columns(&cols2);
    {
        let g = s.grid_style().expect("grid style after updating auto cols");
        assert_eq!(g.auto_cols(), cols2.as_slice());
        assert_eq!(g.auto_rows(), rows1.as_slice());
        assert_eq!(g.auto_rows().as_ptr(), rows_ptr);
    }

    s.set_grid_auto_columns(&[]);
    {
        let g = s.grid_style().expect("grid style while auto rows remain");
        assert!(g.auto_cols().is_empty());
        assert_eq!(g.auto_rows(), rows1.as_slice());
        assert_eq!(g.auto_rows().as_ptr(), rows_ptr);
        assert!(g.auto_tracks.is_some());
    }

    s.set_grid_auto_rows(&[]);
    assert!(s.grid_style().is_none());
    assert_eq!(s.heap_bytes(), 0);

    // With explicit tracks present, clearing both auto axes drops `auto_tracks` to `None`.
    s.set_grid_column_tracks(&cols1);
    s.set_grid_auto_columns(&cols2);
    let cols2_ptr = s.grid_style().expect("grid style").auto_cols().as_ptr();
    s.set_grid_auto_rows(&rows1);
    s.set_grid_auto_rows(&[]);
    {
        let g = s.grid_style().expect("grid style after clearing auto rows");
        assert_eq!(g.auto_cols(), cols2.as_slice());
        assert_eq!(g.auto_cols().as_ptr(), cols2_ptr);
        assert!(g.auto_rows().is_empty());
        assert!(g.auto_tracks.is_some());
    }
    s.set_grid_auto_columns(&[]);
    {
        let g = s.grid_style().expect("grid style with explicit cols");
        assert!(g.auto_tracks.is_none());
        assert!(g.auto_cols().is_empty());
        assert!(g.auto_rows().is_empty());
        assert_eq!(
            g.cols,
            Some(TrackDef::Explicit(Box::<[GridTrack]>::from(
                cols1.as_slice()
            )))
        );
    }
    s.set_grid_row_tracks(&cols1);
    assert_eq!(
        s.grid_style().expect("grid style with explicit rows").rows,
        Some(TrackDef::Explicit(Box::<[GridTrack]>::from(
            cols1.as_slice()
        ))),
    );
    s.set_grid_column_tracks(&[]);
    s.set_grid_row_tracks(&[]);
    assert!(s.grid_style().is_none());

    // `MAX_GRID_TRACKS` clamping preserves the prefix on both auto axes.
    let over: Vec<GridTrack> = (0..MAX_GRID_TRACKS + 17)
        .map(|i| GridTrack::fixed(i as f32 + 1.0))
        .collect();
    s.set_grid_auto_columns(&over);
    assert_eq!(
        s.grid_style().expect("clamped cols").auto_cols(),
        &over[..MAX_GRID_TRACKS]
    );
    s.set_grid_auto_rows(&over);
    assert_eq!(
        s.grid_style().expect("clamped rows").auto_rows(),
        &over[..MAX_GRID_TRACKS]
    );

    // `from_style_ref` matches owned `from_style` across empty, single-axis, both, oversized, and
    // hidden styles.
    let cases = [
        (Display::Grid, Vec::new(), Vec::new()),
        (Display::Grid, cols1.to_vec(), Vec::new()),
        (Display::Grid, Vec::new(), rows1.to_vec()),
        (Display::Grid, cols2.to_vec(), rows1.to_vec()),
        (Display::Grid, over.clone(), over),
        (Display::None, cols1.to_vec(), Vec::new()),
    ];
    for (display, auto_cols, auto_rows) in cases {
        let mut raw = Style::DEFAULT;
        raw.display = display;
        raw.grid_auto_columns = auto_cols;
        raw.grid_auto_rows = auto_rows;
        let from_ref = LayoutStyle::from_style_ref(&raw);
        let from_owned = LayoutStyle::from_style(raw);
        assert_eq!(from_ref, from_owned);
        assert_eq!(
            from_ref
                .grid_style()
                .is_some_and(|g| g.auto_tracks.is_some()),
            from_owned
                .grid_style()
                .is_some_and(|g| g.auto_tracks.is_some()),
        );
    }
}
