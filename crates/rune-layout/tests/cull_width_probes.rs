//! Parity and measure-count tests for skipping dead `HypCross` probes and answering `Vertical`
//! `ComputeSize` probes on culled columns with `known_dimensions.width == None` (#9214).

use rune_layout::prelude::*;
use rune_layout::{ScrollCullTarget, compute_leaf_layout};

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

fn assert_box_eq(a: BoxLayout, b: BoxLayout, label: &str) {
    assert_eq!(a.x.to_bits(), b.x.to_bits(), "{label}: x mismatch ({} vs {})", a.x, b.x);
    assert_eq!(a.y.to_bits(), b.y.to_bits(), "{label}: y mismatch ({} vs {})", a.y, b.y);
    assert_eq!(a.w.to_bits(), b.w.to_bits(), "{label}: w mismatch ({} vs {})", a.w, b.w);
    assert_eq!(a.h.to_bits(), b.h.to_bits(), "{label}: h mismatch ({} vs {})", a.h, b.h);
}

struct ScrollScene {
    st: LayoutStore,
    root: SlotId,
    scroll: SlotId,
    list: SlotId,
    rows: Vec<SlotId>,
    leaves: Vec<SlotId>,
}

fn build_w_full_scroll_scene(
    count: u32,
    row_h: f32,
    gap: f32,
    auto_basis_scroll: bool,
    mut list_mut: impl FnMut(&mut LayoutStyle),
    mut row0_mut: impl FnMut(&mut LayoutStyle),
) -> ScrollScene {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::with_capacity(count as usize);
    let mut leaves = Vec::with_capacity(count as usize);
    for i in 0..count {
        let leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        let leaf = add_node(&mut st, 10_000 + i as u64, 1_000 + i, leaf_s, Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_height(length(row_h));
        if i == 0 {
            row0_mut(&mut rs);
        }
        let row = add_node(&mut st, 1_000 + i as u64, 10 + i, rs, None, &[leaf]);
        leaves.push(leaf);
        rows.push(row);
    }
    let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
    ls.set_width(percent(1.0));
    ls.set_gap(0.0, gap);
    list_mut(&mut ls);
    let list = add_node(&mut st, 3, 2, ls, None, &rows);

    let mut sc = LayoutStyle::rune_base(FlexDirection::Column);
    if auto_basis_scroll {
        sc.set_flex_grow(1.0);
        sc.set_flex_shrink(1.0);
    } else {
        sc.set_grow(1.0);
    }
    sc.set_overflow(Overflow::Clip, Overflow::Scroll);
    let scroll = add_node(&mut st, 2, 1, sc, None, &[list]);

    let mut rt = LayoutStyle::rune_base(FlexDirection::Column);
    rt.set_size(Size::new(length(440.0), length(956.0)));
    let root = add_node(&mut st, 1, 0, rt, None, &[scroll]);
    st.finish_flatten();
    ScrollScene { st, root, scroll, list, rows, leaves }
}

fn run_scene(sc: &mut ScrollScene, count: u32, arm_cull: bool) -> (usize, usize) {
    if arm_cull {
        sc.st.set_scroll_cull_targets(vec![ScrollCullTarget::new(
            sc.list, sc.scroll, 0.0, 1.0, false, vec![],
        )]);
    } else {
        sc.st.clear_scroll_cull_targets();
    }
    let mut measures = 0usize;
    let mut touched = vec![false; count as usize];
    let lo = 1_000usize;
    let hi = lo + count as usize;
    sc.st.compute_layout(sc.root, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx
            && (lo..hi).contains(&c)
        {
            measures += 1;
            touched[c - lo] = true;
            let w = 120.0 + ((c - lo) % 7) as f32 * 10.0;
            return compute_leaf_layout(inp, s, |_, _| Size::new(w, 18.0));
        }
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    let distinct = touched.into_iter().filter(|&b| b).count();
    (measures, distinct)
}

#[test]
fn w_full_culled_list_skips_offscreen_measures_on_mount_rest_and_repeat_dirty() {
    const COUNT: u32 = 256;
    for auto_basis_scroll in [false, true] {
        let mut culled = build_w_full_scroll_scene(COUNT, 56.0, 4.0, auto_basis_scroll, |_| {}, |_| {});
        let mut plain = build_w_full_scroll_scene(COUNT, 56.0, 4.0, auto_basis_scroll, |_| {}, |_| {});

        let (mount_total, mount_distinct) = run_scene(&mut culled, COUNT, true);
        let (plain_total, plain_distinct) = run_scene(&mut plain, COUNT, false);
        assert_eq!(plain_distinct, COUNT as usize);
        assert!(plain_total >= COUNT as usize);
        assert!(
            mount_distinct <= 40 && mount_total < plain_total / 2,
            "auto_basis={auto_basis_scroll}: mount must only measure active rows, got total={mount_total} distinct={mount_distinct} (plain={plain_total})"
        );
        let res = culled.st.scroll_cull_targets()[0].result.expect("mount cull must run");
        assert!(res.culled_count > 180, "expected >180 culled rows, got {}", res.culled_count);
        assert_box_eq(culled.st.box_layout(culled.list), plain.st.box_layout(plain.list), "mount list");
        for i in 0..COUNT as usize {
            assert_box_eq(
                culled.st.box_layout(culled.rows[i]),
                plain.st.box_layout(plain.rows[i]),
                &format!("mount row {i}"),
            );
        }

        // Simulate idle rest (`defer_idle_eager_scroll_overscan`): drop non-visible row caches and
        // mark `list` dirty with ancestors, then re-solve.
        for i in 20..COUNT as usize {
            culled.st.clear_slot_cache(culled.rows[i]);
            culled.st.clear_slot_cache(culled.leaves[i]);
        }
        culled.st.mark_dirty_and_ancestors(culled.list, [culled.scroll, culled.root]);
        let (rest_total, rest_distinct) = run_scene(&mut culled, COUNT, true);
        assert!(
            rest_distinct <= 40 && rest_total < plain_total / 2,
            "auto_basis={auto_basis_scroll}: post-rest must only measure active rows, got total={rest_total} distinct={rest_distinct}"
        );
        let res = culled.st.scroll_cull_targets()[0].result.expect("post-rest cull must run");
        assert!(res.culled_count > 180);

        // Repeated warm dirty commits must stay O(active) even though `clear_culled_subtree_cache`
        // wipes culled rows' slot caches each pass.
        for iter in 0..3 {
            culled.st.mark_dirty_and_ancestors(culled.list, [culled.scroll, culled.root]);
            let (m_total, m_distinct) = run_scene(&mut culled, COUNT, true);
            assert!(
                m_distinct <= 40 && m_total < plain_total / 2,
                "auto_basis={auto_basis_scroll} iter={iter}: repeat dirty must stay O(active), got total={m_total} distinct={m_distinct}"
            );
        }
    }
}

#[test]
fn culled_vertical_probe_fail_closed_cases_and_auto_width_cache_isolation() {
    const COUNT: u32 = 128;

    // 1. Fail-closed counterexamples match unculled layout bit-for-bit.
    let cases: [(&str, bool, fn(&mut LayoutStyle), fn(&mut LayoutStyle)); 7] = [
        ("pct_pad", false, |ls| {
            let mut raw = ls.to_style();
            raw.padding.top = percent(0.05);
            *ls = LayoutStyle::from_style(raw);
        }, |_| {}),
        ("pct_gap", true, |ls| ls.set_gap_size(Size { width: length(0.0), height: percent(0.05) }), |_| {}),
        ("pct_margin", false, |_| {}, |rs| {
            rs.set_margin(Rect { left: length(0.0), right: length(0.0), top: percent(0.05), bottom: length(0.0) });
        }),
        ("aspect_ratio", true, |_| {}, |rs| rs.set_aspect_ratio(Some(2.0))),
        ("display_none", true, |_| {}, |rs| rs.set_display(Display::None)),
        ("position_abs", true, |_| {}, |rs| rs.set_position(Position::Absolute)),
        ("auto_height", true, |_| {}, |rs| rs.set_height(auto())),
    ];
    for (name, expect_none_perform, list_mut, row0_mut) in cases {
        let mut culled = build_w_full_scroll_scene(COUNT, 20.0, 4.0, false, list_mut, row0_mut);
        let mut plain = build_w_full_scroll_scene(COUNT, 20.0, 4.0, false, list_mut, row0_mut);
        run_scene(&mut culled, COUNT, true);
        run_scene(&mut plain, COUNT, false);
        if expect_none_perform {
            assert!(
                culled.st.scroll_cull_targets()[0].result.is_none(),
                "{name}: PerformLayout must fail closed"
            );
        }
        assert_box_eq(culled.st.box_layout(culled.list), plain.st.box_layout(plain.list), &format!("{name} list"));
        for i in 0..COUNT as usize {
            assert_box_eq(
                culled.st.box_layout(culled.rows[i]),
                plain.st.box_layout(plain.rows[i]),
                &format!("{name} row {i}"),
            );
        }
    }

    // 2. Auto-width wrapper: a Vertical ComputeSize probe returning `width: 0.0` must never poison
    //    the subsequent Horizontal/Both probe in `CompactCache`.
    let build_auto = |arm_cull: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut rows = Vec::with_capacity(COUNT as usize);
        for i in 0..COUNT {
            let leaf = add_node(&mut st, 10_000 + i as u64, 1_000 + i, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_height(length(20.0));
            rows.push(add_node(&mut st, 1_000 + i as u64, 10 + i, rs, None, &[leaf]));
        }
        let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
        ls.set_width(percent(1.0));
        ls.set_gap(0.0, 4.0);
        let list = add_node(&mut st, 3, 2, ls, None, &rows);
        let mut sc = LayoutStyle::rune_base(FlexDirection::Column);
        sc.set_align_self(Some(AlignSelf::START));
        sc.set_height(length(200.0));
        sc.set_overflow(Overflow::Clip, Overflow::Scroll);
        let scroll = add_node(&mut st, 2, 1, sc, None, &[list]);
        let mut rt = LayoutStyle::rune_base(FlexDirection::Column);
        rt.set_height(length(200.0));
        let root = add_node(&mut st, 1, 0, rt, None, &[scroll]);
        st.finish_flatten();
        if arm_cull {
            st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, scroll, 0.0, 1.0, false, vec![])]);
        }
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let sz = if ctx.is_some_and(|c| (1_000..1_000 + COUNT as usize).contains(&c)) {
                Size::new(137.0, 14.0)
            } else {
                Size::ZERO
            };
            compute_leaf_layout(inp, s, |_, _| sz)
        });
        (st.box_layout(list), st.box_layout(scroll))
    };
    let (cl, cs) = build_auto(true);
    let (pl, ps) = build_auto(false);
    assert_eq!(cl.w, 137.0, "Vertical probe width: 0.0 must not poison Horizontal width");
    assert_box_eq(cl, pl, "auto-width list");
    assert_box_eq(cs, ps, "auto-width scroll");
}

#[test]
fn vertical_probe_min_max_height_and_negative_margin_match_unculled_flex() {
    const COUNT: u32 = 64;
    let run_case = |arm_cull: bool,
                    vp_h: f32,
                    sib_spec: Option<(f32, f32, f32)>,
                    list_mut: fn(&mut LayoutStyle),
                    row0_mut: fn(&mut LayoutStyle)| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut rows = Vec::with_capacity(COUNT as usize);
        for i in 0..COUNT {
            let leaf = add_node(
                &mut st,
                10_000 + i as u64,
                1_000 + i,
                LayoutStyle::rune_base(FlexDirection::Row),
                Some(1),
                &[],
            );
            let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
            rs.set_height(length(20.0));
            if i == 0 {
                row0_mut(&mut rs);
            }
            rows.push(add_node(&mut st, 1_000 + i as u64, 10 + i, rs, None, &[leaf]));
        }
        let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
        ls.set_align_self(Some(AlignSelf::START));
        list_mut(&mut ls);
        let list = add_node(&mut st, 2, 1, ls, None, &rows);

        let mut vp_kids = vec![list];
        let sib = sib_spec.map(|(h, grow, shrink)| {
            let mut ss = LayoutStyle::rune_base(FlexDirection::Row);
            ss.set_size(Size::new(length(100.0), length(h)));
            ss.set_flex_grow(grow);
            ss.set_flex_shrink(shrink);
            let s = add_node(&mut st, 3, 2, ss, None, &[]);
            vp_kids.push(s);
            s
        });
        let mut vps = LayoutStyle::rune_base(FlexDirection::Column);
        vps.set_size(Size::new(length(500.0), length(vp_h)));
        vps.set_overflow(Overflow::Visible, Overflow::Scroll);
        let vp = add_node(&mut st, 1, 0, vps, None, &vp_kids);
        st.finish_flatten();

        if arm_cull {
            st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, vp, 0.0, 1.0, false, vec![])]);
        }
        st.compute_layout(vp, Size::MAX_CONTENT, |inp, ctx, s| {
            let sz = if ctx.is_some_and(|c| (1_000..1_000 + COUNT as usize).contains(&c)) {
                Size::new(137.0, 14.0)
            } else {
                Size::ZERO
            };
            compute_leaf_layout(inp, s, |_, _| sz)
        });
        let list_box = st.box_layout(list);
        let sib_box = sib.map(|s| st.box_layout(s));
        let row_boxes: Vec<BoxLayout> = rows.iter().map(|&r| st.box_layout(r)).collect();
        let culled = arm_cull && st.scroll_cull_targets()[0].result.is_some();
        (list_box, sib_box, row_boxes, culled)
    };

    // 1. Container `min-height: 2000px` with 64 x 20px rows (1280px) under `ContentSize` probe:
    //    must fail closed and match general flex (`basis = 2000`, not `1280`).
    let (cl, cs, cr, _) = run_case(true, 5000.0, Some((1000.0, 1.0, 0.0)), |ls| {
        ls.set_min_height(length(2000.0));
        ls.set_flex_grow(1.0);
    }, |_| {});
    let (pl, ps, pr, _) = run_case(false, 5000.0, Some((1000.0, 1.0, 0.0)), |ls| {
        ls.set_min_height(length(2000.0));
        ls.set_flex_grow(1.0);
    }, |_| {});
    assert_eq!(cl.h, 3000.0);
    assert_box_eq(cl, pl, "min_height list");
    assert_box_eq(cs.unwrap(), ps.unwrap(), "min_height sib");
    for i in 0..COUNT as usize {
        assert_box_eq(cr[i], pr[i], &format!("min_height row {i}"));
    }

    // 2. Container `max-height: 500px` with 64 x 20px rows (1280px) under `ContentSize` probe:
    //    must fail closed and match general flex (`basis = 500`, not `1280`).
    let (cl, cs, cr, _) = run_case(true, 600.0, Some((500.0, 0.0, 1.0)), |ls| {
        ls.set_max_height(length(500.0));
        ls.set_flex_shrink(1.0);
        ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    }, |_| {});
    let (pl, ps, pr, _) = run_case(false, 600.0, Some((500.0, 0.0, 1.0)), |ls| {
        ls.set_max_height(length(500.0));
        ls.set_flex_shrink(1.0);
        ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    }, |_| {});
    assert_box_eq(cl, pl, "max_height list");
    assert_box_eq(cs.unwrap(), ps.unwrap(), "max_height sib");
    for i in 0..COUNT as usize {
        assert_box_eq(cr[i], pr[i], &format!("max_height row {i}"));
    }

    // 3. Negative vertical margin when `inner_flex_basis == 0` (20px row, 20px vertical padding,
    //    `-5px` top/bottom margin): must fail closed and match general flex bit-for-bit.
    for (name, mut_fn) in [
        ("neg_margin_top", (|rs: &mut LayoutStyle| {
            rs.set_pad_top(10.0);
            rs.set_pad_bottom(10.0);
            rs.set_margin_top(-5.0);
        }) as fn(&mut LayoutStyle)),
        ("neg_margin_bottom", (|rs: &mut LayoutStyle| {
            rs.set_pad_top(10.0);
            rs.set_pad_bottom(10.0);
            rs.set_margin_bottom(-5.0);
        }) as fn(&mut LayoutStyle)),
    ] {
        let (cl, _, cr, culled) = run_case(true, 5000.0, None, |_| {}, mut_fn);
        let (pl, _, pr, _) = run_case(false, 5000.0, None, |_| {}, mut_fn);
        assert!(!culled, "{name}: must fail closed");
        assert_box_eq(cl, pl, &format!("{name} list"));
        for i in 0..COUNT as usize {
            assert_box_eq(cr[i], pr[i], &format!("{name} row {i}"));
        }
    }
}

#[test]
fn hypcross_skip_matches_css_flexbox_and_skips_dead_stretched_probes() {
    // Definite-cross single-line column: stretched child's inner leaf receives zero Horizontal
    // ComputeSize probes (only the final PerformLayout pass).
    let mut st = LayoutStore::new();
    st.begin_commit();
    let leaf = add_node(&mut st, 3, 2, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Column);
    child_s.set_height(length(40.0));
    // Non-zero flex_shrink bypasses `fast_col` so `flexible::step_hypothetical_cross_size` runs.
    child_s.set_flex_shrink(1.0);
    let child = add_node(&mut st, 2, 1, child_s, None, &[leaf]);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(320.0), length(200.0)));
    let root = add_node(&mut st, 1, 0, root_s, None, &[child]);
    st.finish_flatten();
    let mut horiz_probes = 0usize;
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx == Some(2) && inp.run_mode == RunMode::ComputeSize && inp.axis == RequestedAxis::Horizontal {
            horiz_probes += 1;
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(90.0, 20.0))
    });
    assert_eq!(horiz_probes, 0, "dead HypCross Horizontal probe on stretched column child must be skipped");
    assert_eq!(st.box_layout(child).w, 320.0);

    // Definite-cross single-line column counterexamples: max_width, min_width, margin: auto,
    // aspect_ratio, FlexWrap::Wrap, and indefinite-cross container.
    let run_col_case = |wrap: FlexWrap, root_w: Option<f32>, mut child_mut: Box<dyn FnMut(&mut LayoutStyle)>| {
        let mut s = LayoutStore::new();
        s.begin_commit();
        let lf = add_node(&mut s, 3, 2, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
        let mut cs = LayoutStyle::rune_base(FlexDirection::Column);
        cs.set_height(length(40.0));
        cs.set_flex_shrink(1.0);
        child_mut(&mut cs);
        let ch = add_node(&mut s, 2, 1, cs, None, &[lf]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_flex_wrap(wrap);
        rs.set_height(length(200.0));
        if let Some(w) = root_w {
            rs.set_width(length(w));
        }
        let r = add_node(&mut s, 1, 0, rs, None, &[ch]);
        s.finish_flatten();
        s.compute_layout(r, Size::MAX_CONTENT, |inp, ctx, st| {
            let sz = if ctx == Some(2) { Size::new(90.0, 20.0) } else { Size::ZERO };
            compute_leaf_layout(inp, st, |_, _| sz)
        });
        s.box_layout(ch)
    };
    assert_eq!(run_col_case(FlexWrap::NoWrap, Some(320.0), Box::new(|c| c.set_max_width(length(200.0)))).w, 200.0);
    assert_eq!(run_col_case(FlexWrap::NoWrap, Some(320.0), Box::new(|c| c.set_min_width(length(400.0)))).w, 400.0);
    let centered = run_col_case(FlexWrap::NoWrap, Some(320.0), Box::new(|c| {
        c.set_margin(Rect { left: auto(), right: auto(), top: length(0.0), bottom: length(0.0) });
    }));
    assert_eq!((centered.x, centered.w), (115.0, 90.0));
    // With default `align-self: stretch` and `width: auto`, `determine_used_cross_size` stretches
    // to the line width (320); with `align-self: start`, `aspect_ratio` transfers `40 * 2 = 80`.
    assert_eq!(run_col_case(FlexWrap::NoWrap, Some(320.0), Box::new(|c| c.set_aspect_ratio(Some(2.0)))).w, 320.0);
    assert_eq!(
        run_col_case(
            FlexWrap::NoWrap,
            Some(320.0),
            Box::new(|c| {
                c.set_aspect_ratio(Some(2.0));
                c.set_align_self(Some(AlignSelf::START));
            }),
        )
        .w,
        80.0,
    );
    assert_eq!(run_col_case(FlexWrap::Wrap, Some(320.0), Box::new(|_| {})).w, 320.0);
    assert_eq!(run_col_case(FlexWrap::NoWrap, None, Box::new(|_| {})).w, 90.0);

    // Definite-cross single-line row with stretched child and baseline-aligned sibling.
    let mut rs = LayoutStore::new();
    rs.begin_commit();
    let lf_s = add_node(&mut rs, 4, 3, LayoutStyle::rune_base(FlexDirection::Row), Some(1), &[]);
    let mut stretched = LayoutStyle::rune_base(FlexDirection::Row);
    stretched.set_width(length(80.0));
    stretched.set_flex_shrink(1.0);
    let ch_s = add_node(&mut rs, 2, 1, stretched, None, &[lf_s]);
    let mut base_a = LayoutStyle::rune_base(FlexDirection::Row);
    base_a.set_width(length(60.0));
    base_a.set_align_self(Some(AlignSelf::BASELINE));
    let ch_a = add_node(&mut rs, 5, 4, base_a, Some(1), &[]);
    let mut base_b = LayoutStyle::rune_base(FlexDirection::Row);
    base_b.set_width(length(60.0));
    base_b.set_align_self(Some(AlignSelf::BASELINE));
    let ch_b = add_node(&mut rs, 6, 5, base_b, Some(1), &[]);
    let mut row_root = LayoutStyle::rune_base(FlexDirection::Row);
    row_root.set_size(Size::new(length(300.0), length(120.0)));
    let rr = add_node(&mut rs, 1, 0, row_root, None, &[ch_s, ch_a, ch_b]);
    rs.finish_flatten();
    let mut vert_probes_stretched = 0usize;
    rs.compute_layout(rr, Size::MAX_CONTENT, |inp, ctx, st| {
        if ctx == Some(3) && inp.run_mode == RunMode::ComputeSize && inp.axis == RequestedAxis::Vertical {
            vert_probes_stretched += 1;
        }
        let sz = match ctx {
            Some(3) => Size::new(40.0, 20.0),
            Some(4) => Size::new(40.0, 30.0),
            Some(5) => Size::new(40.0, 50.0),
            _ => Size::ZERO,
        };
        compute_leaf_layout(inp, st, |_, _| sz)
    });
    assert_eq!(vert_probes_stretched, 0, "dead HypCross Vertical probe on stretched row child must be skipped");
    assert_eq!(rs.box_layout(ch_s).h, 120.0);
    assert_eq!(rs.box_layout(ch_a).h, 30.0);
    assert_eq!(rs.box_layout(ch_b).h, 50.0);
}
