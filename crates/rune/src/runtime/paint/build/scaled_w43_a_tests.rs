//! Regression tests for isolated scaled repaint scratch isolation, side-table truncation,
//! safe offscreen subtree culling, scroll-viewport `clip_in_scroll` parity when `write_drawn == false`,
//! and atlas-replacement page-epoch stamp invalidation.

use super::tests::{font_px, instance_bytes};
use crate::render::Instance;
use crate::{Align, Color, Cx, El, Env, Live, Runtime, ScrollSpec, Side, col, el, text};

fn fill_matches(inst: &Instance, color: Color, srgb_blend: bool) -> bool {
    let want = if srgb_blend { color.premul_srgb(1.0) } else { color.premul(1.0) };
    (0..4).all(|k| (inst.fill[k] - want[k]).abs() < 0.01)
}

#[test]
fn paint_rect_at_scale_zero_side_table_growth_and_preserves_live_scratch() {
    fn dashboard(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col()
            .w_full()
            .h_full()
            .gap(8.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 });
        for i in 0..24 {
            root = root.child(
                el().key(format!("card-{i}"))
                    .size(220.0, 56.0)
                    .clip_soft(0.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(Color { r: 0.15, g: 0.2, b: 0.3, a: 1.0 })
                    .child(text(format!("Card row {i}")).font(font_px(14.0)).color(Color::WHITE)),
            );
        }
        root
    }

    let mut rt = Runtime::new((), dashboard, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let side_lens_before = (
        rt.core().paint.inh_clips.len(),
        rt.core().paint.inh_cold.len(),
        rt.core().paint.inh_mods.len(),
        rt.core().paint.turn_scratch.len(),
    );
    let drawn_before = rt.core().paint.drawn.clone();
    let drawn_scale_before = rt.core().paint.drawn_scale.clone();
    let seen_before = rt.core().paint.seen.clone();

    let first = rt.paint_rect_at_scale([0.0, 0.0, 260.0, 140.0], 2.0).expect("first scaled crop");
    let second = rt.paint_rect_at_scale([0.0, 0.0, 260.0, 140.0], 2.0).expect("second scaled crop");

    assert_eq!(
        instance_bytes(&first.instances),
        instance_bytes(&second.instances),
        "repeated paint_rect_at_scale must be bit-identical"
    );
    assert_eq!(
        (
            rt.core().paint.inh_clips.len(),
            rt.core().paint.inh_cold.len(),
            rt.core().paint.inh_mods.len(),
            rt.core().paint.turn_scratch.len(),
        ),
        side_lens_before,
        "side tables must not grow across repeated isolated scaled walks"
    );
    assert_eq!(rt.core().paint.drawn, drawn_before, "live drawn must stay untouched");
    assert_eq!(rt.core().paint.drawn_scale, drawn_scale_before, "live drawn_scale must stay untouched");
    assert_eq!(rt.core().paint.seen, seen_before, "live seen must stay untouched");
    assert!(
        rt.core().paint.isolated_inh_scratch.capacity() >= rt.core().tree.nodes.len(),
        "window-scope scaled walk must reuse isolated_inh_scratch"
    );

    // Idle rest clears isolated_inh_scratch.
    rt.core_mut().paint.clear_isolated_caches();
    assert_eq!(rt.core().paint.isolated_inh_scratch.capacity(), 0);
}

#[test]
fn paint_rect_at_scale_culling_matches_unculled_across_clipped_shadows_absolute_and_above() {
    fn scene_view(with_dummy_above: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(Color { r: 0.05, g: 0.05, b: 0.07, a: 1.0 })
            .child(
                el().key("vis-card")
                    .absolute(10.0, 10.0)
                    .size(140.0, 60.0)
                    .clip_soft(0.0)
                    .radius(6.0)
                    .fill(Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 })
                    .child(text("Visible").font(font_px(14.0)).color(Color::WHITE)),
            )
            .child(
                el().key("off-clipped")
                    .absolute(500.0, 500.0)
                    .size(160.0, 80.0)
                    .clip_soft(0.0)
                    .fill(Color { r: 0.8, g: 0.2, b: 0.2, a: 1.0 })
                    .child(text("Offscreen clipped").font(font_px(14.0)).color(Color::WHITE)),
            )
            .child(
                el().key("off-unclipped")
                    .absolute(600.0, 600.0)
                    .size(140.0, 60.0)
                    .fill(Color { r: 0.2, g: 0.7, b: 0.3, a: 1.0 })
                    .child(
                        el().size(100.0, 30.0)
                            .fill(Color { r: 0.1, g: 0.5, b: 0.2, a: 1.0 })
                            .child(text("Offscreen pure").font(font_px(12.0)).color(Color::WHITE)),
                    ),
            )
            .child(
                el().key("bleeding-shadow")
                    .absolute(224.0, 20.0)
                    .size(80.0, 60.0)
                    .fill(Color { r: 0.9, g: 0.5, b: 0.1, a: 1.0 })
                    .shadow(0.0, 16.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 0.8 }),
            )
            .child(
                el().key("off-with-abs-child")
                    .absolute(500.0, 10.0)
                    .size(100.0, 60.0)
                    .fill(Color { r: 0.3, g: 0.3, b: 0.3, a: 1.0 })
                    .child(
                        el().key("escaped-child")
                            .absolute(-460.0, 80.0)
                            .size(60.0, 30.0)
                            .fill(Color { r: 0.9, g: 0.9, b: 0.1, a: 1.0 }),
                    ),
            );
        if *with_dummy_above {
            root = root
                .child(el().key("far-anchor").absolute(900.0, 900.0).size(20.0, 20.0))
                .child(
                    el().key("far-overlay")
                        .size(40.0, 20.0)
                        .anchored("far-anchor", Side::Bottom, Align::Start, 0.0),
                );
        }
        root
    }

    let mut rt_culled = Runtime::new(false, scene_view, (1000.0, 1000.0), Env::new(true, 1.0));
    rt_culled.frame(0.0);
    let mut rt_oracle = Runtime::new(true, scene_view, (1000.0, 1000.0), Env::new(true, 1.0));
    rt_oracle.frame(0.0);

    let crop = [0.0, 0.0, 220.0, 160.0];
    let culled = rt_culled.paint_rect_at_scale(crop, 2.0).expect("culled crop");
    let oracle = rt_oracle.paint_rect_at_scale(crop, 2.0).expect("oracle crop");

    assert_eq!(
        instance_bytes(&culled.instances),
        instance_bytes(&oracle.instances),
        "culled paint_rect_at_scale must match unculled oracle bit-for-bit"
    );
}

#[test]
fn paint_rect_at_scale_scroll_clip_in_scroll_exercises_saved_scroll_drawn_without_above() {
    fn scroll_only(with_dummy_above: &bool, _: &mut Cx<bool>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(
                col().key("scroll-box")
                    .absolute(10.0, 10.0)
                    .size(180.0, 100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        el().key("rounded-child")
                            .size(160.0, 140.0)
                            .radius(10.0)
                            .clip_rounded(10.0)
                            .clip_in_scroll()
                            .fill(Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 }),
                    ),
            );
        if *with_dummy_above {
            root = root
                .child(el().key("far-anchor").absolute(380.0, 280.0).size(10.0, 10.0))
                .child(
                    el().key("far-overlay")
                        .size(10.0, 10.0)
                        .anchored("far-anchor", Side::Bottom, Align::Start, 0.0),
                );
        }
        root
    }

    let mut rt_sparse = Runtime::new(false, scroll_only, (400.0, 300.0), Env::new(true, 1.0));
    rt_sparse.frame(0.0);
    assert!(!rt_sparse.core().tree.has_above, "must exercise write_drawn == false");
    assert!(!rt_sparse.core().tree.has_raise, "must exercise write_drawn == false");

    let mut rt_oracle = Runtime::new(true, scroll_only, (400.0, 300.0), Env::new(true, 1.0));
    rt_oracle.frame(0.0);
    assert!(rt_oracle.core().tree.has_above, "oracle forces write_drawn == true");

    let drawn_before = rt_sparse.core().paint.drawn.clone();
    let sparse_shot = rt_sparse.paint_rect_at_scale([0.0, 0.0, 240.0, 220.0], 2.0).expect("sparse scaled crop");
    let oracle_shot = rt_oracle.paint_rect_at_scale([0.0, 0.0, 240.0, 220.0], 2.0).expect("oracle scaled crop");

    assert_eq!(rt_sparse.core().paint.drawn, drawn_before, "saved_scroll_drawn must restore live drawn");
    assert_eq!(
        instance_bytes(&sparse_shot.instances),
        instance_bytes(&oracle_shot.instances),
        "saved_scroll_drawn path must match full write_drawn oracle bit-for-bit"
    );
    // Scroll viewport at [10, 10, 180, 100] scaled 2x clamps rounded-child clip bottom to 220.0 px
    // (NOT unscaled live rect bottom 110.0 px).
    let child_color = Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 };
    let child_inst = sparse_shot
        .instances
        .iter()
        .find(|inst| fill_matches(inst, child_color, sparse_shot.srgb_blend))
        .expect("rounded-child rect must be painted");
    assert!(
        (child_inst.clip[3] - 220.0).abs() <= 1.0,
        "rounded-child clip bottom must be clamped to 2x scroll viewport (220 px), got {:?}",
        child_inst.clip
    );
}

#[test]
fn paint_rect_at_scale_preserves_anchored_overlay_position_and_drawn_state() {
    fn overlay_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(
                el().key("anchor-btn")
                    .absolute(20.0, 130.0)
                    .size(80.0, 28.0)
                    .fill(Color { r: 0.3, g: 0.6, b: 0.3, a: 1.0 }),
            )
            .child(
                el().key("popover")
                    .size(90.0, 32.0)
                    .fill(Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 })
                    .anchored("anchor-btn", Side::Bottom, Align::Start, 4.0),
            )
    }

    let mut rt = Runtime::new((), overlay_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let drawn_before = rt.core().paint.drawn.clone();
    let shot = rt.paint_rect_at_scale([0.0, 0.0, 240.0, 220.0], 2.0).expect("scaled crop");
    assert_eq!(rt.core().paint.drawn, drawn_before, "drawn restored after above walk");
    // Popover sits below anchor-btn at 2x scale: y = (130 + 28 + 4) * 2 = 324.
    let popover_color = Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 };
    let has_popover = shot.instances.iter().any(|inst| {
        fill_matches(inst, popover_color, shot.srgb_blend)
            && (inst.rect[1] - 324.0).abs() <= 2.0
            && (inst.rect[2] - 180.0).abs() <= 2.0
    });
    assert!(has_popover, "anchored popover must paint at exact 2x anchored position");
}

#[test]
fn paint_rect_at_scale_does_not_cull_settled_live_w_frac_or_screen_box_subtrees() {
    struct State {
        w_frac: Live<f32>,
        with_dummy_above: bool,
    }

    fn view(st: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .fill(Color { r: 0.05, g: 0.05, b: 0.07, a: 1.0 })
            // Unclipped parent positioned at x=120..320 with right-anchored `live_w_frac(0.05)`
            // so the parent's own painted rect sits at x=310..320 (outside crop [0..220]), while
            // its in-flow child still renders at x=120..180 INSIDE crop [0..220].
            .child(
                el().key("shrunk-parent")
                    .absolute(120.0, 20.0)
                    .size(200.0, 60.0)
                    .origin(1.0, 0.5)
                    .live_w_frac(&st.w_frac)
                    .child(
                        el().key("visible-child")
                            .size(60.0, 40.0)
                            .fill(Color { r: 0.2, g: 0.85, b: 0.4, a: 1.0 }),
                    ),
            )
            // Scaled-down parent (0.25x) sitting outside crop [0..220], containing a `screen_box(true)`
            // child that cancels the 0.25x scale back to 1x and reaches into crop [0..220].
            .child(
                el().key("zoomed-parent")
                    .absolute(240.0, 100.0)
                    .size(80.0, 40.0)
                    .scale(0.25)
                    .child(
                        el().key("screen-box-child")
                            .size(160.0, 30.0)
                            .screen_box(true)
                            .fill(Color { r: 0.9, g: 0.3, b: 0.7, a: 1.0 }),
                    ),
            );
        if st.with_dummy_above {
            root = root
                .child(el().key("far-anchor").absolute(750.0, 550.0).size(10.0, 10.0))
                .child(
                    el().key("far-overlay")
                        .size(10.0, 10.0)
                        .anchored("far-anchor", Side::Bottom, Align::Start, 0.0),
                );
        }
        root
    }

    let mut rt_culled = Runtime::new(
        State { w_frac: Live::new(0.05), with_dummy_above: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_culled.frame(0.0);
    rt_culled.frame(1.0);

    let mut rt_oracle = Runtime::new(
        State { w_frac: Live::new(0.05), with_dummy_above: true },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_oracle.frame(0.0);
    rt_oracle.frame(1.0);

    let crop = [0.0, 0.0, 220.0, 180.0];
    let culled = rt_culled.paint_rect_at_scale(crop, 2.0).expect("culled crop");
    let oracle = rt_oracle.paint_rect_at_scale(crop, 2.0).expect("oracle crop");

    assert_eq!(
        instance_bytes(&culled.instances),
        instance_bytes(&oracle.instances),
        "live_w_frac and screen_box subtrees must match unculled oracle bit-for-bit"
    );
    let visible_child_color = Color { r: 0.2, g: 0.85, b: 0.4, a: 1.0 };
    let screen_box_color = Color { r: 0.9, g: 0.3, b: 0.7, a: 1.0 };
    assert!(
        culled.instances.iter().any(|inst| fill_matches(inst, visible_child_color, culled.srgb_blend)),
        "in-flow child of live_w_frac-shrunk parent must remain visible"
    );
    assert!(
        culled.instances.iter().any(|inst| fill_matches(inst, screen_box_color, culled.srgb_blend)),
        "screen_box child cancelling ancestor zoom must remain visible"
    );
}