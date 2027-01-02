#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_bit_exact<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let a = bytemuck::cast_slice::<Instance, u8>(&rt.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(a.len(), b.len(), "{label}: instance byte count differs");
    assert_eq!(a, b, "{label}: instances are not byte-identical");

    let pow2 = is_pow2_scale(rt.env.scale);
    let eq = |x: [f32; 4], y: [f32; 4]| {
        if pow2 {
            x == y
        } else {
            (0..4).all(|k| (x[k] - y[k]).abs() <= 1e-4)
        }
    };
    assert_eq!(rt.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, (h1, h2)) in rt.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(h1.0, h2.0, "{label}: hit[{idx}] id differs");
        assert!(eq(h1.1, h2.1), "{label}: hit[{idx}] rect differs: {:?} vs {:?}", h1.1, h2.1);
    }
    assert_eq!(rt.hit.overlay_hits.len(), fresh.hit.overlay_hits.len(), "{label}: overlay_hits len differs");
    assert_eq!(rt.hit.wheel_hits.len(), fresh.hit.wheel_hits.len(), "{label}: wheel_hits len differs");
    assert_eq!(rt.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(rt.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in rt.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert!(eq(d1, d2), "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}");
    }
    assert_eq!(rt.paint.inh_scratch.len(), fresh.paint.inh_scratch.len(), "{label}: inh_scratch len differs");
    for idx in 0..rt.paint.inh_scratch.len() {
        let r1 = rt.paint.inh_cold_of(&rt.paint.inh_scratch[idx]).rounded;
        let r2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]).rounded;
        assert_eq!(r1, r2, "{label}: node {idx} inh_cold.rounded diverged");
    }
}

#[test]
fn rounded_sheet_scroll_below_top_corners_trims_rounded_and_reuses_wrap_chips() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut chips = row().key("chips").w(380.0).flex_wrap().gap(6.0).px(8.0).py(8.0);
        for i in 0..48 {
            let chip = if i % 2 == 0 {
                row()
                    .key(format!("chip-{i}"))
                    .size(112.0, 26.0)
                    .px(6.0)
                    .clip_soft(0.0)
                    .fill(rgb(0.18, 0.22, 0.28))
                    .child(
                        text(format!("tag-overflow-label-{i:02}-long"))
                            .font(TextStyle::new(12.0, 400.0))
                            .truncate()
                            .shrink()
                            .min_w(0.0),
                    )
            } else {
                row()
                    .key(format!("chip-{i}"))
                    .size(112.0, 26.0)
                    .px(6.0)
                    .radius(8.0)
                    .clip_rounded(8.0)
                    .fill(rgb(0.22, 0.26, 0.34))
                    .child(el().size(12.0, 12.0).fill(rgb(0.35, 0.72, 0.92)))
            };
            chips = chips.child(chip);
        }
        col()
            .key("sheet")
            .size(400.0, 380.0)
            .corners([16.0, 16.0, 0.0, 0.0])
            .clip_corners([16.0, 16.0, 0.0, 0.0])
            .fill(rgb(0.12, 0.14, 0.18))
            .child(el().key("header").size(400.0, 48.0).fill(rgb(0.16, 0.18, 0.22)))
            .child(
                col()
                    .key("vp")
                    .size(400.0, 332.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(chips),
            )
    }

    for scale in [1.0f32, 2.0] {
        let mut strict = Runtime::new((), view, (400.0, 380.0), Env::new(true, scale));
        let mut copy = Runtime::new((), view, (400.0, 380.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (400.0, 380.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, 32.0);
                false
            });
            r.frame(1.0 / 120.0);
        }

        // Scrollport sits at y=48..380 below the sheet's top 16 pt corners, so finish_node_paint
        // trims its outgoing `next_cold.rounded` to `None`.
        let vp_idx = node_idx_by_key(&strict, "vp");
        assert_eq!(
            strict.paint.inh_cold_of(&strict.paint.inh_scratch[vp_idx]).rounded,
            None,
            "scale={scale}: scrollport below top corners must trim next_cold.rounded to None"
        );

        copy.paint.keep.or_insert().force_copy = true;
        let mut max_kept = 0usize;
        #[cfg(debug_assertions)]
        let mut saw_visible_trunc_chip = false;
        #[cfg(debug_assertions)]
        let mut saw_offscreen_round_chip = false;

        for (step, y) in [36.0f32, 40.0, 44.0, 48.0, 44.0, 40.0].into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, y);
                    false
                });
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: verify mismatch");
            assert_bit_exact(&copy, &fresh, &format!("rounded_sheet_wrap scale={scale} step={step}"));
            max_kept = max_kept.max(copy.paint.keep.or_init().last_kept);

            #[cfg(debug_assertions)]
            for i in 0..48 {
                let idx = node_idx_by_key(&strict, &format!("chip-{i}"));
                if let Some(plan) = strict.paint.keep.or_init().verify_shift[idx] {
                    if i % 2 == 0 && plan.mode == ShiftMode::Visible {
                        saw_visible_trunc_chip = true;
                    }
                    if i % 2 == 1 && plan.mode == ShiftMode::Offscreen {
                        saw_offscreen_round_chip = true;
                    }
                }
            }
        }

        assert!(max_kept > 0, "scale={scale}: expected PaintKeep reuse for wrap chips");
        #[cfg(debug_assertions)]
        {
            assert!(saw_visible_trunc_chip, "scale={scale}: expected visible clipped/truncated wrap chip to hit PaintKeep");
            assert!(saw_offscreen_round_chip, "scale={scale}: expected offscreen rounded wrap chip to skip via SHIFT_OFF");
        }
    }
}

#[test]
fn corner_clear_inner_clip_and_rounded_chips_bail_on_active_rounded_corner_arc() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State {
        accent: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col().key("list").w_full().gap(8.0);
        for i in 0..20 {
            let dot_color = if i == 4 && s.accent { rgb(0.95, 0.3, 0.25) } else { rgb(0.3, 0.75, 0.95) };
            let entry = if i % 2 == 0 {
                // Non-rounded wrapper containing a clipped/truncated chip, a direct truncated text
                // chip (no intermediate clip), and a rounded chip, exercising stationary outer
                // `rounded` vs. shifting inner `own_round` and corner-clear `INNER_CLIP`.
                row()
                    .key(format!("wrap-{i}"))
                    .w(360.0)
                    .flex_wrap()
                    .gap(6.0)
                    .child(
                        row()
                            .key(format!("trunc-{i}"))
                            .size(110.0, 28.0)
                            .px(6.0)
                            .clip_soft(0.0)
                            .fill(rgb(0.18, 0.22, 0.28))
                            .child(
                                text(format!("corner-chip-overflow-{i:02}"))
                                    .font(TextStyle::new(12.0, 400.0))
                                    .truncate()
                                    .shrink()
                                    .min_w(0.0),
                            ),
                    )
                    .child(
                        row()
                            .key(format!("direct-{i}"))
                            .size(110.0, 28.0)
                            .px(6.0)
                            .fill(rgb(0.20, 0.24, 0.30))
                            .child(
                                text(format!("direct-trunc-overflow-{i:02}"))
                                    .font(TextStyle::new(12.0, 400.0))
                                    .truncate()
                                    .shrink()
                                    .min_w(0.0),
                            ),
                    )
                    .child(
                        row()
                            .key(format!("rnd-{i}"))
                            .size(110.0, 28.0)
                            .px(6.0)
                            .radius(6.0)
                            .clip_rounded(6.0)
                            .fill(rgb(0.22, 0.26, 0.34))
                            .child(el().key(format!("dot-{i}")).size(12.0, 12.0).fill(dot_color)),
                    )
            } else {
                el().key(format!("chip-{i}"))
                    .size(200.0, 28.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.24, 0.28, 0.36))
            };
            list = list.child(entry);
        }
        col()
            .key("vp")
            .size(380.0, 320.0)
            .radius(20.0)
            .clip_rounded(20.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new(State { accent: false }, view, (380.0, 320.0), Env::new(true, scale));
        let mut copy = Runtime::new(State { accent: false }, view, (380.0, 320.0), Env::new(true, scale));
        let mut fresh = Runtime::new(State { accent: false }, view, (380.0, 320.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
            r.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, 36.0);
                false
            });
            r.frame(1.0 / 120.0);
        }

        let vp_idx = node_idx_by_key(&strict, "vp");
        assert!(
            strict.paint.inh_cold_of(&strict.paint.inh_scratch[vp_idx]).rounded.is_some(),
            "scale={scale}: viewport must keep active rounded corners"
        );

        copy.paint.keep.or_insert().force_copy = true;
        let mut max_kept = 0usize;
        #[cfg(debug_assertions)]
        let mut saw_interior_wrap_shift = false;
        #[cfg(debug_assertions)]
        let mut saw_offscreen_round_chip = false;

        for (step, y) in [40.0f32, 44.0, 48.0, 52.0, 48.0, 44.0].into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, y);
                    false
                });
            }
            strict.frame(1.0 / 120.0);
            copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale} step={step}: verify mismatch");
            assert_bit_exact(&copy, &fresh, &format!("active_corner_arc scale={scale} step={step}"));
            max_kept = max_kept.max(copy.paint.keep.or_init().last_kept);

            #[cfg(debug_assertions)]
            {
                // `chip-1` (layout y=36..64 -> screen y=-16..24) and `chip-9` (layout y=324..352
                // -> screen y=272..312) straddle the top and bottom r=20 corner arcs and must bail.
                for corner_key in ["chip-1", "chip-9"] {
                    let idx = node_idx_by_key(&strict, corner_key);
                    assert!(
                        strict.paint.keep.or_init().verify_shift[idx].is_none(),
                        "scale={scale} step={step}: {corner_key} crossing active r=20 corner arc must bail"
                    );
                }
                let wrap4 = node_idx_by_key(&strict, "wrap-4");
                if strict.paint.keep.or_init().verify_shift[wrap4].is_some_and(|p| p.mode == ShiftMode::Visible) {
                    saw_interior_wrap_shift = true;
                }
                if (15..20).step_by(2).any(|i| {
                    let idx = node_idx_by_key(&strict, &format!("chip-{i}"));
                    strict.paint.keep.or_init().verify_shift[idx].is_some_and(|p| p.mode == ShiftMode::Offscreen)
                }) {
                    saw_offscreen_round_chip = true;
                }
            }
        }

        assert!(max_kept > 0, "scale={scale}: corner-clear interior chips must shift-reuse");
        #[cfg(debug_assertions)]
        {
            assert!(saw_interior_wrap_shift, "scale={scale}: corner-clear wrap-4 row must shift-reuse visibly");
            assert!(saw_offscreen_round_chip, "scale={scale}: far-offscreen rounded chip must skip via SHIFT_OFF");
        }

        // Dirtying a child inside a previously shifted rounded chip must still match fresh paint.
        copy.update(|s, _| s.accent = true);
        copy.frame(1.0 / 120.0);
        fresh.update(|s, _| s.accent = true);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 120.0);
        assert_bit_exact(&copy, &fresh, &format!("active_corner_dirty_child scale={scale}"));
    }
}

#[test]
fn mix_round_mask_and_scale_anchors_xor_invariance() {
    use crate::runtime::paint::inh::{
        Inh, InhCold, InhMod, inh_base_key, mix_round_mask, mix_scale_anchors,
    };
    let p = Inh::default();
    let m = InhMod::DEFAULT;
    let dflt = InhCold::DEFAULT;
    assert_eq!(mix_round_mask(None), 0);
    assert_eq!(mix_scale_anchors(&dflt), 0);

    let base0 = inh_base_key(&p, &m, &dflt, true);
    assert_eq!(base0, inh_base_key(&p, &m, &dflt, false));

    let r1 = Some(([0.0, 0.0, 300.0, 200.0], [12.0; 4]));
    let r2 = Some(([0.0, 0.0, 300.0, 420.0], [12.0; 4]));
    let c1 = InhCold { rounded: r1, ..dflt };
    let c2 = InhCold { rounded: r2, ..dflt };
    let b1 = inh_base_key(&p, &m, &c1, false);
    let b2 = inh_base_key(&p, &m, &c2, false);
    assert_ne!(b1, base0);
    assert_ne!(b1, b2);
    assert_eq!(b1 ^ mix_round_mask(r1), base0);
    assert_eq!(b1 ^ mix_round_mask(r1) ^ mix_round_mask(r2), b2);

    let a1 = InhCold {
        in_scroll: true,
        has_exact_anchor: true,
        anchor: [120.0, 80.0],
        anchor_to: [120.0, 80.0],
        still: (0.85, [120.0, 80.0], [120.0, 80.0]),
        held: (0.85, [120.0, 80.0], [120.0, 80.0]),
        exact_anchor_y: 160.0,
        exact_anchor_to_y: 160.0,
        ..dflt
    };
    let a2 = InhCold {
        anchor: [120.0, 64.0],
        anchor_to: [120.0, 64.0],
        still: (0.85, [120.0, 64.0], [120.0, 64.0]),
        held: (0.85, [120.0, 64.0], [120.0, 64.0]),
        exact_anchor_y: 128.0,
        exact_anchor_to_y: 128.0,
        ..a1
    };
    let ba1 = inh_base_key(&p, &m, &a1, false);
    let ba2 = inh_base_key(&p, &m, &a2, false);
    assert_ne!(ba1, ba2);
    assert_eq!(ba1 ^ mix_scale_anchors(&a1) ^ mix_scale_anchors(&a2), ba2);

    // Changing the scale factor itself must NOT be masked out by `mix_scale_anchors`.
    let a3 = InhCold { still: (0.9, a2.still.1, a2.still.2), ..a2 };
    assert_ne!(ba1 ^ mix_scale_anchors(&a1) ^ mix_scale_anchors(&a3), inh_base_key(&p, &m, &a3, false));
}

#[test]
fn animating_rounded_clip_reuses_stationary_content_strict() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use crate::Spring;
    const GROW: Spring = Spring::new(0.25, 0.0);

    fn view(height: &f32, _: &mut Cx<f32>) -> El {
        let rows = col()
            .key("rows")
            .absolute(0.0, 0.0)
            .w(300.0)
            .children((0..120).map(|i| {
                el().key(format!("row-{i}"))
                    .h(6.0)
                    .child(text(format!("item-{i:03}")).font(TextStyle::new(10.0, 400.0)))
            }));
        el().w_full().h_full().child(
            el().key("panel")
                .absolute(0.0, 0.0)
                .size(300.0, *height)
                .corners([12.0; 4])
                .clip_rounded(0.0)
                .frame_motion(GROW)
                .child(rows),
        )
    }

    for scale in [1.0f32, 1.5, 2.0] {
        let mut strict = Runtime::new(240.0, view, (400.0, 800.0), Env::new(true, scale));
        let mut copy = Runtime::new(240.0, view, (400.0, 800.0), Env::new(true, scale));
        let mut fresh = Runtime::new(240.0, view, (400.0, 800.0), Env::new(true, scale));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            while r.frame(1.0 / 60.0) {}
        }
        copy.paint.keep.or_insert().force_copy = true;

        // Grow 240 -> 720, then shrink 720 -> 14 (crossing below 2 * radius = 24 to test clamping).
        for (phase, target) in [("grow", 720.0f32), ("shrink", 14.0)] {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(|h, _| *h = target);
            }
            let mut max_kept = 0usize;
            #[cfg(debug_assertions)]
            let mut saw_vis = false;
            #[cfg(debug_assertions)]
            let mut saw_off = false;
            for frame in 0..90 {
                let more_s = strict.frame(1.0 / 60.0);
                let more_c = copy.frame(1.0 / 60.0);
                fresh.paint.keep.or_insert().off_once = true;
                let more_f = fresh.frame(1.0 / 60.0);
                assert_eq!(
                    strict.paint_keep_mismatches(),
                    0,
                    "scale={scale} {phase} frame={frame}: strict mismatch"
                );
                assert_bit_exact(&copy, &fresh, &format!("anim_round scale={scale} {phase} f={frame}"));
                let kept = copy.paint.keep.or_init().last_kept;
                if more_c {
                    max_kept = max_kept.max(kept);
                }
                #[cfg(debug_assertions)]
                {
                    let sk = strict.paint.keep.or_init();
                    let r2 = node_idx_by_key(&strict, "row-2");
                    let r110 = node_idx_by_key(&strict, "row-110");
                    if sk.verify_shift[r2].is_some_and(|p| p.mode == ShiftMode::Visible && p.moving.rounded_changed) {
                        saw_vis = true;
                    }
                    if sk.verify_shift[r110].is_some_and(|p| p.mode == ShiftMode::Offscreen && p.moving.rounded_changed) {
                        saw_off = true;
                    }
                }
                if !more_s && !more_c && !more_f {
                    break;
                }
            }
            assert!(
                max_kept >= 180,
                "scale={scale} {phase}: expected most of 240 row/text nodes kept, got {max_kept}"
            );
            #[cfg(debug_assertions)]
            {
                assert!(saw_vis, "scale={scale} {phase}: expected visible row reuse across rounded clip resize");
                assert!(saw_off, "scale={scale} {phase}: expected offscreen row reuse across rounded clip resize");
            }
        }
    }
}

#[test]
fn scrolled_rounded_cards_with_inner_clip_and_scale_reuse_strict() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);

    fn view(spacer: &f32, _: &mut Cx<f32>) -> El {
        let mut feed = col().key("feed").w(360.0).gap(12.0);
        if *spacer > 0.0 {
            feed = feed.child(el().key("spacer").size(360.0, *spacer));
        }
        for i in 0..16 {
            let card = col()
                .key(format!("card-{i}"))
                .size(340.0, 240.0)
                .px(16.0)
                .py(56.0)
                .gap(12.0)
                .radius(12.0)
                .clip_rounded(12.0)
                .fill(rgb(0.16, 0.19, 0.24))
                .child(
                    el().key(format!("clip-{i}"))
                        .size(260.0, 28.0)
                        .clip_soft(0.0)
                        .fill(rgb(0.22, 0.26, 0.32))
                        .child(
                            text(format!("clipped-card-line-{i:02}"))
                                .key(format!("clip-txt-{i}"))
                                .font(TextStyle::new(12.0, 400.0)),
                        ),
                )
                .child(
                    el().key(format!("scale-{i}"))
                        .size(260.0, 28.0)
                        .scale(0.85)
                        .child(
                            text(format!("scaled-card-line-{i:02}"))
                                .key(format!("scale-txt-{i}"))
                                .font(TextStyle::new(12.0, 400.0)),
                        ),
                )
                .child(
                    el().key(format!("plain-{i}"))
                        .size(260.0, 24.0)
                        .fill(rgb(0.20, 0.24, 0.30)),
                );
            feed = feed.child(card);
        }
        col()
            .key("vp")
            .size(380.0, 640.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(feed)
    }

    for (label, spacer, start_y) in [("near", 0.0f32, 60.0f32), ("deep", 8250.0, 8320.0)] {
        for scale in [1.0f32, 2.0, 2.625] {
            let mut strict = Runtime::new(spacer, view, (380.0, 640.0), Env::new(true, scale));
            let mut copy = Runtime::new(spacer, view, (380.0, 640.0), Env::new(true, scale));
            let mut fresh = Runtime::new(spacer, view, (380.0, 640.0), Env::new(true, scale));
            strict.set_paint_keep_strict(true);
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.frame(0.0);
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, start_y);
                    false
                });
                while r.frame(1.0 / 60.0) {}
            }
            copy.paint.keep.or_insert().force_copy = true;

            let mut y = start_y;
            let mut total_kept = 0usize;
            #[cfg(debug_assertions)]
            let (mut clip_hits, mut scale_hits, mut plain_hits) = (0usize, 0usize, 0usize);
            for (step, dy) in [3.375f32, 7.25, 11.5, -4.75, 15.125, 2.5, 9.0, -6.25].into_iter().enumerate() {
                y += dy;
                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.update_if(|_, tx| {
                        tx.scroll_to_instant("vp", 0.0, y);
                        false
                    });
                }
                strict.frame(1.0 / 120.0);
                copy.frame(1.0 / 120.0);
                fresh.paint.keep.or_insert().off_once = true;
                fresh.frame(1.0 / 120.0);

                assert_eq!(
                    strict.paint_keep_mismatches(),
                    0,
                    "{label} scale={scale} step={step}: strict mismatch"
                );
                assert_bit_exact(&copy, &fresh, &format!("moving_clip {label} scale={scale} step={step}"));
                for idx in 0..copy.paint.inh_scratch.len() {
                    let c1 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx]);
                    let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]);
                    assert_eq!(c1.anchor, c2.anchor, "{label} scale={scale} step={step} node {idx}: anchor");
                    assert_eq!(c1.anchor_to, c2.anchor_to, "{label} scale={scale} step={step} node {idx}: anchor_to");
                    assert_eq!(c1.exact_anchor_y, c2.exact_anchor_y, "{label} scale={scale} step={step} node {idx}: exact_anchor_y");
                }
                total_kept += copy.paint.keep.or_init().last_kept;

                #[cfg(debug_assertions)]
                {
                    let sk = strict.paint.keep.or_init();
                    for i in 0..16 {
                        let ci = node_idx_by_key(&strict, &format!("clip-{i}"));
                        let si = node_idx_by_key(&strict, &format!("scale-txt-{i}"));
                        let pi = node_idx_by_key(&strict, &format!("plain-{i}"));
                        if sk.verify_shift[ci].is_some_and(|p| p.mode == ShiftMode::Visible) {
                            clip_hits += 1;
                        }
                        if sk.verify_shift[si].is_some_and(|p| p.mode == ShiftMode::Visible) {
                            scale_hits += 1;
                        }
                        if sk.verify_shift[pi].is_some_and(|p| p.mode == ShiftMode::Visible) {
                            plain_hits += 1;
                        }
                    }
                }
            }

            assert!(total_kept > 0, "{label} scale={scale}: expected PaintKeep reuse");
            #[cfg(debug_assertions)]
            {
                assert!(plain_hits > 0, "{label} scale={scale}: expected plain child reuse (plain={plain_hits} clip={clip_hits} scale={scale_hits})");
                assert!(clip_hits > 0, "{label} scale={scale}: expected inner rect-clip reuse (plain={plain_hits} clip={clip_hits} scale={scale_hits})");
                let deep_non_pow2 = spacer > 0.0 && !is_pow2_scale(scale);
                if deep_non_pow2 {
                    assert_eq!(scale_hits, 0, "{label} scale={scale}: scaled child must fail closed on has_scroll_err");
                } else {
                    assert!(scale_hits > 0, "{label} scale={scale}: expected scaled text reuse (plain={plain_hits} clip={clip_hits} scale={scale_hits})");
                }
            }
        }
    }
}

#[test]
fn scroll_inside_scale_fails_closed_strict() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().w(300.0).gap(8.0);
        for i in 0..20 {
            list = list.child(
                el().key(format!("row-{i}"))
                    .size(280.0, 32.0)
                    .fill(rgb(0.2, 0.25, 0.32))
                    .child(text(format!("inner-{i:02}")).font(TextStyle::new(12.0, 400.0))),
            );
        }
        el().size(400.0, 400.0).scale(0.8).child(
            col()
                .key("vp")
                .size(320.0, 320.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut strict = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    let mut copy = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    strict.set_paint_keep_strict(true);
    for r in [&mut strict, &mut copy, &mut fresh] {
        while r.frame(1.0 / 60.0) {}
    }
    copy.paint.keep.or_insert().force_copy = true;
    for y in [10.0f32, 20.0, 35.0] {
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
        assert_eq!(strict.paint_keep_mismatches(), 0, "y={y}: strict mismatch");
        assert_bit_exact(&copy, &fresh, &format!("scroll_in_scale y={y}"));
        #[cfg(debug_assertions)]
        for i in 0..20 {
            let idx = node_idx_by_key(&strict, &format!("row-{i}"));
            assert!(
                strict.paint.keep.or_init().verify_shift[idx].is_none(),
                "y={y} row-{i}: scroll below scale must not shift-reuse"
            );
        }
    }
}

fn assert_inh_clips_exact<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    for idx in 0..rt.paint.inh_scratch.len() {
        let c1 = rt.paint.inh_clip_of(&rt.paint.inh_scratch[idx]);
        let c2 = fresh.paint.inh_clip_of(&fresh.paint.inh_scratch[idx]);
        let p1 = rt.paint.inh_paint_clip_of(&rt.paint.inh_scratch[idx]);
        let p2 = fresh.paint.inh_paint_clip_of(&fresh.paint.inh_scratch[idx]);
        assert_eq!(c1.map(f32::to_bits), c2.map(f32::to_bits), "{label}: node {idx} inh clip diverged: {c1:?} vs {c2:?}");
        assert_eq!(p1.map(f32::to_bits), p2.map(f32::to_bits), "{label}: node {idx} inh paint_clip diverged: {p1:?} vs {p2:?}");
    }
}

#[test]
fn inset_horizontal_scroll_under_rounded_clip_keeps_ancestor_clip_strict() {
    fn view(&radius: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 64.0).child(
            el().key("frame")
                .size(180.0, 32.0)
                .clip_rounded(radius)
                .child(
                    row()
                        .key("vp")
                        .absolute(0.0, 4.0)
                        .size(180.0, 22.0)
                        .scroll_x()
                        .child(el().key("item-0").size(80.0, 22.0).shrink_by(0.0))
                        .child(
                            el().key("item-1")
                                .size(80.0, 22.0)
                                .shrink_by(0.0)
                                .child(el().key("box-1").size(32.0, 12.0).fill(Color::WHITE)),
                        )
                        .child(
                            row()
                                .key("item-2")
                                .size(80.0, 22.0)
                                .shrink_by(0.0)
                                .opacity(0.8)
                                .child(el().size(18.0, 12.0).fill(rgb(0.4, 0.7, 0.9)))
                                .child(el().size(18.0, 12.0).fill(rgb(0.9, 0.5, 0.3))),
                        )
                        .child(el().key("item-3").size(80.0, 22.0).shrink_by(0.0)),
                ),
        )
    }

    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for scale in [1.0f32, 2.0] {
            for radius in [0.0f32, 8.0] {
                let mut strict = Runtime::new(radius, view, (240.0, 64.0), Env::new(true, scale));
                let mut copy = Runtime::new(radius, view, (240.0, 64.0), Env::new(true, scale));
                let mut fresh = Runtime::new(radius, view, (240.0, 64.0), Env::new(true, scale));
                strict.set_paint_keep_strict(true);
                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.frame(0.0);
                }
                if radius > 0.0 && !spatial {
                    let vp = node_idx_by_key(&strict, "vp");
                    let vh = strict.paint.inh_scratch[vp];
                    let (mask, _) = strict.paint.inh_cold_of(&vh).rounded
                        .expect("inset scroll_x must retain ancestor rounded mask");
                    let pc = strict.paint.inh_paint_clip_of(&vh);
                    assert_ne!(
                        crate::runtime::rect::intersect(pc, mask),
                        mask,
                        "scale={scale}: inset scroll_x paint_clip must cut ancestor rounded mask"
                    );
                    let item1 = node_idx_by_key(&strict, "item-1");
                    assert_ne!(
                        strict.paint.keep.or_init().shift[item1].flags & HAS_LAYER,
                        0,
                        "scale={scale}: item-1 must open the rounded-clip wrapper layer"
                    );
                }
                copy.set_paint_keep_copies(true);
                let mut saw_child_reuse = false;
                let deltas = std::iter::repeat_n(-7.5f32, 16).chain(std::iter::repeat_n(7.5, 4));
                for (step, dx) in deltas.enumerate() {
                    for r in [&mut strict, &mut copy, &mut fresh] {
                        r.wheel_xy(40.0, 12.0, dx, 0.0);
                    }
                    strict.frame(1.0 / 60.0);
                    copy.frame(1.0 / 60.0);
                    fresh.paint.keep.or_insert().off_once = true;
                    fresh.frame(1.0 / 60.0);

                    let label = format!("inset_scroll_x spatial={spatial} scale={scale} r={radius} step={step}");
                    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
                    assert_bit_exact(&copy, &fresh, &label);
                    assert_inh_clips_exact(&copy, &fresh, &label);
                    #[cfg(debug_assertions)]
                    if radius > 0.0 && !spatial {
                        let item1 = node_idx_by_key(&strict, "item-1");
                        let box1 = node_idx_by_key(&strict, "box-1");
                        let sk = strict.paint.keep.or_init();
                        assert!(sk.verify_shift[item1].is_none(), "{label}: wrapper layer item-1 must not shift-reuse");
                        if sk.verify_shift[box1].is_some_and(|p| p.mode == ShiftMode::Visible) {
                            saw_child_reuse = true;
                        }
                    }
                }
                #[cfg(debug_assertions)]
                if radius > 0.0 && !spatial {
                    assert!(saw_child_reuse, "scale={scale}: child inside wrapper layer should still shift-reuse");
                }
                let _ = saw_child_reuse;
            }
        }
    }
}

#[test]
fn inset_vertical_scroll_under_rounded_clip_keeps_ancestor_clip_strict() {
    fn view(&radius: &f32, _: &mut Cx<f32>) -> El {
        el().size(64.0, 240.0).child(
            el().key("frame")
                .size(32.0, 180.0)
                .clip_rounded(radius)
                .child(
                    col()
                        .key("vp")
                        .absolute(4.0, 0.0)
                        .size(22.0, 180.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(el().key("item-0").size(22.0, 80.0).shrink_by(0.0))
                        .child(
                            el().key("item-1")
                                .size(22.0, 80.0)
                                .shrink_by(0.0)
                                .child(el().key("box-1").size(12.0, 32.0).fill(Color::WHITE)),
                        )
                        .child(el().key("item-2").size(22.0, 80.0).shrink_by(0.0))
                        .child(el().key("item-3").size(22.0, 80.0).shrink_by(0.0)),
                ),
        )
    }

    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        for scale in [1.0f32, 2.0] {
            for radius in [0.0f32, 8.0] {
                let mut strict = Runtime::new(radius, view, (64.0, 240.0), Env::new(true, scale));
                let mut copy = Runtime::new(radius, view, (64.0, 240.0), Env::new(true, scale));
                let mut fresh = Runtime::new(radius, view, (64.0, 240.0), Env::new(true, scale));
                strict.set_paint_keep_strict(true);
                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.set_wheel_glide(false);
                    r.frame(0.0);
                }
                copy.set_paint_keep_copies(true);
                let deltas = std::iter::repeat_n(-7.5f32, 16).chain(std::iter::repeat_n(7.5, 4));
                for (step, dy) in deltas.enumerate() {
                    for r in [&mut strict, &mut copy, &mut fresh] {
                        r.wheel_xy(12.0, 40.0, 0.0, dy);
                    }
                    strict.frame(1.0 / 60.0);
                    copy.frame(1.0 / 60.0);
                    fresh.paint.keep.or_insert().off_once = true;
                    fresh.frame(1.0 / 60.0);

                    let label = format!("inset_scroll_y spatial={spatial} scale={scale} r={radius} step={step}");
                    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
                    assert_bit_exact(&copy, &fresh, &label);
                    assert_inh_clips_exact(&copy, &fresh, &label);
                }
            }
        }
    }
}

#[test]
fn inset_layout_shift_under_rounded_clip_keeps_ancestor_clip_strict() {
    fn view(&lead: &f32, _: &mut Cx<f32>) -> El {
        el().size(240.0, 64.0).child(
            el().size(180.0, 32.0).clip_rounded(8.0).child(
                row()
                    .absolute(0.0, 4.0)
                    .size(180.0, 22.0)
                    .clip_soft(0.0)
                    .child(el().key("lead").size(lead, 22.0).shrink_by(0.0))
                    .child(
                        el().key("item")
                            .size(60.0, 22.0)
                            .shrink_by(0.0)
                            .child(el().key("box").size(24.0, 12.0).fill(Color::WHITE)),
                    ),
            ),
        )
    }

    for spatial in [false, true] {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        let mut strict = Runtime::new(40.0, view, (240.0, 64.0), Env::new(true, 2.0));
        let mut copy = Runtime::new(40.0, view, (240.0, 64.0), Env::new(true, 2.0));
        let mut fresh = Runtime::new(40.0, view, (240.0, 64.0), Env::new(true, 2.0));
        strict.set_paint_keep_strict(true);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.frame(0.0);
        }
        copy.set_paint_keep_copies(true);
        for (step, lead) in [48.0f32, 56.0, 64.0, 52.0, 36.0].into_iter().enumerate() {
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update(|w, _| *w = lead);
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            let label = format!("inset_layout_shift spatial={spatial} step={step}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
            assert_bit_exact(&copy, &fresh, &label);
            assert_inh_clips_exact(&copy, &fresh, &label);
        }
    }
}

#[test]
fn offscreen_inner_clip_crossing_stationary_rounded_mask_stays_strict() {
    fn view(&_: &(), _: &mut Cx<()>) -> El {
        // Tall rounded `clip_in_scroll` body inside a horizontal scroller: row 1 sits below the
        // 120 pt viewport (offscreen) while still vertically inside the rounded mask, and its
        // `clip_soft(0.0)` cells cross the mask's horizontal edges during `wheel_xy`.
        let make_row = |key: &'static str, h: f32| {
            row().key(key).w(600.0).h(h).shrink_by(0.0).children((0..6).map(|c| {
                col()
                    .key(format!("c{c}"))
                    .size(100.0, h)
                    .shrink_by(0.0)
                    .clip_soft(0.0)
                    .child(el().key("in").size(40.0, 12.0).fill(rgb(0.8, 0.8, 0.8)))
            }))
        };
        let body = col()
            .key("tbc")
            .w(600.0)
            .clip_rounded(3.0)
            .clip_in_scroll()
            .child(make_row("r0", 220.0))
            .child(make_row("r1", 40.0));
        col().size(240.0, 120.0).child(
            col().key("hscroll").size(220.0, 260.0).scroll_x().child(body),
        )
    }

    for scale in [1.5f32, 1.8] {
        for spatial in [false, true] {
            let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
            let mut strict = Runtime::new((), view, (240.0, 120.0), Env::new(true, scale));
            let mut copy = Runtime::new((), view, (240.0, 120.0), Env::new(true, scale));
            let mut fresh = Runtime::new((), view, (240.0, 120.0), Env::new(true, scale));
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.set_wheel_glide(false);
                r.frame(0.0);
            }
            strict.set_paint_keep_strict(true);
            copy.set_paint_keep_copies(true);
            for (step, dx) in [-47.3f32, -120.0, -180.0, 220.0, -60.0].into_iter().enumerate() {
                for r in [&mut strict, &mut copy, &mut fresh] {
                    r.wheel_xy(100.0, 50.0, dx, 0.0);
                }
                strict.frame(1.0 / 60.0);
                copy.frame(1.0 / 60.0);
                fresh.paint.keep.or_insert().off_once = true;
                fresh.frame(1.0 / 60.0);
                let label = format!("offscreen_rounded_hscroll scale={scale} spatial={spatial} step={step}");
                assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
                assert_bit_exact(&copy, &fresh, &label);
            }
        }
    }
}

#[test]
fn offscreen_inner_clip_layout_shift_non_pow2_scale_keeps_exact_clip() {
    fn view(&lead: &f32, _: &mut Cx<f32>) -> El {
        col().size(200.0, 120.0).scroll(ScrollSpec::default()).child(
            row()
                .key("strip")
                .w(600.0)
                .h(32.0)
                .mt(105.0)
                .clip_soft(0.0)
                .child(el().key("lead").size(lead, 32.0).shrink_by(0.0))
                .child(
                    col()
                        .key("off-cell")
                        .size(80.0, 32.0)
                        .shrink_by(0.0)
                        .clip_soft(0.0)
                        .child(el().key("in").size(20.0, 10.0).fill(Color::WHITE)),
                ),
        )
    }

    let mut strict = Runtime::new(260.0, view, (200.0, 120.0), Env::new(true, 1.8));
    let mut copy = Runtime::new(260.0, view, (200.0, 120.0), Env::new(true, 1.8));
    let mut fresh = Runtime::new(260.0, view, (200.0, 120.0), Env::new(true, 1.8));
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
    }
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    for (step, lead) in [280.0f32, 310.0, 290.0].into_iter().enumerate() {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|w, _| *w = lead);
        }
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        let label = format!("offscreen_ls_1.8 step={step}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
        assert_inh_clips_exact(&copy, &fresh, &label);
    }
}
