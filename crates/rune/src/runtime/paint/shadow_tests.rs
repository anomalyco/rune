use crate::render::{Instance, KIND_INSET, KIND_SHADOW};
use crate::{Color, Cx, El, Env, Live, Runtime, Shadow, el};

fn shadows_of(instances: &[Instance], kind: f32) -> Vec<&Instance> {
    instances.iter().filter(|i| i.params[1] == kind).collect()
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
        assert_eq!(out_sh.len(), 1, "expected 1 outer shadow");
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
        assert_eq!(out_sh.len(), 1, "z={z}: expected 1 outer shadow");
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
        assert_eq!(out_sh.len(), 1, "z={z}: expected outer shadow");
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
    assert_eq!(big_sh.len(), 1, "scaled-up offscreen box whose blur reaches viewport must draw");
    assert_eq!(big_sh[0].params[2], 80.0);
    let bounds = big_sh[0].damage_quad_bounds().expect("shadow has damage bounds");
    assert!(bounds.0 < 400.0, "drawn shadow quad reaches into viewport: {bounds:?}");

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
    assert_eq!(out_sh.len(), 1);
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