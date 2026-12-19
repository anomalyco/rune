#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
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
