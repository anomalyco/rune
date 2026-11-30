use std::hash::Hasher;

use super::*;
use crate::{Color, Cx, El, Env, LineCap, Runtime, ScrollSpec, Shadow, Shape, canvas, col, el};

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
    copy.paint.keep.force_copy = true;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update_if(|_, tx| {
            tx.scroll_to_instant("scroll", 0.0, end);
            false
        });
    }
    strict.frame(1.0 / 60.0);
    copy.frame(1.0 / 60.0);
    fresh.paint.keep.off_once = true;
    fresh.frame(1.0 / 60.0);
    assert!(copy.paint.keep.last_kept > 0, "{label}: subtree should shift-copy");
    assert_instances_byte_identical(&copy, &fresh, label);
    copy
}

#[test]
fn shadow_scroll_at_4_3_scale_matches_fresh_byte_for_byte_in_both_directions() {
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
        assert!(rt.paint.keep.last_kept >= 7, "scale={scale}: all 7 shadow subtrees should shift-copy");
        assert_eq!(
            rt.instances.iter().filter(|q| q.params[1] == KIND_SHADOW && q.uv[2] < 0.0).count(),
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
            scale,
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
            scale: s,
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
        assert!(rt.paint.keep.last_kept >= 3, "scale={scale}: hairline and shape subtrees should shift-copy");
    }
}
