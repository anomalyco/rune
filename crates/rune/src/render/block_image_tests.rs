//! End-to-end GPU (`Rgba8UnormSrgb`, `Rgba16Float` wide-color) and CPU (`CpuPainter`) tests
//! for KTX2 and `ImageCache::blocks` ASTC LDR / BC7 block-compressed images (#6106).

use std::sync::Arc;

use crate::render::{Gpu, Offscreen, Renderer, cpu_boot};
use crate::{
    BlockFormat, Blocks, Color, ColorGamut, Env, ImageCache, ImageFilter, ImageLimits, Pixels,
    Runtime, el, row,
};

fn astc_void_extent(rgba: [u8; 4], srgb: bool) -> [u8; 16] {
    let mut blk = [0u8; 16];
    let lo: u64 = 0xFFFF_FFFF_FFFF_FDFC;
    blk[0..8].copy_from_slice(&lo.to_le_bytes());
    let expand = |c: u8| -> u16 { (u16::from(c) << 8) | u16::from(c) };
    let r = if srgb { (u16::from(rgba[0]) << 8) | 0x80 } else { expand(rgba[0]) };
    let g = if srgb { (u16::from(rgba[1]) << 8) | 0x80 } else { expand(rgba[1]) };
    let b = if srgb { (u16::from(rgba[2]) << 8) | 0x80 } else { expand(rgba[2]) };
    let a = expand(rgba[3]);
    blk[8..10].copy_from_slice(&r.to_le_bytes());
    blk[10..12].copy_from_slice(&g.to_le_bytes());
    blk[12..14].copy_from_slice(&b.to_le_bytes());
    blk[14..16].copy_from_slice(&a.to_le_bytes());
    blk
}

fn set_bits_128(lo: &mut u64, hi: &mut u64, start: u32, len: u32, val: u32) {
    if len == 0 {
        return;
    }
    let v = u64::from(val) & ((1u64 << len) - 1);
    if start + len <= 64 {
        *lo |= v << start;
    } else if start >= 64 {
        *hi |= v << (start - 64);
    } else {
        *lo |= v << start;
        *hi |= v >> (64 - start);
    }
}

fn bc7_mode6_pack(e0: [u8; 4], p0: u8, e1: [u8; 4], p1: u8, idxs: [u8; 16]) -> [u8; 16] {
    let (mut lo, mut hi, mut pos) = (0u64, 0u64, 0u32);
    let mut push = |val: u32, bits: u32| {
        set_bits_128(&mut lo, &mut hi, pos, bits, val);
        pos += bits;
    };
    push(0b100_0000, 7);
    for ch in 0..4 {
        push(u32::from(e0[ch] >> 1), 7);
        push(u32::from(e1[ch] >> 1), 7);
    }
    push(u32::from(p0 & 1), 1);
    push(u32::from(p1 & 1), 1);
    push(u32::from(idxs[0] & 7), 3);
    for &idx in &idxs[1..] {
        push(u32::from(idx & 15), 4);
    }
    debug_assert_eq!(pos, 128);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    out
}

fn bc7_solid_mode6(rgba: [u8; 4]) -> [u8; 16] {
    bc7_mode6_pack(rgba, rgba[3] & 1, rgba, rgba[3] & 1, [0; 16])
}

fn build_uncompressed_ktx2(
    vk_format: u32,
    width: u32,
    height: u32,
    levels: &[Vec<u8>],
    primaries: u8,
    transfer: u8,
    premultiplied: bool,
) -> Vec<u8> {
    let mut dfd = Vec::new();
    dfd.extend_from_slice(&28u32.to_le_bytes());
    dfd.extend_from_slice(&0u32.to_le_bytes());
    dfd.extend_from_slice(&((24u32 << 16) | 2u32).to_le_bytes());
    let w2 = (u32::from(primaries) << 8)
        | (u32::from(transfer) << 16)
        | (u32::from(premultiplied) << 24);
    dfd.extend_from_slice(&w2.to_le_bytes());
    dfd.extend_from_slice(&[0u8; 12]);

    let level_count = levels.len();
    let dfd_offset = 80 + level_count * 24;
    let data_base = (dfd_offset + dfd.len()).next_multiple_of(16);
    let mut index = vec![(0u64, 0u64, 0u64); level_count];
    let mut data = Vec::new();
    for lv in (0..level_count).rev() {
        while !(data_base + data.len()).is_multiple_of(16) {
            data.push(0);
        }
        let off = (data_base + data.len()) as u64;
        data.extend_from_slice(&levels[lv]);
        let len = levels[lv].len() as u64;
        index[lv] = (off, len, len);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"\xABKTX 20\xBB\r\n\x1A\n");
    out.extend_from_slice(&vk_format.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(level_count as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(dfd_offset as u32).to_le_bytes());
    out.extend_from_slice(&(dfd.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    for (off, len, uncomp) in index {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&uncomp.to_le_bytes());
    }
    out.extend_from_slice(&dfd);
    while out.len() < data_base {
        out.push(0);
    }
    out.extend_from_slice(&data);
    out
}

fn fill_blocks(w: u32, h: u32, blk: [u8; 16]) -> Vec<u8> {
    let n = w.div_ceil(4) as usize * h.div_ceil(4) as usize;
    let mut out = Vec::with_capacity(n * 16);
    for _ in 0..n {
        out.extend_from_slice(&blk);
    }
    out
}

#[test]
fn astc_gpu_upload_no_expansion_gpu_only_and_software_fallback_parity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    // 512x288 ASTC 4x4 sRGB 10-level mip chain (distinct solid colour per mip level: 196,752 B).
    let mip_colors: [[u8; 4]; 10] = [
        [220, 40, 60, 255],
        [40, 200, 80, 255],
        [30, 110, 230, 255],
        [240, 190, 20, 255],
        [180, 50, 210, 255],
        [60, 210, 200, 255],
        [120, 120, 120, 255],
        [200, 100, 50, 255],
        [50, 100, 200, 255],
        [255, 255, 255, 255],
    ];
    let mut levels = Vec::with_capacity(10);
    let mut w = 512u32;
    let mut h = 288u32;
    for color in mip_colors {
        levels.push(fill_blocks(w, h, astc_void_extent(color, true)));
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    let ktx = build_uncompressed_ktx2(158, 512, 288, &levels, 1, 2, false);
    let img = cache.load_with_limits(ktx.clone(), ImageLimits::new().with_gpu_only(true));
    assert_eq!(img.wait(), Ok([512, 288]));
    assert_eq!(img.decoded_bytes(), 196_752);

    let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let mut renderer = Renderer::new(&gpu.device, format);
    let has_astc = gpu.device.features().contains(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC);

    let mut rt = Runtime::new(
        img.clone(),
        |img, _| el().size(512.0, 288.0).pixels(img.pixels()).image_filter(ImageFilter::Nearest),
        (512.0, 288.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    let target = Offscreen::with_format(&gpu.device, 512, 288, format);
    for _ in 0..3 {
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    }
    assert_eq!(img.decoded_bytes(), 0, "with_gpu_only(true) drops block bytes after frame 1");
    if has_astc {
        assert_eq!(renderer.image_texture_bytes(), 196_752);
    } else {
        assert_eq!(renderer.image_texture_bytes(), 512 * 288 * 4);
    }
    let native_px = target.read(&gpu.device);
    assert!((i32::from(native_px[0]) - 220).abs() <= 1);
    assert!((i32::from(native_px[1]) - 40).abs() <= 1);
    assert!((i32::from(native_px[2]) - 60).abs() <= 1);

    // Draw at 128x72 (Linear) -> picks level 2 ([30, 110, 230, 255]) from the same GPU texture!
    let img_retained = cache.load(ktx);
    assert_eq!(img_retained.wait(), Ok([512, 288]));
    let mut rt_lv2 = Runtime::new(
        img_retained.clone(),
        |img, _| el().size(128.0, 72.0).pixels(img.pixels()).image_filter(ImageFilter::Linear),
        (128.0, 72.0),
        Env::new(true, 1.0),
    );
    rt_lv2.set_srgb_blend(false);
    rt_lv2.frame(0.0);
    let target_lv2 = Offscreen::with_format(&gpu.device, 128, 72, format);
    let mut ren_lv2 = Renderer::new(&gpu.device, format);
    ren_lv2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_lv2, &mut rt_lv2);
    let lv2_px = target_lv2.read(&gpu.device);
    assert!((i32::from(lv2_px[0]) - 30).abs() <= 1, "level 2 r={}", lv2_px[0]);
    assert!((i32::from(lv2_px[1]) - 110).abs() <= 1, "level 2 g={}", lv2_px[1]);
    assert!((i32::from(lv2_px[2]) - 230).abs() <= 1, "level 2 b={}", lv2_px[2]);

    // Force software fallback by disabling ASTC feature via test hook: readback matches within 1/255
    // and gauge grows by RGBA bytes (128 * 72 * 4 = 36,864).
    let mut ren_fb = Renderer::new(&gpu.device, format);
    ren_fb.set_disabled_compression_features(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC);
    let mut rt_fb = Runtime::new(
        img_retained,
        |img, _| el().size(128.0, 72.0).pixels(img.pixels()).image_filter(ImageFilter::Linear),
        (128.0, 72.0),
        Env::new(true, 1.0),
    );
    rt_fb.set_srgb_blend(false);
    rt_fb.frame(0.0);
    ren_fb.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_lv2, &mut rt_fb);
    assert_eq!(ren_fb.image_texture_bytes(), 128 * 72 * 4);
    let fb_px = target_lv2.read(&gpu.device);
    for ch in 0..4 {
        assert!((i32::from(fb_px[ch]) - i32::from(lv2_px[ch])).abs() <= 1);
    }

    // CpuPainter also draws the ASTC image cleanly via software decode (never blank!).
    let scene = cpu_boot::Scene::new(&rt_fb.instances, &rt_fb.text.atlas, &rt_fb.images, (128, 72), [0.0; 4]).srgb_blend(true).spatial_nodes(rt_fb.spatial_nodes());
    let mut cpu_bgra = vec![0u8; 128 * 72 * 4];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, 128, 72), 1).unwrap();
    // cpu_boot::Target writes BGRA8.
    assert!((i32::from(cpu_bgra[2]) - 30).abs() <= 2);
    assert!((i32::from(cpu_bgra[1]) - 110).abs() <= 2);
    assert!((i32::from(cpu_bgra[0]) - 230).abs() <= 2);
}

#[test]
fn display_p3_and_premul_vs_straight_block_images_match_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));

    // (a) 4x4 Display P3 red void-extent ASTC KTX2 on Rgba16Float wide-colour surface.
    let p3_blk = astc_void_extent([255, 0, 0, 255], true).to_vec();
    let p3_ktx = build_uncompressed_ktx2(158, 4, 4, &[p3_blk], 10, 2, false);
    let p3_img = cache.load(p3_ktx);
    assert_eq!(p3_img.wait(), Ok([4, 4]));
    assert_eq!(p3_img.gamut(), ColorGamut::DisplayP3);

    let p3_pixels = Pixels::new();
    p3_pixels.set_gamut(4, 4, [255, 0, 0, 255].repeat(16), ColorGamut::DisplayP3);

    let mut rt = Runtime::new(
        (p3_img, p3_pixels),
        |(ktx, px), _| {
            row()
                .size(16.0, 8.0)
                .fill(Color::BLACK)
                .child(el().size(8.0, 8.0).pixels(ktx.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 8.0).pixels(px).image_filter(ImageFilter::Nearest))
        },
        (16.0, 8.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let format = rune_gpu::TextureFormat::Rgba16Float;
    let mut renderer = Renderer::new(&gpu.device, format);
    let target = Offscreen::with_format(&gpu.device, 16, 8, format);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let bytes = target.read(&gpu.device);
    let sample = |x: u32, y: u32| -> [f32; 4] {
        let at = ((y * 16 + x) * 8) as usize;
        [
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 2], bytes[at + 3]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 4], bytes[at + 5]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([bytes[at + 6], bytes[at + 7]])),
        ]
    };
    let ktx_p3 = sample(4, 4);
    let ref_p3 = sample(12, 4);
    assert!((ktx_p3[0] - 1.2249).abs() < 0.005, "P3 red r={}", ktx_p3[0]);
    assert!((ktx_p3[1] - (-0.0421)).abs() < 0.005, "P3 red g={}", ktx_p3[1]);
    assert!((ktx_p3[2] - (-0.0196)).abs() < 0.005, "P3 red b={}", ktx_p3[2]);
    for c in 0..4 {
        assert!((ktx_p3[c] - ref_p3[c]).abs() < 0.003);
    }

    // (b) Translucent edge: straight alpha vs linear-light premultiplied sRGB over white & black.
    // Straight colour [255, 255, 255, 128] -> linear premul sRGB-encoded is [188, 188, 188, 128].
    let straight_blk = bc7_solid_mode6([254, 254, 254, 128]);
    let premul_blk = bc7_solid_mode6([188, 188, 188, 128]);
    let straight_img = cache.blocks(
        [1u8; 32],
        Blocks {
            format: BlockFormat::Bc7,
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, straight_blk))],
            gamut: ColorGamut::Srgb,
            srgb: true,
            premultiplied: false,
        },
    );
    let premul_img = cache.blocks(
        [2u8; 32],
        Blocks {
            format: BlockFormat::Bc7,
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, premul_blk))],
            gamut: ColorGamut::Srgb,
            srgb: true,
            premultiplied: true,
        },
    );
    let ref_pixels = Pixels::from_rgba(8, 8, [254, 254, 254, 128].repeat(64));

    for (fmt, srgb_blend) in [
        (rune_gpu::TextureFormat::Rgba8Unorm, true),
        (rune_gpu::TextureFormat::Rgba8UnormSrgb, false),
    ] {
        for bg in [Color::WHITE, Color::BLACK] {
            let mut rt_a = Runtime::new(
                (straight_img.clone(), premul_img.clone(), ref_pixels.clone(), bg),
                |(s_img, p_img, r_px, bg), _| {
                    row()
                        .size(24.0, 8.0)
                        .fill(*bg)
                        .child(el().size(8.0, 8.0).pixels(s_img.pixels()).image_filter(ImageFilter::Nearest))
                        .child(el().size(8.0, 8.0).pixels(p_img.pixels()).image_filter(ImageFilter::Nearest))
                        .child(el().size(8.0, 8.0).pixels(r_px).image_filter(ImageFilter::Nearest))
                },
                (24.0, 8.0),
                Env::new(true, 1.0),
            );
            rt_a.set_srgb_blend(srgb_blend);
            rt_a.frame(0.0);
            let mut ren = Renderer::new(&gpu.device, fmt);
            let off = Offscreen::with_format(&gpu.device, 24, 8, fmt);
            ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt_a);
            let raw = off.read(&gpu.device);
            let px_at = |x: usize| &raw[(4 * 24 + x) * 4..(4 * 24 + x) * 4 + 4];
            let s_px = px_at(4);
            let p_px = px_at(12);
            let r_px = px_at(20);
            for c in 0..3 {
                assert!(
                    (i32::from(s_px[c]) - i32::from(r_px[c])).abs() <= 2,
                    "fmt={fmt:?} straight ch {c}: {s_px:?} vs {r_px:?}"
                );
                assert!(
                    (i32::from(p_px[c]) - i32::from(r_px[c])).abs() <= 2,
                    "fmt={fmt:?} premul ch {c}: {p_px:?} vs {r_px:?}"
                );
            }
        }
    }
}

#[test]
fn linear_unorm_straight_alpha_encodes_under_srgb_blend_on_gpu_and_fallback() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));

    // Opaque linear UNORM ASTC 4x4 ([128, 128, 128, 255] = ~0.502 linear -> sRGB ~188) and
    // translucent linear UNORM straight-alpha BC7 ([128, 128, 128, 128] -> ~94 over black, ~221 over white).
    let astc_lin = cache.blocks(
        [10u8; 32],
        Blocks {
            format: BlockFormat::Astc { w: 4, h: 4 },
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, astc_void_extent([128, 128, 128, 255], false)))],
            gamut: ColorGamut::Srgb,
            srgb: false,
            premultiplied: false,
        },
    );
    let bc7_lin = cache.blocks(
        [11u8; 32],
        Blocks {
            format: BlockFormat::Bc7,
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, bc7_solid_mode6([128, 128, 128, 128])))],
            gamut: ColorGamut::Srgb,
            srgb: false,
            premultiplied: false,
        },
    );
    let p3_lin = cache.blocks(
        [12u8; 32],
        Blocks {
            format: BlockFormat::Astc { w: 4, h: 4 },
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, astc_void_extent([128, 128, 128, 255], false)))],
            gamut: ColorGamut::DisplayP3,
            srgb: false,
            premultiplied: false,
        },
    );

    let all_comp = rune_gpu::Features::TEXTURE_COMPRESSION_ASTC | rune_gpu::Features::TEXTURE_COMPRESSION_BC;
    for (disable, filter) in [
        (rune_gpu::Features::empty(), ImageFilter::Nearest),
        (rune_gpu::Features::empty(), ImageFilter::Linear),
        (all_comp, ImageFilter::Linear),
    ] {
        for (bg, want_bc7) in [(Color::BLACK, 94i32), (Color::WHITE, 221i32)] {
            // Draw 8x8 sources at 16x16 so ImageFilter::Linear exercises the bilinear (non-promoted) path.
            let mut rt = Runtime::new(
                (astc_lin.clone(), bc7_lin.clone(), p3_lin.clone(), bg, filter),
                |(a, b, p3, bg, filt), _| {
                    row()
                        .size(48.0, 16.0)
                        .fill(*bg)
                        .child(el().size(16.0, 16.0).pixels(a.pixels()).image_filter(*filt))
                        .child(el().size(16.0, 16.0).pixels(b.pixels()).image_filter(*filt))
                        .child(el().size(16.0, 16.0).pixels(p3.pixels()).image_filter(*filt))
                },
                (48.0, 16.0),
                Env::new(true, 1.0),
            );
            rt.set_srgb_blend(true);
            rt.frame(0.0);

            let fmt = rune_gpu::TextureFormat::Rgba8Unorm;
            let mut ren = Renderer::new(&gpu.device, fmt);
            ren.set_disabled_compression_features(disable);
            let off = Offscreen::with_format(&gpu.device, 48, 16, fmt);
            ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt);
            let raw = off.read(&gpu.device);
            let px_at = |x: usize| &raw[(8 * 48 + x) * 4..(8 * 48 + x) * 4 + 4];
            let a_px = px_at(8);
            let b_px = px_at(24);
            let p3_px = px_at(40);
            for c in 0..3 {
                assert!(
                    (i32::from(a_px[c]) - 188).abs() <= 2,
                    "linear ASTC opaque ch {c} got {} (expected ~188, not 128), filter={filter:?}, disable={disable:?}",
                    a_px[c]
                );
                assert!(
                    (i32::from(b_px[c]) - want_bc7).abs() <= 2,
                    "linear BC7 straight alpha ch {c} got {} (expected ~{want_bc7}), bg={bg:?}, filter={filter:?}",
                    b_px[c]
                );
                assert!(
                    (i32::from(p3_px[c]) - 188).abs() <= 2,
                    "linear P3 neutral grey ch {c} got {} (expected ~188)",
                    p3_px[c]
                );
            }
        }
    }
}

#[test]
fn cpu_boot_paints_ktx2_and_blocks_matching_gpu_and_cpu_backing() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // 1. KTX2 ASTC 4x4 sRGB ([220, 60, 40, 255]).
    let astc_ktx = build_uncompressed_ktx2(
        158,
        8,
        8,
        &[fill_blocks(8, 8, astc_void_extent([220, 60, 40, 255], true))],
        1,
        2,
        false,
    );
    let astc_img = cache.load(astc_ktx);
    assert_eq!(astc_img.wait(), Ok([8, 8]));
    // 2. In-memory BC7 sRGB ([40, 190, 90, 255]).
    let bc7_img = cache.blocks(
        [20u8; 32],
        Blocks {
            format: BlockFormat::Bc7,
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, bc7_solid_mode6([40, 190, 90, 254])))],
            gamut: ColorGamut::Srgb,
            srgb: true,
            premultiplied: false,
        },
    );
    // 3. Linear UNORM ASTC 4x4 straight alpha ([128, 128, 128, 255] -> sRGB ~188).
    let lin_img = cache.blocks(
        [21u8; 32],
        Blocks {
            format: BlockFormat::Astc { w: 4, h: 4 },
            size: [8, 8],
            levels: vec![Arc::from(fill_blocks(8, 8, astc_void_extent([128, 128, 128, 255], false)))],
            gamut: ColorGamut::Srgb,
            srgb: false,
            premultiplied: false,
        },
    );

    let mut rt = Runtime::new(
        (astc_img, bc7_img, lin_img),
        |(a, b, l), _| {
            row()
                .size(24.0, 8.0)
                .fill(Color::BLACK)
                .child(el().size(8.0, 8.0).pixels(a.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 8.0).pixels(b.pixels()).image_filter(ImageFilter::Nearest))
                .child(el().size(8.0, 8.0).pixels(l.pixels()).image_filter(ImageFilter::Nearest))
        },
        (24.0, 8.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    let check_bgra = |buf: &[u8], label: &str| {
        let px = |x: usize| {
            let at = (4 * 24 + x) * 4;
            // cpu_boot::Target writes BGRA8 -> return RGBA.
            [buf[at + 2], buf[at + 1], buf[at], buf[at + 3]]
        };
        let p_astc = px(4);
        let p_bc7 = px(12);
        let p_lin = px(20);
        for (got, want, name) in [
            (p_astc, [220u8, 60, 40, 255], "astc srgb"),
            (p_bc7, [40u8, 190, 90, 254], "bc7 srgb"),
            (p_lin, [188u8, 188, 188, 255], "astc linear unorm"),
        ] {
            for c in 0..3 {
                assert!(
                    (i32::from(got[c]) - i32::from(want[c])).abs() <= 2,
                    "{label} {name} ch {c}: got {got:?}, want ~{want:?}"
                );
            }
        }
    };

    // Pass 1: lazy decode via read_page_rgba when page.data is empty.
    let mut bgra1 = vec![0u8; 24 * 8 * 4];
    let scene1 = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (24, 8), [0.0; 4]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::CpuPainter::new(1)
        .paint(&scene1, &mut cpu_boot::Target::new(&mut bgra1, 24, 8))
        .unwrap();
    check_bgra(&bgra1, "lazy read_page_rgba");

    // Pass 2: explicit Backing::Cpu materializes page.data for block pages, and Backing::Gpu drops it.
    rt.images.set_backing(crate::pixels::Backing::Cpu);
    assert!(rt.images.cpu_bytes() > 0, "Backing::Cpu should materialize block page RGBA");
    let mut bgra2 = vec![0u8; 24 * 8 * 4];
    let scene2 = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (24, 8), [0.0; 4]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::CpuPainter::new(1)
        .paint(&scene2, &mut cpu_boot::Target::new(&mut bgra2, 24, 8))
        .unwrap();
    check_bgra(&bgra2, "materialized Backing::Cpu");
    assert_eq!(bgra1, bgra2);

    rt.images.set_backing(crate::pixels::Backing::Gpu);
    assert_eq!(rt.images.cpu_bytes(), 0, "Backing::Gpu must release block page CPU RGBA");

    // Optional GPU parity check when headless GPU is available.
    if let Some(gpu) = Gpu::test_headless() {
        let fmt = rune_gpu::TextureFormat::Rgba8Unorm;
        let mut ren = Renderer::new(&gpu.device, fmt);
        let off = Offscreen::with_format(&gpu.device, 24, 8, fmt);
        ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt);
        let gpu_rgba = off.read(&gpu.device);
        for x in [4usize, 12, 20] {
            let at = (4 * 24 + x) * 4;
            let cpu_rgba = [bgra1[at + 2], bgra1[at + 1], bgra1[at]];
            let gpu_rgb = [gpu_rgba[at], gpu_rgba[at + 1], gpu_rgba[at + 2]];
            for c in 0..3 {
                assert!(
                    (i32::from(cpu_rgba[c]) - i32::from(gpu_rgb[c])).abs() <= 2,
                    "CPU vs GPU mismatch at x={x} ch {c}: cpu={cpu_rgba:?} vs gpu={gpu_rgb:?}"
                );
            }
        }
    }
}

#[test]
fn bt2020_block_image_sets_flag_and_converts_gamut_on_cpu_and_gpu() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // BT.2020 warm orange [200, 120, 60, 255] converts to sRGB ~[237, 105, 40, 255].
    let blk = astc_void_extent([200, 120, 60, 255], true);
    let ktx = build_uncompressed_ktx2(158, 8, 8, &[fill_blocks(8, 8, blk)], 4, 2, false);
    let img = cache.load(ktx);
    assert_eq!(img.wait(), Ok([8, 8]));
    assert_eq!(img.gamut(), ColorGamut::Bt2020);

    let mut rt = Runtime::new(
        img,
        |img, _| {
            el().size(8.0, 8.0)
                .fill(Color::BLACK)
                .pixels(img.pixels())
                .image_filter(ImageFilter::Nearest)
        },
        (8.0, 8.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    let img_inst = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Image))
        .expect("KIND_IMAGE instance");
    let flags = (img_inst.params[2] + 0.5) as u32;
    assert_ne!(
        flags & crate::render::instance::shader_consts::IMAGE_FLAG_BT2020,
        0,
        "BT.2020 block image must emit IMAGE_FLAG_BT2020 (got flags={flags:#x})"
    );

    let mut bgra = vec![0u8; 8 * 8 * 4];
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (8, 8), [0.0; 4]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::CpuPainter::new(1)
        .paint(&scene, &mut cpu_boot::Target::new(&mut bgra, 8, 8))
        .unwrap();
    let at = (4 * 8 + 4) * 4;
    let cpu_rgb = [bgra[at + 2], bgra[at + 1], bgra[at]];
    for (c, want) in [237u8, 105, 40].into_iter().enumerate() {
        assert!(
            (i32::from(cpu_rgb[c]) - i32::from(want)).abs() <= 2,
            "BT.2020 CPU ch {c}: got {cpu_rgb:?}, want ~[237, 105, 40]"
        );
    }

    if let Some(gpu) = Gpu::test_headless() {
        let fmt = rune_gpu::TextureFormat::Rgba8Unorm;
        let mut ren = Renderer::new(&gpu.device, fmt);
        let off = Offscreen::with_format(&gpu.device, 8, 8, fmt);
        ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt);
        let gpu_rgba = off.read(&gpu.device);
        let gpu_rgb = [gpu_rgba[at], gpu_rgba[at + 1], gpu_rgba[at + 2]];
        for c in 0..3 {
            assert!(
                (i32::from(cpu_rgb[c]) - i32::from(gpu_rgb[c])).abs() <= 2,
                "BT.2020 CPU vs GPU mismatch ch {c}: cpu={cpu_rgb:?} vs gpu={gpu_rgb:?}"
            );
        }
    }
}

#[path = "block_image_disc_tests.rs"]
mod disc_tests;