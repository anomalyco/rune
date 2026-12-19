//! Unit and pixel-equivalence tests for the plain `Rgba8Unorm` image-atlas view
//! fast path (`images_plain` @ binding 6) across sRGB-blend, linear-blend, Display P3, straight vs
//! premultiplied alpha, tinting, filtering, wrap modes, `image_fast.wgsl`, isolated layers, and
//! `cpu_boot`.

use std::sync::Arc;

use bytemuck::Zeroable;

use super::draw::{LARGE_IMAGE_MIN_AREA, RunPipeline, SpanRunPolicy, emit_span_draws};
use super::{
    Blend, Gpu, Instance, KIND_IMAGE, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT,
    OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, RunKind, blend_state, cpu_boot, dxbc,
    instance::shader_consts as sc, metallib, variant,
};
use crate::pixels::{ImageAtlas, Pixels};
use crate::text::Atlas;
use crate::{ColorGamut, ImageCache};

fn photo_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32);
            let r = (128.0 + 95.0 * (fx * 0.27 + fy * 0.11).sin()).clamp(0.0, 255.0) as u8;
            let g = (120.0 + 85.0 * (fy * 0.23 - fx * 0.13).cos()).clamp(0.0, 255.0) as u8;
            let b = (115.0 + 80.0 * ((fx + fy) * 0.19).sin()).clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    out
}

fn soft_disc_rgba(side: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((side * side * 4) as usize);
    let mid = side as f32 * 0.5 - 0.5;
    let r_in = side as f32 * 0.28;
    let r_out = side as f32 * 0.45;
    for y in 0..side {
        for x in 0..side {
            let dx = x as f32 - mid;
            let dy = y as f32 - mid;
            let d = (dx * dx + dy * dy).sqrt();
            let a = ((r_out - d) / (r_out - r_in)).clamp(0.0, 1.0);
            let r = 230u8;
            let g = (70 + x * 4).min(255) as u8;
            let b = (40 + y * 5).min(255) as u8;
            out.extend_from_slice(&[r, g, b, (a * 255.0).round() as u8]);
        }
    }
    out
}

fn exact_srgb_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, x: u32, y: u32) -> [f64; 3] {
    let u = (x as f64 + 0.5) * sw as f64 / dw as f64 - 0.5;
    let v = (y as f64 + 0.5) * sh as f64 / dh as f64 - 0.5;
    let (bu, bv) = (u.floor(), v.floor());
    let (fu, fv) = (u - bu, v - bv);
    let cl = |a: f64, m: u32| (a as i64).clamp(0, m as i64 - 1) as u32;
    let (x0, x1) = (cl(bu, sw), cl(bu + 1.0, sw));
    let (y0, y1) = (cl(bv, sh), cl(bv + 1.0, sh));
    let at = |xx: u32, yy: u32, c: usize| src[((yy * sw + xx) * 4) as usize + c] as f64;
    std::array::from_fn(|c| {
        let top = at(x0, y0, c) * (1.0 - fu) + at(x1, y0, c) * fu;
        let bot = at(x0, y1, c) * (1.0 - fu) + at(x1, y1, c) * fu;
        top * (1.0 - fv) + bot * fv
    })
}

fn image_inst(rect: [f32; 4], placed: crate::pixels::Placed, flags: u32, wrap: u32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [placed.page as f32, KIND_IMAGE, flags as f32, wrap as f32],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn region_max_diff(a: &[u8], b: &[u8], stride_w: u32, r: [u32; 4]) -> u8 {
    let mut worst = 0u8;
    for y in r[1]..r[1] + r[3] {
        for x in r[0]..r[0] + r[2] {
            let at = ((y * stride_w + x) * 4) as usize;
            for c in 0..4 {
                worst = worst.max(a[at + c].abs_diff(b[at + c]));
            }
        }
    }
    worst
}

fn install_image_fast_pipeline(
    device: &rune_gpu::Device,
    renderer: &mut Renderer,
    format: rune_gpu::TextureFormat,
) {
    crate::gpu::register_wgsl_compiler();
    let shader = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some("test plain_view image_fast"),
        source: rune_gpu::ShaderSource::Wgsl(variant::image_fast_wgsl().into()),
    }));
    let pipe = Renderer::pipeline_with(
        device,
        &renderer.layout,
        &shader,
        format,
        renderer.vertex_entry,
        "test plain_view image_fast",
        blend_state(Blend::SourceOver),
    );
    let mut pinned = vec![None; variant::PINNED_SLOTS];
    pinned[variant::PINNED_SLOT_IMAGE_FAST] = Some(pipe);
    renderer.pinned = Some(pinned);
}

#[test]
fn bind_group_layout_includes_plain_image_binding_6() {
    let classic = metallib::uber_bind_entries();
    assert_eq!(classic.len(), 7);
    let plain_classic = classic
        .iter()
        .find(|e| e.binding == 6)
        .expect("classic uber bind layout must expose binding 6 (images_plain)");
    assert_eq!(plain_classic.visibility, rune_gpu::ShaderStages::FRAGMENT);
    assert_eq!(
        plain_classic.ty,
        rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        }
    );

    let spatial_classic = classic
        .iter()
        .find(|e| e.binding == 7)
        .expect("classic uber bind layout must expose binding 7 (spatial)");
    assert_eq!(spatial_classic.visibility, rune_gpu::ShaderStages::VERTEX_FRAGMENT);
    assert_eq!(
        spatial_classic.ty,
        rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(rune_paint::SPATIAL_TABLE_BYTES as u64),
        }
    );

    let windfoil = variant::windfoil_bind_entries();
    assert_eq!(windfoil.len(), 8);
    assert!(windfoil.iter().any(|e| e.binding == 5));
    assert!(windfoil.iter().any(|e| e.binding == 6 && e.ty == plain_classic.ty));
    assert!(windfoil.iter().any(|e| e.binding == 7 && e.ty == spatial_classic.ty));
}

#[test]
fn cpu_boot_srgb_image_texels_match_exact_bytes_and_gamut() {
    // 1. All 256 sRGB levels round-trip with 0-LSB error for both straight-alpha opaque and
    //    premultiplied opaque pixels (no decode+encode table drift).
    let mut ramp = Vec::with_capacity(256 * 4);
    for v in 0..=255u8 {
        ramp.extend_from_slice(&[v, 255 - v, v.wrapping_mul(3), 255]);
    }
    let straight_px = Pixels::from_rgba(256, 1, ramp.clone());
    let cache = ImageCache::new(Arc::new(|| {}));
    let premul_img = cache.rgba(256, 1, ramp.clone());
    premul_img.wait().expect("decodes 256x1 ramp");

    let mut images = ImageAtlas::default();
    let p_straight = images.place(&straight_px, [256.0, 1.0]).expect("place straight");
    let p_premul = images
        .place(premul_img.pixels(), [256.0, 1.0])
        .expect("place premul");

    // 2. Straight-alpha translucent edge next to transparent bright-green pixel must not bleed green.
    let edge_px = Pixels::from_rgba(2, 1, vec![200, 40, 20, 128, 0, 255, 0, 0]);
    let p_edge = images.place(&edge_px, [2.0, 1.0]).expect("place edge");

    // 3. Display P3 opaque warm orange [200, 120, 60, 255] converts to clamped sRGB ~[213, 115, 42].
    let p3_px = Pixels::new();
    p3_px.set_gamut(1, 1, vec![200, 120, 60, 255], ColorGamut::DisplayP3);
    let p_p3 = images.place(&p3_px, [1.0, 1.0]).expect("place p3");

    let (w, h) = (256u32, 4u32);
    let instances = [
        image_inst([0.0, 0.0, 256.0, 1.0], p_straight, 0, 1),
        image_inst(
            [0.0, 1.0, 256.0, 1.0],
            p_premul,
            sc::IMAGE_FLAG_PREMULTIPLIED,
            1,
        ),
        image_inst([0.0, 2.0, 31.0, 1.0], p_edge, 0, 1),
        image_inst([0.0, 3.0, 4.0, 1.0], p_p3, sc::IMAGE_FLAG_DISPLAY_P3, 1),
    ];

    let atlas = Atlas::new();
    let scene = cpu_boot::Scene::new(&instances, &atlas, &images, (w, h), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(true);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut bgra, w, h), 1)
        .expect("cpu_boot paints srgb image cases");

    for x in 0..256u32 {
        let src = &ramp[(x * 4) as usize..(x * 4 + 4) as usize];
        for row in [0u32, 1u32] {
            let at = ((row * w + x) * 4) as usize;
            let got = [bgra[at + 2], bgra[at + 1], bgra[at], bgra[at + 3]];
            assert_eq!(got, [src[0], src[1], src[2], 255], "row {row} x={x} must be 0-LSB exact");
        }
    }

    // Midpoint x=15 on row 2 blends (200,40,20,a=128) with (0,255,0,a=0): green stays <= red/3.
    let mid_at = ((2 * w + 15) * 4) as usize;
    let (mid_r, mid_g) = (bgra[mid_at + 2], bgra[mid_at + 1]);
    assert!(
        mid_r.abs_diff(50) <= 2 && mid_g.abs_diff(10) <= 2,
        "translucent straight edge must not bleed transparent green: got r={mid_r}, g={mid_g}"
    );

    // Row 3: Display P3 orange must convert to sRGB ~[213, 115, 42], not raw [200, 120, 60].
    let p3_at = (3 * w * 4) as usize;
    let p3_rgb = [bgra[p3_at + 2], bgra[p3_at + 1], bgra[p3_at]];
    assert!(
        p3_rgb[0].abs_diff(213) <= 1
            && p3_rgb[1].abs_diff(115) <= 1
            && p3_rgb[2].abs_diff(42) <= 1,
        "Display P3 texel must convert to sRGB, got {p3_rgb:?}"
    );
}

#[test]
fn plain_view_gpu_srgb_and_linear_equivalence_across_all_image_modes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let cache = ImageCache::new(Arc::new(|| {}));

    let photo_raw = photo_rgba(24, 16);
    let disc_raw = soft_disc_rgba(24);
    let p3_raw = {
        let mut v = Vec::with_capacity(8 * 8 * 4);
        for y in 0..8u8 {
            for x in 0..8u8 {
                let a = if x < 4 { 255 } else { 140 };
                v.extend_from_slice(&[240 - y * 10, 40 + x * 20, 60 + y * 15, a]);
            }
        }
        v
    };

    let straight_photo = Pixels::from_rgba(24, 16, photo_raw.clone());
    let straight_disc = Pixels::from_rgba(24, 24, disc_raw.clone());
    let premul_photo_img = cache.rgba(24, 16, photo_raw.clone());
    let premul_disc_img = cache.rgba(24, 24, disc_raw);
    premul_photo_img.wait().expect("decodes premul photo");
    premul_disc_img.wait().expect("decodes premul disc");
    let near_opaque_raw = {
        let mut v = Vec::with_capacity(24 * 16 * 4);
        for y in 0..16u32 {
            for x in 0..24u32 {
                // Adversarial near-1.0 alpha (`254/255` beside `255/255`): must NOT set
                // `IMAGE_FLAG_OPAQUE` even when hardware bilinear alpha rounds close to 1.0.
                let a = if (x + y) % 2 == 0 { 255u8 } else { 254u8 };
                v.extend_from_slice(&[210, 90 + (x * 5) as u8, 50 + (y * 9) as u8, a]);
            }
        }
        v
    };
    let premul_near_img = cache.rgba(24, 16, near_opaque_raw);
    premul_near_img.wait().expect("decodes premul near-opaque");
    let p3_pixels = Pixels::new();
    p3_pixels.set_gamut(8, 8, p3_raw, ColorGamut::DisplayP3);
    let magenta_guard = |gw: u32, gh: u32| {
        Pixels::from_rgba(gw, gh, [255, 0, 255, 255].repeat((gw * gh) as usize))
    };
    let (guard_p0, guard_p1, guard_p2, guard_p3) = (
        magenta_guard(8, 16),
        magenta_guard(8, 16),
        magenta_guard(8, 16),
        magenta_guard(8, 16),
    );
    let (guard_d0, guard_d1, guard_d2) = (
        magenta_guard(8, 24),
        magenta_guard(8, 24),
        magenta_guard(8, 24),
    );

    let mut images = ImageAtlas::default();
    let g_p0 = images.place(&guard_p0, [8.0, 16.0]).expect("guard p0");
    let p_str_photo = images.place(&straight_photo, [24.0, 16.0]).expect("str photo");
    let g_p1 = images.place(&guard_p1, [8.0, 16.0]).expect("guard p1");
    let p_pm_photo = images
        .place(premul_photo_img.pixels(), [24.0, 16.0])
        .expect("pm photo");
    let g_p2 = images.place(&guard_p2, [8.0, 16.0]).expect("guard p2");
    let p_pm_near = images
        .place(premul_near_img.pixels(), [24.0, 16.0])
        .expect("pm near");
    let g_p3 = images.place(&guard_p3, [8.0, 16.0]).expect("guard p3");
    let g_d0 = images.place(&guard_d0, [8.0, 24.0]).expect("guard d0");
    let p_str_disc = images.place(&straight_disc, [24.0, 24.0]).expect("str disc");
    let g_d1 = images.place(&guard_d1, [8.0, 24.0]).expect("guard d1");
    let p_pm_disc = images
        .place(premul_disc_img.pixels(), [24.0, 24.0])
        .expect("pm disc");
    let g_d2 = images.place(&guard_d2, [8.0, 24.0]).expect("guard d2");
    let p_p3 = images.place(&p3_pixels, [8.0, 8.0]).expect("p3");

    // Distinct guard handles must occupy physically adjacent shelf slots with zero gap.
    for (left, right, label) in [
        (g_p0, p_str_photo, "g_p0 -> str_photo"),
        (p_str_photo, g_p1, "str_photo -> g_p1"),
        (g_p1, p_pm_photo, "g_p1 -> pm_photo"),
        (p_pm_photo, g_p2, "pm_photo -> g_p2"),
        (g_p2, p_pm_near, "g_p2 -> pm_near"),
        (p_pm_near, g_p3, "pm_near -> g_p3"),
        (g_d0, p_str_disc, "g_d0 -> str_disc"),
        (p_str_disc, g_d1, "str_disc -> g_d1"),
        (g_d1, p_pm_disc, "g_d1 -> pm_disc"),
        (p_pm_disc, g_d2, "pm_disc -> g_d2"),
    ] {
        assert_eq!(left.page, right.page, "{label}: must share atlas page");
        assert_eq!(left.rect[1], right.rect[1], "{label}: must share shelf row");
        assert_eq!(
            left.rect[0] + left.rect[2],
            right.rect[0],
            "{label}: guard must be physically adjacent in atlas"
        );
    }
    assert!(p_pm_photo.opaque, "all-255 decoded photo must report opaque=true");
    assert!(!p_pm_disc.opaque, "translucent decoded disc must report opaque=false");
    assert!(!p_pm_near.opaque, "near-1.0 alpha (254/255) decoded image must report opaque=false");
    assert!(!p_str_photo.opaque, "unverified raw straight-alpha Pixels reports opaque=false");

    let (w, h) = (192u32, 128u32);
    let clear = [0.12, 0.14, 0.18, 1.0];

    let r_str_photo = [4u32, 4, 37, 25];
    let r_pm_photo = [48, 4, 37, 25];
    let r_str_nearest = [92, 4, 24, 16];
    let r_str_repeat = [124, 4, 36, 24];
    let r_str_disc = [4, 40, 38, 38];
    let r_pm_disc = [48, 40, 38, 38];
    let r_p3 = [92, 40, 28, 28];
    let r_tint = [128, 40, 28, 28];
    let r_layer = [4, 86, 40, 34];

    let mut repeat_inst = image_inst(
        [124.0, 4.0, 36.0, 24.0],
        p_str_photo,
        0,
        sc::IMAGE_WRAP_REPEAT,
    );
    repeat_inst.border = [124.0, 4.0, 18.0, 12.0];

    let mut tint_inst = image_inst([128.0, 40.0, 28.0, 28.0], p_str_disc, sc::IMAGE_FLAG_TINT, 1);
    tint_inst.fill = [0.18, 0.65, 0.85, 0.9];

    let instances = vec![
        image_inst([4.0, 4.0, 37.0, 25.0], p_str_photo, 0, 1),
        image_inst(
            [48.0, 4.0, 37.0, 25.0],
            p_pm_photo,
            sc::IMAGE_FLAG_PREMULTIPLIED | sc::IMAGE_FLAG_OPAQUE,
            1,
        ),
        image_inst(
            [92.0, 4.0, 24.0, 16.0],
            p_str_photo,
            sc::IMAGE_FLAG_NEAREST,
            1,
        ),
        repeat_inst,
        image_inst([4.0, 40.0, 38.0, 38.0], p_str_disc, 0, 1),
        image_inst(
            [48.0, 40.0, 38.0, 38.0],
            p_pm_disc,
            sc::IMAGE_FLAG_PREMULTIPLIED,
            1,
        ),
        image_inst([92.0, 40.0, 28.0, 28.0], p_p3, sc::IMAGE_FLAG_DISPLAY_P3, 1),
        tint_inst,
        // Isolated layer containing a straight-alpha image: verifies `Rgba8UnormSrgb` layer
        // targets (`view_formats: &[]`) stay validation-clean on linear-blend SDR frames.
        Instance::begin_layer(
            [4.0, 86.0, 40.0, 34.0],
            NO_CLIP,
            LayerSpec { opacity: 0.85, ..Default::default() },
        ),
        image_inst([6.0, 88.0, 36.0, 30.0], p_str_photo, 0, 1),
        Instance::end_layer(),
    ];

    let mut atlas = Atlas::new();

    // Paint the CPU reference BEFORE `upload_images` releases CPU atlas backing pages.
    let scene = cpu_boot::Scene::new(&instances[..8], &atlas, &images, (w, h), clear)
        .srgb_blend(true);
    let mut cpu_bgra = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, w, h), 1)
        .expect("cpu_boot paints srgb parity scene");

    let draw_with = |ren: &mut Renderer,
                     format: rune_gpu::TextureFormat,
                     size: (u32, u32),
                     disable_plain: bool,
                     use_image_fast: bool,
                     images: &mut ImageAtlas,
                     atlas: &mut Atlas,
                     insts: &[Instance]|
     -> Vec<u8> {
        ren.set_plain_image_view_disabled(disable_plain);
        if use_image_fast {
            install_image_fast_pipeline(device, ren, format);
        } else {
            ren.pinned = Some(Vec::new());
        }
        ren.upload_images(device, queue, images);
        ren.prepare(device, queue, atlas, insts, size);
        if use_image_fast {
            assert!(
                !ren.kinds.is_empty() && ren.kinds.iter().all(|&k| k == RunKind::FastImageLarge),
                "isolated image_fast draw must classify every instance as FastImageLarge, got {:?}",
                ren.kinds
            );
            let mut mask = [false; variant::PINNED_SLOTS];
            mask[variant::PINNED_SLOT_IMAGE_FAST] = true;
            for policy in [SpanRunPolicy::Standard, SpanRunPolicy::VulkanWide] {
                let mut draws = Vec::new();
                let split = emit_span_draws(
                    &ren.kinds,
                    0..insts.len() as u32,
                    Some(mask),
                    false,
                    false,
                    policy,
                    |r, p| draws.push((r, p)),
                );
                assert!(split, "{policy:?}: isolated fast-image draw must split to pinned pipeline");
                assert!(
                    !draws.is_empty()
                        && draws.iter().all(|(_, p)| *p == RunPipeline::PinnedImageFast),
                    "{policy:?}: isolated fast-image draw must dispatch PinnedImageFast, got {draws:?}"
                );
            }
        }
        let target = Offscreen::with_format(device, size.0, size.1, format);
        let mut enc = device.create_command_encoder(&Default::default());
        ren.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        ren.submit(queue, enc);
        target.read(device)
    };

    // 1. sRGB-blend mixed scene (`OFFSCREEN_FORMAT`): uber plain ON vs uber plain OFF.
    let mut ren_srgb = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("srgb renderer");
    ren_srgb.set_srgb_blend(true);
    ren_srgb.pinned_building.cancel_and_join();
    let srgb_on = draw_with(&mut ren_srgb, OFFSCREEN_FORMAT, (w, h), false, false, &mut images, &mut atlas, &instances);
    let srgb_off = draw_with(&mut ren_srgb, OFFSCREEN_FORMAT, (w, h), true, false, &mut images, &mut atlas, &instances);

    // Zero magenta atlas bleed anywhere in the frame.
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let (r, g, b) = (srgb_on[at], srgb_on[at + 1], srgb_on[at + 2]);
            assert!(!(r > 230 && g < 15 && b > 230), "atlas bleed at ({x},{y})");
        }
    }

    // Opaque straight-alpha and premultiplied photos both use the 1-tap hardware bilinear
    // `images_plain` path and match exact f64 bilinear mix of encoded bytes <= 1 LSB.
    for (label, region) in [
        ("straight photo", r_str_photo),
        ("premul photo (shader)", r_pm_photo),
    ] {
        for y in 0..region[3] {
            for x in 0..region[2] {
                let want = exact_srgb_bilinear(&photo_raw, 24, 16, region[2], region[3], x, y);
                let at = (((region[1] + y) * w + (region[0] + x)) * 4) as usize;
                for c in 0..3 {
                    let diff = (srgb_on[at + c] as f64 - want[c]).abs();
                    assert!(
                        diff <= 1.0 + 1e-3,
                        "{label} at ({x},{y}) ch {c}: got {}, exact {:.3}",
                        srgb_on[at + c],
                        want[c]
                    );
                }
            }
        }
    }

    // Nearest-sampled straight photo reproduces stored bytes with 0-LSB error.
    for y in 0..16u32 {
        for x in 0..24u32 {
            let src_at = ((y * 24 + x) * 4) as usize;
            let dst_at = (((r_str_nearest[1] + y) * w + (r_str_nearest[0] + x)) * 4) as usize;
            assert_eq!(
                &srgb_on[dst_at..dst_at + 3],
                &photo_raw[src_at..src_at + 3],
                "nearest straight-alpha photo must be 0-LSB exact at ({x},{y})"
            );
        }
    }

    // Display P3 and tinted masks bypass `images_plain` and stay bit-identical (0 LSB) to fallback.
    for (label, region) in [
        ("Display P3", r_p3),
        ("tinted mask", r_tint),
    ] {
        assert_eq!(
            region_max_diff(&srgb_on, &srgb_off, w, region),
            0,
            "{label} must stay 0-LSB identical when plain view is enabled"
        );
    }

    // Opaque/translucent premultiplied images, straight-alpha disc, Repeat wrap, and isolated
    // layer stay <= 1 LSB of the non-plain 4-tap fallback.
    for (label, region) in [
        ("premul photo", r_pm_photo),
        ("premul disc", r_pm_disc),
        ("straight disc", r_str_disc),
        ("repeat wrap", r_str_repeat),
        ("isolated layer", r_layer),
    ] {
        let d = region_max_diff(&srgb_on, &srgb_off, w, region);
        assert!(d <= 1, "{label} drifted by {d} LSB vs non-plain fallback");
    }

    // CPU `cpu_boot` parity on all 8 non-layer image primitives.
    for (label, region) in [
        ("straight photo", r_str_photo),
        ("premul photo", r_pm_photo),
        ("straight nearest", r_str_nearest),
        ("repeat wrap", r_str_repeat),
        ("straight disc", r_str_disc),
        ("premul disc", r_pm_disc),
        ("display p3", r_p3),
        ("tinted", r_tint),
    ] {
        let mut worst = 0u8;
        for y in region[1]..region[1] + region[3] {
            for x in region[0]..region[0] + region[2] {
                let at = ((y * w + x) * 4) as usize;
                let cpu = [cpu_bgra[at + 2], cpu_bgra[at + 1], cpu_bgra[at], cpu_bgra[at + 3]];
                for c in 0..4 {
                    worst = worst.max(cpu[c].abs_diff(srgb_on[at + c]));
                }
            }
        }
        assert!(worst <= 2, "CPU/GPU srgb parity failed for {label}: max diff {worst}");
    }

    // 2. Isolated `image_fast.wgsl` GPU parity pass: every tile exceeds `LARGE_IMAGE_MIN_AREA`
    //    (4,096 px^2) so `PINNED_SLOT_IMAGE_FAST` genuinely dispatches on every backend.
    let (fw, fh) = (256u32, 160u32);
    let r_fast_photo = [4u32, 4, 128, 64]; // 8,192 px^2
    let r_fast_disc = [140u32, 4, 72, 72]; // 5,184 px^2
    let r_fast_near = [4u32, 80, 128, 64]; // 8,192 px^2 (near-1.0 alpha, opaque=false)
    for r in [r_fast_photo, r_fast_disc, r_fast_near] {
        assert!((r[2] * r[3]) as f32 > LARGE_IMAGE_MIN_AREA);
    }
    let fast_instances = vec![
        image_inst(
            [4.0, 4.0, 128.0, 64.0],
            p_pm_photo,
            sc::IMAGE_FLAG_PREMULTIPLIED | sc::IMAGE_FLAG_OPAQUE,
            1,
        ),
        image_inst(
            [140.0, 4.0, 72.0, 72.0],
            p_pm_disc,
            sc::IMAGE_FLAG_PREMULTIPLIED,
            1,
        ),
        image_inst(
            [4.0, 80.0, 128.0, 64.0],
            p_pm_near,
            sc::IMAGE_FLAG_PREMULTIPLIED,
            1,
        ),
    ];
    let fast_uber_on = draw_with(&mut ren_srgb, OFFSCREEN_FORMAT, (fw, fh), false, false, &mut images, &mut atlas, &fast_instances);
    let fast_uber_off = draw_with(&mut ren_srgb, OFFSCREEN_FORMAT, (fw, fh), true, false, &mut images, &mut atlas, &fast_instances);
    let fast_pipe_on = draw_with(&mut ren_srgb, OFFSCREEN_FORMAT, (fw, fh), false, true, &mut images, &mut atlas, &fast_instances);

    for y in 0..fh {
        for x in 0..fw {
            let at = ((y * fw + x) * 4) as usize;
            let (r, g, b) = (fast_pipe_on[at], fast_pipe_on[at + 1], fast_pipe_on[at + 2]);
            assert!(!(r > 230 && g < 15 && b > 230), "image_fast atlas bleed at ({x},{y})");
        }
    }
    assert_eq!(
        fast_uber_on, fast_pipe_on,
        "image_fast.wgsl must match shader.wgsl bit-for-bit (0 LSB) across opaque, disc, and near-1.0 alpha tiles"
    );
    for y in 0..r_fast_photo[3] {
        for x in 0..r_fast_photo[2] {
            let want = exact_srgb_bilinear(&photo_raw, 24, 16, r_fast_photo[2], r_fast_photo[3], x, y);
            let at = (((r_fast_photo[1] + y) * fw + (r_fast_photo[0] + x)) * 4) as usize;
            for c in 0..3 {
                let diff = (fast_pipe_on[at + c] as f64 - want[c]).abs();
                assert!(
                    diff <= 1.0 + 1e-3,
                    "image_fast opaque photo at ({x},{y}) ch {c}: got {}, exact {:.3}",
                    fast_pipe_on[at + c],
                    want[c]
                );
            }
        }
    }
    for (label, region) in [
        ("fast opaque photo", r_fast_photo),
        ("fast translucent disc", r_fast_disc),
        ("fast near-1.0 alpha", r_fast_near),
    ] {
        let d = region_max_diff(&fast_uber_on, &fast_uber_off, fw, region);
        assert!(d <= 1, "{label} drifted by {d} LSB vs non-plain fallback");
    }

    // 3. Linear-blend frame (`OFFSCREEN_FORMAT_LINEAR`, including the isolated `Rgba8UnormSrgb`
    //    layer target): plain view ON vs OFF and `image_fast.wgsl` vs `shader.wgsl` stay 0 LSB.
    let mut ren_lin =
        Renderer::try_create(device, OFFSCREEN_FORMAT_LINEAR, false).expect("linear renderer");
    ren_lin.set_srgb_blend(false);
    ren_lin.pinned_building.cancel_and_join();
    let lin_on = draw_with(&mut ren_lin, OFFSCREEN_FORMAT_LINEAR, (w, h), false, false, &mut images, &mut atlas, &instances);
    let lin_off = draw_with(&mut ren_lin, OFFSCREEN_FORMAT_LINEAR, (w, h), true, false, &mut images, &mut atlas, &instances);
    assert_eq!(lin_on, lin_off, "linear-blend frame must be bit-identical regardless of plain view");
    let fast_lin_uber = draw_with(&mut ren_lin, OFFSCREEN_FORMAT_LINEAR, (fw, fh), false, false, &mut images, &mut atlas, &fast_instances);
    let fast_lin_pipe = draw_with(&mut ren_lin, OFFSCREEN_FORMAT_LINEAR, (fw, fh), false, true, &mut images, &mut atlas, &fast_instances);
    assert_eq!(
        fast_lin_uber, fast_lin_pipe,
        "linear-blend image_fast.wgsl must match shader.wgsl bit-for-bit (0 LSB)"
    );
}