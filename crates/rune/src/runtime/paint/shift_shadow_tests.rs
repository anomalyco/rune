#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::hash::Hasher;

use super::*;
use crate::present::{RetainedLayerId, RetainedLayerSpec};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{
    Color, Cx, El, Env, LineCap, LineJoin, Runtime, ScrollSpec, Shadow, Shape, ShapeGradient,
    StrokeStyle, WheelCurve, WheelEvent, canvas, col, el,
};

fn assert_instances_byte_identical<S: 'static>(copied: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(a.len(), b.len(), "{label}: instance byte count differs");
    assert_eq!(a, b, "{label}: instances are not byte-identical");
}

fn check_scroll(
    state: f32,
    view: fn(&f32, &mut Cx<f32>) -> El,
    vp: (f32, f32),
    scale: f32,
    start: f32,
    end: f32,
    label: &str,
) -> Runtime<f32> {
    let mut rts = [(); 3].map(|_| Runtime::new(state, view, vp, Env::new(true, scale)));
    for r in &mut rts {
        r.frame(0.0);
        if start != 0.0 {
            r.update_if(|_, tx| {
                tx.scroll_to_instant("scroll", 0.0, start);
                false
            });
            r.frame(1.0 / 60.0);
        }
    }
    let [mut strict, mut copy, mut fresh] = rts;
    #[cfg(debug_assertions)]
    strict.set_paint_keep_strict(true);
    copy.paint.keep.or_insert().force_copy = true;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("scroll", 0.0, end);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert!(copy.paint.keep.or_init().last_kept > 0, "{label}: subtree should shift-copy");
    assert_instances_byte_identical(&copy, &fresh, label);
    copy
}

#[test]
fn shadow_scroll_at_4_3_scale_matches_fresh_byte_for_byte_in_both_directions() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |&y_pos: &f32, _: &mut Cx<f32>| {
        col().key("scroll").size(300.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(
            el().size(300.0, 900.0).child(
                el().key("shadow")
                    .size(77.25, 24.0)
                    .absolute(25.0, y_pos)
                    .radius(4.0)
                    .fill(Color::WHITE.alpha(0.5))
                    .shadow(1.0, 8.0, Color::BLACK),
            ),
        )
    };
    // Exact #2939 repro (downward across y=512 px) and reverse direction (upward across y=512 px).
    check_scroll(438.0, view, (300.0, 600.0), 4.0 / 3.0, 0.0, 117.75, "repro down 4/3");
    check_scroll(455.25, view, (300.0, 600.0), 4.0 / 3.0, 234.0, 0.0, "repro up 4/3");
}

#[test]
fn shadow_siblings_match_fresh_byte_for_byte_across_pow2_boundaries_and_scales() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &f32, _: &mut Cx<f32>| {
        col().key("scroll").size(420.0, 720.0).scroll(ScrollSpec { stick_bottom: false }).child(
            el().size(420.0, 1200.0)
                // Large opaque box -> 4 banded shadow instances (`bands::push_shadow_rel`).
                .child(el().key("band").size(160.0, 140.0).absolute(20.0, 420.0).fill(Color::WHITE).shadow(1.0, 8.0, Color::BLACK))
                // Small opaque box -> single outer shadow without hole or bands.
                .child(el().key("opaque").size(60.0, 24.0).absolute(200.0, 420.0).fill(Color::WHITE).shadow(1.0, 8.0, Color::BLACK))
                // Translucent box with positive spread + offset -> cutout `uv` + spread on 1/64 px grid.
                .child(
                    el().key("spread")
                        .size(60.0, 24.0)
                        .absolute(280.0, 420.0)
                        .radius(4.0)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow { x: 1.0, y: 1.0, blur: 8.0, spread: 1.0, color: Color::BLACK, inset: false }),
                )
                // Crisp shadows (`blur == 0.0`): opaque offset, translucent offset with cutout, and spread ring.
                .child(
                    el().key("crisp")
                        .size(60.0, 24.0)
                        .absolute(200.0, 470.0)
                        .fill(Color::WHITE)
                        .box_shadow(Shadow { x: 1.0, y: 1.0, blur: 0.0, spread: 0.0, color: Color::BLACK, inset: false })
                        .box_shadow(Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 1.0, color: Color::BLACK, inset: false }),
                )
                .child(
                    el().key("crisp-hole")
                        .size(60.0, 24.0)
                        .absolute(280.0, 470.0)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow { x: 1.0, y: 1.0, blur: 0.0, spread: 0.0, color: Color::BLACK, inset: false }),
                )
                // Inset shadow inside a bordered box.
                .child(
                    el().key("inset")
                        .size(60.0, 24.0)
                        .absolute(200.0, 520.0)
                        .fill(Color::WHITE)
                        .border(1.0, Color::BLACK)
                        .box_shadow(Shadow { x: 1.0, y: 1.0, blur: 6.0, spread: 0.0, color: Color::BLACK, inset: true }),
                )
                // Non-dyadic point offset even at 1.0x scale crossing y=512 px.
                .child(
                    el().key("frac")
                        .size(60.0, 24.0)
                        .absolute(200.0, 580.0)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow { x: 0.1, y: 0.1, blur: 6.0, spread: 0.1, color: Color::BLACK, inset: false }),
                ),
        )
    };
    for (scale, scroll_y) in [(4.0 / 3.0, 150.0f32), (5.0 / 3.0, 180.0), (1.0, 160.0), (1.25, 160.0), (1.5, 160.0), (2.0, 160.0)] {
        let rt = check_scroll(0.0, view, (420.0, 720.0), scale, 0.0, scroll_y, &format!("shadow siblings scale={scale}"));
        assert!(rt.paint.keep.or_init().last_kept >= 7, "scale={scale}: all 7 shadow subtrees should shift-copy");
        assert_eq!(
            rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Shadow) && q.uv[2] < 0.0).count(),
            4,
            "scale={scale}: large opaque box should emit 4 shadow bands",
        );
    }
}

#[test]
fn dyadic_shadow_offsets_are_unchanged_and_hash_relative_is_position_invariant() {
    // At standard dyadic scales (1.0, 1.25, 1.5, 1.75, 2.0), integer/quarter-pt offsets sit
    // exactly on the 1/64 px grid and keep their exact coordinates unchanged.
    for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
        let mut out = Vec::new();
        let cast = shadow_paint::Caster {
            rect: [100.0, 200.0, 80.0, 32.0],
            radii: [4.0 * scale; 4],
            shape: [4.0 * scale; 4],
            k_px: scale,
            opacity: 1.0,
            srgb: true,
            clip: crate::render::NO_CLIP,
            fade: [0.0; 4],
            hole: Some(4.0 * scale),
            opaque: false,
        };
        let sh = Shadow { x: 0.5, y: 1.0, blur: 8.0, spread: 0.5, color: Color::BLACK, inset: false };
        shadow_paint::push_shadow(&mut out, &sh, Color::BLACK, &cast);
        assert_eq!(out.len(), 1);
        let sp = 0.5 * scale;
        assert_eq!(out[0].rect, [100.0 + 0.5 * scale - sp, 200.0 + 1.0 * scale - sp, 80.0 + 2.0 * sp, 32.0 + 2.0 * sp]);
        assert_eq!(out[0].uv, [0.0 - (0.5 * scale - sp), 0.0 - (1.0 * scale - sp), 80.0, 32.0]);
    }

    // At 4/3 scale across y=584 vs y=427, both translucent cutout shadows and banded opaque
    // shadows produce identical `Instance::hash_relative` hashes.
    let s = 4.0f32 / 3.0;
    let hash_at = |opaque: bool, y: f32| {
        let mut out = Vec::new();
        let cast = shadow_paint::Caster {
            rect: [33.0, y, 220.0, 200.0],
            radii: [4.0 * s; 4],
            shape: [4.0 * s; 4],
            k_px: s,
            opacity: 1.0,
            srgb: true,
            clip: crate::render::NO_CLIP,
            fade: [0.0; 4],
            hole: (!opaque).then_some(4.0 * s),
            opaque,
        };
        let sh = Shadow { x: 0.0, y: 1.0, blur: 8.0, spread: 0.0, color: Color::BLACK, inset: false };
        shadow_paint::push_shadow(&mut out, &sh, Color::BLACK, &cast);
        let mut h = rune_motion::Fx::default();
        for inst in &out {
            inst.hash_relative([33.0, y], &mut h);
        }
        (out.len(), h.finish())
    };
    assert_eq!(hash_at(false, 584.0), hash_at(false, 427.0));
    assert_eq!(hash_at(true, 584.0), hash_at(true, 427.0));
    assert_eq!(hash_at(true, 584.0).0, 4);
}

#[test]
fn hairline_and_shape_siblings_match_fresh_byte_for_byte_across_non_dyadic_scales() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &f32, _: &mut Cx<f32>| {
        let stroke = Shape::new().line([1.0, 1.0], [18.0, 14.0], 1.5, LineCap::Round, Color::WHITE);
        let fill = Shape::new().fill(vec![[1.0, 1.0], [10.0, 18.0], [19.0, 2.0]], Color::WHITE);
        col().key("scroll").size(400.0, 700.0).scroll(ScrollSpec { stick_bottom: false }).child(
            el().size(400.0, 1200.0)
                .child(el().key("hairline").size(80.0, 1.0).hairline().absolute(25.0, 350.0).fill(Color::WHITE))
                .child(canvas(stroke).key("stroke").size(30.0, 24.0).absolute(25.0, 438.0))
                .child(canvas(fill).key("fill").size(30.0, 24.0).absolute(80.0, 438.0)),
        )
    };
    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 2.0] {
        let scroll_y = rune_motion::snap::grid(120.0, scale);
        let rt = check_scroll(0.0, view, (400.0, 700.0), scale, 0.0, scroll_y, &format!("hairline/shape scale={scale}"));
        assert!(rt.paint.keep.or_init().last_kept >= 3, "scale={scale}: hairline and shape subtrees should shift-copy");
    }
}

fn cpu_render_frame<S: 'static>(rt: &Runtime<S>, vp: (f32, f32), scale: f32) -> Vec<u8> {
    let (dw, dh) = ((vp.0 * scale).round() as u32, (vp.1 * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), None, "scrolled shape scene must be CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

#[test]
fn expanded_translucent_stroke_scroll_matches_fresh_instances_and_cpu_raster_across_reversals() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        // Multi-segment diagonal/curved translucent polyline so `push_expanded_stroke` emits
        // `KIND_TRIANGLE` join/miter geometry with non-dyadic fractional local coordinates.
        let pts: Vec<[f32; 2]> = (0..=14)
            .map(|i| {
                let t = i as f32;
                [12.0 + t * 14.5, 48.0 + (t * 0.73).sin() * 29.0 + (t * 0.31).cos() * 7.5]
            })
            .collect();
        let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Miter);
        let stroke = Shape::new().stroke_styled(
            pts,
            false,
            4.5,
            style,
            Color { r: 0.95, g: 0.45, b: 0.2, a: 0.5 },
        );
        let fill = Shape::new().fill(vec![[2.0, 2.0], [26.0, 10.0], [8.0, 26.0]], Color::WHITE);
        col()
            .key("scroll")
            .size(320.0, 260.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(320.0, 1400.0)
                    .child(canvas(stroke).key("stroke").size(240.0, 100.0).absolute(20.0, 512.0))
                    .child(
                        el().key("sibling")
                            .size(96.0, 28.0)
                            .absolute(24.0, 560.0)
                            .fill(Color { r: 0.25, g: 0.55, b: 0.85, a: 1.0 }),
                    )
                    .child(canvas(fill).key("fill-sibling").size(32.0, 32.0).absolute(140.0, 560.0)),
            )
    };

    let vp = (320.0, 260.0);
    // Repeated forward and reverse integer scroll offsets crossing power-of-two coordinate binades.
    let offsets = [360.0f32, 440.0, 500.0, 420.0, 480.0, 390.0, 460.0, 380.0, 490.0, 370.0];

    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 2.0] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;

        for (step, &raw_y) in offsets.iter().enumerate() {
            let y = rune_motion::snap::grid(raw_y, scale);
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("scroll", 0.0, y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            let label = format!("expanded stroke scale={scale} step={step} y={y}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_eq!(
                copy.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Segment)).count(),
                0,
                "{label}: translucent multi-segment stroke must expand to KIND_TRIANGLE, not KIND_SEGMENT",
            );
            assert!(
                copy.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Triangle)).count() >= 6,
                "{label}: expected expanded stroke KIND_TRIANGLE instances",
            );
            if step > 0 {
                assert!(
                    copy.paint.keep.or_init().last_kept >= 2,
                    "{label}: clean sibling box and filled shape must still shift-copy",
                );
            }
            assert_instances_byte_identical(&copy, &fresh, &label);
            let copy_px = cpu_render_frame(&copy, vp, scale);
            let fresh_px = cpu_render_frame(&fresh, vp, scale);
            assert_eq!(copy_px, fresh_px, "{label}: CPU raster output diverged from fresh paint");
        }

        // Stationary frame (no scroll): the stroke node itself still exact-copies via PaintKeep.
        strict.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(strict.paint_keep_mismatches(), 0, "scale={scale}: stationary strict mismatch");
        assert!(copy.paint.keep.or_init().last_kept >= 3, "scale={scale}: stationary frame should exact-copy stroke leaf");
        assert_instances_byte_identical(&copy, &fresh, &format!("stationary scale={scale}"));
    }
}

#[test]
fn styled_square_dashed_view_box_and_gradient_shapes_match_fresh_across_scrolls() {
    let view = |_: &(), _: &mut Cx<()>| {
        let dashed_style = StrokeStyle::new()
            .with_cap(LineCap::Square)
            .with_join(LineJoin::Bevel)
            .with_dash_array([6.0, 3.0]);
        let dashed = Shape::new()
            .view_box(100.0, 60.0)
            .stroke_styled(
                vec![[6.0, 8.0], [42.0, 50.0], [74.0, 14.0], [94.0, 44.0]],
                false,
                3.5,
                dashed_style,
                Color { r: 0.3, g: 0.85, b: 0.65, a: 0.7 },
            );
        let grad = Shape::new().fill_gradient(
            vec![[6.0, 6.0], [94.0, 14.0], [82.0, 54.0], [14.0, 48.0]],
            ShapeGradient::linear(
                [6.0, 6.0],
                [90.0, 52.0],
                [
                    (0.0, Color { r: 0.9, g: 0.25, b: 0.4, a: 0.8 }),
                    (1.0, Color { r: 0.2, g: 0.55, b: 0.95, a: 0.5 }),
                ],
            ),
        );
        col()
            .key("scroll")
            .size(300.0, 240.0)
            .fill(Color::BLACK)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(300.0, 1200.0)
                    .child(canvas(dashed).key("dashed").size(120.0, 72.0).absolute(16.0, 500.0))
                    .child(canvas(grad).key("grad").size(100.0, 60.0).absolute(156.0, 510.0)),
            )
    };

    let vp = (300.0, 240.0);
    let offsets = [360.0f32, 470.0, 410.0, 490.0, 380.0];

    for scale in [1.0f32, 4.0 / 3.0] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.frame(0.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;

        for (step, &raw_y) in offsets.iter().enumerate() {
            let y = rune_motion::snap::grid(raw_y, scale);
            for r in [&mut strict, &mut copy, &mut fresh] {
                r.update_if(|_, tx| {
                    tx.scroll_to_instant("scroll", 0.0, y);
                    false
                });
            }
            strict.frame(1.0 / 60.0);
            copy.frame(1.0 / 60.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 60.0);

            let label = format!("styled/gradient scale={scale} step={step} y={y}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
            assert_instances_byte_identical(&copy, &fresh, &label);
            assert_eq!(
                cpu_render_frame(&copy, vp, scale),
                cpu_render_frame(&fresh, vp, scale),
                "{label}: CPU raster diverged",
            );
        }
    }
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_fallback_expanded_stroke_integer_shift_matches_fresh_bit_exact() {
    struct State {
        y: f32,
        ty: f32,
        use_retained: bool,
        late_fallback: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // 2.000012-px square-cap stroke at local y=4 expands via `push_expanded_stroke` to
        // local bottom y = 4.0 + 1.000006 = 5.0000057. At origin y=144 (`[128, 256)` binade),
        // `144.0_f32 + 5.0000057_f32 = 149.0_f32`; translating by `-32.0` yields `117.0_f32`,
        // whereas fresh placement at y=112 (`[64, 128)` binade) yields `117.00000763_f32`.
        let stroke = Shape::new().line(
            [4.0, 4.0],
            [60.0, 4.0],
            2.000012,
            LineCap::Square,
            Color { r: 0.95, g: 0.55, b: 0.25, a: 0.6 },
        );
        let mut card = el()
            .key("card")
            .absolute(20.0, s.y)
            .size(120.0, 40.0)
            .child(canvas(stroke).key("stroke").size(120.0, 40.0));
        if s.late_fallback {
            card = card.on_drop_text(|_: &mut State, _, _| {});
        } else {
            card = card.clip_rounded(4.0);
        }
        if s.use_retained {
            card = card.retained_layer(
                RetainedLayerSpec::new(RetainedLayerId(1))
                    .with_translation(rune_motion::Vec2::new(0.0, s.ty)),
            );
        }
        el().size(200.0, 220.0)
            .clip_soft(0.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(card)
    }

    let vp = (200.0, 220.0);
    let expected_y = 112.0_f32 + (4.0_f32 + 2.000012_f32 * 0.5_f32);
    let wrong_shifted_y = (144.0_f32 + (4.0_f32 + 2.000012_f32 * 0.5_f32)) - 32.0_f32;
    assert_ne!(
        expected_y.to_bits(),
        wrong_shifted_y.to_bits(),
        "test precondition: 144 -> 112 f32 shift must differ by 1 ULP from fresh placement",
    );

    for late_fallback in [true, false] {
        let label = if late_fallback {
            "retained late fallback 144 -> 112"
        } else {
            "retained early fallback 144 -> 112"
        };
        let mut retained = Runtime::new(
            State { y: 144.0, ty: 0.0, use_retained: true, late_fallback },
            view,
            vp,
            Env::new(true, 1.0),
        );
        retained.paint.keep.or_insert().force_copy = true;
        retained.frame(0.0);
        assert!(
            retained.present_layer_content(RetainedLayerId(1)).is_none(),
            "{label}: frame 0 must take retained fallback",
        );

        // Apply integer shift -32 px (144 -> 112): fallback must fail closed and paint fresh.
        retained.state.ty = -32.0;
        retained.invalidate();
        retained.frame(1.0 / 60.0);
        assert!(
            retained.present_layer_content(RetainedLayerId(1)).is_none(),
            "{label}: shifted frame must remain on retained fallback",
        );

        let mut fresh = Runtime::new(
            State { y: 112.0, ty: 0.0, use_retained: false, late_fallback },
            view,
            vp,
            Env::new(true, 1.0),
        );
        fresh.paint.keep.or_insert().off_once = true;
        fresh.frame(0.0);

        let tris: Vec<&Instance> = retained
            .instances
            .iter()
            .filter(|q| q.kind() == Some(crate::render::Kind::Triangle))
            .collect();
        assert!(tris.len() >= 2, "{label}: expected expanded stroke KIND_TRIANGLE instances");
        assert_eq!(
            retained.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Segment)).count(),
            0,
            "{label}: square-cap stroke must expand to KIND_TRIANGLE",
        );
        assert!(
            tris.iter()
                .flat_map(|q| [q.radii[1], q.radii[3], q.uv[1]])
                .any(|y| y.to_bits() == expected_y.to_bits()),
            "{label}: expected fresh f32 vertex {expected_y} (0x{:08x}), not translated {wrong_shifted_y}",
            expected_y.to_bits(),
        );
        assert_instances_byte_identical(&retained, &fresh, label);
        assert_eq!(
            cpu_render_frame(&retained, vp, 1.0),
            cpu_render_frame(&fresh, vp, 1.0),
            "{label}: CPU raster diverged from fresh paint",
        );
    }
}

#[test]
fn expanded_stroke_fractional_device_pixel_glide_matches_fresh_instances_and_cpu_raster() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let view = |_: &(), _: &mut Cx<()>| {
        let thin = Shape::new().line(
            [4.0, 4.0],
            [60.0, 4.0],
            2.000012,
            LineCap::Square,
            Color { r: 0.95, g: 0.55, b: 0.25, a: 0.6 },
        );
        let pts: Vec<[f32; 2]> = (0..=10)
            .map(|i| {
                let t = i as f32;
                [10.0 + t * 18.0, 36.0 + (t * 0.73).sin() * 20.0]
            })
            .collect();
        let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Miter);
        let curved = Shape::new().stroke_styled(
            pts,
            false,
            4.5,
            style,
            Color { r: 0.35, g: 0.85, b: 0.65, a: 0.5 },
        );
        col()
            .key("scroll")
            .size(320.0, 260.0)
            .fill(Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(320.0, 1400.0)
                    .child(canvas(thin).key("thin").size(80.0, 24.0).absolute(20.0, 144.0))
                    .child(canvas(curved).key("curved").size(220.0, 72.0).absolute(20.0, 176.0))
                    .child(
                        el().key("marker")
                            .size(96.0, 28.0)
                            .absolute(180.0, 144.0)
                            .fill(Color { r: 0.25, g: 0.55, b: 0.85, a: 0.85 }),
                    ),
            )
    };

    let marker_y = |rt: &Runtime<()>, scale: f32| -> f32 {
        rt.instances
            .iter()
            .find(|q| {
                q.kind() == Some(crate::render::Kind::Rect)
                    && (q.fill[3] - 0.85).abs() < 0.02
                    && (q.rect[2] - 96.0 * scale).abs() < 1.0
                    && (q.rect[3] - 28.0 * scale).abs() < 1.0
            })
            .expect("marker KIND_RECT must remain visible")
            .rect[1]
    };

    let vp = (320.0, 260.0);
    for scale in [1.0f32, 1.25, 1.5] {
        let mut rts = [(); 3].map(|_| Runtime::new((), view, vp, Env::new(true, scale)));
        for r in &mut rts {
            r.set_system_reduced_motion(false);
            r.set_font_smoothing(crate::FontSmoothing::Windfoil);
            r.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
            r.set_wheel_glide(true);
            r.set_wheel_curve(WheelCurve::FastStart);
            r.frame(0.0);
            r.pointer_move(100.0, 100.0);
            r.frame(1.0 / 120.0);
        }
        let [mut strict, mut copy, mut fresh] = rts;
        strict.set_paint_keep_strict(true);
        copy.paint.keep.or_insert().force_copy = true;

        let mut prev_y = marker_y(&copy, scale);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 100.0).notch(true));
        }

        let mut frac_steps = 0usize;
        for step in 1..=60 {
            strict.frame(1.0 / 120.0);
            let moving = copy.frame(1.0 / 120.0);
            fresh.paint.keep.or_insert().off_once = true;
            fresh.frame(1.0 / 120.0);

            let y = marker_y(&copy, scale);
            let dy = y - prev_y;
            prev_y = y;
            if dy.fract() != 0.0 {
                frac_steps += 1;
            }

            let label = format!("fractional glide scale={scale} step={step} dy={dy}");
            assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
            assert_eq!(
                copy.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Segment)).count(),
                0,
                "{label}: expanded strokes must emit KIND_TRIANGLE, not KIND_SEGMENT",
            );
            assert!(
                copy.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Triangle)).count() >= 6,
                "{label}: expected expanded stroke KIND_TRIANGLE instances",
            );
            assert_instances_byte_identical(&copy, &fresh, &label);
            assert_eq!(
                cpu_render_frame(&copy, vp, scale),
                cpu_render_frame(&fresh, vp, scale),
                "{label}: CPU raster diverged from fresh paint",
            );
            if !moving {
                break;
            }
        }
        assert!(
            frac_steps >= 3,
            "scale={scale}: expected actual fractional device-pixel glide steps (dy.fract() != 0.0), got {frac_steps}",
        );
    }
}
