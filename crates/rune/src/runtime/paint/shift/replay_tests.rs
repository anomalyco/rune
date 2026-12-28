//! Unit tests for `copy_shifted` inherited-base reuse (`shifted_child_inh_keys`) across
//! clipped/truncated, hover-grouped, layered, rounded-masked, sticky, and `snap_layer != 0`
//! subtrees.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn subtree_range<S: 'static>(rt: &Runtime<S>, key: &str) -> (usize, usize) {
    let idx = node_idx_by_key(rt, key);
    let end = rt.paint.keep.or_init().recs[idx].end_from(idx);
    assert!(end > idx + 1, "expected {key:?} to have descendants (idx={idx}, end={end})");
    (idx, end)
}

fn assert_subtree_keys_match_fresh<S: 'static>(
    copy: &Runtime<S>,
    fresh: &Runtime<S>,
    range: (usize, usize),
    label: &str,
) {
    let (start, end) = range;
    assert_eq!(copy.paint.keep.or_init().recs.len(), fresh.paint.keep.or_init().recs.len(), "{label}: recs len");
    assert_eq!(copy.paint.keep.or_init().shift.len(), fresh.paint.keep.or_init().shift.len(), "{label}: shift len");
    for idx in start..end {
        assert_eq!(
            copy.paint.keep.or_init().shift[idx].inh_base,
            fresh.paint.keep.or_init().shift[idx].inh_base,
            "{label}: node {idx} ({}) inh_base differs from fresh paint",
            copy.tree.node(idx).path,
        );
        assert_eq!(
            copy.paint.keep.or_init().recs[idx].inh,
            fresh.paint.keep.or_init().recs[idx].inh,
            "{label}: node {idx} ({}) inh key differs from fresh paint",
            copy.tree.node(idx).path,
        );
    }
}

#[test]
fn inh_keys_base_ignores_group_rect_fade_origin_and_contain_x_transitions() {
    use crate::render::NO_CLIP;
    use crate::runtime::paint::inh::{DEFAULT_GROUP_RECT, Inh, InhCold, InhMod, inh_base_key, inh_key_from_base, inh_keys};

    let inh = Inh { dy: -48.0, rigid: [0.0, -48.0], ..Inh::default() };
    let clips = (NO_CLIP, NO_CLIP);

    for in_scroll in [false, true] {
        let base_cold = InhCold { in_scroll, ..InhCold::DEFAULT };
        let (full0, base0) = inh_keys(&inh, &InhMod::DEFAULT, &base_cold, !in_scroll, clips);
        assert_eq!(inh_base_key(&inh, &InhMod::DEFAULT, &base_cold, !in_scroll), base0);

        // `group_rect` transitions (including `DEFAULT_GROUP_RECT` <-> finite) keep `inh_base`.
        let hover_cold = InhCold { group_rect: [10.0, 20.0, 140.0, 60.0], ..base_cold };
        let (hover_full, hover_base) = inh_keys(&inh, &InhMod::DEFAULT, &hover_cold, false, clips);
        assert_eq!(hover_base, base0, "in_scroll={in_scroll}: group_rect must not change inh_base");
        assert_ne!(hover_full, full0, "in_scroll={in_scroll}: group_rect must change inh_full");

        // `fade_origin` and `paint_fade_origin` transitions (`NO_CLIP` <-> finite) keep `inh_base`.
        let fade_cold = InhCold {
            fade_origin: [0.0, 12.0, 300.0, 400.0],
            paint_fade_origin: [0.0, 12.0, 300.0, 400.0],
            ..base_cold
        };
        let (fade_full, fade_base) = inh_keys(&inh, &InhMod::DEFAULT, &fade_cold, false, clips);
        assert_eq!(fade_base, base0, "in_scroll={in_scroll}: fade_origin must not change inh_base");
        assert_ne!(fade_full, full0, "in_scroll={in_scroll}: fade_origin must change inh_full");

        // Horizontal containment origins (`snap_steady[0]`, `snap_contain[0]`) keep `inh_base`.
        let contain_cold = InhCold {
            snap_steady: [16.0, 0.0],
            snap_contain: [16.0, 0.0],
            ..base_cold
        };
        let (contain_full, contain_base) = inh_keys(&inh, &InhMod::DEFAULT, &contain_cold, false, clips);
        assert_eq!(contain_base, base0, "in_scroll={in_scroll}: contain_x must not change inh_base");
        assert_ne!(contain_full, full0, "in_scroll={in_scroll}: contain_x must change inh_full");

        // Moving a rounded clip mask DOES change `inh_base`.
        let r1 = InhCold { rounded: Some(([10.0, 20.0, 110.0, 120.0], [8.0; 4])), ..base_cold };
        let r2 = InhCold { rounded: Some(([10.0, 50.0, 110.0, 150.0], [8.0; 4])), ..base_cold };
        assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &r1, false, clips).1, base0);
        assert_ne!(inh_keys(&inh, &InhMod::DEFAULT, &r1, false, clips).1, inh_keys(&inh, &InhMod::DEFAULT, &r2, false, clips).1);
        assert_eq!(
            inh_keys(&inh, &InhMod::DEFAULT, &InhCold { group_rect: DEFAULT_GROUP_RECT, ..base_cold }, false, clips).1,
            base0,
        );
        let rich = InhCold { first_fade: 0.5, snap_layer: 2, growth_bottom: Some(240.0), rigid_gliding: [true, false], rigid_corr: [0.25, 0.0], ..hover_cold };
        let rich_mod = InhMod { paint_opacity: 0.75, scale: 1.25, mark: 3, ..InhMod::DEFAULT };
        let (rf, rb) = inh_keys(&inh, &rich_mod, &rich, false, clips);
        assert_eq!(inh_base_key(&inh, &rich_mod, &rich, false), rb);
        assert_eq!(inh_key_from_base(rb, [inh.dx, inh.dy, inh.rigid[0], inh.rigid[1]], [rich.scroll_dy_err, rich.scroll_rigid_err], rich.snap_shift_int, [rich.snap_steady[0], rich.snap_contain[0], 0.0, 0.0], rich.group_rect, clips.0, clips.1, rich.fade_origin, rich.paint_fade_origin), rf);
    }
}

#[test]
fn copy_shifted_reuses_inh_base_for_clipped_truncated_hover_and_layered_subtrees() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    const ROW_H: f32 = 112.0;
    const ROWS: usize = 60;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                ROWS,
                ROW_H,
                |_: &(), i| format!("row-{i}").into(),
                |_: &(), i| {
                    col()
                        .w(340.0)
                        .h(ROW_H)
                        .padding(6.0)
                        .gap(4.0)
                        .fill(rgb(0.14, 0.16, 0.20))
                        .child(
                            text(format!("Card {i}: a long heading truncated inside the row"))
                                .w(160.0)
                                .truncate()
                                .font(TextStyle::new(14.0, 600.0))
                                .color(Color::WHITE),
                        )
                        .child(
                            col()
                                .w(140.0)
                                .h(20.0)
                                .clip_soft(0.0)
                                .child(
                                    text(format!("Clipped subtitle {i}"))
                                        .font(TextStyle::new(12.0, 400.0))
                                        .color(rgb(0.8, 0.84, 0.9)),
                                ),
                        )
                        .child(
                            row()
                                .w(180.0)
                                .h(22.0)
                                .gap(6.0)
                                .hover_group()
                                .fill(rgb(0.18, 0.20, 0.25))
                                .child(
                                    el().size(18.0, 18.0)
                                        .fill(rgb(0.3, 0.4, 0.5))
                                        .group_fill(rgb(0.5, 0.7, 0.9)),
                                )
                                .child(
                                    text("Group")
                                        .font(TextStyle::new(11.0, 500.0))
                                        .color(Color::WHITE),
                                ),
                        )
                        .child(
                            row()
                                .w(180.0)
                                .h(20.0)
                                .gap(6.0)
                                .opacity(0.75)
                                .child(el().size(14.0, 14.0).fill(rgb(0.8, 0.4, 0.3)))
                                .child(el().size(14.0, 14.0).fill(rgb(0.3, 0.8, 0.4))),
                        )
                },
            );
        col().size(380.0, 560.0).child(
            col()
                .key("vp")
                .size(380.0, 560.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    for scale in [2.0f32, 3.0] {
        let mut strict = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);

        let start_y = 10.0 * ROW_H;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, start_y);
                false
            });
            for _ in 0..4 {
                r.frame(1.0 / 60.0);
            }
        }
        copy.paint.keep.or_insert().force_copy = true;

        let (card_start, card_end) = subtree_range(&copy, "row-12");
        let pre_bases: Vec<u64> = (card_start..card_end)
            .map(|idx| copy.paint.keep.or_init().shift[idx].inh_base)
            .collect();

        for (step, dy) in [16.0f32, 32.0, 48.0, 32.0, 16.0].into_iter().enumerate() {
            let target_y = start_y + dy;
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, target_y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: strict mismatch");
            let range = subtree_range(&copy, "row-12");
            #[cfg(debug_assertions)]
            {
                let ci = node_idx_by_key(&strict, "row-12");
                let plan = strict.paint.keep.or_init().verify_shift[ci]
                    .expect("interior clipped/hover/layered card should shift-reuse");
                assert_ne!(plan.flags & INNER_CLIP, 0, "expected INNER_CLIP");
                assert_ne!(plan.flags & INNER_HOVER, 0, "expected INNER_HOVER");
                assert_ne!(plan.flags & HAS_LAYER, 0, "expected HAS_LAYER");
            }
            assert!(copy.paint.keep.or_init().last_kept >= range.1 - range.0, "scale={scale} step={step}: expected kept nodes");
            super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("clipped_hover_layer scale={scale} step={step}"));
            assert_subtree_keys_match_fresh(&copy, &fresh, range, &format!("clipped_hover_layer scale={scale} step={step}"));
            for (off, idx) in (range.0..range.1).enumerate() {
                assert_eq!(
                    copy.paint.keep.or_init().shift[idx].inh_base, pre_bases[off],
                    "scale={scale} step={step} node={idx}: inh_base must stay unchanged across shift",
                );
            }
        }
    }
}

#[test]
fn copy_shifted_inner_and_enclosing_rounded_masks_match_fresh_paint() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // Part A: inner `clip_rounded` inside a shifted card. Siblings outside the rounded box keep
    // their recorded `inh_base`, while descendants inside the moved rounded box recompute it.
    fn inner_round_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(360.0, 520.0).child(
            col()
                .key("vp")
                .size(360.0, 520.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..24).map(|i| {
                    col()
                        .key(format!("card-{i}"))
                        .w(320.0)
                        .h(100.0)
                        .padding(6.0)
                        .gap(6.0)
                        .fill(rgb(0.14, 0.16, 0.20))
                        .child(
                            text(format!("Card {i} title truncated past box"))
                                .key(format!("title-{i}"))
                                .w(160.0)
                                .truncate()
                                .font(TextStyle::new(13.0, 600.0))
                                .color(Color::WHITE),
                        )
                        .child(
                            el().key(format!("photo-{i}"))
                                .size(160.0, 48.0)
                                .clip_rounded(12.0)
                                .fill(rgb(0.24, 0.30, 0.42))
                                .child(
                                    el().key(format!("photo-inner-{i}"))
                                        .size(40.0, 40.0)
                                        .fill(rgb(0.7, 0.5, 0.3)),
                                ),
                        )
                })),
        )
    }

    let mut strict = Runtime::new((), inner_round_view, (360.0, 520.0), Env::new(true, 2.0));
    let mut copy = Runtime::new((), inner_round_view, (360.0, 520.0), Env::new(true, 2.0));
    let mut fresh = Runtime::new((), inner_round_view, (360.0, 520.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 500.0);
            false
        });
        for _ in 0..4 {
            r.frame(1.0 / 60.0);
        }
    }
    copy.paint.keep.or_insert().force_copy = true;

    let title_idx = node_idx_by_key(&copy, "title-7");
    let inner_idx = node_idx_by_key(&copy, "photo-inner-7");
    let pre_title_base = copy.paint.keep.or_init().shift[title_idx].inh_base;
    let pre_inner_base = copy.paint.keep.or_init().shift[inner_idx].inh_base;

    for (step, y) in [520.0f32, 540.0, 520.0].into_iter().enumerate() {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, y);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "inner_round step={step}: strict mismatch");
        let range = subtree_range(&copy, "card-7");
        #[cfg(debug_assertions)]
        {
            let ci = node_idx_by_key(&strict, "card-7");
            let plan = strict.paint.keep.or_init().verify_shift[ci]
                .expect("interior card with inner clip_rounded should shift-reuse");
            assert_ne!(plan.flags & INNER_ROUND, 0, "expected INNER_ROUND");
        }
        assert!(copy.paint.keep.or_init().last_kept >= range.1 - range.0);
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("inner_round step={step}"));
        assert_subtree_keys_match_fresh(&copy, &fresh, range, &format!("inner_round step={step}"));
        assert_eq!(
            copy.paint.keep.or_init().shift[title_idx].inh_base, pre_title_base,
            "inner_round step={step}: sibling outside clip_rounded keeps inh_base",
        );
        assert_ne!(
            copy.paint.keep.or_init().shift[inner_idx].inh_base, pre_inner_base,
            "inner_round step={step}: child inside moved clip_rounded must recompute inh_base",
        );
    }

    // Part B: stationary enclosing `clip_rounded` outside the shifted subtree. `cp_cold.rounded`
    // is `Some` on every shifted node, yet the mask did not move so `inh_base` stays kept.
    fn enclosing_round_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 480.0).padding(20.0).child(
            col()
                .key("vp")
                .size(360.0, 440.0)
                .radius(14.0)
                .clip_rounded(14.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..24).map(|i| {
                    row()
                        .key(format!("row-{i}"))
                        .w(320.0)
                        .h(60.0)
                        .padding(6.0)
                        .gap(8.0)
                        .hover_group()
                        .fill(rgb(0.16, 0.18, 0.22))
                        .child(
                            el().size(20.0, 20.0)
                                .fill(rgb(0.3, 0.4, 0.5))
                                .group_fill(rgb(0.5, 0.6, 0.8)),
                        )
                        .child(
                            row()
                                .gap(4.0)
                                .opacity(0.8)
                                .child(el().size(14.0, 14.0).fill(rgb(0.8, 0.4, 0.3)))
                                .child(el().size(14.0, 14.0).fill(rgb(0.3, 0.8, 0.4))),
                        )
                })),
        )
    }

    let mut strict = Runtime::new((), enclosing_round_view, (400.0, 480.0), Env::new(true, 2.0));
    let mut copy = Runtime::new((), enclosing_round_view, (400.0, 480.0), Env::new(true, 2.0));
    let mut fresh = Runtime::new((), enclosing_round_view, (400.0, 480.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.update_if(|_, tx| {
            tx.scroll_to_instant("vp", 0.0, 200.0);
            false
        });
        for _ in 0..4 {
            r.frame(1.0 / 60.0);
        }
    }
    copy.paint.keep.or_insert().force_copy = true;

    let (row_start, row_end) = subtree_range(&copy, "row-6");
    assert!(
        copy.paint.inh_cold_of(&copy.paint.inh_scratch[row_start]).rounded.is_some(),
        "expected stationary enclosing clip_rounded on shifted row",
    );
    let pre_row_bases: Vec<u64> = (row_start..row_end)
        .map(|idx| copy.paint.keep.or_init().shift[idx].inh_base)
        .collect();

    for (step, y) in [224.0f32, 248.0, 224.0].into_iter().enumerate() {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, y);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "enclosing_round step={step}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let ri = node_idx_by_key(&strict, "row-6");
            let plan = strict.paint.keep.or_init().verify_shift[ri]
                .expect("interior row under stationary clip_rounded should shift-reuse");
            assert_eq!(plan.flags & INNER_ROUND, 0);
            assert_ne!(plan.flags & HAS_LAYER, 0);
            assert_ne!(plan.flags & INNER_HOVER, 0);
        }
        assert!(copy.paint.keep.or_init().last_kept >= row_end - row_start);
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("enclosing_round step={step}"));
        assert_subtree_keys_match_fresh(&copy, &fresh, (row_start, row_end), &format!("enclosing_round step={step}"));
        for (off, idx) in (row_start..row_end).enumerate() {
            assert_eq!(
                copy.paint.keep.or_init().shift[idx].inh_base, pre_row_bases[off],
                "enclosing_round step={step} node={idx}: stationary enclosing rounded mask keeps inh_base",
            );
        }
    }
}

#[test]
fn copy_shifted_sticky_bands_and_scaled_snap_layer_recompute_inh_base_identically() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // Part A: `has_sticky == true` reuses recorded `inh_base` identically to `inh_keys_for`,
    // including across sticky clamp (`y = 40`) and section push-off (`y = 640`) boundaries.
    fn sticky_view(_: &(), _: &mut Cx<()>) -> El {
        fn make_row(i: usize) -> El {
            row()
                .key(format!("srow-{i}"))
                .w(360.0)
                .h(60.0)
                .padding(6.0)
                .gap(8.0)
                .fill(rgb(0.14, 0.16, 0.20))
                .child(
                    col().w(140.0).h(24.0).clip_soft(0.0).child(
                        text(format!("Sticky row {i} truncated label"))
                            .w(120.0)
                            .truncate()
                            .font(TextStyle::new(12.0, 500.0))
                            .color(Color::WHITE),
                    ),
                )
                .child(
                    row()
                        .gap(4.0)
                        .opacity(0.8)
                        .child(el().size(14.0, 14.0).fill(rgb(0.8, 0.5, 0.2)))
                        .child(el().size(14.0, 14.0).fill(rgb(0.2, 0.6, 0.8))),
                )
        }
        let header = row()
            .key("header")
            .w(360.0)
            .h(28.0)
            .fill(rgb(0.20, 0.22, 0.28))
            .sticky_top(0.0)
            .child(text("Sticky Header").font(TextStyle::new(12.0, 600.0)).color(Color::WHITE));
        let section = col().w(360.0).child(header).child(col().w(360.0).children((0..10).map(make_row)));
        let tail = col().w(360.0).children((10..24).map(make_row));
        col().size(360.0, 440.0).child(
            col()
                .key("vp")
                .size(360.0, 440.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().w(360.0).child(el().size(360.0, 40.0)).child(section).child(tail)),
        )
    }

    let mut strict = Runtime::new((), sticky_view, (360.0, 440.0), Env::new(true, 2.0));
    let mut copy = Runtime::new((), sticky_view, (360.0, 440.0), Env::new(true, 2.0));
    let mut fresh = Runtime::new((), sticky_view, (360.0, 440.0), Env::new(true, 2.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] { r.frame(0.0); }
    copy.paint.keep.or_insert().force_copy = true;
    assert!(copy.tree.has_sticky, "expected tree.has_sticky");

    for (settle_y, key, steps) in [
        (10.0f32, "srow-2", [20.0f32, 60.0, 20.0]),
        (240.0, "srow-6", [260.0, 280.0, 260.0]),
        (600.0, "srow-12", [620.0, 650.0, 620.0]),
    ] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| { tx.scroll_to_instant("vp", 0.0, settle_y); false });
            for _ in 0..4 { r.frame(1.0 / 60.0); }
        }
        let srow_range = subtree_range(&copy, key);
        let pre_bases: Vec<u64> = (srow_range.0..srow_range.1).map(|idx| copy.paint.keep.or_init().shift[idx].inh_base).collect();
        for (step, y) in steps.into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| { tx.scroll_to_instant("vp", 0.0, y); false });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);
            let tag = format!("sticky {key} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{tag}: strict mismatch");
            #[cfg(debug_assertions)]
            {
                let ri = node_idx_by_key(&strict, key);
                let plan = strict.paint.keep.or_init().verify_shift[ri]
                    .expect("interior row below sticky header should shift-reuse");
                assert_ne!(plan.flags & INNER_CLIP, 0);
                assert_ne!(plan.flags & HAS_LAYER, 0);
            }
            assert!(copy.paint.keep.or_init().last_kept >= srow_range.1 - srow_range.0);
            super::tests::assert_matches_fresh(&mut copy, &mut fresh, &tag);
            assert_subtree_keys_match_fresh(&copy, &fresh, srow_range, &tag);
            for (off, idx) in (srow_range.0..srow_range.1).enumerate() {
                assert_eq!(copy.paint.keep.or_init().shift[idx].inh_base, pre_bases[off], "{tag} node={idx}: inh_base changed");
            }
        }
    }

    // Part B: settled `snap_layer != 0` with inner clip and opacity layer falls back to
    // `inh_keys_for` and stays bit-exact across horizontal integer shifts.
    fn snap_layer_view(_: &(), _: &mut Cx<()>) -> El {
        let card = crate::memo("replay-layer-card", 0u64, || {
            row()
                .absolute(100.0, 40.0)
                .size(180.0, 60.0)
                .px(8.0)
                .gap(6.0)
                .fill(rgb(0.22, 0.26, 0.34))
                .child(
                    col().w(90.0).h(24.0).clip_soft(0.0).child(
                        text("Truncated in layer")
                            .w(80.0)
                            .truncate()
                            .font(TextStyle::new(12.0, 500.0))
                            .color(Color::WHITE),
                    ),
                )
                .child(
                    row()
                        .gap(4.0)
                        .opacity(0.8)
                        .child(el().size(14.0, 14.0).fill(rgb(0.9, 0.5, 0.2)))
                        .child(el().size(14.0, 14.0).fill(rgb(0.3, 0.7, 0.9))),
                )
        });

        let vp = col()
            .key("vp")
            .absolute(0.0, 0.0)
            .size(400.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_x()
            .child(el().key("vp-content").size(800.0, 600.0).child(card));

        let unit_layered = el()
            .key("outer-half")
            .absolute(40.0, 20.0)
            .size(400.0, 220.0)
            .origin(0.5, 0.5)
            .scale(0.5)
            .child(
                el().key("inner-double")
                    .absolute(0.0, 0.0)
                    .size(400.0, 220.0)
                    .origin(0.5, 0.5)
                    .scale(2.0)
                    .child(vp),
            );

        el().size(480.0, 260.0).child(unit_layered)
    }

    let mut strict = Runtime::new((), snap_layer_view, (480.0, 260.0), Env::new(true, 1.0));
    let mut copy = Runtime::new((), snap_layer_view, (480.0, 260.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), snap_layer_view, (480.0, 260.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        for _ in 0..12 {
            r.frame(1.0 / 60.0);
        }
    }
    copy.paint.keep.or_insert().force_copy = true;

    let card_range = subtree_range(&copy, "replay-layer-card");
    let layer_id = strict.paint.inh_cold_of(&strict.paint.inh_scratch[card_range.0]).snap_layer;
    assert_ne!(layer_id, 0, "expected replay-layer-card inside non-zero snap_layer");

    for (step, x) in [12.0f32, 24.0, 12.0].into_iter().enumerate() {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", x, 0.0);
                false
            });
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);

        assert_eq!(strict.paint_keep_mismatches(), 0, "snap_layer step={step}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let ci = node_idx_by_key(&strict, "replay-layer-card");
            let plan = strict.paint.keep.or_init().verify_shift[ci]
                .expect("clipped/layered card in settled snap_layer should shift-reuse horizontally");
            assert_eq!(plan.snap_layer, layer_id);
            assert_ne!(plan.flags & INNER_CLIP, 0);
            assert_ne!(plan.flags & HAS_LAYER, 0);
        }
        assert!(copy.paint.keep.or_init().last_kept >= card_range.1 - card_range.0);
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("snap_layer step={step}"));
        assert_subtree_keys_match_fresh(&copy, &fresh, card_range, &format!("snap_layer step={step}"));
    }
}

#[test]
fn copy_shifted_compensated_scroll_err_at_fractional_scales_reuses_inh_base_bit_exact() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("vp")
            .size(380.0, 560.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24).map(|i| {
                col()
                    .key(format!("card-{i}"))
                    .w(340.0)
                    .h(100.0)
                    .padding(8.0)
                    .gap(4.0)
                    .fill(rgb(0.14, 0.16, 0.20))
                    .child(
                        text(format!("Card {i}: truncated heading under fractional scroll"))
                            .w(160.0)
                            .truncate()
                            .font(TextStyle::new(14.0, 600.0))
                            .color(Color::WHITE),
                    )
                    .child(
                        col()
                            .w(140.0)
                            .h(20.0)
                            .clip_soft(0.0)
                            .child(
                                text(format!("Clipped subtitle {i}"))
                                    .font(TextStyle::new(12.0, 400.0))
                                    .color(rgb(0.8, 0.84, 0.9)),
                            ),
                    )
                    .child(
                        row()
                            .w(180.0)
                            .h(20.0)
                            .gap(4.0)
                            .opacity(0.75)
                            .child(el().size(16.0, 16.0).fill(rgb(0.8, 0.4, 0.3)))
                            .child(el().size(16.0, 16.0).fill(rgb(0.3, 0.8, 0.4))),
                    )
            }));
        // Nest `vp` inside an outer scrollport at `512.0` pt so adding non-dyadic inner offsets
        // crosses the `f32` exponent boundary via `add_f32_err`, producing non-zero changing
        // `scroll_dy_err` residuals while `drawn * scale` lands on exact integer physical pixels.
        col().size(380.0, 560.0).child(
            col()
                .key("outer")
                .size(380.0, 560.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().pt(512.0).child(inner)),
        )
    }

    let cases: &[(f32, f64, [f64; 3])] = &[
        (1.25, 20.8, [36.8, 53.6, 36.8]),
        (
            1.5,
            20.0 + 4.0 / 3.0,
            [36.0 + 4.0 / 3.0, 52.0 + 8.0 / 3.0, 36.0 + 4.0 / 3.0],
        ),
    ];

    for &(scale, start_y, steps) in cases {
        let mut strict = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (380.0, 560.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        strict.set_paint_keep_strict(true);

        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant_f64("outer", 0.0, 512.0);
                tx.scroll_to_instant_f64("vp", 0.0, start_y);
                false
            });
            for _ in 0..4 {
                r.frame(1.0 / 60.0);
            }
        }
        copy.paint.keep.or_insert().force_copy = true;

        let range = subtree_range(&copy, "card-2");
        let start_err = copy.paint.inh_cold_of(&copy.paint.inh_scratch[range.0]).scroll_dy_err;
        assert_ne!(
            start_err, 0.0,
            "scale={scale}: expected non-zero scroll_dy_err at non-dyadic offset {start_y}",
        );
        let pre_bases: Vec<u64> = (range.0..range.1)
            .map(|idx| copy.paint.keep.or_init().shift[idx].inh_base)
            .collect();

        for (step, target_y) in steps.into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant_f64("vp", 0.0, target_y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            assert_eq!(
                strict.paint_keep_mismatches(), 0,
                "has_scroll_err scale={scale} step={step}: strict mismatch",
            );
            let cur_err = copy.paint.inh_cold_of(&copy.paint.inh_scratch[range.0]).scroll_dy_err;
            assert_ne!(
                cur_err, 0.0,
                "has_scroll_err scale={scale} step={step}: expected non-zero scroll_dy_err",
            );
            #[cfg(debug_assertions)]
            {
                let ci = node_idx_by_key(&strict, "card-2");
                let plan = strict.paint.keep.or_init().verify_shift[ci]
                    .expect("interior card at fractional scale should shift-reuse");
                assert!(
                    plan.has_scroll_err,
                    "scale={scale} step={step}: expected plan.has_scroll_err == true",
                );
                assert_ne!(plan.flags & INNER_CLIP, 0, "expected INNER_CLIP");
                assert_ne!(plan.flags & HAS_LAYER, 0, "expected HAS_LAYER");
            }
            assert!(copy.paint.keep.or_init().last_kept >= range.1 - range.0);
            super::tests::assert_matches_fresh(
                &mut copy,
                &mut fresh,
                &format!("has_scroll_err scale={scale} step={step}"),
            );
            assert_subtree_keys_match_fresh(
                &copy,
                &fresh,
                range,
                &format!("has_scroll_err scale={scale} step={step}"),
            );
            for (off, idx) in (range.0..range.1).enumerate() {
                assert_eq!(
                    copy.paint.keep.or_init().shift[idx].inh_base, pre_bases[off],
                    "has_scroll_err scale={scale} step={step} node={idx}: inh_base must stay unchanged",
                );
            }
        }
    }
}
#[test]
fn scoped_sticky_hold_allows_unrelated_subtree_shift_and_rejects_held_subtree() {
    fn two_viewports(_: &(), _: &mut Cx<()>) -> El {
        let mut vp_a = col()
            .key("vp-a")
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("held-hdr")
                    .w_full()
                    .h(24.0)
                    .fill(rgb(0.25, 0.25, 0.35))
                    .sticky_top(0.0)
                    .child(el().key("held-badge").size(40.0, 12.0).fill(Color::WHITE)),
            );
        for i in 0..10usize {
            vp_a = vp_a.child(
                el().key(format!("a-{i}"))
                    .w_full()
                    .h(24.0)
                    .fill(rgb(0.16, 0.18, 0.24)),
            );
        }
        let mut vp_b = col()
            .key("vp-b")
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default());
        for i in 0..10usize {
            vp_b = vp_b.child(
                col()
                    .key(format!("b-{i}"))
                    .w_full()
                    .h(24.0)
                    .fill(rgb(0.14, 0.22, 0.26))
                    .child(el().key(format!("b-dot-{i}")).size(10.0, 10.0).fill(Color::WHITE)),
            );
        }
        row()
            .size(340.0, 140.0)
            .gap(8.0)
            .child(vp_a)
            .child(vp_b)
    }

    let mut copy = Runtime::new((), two_viewports, (340.0, 140.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), two_viewports, (340.0, 140.0), Env::new(true, 1.0));
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    copy.frame(0.0);
    fresh.frame(0.0);

    // Hold `held-hdr` inside `vp-a` while scrolling `vp-b`.
    let hdr_path = copy.tree.node(node_idx_by_key(&copy, "held-hdr")).path.clone();
    let vpa_path = copy.tree.node(node_idx_by_key(&copy, "vp-a")).path.clone();
    let b_range = subtree_range(&copy, "b-2");
    for rt in [&mut copy, &mut fresh] {
        rt.scroll.requests.step(
            crate::runtime::scroll::requests::Event::Arrive(
                crate::runtime::scroll::requests::Request::Capture(
                    crate::runtime::scroll::sticky::Keep {
                        path: hdr_path.clone(),
                        viewport: vpa_path.clone(),
                        was: 0.0,
                        virtual_row: None,
                        hold: Some(crate::runtime::scroll::sticky::Hold {
                            path: hdr_path.clone(),
                            inset: 0.0,
                            just_finished_give: false,
                            just_finished_shut_frames: 0,
                        }),
                        fallbacks: Vec::new(),
                        explicit: false,
                        viewport_was: None,
                    },
                ),
            ),
        );
    }
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);

    // Scroll both `vp-b` (unrelated sibling) and `vp-a` (which holds `held-hdr`) in verify mode
    // first so `verify_shift` proves `b-2` was accepted by `shift::plan` while `held-badge` (inside
    // `held-hdr`) was rejected.
    let held_badge = node_idx_by_key(&copy, "held-badge");
    let hold_ev = || {
        crate::runtime::scroll::requests::Event::Arrive(
            crate::runtime::scroll::requests::Request::Capture(
                crate::runtime::scroll::sticky::Keep {
                    path: hdr_path.clone(),
                    viewport: vpa_path.clone(),
                    was: 0.0,
                    virtual_row: None,
                    hold: Some(crate::runtime::scroll::sticky::Hold {
                        path: hdr_path.clone(),
                        inset: 0.0,
                        just_finished_give: false,
                        just_finished_shut_frames: 0,
                    }),
                    fallbacks: Vec::new(),
                    explicit: false,
                    viewport_was: None,
                },
            ),
        )
    };
    copy.set_paint_keep_copies(false);
    for rt in [&mut copy, &mut fresh] {
        rt.scroll.requests.step(hold_ev());
        let vpa_id = rt.tree.node(node_idx_by_key(rt, "vp-a")).id;
        let vpb_id = rt.tree.node(node_idx_by_key(rt, "vp-b")).id;
        rt.scroll.scrolls.get_mut(&vpa_id).unwrap().offset = 16.0;
        rt.scroll.scrolls.get_mut(&vpb_id).unwrap().offset = 16.0;
    }
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert!(
        copy.paint.keep.or_init().verify_shift[b_range.0].is_some(),
        "unrelated vp-b row b-2 must plan copy_shifted even while vp-a holds held-hdr"
    );
    assert!(
        copy.paint.keep.or_init().verify_shift[held_badge].is_none(),
        "descendant held-badge inside held-hdr must fail closed in shift::plan"
    );

    // Execute actual `copy_shifted` replay while `vp-a` still holds `held-hdr` and verify parity.
    copy.set_paint_keep_copies(true);
    for rt in [&mut copy, &mut fresh] {
        rt.scroll.requests.step(hold_ev());
        let vpb_id = rt.tree.node(node_idx_by_key(rt, "vp-b")).id;
        rt.scroll.scrolls.get_mut(&vpb_id).unwrap().offset = 32.0;
    }
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert!(copy.paint.keep.or_init().last_kept >= b_range.1 - b_range.0);
    assert_eq!(copy.paint_keep_mismatches(), 0);
    super::tests::assert_matches_fresh(&mut copy, &mut fresh, "scoped sticky hold shift");
}

#[test]
fn sticky_frame_copy_shifted_one_fast_paths_unbounded_viewport_band_and_cache() {
    let mut prev = inh::StickyFrameTable::new();
    prev.prepare(6);
    let vp_band = [
        10.0,
        210.0,
        f32::NEG_INFINITY,
        f32::INFINITY,
        0.0,
        300.0,
        f32::NEG_INFINITY,
        f32::INFINITY,
    ];
    let finite_box = [10.0, 210.0, 40.0, 120.0, 0.0, 300.0, 5.0, 150.0];
    prev.set(0, crate::runtime::scroll::sticky::UNBOUNDED);
    prev.set(1, vp_band);
    prev.set(2, vp_band);
    prev.set(3, finite_box);
    prev.set(4, finite_box);
    prev.set(5, crate::runtime::scroll::sticky::UNBOUNDED);

    let (ddx, ddy) = (6.0f32, -14.0f32);
    let mut fast = inh::StickyFrameTable::new();
    let mut reference = inh::StickyFrameTable::new();
    fast.prepare(6);
    reference.prepare(6);
    let mut last = (0u16, 0u16);
    for idx in 0..6 {
        fast.copy_shifted_one(idx, idx, &prev, ddx, ddy, &mut last);
        let sf = prev[idx];
        reference.set(
            idx,
            [
                sf[0],
                sf[1],
                sf[2] + ddy,
                sf[3] + ddy,
                sf[4],
                sf[5],
                sf[6] + ddx,
                sf[7] + ddx,
            ],
        );
    }

    assert_eq!(fast, reference, "copy_shifted_one must match set() bit-for-bit");
    assert_eq!(fast.raw_idx(0), 0);
    assert_eq!(fast.raw_idx(5), 0);
    assert_eq!(fast.raw_idx(1), fast.raw_idx(2));
    assert_eq!(fast.raw_idx(3), fast.raw_idx(4));
    assert_eq!(fast.distinct_bands(), 2);
}
