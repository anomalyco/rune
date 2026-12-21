//! Bit-exact parity tests for W32 `rune-layout` single-pass resize:
//! - iterative, per-solve memoized `auto_height_safe` without the `depth <= 2` cap
//! - per-child 2-pass fallback in `fast_col` for `two_pass_kdef_invariant_row` children
//! - optimistic single-pass cross-axis layout (and fallback) in `fast_row`
//! - direct `frames` push and generic-flex `PushUncachedChild` debug-assert coverage

use std::cell::Cell;

use rune_layout::{ScrollCullTarget, compute_leaf_layout};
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

fn col_full() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Column);
    s.set_width(percent(1.0));
    s
}

fn shrinking_col() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Column);
    s.set_width(percent(1.0));
    s.set_flex_shrink(1.0);
    s.set_min_width(length(0.0));
    s
}

fn row_full() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(percent(1.0));
    s
}

fn fg(mut s: LayoutStyle, slow: bool) -> LayoutStyle {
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

fn md_measure(inp: LayoutInput, ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    let mut out = compute_leaf_layout(inp, st, |_, avail| {
        let Some(i) = ctx else { return Size::ZERO };
        match i {
            1 | 2 => Size::new(16.0, 16.0),
            90 => Size::new(16.0, 96.0),
            91 => Size::new(20.0, 1e-5),
            92 => Size::new(20.0, 12.0),
            _ => {
                let chars = ((i % 5) as f32 + 4.0) * 16.0;
                let w = match avail.width {
                    AvailableSpace::Definite(w) => w.max(8.0),
                    AvailableSpace::MinContent => 8.0,
                    AvailableSpace::MaxContent => chars * 8.0,
                };
                let cols = (w / 8.0).floor().max(1.0);
                let lines = (chars / cols).ceil();
                Size::new((chars * 8.0).min(w), lines * 16.0)
            }
        }
    });
    if let Some(i) = ctx {
        out.baselines.first = Some(10.0 + (i % 3) as f32);
    }
    out
}

fn check_parity_with<F>(
    label: &str,
    avail: Size<AvailableSpace>,
    measure: F,
    build: impl Fn(&mut LayoutStore, bool) -> (SlotId, Vec<SlotId>),
) where
    F: Fn(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput,
{
    let run = |slow: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let (root, slots) = build(&mut st, slow);
        st.finish_flatten();
        st.compute_layout(root, avail, &measure);
        (st, slots)
    };
    let (fast, fslots) = run(false);
    let (slow, sslots) = run(true);
    assert_tree_parity(&fast, &slow, &fslots, &sslots, label);
}

fn check_parity(
    label: &str,
    avail: Size<AvailableSpace>,
    build: impl Fn(&mut LayoutStore, bool) -> (SlotId, Vec<SlotId>),
) {
    check_parity_with(label, avail, md_measure, build);
}

fn build_quote_row(
    st: &mut LayoutStore,
    base_key: u64,
    text_ctx: u32,
    slow: bool,
) -> (SlotId, SlotId, SlotId, SlotId) {
    let mut rule_s = LayoutStyle::rune_base(FlexDirection::Row);
    rule_s.set_width(length(3.0));
    rule_s.set_height(percent(1.0));
    let rule = add_node(st, base_key + 1, 0, fg(rule_s, slow), None, &[]);
    let qtxt =
        add_node(st, base_key + 2, text_ctx, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);
    let mut drawn_s = shrinking_col();
    drawn_s.set_pad_left(12.0);
    let drawn = add_node(st, base_key + 3, 0, fg(drawn_s, slow), None, &[qtxt]);
    let qrow = add_node(st, base_key, 0, fg(row_full(), slow), None, &[rule, drawn]);
    (qrow, rule, drawn, qtxt)
}

#[test]
fn deep_markdown_tree_single_pass_and_blockquote_parity() {
    for indep in [false, true] {
        let build = |st: &mut LayoutStore, w: f32, slow: bool| {
            st.begin_commit();
            let para = add_node(
                st, 10, 100, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );

            // Bullet item: auto-height text marker + shrinking body.
            let mut bm_s = LayoutStyle::rune_base(FlexDirection::Row);
            bm_s.set_width(length(24.0));
            let bm = add_node(st, 20, 1, fg(bm_s, slow), Some(1), &[]);
            let bp = add_node(
                st, 21, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let bb = add_node(st, 22, 0, fg(shrinking_col(), slow), None, &[bp]);
            let br = add_node(st, 23, 0, fg(row_full(), slow), None, &[bm, bb]);

            // Ordered item: auto-height padded text marker + shrinking body.
            let mut om_s = LayoutStyle::rune_base(FlexDirection::Row);
            om_s.set_width(length(24.0));
            om_s.set_pad_right(4.0);
            let om = add_node(st, 30, 2, fg(om_s, slow), Some(1), &[]);
            let op = add_node(
                st, 31, 201, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let ob = add_node(st, 32, 0, fg(shrinking_col(), slow), None, &[op]);
            let mut or_s = row_full();
            or_s.set_margin_top(4.0);
            let or = add_node(st, 33, 0, fg(or_s, slow), None, &[om, ob]);

            // Task item: fixed 14x14 control with margins + shrinking body holding nested list.
            let mark = add_node(st, 40, 0, fg(fixed(FlexDirection::Row, 8.0, 8.0), slow), None, &[]);
            let mut ctrl_s = fixed(FlexDirection::Row, 14.0, 14.0);
            ctrl_s.set_margin_left(4.0);
            ctrl_s.set_margin_right(6.0);
            ctrl_s.set_margin_top(3.0);
            ctrl_s.set_border([1.0, 1.0, 1.0, 1.0]);
            let ctrl = add_node(st, 41, 0, fg(ctrl_s, slow), None, &[mark]);
            let nm = add_node(st, 42, 0, fg(fixed(FlexDirection::Row, 18.0, 16.0), slow), None, &[]);
            let np = add_node(
                st, 43, 203, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let nb = add_node(st, 44, 0, fg(shrinking_col(), slow), None, &[np]);
            let nr = add_node(st, 45, 0, fg(row_full(), slow), None, &[nm, nb]);
            let nl = add_node(st, 46, 0, fg(col_full(), slow), None, &[nr]);
            let tp = add_node(
                st, 47, 202, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let tb = add_node(st, 48, 0, fg(shrinking_col(), slow), None, &[tp, nl]);
            let mut tr_s = row_full();
            tr_s.set_margin_top(4.0);
            let tr = add_node(st, 49, 0, fg(tr_s, slow), None, &[ctrl, tb]);

            let list_col = add_node(st, 50, 0, fg(col_full(), slow), None, &[br, or, tr]);
            let chunk = add_node(st, 51, 0, fg(col_full(), slow), None, &[list_col]);
            let (qrow, rule, drawn, qtxt) = build_quote_row(st, 60, 300, slow);

            let code_body = add_node(
                st, 70, 400, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let mut cf_s = col_full();
            cf_s.set_padding_all(12.0);
            let code_frame = add_node(st, 71, 0, fg(cf_s, slow), None, &[code_body]);
            let code_group = add_node(st, 72, 0, fg(col_full(), slow), None, &[code_frame]);

            let md_root =
                add_node(st, 80, 0, fg(col_full(), slow), None, &[para, chunk, qrow, code_group]);
            let mut pad_s = col_full();
            pad_s.set_pad_left(32.0);
            pad_s.set_pad_right(32.0);
            pad_s.set_pad_top(24.0);
            pad_s.set_pad_bottom(24.0);
            let padded = add_node(st, 81, 0, fg(pad_s, slow), None, &[md_root]);

            let mut vp_s = col_full();
            vp_s.set_flex_grow(1.0);
            vp_s.set_flex_basis(length(0.0));
            vp_s.set_min_height(length(0.0));
            vp_s.set_overflow(Overflow::Visible, Overflow::Scroll);
            let viewport = add_node(st, 82, 0, fg(vp_s, slow), None, &[padded]);

            let root = add_node(st, 1, 0, fixed(FlexDirection::Column, w, 900.0), None, &[viewport]);
            st.finish_flatten();
            (
                root,
                vec![
                    root, viewport, padded, md_root, para, chunk, list_col, br, bm, bb, bp, or, om,
                    ob, op, tr, ctrl, mark, tb, tp, nl, nr, nm, nb, np, qrow, rule, drawn, qtxt,
                    code_group, code_frame, code_body,
                ],
                rule,
                drawn,
            )
        };

        let mut fast = LayoutStore::new();
        let mut slow = LayoutStore::new();
        for w in [320.0f32, 180.0, 260.0] {
            let (fr, fslots, frule, fdrawn) = build(&mut fast, w, false);
            let (sr, sslots, _, _) = build(&mut slow, w, true);
            let para_cs = Cell::new(0usize);
            let item_cs = Cell::new(0usize);
            let item_pl = Cell::new(0usize);
            let quote_cs = Cell::new(0usize);
            let meas = |inp: LayoutInput, ctx: Option<usize>, s: &LayoutStyle| {
                match (ctx, inp.run_mode) {
                    (Some(100), RunMode::ComputeSize) => para_cs.set(para_cs.get() + 1),
                    (Some(200), RunMode::ComputeSize) => item_cs.set(item_cs.get() + 1),
                    (Some(200), RunMode::PerformLayout) => item_pl.set(item_pl.get() + 1),
                    (Some(300), RunMode::ComputeSize) => quote_cs.set(quote_cs.get() + 1),
                    _ => {}
                }
                md_measure(inp, ctx, s)
            };
            if indep {
                fast.compute_layout_with_parent_independent_measure(fr, Size::MAX_CONTENT, meas);
                slow.compute_layout_with_parent_independent_measure(
                    sr, Size::MAX_CONTENT, md_measure,
                );
            } else {
                fast.compute_layout(fr, Size::MAX_CONTENT, meas);
                slow.compute_layout(sr, Size::MAX_CONTENT, md_measure);
            }
            let label = format!("deep_md indep={indep} w={w}");
            assert_tree_parity(&fast, &slow, &fslots, &sslots, &label);
            assert_eq!(para_cs.get(), 0, "{label}: para must stay single-pass");
            assert_eq!(item_cs.get(), 0, "{label}: item_body must stay single-pass");
            assert_eq!(item_pl.get(), 1, "{label}: item_body PerformLayout must run once");
            assert_eq!(quote_cs.get(), 1, "{label}: quote_row must run 2-pass once");
            assert_eq!(
                fast.box_layout(frule).h.to_bits(),
                fast.box_layout(fdrawn).h.to_bits(),
                "{label}: blockquote rule height must match drawn",
            );
        }
    }
}

#[test]
fn deep_column_nesting_with_blockquote_and_single_child_fallback() {
    for (depth, with_sibling, root_h) in [
        (8usize, false, Some(600.0f32)),
        (8, true, Some(600.0)),
        (8, true, None),
        (128, true, Some(600.0)),
    ] {
        let run = |slow: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let (qrow, rule, drawn, qtxt) = build_quote_row(&mut st, 1000, 300, slow);
            let mut slots = vec![qrow, rule, drawn, qtxt];
            let mut cur = if with_sibling {
                let p = add_node(
                    &mut st, 999, 100, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
                );
                slots.push(p);
                let wrap = add_node(&mut st, 998, 0, fg(col_full(), slow), None, &[p, qrow]);
                slots.push(wrap);
                wrap
            } else {
                qrow
            };
            for d in 0..depth {
                cur = add_node(&mut st, 2 + d as u64, 0, fg(col_full(), slow), None, &[cur]);
                slots.push(cur);
            }
            let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
            rs.set_width(length(280.0));
            if let Some(h) = root_h {
                rs.set_height(length(h));
            }
            let root = add_node(&mut st, 1, 0, rs, None, &[cur]);
            slots.push(root);
            st.finish_flatten();
            let para_cs = Cell::new(0usize);
            let quote_cs = Cell::new(0usize);
            st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
                if inp.run_mode == RunMode::ComputeSize {
                    if ctx == Some(100) {
                        para_cs.set(para_cs.get() + 1);
                    } else if ctx == Some(300) {
                        quote_cs.set(quote_cs.get() + 1);
                    }
                }
                md_measure(inp, ctx, s)
            });
            (st, slots, para_cs.get(), quote_cs.get())
        };
        let (fast, fs, p_cs, q_cs) = run(false);
        let (slow, ss, _, _) = run(true);
        let label = format!("depth={depth} sib={with_sibling} rh={root_h:?}");
        assert_tree_parity(&fast, &slow, &fs, &ss, &label);
        if with_sibling {
            assert_eq!(p_cs, 0, "{label}: sibling para must remain single-pass");
        }
        assert_eq!(q_cs, 1, "{label}: nested quote_row must run 2-pass once");
    }
}

#[test]
fn fast_row_single_pass_alignments_fallbacks_and_edge_cases() {
    // 1. AlignItems variants with body taller (single-pass hit) and marker taller (fallback).
    for align in [
        AlignItems::STRETCH,
        AlignItems::FLEX_START,
        AlignItems::CENTER,
        AlignItems::END,
        AlignItems::FLEX_END,
        AlignItems::BASELINE,
    ] {
        for (marker_ctx, body_ctx, label_sz) in [(1u32, 200u32, "body_tall"), (90, 92, "marker_tall")] {
            check_parity(&format!("align_{align:?}_{label_sz}"), Size::MAX_CONTENT, |st, slow| {
                let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
                ms.set_width(length(24.0));
                let m = add_node(st, 2, marker_ctx, fg(ms, slow), Some(1), &[]);
                let bt = add_node(
                    st, 4, body_ctx, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
                );
                let mut bs = shrinking_col();
                bs.set_align_self(Some(align));
                let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt]);
                let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                rs.set_width(length(220.0));
                rs.set_align_items(align);
                let root = add_node(st, 1, 0, rs, None, &[m, b]);
                (root, vec![root, m, b, bt])
            });
        }
    }

    // 2. Float cancellation on vertical margin: `(1e-5 + 100.0) - 100.0 != 1e-5`.
    check_parity("margin_float_cancel", Size::MAX_CONTENT, |st, slow| {
        let m = add_node(st, 2, 0, fg(fixed(FlexDirection::Row, 20.0, 4.0), slow), None, &[]);
        let bt =
            add_node(st, 4, 91, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);
        let mut bs = shrinking_col();
        bs.set_margin_top(100.0);
        let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(200.0));
        let root = add_node(st, 1, 0, rs, None, &[m, b]);
        (root, vec![root, m, b, bt])
    });

    // 3. Non-empty `oof_candidates` escaping a static candidate forces fallback; also test a
    // relative (containing-block) candidate beside a shorter or taller sibling.
    for (label, pos, sib_h) in [
        ("oof_escape_static", Position::Static, 16.0f32),
        ("oof_contained_short_sib", Position::Relative, 16.0),
        ("oof_contained_tall_sib", Position::Relative, 140.0),
    ] {
        check_parity(label, Size::MAX_CONTENT, |st, slow| {
            let m = add_node(st, 2, 1, fg(fixed(FlexDirection::Row, 20.0, sib_h), slow), None, &[]);
            let bt = add_node(
                st, 4, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let mut abs_s = fixed(FlexDirection::Row, 12.0, 12.0);
            abs_s.set_position_absolute();
            abs_s.set_inset(Rect {
                left: length(4.0),
                top: length(6.0),
                right: auto(),
                bottom: auto(),
            });
            let abs = add_node(st, 5, 0, fg(abs_s, slow), None, &[]);
            let mut bs = shrinking_col();
            bs.set_position(pos);
            let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt, abs]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(200.0));
            let root = add_node(st, 1, 0, rs, None, &[m, b]);
            (root, vec![root, m, b, bt, abs])
        });
    }

    // 4. `available_space.height = Definite(50.0)` and `MinContent` keep 2-pass and match parity.
    for avail_h in [AvailableSpace::Definite(50.0), AvailableSpace::MinContent] {
        for align in [AlignItems::STRETCH, AlignItems::FLEX_START] {
            let avail = Size::new(AvailableSpace::Definite(200.0), avail_h);
            check_parity(&format!("avail_{avail_h:?}_{align:?}"), avail, |st, slow| {
                let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
                ms.set_width(length(24.0));
                let m = add_node(st, 2, 1, fg(ms, slow), Some(1), &[]);
                let bt = add_node(
                    st, 4, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
                );
                let mut bs = shrinking_col();
                bs.set_align_self(Some(align));
                let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt]);
                let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
                rs.set_width(length(200.0));
                let root = add_node(st, 1, 0, rs, None, &[m, b]);
                (root, vec![root, m, b, bt])
            });
        }
    }

    // 5. `item_body` containing a nested `quote_row`.
    check_parity("item_body_nested_quote", Size::MAX_CONTENT, |st, slow| {
        let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
        ms.set_width(length(24.0));
        let m = add_node(st, 2, 1, fg(ms, slow), Some(1), &[]);
        let (qr, rule, drawn, qt) = build_quote_row(st, 10, 300, slow);
        let b = add_node(st, 3, 0, fg(shrinking_col(), slow), None, &[qr]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(240.0));
        let root = add_node(st, 1, 0, rs, None, &[m, b]);
        (root, vec![root, m, b, qr, rule, drawn, qt])
    });

    // 6. `single_pass_active == 0` (container first, optional hidden child, sibling second),
    // 3-child row (2 auto leaves + 1 container), and single auto leaf beside fixed sibling.
    for with_hidden in [false, true] {
        check_parity(&format!("cand_first_hid={with_hidden}"), Size::MAX_CONTENT, |st, slow| {
            let bt = add_node(
                st, 2, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let b = add_node(st, 3, 0, fg(shrinking_col(), slow), None, &[bt]);
            let mut hs = fixed(FlexDirection::Row, 50.0, 50.0);
            hs.set_display(Display::None);
            let h = add_node(st, 4, 0, hs, None, &[]);
            let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
            ms.set_width(length(24.0));
            let m = add_node(st, 5, 1, fg(ms, slow), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(220.0));
            let root = if with_hidden {
                add_node(st, 1, 0, rs, None, &[b, h, m])
            } else {
                add_node(st, 1, 0, rs, None, &[b, m])
            };
            (root, vec![root, b, bt, h, m])
        });
    }

    check_parity("three_child_row", Size::MAX_CONTENT, |st, slow| {
        let mut l0s = LayoutStyle::rune_base(FlexDirection::Row);
        l0s.set_width(length(24.0));
        let l0 = add_node(st, 2, 1, fg(l0s, slow), Some(1), &[]);
        let bt =
            add_node(st, 4, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);
        let mut bs = LayoutStyle::rune_base(FlexDirection::Column);
        bs.set_width(length(140.0));
        let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt]);
        let mut l1s = LayoutStyle::rune_base(FlexDirection::Row);
        l1s.set_width(length(24.0));
        let l1 = add_node(st, 5, 2, fg(l1s, slow), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(220.0));
        rs.set_gap(8.0, 0.0);
        let root = add_node(st, 1, 0, rs, None, &[l0, b, l1]);
        (root, vec![root, l0, b, bt, l1])
    });

    check_parity("single_auto_leaf", Size::MAX_CONTENT, |st, slow| {
        let icon = add_node(st, 2, 0, fg(fixed(FlexDirection::Row, 20.0, 20.0), slow), None, &[]);
        let mut ts = LayoutStyle::rune_base(FlexDirection::Row);
        ts.set_width(length(160.0));
        let txt = add_node(st, 3, 200, fg(ts, slow), Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(200.0));
        let root = add_node(st, 1, 0, rs, None, &[icon, txt]);
        (root, vec![root, icon, txt])
    });

    // 7. Custom measure_fn on child 0 ignoring `known.width` verifies live `cursor_x` for child 1.
    check_parity_with(
        "ignore_known_width",
        Size::MAX_CONTENT,
        |inp: LayoutInput, ctx: Option<usize>, st: &LayoutStyle| {
            if ctx == Some(77) {
                LayoutOutput::from_outer_size(Size::new(57.5, 16.0))
            } else {
                md_measure(inp, ctx, st)
            }
        },
        |st, slow| {
            let mut m0s = LayoutStyle::rune_base(FlexDirection::Row);
            m0s.set_width(length(32.0));
            let m0 = add_node(st, 2, 77, fg(m0s, slow), Some(1), &[]);
            let bt = add_node(
                st, 4, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let b = add_node(st, 3, 0, fg(shrinking_col(), slow), None, &[bt]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(200.0));
            let root = add_node(st, 1, 0, rs, None, &[m0, b]);
            (root, vec![root, m0, b, bt])
        },
    );

    // 8. `h_full()` sibling, auto vertical margin, min/max height, and negative free space.
    for (label, row_w, row_h, h_full_sib, auto_vm, min_max) in [
        ("hfull_auto", 200.0f32, None, true, false, false),
        ("hfull_fixed", 200.0, Some(80.0f32), true, false, false),
        ("auto_vm", 200.0, None, false, true, false),
        ("min_max_h", 200.0, None, false, false, true),
        ("neg_free", 60.0, None, false, false, false),
    ] {
        check_parity(label, Size::MAX_CONTENT, |st, slow| {
            let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
            ms.set_width(length(40.0));
            if h_full_sib {
                ms.set_height(percent(1.0));
            }
            let m = add_node(st, 2, 1, fg(ms, slow), Some(1), &[]);
            let bt = add_node(
                st, 4, 200, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let mut bs = shrinking_col();
            if label == "neg_free" {
                bs.set_min_width(length(80.0));
            }
            if auto_vm {
                bs.set_margin(Rect { left: length(0.0), right: length(0.0), top: auto(), bottom: auto() });
            }
            if min_max {
                bs.set_min_height(length(20.0));
                bs.set_max_height(length(40.0));
            }
            let b = add_node(st, 3, 0, fg(bs, slow), None, &[bt]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_width(length(row_w));
            if let Some(h) = row_h {
                rs.set_height(length(h));
            }
            rs.set_justify_content(JustifyContent::CENTER);
            let root = add_node(st, 1, 0, rs, None, &[m, b]);
            (root, vec![root, m, b, bt])
        });
    }
}

#[test]
fn fail_closed_containers_and_auto_height_memo_invalidation() {
    // 1. `Column` with direct `h_full()` child must fail closed (not `two_pass_kdef_invariant_row`).
    let run_col_hfull = |slow: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let p =
            add_node(&mut st, 2, 100, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[]);
        let mut hf = LayoutStyle::rune_base(FlexDirection::Row);
        hf.set_height(percent(1.0));
        let bar = add_node(&mut st, 3, 0, fg(hf, slow), None, &[]);
        let inner = add_node(&mut st, 4, 0, fg(col_full(), slow), None, &[bar]);
        let root = add_node(&mut st, 1, 0, fixed(FlexDirection::Column, 200.0, 200.0), None, &[p, inner]);
        st.finish_flatten();
        let p_cs = Cell::new(0usize);
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(100) && inp.run_mode == RunMode::ComputeSize {
                p_cs.set(p_cs.get() + 1);
            }
            md_measure(inp, ctx, s)
        });
        (st, vec![root, p, inner, bar], p_cs.get())
    };
    let (fc, fcs, p_cs) = run_col_hfull(false);
    let (sc, scs, _) = run_col_hfull(true);
    assert_tree_parity(&fc, &sc, &fcs, &scs, "col_hfull");
    assert!(p_cs >= 1, "Column with h_full() must keep outer col on generic flex");

    // 2. Rows with aspect_ratio, Baseline, Wrap, RowReverse, or scroll_cull_targets fail closed.
    for kind in ["aspect", "baseline", "wrap", "row_reverse", "cull_target"] {
        let run = |slow: bool| {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let p = add_node(
                &mut st, 2, 100, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let mut rule_s = LayoutStyle::rune_base(FlexDirection::Row);
            rule_s.set_width(length(3.0));
            rule_s.set_height(percent(1.0));
            let rule = add_node(&mut st, 3, 0, fg(rule_s, slow), None, &[]);
            let qt = add_node(
                &mut st, 4, 300, fg(LayoutStyle::rune_base(FlexDirection::Row), slow), Some(1), &[],
            );
            let drawn = add_node(&mut st, 5, 0, fg(shrinking_col(), slow), None, &[qt]);
            let mut qrs = row_full();
            match kind {
                "aspect" => qrs.set_aspect_ratio(Some(2.0)),
                "baseline" => qrs.set_align_items(AlignItems::BASELINE),
                "wrap" => qrs.set_flex_wrap(FlexWrap::Wrap),
                "row_reverse" => qrs.set_flex_direction(FlexDirection::RowReverse),
                _ => {}
            }
            let qr = add_node(&mut st, 6, 0, fg(qrs, slow), None, &[rule, drawn]);
            let root =
                add_node(&mut st, 1, 0, fixed(FlexDirection::Column, 240.0, 300.0), None, &[p, qr]);
            st.finish_flatten();
            if kind == "cull_target" {
                st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
                    qr, qr, 0.0, 1.0, false, vec![],
                )]);
            }
            let p_cs = Cell::new(0usize);
            st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
                if ctx == Some(100) && inp.run_mode == RunMode::ComputeSize {
                    p_cs.set(p_cs.get() + 1);
                }
                md_measure(inp, ctx, s)
            });
            (st, vec![root, p, qr, rule, drawn, qt], p_cs.get())
        };
        let (f, fs, pcs) = run(false);
        let (s, ss, _) = run(true);
        assert_tree_parity(&f, &s, &fs, &ss, &format!("fail_closed_{kind}"));
        assert!(pcs >= 1, "fail_closed_{kind}: must bail outer col to generic flex");
    }

    // 3. Per-solve memo invalidation across style mutations + scratch trim release.
    let mut fast = LayoutStore::new();
    let mut slow = LayoutStore::new();
    for (step, (w, mode, expect_single)) in [
        (220.0f32, 0u8, true),
        (224.0, 1, false),
        (228.0, 2, false),
        (232.0, 0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let build = |st: &mut LayoutStore, is_slow: bool| {
            st.begin_commit();
            let p = add_node(
                st, 2, 100, fg(LayoutStyle::rune_base(FlexDirection::Row), is_slow), Some(1), &[],
            );
            let mut cs = LayoutStyle::rune_base(FlexDirection::Row);
            match mode {
                0 => cs.set_height(length(20.0)),
                1 => cs.set_height(percent(1.0)),
                _ => cs.set_flex_grow(1.0),
            }
            let child = add_node(st, 3, 0, fg(cs, is_slow), None, &[]);
            let inner = add_node(st, 4, 0, fg(col_full(), is_slow), None, &[child]);
            let root =
                add_node(st, 1, 0, fixed(FlexDirection::Column, w, 200.0), None, &[p, inner]);
            st.finish_flatten();
            (root, vec![root, p, inner, child])
        };
        let (fr, fs) = build(&mut fast, false);
        let (sr, ss) = build(&mut slow, true);
        let p_cs = Cell::new(0usize);
        fast.compute_layout(fr, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(100) && inp.run_mode == RunMode::ComputeSize {
                p_cs.set(p_cs.get() + 1);
            }
            md_measure(inp, ctx, s)
        });
        slow.compute_layout(sr, Size::MAX_CONTENT, md_measure);
        assert_tree_parity(&fast, &slow, &fs, &ss, &format!("memo_step_{step}"));
        if expect_single {
            assert_eq!(p_cs.get(), 0, "step {step}: expected single-pass fast_col");
        } else {
            assert!(p_cs.get() >= 1, "step {step}: stale memo must be cleared across solves");
        }
    }
    fast.trim_in_place(false);
    fast.trim_in_place(true);
    assert_eq!(fast.storage_stats().cold_aux_bytes, 0, "idle trim must release scratch buffers");
}
