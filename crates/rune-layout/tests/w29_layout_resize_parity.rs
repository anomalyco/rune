//! Bit-exact parity tests for W29 `rune-layout` resize fast paths:
//! - closed-form 2-child overflowing single-shrink `fast_row` (auto-cross & fixed-cross)
//! - bounded (`depth <= 2`) `auto_height_child_safe` relaxation for `PerformLayout` nested lists
//! - `StepOutcome::PushUncachedChild` duplicate `try_eval_immediate` skip (debug assertions)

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

fn force_generic(mut s: LayoutStyle, slow: bool) -> LayoutStyle {
    if slow {
        s.set_order(1);
    }
    s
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
        assert_eq!(
            fast.first_baseline(fs).map(f32::to_bits),
            slow.first_baseline(ss).map(f32::to_bits),
            "{label}[{i}] baseline",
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
    let (fast, fslots) = run(false);
    let (slow, sslots) = run(true);
    assert_tree_parity(&fast, &slow, &fslots, &sslots, label);
}

#[test]
fn fast_row_two_child_single_shrink_auto_and_fixed_cross_parity() {
    for swap in [false, true] {
        for fixed_h in [None, Some(48.0f32)] {
            for (row_w, pad_l, gap, min_w, max_w, pad_s, border_s, ml_s, mr_s, ml_o) in [
                (240.0f32, 0.0f32, 0.0f32, 0.0f32, None, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32),
                (100.1, 30.2, 0.0, 0.0, None, 0.0, 0.0, 0.0, 0.0, 0.0),
                (220.0, 6.0, 8.0, 0.0, None, 6.0, 2.0, 4.0, 3.0, 5.0),
                (200.0, 0.0, 4.0, 190.0, None, 0.0, 0.0, 0.0, 0.0, 0.0),
                (400.0, 0.0, 0.0, 0.0, Some(380.0), 4.0, 1.0, 2.0, 2.0, 1.0),
                (40.0, 0.0, 0.0, 12.0, None, 6.0, 0.0, 0.0, 0.0, 0.0),
                (40.0, 0.0, 0.0, 0.0, None, 6.0, 0.0, 0.0, 0.0, 0.0),
                (20.0, 0.0, 8.0, 0.0, None, 0.0, 0.0, 0.0, 0.0, 0.0),
                (200.0, 0.0, 0.0, 0.0, Some(4.0), 8.0, 2.0, 0.0, 0.0, 0.0),
                (200.0, 0.0, 0.0, 0.0, None, 0.0, 0.0, -4.0, 0.0, 0.0),
            ] {
                let label = format!(
                    "swap={swap} fh={fixed_h:?} rw={row_w} pl={pad_l} g={gap} mn={min_w} mx={max_w:?} ps={pad_s} bs={border_s} mls={ml_s}"
                );
                check_parity(&label, Size::MAX_CONTENT, |st, slow| {
                    let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
                    ms.set_width(length(32.0));
                    ms.set_margin_left(ml_o);
                    let marker = add_node(st, 2, 1, force_generic(ms, slow), Some(1), &[]);

                    let text = add_node(st, 4, 6, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
                    let mut bs = LayoutStyle::rune_base(FlexDirection::Column);
                    bs.set_width(percent(1.0));
                    bs.set_flex_shrink(1.0);
                    bs.set_min_width(length(min_w));
                    if let Some(mx) = max_w {
                        bs.set_max_width(length(mx));
                    }
                    bs.set_padding_all(pad_s);
                    bs.set_border([border_s, border_s, border_s, border_s]);
                    bs.set_margin_left(ml_s);
                    bs.set_margin_right(mr_s);
                    let body = add_node(st, 3, 0, force_generic(bs, slow), None, &[text]);

                    let mut hid_s = fixed(FlexDirection::Row, 500.0, 500.0);
                    hid_s.set_display(Display::None);
                    let hid = add_node(st, 5, 0, hid_s, None, &[]);

                    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                    rs.set_width(length(row_w));
                    if let Some(h) = fixed_h {
                        rs.set_height(length(h));
                    }
                    rs.set_pad_left(pad_l);
                    rs.set_gap(gap, 0.0);
                    let kids = if swap { [body, hid, marker] } else { [marker, hid, body] };
                    let root = add_node(st, 1, 0, rs, None, &kids);
                    (root, vec![root, marker, body, text, hid])
                });
            }
        }
    }
}

#[test]
fn fast_row_single_shrink_guards_and_negative_free_space_parity() {
    // fs_s < 1.0 must fall back to generic flex and match bit-for-bit.
    for fs in [0.25f32, 0.5, 0.99, 1.0, 2.5] {
        check_parity(&format!("fs={fs}"), Size::MAX_CONTENT, |st, slow| {
            let mut a = fixed(FlexDirection::Row, 40.0, 20.0);
            a.set_flex_shrink(0.0);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(percent(1.0));
            b.set_flex_shrink(fs);
            b.set_min_width(length(0.0));
            let ka = add_node(st, 2, 1, force_generic(a, slow), Some(1), &[]);
            let kb = add_node(st, 3, 5, force_generic(b, slow), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(160.0));
            let root = add_node(st, 1, 0, rs, None, &[ka, kb]);
            (root, vec![root, ka, kb])
        });
    }

    // Negative free space across justify_content modes (clamped at min_w > 0 and at 0.0).
    for jc in [
        JustifyContent::START,
        JustifyContent::CENTER,
        JustifyContent::FLEX_END,
        JustifyContent::SPACE_BETWEEN,
        JustifyContent::SPACE_AROUND,
        JustifyContent::SPACE_EVENLY,
    ] {
        for (row_w, min_w) in [(24.0f32, 0.0f32), (80.0, 70.0)] {
            check_parity(&format!("neg_{jc:?}_{row_w}_{min_w}"), Size::MAX_CONTENT, |st, slow| {
                let a = fixed(FlexDirection::Row, 40.0, 18.0);
                let mut b = fixed(FlexDirection::Row, 100.0, 18.0);
                b.set_flex_shrink(1.0);
                b.set_min_width(length(min_w));
                let ka = add_node(st, 2, 1, force_generic(a, slow), None, &[]);
                let kb = add_node(st, 3, 2, force_generic(b, slow), None, &[]);
                let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                rs.set_width(length(row_w));
                rs.set_gap(6.0, 0.0);
                rs.set_justify_content(jc);
                let root = add_node(st, 1, 0, rs, None, &[ka, kb]);
                (root, vec![root, ka, kb])
            });
        }
    }

    // ContentBox, min_w > size.width, RTL, Baseline, Scroll container, and extreme coords.
    check_parity("content_box", Size::MAX_CONTENT, |st, slow| {
        let mut a = fixed(FlexDirection::Row, 32.0, 20.0);
        a.set_box_sizing(BoxSizing::ContentBox);
        a.set_padding_all(4.0);
        let mut b = LayoutStyle::rune_base(FlexDirection::Row);
        b.set_width(percent(1.0));
        b.set_flex_shrink(1.0);
        b.set_min_width(length(10.0));
        b.set_box_sizing(BoxSizing::ContentBox);
        b.set_padding_all(6.0);
        b.set_border([2.0, 2.0, 2.0, 2.0]);
        let ka = add_node(st, 2, 1, force_generic(a, slow), Some(1), &[]);
        let kb = add_node(st, 3, 4, force_generic(b, slow), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(160.0));
        let root = add_node(st, 1, 0, rs, None, &[ka, kb]);
        (root, vec![root, ka, kb])
    });

    for (label, rtl, baseline, scroll, min_gt_sz, extreme) in [
        ("rtl", true, false, false, false, false),
        ("baseline", false, true, false, false, false),
        ("scroll", false, false, true, false, false),
        ("min_gt_sz", false, false, false, true, false),
        ("extreme", false, false, false, false, true),
    ] {
        check_parity(label, Size::MAX_CONTENT, |st, slow| {
            let mut a = fixed(FlexDirection::Row, if extreme { f32::MAX * 0.25 } else { 32.0 }, 20.0);
            let mut b = LayoutStyle::rune_base(FlexDirection::Row);
            b.set_width(if min_gt_sz { length(20.0) } else { percent(1.0) });
            b.set_flex_shrink(1.0);
            b.set_min_width(length(if min_gt_sz { 120.0 } else { 0.0 }));
            if baseline {
                a.set_align_self(Some(AlignItems::BASELINE));
                b.set_align_self(Some(AlignItems::BASELINE));
            }
            let ka = add_node(st, 2, 1, force_generic(a, slow), Some(1), &[]);
            let kb = add_node(st, 3, 5, force_generic(b, slow), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(if extreme { f32::MAX * 0.5 } else { 120.0 }));
            if rtl {
                rs.set_direction(Direction::Rtl);
            }
            if scroll {
                rs.set_overflow(Overflow::Scroll, Overflow::Scroll);
                rs.set_scrollbar_width(10.0);
            }
            let root = add_node(st, 1, 0, rs, None, &[ka, kb]);
            (root, vec![root, ka, kb])
        });
    }
}

#[test]
fn blockquote_h_full_and_nested_list_perform_layout_parity() {
    // Blockquote rule (`h_full()`) stays two-pass per child while keeping the outer col and
    // sibling paragraph on single-pass `fast_col` with bit-exact generic-flex parity.
    for def_h in [None, Some(300.0f32)] {
        let run = |slow: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let para = add_node(&mut st, 10, 100, force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);
            let mut rule_s = LayoutStyle::rune_base(FlexDirection::Row);
            rule_s.set_width(length(3.0));
            rule_s.set_height(percent(1.0));
            let rule = add_node(&mut st, 11, 0, force_generic(rule_s, slow), None, &[]);
            let qtxt = add_node(&mut st, 12, 6, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut drawn_s = LayoutStyle::rune_base(FlexDirection::Column);
            drawn_s.set_width(percent(1.0));
            drawn_s.set_flex_shrink(1.0);
            drawn_s.set_min_width(length(0.0));
            drawn_s.set_pad_left(12.0);
            let drawn = add_node(&mut st, 13, 0, force_generic(drawn_s, slow), None, &[qtxt]);
            let mut qrow_s = LayoutStyle::rune_base(FlexDirection::Row);
            qrow_s.set_width(percent(1.0));
            let qrow = add_node(&mut st, 14, 0, force_generic(qrow_s, slow), None, &[rule, drawn]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(240.0));
            if let Some(h) = def_h {
                rs.set_height(length(h));
            }
            let root = add_node(&mut st, 1, 0, rs, None, &[para, qrow]);
            st.finish_flatten();
            let para_cs = Cell::new(0usize);
            let qrow_cs = Cell::new(0usize);
            st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
                if inp.run_mode == RunMode::ComputeSize {
                    if ctx == Some(100) {
                        para_cs.set(para_cs.get() + 1);
                    } else if ctx == Some(6) {
                        qrow_cs.set(qrow_cs.get() + 1);
                    }
                }
                wrap_measure(inp, ctx, s)
            });
            (st, vec![root, para, qrow, rule, drawn, qtxt], para_cs.get(), qrow_cs.get())
        };
        let (fast, fs, f_cs, q_cs) = run(false);
        let (slow, ss, _, _) = run(true);
        assert_tree_parity(&fast, &slow, &fs, &ss, &format!("blockquote def_h={def_h:?}"));
        assert_eq!(f_cs, 0, "def_h={def_h:?}: sibling para must stay single-pass in fast_col");
        assert!(q_cs >= 1, "def_h={def_h:?}: blockquote row child must stay two-pass");
        assert_eq!(
            fast.box_layout(fs[3]).h.to_bits(),
            fast.box_layout(fs[4]).h.to_bits(),
            "def_h={def_h:?}: blockquote rule.h must match drawn.h",
        );
    }

    // Nested Markdown-style list under definite parent height enters single-pass fast_col and
    // matches generic flex bit-for-bit across resizes (exercising PushUncachedChild asserts).
    for (root_h, indep) in [(Some(400.0f32), false), (Some(80.0), true), (None, true)] {
        let build = |st: &mut LayoutStore, w: f32, slow: bool| {
            st.begin_commit();
            let para = add_node(st, 10, 100, force_generic(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);

            // Unordered item: marker box (Length height) containing disc + shrinking body.
            let disc = add_node(st, 20, 0, fixed(FlexDirection::Row, 6.0, 6.0), None, &[]);
            let m0 = add_node(st, 21, 0, force_generic(fixed(FlexDirection::Row, 24.0, 20.0), slow), None, &[disc]);
            let t0 = add_node(st, 22, 6, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut b0s = LayoutStyle::rune_base(FlexDirection::Column);
            b0s.set_width(percent(1.0));
            b0s.set_flex_shrink(1.0);
            b0s.set_min_width(length(0.0));
            let b0 = add_node(st, 23, 0, force_generic(b0s, slow), None, &[t0]);
            let mut r0s = LayoutStyle::rune_base(FlexDirection::Row);
            r0s.set_width(percent(1.0));
            let r0 = add_node(st, 24, 0, force_generic(r0s, slow), None, &[m0, b0]);

            // Ordered item: auto-height padded text marker + shrinking body.
            let mut m1s = LayoutStyle::rune_base(FlexDirection::Row);
            m1s.set_width(length(24.0));
            m1s.set_pad_right(4.0);
            let m1 = add_node(st, 30, 1, force_generic(m1s, slow), Some(1), &[]);
            let t1 = add_node(st, 31, 5, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut b1s = LayoutStyle::rune_base(FlexDirection::Column);
            b1s.set_width(percent(1.0));
            b1s.set_flex_shrink(1.0);
            b1s.set_min_width(length(0.0));
            let b1 = add_node(st, 32, 0, force_generic(b1s, slow), None, &[t1]);
            let mut r1s = LayoutStyle::rune_base(FlexDirection::Row);
            r1s.set_width(percent(1.0));
            r1s.set_margin_top(4.0);
            let r1 = add_node(st, 33, 0, force_generic(r1s, slow), None, &[m1, b1]);

            // Task item: bordered control with margins + nested list inside body.
            let mark = add_node(st, 40, 0, fixed(FlexDirection::Row, 8.0, 8.0), None, &[]);
            let mut ctrl_s = fixed(FlexDirection::Row, 14.0, 14.0);
            ctrl_s.set_margin_left(4.0);
            ctrl_s.set_margin_right(6.0);
            ctrl_s.set_margin_top(3.0);
            ctrl_s.set_border([1.0, 1.0, 1.0, 1.0]);
            let ctrl = add_node(st, 41, 0, force_generic(ctrl_s, slow), None, &[mark]);
            let nm = add_node(st, 42, 0, force_generic(fixed(FlexDirection::Row, 18.0, 16.0), slow), None, &[]);
            let nt = add_node(st, 43, 4, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut nbs = LayoutStyle::rune_base(FlexDirection::Column);
            nbs.set_width(percent(1.0));
            nbs.set_flex_shrink(1.0);
            nbs.set_min_width(length(0.0));
            let nb = add_node(st, 44, 0, force_generic(nbs, slow), None, &[nt]);
            let mut nrs = LayoutStyle::rune_base(FlexDirection::Row);
            nrs.set_width(percent(1.0));
            let nr = add_node(st, 45, 0, force_generic(nrs, slow), None, &[nm, nb]);
            let mut nls = LayoutStyle::rune_base(FlexDirection::Column);
            nls.set_width(percent(1.0));
            let nl = add_node(st, 46, 0, force_generic(nls, slow), None, &[nr]);
            let t2 = add_node(st, 47, 3, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut b2s = LayoutStyle::rune_base(FlexDirection::Column);
            b2s.set_width(percent(1.0));
            b2s.set_flex_shrink(1.0);
            b2s.set_min_width(length(0.0));
            let b2 = add_node(st, 48, 0, force_generic(b2s, slow), None, &[t2, nl]);
            let mut r2s = LayoutStyle::rune_base(FlexDirection::Row);
            r2s.set_width(percent(1.0));
            r2s.set_margin_top(4.0);
            let r2 = add_node(st, 49, 0, force_generic(r2s, slow), None, &[ctrl, b2]);

            let mut lcs = LayoutStyle::rune_base(FlexDirection::Column);
            lcs.set_width(percent(1.0));
            let list_col = add_node(st, 50, 0, force_generic(lcs, slow), None, &[r0, r1, r2]);

            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(w));
            if let Some(h) = root_h {
                rs.set_height(length(h));
            }
            let root = add_node(st, 1, 0, rs, None, &[para, list_col]);
            st.finish_flatten();
            (root, vec![root, para, list_col, r0, m0, disc, b0, t0, r1, m1, b1, t1, r2, ctrl, mark, b2, t2, nl, nr, nm, nb, nt])
        };

        let mut fast = LayoutStore::new();
        let mut slow = LayoutStore::new();
        for w in [320.0f32, 180.0, 260.0] {
            let (fr, fslots) = build(&mut fast, w, false);
            let (sr, sslots) = build(&mut slow, w, true);
            let para_cs = Cell::new(0usize);
            let meas = |inp: LayoutInput, ctx: Option<usize>, s: &LayoutStyle| {
                if ctx == Some(100) && inp.run_mode == RunMode::ComputeSize {
                    para_cs.set(para_cs.get() + 1);
                }
                wrap_measure(inp, ctx, s)
            };
            if indep {
                fast.compute_layout_with_parent_independent_measure(fr, Size::MAX_CONTENT, meas);
                slow.compute_layout_with_parent_independent_measure(sr, Size::MAX_CONTENT, wrap_measure);
            } else {
                fast.compute_layout(fr, Size::MAX_CONTENT, meas);
                slow.compute_layout(sr, Size::MAX_CONTENT, wrap_measure);
            }
            assert_eq!(para_cs.get(), 0, "root_h={root_h:?} w={w}: expected single-pass fast_col");
            assert_tree_parity(&fast, &slow, &fslots, &sslots, &format!("nested_list rh={root_h:?} indep={indep} w={w}"));
        }
    }

    // Explicit flex_basis with auto width and auto min_width triggers MinContent width probe in
    // generic flex (observing stretched cross height); must fail closed and match bit-for-bit.
    for def_h in [None, Some(200.0f32)] {
        check_parity(&format!("row_fb_auto_w_defh={def_h:?}"), Size::MAX_CONTENT, |st, slow| {
            let tall = add_node(st, 10, 0, force_generic(fixed(FlexDirection::Row, 40.0, 60.0), slow), None, &[]);
            let mut fbs = LayoutStyle::rune_base(FlexDirection::Row);
            fbs.set_flex_basis(length(80.0));
            let fb = add_node(st, 11, 5, force_generic(fbs, slow), Some(1), &[]);
            let mut r = LayoutStyle::rune_base(FlexDirection::Row);
            r.set_width(percent(1.0));
            let row = add_node(st, 12, 0, force_generic(r, slow), None, &[tall, fb]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(160.0));
            if let Some(h) = def_h {
                rs.set_height(length(h));
            }
            let root = add_node(st, 1, 0, rs, None, &[row]);
            (root, vec![root, row, tall, fb])
        });
    }
}
