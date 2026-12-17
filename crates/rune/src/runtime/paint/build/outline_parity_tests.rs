//! Kitchen-sink bit-exact `Instance` + `PaintKeep` strict parity tests across fractional scales
//! `[1.0, 1.25, 1.5, 2.0]` exercising all cold-outlined paint, layer, primitive, and observer
//! boundaries from #8077.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::color_matrix::ColorMatrix;
use crate::render::Instance;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Shadow, col, effect, el, row, text,
};

#[derive(Default)]
struct KitchenSinkState {
    toggle: bool,
    extra_rows: usize,
    layout_calls: usize,
    drawn_calls: usize,
    visible_calls: usize,
    at_bottom_calls: usize,
}

fn kitchen_sink_view(s: &KitchenSinkState, _: &mut Cx<KitchenSinkState>) -> El {
    let accent = if s.toggle {
        Color::srgb_u8(230, 110, 60)
    } else {
        Color::srgb_u8(64, 140, 235)
    };
    let card_bg = Color::srgb_u8(32, 36, 46);
    let mut rows = Vec::with_capacity(6 + s.extra_rows);
    rows.push(
        el().key("sticky_hdr")
            .w_full()
            .h(24.0)
            .sticky_top(0.0)
            .fill(Color::srgb_u8(42, 48, 62))
            .child(text("Sticky Header").color(Color::WHITE)),
    );
    for idx in 0..(5 + s.extra_rows) {
        rows.push(
            el().key(format!("row_{idx}"))
                .w_full()
                .h(32.0)
                .fill(if idx % 2 == 0 {
                    Color::srgb_u8(24, 28, 36)
                } else {
                    Color::srgb_u8(30, 34, 44)
                })
                .child(text(format!("Row item {idx}")).color(Color::srgb_u8(220, 224, 232))),
        );
    }

    let scroll_panel = col()
        .key("scroll_panel")
        .size(180.0, 120.0)
        .scroll(ScrollSpec::default())
        .on_at_bottom(|st: &mut KitchenSinkState, _| st.at_bottom_calls += 1)
        .child(
            col()
                .key("growth_stack")
                .w_full()
                .growth(GrowthSpec::default())
                .children(rows),
        );

    let effects_panel = col()
        .key("effects_panel")
        .size(180.0, 140.0)
        .gap(4.0)
        .clip_rounded(10.0)
        .fill(card_bg)
        .child(
            row()
                .key("grad_and_shadows")
                .w_full()
                .h(28.0)
                .gap(4.0)
                .child(
                    el().key("shadow_box")
                        .size(48.0, 24.0)
                        .radius(6.0)
                        .fill(accent)
                        .border(1.0, Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow {
                            x: 0.0,
                            y: 2.0,
                            blur: 6.0,
                            spread: 1.0,
                            color: Color::BLACK.alpha(0.45),
                            inset: false,
                        })
                        .box_shadow(Shadow {
                            x: 0.0,
                            y: 1.0,
                            blur: 3.0,
                            spread: 0.0,
                            color: Color::WHITE.alpha(0.25),
                            inset: true,
                        }),
                )
                .child(
                    el().key("dashed_box")
                        .size(48.0, 24.0)
                        .radius(4.0)
                        .fill(Color::srgb_u8(48, 54, 68))
                        .border(1.5, accent)
                        .border_dash(4.0, 2.0)
                        .outline(1.0, 2.0, Color::WHITE.alpha(0.6)),
                )
                .child(
                    el().key("radial_box")
                        .size(48.0, 24.0)
                        .radius(6.0)
                        .gradient(accent, Color::srgb_u8(20, 24, 34))
                        .radial_gradient(
                            [0.5, 0.5],
                            18.0f32,
                            [(0.0, Color::WHITE.alpha(0.4)), (1.0, Color::TRANSPARENT)],
                        ),
                ),
        )
        .child(
            row()
                .key("layers_row")
                .w_full()
                .h(32.0)
                .gap(4.0)
                .child(
                    el().key("backdrop_card")
                        .size(44.0, 28.0)
                        .radius(6.0)
                        .backdrop_blur(4.0)
                        .fill(Color::WHITE.alpha(0.15)),
                )
                .child(
                    el().key("cutout_card")
                        .size(44.0, 28.0)
                        .fill(accent)
                        .cutout_circle([22.0, 14.0], 4.0, 6.0),
                )
                .child(
                    el().key("mask_card")
                        .size(44.0, 28.0)
                        .fill(Color::srgb_u8(90, 160, 120))
                        .mask_fade_y(4.0, 4.0)
                        .brightness(1.15)
                        .color_matrix(ColorMatrix::sepia(0.25)),
                ),
        )
        .child(
            row()
                .key("transform_row")
                .w_full()
                .h(36.0)
                .gap(4.0)
                .child(
                    col()
                        .key("scaled_parent")
                        .size(52.0, 30.0)
                        .scale(1.1)
                        .child(
                            el().key("screen_child")
                                .size(24.0, 18.0)
                                .screen_box(true)
                                .fill(Color::srgb_u8(180, 90, 190)),
                        ),
                )
                .child(
                    el().key("rotated_box")
                        .size(28.0, 20.0)
                        .rotate(0.25)
                        .fill(Color::srgb_u8(220, 180, 70)),
                )
                .child(
                    el().key("cached_leaf")
                        .size(36.0, 24.0)
                        .cache()
                        .fill(Color::srgb_u8(60, 110, 150))
                        .child(text("Cache").color(Color::WHITE)),
                )
                .child(
                    effect(7)
                        .key("fx_slot")
                        .size(28.0, 20.0)
                        .fill(Color::srgba_u8(80, 120, 200, 128)),
                ),
        )
        .child(
            el().key("observer_box")
                .size(120.0, 24.0)
                .opacity(0.85)
                .blur(1.5)
                .fill(accent)
                .on_layout(|st: &mut KitchenSinkState, _| st.layout_calls += 1)
                .on_drawn_layout(|st: &mut KitchenSinkState, _| st.drawn_calls += 1)
                .on_visible(|st: &mut KitchenSinkState, _, _| st.visible_calls += 1)
                .child(text("Observed").color(Color::WHITE)),
        );

    col()
        .key("root")
        .w_full()
        .h_full()
        .padding(8.0)
        .gap(8.0)
        .fill(Color::srgb_u8(16, 18, 24))
        .child(
            row()
                .key("split")
                .w_full()
                .gap(8.0)
                .child(scroll_panel)
                .child(effects_panel),
        )
}

#[test]
fn outlined_paint_and_motion_preserve_bit_exact_instances_and_first_frame_observers() {
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let make_rt = || {
            Runtime::new(
                KitchenSinkState::default(),
                kitchen_sink_view,
                (400.0, 220.0),
                Env::new(true, scale),
            )
        };
        // Run three separate Runtimes with identical frame histories:
        // (a) strict self-verification (set_paint_keep_strict without copies),
        // (b) active PaintKeep copy replay (set_paint_keep_copies),
        // (c) forced-fresh rebuild every frame (paint.keep.off_once = true).
        let mut rt_strict = make_rt();
        rt_strict.set_paint_keep_strict(true);
        let mut rt_copy = make_rt();
        rt_copy.set_paint_keep_copies(true);
        let mut rt_fresh = make_rt();

        let step_all = |strict: &mut Runtime<KitchenSinkState>,
                        copy: &mut Runtime<KitchenSinkState>,
                        fresh: &mut Runtime<KitchenSinkState>,
                        dt: f64,
                        label: &str| {
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            strict.frame(dt);
            copy.frame(dt);
            fresh.frame(dt);
            assert_eq!(
                strict.paint_keep_mismatches(),
                0,
                "scale={scale} ({label}): strict PaintKeep self-verification mismatches",
            );
            let fresh_bytes = bytemuck::cast_slice::<Instance, u8>(fresh.instances());
            assert_eq!(
                bytemuck::cast_slice::<Instance, u8>(strict.instances()),
                fresh_bytes,
                "scale={scale} ({label}): strict Runtime must match forced-fresh byte-for-byte",
            );
            assert_eq!(
                bytemuck::cast_slice::<Instance, u8>(copy.instances()),
                fresh_bytes,
                "scale={scale} ({label}): PaintKeep copy Runtime must match forced-fresh byte-for-byte",
            );
        };

        // Frame 1 (cold paths + observer queuing) and Frame 2 (observer delivery + PaintKeep replay).
        step_all(&mut rt_strict, &mut rt_copy, &mut rt_fresh, 0.0, "frame1");
        step_all(&mut rt_strict, &mut rt_copy, &mut rt_fresh, 1.0 / 60.0, "frame2");
        for (mode, rt) in [("strict", &rt_strict), ("copy", &rt_copy), ("fresh", &rt_fresh)] {
            assert!(
                rt.state.layout_calls >= 1,
                "scale={scale} ({mode}): first-frame on_layout must fire",
            );
            assert!(
                rt.state.drawn_calls >= 1,
                "scale={scale} ({mode}): first-frame on_drawn_layout must fire",
            );
            assert!(
                rt.state.visible_calls >= 1,
                "scale={scale} ({mode}): first-frame on_visible must fire",
            );
            assert!(
                rt.state.at_bottom_calls >= 1,
                "scale={scale} ({mode}): first-frame on_at_bottom must fire",
            );
        }

        // Toggle state + add growth rows + scroll across identical histories on all three Runtimes.
        for rt in [&mut rt_strict, &mut rt_copy, &mut rt_fresh] {
            rt.update(|s, tx| {
                s.toggle = true;
                s.extra_rows = 2;
                tx.scroll_to("scroll_panel", 0.0, 28.0);
            });
        }
        for step in 0..4 {
            step_all(
                &mut rt_strict,
                &mut rt_copy,
                &mut rt_fresh,
                1.0 / 60.0,
                &format!("scroll_step_{step}"),
            );
        }

        // Exercise outlined cold snapshot and headless paths too.
        let snap = rt_copy.frame_snapshot(0.0);
        assert!(
            !snap.snapshot.commands.is_empty(),
            "scale={scale}: frame_snapshot must emit commands through outlined snapshot paths",
        );
        let _ = rt_copy.step_headless(1.0 / 60.0);
    }
}