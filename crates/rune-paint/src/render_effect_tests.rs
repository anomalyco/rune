use rune_core::ColorMatrix;

use super::{
    BLUR_DOWNSAMPLE_SIGMA, BlurKernel, BlurStyle, MAX_BLUR_KERNEL_RADIUS, RenderEffect,
    RenderEffectChain, blur_premul_f32, blur_support_radius, plan_blur, radius_to_sigma,
    sigma_to_radius,
};
use crate::paint_shader::{ColorFilter, TileMode};

#[test]
fn skia_sigma_radius_round_trip() {
    assert_eq!(radius_to_sigma(0.0), 0.0);
    assert_eq!(radius_to_sigma(-3.0), 0.0);
    assert_eq!(radius_to_sigma(f32::NAN), 0.0);
    assert_eq!(sigma_to_radius(0.5), 0.0);
    assert_eq!(sigma_to_radius(0.2), 0.0);
    for r in [1.0f32, 4.0, 12.5, 100.0] {
        let s = radius_to_sigma(r);
        assert!((s - (0.577_35 * r + 0.5)).abs() < 1e-5);
        assert!((sigma_to_radius(s) - r).abs() < 1e-4);
    }
    assert_eq!(blur_support_radius(2.0), 6);
    assert_eq!(blur_support_radius(0.0), 0);
}

#[test]
fn blur_plan_handles_anisotropic_and_sigma_over_64() {
    let p = plan_blur([256, 128], 120.0, 2.0);
    assert!(!p.down_steps.is_empty());
    // Y stays at full resolution while X is halved until effective sigma <= 8.
    assert_eq!(p.work[1], 128);
    assert!(p.work[0] < 32);
    assert!(p.work_sigma[0] <= BLUR_DOWNSAMPLE_SIGMA + 1e-3);
    assert!((p.work_sigma[1] - 2.0).abs() < 1e-5);

    let k = BlurKernel::new(p.work_sigma[0], TileMode::Decal);
    assert!(k.radius <= MAX_BLUR_KERNEL_RADIUS);
    let sum = k.weights[0] + 2.0 * k.weights[1..=k.radius].iter().sum::<f32>();
    assert!((sum - 1.0).abs() < 1e-5);
}

#[test]
fn anisotropic_blur_and_tile_modes() {
    let (w, h) = (32u32, 16u32);
    let mut src = vec![[0.0f32; 4]; (w * h) as usize];
    src[(8 * w + 16) as usize] = [1.0, 1.0, 1.0, 1.0];
    let out = blur_premul_f32(&src, [w, h], 3.0, 0.0, TileMode::Decal);
    // Spreads horizontally on row 8, stays strictly zero on row 7 and 9.
    assert!(out[(8 * w + 14) as usize][3] > 0.01);
    assert_eq!(out[(7 * w + 16) as usize][3], 0.0);
    assert_eq!(out[(9 * w + 16) as usize][3], 0.0);

    // Solid white buffer: Clamp preserves 1.0 at edges, Decal fades below 1.0.
    let solid = vec![[1.0f32; 4]; 16 * 16];
    let clamped = blur_premul_f32(&solid, [16, 16], 4.0, 4.0, TileMode::Clamp);
    let decal = blur_premul_f32(&solid, [16, 16], 4.0, 4.0, TileMode::Decal);
    assert!((clamped[0][3] - 1.0).abs() < 1e-4);
    assert!(decal[0][3] < 0.5);

    // Repeat wraps a pixel on the left edge onto the right edge.
    let mut edge = vec![[0.0f32; 4]; 16];
    edge[0] = [1.0; 4];
    let rep = blur_premul_f32(&edge, [16, 1], 2.0, 0.0, TileMode::Repeat);
    assert!(rep[15][3] > 0.05);
}

#[test]
fn blur_mask_styles_match_skia_semantics() {
    let (w, h) = (24u32, 24u32);
    let mut src = vec![0u8; (w * h * 4) as usize];
    for y in 8..16 {
        for x in 8..16 {
            let at = ((y * w + x) * 4) as usize;
            src[at..at + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    let run = |style| {
        RenderEffectChain::new()
            .then(RenderEffect::blur_mask(style, 2.5))
            .apply_rgba_premul_u8(&src, w, h, true)
    };
    let alpha = |buf: &[u8], x: u32, y: u32| buf[((y * w + x) * 4 + 3) as usize];

    let normal = run(BlurStyle::Normal);
    let solid = run(BlurStyle::Solid);
    let outer = run(BlurStyle::Outer);
    let inner = run(BlurStyle::Inner);

    // Inside edge (8, 12) and outside edge (6, 12).
    assert!(alpha(&normal, 8, 12) < 255 && alpha(&normal, 8, 12) > 50);
    assert!(alpha(&normal, 6, 12) > 10);

    assert_eq!(alpha(&solid, 8, 12), 255);
    assert_eq!(alpha(&solid, 6, 12), alpha(&normal, 6, 12));

    assert_eq!(alpha(&outer, 8, 12), 0);
    assert_eq!(alpha(&outer, 6, 12), alpha(&normal, 6, 12));

    assert_eq!(alpha(&inner, 8, 12), alpha(&normal, 8, 12));
    assert_eq!(alpha(&inner, 6, 12), 0);
}

#[test]
fn render_effect_chain_offset_shadow_color_filter_clip_and_alpha() {
    let (w, h) = (32u32, 32u32);
    let mut src = vec![0u8; (w * h * 4) as usize];
    for y in 4..12 {
        for x in 4..12 {
            let at = ((y * w + x) * 4) as usize;
            src[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
    }
    let chain = RenderEffectChain::new()
        .then(RenderEffect::Offset { dx: 4.0, dy: 0.0 })
        .then(RenderEffect::DropShadow {
            dx: 0.0,
            dy: 8.0,
            sigma_x: 1.5,
            sigma_y: 1.5,
            color: [0.0, 0.0, 1.0, 1.0],
            shadow_only: false,
        })
        .then(RenderEffect::ColorFilter(ColorFilter::Matrix(ColorMatrix::brightness(0.5))))
        .clip([0.0, 0.0, 24.0, 24.0])
        .alpha(0.5);

    let out = chain.apply_rgba_premul_u8(&src, w, h, true);
    let px = |x: u32, y: u32| {
        let at = ((y * w + x) * 4) as usize;
        [out[at], out[at + 1], out[at + 2], out[at + 3]]
    };
    // Shifted red square at (12, 8), dimmed 0.5 and layer alpha 0.5 -> ~[64, 0, 0, 128].
    let fg = px(12, 8);
    assert!((fg[0] as i32 - 64).abs() <= 2 && fg[2] == 0 && (fg[3] as i32 - 128).abs() <= 1, "{fg:?}");
    // Shadow below at (12, 16) is blue.
    let sh = px(12, 16);
    assert!(sh[2] > 20 && sh[0] == 0 && sh[3] > 40, "{sh:?}");
    // Outside clip is strictly transparent.
    assert_eq!(px(28, 8), [0, 0, 0, 0]);
}
