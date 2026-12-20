//! Bit-exact parity and nesting/unwind tests for W25 layout fast paths:
//! - plain inline-only `ContentSize` leaf fast path in `compute_leaf_layout`
//! - `fast_col` single-child inline path, nested `FastChild` scratch reuse, unwind recovery, and
//!   definite-height `PerformLayout` fail-closed guards
//! - `fast_row` auto-cross (`inner_h == None`) and non-overflowing `flex_shrink >= 0.0` rows plus
//!   overflowing 2-child early-reject (e.g. list-item marker + `w_full().shrink()`)

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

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

/// Applies `order: 1` uniformly to every sibling on the reference tree to force generic
/// `enter_flex` without changing relative DOM order.
fn force_generic(mut s: LayoutStyle, slow: bool) -> LayoutStyle {
    if slow {
        s.set_order(1);
    }
    s
}

fn assert_opt_bits(a: Option<f32>, b: Option<f32>, label: &str) {
    assert_eq!(
        a.map(f32::to_bits),
        b.map(f32::to_bits),
        "{label}: {a:?} != {b:?}"
    );
}

fn assert_avail_bits(a: AvailableSpace, b: AvailableSpace, label: &str) {
    let key = |v: AvailableSpace| match v {
        AvailableSpace::Definite(x) => (0u8, x.to_bits()),
        AvailableSpace::MinContent => (1, 0),
        AvailableSpace::MaxContent => (2, 0),
    };
    assert_eq!(key(a), key(b), "{label}: {a:?} != {b:?}");
}

fn assert_leaf_output_bits(a: &LayoutOutput, b: &LayoutOutput, label: &str) {
    assert_eq!(
        a.size.width.to_bits(),
        b.size.width.to_bits(),
        "{label} size.w"
    );
    assert_eq!(
        a.size.height.to_bits(),
        b.size.height.to_bits(),
        "{label} size.h"
    );
    let ra = a.scrollable_overflow_rect;
    let rb = b.scrollable_overflow_rect;
    assert_eq!(
        [
            ra.left.to_bits(),
            ra.right.to_bits(),
            ra.top.to_bits(),
            ra.bottom.to_bits()
        ],
        [
            rb.left.to_bits(),
            rb.right.to_bits(),
            rb.top.to_bits(),
            rb.bottom.to_bits()
        ],
        "{label} overflow_rect",
    );
    assert_opt_bits(a.baselines.first, b.baselines.first, label);
    assert_opt_bits(a.baselines.last, b.baselines.last, label);
    assert_eq!(
        a.top_margin.positive.to_bits(),
        b.top_margin.positive.to_bits(),
        "{label} top_margin.pos",
    );
    assert_eq!(
        a.top_margin.negative.to_bits(),
        b.top_margin.negative.to_bits(),
        "{label} top_margin.neg",
    );
    assert_eq!(
        a.bottom_margin.positive.to_bits(),
        b.bottom_margin.positive.to_bits(),
        "{label} bottom_margin.pos",
    );
    assert_eq!(
        a.bottom_margin.negative.to_bits(),
        b.bottom_margin.negative.to_bits(),
        "{label} bottom_margin.neg",
    );
    assert_eq!(
        a.margins_can_collapse_through, b.margins_can_collapse_through,
        "{label} collapse_through",
    );
}

fn assert_tree_parity(
    fast: &LayoutStore,
    slow: &LayoutStore,
    fslots: &[SlotId],
    sslots: &[SlotId],
    label: &str,
) {
    assert_eq!(fslots.len(), sslots.len(), "{label}: slot len mismatch");
    for (i, (&fs, &ss)) in fslots.iter().zip(sslots.iter()).enumerate() {
        let fb = fast.box_layout(fs);
        let sb = slow.box_layout(ss);
        assert!(fb.bit_eq(&sb), "{label}[{i}]: box {fb:?} != {sb:?}");
        let fc = fast.content_size(fs);
        let sc = slow.content_size(ss);
        assert_eq!(
            (fc.width.to_bits(), fc.height.to_bits()),
            (sc.width.to_bits(), sc.height.to_bits()),
            "{label}[{i}] content",
        );
        assert_opt_bits(
            fast.first_baseline(fs),
            slow.first_baseline(ss),
            &format!("{label}[{i}] baseline"),
        );
    }
}

fn wrap_measure(inp: LayoutInput, ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    let mut out = compute_leaf_layout(inp, st, |_, avail| {
        let Some(i) = ctx else { return Size::ZERO };
        let chars = ((i % 7) as f32 + 1.0) * 14.0;
        let w = match avail.width {
            AvailableSpace::Definite(w) => w.max(8.0),
            AvailableSpace::MinContent => 8.0,
            AvailableSpace::MaxContent => chars * 8.0,
        };
        let cols = (w / 8.0).floor().max(1.0);
        let lines = (chars / cols).ceil();
        Size::new((chars * 8.0).min(w), lines * 16.0)
    });
    if let Some(i) = ctx {
        out.baselines.first = Some(10.0 + (i % 3) as f32);
    }
    out
}

fn check_parity(
    label: &str,
    avail: Size<AvailableSpace>,
    build: impl Fn(&mut LayoutStore, bool) -> (SlotId, Vec<SlotId>),
) {
    let run = |slow: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let (root, slots) = build(&mut st, slow);
        st.finish_flatten();
        st.compute_layout(root, avail, wrap_measure);
        (st, slots)
    };
    let (fast, fs) = run(false);
    let (slow, ss) = run(true);
    assert_tree_parity(&fast, &slow, &fs, &ss, label);
}

#[test]
fn plain_leaf_fast_path_matches_inner_bit_for_bit() {
    let mut variants: Vec<(&str, LayoutStyle)> = vec![
        ("plain", LayoutStyle::rune_base(FlexDirection::Row)),
        ("neg_zero_pad", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_pad_left(-0.0);
            s.set_pad_right(-0.0);
            s
        }),
        ("clip", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_overflow(Overflow::Clip, Overflow::Visible);
            s
        }),
        ("scroll", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_overflow(Overflow::Visible, Overflow::Scroll);
            s
        }),
        ("hidden", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_overflow(Overflow::Hidden, Overflow::Hidden);
            s
        }),
        ("padded", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_padding_all(6.0);
            s
        }),
        ("minmax_inline", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_min_width(length(20.0));
            s.set_max_width(length(80.0));
            s.set_min_height(length(10.0));
            s.set_max_height(length(50.0));
            s
        }),
        ("aspect_ratio", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_aspect_ratio(Some(2.0));
            s
        }),
        ("content_box", {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_box_sizing(BoxSizing::ContentBox);
            s.set_padding_all(4.0);
            s.set_border([1.0, 2.0, 3.0, 4.0]);
            s
        }),
    ];
    assert!(variants[0].1.is_inline_only());
    let widths = [
        None,
        Some(-0.0),
        Some(-12.0),
        Some(120.5),
        Some(f32::NAN),
        Some(f32::INFINITY),
    ];
    let heights = [None, Some(-0.0), Some(-4.0), Some(32.0), Some(f32::NAN)];
    let avail_hs = [
        AvailableSpace::MaxContent,
        AvailableSpace::MinContent,
        AvailableSpace::Definite(-0.0),
        AvailableSpace::Definite(-8.0),
        AvailableSpace::Definite(64.0),
        AvailableSpace::Definite(f32::NAN),
    ];
    let collapsibles = [
        Line::FALSE,
        Line {
            start: true,
            end: false,
        },
        Line {
            start: true,
            end: true,
        },
    ];
    let raw_results = [
        Size::new(0.0, 0.0),
        Size::new(150.0, 44.0),
        Size::new(-3.0, f32::INFINITY),
    ];
    for (name, style) in variants.drain(..) {
        let mut slow_style = style.clone();
        slow_style.set_order(1);
        assert!(!slow_style.is_inline_only());
        for sizing_mode in [SizingMode::ContentSize, SizingMode::InherentSize] {
            for run_mode in [
                RunMode::ComputeSize,
                RunMode::PerformLayout,
                RunMode::PerformHiddenLayout,
            ] {
                for axis in [
                    RequestedAxis::Horizontal,
                    RequestedAxis::Vertical,
                    RequestedAxis::Both,
                ] {
                    for &kw in &widths {
                        for &kh in &heights {
                            for &ah in &avail_hs {
                                for &vc in &collapsibles {
                                    let inp = LayoutInput {
                                        run_mode,
                                        sizing_mode,
                                        axis,
                                        known_dimensions: Size {
                                            width: kw,
                                            height: kh,
                                        },
                                        known_dimensions_are_definite: Size {
                                            width: true,
                                            height: true,
                                        },
                                        parent_size: Size {
                                            width: Some(300.0),
                                            height: Some(200.0),
                                        },
                                        available_space: Size {
                                            width: AvailableSpace::Definite(250.0),
                                            height: ah,
                                        },
                                        vertical_margins_are_collapsible: vc,
                                    };
                                    for &ret in &raw_results {
                                        let mut f_seen = None;
                                        let mut s_seen = None;
                                        let mut f_out = compute_leaf_layout(inp, &style, |k, a| {
                                            f_seen = Some((k, a));
                                            ret
                                        });
                                        let mut s_out =
                                            compute_leaf_layout(inp, &slow_style, |k, a| {
                                                s_seen = Some((k, a));
                                                ret
                                            });
                                        assert_eq!(
                                            f_seen.is_some(),
                                            s_seen.is_some(),
                                            "{name} {sizing_mode:?} {run_mode:?} {axis:?} kw={kw:?} kh={kh:?} ah={ah:?} vc={vc:?} ret={ret:?}",
                                        );
                                        if let (Some((fk, fa)), Some((sk, sa))) = (f_seen, s_seen) {
                                            assert_opt_bits(fk.width, sk.width, name);
                                            assert_opt_bits(fk.height, sk.height, name);
                                            assert_avail_bits(fa.width, sa.width, name);
                                            assert_avail_bits(fa.height, sa.height, name);
                                        }
                                        assert_leaf_output_bits(&f_out, &s_out, name);
                                        f_out.baselines.first = Some(9.5);
                                        s_out.baselines.first = Some(9.5);
                                        assert_leaf_output_bits(&f_out, &s_out, name);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn fast_col_counts_and_three_level_nested_scratch_reuse_parity() {
    for count in [0usize, 1, 2, 10] {
        for definite_h in [false, true] {
            for fixed_kids in [false, true] {
                let label = format!("col_n={count}_defh={definite_h}_fixed={fixed_kids}");
                check_parity(&label, Size::MAX_CONTENT, |st, slow| {
                    let mut kids = Vec::with_capacity(count);
                    for i in 0..count {
                        let mut ks = if fixed_kids {
                            fixed(FlexDirection::Row, 120.0, 14.0 + (i as f32) * 3.0)
                        } else {
                            LayoutStyle::rune_base(FlexDirection::Row)
                        };
                        ks.set_margin_top(2.0);
                        ks.set_margin_bottom(1.0);
                        kids.push(add_node(
                            st,
                            100 + i as u64,
                            (i + 1) as u32,
                            force_generic(ks, slow),
                            Some(1),
                            &[],
                        ));
                    }
                    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
                    rs.set_width(length(200.0));
                    if definite_h {
                        rs.set_height(length(180.0));
                    }
                    rs.set_padding_all(6.0);
                    rs.set_gap(0.0, 4.0);
                    let root = add_node(st, 1, 0, rs, None, &kids);
                    let mut all = vec![root];
                    all.extend(kids);
                    (root, all)
                });
            }
        }
    }

    // 3-level nested auto-height and single-child columns sharing SolverScratch::fast_children.
    check_parity("col_nested_3_levels", Size::MAX_CONTENT, |st, slow| {
        let mut all = Vec::new();
        let mut next_key = 10u64;
        let mut top_kids = Vec::new();
        for g in 0..3u32 {
            let mut mid_kids = Vec::new();
            for m in 0..3u32 {
                let mut leaf_kids = Vec::new();
                let leaf_n = if m == 0 { 1 } else { 3 };
                for l in 0..leaf_n {
                    let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
                    ls.set_margin_bottom(2.0);
                    let id = add_node(
                        st,
                        next_key,
                        g * 20 + m * 5 + l + 1,
                        force_generic(ls, slow),
                        Some(1),
                        &[],
                    );
                    next_key += 1;
                    leaf_kids.push(id);
                    all.push(id);
                }
                let mut ms = LayoutStyle::rune_base(FlexDirection::Column);
                ms.set_padding_all(3.0);
                ms.set_gap(0.0, 2.0);
                let mid = add_node(st, next_key, 0, force_generic(ms, slow), None, &leaf_kids);
                next_key += 1;
                mid_kids.push(mid);
                all.push(mid);
            }
            // Add a hidden sibling to exercise active_cursor != dom_cursor indexing.
            let mut hs = fixed(FlexDirection::Row, 50.0, 50.0);
            hs.set_display(Display::None);
            let hid = add_node(st, next_key, 0, hs, None, &[]);
            next_key += 1;
            mid_kids.insert(1, hid);
            all.push(hid);

            let mut gs = LayoutStyle::rune_base(FlexDirection::Column);
            gs.set_gap(0.0, 5.0);
            let grp = add_node(st, next_key, 0, force_generic(gs, slow), None, &mid_kids);
            next_key += 1;
            top_kids.push(grp);
            all.push(grp);
        }
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(240.0));
        rs.set_padding_all(8.0);
        rs.set_gap(0.0, 6.0);
        let root = add_node(st, 1, 0, rs, None, &top_kids);
        all.insert(0, root);
        (root, all)
    });
}

#[test]
fn fast_col_definite_parent_h_fail_closed_guards_and_single_pass() {
    // Non-shrinking overflow stays on single-pass fast_col and matches generic enter_flex.
    let run_overflow = |slow: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut kids = Vec::new();
        for i in 0..4u32 {
            let ls = force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow);
            kids.push(add_node(&mut st, 10 + i as u64, 5, ls, Some(1), &[]));
        }
        let mut rs = fixed(FlexDirection::Column, 100.0, 40.0);
        rs.set_gap(0.0, 4.0);
        let root = add_node(&mut st, 1, 0, rs, None, &kids);
        st.finish_flatten();
        let cs_calls = Cell::new(0usize);
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx.is_some() && inp.run_mode == RunMode::ComputeSize {
                cs_calls.set(cs_calls.get() + 1);
            }
            wrap_measure(inp, ctx, s)
        });
        let mut all = vec![root];
        all.extend(kids);
        (st, all, cs_calls.get())
    };
    let (fast, fs, fast_cs) = run_overflow(false);
    let (slow, ss, _) = run_overflow(true);
    assert_eq!(
        fast_cs, 0,
        "non-shrinking overflow definite_parent_h should skip ComputeSize"
    );
    assert_tree_parity(&fast, &slow, &fs, &ss, "defh_non_shrink_overflow");

    // Shrinking child, percent height, justify_content != Start, and align_content fail closed cleanly.
    check_parity("defh_shrink_fail_closed", Size::MAX_CONTENT, |st, slow| {
        let mut c0 = LayoutStyle::rune_base(FlexDirection::Row);
        c0.set_flex_shrink(1.0);
        c0.set_min_height(length(0.0));
        let k0 = add_node(st, 2, 6, force_generic(c0, slow), Some(1), &[]);
        let k1 = add_node(
            st,
            3,
            6,
            force_generic(fixed(FlexDirection::Row, 80.0, 60.0), slow),
            Some(1),
            &[],
        );
        let root = add_node(
            st,
            1,
            0,
            fixed(FlexDirection::Column, 100.0, 50.0),
            None,
            &[k0, k1],
        );
        (root, vec![root, k0, k1])
    });

    check_parity(
        "defh_percent_height_fail_closed",
        Size::MAX_CONTENT,
        |st, slow| {
            let mut c0 = LayoutStyle::rune_base(FlexDirection::Row);
            c0.set_height(percent(0.4));
            let k0 = add_node(st, 2, 3, force_generic(c0, slow), Some(1), &[]);
            let k1 = add_node(
                st,
                3,
                4,
                force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
                Some(1),
                &[],
            );
            let root = add_node(
                st,
                1,
                0,
                fixed(FlexDirection::Column, 160.0, 200.0),
                None,
                &[k0, k1],
            );
            (root, vec![root, k0, k1])
        },
    );

    for jc in [
        JustifyContent::CENTER,
        JustifyContent::SPACE_BETWEEN,
        JustifyContent::END,
    ] {
        check_parity(&format!("defh_jc_{jc:?}"), Size::MAX_CONTENT, |st, slow| {
            let k0 = add_node(
                st,
                2,
                2,
                force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
                Some(1),
                &[],
            );
            let k1 = add_node(
                st,
                3,
                3,
                force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
                Some(1),
                &[],
            );
            let mut rs = fixed(FlexDirection::Column, 180.0, 260.0);
            rs.set_justify_content(jc);
            let root = add_node(st, 1, 0, rs, None, &[k0, k1]);
            (root, vec![root, k0, k1])
        });
    }

    check_parity(
        "defh_align_content_center",
        Size::MAX_CONTENT,
        |st, slow| {
            let k0 = add_node(
                st,
                2,
                2,
                force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
                Some(1),
                &[],
            );
            let mut rs = fixed(FlexDirection::Column, 180.0, 200.0);
            rs.set_align_content(AlignContent::CENTER);
            let root = add_node(st, 1, 0, rs, None, &[k0]);
            (root, vec![root, k0])
        },
    );
}

#[test]
fn fast_row_auto_cross_and_shrink_parity() {
    // Non-overflowing table_row: stretched column cells with shrink + min_w + padding + gap + margin.
    for align in [
        AlignItems::STRETCH,
        AlignItems::START,
        AlignItems::CENTER,
        AlignItems::END,
    ] {
        for gap in [0.0f32, 6.0] {
            for avail in [
                Size::MAX_CONTENT,
                Size::new(
                    AvailableSpace::Definite(400.0),
                    AvailableSpace::Definite(120.0),
                ),
            ] {
                let label = format!("table_row_{align:?}_gap={gap}_avail={avail:?}");
                check_parity(&label, avail, |st, slow| {
                    let mut all = Vec::new();
                    let mut cells = Vec::new();
                    for (j, (w, min_w, ctx)) in
                        [(100.0f32, 40.0, 1usize), (120.0, 50.0, 6), (80.0, 30.0, 2)]
                            .into_iter()
                            .enumerate()
                    {
                        let mut ts = LayoutStyle::rune_base(FlexDirection::Row);
                        ts.set_width(percent(1.0));
                        let text = add_node(st, 200 + j as u64, ctx as u32, ts, Some(1), &[]);
                        let mut cs = LayoutStyle::rune_base(FlexDirection::Column);
                        cs.set_width(length(w));
                        cs.set_min_width(length(min_w));
                        cs.set_flex_shrink(1.0);
                        cs.set_padding_all(4.0);
                        cs.set_margin_x(2.0);
                        cs.set_margin_top(1.0);
                        cs.set_margin_bottom(3.0);
                        cs.set_overflow(Overflow::Clip, Overflow::Clip);
                        let cell = add_node(
                            st,
                            100 + j as u64,
                            0,
                            force_generic(cs, slow),
                            None,
                            &[text],
                        );
                        cells.push(cell);
                        all.push(cell);
                        all.push(text);
                    }
                    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                    rs.set_width(length(380.0));
                    rs.set_gap(gap, 0.0);
                    rs.set_padding_all(5.0);
                    rs.set_align_items(align);
                    rs.set_justify_content(JustifyContent::SPACE_BETWEEN);
                    let root = add_node(st, 1, 0, rs, None, &cells);
                    all.insert(0, root);
                    (root, all)
                });
            }
        }
    }

    // Overflowing list_item row: 32px marker + w_full().shrink() item_body (triggers early-reject).
    check_parity(
        "list_item_overflow_shrink",
        Size::MAX_CONTENT,
        |st, slow| {
            let mut marker_s = LayoutStyle::rune_base(FlexDirection::Row);
            marker_s.set_width(length(32.0));
            let marker = add_node(st, 2, 1, force_generic(marker_s, slow), Some(1), &[]);
            let body_text = add_node(
                st,
                4,
                6,
                LayoutStyle::rune_base(FlexDirection::Row),
                Some(1),
                &[],
            );
            let mut body_s = LayoutStyle::rune_base(FlexDirection::Column);
            body_s.set_width(percent(1.0));
            body_s.set_flex_shrink(1.0);
            body_s.set_min_width(length(0.0));
            let body = add_node(st, 3, 0, force_generic(body_s, slow), None, &[body_text]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(240.0));
            let root = add_node(st, 1, 0, rs, None, &[marker, body]);
            (root, vec![root, marker, body, body_text])
        },
    );

    // Mixed fg > 0.0 + shrink, Baseline, and Percent height must fail closed cleanly.
    check_parity("row_grow_plus_shrink", Size::MAX_CONTENT, |st, slow| {
        let mut a = LayoutStyle::rune_base(FlexDirection::Row);
        a.set_grow(1.0);
        a.set_min_width(length(0.0));
        let mut b = LayoutStyle::rune_base(FlexDirection::Row);
        b.set_width(length(80.0));
        b.set_flex_shrink(1.0);
        let k0 = add_node(st, 2, 2, force_generic(a, slow), Some(1), &[]);
        let k1 = add_node(st, 3, 4, force_generic(b, slow), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(260.0));
        let root = add_node(st, 1, 0, rs, None, &[k0, k1]);
        (root, vec![root, k0, k1])
    });

    check_parity("row_baseline_auto_cross", Size::MAX_CONTENT, |st, slow| {
        let mut a = LayoutStyle::rune_base(FlexDirection::Row);
        a.set_width(length(90.0));
        a.set_align_self(Some(AlignItems::BASELINE));
        let mut b = LayoutStyle::rune_base(FlexDirection::Row);
        b.set_width(length(90.0));
        b.set_align_self(Some(AlignItems::BASELINE));
        let k0 = add_node(st, 2, 2, force_generic(a, slow), Some(1), &[]);
        let k1 = add_node(st, 3, 5, force_generic(b, slow), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(260.0));
        let root = add_node(st, 1, 0, rs, None, &[k0, k1]);
        (root, vec![root, k0, k1])
    });

    check_parity(
        "row_percent_height_auto_cross",
        Size::MAX_CONTENT,
        |st, slow| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_width(length(100.0));
            a.set_height(percent(0.5));
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(length(100.0));
            let k0 = add_node(st, 2, 2, force_generic(a, slow), Some(1), &[]);
            let k1 = add_node(st, 3, 5, force_generic(b, slow), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(260.0));
            let root = add_node(st, 1, 0, rs, None, &[k0, k1]);
            (root, vec![root, k0, k1])
        },
    );

    // Fixed-cross row with flex_shrink > 0 (fitting, overflowing, and max_width < padding guard).
    for (w0, w1, max_w0, pad0) in [
        (80.0f32, 80.0, None, 0.0f32),
        (160.0, 160.0, None, 0.0),
        (80.0, 40.0, Some(10.0), 12.0),
    ] {
        check_parity(
            &format!("row_fixed_shrink_{w0}_{w1}_{max_w0:?}"),
            Size::MAX_CONTENT,
            |st, slow| {
                let mut a = fixed(FlexDirection::Row, w0, 24.0);
                a.set_flex_shrink(1.0);
                a.set_padding_all(pad0);
                if let Some(mx) = max_w0 {
                    a.set_max_width(length(mx));
                }
                let mut b = fixed(FlexDirection::Row, w1, 24.0);
                b.set_flex_shrink(1.0);
                let k0 = add_node(st, 2, 1, force_generic(a, slow), None, &[]);
                let k1 = add_node(st, 3, 2, force_generic(b, slow), None, &[]);
                let root = add_node(
                    st,
                    1,
                    0,
                    fixed(FlexDirection::Row, 220.0, 40.0),
                    None,
                    &[k0, k1],
                );
                (root, vec![root, k0, k1])
            },
        );
    }

    // Auto-cross row with hidden sibling, fractional width/padding, and percentage widths (fit + overflow).
    for (p0, p1) in [(0.45f32, 0.45), (0.6, 0.6)] {
        check_parity(
            &format!("row_frac_hidden_{p0}"),
            Size::MAX_CONTENT,
            |st, slow| {
                let mut hs = fixed(FlexDirection::Row, 500.0, 500.0);
                hs.set_display(Display::None);
                let hid = add_node(st, 10, 0, hs, None, &[]);
                let mut a = LayoutStyle::rune_base(FlexDirection::Row);
                a.set_width(percent(p0));
                a.set_flex_shrink(1.0);
                let mut b = LayoutStyle::rune_base(FlexDirection::Row);
                b.set_width(percent(p1));
                b.set_flex_shrink(1.0);
                let k0 = add_node(st, 2, 3, force_generic(a, slow), Some(1), &[]);
                let k1 = add_node(st, 3, 6, force_generic(b, slow), Some(1), &[]);
                let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                rs.set_width(length(100.1));
                rs.set_pad_left(30.2);
                let root = add_node(st, 1, 0, rs, None, &[hid, k0, k1]);
                (root, vec![root, hid, k0, k1])
            },
        );
    }

    // 2-child row whose second shrinking child is hidden must not mis-reject.
    check_parity(
        "row_two_child_hidden_shrink",
        Size::MAX_CONTENT,
        |st, slow| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_width(length(32.0));
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(percent(1.0));
            b.set_flex_shrink(1.0);
            b.set_display(Display::None);
            let k0 = add_node(st, 2, 1, force_generic(a, slow), Some(1), &[]);
            let k1 = add_node(st, 3, 2, b, None, &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(120.0));
            let root = add_node(st, 1, 0, rs, None, &[k0, k1]);
            (root, vec![root, k0, k1])
        },
    );
}

#[test]
fn fast_row_fixed_cross_shrink_guards_parity() {
    let run_pair =
        |label: &str,
         build: &dyn Fn(&mut LayoutStore, bool) -> (SlotId, Vec<SlotId>),
         meas: fn(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput| {
            let run = |slow: bool| {
                let mut st = LayoutStore::new();
                st.begin_commit();
                let (root, slots) = build(&mut st, slow);
                st.finish_flatten();
                st.compute_layout(root, Size::MAX_CONTENT, meas);
                (st, slots)
            };
            let (fast, fs) = run(false);
            let (slow, ss) = run(true);
            assert_tree_parity(&fast, &slow, &fs, &ss, label);
            (fast, fs)
        };
    let zero = |inp: LayoutInput, _: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    let sixty = |inp: LayoutInput, _: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, _| Size::new(60.0, 60.0))
    };

    // 1. ContentSize min_height on auto-height has_shrink row inside grow column (25 / 75).
    let (fast, fs) = run_pair(
        "row_shrink_content_min_h",
        &|st, slow| {
            let mut a = LayoutStyle::rune_base(FlexDirection::Row);
            a.set_flex_grow(1.0);
            a.set_flex_basis(length(0.0));
            a.set_min_height(length(0.0));
            let ka = add_node(st, 2, 1, a, None, &[]);
            let mut inner = fixed(FlexDirection::Row, 50.0, 20.0);
            inner.set_flex_shrink(1.0);
            let ki = add_node(st, 4, 2, force_generic(inner, slow), None, &[]);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(length(200.0));
            b.set_flex_grow(1.0);
            b.set_min_height(length(50.0));
            let kb = add_node(st, 3, 0, b, None, &[ki]);
            let root = add_node(
                st,
                1,
                0,
                fixed(FlexDirection::Column, 200.0, 100.0),
                None,
                &[ka, kb],
            );
            (root, vec![root, ka, kb, ki])
        },
        zero,
    );
    assert_eq!(fast.box_layout(fs[1]).h.to_bits(), 25.0f32.to_bits());
    assert_eq!(fast.box_layout(fs[2]).h.to_bits(), 75.0f32.to_bits());

    // 2. Auto-height fitting has_shrink row + stretched auto-height contextless leaf (60.0).
    let (fast, fs) = run_pair(
        "row_shrink_ctxless_auto_cross",
        &|st, slow| {
            let mut a = fixed(FlexDirection::Row, 20.0, 10.0);
            a.set_flex_shrink(1.0);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(length(20.0));
            let ka = add_node(st, 2, 1, force_generic(a, slow), None, &[]);
            let kb = add_node(st, 3, 2, force_generic(b, slow), None, &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(100.0));
            let root = add_node(st, 1, 0, rs, None, &[ka, kb]);
            (root, vec![root, ka, kb])
        },
        sixty,
    );
    assert_eq!(fast.box_layout(fs[0]).h.to_bits(), 60.0f32.to_bits());

    // 3. Fixed-cross fitting has_shrink row matches `(w - inset) + inset` bit-for-bit.
    let (fast, fs) = run_pair(
        "row_shrink_frac_outer_w",
        &|st, slow| {
            let mut a = fixed(FlexDirection::Row, 20.0, 20.0);
            a.set_flex_shrink(1.0);
            let ka = add_node(st, 2, 1, force_generic(a, slow), None, &[]);
            let mut rs = fixed(FlexDirection::Row, 100.1, 40.0);
            rs.set_pad_left(30.2);
            let root = add_node(st, 1, 0, rs, None, &[ka]);
            (root, vec![root, ka])
        },
        zero,
    );
    assert_eq!(fast.box_layout(fs[0]).w.to_bits(), 0x42c8_3332u32);
}

#[test]
fn fast_children_unwind_clears_scratch_and_recovers() {
    let build = |st: &mut LayoutStore, slow: bool| {
        st.begin_commit();
        let leaf = |st: &mut LayoutStore, k, i| {
            add_node(
                st,
                k,
                i,
                force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
                Some(1),
                &[],
            )
        };
        let l0 = leaf(st, 10, 1);
        let l1 = leaf(st, 11, 2);
        let c1_leaf = leaf(st, 12, 3);
        let l2 = leaf(st, 13, 4);
        let mut c0s = LayoutStyle::rune_base(FlexDirection::Column);
        c0s.set_width(length(100.0));
        let c0 = add_node(st, 20, 0, force_generic(c0s, slow), None, &[l0, l1]);
        let mut c1s = LayoutStyle::rune_base(FlexDirection::Column);
        c1s.set_width(length(100.0));
        let c1 = add_node(st, 21, 0, force_generic(c1s, slow), None, &[c1_leaf]);
        let row = add_node(
            st,
            30,
            0,
            force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow),
            None,
            &[c0, c1],
        );
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(220.0));
        let root = add_node(st, 1, 0, rs, None, &[row, l2]);
        st.finish_flatten();
        (root, [root, row, c0, c1, l0, l1, l2])
    };
    let mut st = LayoutStore::new();
    let (root, fslots) = build(&mut st, false);
    let res = catch_unwind(AssertUnwindSafe(|| {
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(2) {
                panic!("unwind inside nested fast_col/fast_row");
            }
            wrap_measure(inp, ctx, s)
        });
    }));
    assert!(res.is_err());

    st.compute_layout(root, Size::MAX_CONTENT, wrap_measure);
    let mut fresh = LayoutStore::new();
    let (froot, sslots) = build(&mut fresh, true);
    fresh.compute_layout(froot, Size::MAX_CONTENT, wrap_measure);
    assert_tree_parity(&st, &fresh, &fslots, &sslots, "post_unwind");

    let aux_before = st.storage_stats().cold_aux_bytes;
    st.trim_in_place(true);
    assert!(st.storage_stats().cold_aux_bytes <= aux_before);
}
