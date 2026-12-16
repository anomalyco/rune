//! End-to-end GPU (`Rgba16Float` wide-color, `srgb_blend`, linear sRGB) and CPU (`cpu_boot`)
//! regression tests for Display P3 images (`ColorGamut::DisplayP3` + `IMAGE_FLAG_DISPLAY_P3`).

use std::sync::Arc;

use crate::render::{
    Gpu, KIND_IMAGE, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, cpu_boot,
    instance::shader_consts as sc,
};
use crate::{Color, ColorGamut, Env, ImageCache, ImageFilter, Pixels, PixelsWrap, Runtime, el, row};

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut c = !0u32;
    for &b in kind.iter().chain(body.iter()) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    out.extend_from_slice(&(!c).to_be_bytes());
}

/// Encodes straight-alpha RGBA8 pixels as a PNG3 tagged with Display P3 `cICP` (`[12, 13, 0, 1]`).
fn encode_display_p3_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    use image::ImageEncoder;
    let mut plain = Vec::new();
    image::codecs::png::PngEncoder::new(&mut plain)
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .unwrap();
    let ihdr_len = u32::from_be_bytes(plain[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let mut out = Vec::with_capacity(plain.len() + 16);
    out.extend_from_slice(&plain[..split]);
    push_png_chunk(&mut out, b"cICP", &[12, 13, 0, 1]);
    out.extend_from_slice(&plain[split..]);
    out
}

#[test]
fn display_p3_image_renders_unclamped_on_rgba16float_matching_color_p3() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    // 4x1 Display P3 strip: pure P3 red, pure P3 green, 50%-alpha P3 red, warm P3 orange.
    let strip = encode_display_p3_png(
        4,
        1,
        &[
            255, 0, 0, 255,
            0, 255, 0, 255,
            255, 0, 0, 128,
            200, 120, 60, 255,
        ],
    );
    let img = cache.load(strip);
    assert_eq!(img.wait(), Ok([4, 1]));
    assert_eq!(img.gamut(), ColorGamut::DisplayP3);
    assert_eq!(img.pixels().gamut(), ColorGamut::DisplayP3);

    // 2x1 Display P3 strip for bilinear midpoint test (red | green).
    let pair = encode_display_p3_png(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]);
    let pair_img = cache.load(pair);
    assert_eq!(pair_img.wait(), Ok([2, 1]));

    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let p3_green = Color::p3(0.0, 1.0, 0.0);

    // Layout (96x16):
    // [0..64]:  4x1 P3 strip scaled 16x nearest (16px per pixel)
    // [64..72]: Color::p3(1,0,0) swatch
    // [72..80]: Color::p3(0,1,0) swatch
    // [80..96]: 2x1 red|green P3 pair scaled to 16px bilinear (x=87..88 straddles midpoint)
    let (w, h) = (96u32, 16u32);
    let mut rt = Runtime::new(
        (img, pair_img),
        |(strip, pair), _| {
            row()
                .size(96.0, 16.0)
                .fill(Color::BLACK)
                .child(el().size(64.0, 16.0).pixels(strip.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 16.0).fill(Color::p3(1.0, 0.0, 0.0)))
                .child(el().size(8.0, 16.0).fill(Color::p3(0.0, 1.0, 0.0)))
                .child(el().size(16.0, 16.0).pixels(pair.pixels()).image_filter(ImageFilter::Linear))
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    // Verify paint emitted IMAGE_FLAG_PREMULTIPLIED | IMAGE_FLAG_DISPLAY_P3 on both image instances.
    let imgs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_IMAGE).collect();
    assert_eq!(imgs.len(), 2);
    assert_eq!(
        imgs[0].params[2] as u32,
        sc::IMAGE_FLAG_PREMULTIPLIED | sc::IMAGE_FLAG_NEAREST | sc::IMAGE_FLAG_DISPLAY_P3,
    );
    assert_eq!(
        imgs[1].params[2] as u32,
        sc::IMAGE_FLAG_PREMULTIPLIED | sc::IMAGE_FLAG_DISPLAY_P3 | sc::IMAGE_FLAG_OPAQUE,
    );

    let format = rune_gpu::TextureFormat::Rgba16Float;
    let mut renderer = Renderer::new(&gpu.device, format);
    assert!(!renderer.srgb_blend(), "Rgba16Float defaults to linear blending");
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let bytes = target.read(&gpu.device);
    let sample = |x: u32, y: u32| -> [f32; 4] {
        let at = ((y * w + x) * 8) as usize;
        [
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 2], bytes[at + 3]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 6], bytes[at + 7]])),
        ]
    };

    // Pure Display P3 red image pixel matches adjacent Color::p3(1, 0, 0) swatch unclamped.
    let img_red = sample(8, 8);
    let swatch_red = sample(68, 8);
    assert!(img_red[0] > 1.2, "P3 red image r must exceed 1.2: {img_red:?}");
    assert!(img_red[1] < -0.04, "P3 red image g must be negative: {img_red:?}");
    assert!(img_red[2] < -0.015, "P3 red image b must be negative: {img_red:?}");
    for c in 0..4 {
        assert!(
            (img_red[c] - swatch_red[c]).abs() < 0.005,
            "P3 red image must match Color::p3(1,0,0) swatch on ch {c}: {img_red:?} vs {swatch_red:?}",
        );
    }

    // Pure Display P3 green image pixel matches adjacent Color::p3(0, 1, 0) swatch unclamped.
    let img_green = sample(24, 8);
    let swatch_green = sample(76, 8);
    assert!(img_green[0] < -0.22 && img_green[1] > 1.04 && img_green[2] < -0.07, "P3 green: {img_green:?}");
    for c in 0..4 {
        assert!(
            (img_green[c] - swatch_green[c]).abs() < 0.005,
            "P3 green image must match Color::p3(0,1,0) swatch on ch {c}: {img_green:?} vs {swatch_green:?}",
        );
    }

    // 50%-alpha Display P3 red over opaque black preserves scaled unclamped extended linear channels.
    let half_red = sample(40, 8);
    let a = 128.0 / 255.0;
    assert!((half_red[0] - p3_red.r * a).abs() < 0.02, "half P3 red r: {half_red:?}");
    assert!((half_red[1] - p3_red.g * a).abs() < 0.01, "half P3 red g: {half_red:?}");
    assert!((half_red[2] - p3_red.b * a).abs() < 0.01, "half P3 red b: {half_red:?}");

    // Warm P3 orange (200, 120, 60) matches Color::p3(200/255, 120/255, 60/255).
    let warm = sample(56, 8);
    let want_warm = Color::p3(200.0 / 255.0, 120.0 / 255.0, 60.0 / 255.0);
    assert!(
        (warm[0] - want_warm.r).abs() < 0.005
            && (warm[1] - want_warm.g).abs() < 0.005
            && (warm[2] - want_warm.b).abs() < 0.005,
        "warm: {warm:?} vs {want_warm:?}",
    );

    // Bilinear interpolation between P3 red and P3 green commutes with linear 3x3 P3->sRGB matrix.
    // At x = 87 (centre 87.5 -> uv_pos = 7.5/8 = 0.9375, local = 0.4375 -> f = 0.4375):
    let mid = sample(87, 8);
    let f = 7.5f32 / 8.0 - 0.5;
    let want_r = p3_red.r * (1.0 - f) + p3_green.r * f;
    let want_g = p3_red.g * (1.0 - f) + p3_green.g * f;
    let want_b = p3_red.b * (1.0 - f) + p3_green.b * f;
    assert!(
        (mid[0] - want_r).abs() < 0.01 && (mid[1] - want_g).abs() < 0.01 && (mid[2] - want_b).abs() < 0.01,
        "bilinear P3 blend: {mid:?} vs [{want_r}, {want_g}, {want_b}]",
    );
}

#[test]
fn display_p3_image_srgb_blend_converts_in_linear_light_and_matches_cpu_boot() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    // 5x1 Display P3 test strip covering:
    // 0: pure P3 red (out-of-gamut -> clamps cleanly to [255, 0, 0])
    // 1: warm P3 orange (200, 120, 60 -> exact CSS Color 4 sRGB [213, 115, 42]; post-encode matrix bug would yield [218, 116, 46]!)
    // 2: P3 green (0, 200, 0 -> exact sRGB [0, 204, 0]; post-encode matrix bug would yield [0, 208, 0]!)
    // 3: P3 cyan (30, 200, 220 -> negative linear R clamps cleanly to [0, 204, 223])
    // 4: translucent P3 orange (200, 120, 60, 128)
    let strip = encode_display_p3_png(
        5,
        1,
        &[
            255, 0, 0, 255,
            200, 120, 60, 255,
            0, 200, 0, 255,
            30, 200, 220, 255,
            200, 120, 60, 128,
        ],
    );
    let img = cache.load(strip);
    assert_eq!(img.wait(), Ok([5, 1]));

    let pair = encode_display_p3_png(2, 1, &[200, 120, 60, 255, 0, 200, 0, 255]);
    let pair_img = cache.load(pair);
    assert_eq!(pair_img.wait(), Ok([2, 1]));

    // Layout (128x16):
    // [0..80]:   5x1 P3 strip nearest (16px each)
    // [80..96]:  2x1 P3 pair bilinear
    // [96..112]: 2x1 P3 pair wrapped (Repeat) bilinear
    // [112..128]: 5x1 P3 strip alpha-tinted white (verifies tint ignores P3 RGB)
    let (w, h) = (128u32, 16u32);
    let clear = Color::BLACK.premul_srgb(1.0);
    let mut rt = Runtime::new(
        (img, pair_img),
        |(strip, pair), _| {
            row()
                .size(128.0, 16.0)
                .fill(Color::BLACK)
                .child(el().size(80.0, 16.0).pixels(strip.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(16.0, 16.0).pixels(pair.pixels()).image_filter(ImageFilter::Linear))
                .child(el().size(16.0, 16.0).pixels_wrap(pair.pixels(), [0.0, 0.0, 8.0, 16.0], PixelsWrap::Repeat))
                .child(el().size(16.0, 16.0).pixels(strip.pixels()).pixels_tint(Color::WHITE).image_filter(ImageFilter::Nearest))
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    // 1. Render on GPU (`Bgra8Unorm`, `srgb_blend = true`, matching `cpu_boot::Target`'s BGRA bytes).
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let gpu_bgra = target.read(&gpu.device);

    // 2. Render on CPU (`cpu_boot::paint`, `srgb_blend = true`).
    let mut cpu_bgra = vec![0u8; (w * h * 4) as usize];
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), clear).srgb_blend(true);
    assert_eq!(scene.needs_gpu(), None, "Display P3 images must stay CPU-boot paintable");
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, w, h), 1).unwrap();

    let rgba_at = |bgra: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]
    };

    // Check exact sRGB values on GPU (catches matrix-after-srgb_encode bug!).
    let checks: &[(u32, [u8; 4], &str)] = &[
        (8, [255, 0, 0, 255], "pure P3 red clamps cleanly to sRGB red"),
        (24, [213, 115, 42, 255], "P3 warm orange converts in linear light before srgb_encode"),
        (40, [0, 204, 0, 255], "P3 green (0,200,0) converts in linear light before srgb_encode"),
        (56, [0, 204, 223, 255], "P3 cyan negative linear R clamps cleanly to 0 before srgb_encode"),
    ];
    for &(x, want, label) in checks {
        let got = rgba_at(&gpu_bgra, x, 8);
        let diff = (0..4).map(|c| got[c].abs_diff(want[c])).max().unwrap();
        assert!(diff <= 1, "{label}: GPU got {got:?}, want {want:?}");
    }

    // Translucent P3 orange over black (alpha 128/255 in srgb_blend: ~half of [213, 115, 42]).
    let trans_gpu = rgba_at(&gpu_bgra, 72, 8);
    assert!(
        trans_gpu[0].abs_diff(107) <= 3 && trans_gpu[1].abs_diff(58) <= 3 && trans_gpu[2].abs_diff(21) <= 3 && trans_gpu[3] == 255,
        "translucent P3 orange over black: {trans_gpu:?}",
    );

    // Tinted P3 strip paints pure white (first 4/5 opaque pixels) regardless of Display P3 RGB.
    assert_eq!(rgba_at(&gpu_bgra, 114, 8), [255, 255, 255, 255]);

    // Full-frame GPU vs CPU parity (nearest, bilinear, wrapped, translucent, tinted).
    let mut max_diff = 0u8;
    let mut worst = (0u32, 0u32, [0u8; 4], [0u8; 4]);
    for y in 0..h {
        for x in 0..w {
            let g = rgba_at(&gpu_bgra, x, y);
            let c = rgba_at(&cpu_bgra, x, y);
            let d = (0..4).map(|k| g[k].abs_diff(c[k])).max().unwrap();
            if d > max_diff {
                max_diff = d;
                worst = (x, y, g, c);
            }
        }
    }
    assert!(
        max_diff <= 1,
        "GPU vs cpu_boot mismatch on Display P3 srgb_blend: max_diff={max_diff} at ({},{}) gpu={:?} cpu={:?}",
        worst.0, worst.1, worst.2, worst.3,
    );
}

#[test]
fn display_p3_image_on_linear_8bit_srgb_target_clamps_cleanly() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    let strip = encode_display_p3_png(
        2,
        1,
        &[255, 0, 0, 255, 200, 120, 60, 255],
    );
    let img = cache.load(strip);
    assert_eq!(img.wait(), Ok([2, 1]));

    let (w, h) = (32u32, 16u32);
    let mut rt = Runtime::new(
        img,
        |img, _| el().size(32.0, 16.0).pixels(img.pixels()).image_filter(ImageFilter::Nearest),
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    assert!(!renderer.srgb_blend());
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT_LINEAR);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let px = target.read(&gpu.device);
    let at = |x: u32| -> [u8; 4] {
        let i = ((8 * w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };

    assert_eq!(at(8), [255, 0, 0, 255], "P3 red clamps cleanly to sRGB red on 8-bit linear-blend surface");
    let warm = at(24);
    assert!(
        warm[0].abs_diff(213) <= 1 && warm[1].abs_diff(115) <= 1 && warm[2].abs_diff(42) <= 1 && warm[3] == 255,
        "P3 warm orange on 8-bit linear-blend surface: {warm:?}",
    );
}

#[test]
fn display_p3_pixels_set_shared_and_set_gamut_render_matching_color_p3_and_png() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));

    // Straight-alpha 4x1 Display P3 strip via Pixels::set_shared_gamut.
    let shared_px = Pixels::new();
    let shared_bytes: Arc<[u8]> = Arc::from([
        255u8, 0, 0, 255,
        0, 255, 0, 255,
        255, 0, 0, 128,
        200, 120, 60, 255,
    ]);
    shared_px.set_shared_gamut(4, 1, shared_bytes, ColorGamut::DisplayP3);
    assert_eq!(shared_px.gamut(), ColorGamut::DisplayP3);

    // Owned 1x1 Display P3 red via Pixels::set_gamut.
    let owned_p3 = Pixels::new();
    owned_p3.set_gamut(1, 1, vec![255, 0, 0, 255], ColorGamut::DisplayP3);
    assert_eq!(owned_p3.gamut(), ColorGamut::DisplayP3);

    // Default 1x1 sRGB red via Pixels::set (baseline: must stay unclamped at (1, 0, 0)).
    let srgb_px = Pixels::new();
    srgb_px.set(1, 1, vec![255, 0, 0, 255]);
    assert_eq!(srgb_px.gamut(), ColorGamut::Srgb);

    // Reference decoded Display P3 PNG red via ImageCache::load.
    let png_img = cache.load(encode_display_p3_png(1, 1, &[255, 0, 0, 255]));
    assert_eq!(png_img.wait(), Ok([1, 1]));

    // Layout (96x16):
    // [0..64]:  shared_px 4x1 P3 strip nearest (16px per pixel)
    // [64..72]: owned_p3 1x1 P3 red nearest
    // [72..80]: png_img 1x1 P3 red nearest
    // [80..88]: Color::p3(1, 0, 0) swatch
    // [88..96]: srgb_px 1x1 sRGB red nearest
    let (w, h) = (96u32, 16u32);
    let mut rt = Runtime::new(
        (shared_px.clone(), owned_p3, png_img, srgb_px),
        |(shared, owned, png, srgb), _| {
            row()
                .size(96.0, 16.0)
                .fill(Color::BLACK)
                .child(el().size(64.0, 16.0).pixels(shared).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 16.0).pixels(owned).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 16.0).pixels(png.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 16.0).fill(Color::p3(1.0, 0.0, 0.0)))
                .child(el().size(8.0, 16.0).pixels(srgb).image_filter(ImageFilter::Nearest))
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let imgs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == KIND_IMAGE).collect();
    assert_eq!(imgs.len(), 4);
    assert_eq!(imgs[0].params[2] as u32, sc::IMAGE_FLAG_NEAREST | sc::IMAGE_FLAG_DISPLAY_P3);
    assert_eq!(imgs[1].params[2] as u32, sc::IMAGE_FLAG_NEAREST | sc::IMAGE_FLAG_DISPLAY_P3);
    assert_eq!(
        imgs[2].params[2] as u32,
        sc::IMAGE_FLAG_PREMULTIPLIED | sc::IMAGE_FLAG_NEAREST | sc::IMAGE_FLAG_DISPLAY_P3 | sc::IMAGE_FLAG_OPAQUE,
    );
    assert_eq!(imgs[3].params[2] as u32, sc::IMAGE_FLAG_NEAREST);

    let format = rune_gpu::TextureFormat::Rgba16Float;
    let mut renderer = Renderer::new(&gpu.device, format);
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let bytes = target.read(&gpu.device);
    let sample = |x: u32, y: u32| -> [f32; 4] {
        let at = ((y * w + x) * 8) as usize;
        [
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 2], bytes[at + 3]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 6], bytes[at + 7]])),
        ]
    };

    let shared_red = sample(8, 8);
    let owned_red = sample(68, 8);
    let png_red = sample(76, 8);
    let swatch_red = sample(84, 8);
    let srgb_red = sample(92, 8);

    assert!(shared_red[0] > 1.2, "shared P3 red r must exceed 1.2: {shared_red:?}");
    assert!(shared_red[1] < -0.04, "shared P3 red g must be negative: {shared_red:?}");
    assert!(shared_red[2] < -0.015, "shared P3 red b must be negative: {shared_red:?}");
    for c in 0..4 {
        assert!((shared_red[c] - swatch_red[c]).abs() < 0.005, "shared vs swatch ch {c}: {shared_red:?} vs {swatch_red:?}");
        assert!((shared_red[c] - png_red[c]).abs() < 0.005, "shared vs png ch {c}: {shared_red:?} vs {png_red:?}");
        assert!((owned_red[c] - swatch_red[c]).abs() < 0.005, "owned vs swatch ch {c}: {owned_red:?} vs {swatch_red:?}");
    }
    assert!(
        (srgb_red[0] - 1.0).abs() < 0.005 && srgb_red[1].abs() < 0.005 && srgb_red[2].abs() < 0.005,
        "default Pixels::set red must remain sRGB (1,0,0): {srgb_red:?}",
    );

    let shared_green = sample(24, 8);
    assert!(shared_green[0] < -0.22 && shared_green[1] > 1.04 && shared_green[2] < -0.07, "P3 green: {shared_green:?}");

    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let half_red = sample(40, 8);
    let a = 128.0 / 255.0;
    assert!((half_red[0] - p3_red.r * a).abs() < 0.02, "half P3 red r: {half_red:?}");
    assert!((half_red[1] - p3_red.g * a).abs() < 0.01, "half P3 red g: {half_red:?}");
    assert!((half_red[2] - p3_red.b * a).abs() < 0.01, "half P3 red b: {half_red:?}");

    let warm = sample(56, 8);
    let want_warm = Color::p3(200.0 / 255.0, 120.0 / 255.0, 60.0 / 255.0);
    assert!(
        (warm[0] - want_warm.r).abs() < 0.005
            && (warm[1] - want_warm.g).abs() < 0.005
            && (warm[2] - want_warm.b).abs() < 0.005,
        "warm: {warm:?} vs {want_warm:?}",
    );

    // Also verify srgb_blend GPU vs cpu_boot parity on straight-alpha Display P3 Pixels.
    let (sw, sh) = (64u32, 16u32);
    let clear = Color::BLACK.premul_srgb(1.0);
    let mut rt_srgb = Runtime::new(
        shared_px,
        |shared, _| {
            el().size(64.0, 16.0).fill(Color::BLACK)
                .child(el().size(64.0, 16.0).pixels(shared).image_filter(ImageFilter::Nearest))
        },
        (sw as f32, sh as f32),
        Env::new(true, 1.0),
    );
    rt_srgb.set_srgb_blend(true);
    rt_srgb.frame(0.0);

    let bgra_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer_srgb = Renderer::new(&gpu.device, bgra_fmt);
    renderer_srgb.set_srgb_blend(true);
    let target_srgb = Offscreen::with_format(&gpu.device, sw, sh, bgra_fmt);
    renderer_srgb.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_srgb, &mut rt_srgb);
    let gpu_bgra = target_srgb.read(&gpu.device);

    let mut cpu_bgra = vec![0u8; (sw * sh * 4) as usize];
    let scene = cpu_boot::Scene::new(&rt_srgb.instances, &rt_srgb.text.atlas, &rt_srgb.images, (sw, sh), clear)
        .srgb_blend(true);
    assert_eq!(scene.needs_gpu(), None);
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, sw, sh), 1).unwrap();

    let rgba_at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * sw + x) * 4) as usize;
        [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
    };
    let warm_srgb = rgba_at(&gpu_bgra, 56, 8);
    assert!(
        warm_srgb[0].abs_diff(213) <= 1 && warm_srgb[1].abs_diff(115) <= 1 && warm_srgb[2].abs_diff(42) <= 1,
        "straight-alpha P3 warm orange on srgb_blend: {warm_srgb:?}",
    );
    for y in 0..sh {
        for x in 0..sw {
            let g = rgba_at(&gpu_bgra, x, y);
            let c = rgba_at(&cpu_bgra, x, y);
            let d = (0..4).map(|k| g[k].abs_diff(c[k])).max().unwrap();
            assert!(d <= 1, "GPU vs cpu_boot mismatch at ({x},{y}): gpu={g:?} cpu={c:?}");
        }
    }
}