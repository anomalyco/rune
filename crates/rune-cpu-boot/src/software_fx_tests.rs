use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use bytemuck::Zeroable;
use rune_core::ColorMatrix;
use rune_image::pixels::ImageAtlas;
use rune_paint::{
    BlurStyle, ColorFilter, DropShadowEntry, GradientInterpolation, GradientKind, GradientStop,
    Instance, KIND_RECT, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LayerDropShadowDraw,
    LayerMaskDraw, LayerSpec, LocalMatrix, NO_CLIP, PaintShader, RenderEffect, RenderEffectChain,
    TileMode,
};
use rune_text::Atlas;

use crate::{
    LayerColorFilterDraw, LayerRenderEffectDraw, NeedsGpu, Scene, Target, paint,
    rasterize_paint_shader_bgra,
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

fn bgra_at(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * w + x) * 4) as usize;
    [px[at], px[at + 1], px[at + 2], px[at + 3]]
}

#[test]
fn non_quarter_rotation_and_affine_render_when_software_effects_enabled() {
    let (w, h) = (64u32, 64u32);
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    // Horizontal bar 32x6 centered at (32, 32), rotated 45° clockwise.
    let bar = [16.0, 29.0, 32.0, 6.0];
    let insts = [
        Instance::begin_layer(bar, NO_CLIP, LayerSpec::default()).turned(FRAC_PI_4, [32.0, 32.0]),
        rect(bar, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    // Default scene preserves GPU-handover escalation.
    assert_eq!(
        Scene::new(&insts, &atlas, &images, (w, h), [0.0; 4]).needs_gpu(),
        Some(NeedsGpu::TurnedLayer)
    );
    let scene = Scene::new(&insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    assert_eq!(scene.needs_gpu(), None);
    let mut px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut px, w, h), 1).unwrap();
    // Diagonal point (40, 40) is inside the rotated bar; unrotated end (45, 32) is empty.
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
fn layer_blur_mask_drop_shadow_color_filter_and_render_effect_on_cpu() {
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
    let s = Scene::new(&blur_insts, &atlas, &images, (w, h), [0.0; 4]).software_effects(true);
    paint(&s, &mut Target::new(&mut px, w, h), 1).unwrap();
    // Outside the 20..36 box, blur halo is visible at (17, 28).
    let halo = bgra_at(&px, w, 17, 28)[3];
    assert!(halo > 10 && halo < 200, "halo={halo}");

    // 2. LayerMask (left-to-right 0 -> 1)
    let mut mask_begin = Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default());
    mask_begin.params[3] = LAYER_MASK_PARAM;
    let mask_insts = [mask_begin, rect(box_r, [1.0, 1.0, 1.0, 1.0]), Instance::end_layer()];
    let masks = [LayerMaskDraw::new(0, box_r, FRAC_PI_2, &[(0.0, 0.0), (1.0, 1.0)])];
    let mut mpx = vec![0u8; (w * h * 4) as usize];
    let ms = Scene::new(&mask_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .layer_masks(&masks);
    assert_eq!(ms.needs_gpu(), None);
    paint(&ms, &mut Target::new(&mut mpx, w, h), 1).unwrap();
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
    let dss = Scene::new(&ds_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .layer_drop_shadows(std::slice::from_ref(&ds));
    assert_eq!(dss.needs_gpu(), None);
    paint(&dss, &mut Target::new(&mut dpx, w, h), 1).unwrap();
    // Red foreground at (28, 28), blue shadow at (28, 40).
    assert_eq!(bgra_at(&dpx, w, 28, 28), [0, 0, 255, 255]);
    assert!(bgra_at(&dpx, w, 28, 40)[0] > 150 && bgra_at(&dpx, w, 28, 40)[2] == 0);

    // 4. LayerColorFilterDraw (invert red -> cyan)
    let cf_insts = [
        Instance::begin_layer(box_r, NO_CLIP, LayerSpec::default()),
        rect(box_r, [1.0, 0.0, 0.0, 1.0]),
        Instance::end_layer(),
    ];
    let cfs = [LayerColorFilterDraw {
        layer_instance: 0,
        filter: ColorFilter::Matrix(ColorMatrix::invert(1.0)),
    }];
    let mut cpx = vec![0u8; (w * h * 4) as usize];
    let cs = Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .layer_color_filters(&cfs);
    paint(&cs, &mut Target::new(&mut cpx, w, h), 1).unwrap();
    assert_eq!(bgra_at(&cpx, w, 28, 28), [255, 255, 0, 255]);

    // 5. LayerRenderEffectDraw (outer blur mask)
    let res = [LayerRenderEffectDraw::new(
        0,
        cf_insts[0].rect,
        RenderEffectChain::new().then(RenderEffect::blur_mask(BlurStyle::Outer, 2.5)),
    )
    .unwrap()];
    let mut rpx = vec![0u8; (w * h * 4) as usize];
    let rs = Scene::new(&cf_insts, &atlas, &images, (w, h), [0.0; 4])
        .software_effects(true)
        .layer_render_effects(&res);
    paint(&rs, &mut Target::new(&mut rpx, w, h), 1).unwrap();
    assert_eq!(bgra_at(&rpx, w, 28, 28)[3], 0);
    assert!(bgra_at(&rpx, w, 18, 28)[3] > 10);

    // 6. PaintShader BGRA rasterization helper (sweep gradient).
    let shader = PaintShader::Gradient {
        kind: GradientKind::Sweep { center: [8.0, 8.0], start_angle_deg: 0.0, end_angle_deg: 360.0 },
        stops: vec![
            GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
            GradientStop::new(1.0, [0.0, 0.0, 1.0, 1.0]),
        ],
        tile: TileMode::Clamp,
        interpolation: GradientInterpolation::Unpremul,
        local_matrix: LocalMatrix::IDENTITY,
    };
    let mut spx = vec![0u8; 16 * 16 * 4];
    rasterize_paint_shader_bgra(&shader, 16, 16, [0.0, 0.0], &[], &mut spx);
    // +X (15, 8) is near angle 0 -> red (BGRA [0, 0, ~255, 255]).
    assert!(bgra_at(&spx, 16, 15, 8)[2] > 240);
}
