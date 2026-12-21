//! Bit-for-bit parity and single-pass measurement tests for auto-height definite-width `fast_col`
//! and definite-main `.grow(g)` handling in `fast_col` and `fast_row`.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn add_node(
    st: &mut LayoutStore,
    key: u64,
    idx: u32,
    s: LayoutStyle,
    meas: Option<u64>,
    kids: &[SlotId],
) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, s, meas, false, m, false).0
}

fn fixed(dir: FlexDirection, w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(dir);
    s.set_size(Size::new(length(w), length(h)));
    s
}

fn maybe_fallback(mut s: LayoutStyle, fallback: bool) -> LayoutStyle {
    if fallback {
        s.set_order(1);
    }
    s
}

fn assert_size_bits_eq(a: Size<f32>, b: Size<f32>, label: &str) {
    assert_eq!(
        (a.width.to_bits(), a.height.to_bits()),
        (b.width.to_bits(), b.height.to_bits()),
        "{label}: {a:?} != {b:?}",
    );
}

fn assert_opt_f32_bits_eq(a: Option<f32>, b: Option<f32>, label: &str) {
    assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "{label}: {a:?} != {b:?}");
}

fn assert_tree_parity(
    fast: &LayoutStore,
    slow: &LayoutStore,
    fast_slots: &[SlotId],
    slow_slots: &[SlotId],
    label: &str,
) {
    assert_eq!(fast_slots.len(), slow_slots.len(), "{label}: slot len mismatch");
    for (i, (&fs, &ss)) in fast_slots.iter().zip(slow_slots.iter()).enumerate() {
        let fb = fast.box_layout(fs);
        let sb = slow.box_layout(ss);
        assert!(fb.bit_eq(&sb), "{label}[{i}]: box {fb:?} != {sb:?}");
        assert_size_bits_eq(fast.content_size(fs), slow.content_size(ss), &format!("{label}[{i}] content"));
        assert_opt_f32_bits_eq(fast.first_baseline(fs), slow.first_baseline(ss), &format!("{label}[{i}] baseline"));
    }
}

/// Deterministic wrapping-text measurement: height depends solely on `avail.width`.
fn wrap_text_measure(
    inp: LayoutInput,
    ctx: Option<usize>,
    st: &LayoutStyle,
    counts: &mut [usize],
    chars_for: impl Fn(usize) -> f32,
    baseline_for: impl Fn(usize) -> Option<f32>,
) -> LayoutOutput {
    if let Some(i) = ctx {
        if i < counts.len() {
            counts[i] += 1;
        }
    }
    let mut out = compute_leaf_layout(inp, st, |_, avail| {
        let Some(i) = ctx else { return Size::ZERO };
        let chars = chars_for(i);
        if chars == 0.0 {
            return Size::ZERO;
        }
        let w = match avail.width {
            AvailableSpace::Definite(w) => w.max(8.0),
            AvailableSpace::MinContent => 8.0,
            AvailableSpace::MaxContent => chars * 8.0,
        };
        let cols = (w / 8.0).floor().max(1.0);
        let lines = (chars / cols).ceil();
        Size::new((chars * 8.0).min(w), lines * 18.0)
    });
    if let Some(i) = ctx {
        out.baselines.first = baseline_for(i);
    }
    out
}

#[test]
fn auto_height_wrapped_leaves_single_measure_and_parity() {
    let build = |fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let l0 = add_node(&mut st, 2, 0, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        let l1 = add_node(&mut st, 3, 1, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        let mut fx = LayoutStyle::rune_base(FlexDirection::Row);
        fx.set_height(length(24.0));
        let sep = add_node(&mut st, 4, 2, maybe_fallback(fx, fallback), None, &[]);
        let l2 = add_node(&mut st, 5, 3, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(240.0));
        rs.set_gap(0.0, 8.0);
        let root = add_node(&mut st, 1, 9, rs, None, &[l0, l1, sep, l2]);
        st.finish_flatten();
        (st, root, vec![root, l0, l1, sep, l2])
    };
    let chars = |i: usize| match i { 0 => 45.0, 1 => 95.0, 3 => 15.0, _ => 0.0 };
    let base = |i: usize| if i == 0 { Some(14.0) } else { None };
    let avails = [
        Size::MAX_CONTENT,
        Size::new(AvailableSpace::Definite(400.0), AvailableSpace::Definite(600.0)),
    ];
    for avail in avails {
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let mut fc = [0usize; 4];
        let mut sc = [0usize; 4];
        fast.compute_layout(fr, avail, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, base));
        slow.compute_layout(sr, avail, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, base));
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("wrapped {avail:?}"));
        assert_eq!((fc[0], fc[1], fc[3]), (1, 1, 1), "each wrapped leaf must be measured once ({avail:?})");
        assert!(sc[0] >= 2 && sc[1] >= 2 && sc[3] >= 2, "fallback must run multi-pass: {sc:?}");

        // Warm cache after clearing only root must avoid re-measuring wrapped leaves.
        fc = [0; 4];
        fast.clear_slot_cache(fr);
        fast.compute_layout(fr, avail, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, base));
        assert_eq!((fc[0], fc[1], fc[3]), (0, 0, 0), "warm leaves must hit cache");
    }
}

#[test]
fn auto_height_nested_columns_rows_and_percent_grandchild_parity() {
    let build = |row_pct_child: bool, fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let n0 = add_node(&mut st, 10, 0, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
        let n1 = add_node(&mut st, 11, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
        let mut inner_col_s = LayoutStyle::rune_base(FlexDirection::Column);
        inner_col_s.set_padding_all(6.0);
        inner_col_s.set_gap(0.0, 4.0);
        let inner_col = add_node(&mut st, 2, 10, maybe_fallback(inner_col_s, fallback), None, &[n0, n1]);

        let icon = add_node(&mut st, 12, 12, fixed(FlexDirection::Row, 20.0, 20.0), None, &[]);
        let mut rtxt_s = LayoutStyle::rune_base(FlexDirection::Row);
        rtxt_s.set_size(Size::new(length(180.0), length(24.0)));
        let rtxt = add_node(&mut st, 13, 2, rtxt_s, Some(1), &[]);
        let mut row_kids = vec![icon, rtxt];
        let mut slots = vec![inner_col, n0, n1, icon, rtxt];
        if row_pct_child {
            let mut div_s = LayoutStyle::rune_base(FlexDirection::Row);
            div_s.set_width(length(2.0));
            div_s.set_height(percent(0.5));
            let div = add_node(&mut st, 14, 14, div_s, None, &[]);
            row_kids.push(div);
            slots.push(div);
        }
        let mut inner_row_s = LayoutStyle::rune_base(FlexDirection::Row);
        inner_row_s.set_gap(8.0, 0.0);
        inner_row_s.set_align_items(AlignItems::CENTER);
        let inner_row = add_node(&mut st, 3, 11, maybe_fallback(inner_row_s, fallback), None, &row_kids);
        slots.push(inner_row);

        let top_leaf = add_node(&mut st, 4, 3, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        slots.push(top_leaf);

        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(300.0));
        rs.set_gap(0.0, 10.0);
        let root = add_node(&mut st, 1, 20, rs, None, &[inner_col, inner_row, top_leaf]);
        slots.push(root);
        st.finish_flatten();
        (st, root, slots)
    };
    let chars = |i: usize| match i { 0 => 64.0, 1 => 110.0, 2 => 72.0, 3 => 40.0, _ => 0.0 };
    let base = |i: usize| if i == 0 { Some(13.0) } else { None };
    for row_pct in [false, true] {
        let (mut fast, fr, fslots) = build(row_pct, false);
        let (mut slow, sr, sslots) = build(row_pct, true);
        let mut fc = [0usize; 4];
        let mut sc = [0usize; 4];
        fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, base));
        slow.compute_layout(sr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, base));
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("nested row_pct={row_pct}"));
        // W32-1 isolates the percent-height row onto per-child 2-pass while keeping the enclosing
        // column (and its sibling `inner_col` / `top_leaf`) on single-pass `fast_col` with 0-ULP
        // parity checked by `assert_tree_parity` above.
        assert_eq!((fc[0], fc[1], fc[3]), (1, 1, 1), "outer column sibling leaves must measure once (row_pct={row_pct})");
    }
}

#[test]
fn auto_height_hidden_siblings_gap_and_box_written() {
    let build = |fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let hgc = add_node(&mut st, 21, 21, fixed(FlexDirection::Row, 30.0, 30.0), None, &[]);
        let mut hbranch_s = LayoutStyle::rune_base(FlexDirection::Column);
        hbranch_s.set_hidden(true);
        let hbranch = add_node(&mut st, 2, 2, hbranch_s, None, &[hgc]);

        let a = add_node(&mut st, 3, 0, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        let mut hmid_s = LayoutStyle::rune_base(FlexDirection::Row);
        hmid_s.set_hidden(true);
        let hmid = add_node(&mut st, 4, 4, hmid_s, None, &[]);
        let b = add_node(&mut st, 5, 1, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
        let mut htail_s = LayoutStyle::rune_base(FlexDirection::Row);
        htail_s.set_hidden(true);
        let htail = add_node(&mut st, 6, 6, htail_s, None, &[]);

        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(200.0));
        rs.set_gap(0.0, 12.0);
        let root = add_node(&mut st, 1, 10, rs, None, &[hbranch, a, hmid, b, htail]);
        st.finish_flatten();
        (st, root, hbranch, hgc, a, hmid, b, htail)
    };
    let chars = |i: usize| match i { 0 => 50.0, 1 => 75.0, _ => 0.0 };
    let (mut fast, fr, fhb, fhgc, fa, fhm, fb, fht) = build(false);
    let (mut slow, sr, shb, shgc, sa, shm, sb, sht) = build(true);
    let (mut fc, mut sc) = ([0usize; 2], [0usize; 2]);
    fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
    slow.compute_layout(sr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, |_| None));
    assert_eq!(fc, [1, 1]);
    assert_tree_parity(&fast, &slow, &[fr, fhb, fhgc, fa, fhm, fb, fht], &[sr, shb, shgc, sa, shm, sb, sht], "hidden");
    assert!(fast.box_layout(fhb).bit_eq(&BoxLayout::ZERO));
    assert!(fast.box_layout(fhgc).bit_eq(&BoxLayout::ZERO));
    assert!(!fast.has_cached_layout(fhgc));

    // Updating a visible sibling leaves already-cleared hidden subtrees box-clean.
    fast.clear_box_written();
    let mut b2 = LayoutStyle::rune_base(FlexDirection::Row);
    b2.set_padding_all(4.0);
    fast.set_style_and_mark_ancestors(fb, b2, [fr]);
    fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
    assert!(!fast.is_box_written(fhb));
    assert!(!fast.is_box_written(fhgc));
    assert!(!fast.is_box_written(fhm));
    assert!(!fast.is_box_written(fht));
    assert!(fast.is_box_written(fb));
}

#[test]
fn auto_height_padding_border_margin_clamp_and_scroll_parity() {
    let build = |min_h: Option<f32>, max_h: Option<f32>, scroll: bool, fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
        s0.set_margin_left(5.0);
        s0.set_margin_right(7.0);
        s0.set_margin_top(3.0);
        s0.set_margin_bottom(9.0);
        s0.set_pad_top(4.0);
        s0.set_pad_bottom(4.0);
        let c0 = add_node(&mut st, 2, 0, maybe_fallback(s0, fallback), Some(1), &[]);

        let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
        s1.set_margin_top(2.0);
        s1.set_margin_bottom(6.0);
        let c1 = add_node(&mut st, 3, 1, maybe_fallback(s1, fallback), Some(1), &[]);

        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(260.0));
        rs.set_pad_left(8.0);
        rs.set_pad_right(14.0);
        rs.set_pad_top(10.0);
        rs.set_pad_bottom(12.0);
        rs.set_border([2.0, 3.0, 4.0, 1.0]);
        rs.set_gap(0.0, 6.0);
        if let Some(v) = min_h {
            rs.set_min_height(length(v));
        }
        if let Some(v) = max_h {
            rs.set_max_height(length(v));
        }
        if scroll {
            rs.set_overflow(Overflow::Visible, Overflow::Scroll);
            rs.set_scrollbar_width(12.0);
        }
        let root = add_node(&mut st, 1, 10, rs, None, &[c0, c1]);
        st.finish_flatten();
        (st, root, [root, c0, c1])
    };
    let chars = |i: usize| if i == 0 { 80.0 } else { 55.0 };
    for (min_h, max_h) in [
        (None, None),
        (Some(300.0), None),
        (None, Some(60.0)),
        (None, Some(10.0)),
        (Some(80.0), Some(140.0)),
    ] {
        for scroll in [false, true] {
            for avail in [Size::MAX_CONTENT, Size::new(AvailableSpace::Definite(400.0), AvailableSpace::Definite(500.0))] {
                let (mut fast, fr, fslots) = build(min_h, max_h, scroll, false);
                let (mut slow, sr, sslots) = build(min_h, max_h, scroll, true);
                let (mut fc, mut sc) = ([0usize; 2], [0usize; 2]);
                fast.compute_layout(fr, avail, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
                slow.compute_layout(sr, avail, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, |_| None));
                assert_eq!(fc, [1, 1], "min={min_h:?} max={max_h:?} scroll={scroll} {avail:?}");
                assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("box min={min_h:?} max={max_h:?} scroll={scroll}"));
            }
        }
    }
}

#[test]
fn auto_height_align_items_justify_and_compute_size_parity() {
    let chars = |i: usize| if i == 0 { 42.0 } else { 28.0 };
    for align in [
        AlignItems::STRETCH,
        AlignItems::START,
        AlignItems::FLEX_START,
        AlignItems::CENTER,
        AlignItems::END,
        AlignItems::FLEX_END,
    ] {
        let build = |fallback: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
            s0.set_width(length(120.0));
            let c0 = add_node(&mut st, 2, 0, maybe_fallback(s0, fallback), Some(1), &[]);
            let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
            if align == AlignItems::STRETCH {
                s1.set_min_width(length(80.0));
                s1.set_max_width(length(160.0));
            } else {
                s1.set_width(percent(0.5));
            }
            let c1 = add_node(&mut st, 3, 1, maybe_fallback(s1, fallback), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(280.0));
            rs.set_align_items(align);
            rs.set_gap(0.0, 5.0);
            let root = add_node(&mut st, 1, 10, rs, None, &[c0, c1]);
            st.finish_flatten();
            (st, root, [root, c0, c1])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let (mut fc, mut sc) = ([0usize; 2], [0usize; 2]);
        fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
        slow.compute_layout(sr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, |_| None));
        assert_eq!(fc, [1, 1], "align={align:?}");
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("align={align:?}"));
    }

    for (justify, eligible) in [
        (JustifyContent::NORMAL, true),
        (JustifyContent::FLEX_START, true),
        (JustifyContent::START, true),
        (JustifyContent::CENTER, false),
        (JustifyContent::END, false),
        (JustifyContent::FLEX_END, false),
        (JustifyContent::SPACE_BETWEEN, false),
        (JustifyContent::SPACE_AROUND, false),
        (JustifyContent::SPACE_EVENLY, false),
    ] {
        let build = |fallback: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let c0 = add_node(&mut st, 2, 0, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
            let c1 = add_node(&mut st, 3, 1, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(200.0));
            rs.set_min_height(length(300.0));
            rs.set_justify_content(justify);
            rs.set_gap(0.0, 6.0);
            let root = add_node(&mut st, 1, 10, rs, None, &[c0, c1]);
            st.finish_flatten();
            (st, root, [root, c0, c1])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let (mut fc, mut sc) = ([0usize; 2], [0usize; 2]);
        fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
        slow.compute_layout(sr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, |_| None));
        if eligible {
            assert_eq!(fc, [1, 1], "justify={justify:?} must use single-pass");
        } else {
            assert!(fc[0] >= 2, "justify={justify:?} must fail closed, got {fc:?}");
        }
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("justify={justify:?}"));
    }

    // Exercise `ComputeSize(Vertical)` probe through a forced-fallback parent and `MinContent` / `whole_rows`.
    for (whole_rows, avail) in [
        (false, Size::MAX_CONTENT),
        (false, Size::new(AvailableSpace::Definite(200.0), AvailableSpace::MinContent)),
        (true, Size::MAX_CONTENT),
    ] {
        let build = |fallback: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let c0 = add_node(&mut st, 3, 0, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
            let mut inner_s = LayoutStyle::rune_base(FlexDirection::Column);
            inner_s.set_width(length(200.0));
            inner_s.set_justify_content(JustifyContent::CENTER);
            if whole_rows {
                inner_s.set_whole_rows();
            }
            inner_s.set_order(1);
            let inner = add_node(&mut st, 2, 1, inner_s, None, &[c0]);
            let mut outer_s = LayoutStyle::rune_base(FlexDirection::Column);
            outer_s.set_width(length(200.0));
            let outer = add_node(&mut st, 1, 2, outer_s, None, &[inner]);
            st.finish_flatten();
            (st, outer, [outer, inner, c0])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let meas = |inp: LayoutInput, ctx: Option<usize>, st: &LayoutStyle| {
            compute_leaf_layout(inp, st, |_, _| if ctx == Some(0) { Size::new(100.0, 15.6) } else { Size::ZERO })
        };
        fast.compute_layout(fr, avail, meas);
        slow.compute_layout(sr, avail, meas);
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("probe wr={whole_rows} {avail:?}"));
    }
}

#[test]
fn auto_height_fail_closed_leaves_state_clean() {
    let cases: &[(&str, fn(&mut LayoutStyle))] = &[
        ("absolute", |s| s.set_position_absolute()),
        ("flex_grow", |s| s.set_flex_grow(1.0)),
        ("min_height", |s| s.set_min_height(length(10.0))),
        ("max_height", |s| s.set_max_height(length(50.0))),
        ("neg_margin_top", |s| s.set_margin_top(-4.0)),
        ("aspect_ratio", |s| s.set_aspect_ratio(Some(2.0))),
        ("order", |s| s.set_order(1)),
        ("baseline", |s| s.set_align_self(Some(AlignSelf::BASELINE))),
    ];
    let chars = |i: usize| if i == 0 { 48.0 } else { 32.0 };
    for &(label, mutate) in cases {
        let build = |fallback: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let c0 = add_node(&mut st, 2, 0, maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fallback), Some(1), &[]);
            let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
            mutate(&mut s1);
            let c1 = add_node(&mut st, 3, 1, maybe_fallback(s1, fallback), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(200.0));
            let root = add_node(&mut st, 1, 10, rs, None, &[c0, c1]);
            st.finish_flatten();
            (st, root, [root, c0, c1])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let (mut fc, mut sc) = ([0usize; 2], [0usize; 2]);
        fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut fc, chars, |_| None));
        slow.compute_layout(sr, Size::MAX_CONTENT, |inp, ctx, st| wrap_text_measure(inp, ctx, st, &mut sc, chars, |_| None));
        assert!(fc[0] >= 2, "{label}: must fail closed before single-pass");
        assert_tree_parity(&fast, &slow, &fslots, &sslots, label);
    }
}

fn set_main(s: &mut LayoutStyle, is_row: bool, d: Dimension) {
    if is_row { s.set_width(d); } else { s.set_height(d); }
}

fn set_min_main(s: &mut LayoutStyle, is_row: bool, d: LengthPercentageAuto) {
    if is_row { s.set_min_width(d); } else { s.set_min_height(d); }
}

fn set_max_main(s: &mut LayoutStyle, is_row: bool, d: LengthPercentageAuto) {
    if is_row { s.set_max_width(d); } else { s.set_max_height(d); }
}

fn check_grow(
    dir: FlexDirection,
    label: &str,
    main_len: f32,
    justify: JustifyContent,
    make_kids: impl Fn(&mut LayoutStore, bool) -> Vec<SlotId>,
) -> (usize, usize) {
    let is_row = dir == FlexDirection::Row;
    let build = |fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut kids = make_kids(&mut st, fallback);
        let mut hid = LayoutStyle::rune_base(FlexDirection::Row);
        hid.set_grow(9.0);
        hid.set_hidden(true);
        let hslot = add_node(&mut st, 99, 99, hid, None, &[]);
        kids.push(hslot);
        let mut rs = if is_row { fixed(dir, main_len, 120.0) } else { fixed(dir, 120.0, main_len) };
        rs.set_padding_all(6.0);
        rs.set_border([2.0, 2.0, 2.0, 2.0]);
        rs.set_gap(4.0, 4.0);
        rs.set_justify_content(justify);
        let root = add_node(&mut st, 1, 0, rs, None, &kids);
        st.finish_flatten();
        let mut all = vec![root];
        all.extend(kids);
        (st, root, all)
    };
    let (mut fast, fr, fslots) = build(false);
    let (mut slow, sr, sslots) = build(true);
    let (mut fast_cs, mut slow_cs) = (0usize, 0usize);
    let run = |st: &mut LayoutStore, root: SlotId, cs_cnt: &mut usize| {
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if inp.run_mode == RunMode::ComputeSize {
                *cs_cnt += 1;
            }
            compute_leaf_layout(inp, s, |_, _| if ctx == Some(50) { Size::new(50.0, 50.0) } else { Size::ZERO })
        });
    };
    run(&mut fast, fr, &mut fast_cs);
    run(&mut slow, sr, &mut slow_cs);
    assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("{dir:?} {label}"));
    (fast_cs, slow_cs)
}

#[test]
fn definite_main_grow_col_and_row_parity() {
    for dir in [FlexDirection::Column, FlexDirection::Row] {
        let is_row = dir == FlexDirection::Row;

        // Single grow(1.0) with min_main(0.0) alongside a fixed sibling and measured leaf.
        check_grow(dir, "grow_1_measured", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            set_main(&mut a, is_row, length(60.0));
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_grow(1.0);
            set_min_main(&mut b, is_row, length(0.0));
            b.set_padding_all(5.0);
            vec![
                add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                add_node(st, 3, 50, maybe_fallback(b, fb), Some(1), &[]),
            ]
        });

        // Non-leaf container with grow(1.0) + min_main(0.0) exercises PushChild resume.
        check_grow(dir, "grow_non_leaf", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let inner = add_node(st, 10, 10, fixed(FlexDirection::Row, 20.0, 20.0), None, &[]);
            let mut b = LayoutStyle::rune_base(FlexDirection::Column);
            b.set_grow(1.0);
            set_min_main(&mut b, is_row, length(0.0));
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            set_main(&mut a, is_row, length(50.0));
            vec![
                add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[inner]),
            ]
        });

        // grow(1.0) + grow(2.0) + margins.
        check_grow(dir, "grow_1_2", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_grow(1.0);
            set_min_main(&mut a, is_row, length(0.0));
            a.set_margin_x(3.0);
            a.set_margin_y(5.0);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_grow(2.0);
            set_min_main(&mut b, is_row, length(0.0));
            vec![
                add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
            ]
        });

        // 3 equal grow(1.0) items in 100px (tests f32 rounding remainder in free_main).
        check_grow(dir, "grow_3_round", 100.0, JustifyContent::CENTER, |st, fb| {
            (0..3u64)
                .map(|i| {
                    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
                    s.set_grow(1.0);
                    set_min_main(&mut s, is_row, length(0.0));
                    add_node(st, 2 + i, 1 + i as u32, maybe_fallback(s, fb), None, &[])
                })
                .collect()
        });

        // total_grow < 1.0 under multiple justify modes.
        for j in [JustifyContent::FLEX_START, JustifyContent::CENTER, JustifyContent::SPACE_BETWEEN] {
            check_grow(dir, &format!("grow_0_5_{j:?}"), 300.0, j, |st, fb| {
                let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                set_main(&mut a, is_row, length(40.0));
                let mut b = LayoutStyle::rune_base(FlexDirection::Row);
                b.set_grow(0.5);
                set_min_main(&mut b, is_row, length(0.0));
                vec![
                    add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                    add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
                ]
            });
        }

        // `set_grow(1.0)` without `min_main(0.0)` fails closed so `enter_flex` probes min-content.
        let (fcs, scs) = check_grow(dir, "grow_auto_min_bails", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_grow(1.0);
            vec![add_node(st, 2, 1, maybe_fallback(s, fb), None, &[])]
        });
        assert!(fcs >= 1 && scs >= 1, "{dir:?} auto-min grow must fail closed ({fcs}, {scs})");

        // Explicit `flex_basis: 0%` + `min_main(0.0)` matches bit-for-bit with zero `ComputeSize` probes.
        let (fcs, _) = check_grow(dir, "grow_pct_zero_basis", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_flex_grow(1.0);
            s.set_flex_basis(percent(0.0));
            set_min_main(&mut s, is_row, length(0.0));
            vec![add_node(st, 2, 1, maybe_fallback(s, fb), None, &[])]
        });
        assert_eq!(fcs, 0, "{dir:?} explicit 0% basis grow should not issue ComputeSize probes");

        // Scroll container grow(1.0) (auto min = 0) and empty flex_grow(1.0) (auto basis).
        check_grow(dir, "grow_scroll_and_auto_basis", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_grow(1.0);
            a.set_overflow(Overflow::Scroll, Overflow::Scroll);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_flex_grow(1.0);
            vec![
                add_node(st, 2, 50, maybe_fallback(a, fb), Some(1), &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
            ]
        });

        // Measured flex_grow(1.0) (auto basis), negative free space, exact fit, clamps, non-finite grow.
        check_grow(dir, "flex_grow_measured_auto_basis", 300.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_flex_grow(1.0);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_flex_grow(1.0);
            vec![
                add_node(st, 2, 50, maybe_fallback(a, fb), Some(1), &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
            ]
        });
        check_grow(dir, "negative_free_space", 100.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            set_main(&mut a, is_row, length(200.0));
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_grow(1.0);
            set_min_main(&mut b, is_row, length(0.0));
            vec![
                add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
            ]
        });
        check_grow(dir, "exact_fit", 100.0, JustifyContent::FLEX_START, |st, fb| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            // 100 - 16 (pad+border) - 4 (gap) = 80
            set_main(&mut a, is_row, length(80.0));
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_grow(1.0);
            set_min_main(&mut b, is_row, length(0.0));
            vec![
                add_node(st, 2, 1, maybe_fallback(a, fb), None, &[]),
                add_node(st, 3, 2, maybe_fallback(b, fb), None, &[]),
            ]
        });
        for (lbl, g, mn, mx) in [
            ("clamp_max", 1.0, None, Some(40.0)),
            ("clamp_min", 1.0, Some(80.0), None),
            ("nan_grow", f32::NAN, Some(0.0), None),
            ("inf_grow", f32::INFINITY, Some(0.0), None),
            ("neg_grow", -1.0, Some(0.0), None),
        ] {
            check_grow(dir, lbl, 300.0, JustifyContent::FLEX_START, |st, fb| {
                let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                a.set_flex_grow(g);
                if let Some(v) = mn { set_min_main(&mut a, is_row, length(v)); }
                if let Some(v) = mx { set_max_main(&mut a, is_row, length(v)); }
                vec![add_node(st, 2, 1, maybe_fallback(a, fb), None, &[])]
            });
        }
    }
}

#[test]
fn grow_stretched_auto_cross_max_clamp_does_not_panic() {
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let is_row = dir == FlexDirection::Row;
        for with_min_zero in [false, true] {
            let build = |fallback: bool| {
                let mut st = LayoutStore::new();
                st.begin_commit();
                let mut cs = LayoutStyle::rune_base(FlexDirection::Row);
                cs.set_grow(1.0);
                cs.set_padding_all(5.0);
                if with_min_zero {
                    set_min_main(&mut cs, is_row, length(0.0));
                }
                let child = add_node(&mut st, 2, 1, maybe_fallback(cs, fallback), None, &[]);
                let mut rs = LayoutStyle::rune_base(dir);
                set_main(&mut rs, is_row, length(100.0));
                if is_row {
                    rs.set_max_height(length(5.0));
                } else {
                    rs.set_max_width(length(5.0));
                }
                let root = add_node(&mut st, 1, 0, rs, None, &[child]);
                st.finish_flatten();
                (st, root, [root, child])
            };
            let (mut fast, fr, fslots) = build(false);
            let (mut slow, sr, sslots) = build(true);
            let zero = |inp: LayoutInput, _: Option<usize>, s: &LayoutStyle| {
                compute_leaf_layout(inp, s, |_, _| Size::ZERO)
            };
            fast.compute_layout(fr, Size::MAX_CONTENT, zero);
            slow.compute_layout(sr, Size::MAX_CONTENT, zero);
            assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("max_clamp {dir:?} min0={with_min_zero}"));
        }
    }
}

#[test]
fn auto_height_measured_picture_with_horizontal_padding_parity() {
    for (pad_x, scroll_y, expect_single) in [(10.0f32, false, false), (0.0, false, true), (0.0, true, false)] {
        let build = |fallback: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut ps = LayoutStyle::rune_base(FlexDirection::Row);
            ps.set_width(percent(1.0));
            ps.set_max_width(length(200.0));
            ps.set_pad_left(pad_x);
            ps.set_pad_right(pad_x);
            if scroll_y {
                ps.set_overflow(Overflow::Visible, Overflow::Scroll);
                ps.set_scrollbar_width(10.0);
            }
            let pic = add_node(&mut st, 2, 1, maybe_fallback(ps, fallback), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(300.0));
            let root = add_node(&mut st, 1, 0, rs, None, &[pic]);
            st.finish_flatten();
            (st, root, [root, pic])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        let (mut fc, mut sc) = (0usize, 0usize);
        let run = |st: &mut LayoutStore, root: SlotId, cnt: &mut usize| {
            st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
                if ctx == Some(1) {
                    *cnt += 1;
                }
                compute_leaf_layout(inp, s, |known, avail| {
                    if ctx != Some(1) {
                        return Size::ZERO;
                    }
                    let room = match avail.width {
                        AvailableSpace::Definite(w) => Some(w.max(0.0)),
                        _ => None,
                    };
                    let w = known.width.or(room).unwrap_or(0.0);
                    Size::new(w, known.height.unwrap_or(w / 2.0))
                })
            });
        };
        run(&mut fast, fr, &mut fc);
        run(&mut slow, sr, &mut sc);
        assert_eq!(fast.box_layout(fslots[1]).h.to_bits(), 100.0f32.to_bits(), "pad_x={pad_x} scroll_y={scroll_y}");
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("pic pad_x={pad_x} scroll_y={scroll_y}"));
        if expect_single {
            assert_eq!(fc, 1, "zero-horizontal-inset picture may use single pass");
        } else {
            assert!(fc >= 2, "padded/guttered picture must fail closed, got {fc}");
        }
    }
}

#[test]
fn auto_height_nested_row_start_column_grow_child_parity() {
    let build = |fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut item_s = LayoutStyle::rune_base(FlexDirection::Row);
        item_s.set_height(length(80.0));
        item_s.set_grow(1.0);
        item_s.set_min_height(length(0.0));
        let item = add_node(&mut st, 4, 3, item_s, None, &[]);
        let mut col_s = LayoutStyle::rune_base(FlexDirection::Column);
        col_s.set_width(length(50.0));
        let col = add_node(&mut st, 3, 2, col_s, None, &[item]);
        let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
        row_s.set_align_items(AlignItems::START);
        let row = add_node(&mut st, 2, 1, maybe_fallback(row_s, fallback), None, &[col]);
        let mut outer_s = LayoutStyle::rune_base(FlexDirection::Column);
        outer_s.set_width(length(300.0));
        let outer = add_node(&mut st, 1, 0, outer_s, None, &[row]);
        st.finish_flatten();
        (st, outer, [outer, row, col, item])
    };
    let (mut fast, fr, fslots) = build(false);
    let (mut slow, sr, sslots) = build(true);
    let zero = |inp: LayoutInput, _: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    fast.compute_layout(fr, Size::MAX_CONTENT, zero);
    slow.compute_layout(sr, Size::MAX_CONTENT, zero);
    assert_eq!(fast.box_layout(fslots[2]).h.to_bits(), 0.0f32.to_bits());
    assert_tree_parity(&fast, &slow, &fslots, &sslots, "row_start_col_grow");
}

#[test]
fn grow_contextless_leaf_with_nonzero_measure_parity() {
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let is_row = dir == FlexDirection::Row;
        for kind in ["auto_basis", "auto_min_overflow", "auto_cross"] {
            let build = |fallback: bool| {
                let mut st = LayoutStore::new();
                st.begin_commit();
                let (rs, kids) = match kind {
                    "auto_basis" => {
                        let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                        a.set_flex_grow(1.0);
                        let mut b = LayoutStyle::rune_base(FlexDirection::Row);
                        b.set_grow(1.0);
                        set_min_main(&mut b, is_row, length(0.0));
                        let rs = if is_row { fixed(dir, 300.0, 120.0) } else { fixed(dir, 120.0, 300.0) };
                        (rs, vec![
                            add_node(&mut st, 2, 1, maybe_fallback(a, fallback), None, &[]),
                            add_node(&mut st, 3, 2, maybe_fallback(b, fallback), None, &[]),
                        ])
                    }
                    "auto_min_overflow" => {
                        let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                        set_main(&mut a, is_row, length(260.0));
                        let mut b = LayoutStyle::rune_base(FlexDirection::Row);
                        b.set_grow(1.0);
                        let rs = if is_row { fixed(dir, 300.0, 120.0) } else { fixed(dir, 120.0, 300.0) };
                        (rs, vec![
                            add_node(&mut st, 2, 1, maybe_fallback(a, fallback), None, &[]),
                            add_node(&mut st, 3, 2, maybe_fallback(b, fallback), None, &[]),
                        ])
                    }
                    _ => {
                        let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                        a.set_grow(1.0);
                        set_min_main(&mut a, is_row, length(0.0));
                        let mut rs = LayoutStyle::rune_base(dir);
                        set_main(&mut rs, is_row, length(100.0));
                        (rs, vec![add_node(&mut st, 2, 1, maybe_fallback(a, fallback), None, &[])])
                    }
                };
                let root = add_node(&mut st, 1, 0, rs, None, &kids);
                st.finish_flatten();
                let mut all = vec![root];
                all.extend(kids);
                (st, root, all)
            };
            let (mut fast, fr, fslots) = build(false);
            let (mut slow, sr, sslots) = build(true);
            let nonzero = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
                compute_leaf_layout(inp, s, |_, _| Size::new(60.0, 60.0))
            };
            fast.compute_layout(fr, Size::MAX_CONTENT, nonzero);
            slow.compute_layout(sr, Size::MAX_CONTENT, nonzero);
            assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("ctxless {dir:?} {kind}"));
        }
    }
}

#[test]
fn grow_auto_cross_contextless_sibling_and_fractional_rounding_parity() {
    let nonzero = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::new(60.0, 60.0))
    };
    let zero = |inp: LayoutInput, _ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let is_row = dir == FlexDirection::Row;
        // 100px auto-cross container with 10px-cross grow child + fixed-main auto-cross contextless sibling (60px).
        let build = |fb: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut g = LayoutStyle::rune_base(FlexDirection::Row);
            g.set_grow(1.0);
            set_min_main(&mut g, is_row, length(0.0));
            if is_row { g.set_height(length(10.0)); } else { g.set_width(length(10.0)); }
            let mut sib = LayoutStyle::rune_base(FlexDirection::Row);
            set_main(&mut sib, is_row, length(20.0));
            let cg = add_node(&mut st, 2, 1, maybe_fallback(g, fb), None, &[]);
            let cs = add_node(&mut st, 3, 2, maybe_fallback(sib, fb), None, &[]);
            let mut rs = LayoutStyle::rune_base(dir);
            set_main(&mut rs, is_row, length(100.0));
            let r = add_node(&mut st, 1, 0, rs, None, &[cg, cs]);
            st.finish_flatten();
            (st, r, [r, cg, cs])
        };
        let (mut fast, fr, fslots) = build(false);
        let (mut slow, sr, sslots) = build(true);
        fast.compute_layout(fr, Size::MAX_CONTENT, nonzero);
        slow.compute_layout(sr, Size::MAX_CONTENT, nonzero);
        let rc = if is_row { fast.box_layout(fr).h } else { fast.box_layout(fr).w };
        assert_eq!(rc.to_bits(), 60.0f32.to_bits(), "{dir:?} contextless sibling height/width");
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("ctxless_sib {dir:?}"));

        // Fractional main size (100.1) + start padding (30.2) matches `(w - inset) + inset` bit-for-bit.
        let build_frac = |fb: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut g = LayoutStyle::rune_base(FlexDirection::Row);
            g.set_grow(1.0);
            set_min_main(&mut g, is_row, length(0.0));
            let cg = add_node(&mut st, 2, 1, maybe_fallback(g, fb), None, &[]);
            let mut rs = if is_row { fixed(dir, 100.1, 40.0) } else { fixed(dir, 40.0, 100.1) };
            if is_row { rs.set_pad_left(30.2); } else { rs.set_pad_top(30.2); }
            let r = add_node(&mut st, 1, 0, rs, None, &[cg]);
            st.finish_flatten();
            (st, r, [r, cg])
        };
        let (mut fast, fr, fslots) = build_frac(false);
        let (mut slow, sr, sslots) = build_frac(true);
        fast.compute_layout(fr, Size::MAX_CONTENT, zero);
        slow.compute_layout(sr, Size::MAX_CONTENT, zero);
        let rm = if is_row { fast.box_layout(fr).w } else { fast.box_layout(fr).h };
        assert_eq!(rm.to_bits(), 0x42c8_3332u32, "{dir:?} fractional main reconstruction");
        assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("frac_main {dir:?}"));
    }
}

#[test]
fn auto_height_row_height_sensitive_leaf_parity() {
    let build = |fb: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let tall = add_node(&mut st, 3, 2, fixed(FlexDirection::Row, 20.0, 80.0), None, &[]);
        let mut sens_s = LayoutStyle::rune_base(FlexDirection::Row);
        sens_s.set_width(length(40.0));
        let sens = add_node(&mut st, 4, 3, sens_s, Some(1), &[]);
        let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
        row_s.set_align_items(AlignItems::START);
        let row = add_node(&mut st, 2, 1, maybe_fallback(row_s, fb), None, &[tall, sens]);
        let mut outer_s = LayoutStyle::rune_base(FlexDirection::Column);
        outer_s.set_width(length(200.0));
        let outer = add_node(&mut st, 1, 0, outer_s, None, &[row]);
        st.finish_flatten();
        (st, outer, [outer, row, tall, sens])
    };
    let meas = |inp: LayoutInput, ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, avail| {
            if ctx != Some(3) { return Size::ZERO; }
            let h = match avail.height {
                AvailableSpace::Definite(h) => h,
                _ => 20.0,
            };
            Size::new(40.0, h)
        })
    };
    let (mut fast, fr, fslots) = build(false);
    let (mut slow, sr, sslots) = build(true);
    fast.compute_layout(fr, Size::MAX_CONTENT, meas);
    slow.compute_layout(sr, Size::MAX_CONTENT, meas);
    assert_eq!(fast.box_layout(fslots[3]).h.to_bits(), 80.0f32.to_bits());
    assert_tree_parity(&fast, &slow, &fslots, &sslots, "row_height_sens_leaf");
}
