use std::hash::Hasher as _;

use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
use crate::render::{Instance, KIND_INSET, KIND_RECT, KIND_SHADOW, NO_CLIP};
use crate::{Color, Cx, Direction, El, Env, Live, Runtime, ScrollSpec, Shadow, Spring, col, el, memo, row};

fn shadows_of(instances: &[Instance], kind: f32) -> Vec<&Instance> {
    instances.iter().filter(|i| i.kind() == crate::render::Kind::from_f32(kind)).collect()
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn static_scale_scales_outer_and_inset_shadow_blur_with_offset_and_spread() {
    const OUTER: Shadow = Shadow { x: 0.0, y: 8.0, blur: 40.0, spread: 4.0, color: Color::BLACK, inset: false };
    const INSET: Shadow = Shadow { x: 0.0, y: 8.0, blur: 40.0, spread: 4.0, color: Color::BLACK, inset: true };

    let run = |elem_scale: f32, ancestor_scale: f32, uniform_xy: bool| {
        let mut rt = Runtime::new(
            (elem_scale, ancestor_scale, uniform_xy),
            |&(es, anc, xy), _: &mut Cx<(f32, f32, bool)>| {
                let mut box_el = el()
                    .absolute(100.0, 100.0)
                    .size(100.0, 100.0)
                    .origin(0.0, 0.0)
                    .fill(Color::WHITE.alpha(0.5))
                    .box_shadow(OUTER)
                    .box_shadow(INSET);
                if xy {
                    box_el = box_el.scale_xy(es, es);
                } else if es != 1.0 {
                    box_el = box_el.scale(es);
                }
                let mut host = el().size(400.0, 400.0).origin(0.0, 0.0);
                if anc != 1.0 {
                    host = host.scale(anc);
                }
                host.child(box_el)
            },
            (400.0, 400.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
        let in_sh = shadows_of(&rt.instances, KIND_INSET);
        assert!(!out_sh.is_empty(), "expected outer shadow");
        assert!(out_sh.iter().all(|s| s.rect == out_sh[0].rect && s.params == out_sh[0].params));
        assert_eq!(in_sh.len(), 1, "expected 1 inset shadow");
        (*out_sh[0], *in_sh[0])
    };

    // Unscaled at 2x display scale: k_px = 2.0 -> half-blur = 40 px, shadow rect = 216 px.
    let (o1, i1) = run(1.0, 1.0, false);
    assert_eq!(o1.params[2], 40.0);
    assert_eq!(o1.rect[2], 216.0);
    assert_eq!(o1.rect[3], 216.0);
    assert_eq!(i1.params[2], 40.0);
    assert_eq!(i1.params[0], 8.0);
    assert_eq!(i1.uv[1], 16.0);

    // Direct .scale(0.25) at 2x display scale: k_px = 0.5 -> half-blur = 10 px, shadow rect = 54 px.
    let (o_q, i_q) = run(0.25, 1.0, false);
    assert_eq!(o_q.params[2], 10.0);
    assert_eq!(o_q.rect[2], 54.0);
    assert_eq!(o_q.rect[3], 54.0);
    assert_eq!(i_q.params[2], 10.0);
    assert_eq!(i_q.params[0], 2.0);
    assert_eq!(i_q.uv[1], 4.0);

    // Scaled ancestor .scale(0.25) gives the same scaled half-blur and spread.
    let (o_anc, i_anc) = run(1.0, 0.25, false);
    assert_eq!(o_anc.params[2], 10.0);
    assert_eq!(o_anc.rect[2], 54.0);
    assert_eq!(i_anc.params[2], 10.0);

    // Scale > 1 (.scale(2.0)) doubles blur alongside geometry: k_px = 4.0 -> half-blur = 80 px.
    let (o_big, i_big) = run(2.0, 1.0, false);
    assert_eq!(o_big.params[2], 80.0);
    assert_eq!(o_big.rect[2], 432.0);
    assert_eq!(i_big.params[2], 80.0);
    assert_eq!(i_big.params[0], 16.0);

    // Uniform positive scale_xy(0.5, 0.5) stays on the crisp scale path and scales blur cleanly.
    let (o_xy, i_xy) = run(0.5, 1.0, true);
    assert_eq!(o_xy.params[2], 20.0);
    assert_eq!(o_xy.rect[2], 108.0);
    assert_eq!(i_xy.params[2], 20.0);
}

#[test]
fn crisp_inset_stays_sharp_and_tiny_scaled_blur_clamps_to_half_pixel() {
    const CRISP_INSET: Shadow = Shadow { x: 2.0, y: 2.0, blur: 0.0, spread: 2.0, color: Color::BLACK, inset: true };
    const TINY_OUTER: Shadow = Shadow { x: 0.0, y: 0.0, blur: 0.5, spread: 0.0, color: Color::BLACK, inset: false };
    const TINY_INSET: Shadow = Shadow { x: 0.0, y: 0.0, blur: 0.5, spread: 0.0, color: Color::BLACK, inset: true };

    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(200.0, 200.0).child(
                el().absolute(20.0, 20.0)
                    .size(100.0, 100.0)
                    .scale(0.1)
                    .fill(Color::WHITE.alpha(0.5))
                    .box_shadow(CRISP_INSET)
                    .box_shadow(TINY_OUTER)
                    .box_shadow(TINY_INSET),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
    let in_sh = shadows_of(&rt.instances, KIND_INSET);
    assert_eq!(out_sh.len(), 1);
    assert_eq!(in_sh.len(), 2);
    assert_eq!(out_sh[0].params[2], 0.5, "tiny scaled outer blur clamps at 0.5 device px");
    assert_eq!(in_sh[0].params[2], 0.0, "crisp inset shadow keeps zero blur under scale");
    assert_eq!(in_sh[1].params[2], 0.5, "tiny scaled inset blur clamps at 0.5 device px");
}

#[test]
fn live_scale_keeps_world_shadow_blur_constant_and_updates_without_view_rebuild() {
    const DISPLAY_SCALE: f32 = 2.0;
    const SCREEN_BLUR_PT: f32 = 26.0;
    let expected_sigma_px = SCREEN_BLUR_PT * DISPLAY_SCALE * 0.5;

    // 1. World-authored `blur = b / z` under `live_scale(z)` draws constant screen blur across z.
    for z in [0.05f32, 0.07, 0.25, 0.58, 1.0, 2.0, 4.0] {
        let zoom = Live::new(z);
        let mut rt = Runtime::new(
            (zoom.clone(), z),
            |(zoom, z), _: &mut Cx<(Live<f32>, f32)>| {
                let outer = Shadow { x: 0.0, y: 4.0 / *z, blur: SCREEN_BLUR_PT / *z, spread: 0.0, color: Color::BLACK, inset: false };
                let inset = Shadow { x: 0.0, y: 4.0 / *z, blur: SCREEN_BLUR_PT / *z, spread: 0.0, color: Color::BLACK, inset: true };
                el().size(400.0, 400.0).origin(0.0, 0.0).live_scale(zoom).child(
                    el().absolute(40.0, 40.0)
                        .size(80.0 / *z, 80.0 / *z)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(outer)
                        .box_shadow(inset),
                )
            },
            (400.0, 400.0),
            Env::new(true, DISPLAY_SCALE),
        );
        rt.frame(0.0);
        let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
        let in_sh = shadows_of(&rt.instances, KIND_INSET);
        assert!(!out_sh.is_empty(), "z={z}: expected outer shadow");
        assert_eq!(in_sh.len(), 1, "z={z}: expected 1 inset shadow");
        assert!(
            approx(out_sh[0].params[2], expected_sigma_px, 0.5),
            "z={z}: outer sigma={}, expected={expected_sigma_px}",
            out_sh[0].params[2]
        );
        assert!(
            approx(in_sh[0].params[2], expected_sigma_px, 0.5),
            "z={z}: inset sigma={}, expected={expected_sigma_px}",
            in_sh[0].params[2]
        );
    }

    // 2. Live pinch frames update shadow blur immediately with zero view rebuilds (commits).
    let zoom = Live::new(1.0f32);
    let mut rt = Runtime::new(
        zoom.clone(),
        |zoom, _: &mut Cx<Live<f32>>| {
            let outer = Shadow { x: 0.0, y: 6.0, blur: 20.0, spread: 2.0, color: Color::BLACK, inset: false };
            let inset = Shadow { x: 0.0, y: 6.0, blur: 20.0, spread: 2.0, color: Color::BLACK, inset: true };
            el().size(400.0, 400.0).origin(0.0, 0.0).live_scale(zoom).child(
                el().absolute(40.0, 40.0)
                    .size(80.0, 80.0)
                    .fill(Color::WHITE.alpha(0.5))
                    .box_shadow(outer)
                    .box_shadow(inset),
            )
        },
        (400.0, 400.0),
        Env::new(true, DISPLAY_SCALE),
    );
    rt.frame(0.0);
    let commits_before = rt.core().commit.commits;

    for z in [0.5f32, 0.25, 0.07, 2.0, 4.0] {
        zoom.set(z);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().commit.commits, commits_before, "z={z}: live_scale must not rebuild view");
        let want = (20.0 * z * DISPLAY_SCALE * 0.5).max(0.5);
        let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
        let in_sh = shadows_of(&rt.instances, KIND_INSET);
        assert!(!out_sh.is_empty(), "z={z}: expected outer shadow");
        assert_eq!(in_sh.len(), 1, "z={z}: expected inset shadow");
        assert!(approx(out_sh[0].params[2], want, 1e-3), "z={z}: outer sigma={}, want={want}", out_sh[0].params[2]);
        assert!(approx(in_sh[0].params[2], want, 1e-3), "z={z}: inset sigma={}, want={want}", in_sh[0].params[2]);
    }
}

#[test]
fn scaled_shadow_culling_covers_drawn_blur_at_viewport_edge() {
    const BLUR: f32 = 40.0;
    const DISPLAY_SCALE: f32 = 2.0;

    let run = |x_pt: f32, sc: f32| {
        let mut rt = Runtime::new(
            (x_pt, sc),
            |&(x_pt, sc), _: &mut Cx<(f32, f32)>| {
                el().size(200.0, 200.0).child(
                    el().absolute(x_pt, 50.0)
                        .size(100.0, 100.0)
                        .origin(0.0, 0.0)
                        .scale(sc)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow { x: 0.0, y: 0.0, blur: BLUR, spread: 0.0, color: Color::BLACK, inset: false }),
                )
            },
            (200.0, 200.0),
            Env::new(true, DISPLAY_SCALE),
        );
        rt.frame(0.0);
        rt.instances.clone()
    };

    // Scale 2.0 at 2x display: sigma = 80 px, 3*sigma = 240 px.
    // Box left edge at x = 300 pt = 600 px (200 px past viewport right edge 400 px):
    // blur reaches x = 600 - 240 = 360 px into viewport, so node must NOT be culled.
    let big = run(300.0, 2.0);
    let big_sh = shadows_of(&big, KIND_SHADOW);
    assert!(!big_sh.is_empty(), "scaled-up offscreen box whose blur reaches viewport must draw");
    assert!(big_sh.iter().all(|s| s.params[2] == 80.0));
    let min_x = big_sh.iter().map(|s| s.damage_quad_bounds().expect("shadow has damage bounds").0).fold(f32::INFINITY, f32::min);
    assert!(min_x < 400.0, "drawn shadow quad reaches into viewport: min_x={min_x}");

    // Scale 0.25 at 2x display: sigma = 10 px, 3*sigma = 30 px.
    // Box left edge at x = 210 pt = 420 px (20 px past 400 px): reaches to 390 px, must draw.
    let small_in = run(210.0, 0.25);
    let small_in_sh = shadows_of(&small_in, KIND_SHADOW);
    assert_eq!(small_in_sh.len(), 1, "scaled-down offscreen box whose blur reaches viewport must draw");
    assert_eq!(small_in_sh[0].params[2], 10.0);
    let bounds_in = small_in_sh[0].damage_quad_bounds().expect("shadow has damage bounds");
    assert!(bounds_in.0 < 400.0, "drawn shadow quad reaches into viewport: {bounds_in:?}");

    // Box left edge at x = 225 pt = 450 px (50 px past 400 px): drawn 3*sigma stops at 420 px,
    // cleanly outside the viewport and culled consistently with the drawn blur.
    let small_out = run(225.0, 0.25);
    assert!(shadows_of(&small_out, KIND_SHADOW).is_empty(), "shadow wholly outside viewport should cull");
}

#[test]
fn non_uniform_scale_xy_under_scaled_ancestor_scales_blur_consistently() {
    const OUTER: Shadow = Shadow { x: 0.0, y: 8.0, blur: 40.0, spread: 4.0, color: Color::BLACK, inset: false };
    const INSET: Shadow = Shadow { x: 0.0, y: 8.0, blur: 40.0, spread: 4.0, color: Color::BLACK, inset: true };

    let mut rt = Runtime::new(
        (),
        |(), _: &mut Cx<()>| {
            el().size(400.0, 400.0).origin(0.0, 0.0).scale(0.5).child(
                el().absolute(100.0, 100.0)
                    .size(100.0, 100.0)
                    .scale_xy(2.0, 0.5)
                    .fill(Color::WHITE.alpha(0.5))
                    .box_shadow(OUTER)
                    .box_shadow(INSET),
            )
        },
        (400.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    assert!(rt.instances.iter().any(|i| i.is_affine_layer()), "non-uniform scale_xy opens an affine layer");
    let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
    let in_sh = shadows_of(&rt.instances, KIND_INSET);
    assert!(!out_sh.is_empty());
    assert_eq!(in_sh.len(), 1);
    // Ancestor scale 0.5 * display scale 2.0 -> k_px = 1.0 inside the affine layer before
    // the layer matrix stretches X by 2.0 and Y by 0.5.
    assert_eq!(out_sh[0].params[2], 20.0);
    assert_eq!(in_sh[0].params[2], 20.0);
    assert_eq!(in_sh[0].params[0], 4.0);
    assert_eq!(in_sh[0].uv[1], 8.0);
}

#[test]
fn paint_at_scale_matches_native_scale_for_shadow_blur() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 200.0).child(
            el().absolute(40.0, 40.0)
                .size(80.0, 80.0)
                .fill(Color::WHITE.alpha(0.5))
                .box_shadow(Shadow { x: 0.0, y: 6.0, blur: 24.0, spread: 2.0, color: Color::BLACK, inset: false })
                .box_shadow(Shadow { x: 0.0, y: 4.0, blur: 16.0, spread: 2.0, color: Color::BLACK, inset: true }),
        )
    }
    let mut rt_1x = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt_1x.frame(0.0);
    let scaled = rt_1x.paint_at_scale(2.0).expect("paint_at_scale succeeds");

    let mut rt_2x = Runtime::new((), view, (200.0, 200.0), Env::new(true, 2.0));
    rt_2x.frame(0.0);

    assert_eq!(shadows_of(&scaled.instances, KIND_SHADOW)[0].params[2], shadows_of(&rt_2x.instances, KIND_SHADOW)[0].params[2]);
    assert_eq!(shadows_of(&scaled.instances, KIND_INSET)[0].params[2], shadows_of(&rt_2x.instances, KIND_INSET)[0].params[2]);
}

#[test]
fn unscaled_shadow_blur_is_bit_exact_across_non_dyadic_display_scales() {
    for scale in [1.0f32, 1.25, 4.0 / 3.0, 1.5, 5.0 / 3.0, 2.0] {
        let mut rt = Runtime::new(
            (),
            |(), _: &mut Cx<()>| {
                el().size(200.0, 200.0).child(
                    el().absolute(40.0, 40.0)
                        .size(80.0, 80.0)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(Shadow { x: 1.0, y: 2.0, blur: 18.0, spread: 1.0, color: Color::BLACK, inset: false })
                        .box_shadow(Shadow { x: 1.0, y: 2.0, blur: 12.0, spread: 1.0, color: Color::BLACK, inset: true }),
                )
            },
            (200.0, 200.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let out_sh = shadows_of(&rt.instances, KIND_SHADOW);
        let in_sh = shadows_of(&rt.instances, KIND_INSET);
        assert_eq!(out_sh[0].params[2].to_bits(), ((18.0 * scale * 0.5).max(0.5)).to_bits());
        assert_eq!(in_sh[0].params[2].to_bits(), ((12.0 * scale * 0.5).max(0.5)).to_bits());
    }
}

#[test]
fn rtl_mirrors_outer_and_inset_shadow_x_while_preserving_zero_and_other_fields() {
    const OUTER_POS: Shadow = Shadow { x: 4.0, y: 3.0, blur: 8.0, spread: 2.0, color: Color::BLACK, inset: false };
    const OUTER_NEG: Shadow = Shadow { x: -3.0, y: 1.0, blur: 6.0, spread: 0.0, color: Color::BLACK, inset: false };
    const OUTER_ZERO: Shadow = Shadow { x: 0.0, y: 2.0, blur: 4.0, spread: 0.0, color: Color::BLACK, inset: false };
    const INSET_POS: Shadow = Shadow { x: 5.0, y: 2.0, blur: 6.0, spread: 1.0, color: Color::BLACK, inset: true };
    const INSET_ZERO: Shadow = Shadow { x: 0.0, y: 1.0, blur: 2.0, spread: 0.0, color: Color::BLACK, inset: true };

    let run = |dir: Direction, unmirrored_child: bool, unmirrored_self: bool, use_memo: bool| {
        let mut rt = Runtime::new(
            (dir, unmirrored_child, unmirrored_self, use_memo),
            |&(dir, unm_child, unm_self, use_memo), _: &mut Cx<(Direction, bool, bool, bool)>| {
                let build_card = || {
                    let mut card = el()
                        .key("card")
                        .absolute(40.0, 40.0)
                        .size(80.0, 40.0)
                        .fill(Color::WHITE.alpha(0.5))
                        .box_shadow(OUTER_POS)
                        .box_shadow(OUTER_NEG)
                        .box_shadow(OUTER_ZERO)
                        .box_shadow(INSET_POS)
                        .box_shadow(INSET_ZERO);
                    if unm_child {
                        card = card.unmirrored();
                    }
                    if unm_self {
                        card = card.dir(dir).unmirrored();
                    }
                    card
                };
                let inner = if use_memo {
                    memo("card-memo", 1u32, || el().size(200.0, 120.0).child(build_card()))
                } else {
                    el().size(200.0, 120.0).child(build_card())
                };
                if unm_self {
                    el().size(200.0, 120.0).child(inner)
                } else {
                    el().size(200.0, 120.0).dir(dir).child(inner)
                }
            },
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let card_x = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap().rect[0];
        let pose = rt.presented_pose("card").unwrap().shadows().to_vec();
        let out_sh: Vec<Instance> = shadows_of(&rt.instances, KIND_SHADOW).into_iter().copied().collect();
        let in_sh: Vec<Instance> = shadows_of(&rt.instances, KIND_INSET).into_iter().copied().collect();
        (card_x, pose, out_sh, in_sh)
    };

    // Direction::Ltr keeps every shadow untouched.
    let (ltr_x, ltr_pose, ltr_out, ltr_in) = run(Direction::Ltr, false, false, false);
    assert_eq!(ltr_pose, vec![OUTER_POS, OUTER_NEG, OUTER_ZERO, INSET_POS, INSET_ZERO]);
    assert_eq!(ltr_out.len(), 3);
    assert_eq!(ltr_in.len(), 2);
    assert_eq!(ltr_out[0].rect[0], ltr_x + 4.0 - 2.0);
    assert_eq!(ltr_out[1].rect[0], ltr_x - 3.0);
    assert_eq!(ltr_out[2].rect[0], ltr_x);
    assert_eq!(ltr_in[0].uv, [5.0, 2.0, 0.0, 0.0]);
    assert_eq!(ltr_in[1].uv, [0.0, 1.0, 0.0, 0.0]);

    // Direction::Rtl (both owned and memo/borrowed flatten) negates non-zero x on outer and inset
    // shadows while keeping 0.0 as +0.0 (not -0.0) and leaving y, blur, spread, color, inset intact.
    for use_memo in [false, true] {
        let (rtl_x, rtl_pose, rtl_out, rtl_in) = run(Direction::Rtl, false, false, use_memo);
        assert_eq!(
            rtl_pose,
            vec![
                Shadow { x: -4.0, ..OUTER_POS },
                Shadow { x: 3.0, ..OUTER_NEG },
                OUTER_ZERO,
                Shadow { x: -5.0, ..INSET_POS },
                INSET_ZERO,
            ],
            "use_memo={use_memo}"
        );
        assert_eq!(rtl_pose[2].x.to_bits(), 0.0f32.to_bits(), "outer 0.0 must stay +0.0");
        assert_eq!(rtl_pose[4].x.to_bits(), 0.0f32.to_bits(), "inset 0.0 must stay +0.0");
        assert_eq!(rtl_out.len(), 3);
        assert_eq!(rtl_in.len(), 2);
        assert_eq!(rtl_out[0].rect, [rtl_x - 4.0 - 2.0, 40.0 + 3.0 - 2.0, 84.0, 44.0]);
        assert_eq!(rtl_out[0].params[2], 4.0);
        assert_eq!(rtl_out[1].rect[0], rtl_x + 3.0);
        assert_eq!(rtl_out[2].rect[0], rtl_x);
        assert_eq!(rtl_in[0].uv, [-5.0, 2.0, 0.0, 0.0]);
        assert_eq!(rtl_in[0].params[0], 1.0);
        assert_eq!(rtl_in[0].params[2], 3.0);
        assert_eq!(rtl_in[1].uv[0].to_bits(), 0.0f32.to_bits());
    }

    // El::unmirrored() in RTL skips Shadow.x negation for both child and self-directed elements.
    for (unm_child, unm_self) in [(true, false), (false, true)] {
        let (unm_x, unm_pose, unm_out, unm_in) = run(Direction::Rtl, unm_child, unm_self, false);
        assert_eq!(unm_pose, vec![OUTER_POS, OUTER_NEG, OUTER_ZERO, INSET_POS, INSET_ZERO]);
        assert_eq!(unm_out[0].rect[0], unm_x + 4.0 - 2.0);
        assert_eq!(unm_out[1].rect[0], unm_x - 3.0);
        assert_eq!(unm_in[0].uv, [5.0, 2.0, 0.0, 0.0]);
    }
}

#[test]
fn rtl_mirrors_sticky_left_stuck_shadow_inward_unless_unmirrored() {
    const STUCK_OUTER: Shadow = Shadow { x: 4.0, y: 1.0, blur: 8.0, spread: 0.0, color: Color::BLACK, inset: false };
    const STUCK_ZERO: Shadow = Shadow { x: 0.0, y: 2.0, blur: 6.0, spread: 0.0, color: Color::BLACK, inset: false };
    const STUCK_INSET: Shadow = Shadow { x: 2.0, y: 3.0, blur: 4.0, spread: 1.0, color: Color::BLACK, inset: true };

    let run = |dir: Direction, unmirrored: bool, use_memo: bool| {
        let mut rt = Runtime::new(
            (dir, unmirrored, use_memo),
            |&(dir, unmirrored, use_memo), _: &mut Cx<(Direction, bool, bool)>| {
                let build_band = || {
                    let mut lead = el()
                        .key("lead")
                        .fill(Color::WHITE.alpha(0.5))
                        .sticky_left(0.0)
                        .stuck_shadow(STUCK_OUTER)
                        .stuck_shadow(STUCK_ZERO)
                        .stuck_shadow(STUCK_INSET);
                    if unmirrored {
                        lead = lead.absolute(0.0, 0.0).size(100.0, 40.0).unmirrored();
                    } else {
                        lead = lead.w(100.0).h(40.0);
                    }
                    row().key("band").w(900.0).h(120.0).child(lead).child(el().w(800.0).h(40.0))
                };
                let band = if use_memo { memo("band-memo", 1u32, build_band) } else { build_band() };
                col().key("scroll").size(300.0, 120.0).dir(dir)
                    .scroll(ScrollSpec { stick_bottom: false }).scroll_x()
                    .child(band)
            },
            (300.0, 120.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 120.0, 0.0));
        rt.frame(0.0);
        let lead = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lead")).unwrap();
        let pose = rt.presented_pose("lead").unwrap().shadows().to_vec();
        let sn = rt.spatial_nodes(); let out_sh: Vec<Instance> = shadows_of(&rt.instances, KIND_SHADOW).into_iter().copied().map(|mut j| { let o = sn.get(usize::from(j.spatial_id())).map_or([0.0; 2], |n| n.offset); j.rect[0] += o[0]; j.rect[1] += o[1]; j }).collect();
        let in_sh: Vec<Instance> = shadows_of(&rt.instances, KIND_INSET).into_iter().copied().collect();
        (lead.rect, lead.stuck_xy, pose, out_sh, in_sh)
    };

    // LTR: sticky_left pins at physical left (x=0) and projects outer stuck_shadow rightward (+4).
    let (ltr_rect, ltr_stuck, ltr_pose, ltr_out, ltr_in) = run(Direction::Ltr, false, false);
    assert_eq!((ltr_rect[0], ltr_stuck), (0.0, [120.0, 0.0]));
    assert_eq!(ltr_pose, vec![STUCK_OUTER, STUCK_ZERO, STUCK_INSET]);
    assert_eq!(ltr_out.len(), 2);
    assert_eq!(ltr_out[0].rect[0], 4.0);
    assert_eq!(ltr_out[1].rect[0], 0.0);
    assert_eq!(ltr_in[0].uv, [2.0, 3.0, 0.0, 0.0]);

    // RTL (both owned and memo/borrowed flatten): sticky_left mirrors to physical right (x=200)
    // and negates stuck_shadow.x (-4) so it projects inward over scrolled content (rect[0]=196)
    // instead of off the right edge (204).
    for use_memo in [false, true] {
        let (rtl_rect, rtl_stuck, rtl_pose, rtl_out, rtl_in) = run(Direction::Rtl, false, use_memo);
        assert_eq!((rtl_rect[0], rtl_stuck), (200.0, [-120.0, 0.0]), "use_memo={use_memo}");
        assert_eq!(
            rtl_pose,
            vec![Shadow { x: -4.0, ..STUCK_OUTER }, STUCK_ZERO, Shadow { x: -2.0, ..STUCK_INSET }],
            "use_memo={use_memo}",
        );
        assert_eq!(rtl_pose[1].x.to_bits(), 0.0f32.to_bits(), "stuck_shadow 0.0 stays +0.0");
        assert_eq!(rtl_out.len(), 2);
        assert_eq!(rtl_out[0].rect[0], 196.0);
        assert_eq!(rtl_out[0].rect[1], 1.0);
        assert_eq!(rtl_out[1].rect[0], 200.0);
        assert_eq!(rtl_in[0].uv, [-2.0, 3.0, 0.0, 0.0]);
    }

    // RTL + unmirrored(): stays pinned at physical left (x=0) with un-negated stuck_shadow.x (+4).
    let (unm_rect, unm_stuck, unm_pose, unm_out, unm_in) = run(Direction::Rtl, true, false);
    assert_eq!((unm_rect[0], unm_stuck), (0.0, [480.0, 0.0]));
    assert_eq!(unm_pose, vec![STUCK_OUTER, STUCK_ZERO, STUCK_INSET]);
    assert_eq!(unm_out[0].rect[0], 4.0);
    assert_eq!(unm_in[0].uv, [2.0, 3.0, 0.0, 0.0]);
}

#[test]
fn rtl_ltr_toggle_updates_shadow_tracks_retreat_and_bleed_cleanly() {
    struct ToggleState {
        dir: Direction,
        show_shadow: bool,
    }
    const SH: Shadow = Shadow {
        x: 6.0,
        y: 2.0,
        blur: 8.0,
        spread: 1.0,
        color: Color { r: 0.1, g: 0.2, b: 0.3, a: 0.5 },
        inset: false,
    };
    fn toggle_view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        let mut card = el()
            .key("card")
            .absolute(40.0, 40.0)
            .size(80.0, 40.0)
            .fill(Color::WHITE.alpha(0.5))
            .motion(Spring::new(0.25, 0.0));
        if s.show_shadow {
            card = card.box_shadow(SH);
        }
        el().size(200.0, 120.0).dir(s.dir).child(card)
    }

    let mut rt = Runtime::new(
        ToggleState { dir: Direction::Ltr, show_shadow: true },
        toggle_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let card_bleed = |rt: &Runtime<ToggleState>| {
        let n = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("card")).unwrap();
        rt.core().shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, 1.0)
    };
    let ltr_bleed = card_bleed(&rt);
    assert_eq!(ltr_bleed, 21.0);
    assert_eq!(rt.presented_pose("card").unwrap().shadows()[0].x, 6.0);

    // Instant LTR -> RTL -> LTR flips immediately without allocating shadow tracks.
    rt.update(|s, tx| { s.dir = Direction::Rtl; tx.instant(); });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.presented_pose("card").unwrap().shadows()[0].x, -6.0);
    assert_eq!(card_bleed(&rt), ltr_bleed);

    rt.update(|s, tx| { s.dir = Direction::Ltr; tx.instant(); });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.presented_pose("card").unwrap().shadows()[0].x, 6.0);

    // Animated LTR -> RTL springs Shadow.x smoothly from +6.0 to -6.0 and settles cleanly.
    rt.update(|s, tx| { s.dir = Direction::Rtl; tx.animated(); });
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let mid_x = rt.presented_pose("card").unwrap().shadows()[0].x;
    assert!(mid_x > -6.0 && mid_x < 6.0, "expected mid-flight x in (-6, 6), got {mid_x}");
    assert!(card_bleed(&rt) > 0.0);

    let mut frames = 0usize;
    while frames < 360 && rt.frame(1.0 / 120.0) {
        frames += 1;
    }
    assert!(frames < 360, "LTR -> RTL shadow transition must settle");
    assert_eq!(rt.presented_pose("card").unwrap().shadows()[0].x, -6.0);
    assert_eq!(card_bleed(&rt), ltr_bleed);

    // Removing the shadow while in RTL retreats at the mirrored RTL offset (-6.0) and prunes.
    rt.update(|s, _| s.show_shadow = false);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let retreat_pose = rt.presented_pose("card").unwrap();
    assert_eq!(retreat_pose.shadows().len(), 1);
    assert_eq!(retreat_pose.shadows()[0].x, -6.0);
    assert!(retreat_pose.shadows()[0].color.a > 0.0 && retreat_pose.shadows()[0].color.a < 0.5);
    let rtl_card_x = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap().rect[0];
    assert_eq!(rtl_card_x, 80.0);
    let retreat_out = shadows_of(&rt.instances, KIND_SHADOW);
    assert_eq!(retreat_out.len(), 1);
    assert_eq!(retreat_out[0].rect[0], rtl_card_x - 6.0 - 1.0);

    let mut fade_frames = 0usize;
    while fade_frames < 360 && rt.frame(1.0 / 120.0) {
        fade_frames += 1;
    }
    assert!(fade_frames < 360, "RTL retreating shadow fade must settle");
    assert!(rt.motion.retreating_shadows.is_empty());
    assert!(rt.presented_pose("card").unwrap().shadows().is_empty());
}

fn rect_band_windows(out: &[Instance]) -> Vec<[f32; 4]> {
    out.iter()
        .map(|i| {
            let [x, y, w, h] = i.rect;
            let [u0, v0, u1, v1] = i.uv;
            assert!(u1 < 0.0, "expected banded uv.z < 0, got {:?}", i.uv);
            [(x - 1.0).max(x + u0), (y - 1.0).max(y + v0), (x + w + 1.0).min(x - u1), (y + h + 1.0).min(y + v1)]
        })
        .collect()
}

fn assert_disjoint_windows(bands: &[[f32; 4]], label: &str) -> f32 {
    let area = |r: [f32; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let mut total = 0.0;
    for (k, a) in bands.iter().enumerate() {
        assert!(a[2] > a[0] && a[3] > a[1], "{label}: empty band {k}: {a:?}");
        total += area(*a);
        for (j, b) in bands.iter().enumerate().skip(k + 1) {
            let ov = area([a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]);
            assert_eq!(ov, 0.0, "{label}: bands {k} ({a:?}) and {j} ({b:?}) overlap");
        }
    }
    total
}

#[test]
fn crisp_ring_and_opaque_offset_shadows_band_disjointly_and_fall_back_safely() {
    let ring_sh = Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 0.5, color: Color::WHITE.alpha(0.16), inset: false };
    let top_edge_sh = Shadow { x: 0.0, y: -0.5, blur: 0.0, spread: 0.0, color: Color::WHITE.alpha(0.06), inset: false };
    let clip = [300.0, 60.0, 1200.0, 780.0];
    let make_cast = |rect: [f32; 4], r: f32, clip: [f32; 4], hole: Option<f32>, opaque: bool| super::Caster {
        rect, radii: [r; 4], shape: [r; 4], k_px: 1.0, opacity: 1.0, srgb: true, clip, fade: [0.0; 4], hole, frame_hole: true, opaque,
    };

    // (a) Crisp 0.5 px translucent ring with r=10.0 (-> sradii=10.5) emits 4 disjoint bands for
    // both opaque and translucent casters, preserving clip verbatim with total area << full rect.
    for opaque in [true, false] {
        let cast = make_cast([260.0, 40.0, 1000.0, 800.0], 10.0, clip, (!opaque).then_some(10.0), opaque);
        let mut out = Vec::new();
        super::push_shadow(&mut out, &ring_sh, ring_sh.color, &cast);
        assert_eq!(out.len(), 4, "opaque={opaque}: crisp 0.5px ring must emit 4 bands");
        assert!(out.iter().all(|i| i.params == [0.5, KIND_RECT, 0.0, 1.0]
            && i.radii == [10.5; 4] && i.fill == [0.0; 4] && i.border[3] > 0.0 && i.clip == clip));
        let total = assert_disjoint_windows(&rect_band_windows(&out), "crisp 0.5px ring");
        assert!(total < 1003.0 * 803.0 * 0.10, "opaque={opaque}: ring band area {total} must be << full rect");
    }

    // (b) Dark-mode -0.5 px offset translucent shadow behind opaque rounded r=10 caster emits
    // 4 thin disjoint bands with position-invariant `hash_relative` across scroll.
    let hash_at_y = |y: f32| {
        let cast = make_cast([260.0, y, 1000.0, 800.0], 10.0, NO_CLIP, None, true);
        let mut out = Vec::new();
        super::push_shadow(&mut out, &top_edge_sh, top_edge_sh.color, &cast);
        let mut h = rune_motion::Fx::default();
        for inst in &out {
            inst.hash_relative([260.0, y], &mut h);
        }
        (out, h.finish())
    };
    let (offset_out, hash_a) = hash_at_y(40.0);
    let (_, hash_b) = hash_at_y(600.0);
    assert_eq!(offset_out.len(), 4, "dark-mode -0.5px offset behind r=10 opaque caster emits 4 bands");
    assert!(offset_out.iter().all(|i| i.params == [0.0, KIND_RECT, 0.0, 1.0] && i.fill[3] > 0.0 && i.border == [0.0; 4]));
    let offset_area = assert_disjoint_windows(&rect_band_windows(&offset_out), "dark-mode -0.5px offset");
    assert!(offset_area < 1002.0 * 802.0 * 0.10, "offset band area {offset_area} must be << full rect");
    assert_eq!(hash_a, hash_b, "banded crisp offset shadow must stay position-invariant across scroll");

    // (c) Non-opaque unfilled caster (hole = None, opaque = false) keeps 1 unbanded KIND_RECT.
    let non_opaque_cast = make_cast([260.0, 40.0, 1000.0, 800.0], 10.0, NO_CLIP, None, false);
    let mut non_opaque_out = Vec::new();
    super::push_shadow(&mut non_opaque_out, &top_edge_sh, top_edge_sh.color, &non_opaque_cast);
    assert_eq!(non_opaque_out.len(), 1, "non-opaque caster must keep full offset rect");
    assert_eq!(non_opaque_out[0].uv, [0.0; 4]);

    // (d) Tiny boxes fall back to 1 unbanded rect; rotated boxes open a KIND_LAYER and stay valid.
    let tiny_cast = make_cast([20.0, 20.0, 60.0, 40.0], 6.0, NO_CLIP, None, true);
    let mut tiny_out = Vec::new();
    super::push_shadow(&mut tiny_out, &ring_sh, ring_sh.color, &tiny_cast);
    super::push_shadow(&mut tiny_out, &top_edge_sh, top_edge_sh.color, &tiny_cast);
    assert_eq!(tiny_out.len(), 2);
    assert!(tiny_out.iter().all(|i| i.uv == [0.0; 4]));

    let mut rt_rot = Runtime::new(
        (ring_sh, top_edge_sh),
        |&(ring_sh, top_edge_sh), _: &mut Cx<(Shadow, Shadow)>| {
            el().size(400.0, 400.0).child(
                el().absolute(60.0, 60.0)
                    .size(220.0, 180.0)
                    .radius(10.0)
                    .fill(Color::BLACK)
                    .rotate(0.25)
                    .box_shadow(ring_sh)
                    .box_shadow(top_edge_sh),
            )
        },
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt_rot.frame(0.0);
    assert!(rt_rot.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)), "rotated box with shadows opens a layer");
    let banded_in_layer: Vec<Instance> = rt_rot
        .instances
        .iter()
        .copied()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0)
        .collect();
    assert_eq!(banded_in_layer.len(), 8, "both crisp shadows band upright inside the rotated layer");
}

#[test]
fn crisp_banded_shadows_match_unbanded_cpu_boot_pixels_byte_for_byte() {
    let ring_sh = Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 0.5, color: Color::WHITE.alpha(0.16), inset: false };
    let top_sh = Shadow { x: 0.0, y: -0.5, blur: 0.0, spread: 0.0, color: Color::WHITE.alpha(0.06), inset: false };
    let solid_sh = Shadow { x: 3.0, y: 3.0, blur: 0.0, spread: 0.0, color: Color { r: 0.05, g: 0.08, b: 0.14, a: 1.0 }, inset: false };

    let mut rt = Runtime::new(
        (ring_sh, top_sh, solid_sh),
        |&(ring_sh, top_sh, solid_sh), _: &mut Cx<(Shadow, Shadow, Shadow)>| {
            el().size(240.0, 200.0)
                .fill(Color { r: 0.04, g: 0.05, b: 0.07, a: 1.0 })
                .child(
                    el().absolute(30.0, 24.0)
                        .size(180.0, 150.0)
                        .radius(10.0)
                        .fill(Color { r: 0.14, g: 0.16, b: 0.20, a: 1.0 })
                        .box_shadow(ring_sh)
                        .box_shadow(top_sh)
                        .box_shadow(solid_sh),
                )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let banded_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0).count();
    assert_eq!(banded_count, 12, "3 crisp shadows on 180x150 rounded box should emit 12 bands");

    // Collapse each shadow's consecutive bands back to one unbanded quad as the reference stream.
    let mut unbanded: Vec<Instance> = Vec::with_capacity(rt.instances.len());
    for &inst in &rt.instances {
        if inst.kind() == Some(crate::render::Kind::Rect) && inst.uv[2] < 0.0 {
            let whole = Instance { uv: [0.0; 4], ..inst };
            if unbanded.last().is_none_or(|prev| bytemuck::bytes_of(prev) != bytemuck::bytes_of(&whole)) {
                unbanded.push(whole);
            }
        } else {
            unbanded.push(inst);
        }
    }

    let paint = |insts: &[Instance]| {
        let mut bgra = vec![0u8; 240 * 200 * 4];
        let scene = CpuScene::new(insts, &rt.text.atlas, &rt.images, (240, 200), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, 240, 200), 1).expect("cpu_boot paints");
        bgra
    };
    assert_eq!(paint(&rt.instances), paint(&unbanded), "banded crisp shadows must match unbanded bytes identically");
}

#[test]
fn own_round_preserves_opaque_caster_guards_ancestor_tighter_bounds_and_larger_radii() {
    let box_rect = [40.0, 40.0, 400.0, 300.0];
    let box_edges = [40.0, 40.0, 440.0, 340.0];

    // No rounded clip at all -> opaque caster preserved.
    assert!(super::own_round_preserves_opaque_caster(box_rect, [16.0; 4], None, None));

    // Matching own circular, continuous, per-corner, or smaller clip radii -> opaque caster preserved.
    assert!(super::own_round_preserves_opaque_caster(box_rect, [16.0; 4], None, Some((box_edges, [16.0; 4]))));
    assert!(super::own_round_preserves_opaque_caster(box_rect, [-16.0; 4], None, Some((box_edges, [-16.0; 4]))));
    assert!(super::own_round_preserves_opaque_caster(
        box_rect,
        [16.0, 16.0, 0.0, 0.0],
        None,
        Some((box_edges, [16.0, 16.0, 0.0, 0.0])),
    ));
    assert!(super::own_round_preserves_opaque_caster(box_rect, [16.0; 4], None, Some((box_edges, [8.0; 4]))));

    // Larger clip radius, mismatched curve sign, tighter mask rect, or ancestor rounded clip -> fallback.
    assert!(!super::own_round_preserves_opaque_caster(box_rect, [8.0; 4], None, Some((box_edges, [20.0; 4]))));
    assert!(!super::own_round_preserves_opaque_caster(box_rect, [16.0; 4], None, Some((box_edges, [-16.0; 4]))));
    assert!(!super::own_round_preserves_opaque_caster(
        box_rect,
        [16.0; 4],
        None,
        Some(([44.0, 40.0, 440.0, 340.0], [16.0; 4])),
    ));
    assert!(!super::own_round_preserves_opaque_caster(
        box_rect,
        [16.0; 4],
        Some(([0.0, 0.0, 480.0, 380.0], [24.0; 4])),
        Some((box_edges, [16.0; 4])),
    ));
}

#[test]
fn self_clipped_opaque_rounded_sheet_bands_outer_shadows_and_tighter_ancestor_falls_back() {
    const BLURRED: Shadow = Shadow {
        x: 0.0,
        y: 12.0,
        blur: 32.0,
        spread: 0.0,
        color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.35 },
        inset: false,
    };
    const CRISP_TOP: Shadow = Shadow {
        x: 0.0,
        y: -0.5,
        blur: 0.0,
        spread: 0.0,
        color: Color { r: 1.0, g: 1.0, b: 1.0, a: 0.08 },
        inset: false,
    };
    let fill = Color { r: 0.14, g: 0.16, b: 0.20, a: 1.0 };

    // 1. Self-clipped opaque rounded sheet emits 4 thin exterior shadow bands (both circular and
    //    per-corner continuous corners).
    for continuous in [false, true] {
        let mut rt = Runtime::new(
            (continuous, fill),
            |&(continuous, fill), _: &mut Cx<(bool, Color)>| {
                let mut sheet = el()
                    .absolute(40.0, 40.0)
                    .size(400.0, 300.0)
                    .fill(fill)
                    .box_shadow(BLURRED);
                sheet = if continuous {
                    sheet
                        .corners([16.0, 16.0, 0.0, 0.0])
                        .continuous_corners()
                        .clip_corners([16.0, 16.0, 0.0, 0.0])
                } else {
                    sheet.radius(16.0).clip_rounded(16.0)
                };
                el().size(480.0, 380.0).child(sheet)
            },
            (480.0, 380.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let sh = shadows_of(&rt.instances, KIND_SHADOW);
        assert_eq!(sh.len(), 4, "continuous={continuous}: self-clipped opaque rounded sheet must emit 4 shadow bands");
        assert!(sh.iter().all(|q| q.uv[2] < 0.0), "continuous={continuous}: all 4 shadow bands must carry uv.z < 0");
    }

    // 2. Crisp offset shadow on a self-clipped opaque rounded sheet bands into 4 quads and matches
    //    unbanded CPU pixels byte-for-byte.
    let mut rt_crisp = Runtime::new(
        fill,
        |&fill, _: &mut Cx<Color>| {
            el().size(240.0, 200.0)
                .fill(Color { r: 0.04, g: 0.05, b: 0.07, a: 1.0 })
                .child(
                    el().absolute(30.0, 24.0)
                        .size(180.0, 150.0)
                        .radius(10.0)
                        .clip_rounded(10.0)
                        .fill(fill)
                        .box_shadow(CRISP_TOP),
                )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_crisp.frame(0.0);
    let banded_crisp = rt_crisp.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0).count();
    assert_eq!(banded_crisp, 4, "crisp offset shadow on self-clipped opaque rounded sheet must emit 4 bands");
    let mut unbanded = Vec::with_capacity(rt_crisp.instances.len());
    for &inst in &rt_crisp.instances {
        if inst.kind() == Some(crate::render::Kind::Rect) && inst.uv[2] < 0.0 {
            let whole = Instance { uv: [0.0; 4], ..inst };
            if unbanded.last().is_none_or(|prev| bytemuck::bytes_of(prev) != bytemuck::bytes_of(&whole)) {
                unbanded.push(whole);
            }
        } else {
            unbanded.push(inst);
        }
    }
    let paint_cpu = |insts: &[Instance]| {
        let mut bgra = vec![0u8; 240 * 200 * 4];
        let scene = CpuScene::new(insts, &rt_crisp.text.atlas, &rt_crisp.images, (240, 200), rt_crisp.clear_color()).spatial_nodes(rt_crisp.spatial_nodes());
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, 240, 200), 1).expect("cpu_boot paints");
        bgra
    };
    assert_eq!(
        paint_cpu(&rt_crisp.instances),
        paint_cpu(&unbanded),
        "banded self-clipped rounded sheet shadow must match unbanded CPU pixels byte-for-byte",
    );

    // 3. Larger own clip radius than box radius falls back to 1 unbanded shadow quad.
    let mut rt_larger = Runtime::new(
        fill,
        |&fill, _: &mut Cx<Color>| {
            el().size(480.0, 380.0).child(
                el().absolute(40.0, 40.0)
                    .size(400.0, 300.0)
                    .radius(4.0)
                    .clip_corners([24.0; 4])
                    .fill(fill)
                    .box_shadow(BLURRED),
            )
        },
        (480.0, 380.0),
        Env::new(true, 1.0),
    );
    rt_larger.frame(0.0);
    let larger_sh = shadows_of(&rt_larger.instances, KIND_SHADOW);
    assert_eq!(larger_sh.len(), 1, "larger own clip radius than box radius must stay unbanded");
    assert_eq!(larger_sh[0].uv, [0.0; 4]);

    // 4. Panel clipped by an enclosing ancestor rounded clip keeps the unbanded fallback.
    let mut rt_anc = Runtime::new(
        fill,
        |&fill, _: &mut Cx<Color>| {
            col().size(480.0, 380.0).clip_rounded(24.0).child(
                el().absolute(0.0, 0.0)
                    .size(400.0, 300.0)
                    .radius(16.0)
                    .clip_rounded(16.0)
                    .fill(fill)
                    .box_shadow(BLURRED),
            )
        },
        (480.0, 380.0),
        Env::new(true, 1.0),
    );
    rt_anc.frame(0.0);
    let anc_sh = shadows_of(&rt_anc.instances, KIND_SHADOW);
    assert_eq!(anc_sh.len(), 1, "panel under enclosing ancestor rounded clip must keep unbanded fallback");
    assert_eq!(anc_sh[0].uv, [0.0; 4]);
}
