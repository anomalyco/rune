use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use bytemuck::Zeroable;
use rune_core::color::srgb_encode;
use rune_core::{Blend, BlendMode, ColorMatrix};
use rune_image::pixels::ImageAtlas;
use rune_paint::{
    BlurStyle, ColorFilter, DropShadowEntry, GradientInterpolation, GradientKind, GradientStop,
    Instance, KIND_BACKDROP_BLUR, KIND_RECT, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM,
    LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerDropShadowDraw,
    LayerFilter, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerSpec,
    LocalMatrix, NO_CLIP, PaintShader, RenderEffect, RenderEffectChain, ScrollFadeBlurEdge,
    ScrollFadeExemptRange, ShaderImage, ShaderSampling, SpatialNode, TileMode,
};
use rune_text::{Atlas, FontSmoothing};

use crate::{
    CpuPainter, CpuShaderSite, InstanceBlendDraw, LayerClipMaskDraw, LayerColorFilterDraw,
    LayerPaintShaderDraw, LayerRenderEffectDraw, NeedsGpu, PathFillRule, PathVerb, Scene, Target,
    apply_render_effect_bgra, blur_bgra_premul, paint, rasterize_hairline_mask,
    rasterize_paint_shader_bgra, rasterize_path_mask, skia_blend_bgra_u8, skia_blend_premul_f32,
};

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn backdrop_blur(bounds: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect: bounds,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn bgra_at(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * w + x) * 4) as usize;
    [px[at], px[at + 1], px[at + 2], px[at + 3]]
}

fn max_ch_diff(a: [u8; 4], b: [u8; 4]) -> u8 {
    (0..4).map(|k| a[k].abs_diff(b[k])).max().unwrap_or(0)
}

#[test]
fn non_quarter_rotation_and_affine_render_when_software_effects_enabled() {
    let (w, h) = (64u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let bar = [16.0, 29.0, 32.0, 6.0];
    let insts = [
        Instance::begin_layer(bar, NO_CLIP, LayerSpec::default()).turned(FRAC_PI_4, [32.0, 32.0]),
        rect(bar, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::TurnedLayer)
    );
    let scene = Scene::new(&insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(scene.needs_gpu(), None);
    let mut px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut px, w, h), 1).unwrap();
    assert!(bgra_at(&px, w, 40, 40)[2] > 200, "got {:?}", bgra_at(&px, w, 40, 40));
    assert_eq!(bgra_at(&px, w, 45, 32)[3], 0);

    // 2x3 affine: scale 2x and translate by (10, 10).
    let src_r = [0.0, 0.0, 10.0, 10.0];
    let aff = [
        Instance::begin_layer(src_r, NO_CLIP, LayerSpec::default())
            .affine([2.0, 0.0, 0.0, 2.0, 10.0, 10.0]),
        rect(src_r, [0.0, 1.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let mut px2 = vec![0u8; (w * h * 4) as usize];
    let s2 = Scene::new(&aff, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(s2.needs_gpu(), None);
    paint(&s2, &mut Target::new(&mut px2, w, h), 1).unwrap();
    assert!(bgra_at(&px2, w, 20, 20)[1] > 200);
    assert_eq!(bgra_at(&px2, w, 5, 5)[3], 0);
}

#[test]
fn perspective_sharp_mips_cached_and_additive_turned_layers() {
    let (w, h) = (64u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 3x3 perspective (mild projective taper + translate).
    let r = [0.0, 0.0, 20.0, 20.0];
    let persp = [
        Instance::begin_layer(r, NO_CLIP, LayerSpec::default())
            .perspective([1.0, 0.0, 16.0, 0.0, 1.0, 16.0, 0.005, 0.0, 1.0]),
        rect(r, [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&persp, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::TurnedLayer)
    );
    let mut px = vec![0u8; (w * h * 4) as usize];
    let s = Scene::new(&persp, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(s.needs_gpu(), None);
    paint(&s, &mut Target::new(&mut px, w, h), 1).unwrap();
    assert!(bgra_at(&px, w, 24, 24)[0] > 200, "got {:?}", bgra_at(&px, w, 24, 24));
    assert_eq!(bgra_at(&px, w, 4, 4)[3], 0);

    // LayerFilter::Sharp on 4x magnified 2-pixel step keeps interior crisp.
    let sharp_insts = [
        Instance::begin_layer([0.0, 0.0, 8.0, 8.0], NO_CLIP, LayerSpec::default())
            .affine([4.0, 0.0, 0.0, 4.0, 0.0, 0.0])
            .with_layer_filter(LayerFilter::Sharp),
        rect([0.0, 0.0, 4.0, 8.0], [1.0, 0.0, 0.0, 1.0]),
        rect([4.0, 0.0, 4.0, 8.0], [0.0, 0.0, 1.0, 1.0]),
        Instance::end_layer(),
    ];
    let mut spx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&sharp_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true),
        &mut Target::new(&mut spx, w, h),
        1,
    )
    .unwrap();
    // At x = 14 (1.5 output px left of boundary x = 16), Sharp stays pure red (Linear would blend).
    assert_eq!(bgra_at(&spx, w, 14, 16), [0, 0, 255, 255]);
    assert_eq!(bgra_at(&spx, w, 17, 16), [255, 0, 0, 255]);

    // layer_mips(true) on a 4x minified 2px-stripe pattern averages to ~mid-gray.
    let mut mip_insts = vec![
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default())
            .affine([0.25, 0.0, 0.0, 0.25, 8.0, 8.0])
            .with_layer_mips(true),
    ];
    for x in (0..64).step_by(2) {
        let c = if (x / 2) % 2 == 0 { [1.0, 1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] };
        mip_insts.push(rect([x as f32, 0.0, 2.0, 64.0], c));
    }
    mip_insts.push(Instance::end_layer());
    assert_eq!(
        Scene::new(&mip_insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::TurnedLayer)
    );
    let mut mpx = vec![0u8; (w * h * 4) as usize];
    let ms = Scene::new(&mip_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(ms.needs_gpu(), None);
    paint(&ms, &mut Target::new(&mut mpx, w, h), 1).unwrap();
    let mid = bgra_at(&mpx, w, 16, 16);
    assert!((100..=155).contains(&mid[0]) && mid[3] == 255, "mip avg got {mid:?}");

    // Cached + rotated layer and PlusLighter + spatial offset layer.
    let mut cached_begin =
        Instance::begin_layer([20.0, 20.0, 16.0, 16.0], NO_CLIP, LayerSpec::default())
            .turned(FRAC_PI_4, [28.0, 28.0]);
    cached_begin.params[3] = 1.0;
    let cached_insts = [cached_begin, rect([20.0, 20.0, 16.0, 16.0], [1.0, 1.0, 0.0, 1.0]), Instance::end_layer()];
    let mut cpx = vec![0u8; (w * h * 4) as usize];
    let cs = Scene::new(&cached_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(cs.needs_gpu(), None);
    paint(&cs, &mut Target::new(&mut cpx, w, h), 1).unwrap();
    assert_eq!(bgra_at(&cpx, w, 28, 28), [0, 255, 255, 255]);

    let mut sn = SpatialNode::IDENTITY;
    sn.offset = [10.0, 10.0];
    let nodes = [SpatialNode::IDENTITY, sn];
    let add_insts = [
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec { blend: Blend::PlusLighter, ..Default::default() })
            .with_spatial_id(1),
        rect([0.0, 0.0, 16.0, 16.0], [0.5, 0.0, 0.0, 0.5]),
        rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.5, 0.0, 0.5]),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&add_insts, &atlas, &images, (w, h), [0.0; 4]).spatial_nodes(&nodes).needs_gpu(),
        Some(NeedsGpu::TurnedLayer)
    );
    let mut apx = vec![0u8; (w * h * 4) as usize];
    let as_ = Scene::new(&add_insts, &atlas, &images, (w, h), [0.0; 4])
        .spatial_nodes(&nodes)
        .software_effects(true);
    assert_eq!(as_.needs_gpu(), None);
    paint(&as_, &mut Target::new(&mut apx, w, h), 1).unwrap();
    let got = bgra_at(&apx, w, 18, 18);
    assert!(got[2].abs_diff(128) <= 2 && got[1].abs_diff(128) <= 2 && got[3] >= 254, "got {got:?}");
}

#[test]
fn all_29_blend_modes_skia_exact_layers_and_single_draws() {
    let (w, h) = (16u32, 16u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let src = [0.20f32, 0.35, 0.10, 0.50]; // premultiplied
    let dst = [0.40f32, 0.20, 0.60, 0.80]; // premultiplied

    // Verify Skia-exact translucent Multiply/Darken/Lighten equations directly.
    let mul = skia_blend_premul_f32(BlendMode::Multiply, src, dst);
    assert!((mul[0] - (0.20 * 0.40 + 0.20 * 0.20 + 0.40 * 0.50)).abs() < 1e-6);
    let dk = skia_blend_premul_f32(BlendMode::Darken, src, dst);
    assert!((dk[0] - (0.20 + 0.40 - (0.20 * 0.80f32).max(0.40 * 0.50))).abs() < 1e-6);
    let lt = skia_blend_premul_f32(BlendMode::Lighten, src, dst);
    assert!((lt[0] - (0.20 + 0.40 - (0.20 * 0.80f32).min(0.40 * 0.50))).abs() < 1e-6);
    // Transparent source leaves destination unchanged under Skia-exact Darken.
    assert_eq!(skia_blend_premul_f32(BlendMode::Darken, [0.0; 4], dst), dst);

    for mode in BlendMode::ALL {
        let mut want = [
            (dst[2] * 255.0).round() as u8,
            (dst[1] * 255.0).round() as u8,
            (dst[0] * 255.0).round() as u8,
            (dst[3] * 255.0).round() as u8,
        ];
        skia_blend_bgra_u8(mode, &mut want, src);

        // 1. Layer composite.
        let layer_insts = [
            rect([0.0, 0.0, 16.0, 16.0], dst),
            Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec::default())
                .with_blend_mode(mode),
            rect([0.0, 0.0, 16.0, 16.0], src),
            Instance::end_layer(),
        ];
        let mut lpx = vec![0u8; (w * h * 4) as usize];
        paint(
            &Scene::new(&layer_insts, &atlas, &images, (w, h), [0.0; 4])
                .dither(false)
                .software_effects(true),
            &mut Target::new(&mut lpx, w, h),
            1,
        )
        .unwrap();
        let got_l = bgra_at(&lpx, w, 8, 8);
        assert!(max_ch_diff(got_l, want) <= 2, "layer {mode:?}: got {got_l:?}, want {want:?}");

        // 2. Single-draw override (no wrapping layer).
        let single_insts = [rect([0.0, 0.0, 16.0, 16.0], dst), rect([0.0, 0.0, 16.0, 16.0], src)];
        let blends = [InstanceBlendDraw { instance: 1, mode }];
        let mut spx = vec![0u8; (w * h * 4) as usize];
        paint(
            &Scene::new(&single_insts, &atlas, &images, (w, h), [0.0; 4])
                .dither(false)
                .software_effects(true)
                .instance_blend_modes(&blends),
            &mut Target::new(&mut spx, w, h),
            1,
        )
        .unwrap();
        let got_s = bgra_at(&spx, w, 8, 8);
        assert!(max_ch_diff(got_s, want) <= 2, "single {mode:?}: got {got_s:?}, want {want:?}");
    }

    // Opaque single-draw with Multiply must NOT cull the backdrop underneath it.
    let occ_insts = [
        rect([0.0, 0.0, 64.0, 32.0], [1.0, 0.0, 0.0, 1.0]),
        rect([0.0, 0.0, 64.0, 32.0], [0.0, 1.0, 0.0, 1.0]),
    ];
    let blends = [InstanceBlendDraw { instance: 1, mode: BlendMode::Multiply }];
    let mut opx = vec![0u8; 64 * 32 * 4];
    paint(
        &Scene::new(&occ_insts, &atlas, &images, (64, 32), [0.0; 4])
            .software_effects(true)
            .instance_blend_modes(&blends),
        &mut Target::new(&mut opx, 64, 32),
        1,
    )
    .unwrap();
    assert_eq!(bgra_at(&opx, 64, 32, 16), [0, 0, 0, 255]);
}

#[test]
fn linear_blend_encodes_bgra8_unorm_srgb() {
    let (w, h) = (32u32, 32u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    // 50% linear white over opaque black -> linear 0.5 -> sRGB ~188 (not 128).
    let insts = [rect([0.0, 0.0, 32.0, 32.0], [0.5, 0.5, 0.5, 0.5])];
    assert_eq!(
        Scene::new(&insts, &atlas, &images, (w, h), [0.0, 0.0, 0.0, 1.0])
            .srgb_blend(false)
            .needs_gpu(),
        Some(NeedsGpu::LinearBlend)
    );
    let mut px = vec![0u8; (w * h * 4) as usize];
    let s = Scene::new(&insts, &atlas, &images, (w, h), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(false)
        .dither(false)
        .software_effects(true);
    assert_eq!(s.needs_gpu(), None);
    paint(&s, &mut Target::new(&mut px, w, h), 1).unwrap();
    let want = (srgb_encode(0.5) * 255.0).round() as u8;
    let got = bgra_at(&px, w, 16, 16);
    assert!(got[0].abs_diff(want) <= 1 && got[3] == 255, "got {got:?}, want ~{want}");

    // Linear clear color (0.25) is also encoded to sRGB.
    let mut cpx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&[], &atlas, &images, (w, h), [0.25, 0.0, 0.0, 1.0])
            .srgb_blend(false)
            .software_effects(true),
        &mut Target::new(&mut cpx, w, h),
        1,
    )
    .unwrap();
    let want_c = (srgb_encode(0.25) * 255.0).round() as u8;
    assert!(bgra_at(&cpx, w, 8, 8)[2].abs_diff(want_c) <= 1);
}

#[test]
fn motion_blur_scroll_fade_blur_and_nested_backdrop_blur() {
    let (w, h) = (64u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 1. LayerMotionBlur (horizontal 16 px smear, both box and smooth shutter).
    let box_r = [24.0, 20.0, 16.0, 24.0];
    let mut mb_begin = Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default());
    mb_begin.params[3] = LAYER_MOTION_BLUR_PARAM;
    let mb_insts = [mb_begin, rect(box_r, [1.0, 1.0, 1.0, 1.0]), Instance::end_layer()];
    assert_eq!(
        Scene::new(&mb_insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::LayerMotionBlur)
    );
    for smooth in [false, true] {
        let mb = LayerMotionBlurDraw::new(0, box_r, [32.0, 32.0], [12.0, 0.0], [0.0; 4], 32.0, smooth).unwrap();
        let mut px = vec![0u8; (w * h * 4) as usize];
        let s = Scene::new(&mb_insts, &atlas, &images, (w, h), [0.0; 4])
            .software_effects(true)
            .layer_motion_blurs(std::slice::from_ref(&mb));
        assert_eq!(s.needs_gpu(), None);
        paint(&s, &mut Target::new(&mut px, w, h), 1).unwrap();
        let tail = bgra_at(&px, w, 22, 32)[3];
        assert!(tail > 10 && tail < 200, "smooth={smooth} tail={tail}");
        assert_eq!(bgra_at(&px, w, 32, 32)[3], 255);
    }

    // 2. ScrollFadeBlur with an exempt sticky rect at the top edge.
    let vp = [0.0, 0.0, 64.0, 64.0];
    let mut sfb_begin = Instance::begin_layer(vp, vp, LayerSpec::default());
    sfb_begin.params[3] = LAYER_SCROLL_FADE_BLUR_PARAM;
    let sfb_insts = [
        sfb_begin,
        rect([0.0, 0.0, 32.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        rect([32.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0]),
        // Exempt sticky green bar at y = 0..4, x = 48..60.
        rect([48.0, 0.0, 12.0, 4.0], [0.0, 1.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&sfb_insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::ScrollFadeBlur)
    );
    let mut sfb = LayerScrollFadeBlurDraw::new(
        0,
        vp,
        [
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge { strip_width_px: 20.0, sigma_edge_px: 6.0 },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .unwrap();
    sfb.exempt_ranges.push(ScrollFadeExemptRange { start: 3, end: 4, edge_mask: 0b0010 });
    sfb.refresh_hash();
    let mut spx = vec![0u8; (w * h * 4) as usize];
    let ss = Scene::new(&sfb_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .layer_scroll_fade_blurs(std::slice::from_ref(&sfb));
    assert_eq!(ss.needs_gpu(), None);
    paint(&ss, &mut Target::new(&mut spx, w, h), 1).unwrap();
    // Top seam (31, 1) blurs red & blue together; interior seam (31, 40) stays sharp red.
    let top_seam = bgra_at(&spx, w, 31, 1);
    assert!(top_seam[0] > 40 && top_seam[2] > 40, "top_seam={top_seam:?}");
    assert_eq!(bgra_at(&spx, w, 31, 40), [0, 0, 255, 255]);
    // Exempt sticky rect stays crisp green with zero bleed onto x = 47.
    assert_eq!(bgra_at(&spx, w, 54, 1), [0, 255, 0, 255]);
    assert_eq!(bgra_at(&spx, w, 47, 1)[1], 0);

    // 3. Nested BackdropBlur inside an isolated layer (and inside a flat layer).
    let nested = [
        Instance::begin_layer(vp, NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() }),
        rect([0.0, 0.0, 32.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        rect([32.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0]),
        backdrop_blur([16.0, 16.0, 32.0, 32.0], 6.0),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&nested, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::BackdropBlur)
    );
    let mut npx = vec![0u8; (w * h * 4) as usize];
    let ns = Scene::new(&nested, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(ns.needs_gpu(), None);
    paint(&ns, &mut Target::new(&mut npx, w, h), 1).unwrap();
    let blurred_seam = bgra_at(&npx, w, 31, 32);
    assert!(blurred_seam[0] > 40 && blurred_seam[2] > 40, "nested blur seam={blurred_seam:?}");

    // Flat (opaque, scissor-only) layer containing a BackdropBlur.
    let flat_nested = [
        rect([0.0, 0.0, 32.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        rect([32.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0]),
        Instance::begin_layer(vp, [8.0, 8.0, 56.0, 56.0], LayerSpec::default()),
        backdrop_blur([16.0, 16.0, 32.0, 32.0], 6.0),
        Instance::end_layer(),
    ];
    let mut fpx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&flat_nested, &atlas, &images, (w, h), [0.0; 4]).software_effects(true),
        &mut Target::new(&mut fpx, w, h),
        1,
    )
    .unwrap();
    let fseam = bgra_at(&fpx, w, 31, 32);
    assert!(fseam[0] > 40 && fseam[2] > 40, "flat nested blur seam={fseam:?}");
}

#[test]
fn layer_blur_mask_drop_shadow_color_filter_render_effect_and_shaders() {
    let (w, h) = (64u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let box_r = [20.0, 20.0, 16.0, 16.0];

    // 1. LayerBlur
    let blur_insts = [
        Instance::begin_layer(box_r, NO_CLIP, LayerSpec { blur: 3.0, ..Default::default() }),
        rect(box_r, [1.0, 1.0, 1.0, 1.0]),
        Instance::end_layer(),
    ];
    assert_eq!(
        Scene::new(&blur_insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::LayerBlur)
    );
    let mut px = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&blur_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true),
        &mut Target::new(&mut px, w, h),
        1,
    )
    .unwrap();
    let halo = bgra_at(&px, w, 17, 28)[3];
    assert!(halo > 10 && halo < 200, "halo={halo}");

    // 2. LayerMask (left-to-right 0 -> 1)
    let mut mask_begin = Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default());
    mask_begin.params[3] = LAYER_MASK_PARAM;
    let mask_insts = [mask_begin, rect(box_r, [1.0, 1.0, 1.0, 1.0]), Instance::end_layer()];
    let masks = [LayerMaskDraw::new(0, box_r, FRAC_PI_2, &[(0.0, 0.0), (1.0, 1.0)])];
    let mut mpx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&mask_insts, &atlas, &images, (w, h), [0.0; 4])
            .software_effects(true)
            .layer_masks(&masks),
        &mut Target::new(&mut mpx, w, h),
        1,
    )
    .unwrap();
    assert!(bgra_at(&mpx, w, 21, 28)[3] < 40);
    assert!(bgra_at(&mpx, w, 34, 28)[3] > 200);

    // 3. LayerDropShadow
    let mut ds_begin = Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default());
    ds_begin.params[3] = LAYER_DROP_SHADOW_PARAM;
    let ds_insts = [ds_begin, rect(box_r, [1.0, 0.0, 0.0, 1.0]), Instance::end_layer()];
    let ds = LayerDropShadowDraw::new(
        0,
        box_r,
        &[DropShadowEntry { offset_px: [0.0, 10.0], sigma_px: 1.5, color: [0.0, 0.0, 1.0, 1.0] }],
    )
    .unwrap();
    let mut dpx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&ds_insts, &atlas, &images, (w, h), [0.0; 4])
            .software_effects(true)
            .layer_drop_shadows(std::slice::from_ref(&ds)),
        &mut Target::new(&mut dpx, w, h),
        1,
    )
    .unwrap();
    assert_eq!(bgra_at(&dpx, w, 28, 28), [0, 0, 255, 255]);
    assert!(bgra_at(&dpx, w, 28, 40)[0] > 150 && bgra_at(&dpx, w, 28, 40)[2] == 0);

    // 4. ColorFilter (Matrix, Blend, Lighting, Compose)
    let cf_insts = [
        Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default()),
        rect(box_r, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let cfs = [LayerColorFilterDraw {
        layer_instance: 0,
        filter: ColorFilter::Matrix(ColorMatrix::invert(1.0))
            .then(ColorFilter::Lighting { mul: [1.0, 0.5, 1.0], add: [0.0, 0.0, 0.0] }),
    }];
    let mut cpx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
            .software_effects(true)
            .layer_color_filters(&cfs),
        &mut Target::new(&mut cpx, w, h),
        1,
    )
    .unwrap();
    let got_cf = bgra_at(&cpx, w, 28, 28);
    assert!(got_cf[0] == 255 && got_cf[1].abs_diff(128) <= 2 && got_cf[2] == 0, "got {got_cf:?}");

    // 5. RenderEffectChain: all 4 BlurStyles, sigma > 64, all 4 TileModes, offset, clip_rect, alpha.
    for style in [BlurStyle::Normal, BlurStyle::Solid, BlurStyle::Outer, BlurStyle::Inner] {
        let mut buf = vec![0u8; 32 * 32 * 4];
        for y in 8..24 {
            for x in 8..24 {
                let at = (y * 32 + x) * 4;
                buf[at..at + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let chain = RenderEffectChain::new().then(RenderEffect::blur_mask(style, 2.5));
        apply_render_effect_bgra(&mut buf, 32, 32, &chain);
        let inside = bgra_at(&buf, 32, 16, 16)[3];
        let outside = bgra_at(&buf, 32, 6, 16)[3];
        match style {
            BlurStyle::Normal => assert!(inside > 200 && outside > 10),
            BlurStyle::Solid => assert!(inside == 255 && outside > 10),
            BlurStyle::Outer => assert!(inside == 0 && outside > 10),
            BlurStyle::Inner => assert!(inside > 200 && outside == 0),
        }
    }
    for tile in [TileMode::Clamp, TileMode::Repeat, TileMode::Mirror, TileMode::Decal] {
        let mut buf = vec![255u8; 32 * 32 * 4];
        blur_bgra_premul(&mut buf, 32, 32, 80.0, 80.0, tile);
        let a = bgra_at(&buf, 32, 16, 16)[3];
        if tile == TileMode::Decal {
            assert!(a < 100, "decal sigma=80 should fade, got {a}");
        } else {
            assert!(a >= 253, "{tile:?} sigma=80 should preserve constant, got {a}");
        }
    }

    // Layer-local clip_rect on a padded RenderEffectChain + CpuPainter invalidation on step edit.
    let re1 = [LayerRenderEffectDraw::new(
        0,
        cf_insts[0].rect,
        RenderEffectChain::new()
            .then(RenderEffect::Blur { sigma_x: 3.0, sigma_y: 3.0, tile: TileMode::Decal })
            .clip([0.0, 0.0, 16.0, 16.0])
            .alpha(0.5),
    )
    .unwrap()];
    let re2 = [LayerRenderEffectDraw::new(
        0,
        cf_insts[0].rect,
        RenderEffectChain::new()
            .then(RenderEffect::Offset { dx: 8.0, dy: 0.0 })
            .clip([0.0, 0.0, 16.0, 16.0])
            .alpha(0.5),
    )
    .unwrap()];
    let mut painter = CpuPainter::new(1);
    let mut rpx = vec![0u8; (w * h * 4) as usize];
    painter
        .paint(
            &Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
                .software_effects(true)
                .layer_render_effects(&re1),
            &mut Target::new(&mut rpx, w, h),
        )
        .unwrap();
    assert_eq!(bgra_at(&rpx, w, 18, 28)[3], 0, "clip_rect must clip blur halo outside layer");
    assert!(bgra_at(&rpx, w, 22, 28)[3] > 40);
    painter
        .paint(
            &Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
                .software_effects(true)
                .layer_render_effects(&re2),
            &mut Target::new(&mut rpx, w, h),
        )
        .unwrap();
    assert_eq!(bgra_at(&rpx, w, 22, 28)[3], 0, "CpuPainter must repaint after RenderEffect change");
    assert!(bgra_at(&rpx, w, 32, 28)[3].abs_diff(128) <= 2);

    // 6. ElementShader with and without CpuShaderEval.
    let mut sh_begin = Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default());
    sh_begin.params[3] = LAYER_SHADER_PARAM;
    let sh_insts = [sh_begin, rect(box_r, [1.0, 0.0, 0.0, 1.0]), Instance::end_layer()];
    assert_eq!(
        Scene::new(&sh_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true).needs_gpu(),
        Some(NeedsGpu::ElementShader)
    );
    let swap_rb = |site: &CpuShaderSite<'_>, out: &mut [u8]| {
        let mid = site.sample_uv([0.5, 0.5]);
        assert!(mid[0] > 0.9);
        for (d, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(site.src_bgra.as_chunks::<4>().0) {
            *d = [s[2], s[1], s[0], s[3]];
        }
    };
    let mut shpx = vec![0u8; (w * h * 4) as usize];
    let shs = Scene::new(&sh_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .cpu_shader_eval(&swap_rb);
    assert_eq!(shs.needs_gpu(), None);
    paint(&shs, &mut Target::new(&mut shpx, w, h), 1).unwrap();
    assert_eq!(bgra_at(&shpx, w, 28, 28), [255, 0, 0, 255]);

    // 7. PaintShader (image tile modes + 3x3 matrix, all 4 gradients, compose, layer pass).
    let tex = [255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255];
    let img = [ShaderImage::new(2, 2, &tex).unwrap()];
    let img_shader = PaintShader::Image {
        image: 0,
        tile_x: TileMode::Repeat,
        tile_y: TileMode::Mirror,
        sampling: ShaderSampling::Nearest,
        local_matrix: LocalMatrix::IDENTITY,
    };
    let ps_draw = [LayerPaintShaderDraw {
        layer_instance: 0,
        shader: &img_shader,
        images: &img,
        blend: BlendMode::SrcIn,
        state_hash: 42,
    }];
    let mut pspx = vec![0u8; (w * h * 4) as usize];
    paint(
        &Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
            .software_effects(true)
            .layer_paint_shaders(&ps_draw),
        &mut Target::new(&mut pspx, w, h),
        1,
    )
    .unwrap();
    assert_eq!(bgra_at(&pspx, w, 20, 20), [0, 0, 255, 255]);
    assert_eq!(bgra_at(&pspx, w, 21, 20), [0, 255, 0, 255]);
    assert_eq!(bgra_at(&pspx, w, 10, 10)[3], 0);

    let stops = vec![
        GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
        GradientStop::new(1.0, [0.0, 0.0, 1.0, 1.0]),
    ];
    for kind in [
        GradientKind::Linear { start: [0.0, 0.0], end: [16.0, 0.0] },
        GradientKind::Radial { center: [8.0, 8.0], radius: 8.0 },
        GradientKind::TwoPointConical { start: [4.0, 8.0], start_radius: 1.0, end: [12.0, 8.0], end_radius: 6.0 },
        GradientKind::Sweep { center: [8.0, 8.0], start_angle_deg: 0.0, end_angle_deg: 360.0 },
    ] {
        let shader = PaintShader::Compose {
            dst: Box::new(PaintShader::Gradient {
                kind,
                stops: stops.clone(),
                tile: TileMode::Clamp,
                interpolation: GradientInterpolation::Unpremul,
                local_matrix: LocalMatrix::IDENTITY,
            }),
            src: Box::new(PaintShader::Color([0.0, 0.25, 0.0, 0.25])),
            mode: BlendMode::Normal,
        };
        let mut gpx = vec![0u8; 16 * 16 * 4];
        rasterize_paint_shader_bgra(&shader, 16, 16, [0.0, 0.0], &[], &mut gpx);
        assert!(gpx.iter().any(|&b| b > 0));
    }

    // 8. SlugText accepted only under software_effects(true).
    assert_eq!(
        Scene::new(&[], &atlas, &images, (w, h), [0.0; 4])
            .font_smoothing(FontSmoothing::Slug)
            .needs_gpu(),
        Some(NeedsGpu::SlugText)
    );
    assert_eq!(
        Scene::new(&[], &atlas, &images, (w, h), [0.0; 4])
            .font_smoothing(FontSmoothing::Slug)
            .software_effects(true)
            .needs_gpu(),
        None
    );
}

#[test]
fn path_fill_rules_inverse_fills_conics_hairlines_and_clip_masks() {
    // Two concentric clockwise squares: outer [4,4..28,28], inner [10,10..22,22].
    let sq = |x0: f32, y0: f32, x1: f32, y1: f32| {
        [
            PathVerb::MoveTo([x0, y0]),
            PathVerb::LineTo([x1, y0]),
            PathVerb::LineTo([x1, y1]),
            PathVerb::LineTo([x0, y1]),
            PathVerb::Close,
        ]
    };
    let mut verbs = Vec::new();
    verbs.extend(sq(4.0, 4.0, 28.0, 28.0));
    verbs.extend(sq(10.0, 10.0, 22.0, 22.0));
    let mut mask = vec![0u8; 32 * 32];
    let at = |m: &[u8], x: usize, y: usize| m[y * 32 + x];

    rasterize_path_mask(&verbs, PathFillRule::NonZero, 32, 32, [0.0, 0.0], &mut mask);
    assert_eq!((at(&mask, 1, 1), at(&mask, 6, 16), at(&mask, 16, 16)), (0, 255, 255));

    rasterize_path_mask(&verbs, PathFillRule::EvenOdd, 32, 32, [0.0, 0.0], &mut mask);
    assert_eq!((at(&mask, 1, 1), at(&mask, 6, 16), at(&mask, 16, 16)), (0, 255, 0));

    rasterize_path_mask(&verbs, PathFillRule::InverseNonZero, 32, 32, [0.0, 0.0], &mut mask);
    assert_eq!((at(&mask, 1, 1), at(&mask, 6, 16), at(&mask, 16, 16)), (255, 0, 0));

    rasterize_path_mask(&verbs, PathFillRule::InverseEvenOdd, 32, 32, [0.0, 0.0], &mut mask);
    assert_eq!((at(&mask, 1, 1), at(&mask, 6, 16), at(&mask, 16, 16)), (255, 0, 255));

    // Path extending left of x = 0 preserves winding across the visible buffer.
    let off_left = sq(-20.0, 4.0, 12.0, 28.0);
    rasterize_path_mask(&off_left, PathFillRule::NonZero, 32, 32, [0.0, 0.0], &mut mask);
    assert_eq!((at(&mask, 0, 16), at(&mask, 10, 16), at(&mask, 20, 16)), (255, 255, 0));

    // Conic quarter-circle + quad + cubic + hairline.
    let w_arc = std::f32::consts::FRAC_1_SQRT_2;
    let curve = [
        PathVerb::MoveTo([4.0, 16.0]),
        PathVerb::ConicTo([4.0, 4.0], [16.0, 4.0], w_arc),
        PathVerb::QuadTo([28.0, 4.0], [28.0, 16.0]),
        PathVerb::CubicTo([28.0, 28.0], [4.0, 28.0], [4.0, 16.0]),
        PathVerb::Close,
    ];
    rasterize_hairline_mask(&curve, 32, 32, [0.0, 0.0], &mut mask);
    assert!(at(&mask, 16, 4) > 100);
    assert_eq!(at(&mask, 16, 16), 0);

    // Inverse LayerClipMaskDraw punches a hole in a layer and keeps pixels outside the mask rect.
    let mut hole = vec![0u8; 8 * 8];
    hole.fill(255);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let insts = [
        Instance::begin_layer([0.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec::default()),
        rect([0.0, 0.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let clips = [LayerClipMaskDraw {
        layer_instance: 0,
        origin: [12, 12],
        width: 8,
        height: 8,
        mask: &hole,
        inverse: true,
        state_hash: 7,
    }];
    let mut px = vec![0u8; 32 * 32 * 4];
    paint(
        &Scene::new(&insts, &atlas, &images, (32, 32), [0.0; 4])
            .software_effects(true)
            .layer_clip_masks(&clips),
        &mut Target::new(&mut px, 32, 32),
        1,
    )
    .unwrap();
    assert_eq!(bgra_at(&px, 32, 16, 16), [0, 0, 0, 0]);
    assert_eq!(bgra_at(&px, 32, 4, 4), [0, 0, 255, 255]);
}
