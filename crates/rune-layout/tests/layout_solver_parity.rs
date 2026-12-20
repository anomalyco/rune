//! Parity and soundness tests for deferred monotonic `MinContent` probes, `FrameStacks`
//! in-place stepping, nested uniform-grid dirty stacks, and definite-height `fast_col`.

use std::cell::Cell;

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

fn maybe_fallback(mut s: LayoutStyle, fb: bool) -> LayoutStyle {
    if fb {
        s.set_order(1);
    }
    s
}

fn assert_tree_parity(
    fast: &LayoutStore,
    slow: &LayoutStore,
    fs: &[SlotId],
    ss: &[SlotId],
    label: &str,
) {
    assert_eq!(fs.len(), ss.len(), "{label}: slot count");
    for (i, (&a, &b)) in fs.iter().zip(ss.iter()).enumerate() {
        let ba = fast.box_layout(a);
        let bb = slow.box_layout(b);
        assert!(ba.bit_eq(&bb), "{label}[{i}]: box {ba:?} != {bb:?}");
        let ca = fast.content_size(a);
        let cb = slow.content_size(b);
        assert_eq!(
            (ca.width.to_bits(), ca.height.to_bits()),
            (cb.width.to_bits(), cb.height.to_bits()),
            "{label}[{i}]: content {ca:?} != {cb:?}",
        );
        assert_eq!(
            fast.first_baseline(a).map(f32::to_bits),
            slow.first_baseline(b).map(f32::to_bits),
            "{label}[{i}]: baseline",
        );
    }
}

fn run_min_content_case(
    parent_h: f32,
    parent_wrap: FlexWrap,
    child_wrap: FlexWrap,
    shrink: f32,
    overflow_y: Overflow,
    min_h: LengthPercentageAuto,
    max_h: LengthPercentageAuto,
    margin_top: f32,
) -> (f32, usize) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_width(percent(1.0));
    let leaf = add_node(&mut st, 3, 2, leaf_s, Some(1), &[]);
    let mut inner_s = LayoutStyle::rune_base(FlexDirection::Column);
    inner_s.set_width(percent(1.0));
    let inner = add_node(&mut st, 4, 3, inner_s, None, &[leaf]);
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Column);
    child_s.set_width(percent(1.0));
    child_s.set_flex_wrap(child_wrap);
    child_s.set_flex_shrink(shrink);
    child_s.set_overflow(Overflow::Visible, overflow_y);
    child_s.set_min_height(min_h);
    child_s.set_max_height(max_h);
    child_s.set_margin_top(margin_top);
    let child = add_node(&mut st, 2, 1, child_s, None, &[inner]);
    let mut root_s = fixed(FlexDirection::Column, 300.0, parent_h);
    root_s.set_flex_wrap(parent_wrap);
    let root = add_node(&mut st, 1, 0, root_s, None, &[child]);
    st.finish_flatten();

    let min_probes = Cell::new(0usize);
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx == Some(2)
            && inp.run_mode == RunMode::ComputeSize
            && inp.available_space.height == AvailableSpace::MinContent
        {
            min_probes.set(min_probes.get() + 1);
        }
        compute_leaf_layout(inp, s, |_, avail| {
            let h = if avail.height == AvailableSpace::MinContent {
                60.0
            } else {
                200.0
            };
            Size::new(120.0, h)
        })
    });
    (st.box_layout(child).h, min_probes.get())
}

#[test]
fn deferred_min_content_skips_non_shrinking_column_and_matches_eager() {
    // Compare `NoWrap` (deferred) against single-child `Wrap` (eager) across key combinations.
    for parent_h in [40.0, 120.0, 300.0] {
        for parent_wrap in [FlexWrap::NoWrap, FlexWrap::Wrap] {
            for shrink in [0.0, 1.0] {
                for overflow_y in [Overflow::Visible, Overflow::Hidden, Overflow::Scroll] {
                    for min_h in [auto(), length(0.0), length(240.0)] {
                        for max_h in [auto(), length(100.0), length(250.0)] {
                            for margin_top in [0.0, -15.0] {
                                let (h_def, _) = run_min_content_case(
                                    parent_h,
                                    parent_wrap,
                                    FlexWrap::NoWrap,
                                    shrink,
                                    overflow_y,
                                    min_h,
                                    max_h,
                                    margin_top,
                                );
                                let (h_eager, _) = run_min_content_case(
                                    parent_h,
                                    parent_wrap,
                                    FlexWrap::Wrap,
                                    shrink,
                                    overflow_y,
                                    min_h,
                                    max_h,
                                    margin_top,
                                );
                                assert_eq!(
                                    h_def.to_bits(),
                                    h_eager.to_bits(),
                                    "ph={parent_h} pw={parent_wrap:?} fs={shrink} ov={overflow_y:?} min={min_h:?} max={max_h:?} mt={margin_top}",
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // Non-shrinking `NoWrap` nested column skips `MinContent` even when parent is shorter.
    let (h, probes) = run_min_content_case(
        100.0,
        FlexWrap::NoWrap,
        FlexWrap::NoWrap,
        0.0,
        Overflow::Visible,
        auto(),
        auto(),
        0.0,
    );
    assert_eq!(h, 200.0);
    assert_eq!(probes, 0);

    // `max_height >= flex_basis` skips `MinContent` (note: a flex container's own `max_height`
    // already clamps its `ComputeSize` `flex_basis` to 100.0, so 100.0 >= 100.0 also defers).
    let (_, probes_ge) = run_min_content_case(
        100.0,
        FlexWrap::NoWrap,
        FlexWrap::NoWrap,
        0.0,
        Overflow::Visible,
        auto(),
        length(220.0),
        0.0,
    );
    assert_eq!(probes_ge, 0);
    let (h_clamped, probes_clamped) = run_min_content_case(
        100.0,
        FlexWrap::NoWrap,
        FlexWrap::NoWrap,
        0.0,
        Overflow::Visible,
        auto(),
        length(100.0),
        0.0,
    );
    assert_eq!(h_clamped, 100.0);
    assert_eq!(probes_clamped, 0);

    // When `flex_basis` strictly exceeds `t_max` (a direct leaf under `ContentSize` returns 200,
    // or a padded container has `pb_main = 120 > max_height = 100`), `MinContent` stays eager.
    for is_leaf in [true, false] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_width(percent(1.0));
        if is_leaf {
            leaf_s.set_max_height(length(100.0));
        }
        let leaf = add_node(&mut st, 3, 2, leaf_s, Some(1), &[]);
        let child = if is_leaf {
            leaf
        } else {
            let mut cs = LayoutStyle::rune_base(FlexDirection::Column);
            cs.set_width(percent(1.0));
            cs.set_max_height(length(100.0));
            cs.set_pad_top(120.0);
            add_node(&mut st, 2, 1, cs, None, &[leaf])
        };
        let root = add_node(
            &mut st,
            1,
            0,
            fixed(FlexDirection::Column, 300.0, 100.0),
            None,
            &[child],
        );
        st.finish_flatten();
        let probes = Cell::new(0usize);
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(2)
                && inp.run_mode == RunMode::ComputeSize
                && inp.available_space.height == AvailableSpace::MinContent
            {
                probes.set(probes.get() + 1);
            }
            compute_leaf_layout(inp, s, |_, avail| {
                Size::new(
                    120.0,
                    if avail.height == AvailableSpace::MinContent {
                        60.0
                    } else {
                        200.0
                    },
                )
            })
        });
        assert_eq!(st.box_layout(child).h, if is_leaf { 100.0 } else { 120.0 });
        assert!(
            probes.get() >= 1,
            "is_leaf={is_leaf}: expected eager MinContent when t_max < flex_basis"
        );
    }

    // `flex_shrink = 1.0` lazily probes `MinContent` only when actually shrinking.
    let (h_fit, probes_fit) = run_min_content_case(
        300.0,
        FlexWrap::NoWrap,
        FlexWrap::NoWrap,
        1.0,
        Overflow::Visible,
        auto(),
        auto(),
        0.0,
    );
    assert_eq!(h_fit, 200.0);
    assert_eq!(probes_fit, 0);
    let (h_shrunk, probes_shrunk) = run_min_content_case(
        40.0,
        FlexWrap::NoWrap,
        FlexWrap::NoWrap,
        1.0,
        Overflow::Visible,
        auto(),
        auto(),
        0.0,
    );
    assert_eq!(h_shrunk, 60.0);
    assert!(probes_shrunk >= 1);

    // `overflow: hidden` / `scroll` collapse automatic min-size to 0 without probing `MinContent`.
    for ov in [Overflow::Hidden, Overflow::Scroll] {
        let (h_ov, probes_ov) = run_min_content_case(
            40.0,
            FlexWrap::NoWrap,
            FlexWrap::NoWrap,
            1.0,
            ov,
            auto(),
            auto(),
            0.0,
        );
        assert_eq!(h_ov, 40.0);
        assert_eq!(probes_ov, 0);
    }
}

fn check_definite_fast_col(
    label: &str,
    build: impl Fn(&mut LayoutStore, bool) -> (SlotId, Vec<SlotId>),
    expect_zero_compute_on_leaf: Option<usize>,
) {
    let run = |fb: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let (root, slots) = build(&mut st, fb);
        st.finish_flatten();
        let cs_calls = Cell::new(0usize);
        let total_calls = Cell::new(0usize);
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if let Some(i) = ctx
                && expect_zero_compute_on_leaf == Some(i)
            {
                total_calls.set(total_calls.get() + 1);
                if inp.run_mode == RunMode::ComputeSize {
                    cs_calls.set(cs_calls.get() + 1);
                }
            }
            let mut out = compute_leaf_layout(inp, s, |_, avail| {
                let Some(i) = ctx else { return Size::ZERO };
                let chars = match i % 4 {
                    0 => 40.0,
                    1 => 18.0,
                    2 => 75.0,
                    _ => 12.0,
                };
                let w = match avail.width {
                    AvailableSpace::Definite(w) => w.max(8.0),
                    AvailableSpace::MinContent => 8.0,
                    AvailableSpace::MaxContent => chars * 8.0,
                };
                let lines = (chars / (w / 8.0).floor().max(1.0)).ceil();
                Size::new((chars * 8.0).min(w), lines * 16.0)
            });
            if ctx.is_some() {
                out.baselines.first = Some(12.0);
            }
            out
        });
        (st, slots, cs_calls.get(), total_calls.get())
    };
    let (fast, fs, cs_calls, total_calls) = run(false);
    let (slow, ss, _, _) = run(true);
    assert_tree_parity(&fast, &slow, &fs, &ss, label);
    if expect_zero_compute_on_leaf.is_some() {
        assert_eq!(
            cs_calls, 0,
            "{label}: expected 0 ComputeSize probes in fast_col"
        );
        assert_eq!(
            total_calls, 1,
            "{label}: expected single PerformLayout measure"
        );
    }
}

#[test]
fn definite_height_fast_col_perform_layout_parity_and_single_measure() {
    // Single auto-height wrapped leaf inside padded + bordered definite-height column.
    check_definite_fast_col(
        "single_leaf_padded",
        |st, fb| {
            let leaf = add_node(
                st,
                2,
                0,
                maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                Some(1),
                &[],
            );
            let mut rs = fixed(FlexDirection::Column, 160.0, 200.0);
            rs.set_padding_all(10.0);
            rs.set_border([1.0, 2.0, 3.0, 4.0]);
            let root = add_node(st, 1, 9, rs, None, &[leaf]);
            (root, vec![root, leaf])
        },
        Some(0),
    );

    // Fractional height matches `(h - inset) + inset` bit-for-bit.
    check_definite_fast_col(
        "fractional_h_pad",
        |st, fb| {
            let leaf = add_node(
                st,
                2,
                1,
                maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                Some(1),
                &[],
            );
            let mut rs = fixed(FlexDirection::Column, 120.0, 100.1);
            rs.set_pad_top(30.2);
            let root = add_node(st, 1, 9, rs, None, &[leaf]);
            (root, vec![root, leaf])
        },
        Some(1),
    );

    // Mixed fixed + auto-height leaves across align_items, gap, margin, overflow + scrollbar.
    for align in [
        AlignItems::START,
        AlignItems::CENTER,
        AlignItems::END,
        AlignItems::STRETCH,
    ] {
        check_definite_fast_col(
            &format!("mixed_{align:?}"),
            |st, fb| {
                let mut l0s = LayoutStyle::rune_base(FlexDirection::Row);
                if align != AlignItems::STRETCH {
                    l0s.set_width(length(80.0));
                }
                let l0 = add_node(st, 2, 0, maybe_fallback(l0s, fb), Some(1), &[]);
                let mut fx = fixed(FlexDirection::Row, 60.0, 24.0);
                fx.set_min_height(length(10.0));
                fx.set_max_height(length(20.0));
                fx.set_margin_top(4.0);
                let l1 = add_node(st, 3, 1, maybe_fallback(fx, fb), None, &[]);
                let mut rs = fixed(FlexDirection::Column, 180.0, 150.0);
                rs.set_align_items(align);
                rs.set_gap(0.0, 6.0);
                rs.set_overflow(Overflow::Visible, Overflow::Scroll);
                rs.set_scrollbar_width(12.0);
                let root = add_node(st, 1, 9, rs, None, &[l0, l1]);
                (root, vec![root, l0, l1])
            },
            None,
        );
    }

    // Nested `Column` `NoWrap` auto-height child with leaf grandchildren (admitted, yields PushChild).
    check_definite_fast_col(
        "nested_col_leaf_gc",
        |st, fb| {
            let gc0 = add_node(
                st,
                3,
                0,
                LayoutStyle::rune_base(FlexDirection::Row),
                Some(1),
                &[],
            );
            let gc1 = add_node(
                st,
                4,
                2,
                fixed(FlexDirection::Row, 90.0, 18.0),
                Some(1),
                &[],
            );
            let mut mid_s = LayoutStyle::rune_base(FlexDirection::Column);
            mid_s.set_gap(0.0, 4.0);
            let mid = add_node(st, 2, 1, maybe_fallback(mid_s, fb), None, &[gc0, gc1]);
            let root = add_node(
                st,
                1,
                9,
                fixed(FlexDirection::Column, 160.0, 240.0),
                None,
                &[mid],
            );
            (root, vec![root, mid, gc0, gc1])
        },
        None,
    );

    // Percent-height grandchild inside definite-height column must fall back and match bit-exact.
    check_definite_fast_col(
        "pct_height_gc_fallback",
        |st, fb| {
            let mut gc_s = LayoutStyle::rune_base(FlexDirection::Row);
            gc_s.set_height(percent(0.5));
            let gc = add_node(st, 3, 0, gc_s, Some(1), &[]);
            let mid = add_node(
                st,
                2,
                1,
                maybe_fallback(LayoutStyle::rune_base(FlexDirection::Column), fb),
                None,
                &[gc],
            );
            let root = add_node(
                st,
                1,
                9,
                fixed(FlexDirection::Column, 160.0, 200.0),
                None,
                &[mid],
            );
            (root, vec![root, mid, gc])
        },
        None,
    );

    // `justify_content != Start`, `flex_grow`, `flex_shrink`, `margin: auto`, `position: absolute`.
    for justify in [
        JustifyContent::CENTER,
        JustifyContent::END,
        JustifyContent::SPACE_BETWEEN,
    ] {
        check_definite_fast_col(
            &format!("justify_{justify:?}"),
            |st, fb| {
                let l0 = add_node(
                    st,
                    2,
                    0,
                    maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                    Some(1),
                    &[],
                );
                let l1 = add_node(
                    st,
                    3,
                    1,
                    maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                    Some(1),
                    &[],
                );
                let mut rs = fixed(FlexDirection::Column, 160.0, 200.0);
                rs.set_justify_content(justify);
                let root = add_node(st, 1, 9, rs, None, &[l0, l1]);
                (root, vec![root, l0, l1])
            },
            None,
        );
    }
    check_definite_fast_col(
        "grow_mixed_with_auto",
        |st, fb| {
            let mut g = LayoutStyle::rune_base(FlexDirection::Row);
            g.set_grow(1.0);
            g.set_min_height(length(0.0));
            let c0 = add_node(st, 2, 0, maybe_fallback(g, fb), None, &[]);
            let c1 = add_node(
                st,
                3,
                1,
                maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                Some(1),
                &[],
            );
            let root = add_node(
                st,
                1,
                9,
                fixed(FlexDirection::Column, 160.0, 200.0),
                None,
                &[c0, c1],
            );
            (root, vec![root, c0, c1])
        },
        None,
    );
    check_definite_fast_col(
        "shrink_auto_overflow_margin_auto_and_oof",
        |st, fb| {
            let mut c0s = LayoutStyle::rune_base(FlexDirection::Row);
            c0s.set_flex_shrink(1.0);
            c0s.set_min_height(length(0.0));
            c0s.set_margin(Rect {
                left: auto(),
                right: auto(),
                top: zero(),
                bottom: zero(),
            });
            let c0 = add_node(st, 2, 2, maybe_fallback(c0s, fb), Some(1), &[]);
            let mut abs_s = fixed(FlexDirection::Row, 20.0, 12.0);
            abs_s.set_position_absolute();
            abs_s.set_inset(Rect {
                left: length(4.0),
                top: length(5.0),
                right: auto(),
                bottom: auto(),
            });
            let abs = add_node(st, 3, 3, abs_s, None, &[]);
            let root = add_node(
                st,
                1,
                9,
                fixed(FlexDirection::Column, 100.0, 40.0),
                None,
                &[c0, abs],
            );
            (root, vec![root, c0, abs])
        },
        None,
    );
    check_definite_fast_col(
        "row_child_auto_height_fallback",
        |st, fb| {
            let gc = add_node(
                st,
                3,
                0,
                LayoutStyle::rune_base(FlexDirection::Row),
                Some(1),
                &[],
            );
            let row = add_node(
                st,
                2,
                1,
                maybe_fallback(LayoutStyle::rune_base(FlexDirection::Row), fb),
                None,
                &[gc],
            );
            let root = add_node(
                st,
                1,
                9,
                fixed(FlexDirection::Column, 160.0, 200.0),
                None,
                &[row],
            );
            (root, vec![root, row, gc])
        },
        None,
    );
}

#[test]
fn frame_stacks_fit_content_row_and_pending_fast_row_resume() {
    // 1. Exercise FlexFitMin -> FlexFitClamp on a NoWrap auto-width row overflowing avail.width.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_flex_shrink(1.0);
    leaf_s.set_min_width(length(0.0));
    let l0 = add_node(&mut st, 4, 0, leaf_s.clone(), Some(1), &[]);
    let l1 = add_node(&mut st, 5, 1, leaf_s, Some(1), &[]);
    let mut wrap_s = LayoutStyle::rune_base(FlexDirection::Column);
    wrap_s.set_flex_shrink(1.0);
    wrap_s.set_min_width(length(0.0));
    let w0 = add_node(&mut st, 2, 2, wrap_s.clone(), None, &[l0]);
    let w1 = add_node(&mut st, 3, 3, wrap_s, None, &[l1]);
    let root = add_node(
        &mut st,
        1,
        9,
        LayoutStyle::rune_base(FlexDirection::Row),
        None,
        &[w0, w1],
    );
    st.finish_flatten();

    st.compute_layout(
        root,
        Size::new(AvailableSpace::Definite(200.0), AvailableSpace::MaxContent),
        |inp, _, s| {
            compute_leaf_layout(inp, s, |_, avail| {
                let w = match avail.width {
                    AvailableSpace::MinContent => 60.0,
                    AvailableSpace::MaxContent => 180.0,
                    AvailableSpace::Definite(dw) => dw.clamp(60.0, 180.0),
                };
                Size::new(w, 20.0)
            })
        },
    );
    assert_eq!(st.box_layout(root).w, 200.0);
    assert_eq!(st.box_layout(w0).w, 100.0);
    assert_eq!(st.box_layout(w1).w, 100.0);

    // 2. Exercise fast_row PendingFastChild resume + box_written_slots tracking.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let a = add_node(
        &mut st2,
        4,
        0,
        fixed(FlexDirection::Row, 50.0, 10.0),
        Some(1),
        &[],
    );
    let b = add_node(
        &mut st2,
        5,
        1,
        fixed(FlexDirection::Row, 50.0, 10.0),
        Some(1),
        &[],
    );
    let c0 = add_node(
        &mut st2,
        2,
        2,
        fixed(FlexDirection::Column, 100.0, 20.0),
        None,
        &[a],
    );
    let c1 = add_node(
        &mut st2,
        3,
        3,
        fixed(FlexDirection::Column, 100.0, 20.0),
        None,
        &[b],
    );
    let mut row_s = fixed(FlexDirection::Row, 210.0, 30.0);
    row_s.set_gap(10.0, 0.0);
    let r2 = add_node(&mut st2, 1, 9, row_s, None, &[c0, c1]);
    st2.finish_flatten();

    st2.compute_layout(r2, Size::MAX_CONTENT, |inp, _, s| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    assert_eq!(st2.box_layout(c0).x, 0.0);
    assert_eq!(st2.box_layout(c1).x, 110.0);
    assert!(st2.is_box_written(c0) && st2.is_box_written(c1));
    st2.clear_box_written();
    assert!(!st2.has_any_box_written());
}

#[cfg(feature = "css-grid")]
#[test]
fn nested_uniform_grid_incremental_dirty_and_rescan_parity() {
    let build = |st: &mut LayoutStore, h13: u64, h31: u64| {
        st.begin_commit();
        let make_leaf = |st: &mut LayoutStore, key: u64, hash: u64| {
            let m = st.begin_children();
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_align_self(Some(AlignSelf::START));
            s.set_justify_self(Some(JustifySelf::START));
            st.sync_node(key, key as u32, s, Some(hash), false, m, false)
        };
        let make_inner =
            |st: &mut LayoutStore, gkey: u64, base: u64, dirty_k: u64, dirty_h: u64| {
                let mut kids = Vec::new();
                let mut dirty = false;
                let mut leaves = Vec::new();
                for i in 0..4u64 {
                    let k = base + i;
                    let (lid, ld) = make_leaf(st, k, if k == dirty_k { dirty_h } else { 1 });
                    dirty |= ld;
                    leaves.push(lid);
                    if k == dirty_k {
                        // Wrap dirty leaf in a Column so the inner uniform grid also suspends on PushChild.
                        let wm = st.begin_children();
                        st.push_child(lid);
                        let mut ws = LayoutStyle::rune_base(FlexDirection::Column);
                        ws.set_align_items(AlignItems::START);
                        let (wid, wd) =
                            st.sync_node(k + 100, (k + 100) as u32, ws, None, false, wm, ld);
                        dirty |= wd;
                        kids.push(wid);
                    } else {
                        kids.push(lid);
                    }
                }
                let gm = st.begin_children();
                for &c in &kids {
                    st.push_child(c);
                }
                let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
                gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
                gs.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
                let (gid, gd) = st.sync_node(gkey, gkey as u32, gs, None, false, gm, dirty);
                (gid, gd || dirty, leaves)
            };
        let (in0, d0, l0) = make_inner(st, 2, 10, 13, h13);
        let (mid1, d1) = make_leaf(st, 20, 1);
        let (in2, d2, l2) = make_inner(st, 3, 30, 31, h31);
        let (mid3, d3) = make_leaf(st, 40, 1);
        let rm = st.begin_children();
        for &c in &[in0, mid1, in2, mid3] {
            st.push_child(c);
        }
        let mut os = LayoutStyle::rune_base(FlexDirection::Row);
        os.set_grid_columns(&[(200.0, 0.0), (200.0, 0.0)]);
        os.set_grid_rows(&[(100.0, 0.0), (100.0, 0.0)]);
        let (root, _) = st.sync_node(1, 0, os, None, false, rm, d0 || d1 || d2 || d3);
        st.finish_flatten();
        let mut all = vec![root, in0, mid1, in2, mid3];
        all.extend(l0);
        all.extend(l2);
        (root, all)
    };
    let measure = |s13: (f32, f32),
                   s31: (f32, f32),
                   seen: &mut Vec<usize>,
                   inp: LayoutInput,
                   ctx: Option<usize>,
                   st: &LayoutStyle| {
        if let Some(i) = ctx {
            seen.push(i);
        }
        compute_leaf_layout(inp, st, |_, _| match ctx {
            Some(13) => Size::new(s13.0, s13.1),
            Some(31) => Size::new(s31.0, s31.1),
            _ => Size::new(20.0, 10.0),
        })
    };

    let mut st = LayoutStore::new();
    let (root, _) = build(&mut st, 1, 1);
    let mut seen = Vec::new();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        measure((20.0, 10.0), (20.0, 10.0), &mut seen, inp, ctx, s)
    });
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 10);

    // Frame 2: dirty both nested uniform grids simultaneously (leaf 13 overflows inner0 bounds).
    let (root, slots2) = build(&mut st, 2, 2);
    seen.clear();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        measure((150.0, 20.0), (30.0, 12.0), &mut seen, inp, ctx, s)
    });
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen, vec![13, 31]);
    let mut cold2 = LayoutStore::new();
    let (cr2, cs2) = build(&mut cold2, 2, 2);
    cold2.compute_layout(cr2, Size::MAX_CONTENT, |inp, ctx, s| {
        measure((150.0, 20.0), (30.0, 12.0), &mut Vec::new(), inp, ctx, s)
    });
    assert_tree_parity(&st, &cold2, &slots2, &cs2, "nested_uniform_frame2");

    // Frame 3: shrink overflowing leaf 13 to force inner0 rescan while outer is mid-incremental.
    let (root, slots3) = build(&mut st, 3, 3);
    seen.clear();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        measure((20.0, 10.0), (25.0, 12.0), &mut seen, inp, ctx, s)
    });
    assert!(seen.contains(&13) && seen.contains(&31));
    assert!(!seen.contains(&20) && !seen.contains(&40));
    let mut cold3 = LayoutStore::new();
    let (cr3, cs3) = build(&mut cold3, 3, 3);
    cold3.compute_layout(cr3, Size::MAX_CONTENT, |inp, ctx, s| {
        measure((20.0, 10.0), (25.0, 12.0), &mut Vec::new(), inp, ctx, s)
    });
    assert_tree_parity(&st, &cold3, &slots3, &cs3, "nested_uniform_frame3");
}

#[test]
fn deferred_min_content_stays_eager_for_non_monotonic_wrapped_descendants() {
    let build = |wrap_in_col: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let g0 = add_node(
            &mut st,
            10,
            10,
            fixed(FlexDirection::Row, 80.0, 20.0),
            None,
            &[],
        );
        let g1 = add_node(
            &mut st,
            11,
            11,
            fixed(FlexDirection::Row, 80.0, 20.0),
            None,
            &[],
        );
        let mut g_s = LayoutStyle::rune_base(FlexDirection::Column);
        g_s.set_flex_wrap(FlexWrap::Wrap);
        g_s.set_flex_shrink(0.0);
        let g = add_node(&mut st, 12, 12, g_s, None, &[g0, g1]);

        let mut t_kids = Vec::new();
        for i in 0..4u64 {
            t_kids.push(add_node(
                &mut st,
                20 + i,
                (20 + i) as u32,
                fixed(FlexDirection::Row, 40.0, 30.0),
                None,
                &[],
            ));
        }
        let mut t_s = LayoutStyle::rune_base(FlexDirection::Row);
        t_s.set_flex_wrap(FlexWrap::Wrap);
        t_s.set_flex_shrink(1.0);
        t_s.set_min_width(length(0.0));
        let t = add_node(&mut st, 25, 25, t_s, None, &t_kids);

        let mut c_s = LayoutStyle::rune_base(FlexDirection::Row);
        c_s.set_flex_wrap(FlexWrap::NoWrap);
        c_s.set_overflow(Overflow::Visible, Overflow::Visible);
        c_s.set_flex_grow(0.0);
        c_s.set_flex_shrink(1.0);
        let c = add_node(&mut st, 30, 30, c_s, None, &[g, t]);

        let top_child = if wrap_in_col {
            let mut w_s = LayoutStyle::rune_base(FlexDirection::Column);
            w_s.set_flex_wrap(FlexWrap::NoWrap);
            w_s.set_flex_shrink(1.0);
            add_node(&mut st, 31, 31, w_s, None, &[c])
        } else {
            c
        };
        let p = add_node(
            &mut st,
            1,
            0,
            fixed(FlexDirection::Column, 200.0, 500.0),
            None,
            &[top_child],
        );
        st.finish_flatten();
        (st, p, top_child, c)
    };

    for wrap_in_col in [false, true] {
        let (mut st, p, top_child, c) = build(wrap_in_col);
        st.compute_layout(p, Size::MAX_CONTENT, |inp, _, s| {
            compute_leaf_layout(inp, s, |_, _| Size::ZERO)
        });
        assert_eq!(
            st.box_layout(c).h,
            120.0,
            "wrap_in_col={wrap_in_col}: C height"
        );
        assert_eq!(
            st.box_layout(top_child).h,
            120.0,
            "wrap_in_col={wrap_in_col}: top_child height"
        );
    }
}

#[test]
fn deferred_min_content_stays_eager_for_max_height_with_vertical_margin() {
    for c_wrap in [FlexWrap::NoWrap, FlexWrap::Wrap] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let s1 = add_node(
            &mut st,
            10,
            10,
            fixed(FlexDirection::Row, 10.0, 80.0),
            None,
            &[],
        );
        let s2k = add_node(
            &mut st,
            11,
            11,
            fixed(FlexDirection::Row, 10.0, 40.0),
            None,
            &[],
        );
        let mut s2s = LayoutStyle::rune_base(FlexDirection::Column);
        s2s.set_overflow(Overflow::Visible, Overflow::Scroll);
        let s2 = add_node(&mut st, 12, 12, s2s, None, &[s2k]);
        let mut gs = LayoutStyle::rune_base(FlexDirection::Column);
        gs.set_max_height(length(100.0));
        gs.set_margin_top(50.0);
        gs.set_flex_shrink(1.0);
        let g = add_node(&mut st, 13, 13, gs, None, &[s1, s2]);
        let mut cs = LayoutStyle::rune_base(FlexDirection::Column);
        cs.set_flex_wrap(c_wrap);
        cs.set_flex_shrink(1.0);
        let c = add_node(&mut st, 14, 14, cs, None, &[g]);
        let p = add_node(
            &mut st,
            1,
            0,
            fixed(FlexDirection::Column, 200.0, 500.0),
            None,
            &[c],
        );
        st.finish_flatten();
        st.compute_layout(p, Size::MAX_CONTENT, |inp, _, s| {
            compute_leaf_layout(inp, s, |_, _| Size::ZERO)
        });
        assert_eq!(st.box_layout(c).h, 130.0, "c_wrap={c_wrap:?}: C height");
    }
}
