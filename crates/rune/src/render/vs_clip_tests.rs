//! Unit and GPU pixel-equivalence tests for axis-aligned vertex-shader clip clamping in
//! `shader.wgsl` (`base_vs`), `image_fast.wgsl` (`vs`), and `backdrop_composite.wgsl` (`vs`).

use bytemuck::Zeroable as _;

use super::{
    Instance, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SHADOW, NO_CLIP,
};
#[cfg(not(target_arch = "wasm32"))]
use super::{
    Blend, Gpu, KIND_BACKDROP_BLUR, LayerSpec, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR,
    Offscreen, Renderer, RunKind, blend_state, cpu_boot, dxbc, pack_clip_radii, pack_fade,
    shader_consts, variant,
};

/// Exact Rust mirror of the vertex clip-clamp helper in `shader.wgsl`, `image_fast.wgsl`, and
/// `backdrop_composite.wgsl`.
fn vs_clip_clamp(lo: [f32; 2], hi: [f32; 2], clip: [f32; 4], rotated: bool) -> ([f32; 2], [f32; 2]) {
    let clip_finite = clip.iter().all(|v| (v.to_bits() & 0x7F80_0000) < 0x7100_0000);
    let quad_finite = [lo[0], lo[1], hi[0], hi[1]]
        .iter()
        .all(|v| (v.to_bits() & 0x7F80_0000) < 0x7100_0000);
    if !rotated && clip_finite && quad_finite {
        if clip[2] <= clip[0] || clip[3] <= clip[1] {
            return (lo, lo);
        }
        let nlo = [lo[0].max(clip[0] - 1.0), lo[1].max(clip[1] - 1.0)];
        let nhi = [hi[0].min(clip[2] + 1.0), hi[1].min(clip[3] + 1.0)];
        if nhi[0] <= nlo[0] || nhi[1] <= nlo[1] {
            return (nlo, nlo);
        }
        return (nlo, nhi);
    }
    (lo, hi)
}

/// Mirror of `shader.wgsl::base_vs` pre-rotation `[lo, hi]` after band and clip clamping.
fn base_vs_bounds(i: &Instance) -> ([f32; 2], [f32; 2]) {
    let kind = i.params[1];
    let mut grow = 1.0 + i.params[2] * 2.0;
    if kind > 0.5 && kind < 1.5 {
        grow = i.params[2] * 3.0 + 1.0;
    } else if kind > 1.5 && kind < 2.5 {
        grow = 0.0;
    } else if (kind > 2.5 && kind < 3.5) || (kind > 4.5 && kind < 9.5) {
        grow = 1.0;
    }
    let mut lo = [i.rect[0] - grow, i.rect[1] - grow];
    let size = if kind > 11.5 { [0.0, 0.0] } else { [i.rect[2] + 2.0 * grow, i.rect[3] + 2.0 * grow] };
    let mut hi = [lo[0] + size[0], lo[1] + size[1]];
    if kind < 1.5 && i.uv[2] < 0.0 {
        lo = [lo[0].max(i.rect[0] + i.uv[0]), lo[1].max(i.rect[1] + i.uv[1])];
        hi = [hi[0].min(i.rect[0] - i.uv[2]).max(lo[0]), hi[1].min(i.rect[1] + i.uv[3]).max(lo[1])];
    }
    let rotated = (kind > 1.5 && kind < 2.5 && i.params[0] != 0.0)
        || (kind > 7.5 && kind < 8.5 && i.border[1] != 0.0);
    vs_clip_clamp(lo, hi, i.clip, rotated)
}

#[test]
fn vs_clip_clamp_tightens_axis_aligned_quads_and_collapses_disjoint_or_empty() {
    // Partially clipped card keeps ±1 px AA apron.
    let card = Instance {
        rect: [10.0, 10.0, 400.0, 300.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [50.0, 60.0, 180.0, 140.0],
        ..Instance::zeroed()
    };
    assert_eq!(base_vs_bounds(&card), ([49.0, 59.0], [181.0, 141.0]));

    // Partially clipped drop shadow (grow = 3*sigma + 1 = 25) clamps blurred apron to clip ±1 px.
    let shadow = Instance {
        rect: [40.0, 40.0, 200.0, 120.0],
        params: [0.0, KIND_SHADOW, 8.0, 1.0],
        clip: [60.0, 20.0, 220.0, 130.0],
        ..Instance::zeroed()
    };
    assert_eq!(base_vs_bounds(&shadow), ([59.0, 19.0], [221.0, 131.0]));

    // Single-axis clip (`El::clip_y` with NO_CLIP horizontal sentinels) clamps only Y.
    let y_only = Instance {
        rect: [20.0, 10.0, 80.0, 200.0],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        clip: [NO_CLIP[0], 40.0, NO_CLIP[2], 120.0],
        ..Instance::zeroed()
    };
    assert_eq!(base_vs_bounds(&y_only), ([19.0, 39.0], [101.0, 121.0]));

    // NO_CLIP leaves normal quads untouched.
    let open = Instance { clip: NO_CLIP, ..card };
    assert_eq!(base_vs_bounds(&open), ([9.0, 9.0], [411.0, 311.0]));

    // Completely outside clip collapses to zero-area degenerate quad (`hi == lo`).
    let disjoint = Instance { clip: [500.0, 500.0, 600.0, 600.0], ..card };
    let (lo, hi) = base_vs_bounds(&disjoint);
    assert_eq!(lo, hi, "disjoint clip must emit degenerate zero-area quad");

    // Empty (`z == x`) and inverted (`z < x` or `w < y`) clips collapse to `hi == lo`.
    for bad_clip in [
        [80.0, 20.0, 80.0, 100.0],
        [80.25, 20.0, 80.25, 100.0],
        [100.0, 20.0, 80.0, 100.0],
        [20.0, 100.0, 100.0, 90.0],
    ] {
        let inst = Instance { clip: bad_clip, ..card };
        let (lo, hi) = base_vs_bounds(&inst);
        assert_eq!(lo, hi, "empty/inverted clip {bad_clip:?} must collapse to degenerate quad");
    }

    // Banded shadow whose band falls outside clip collapses to `hi == lo`.
    let band_outside = Instance {
        rect: [40.0, 40.0, 100.0, 100.0],
        params: [0.0, KIND_SHADOW, 6.0, 1.0],
        uv: [90.0, -19.0, -119.0, 119.0],
        clip: [0.0, 0.0, 80.0, 200.0],
        ..Instance::zeroed()
    };
    let (blo, bhi) = base_vs_bounds(&band_outside);
    assert_eq!(blo, bhi, "out-of-clip shadow band must collapse to degenerate quad");
}

#[test]
fn vs_clip_clamp_skips_rotated_quads_and_non_finite_inputs() {
    // Rotated glyph skips clamping (interpolated `i.p` and rotated corners stay intact).
    let rot_glyph = Instance {
        rect: [40.0, 40.0, 32.0, 16.0],
        params: [0.45, KIND_GLYPH, 0.0, 1.0],
        clip: [48.0, 44.0, 60.0, 52.0],
        ..Instance::zeroed()
    };
    assert_eq!(base_vs_bounds(&rot_glyph), ([40.0, 40.0], [72.0, 56.0]));

    // Upright glyph clamps normally (grow = 0, never expands past original glyph quad).
    let upright_glyph = Instance { params: [0.0, KIND_GLYPH, 0.0, 1.0], ..rot_glyph };
    assert_eq!(base_vs_bounds(&upright_glyph), ([47.0, 43.0], [61.0, 53.0]));

    // Turned layer composite skips clamping; upright layer clamps normally.
    let turned_layer = Instance {
        rect: [20.0, 20.0, 100.0, 80.0],
        border: [0.0, 0.6, 70.0, 60.0],
        params: [0.0, KIND_LAYER, 0.0, 1.0],
        clip: [40.0, 30.0, 90.0, 70.0],
        ..Instance::zeroed()
    };
    assert_eq!(base_vs_bounds(&turned_layer), ([19.0, 19.0], [121.0, 101.0]));

    let upright_layer = Instance { border: [0.0; 4], ..turned_layer };
    assert_eq!(base_vs_bounds(&upright_layer), ([39.0, 29.0], [91.0, 71.0]));

    // Non-finite or oversized clip (`NaN`, `±Inf`, `±1e30`) skips clamping cleanly without UB.
    for clip in [
        [f32::NAN, 0.0, 100.0, 100.0],
        [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY],
        [-1e30, -1e30, 1e30, 1e30],
    ] {
        let inst = Instance {
            rect: [10.0, 20.0, 60.0, 40.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip,
            ..Instance::zeroed()
        };
        assert_eq!(base_vs_bounds(&inst), ([9.0, 19.0], [71.0, 61.0]));
    }

    // Non-finite quad (`NaN` rect) must not have `NaN` replaced by finite clip bounds.
    let nan_rect = Instance {
        rect: [f32::NAN, 10.0, 50.0, 50.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [20.0, 20.0, 80.0, 80.0],
        ..Instance::zeroed()
    };
    let (nlo, nhi) = base_vs_bounds(&nan_rect);
    assert!(nlo[0].is_nan() && nhi[0].is_nan(), "NaN rect must remain NaN instead of clamping to finite");
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_interior_exact_and_outside_clear(
    label: &str,
    clipped: &[u8],
    unclipped: &[u8],
    clear_px: [u8; 4],
    size: (u32, u32),
    clip: [f32; 4],
) {
    let (w, h) = size;
    let in_x0 = (clip[0].ceil() as i32 + 2).clamp(0, w as i32) as u32;
    let in_y0 = (clip[1].ceil() as i32 + 2).clamp(0, h as i32) as u32;
    let in_x1 = (clip[2].floor() as i32 - 2).clamp(0, w as i32) as u32;
    let in_y1 = (clip[3].floor() as i32 - 2).clamp(0, h as i32) as u32;
    let out_x0 = (clip[0].floor() as i32 - 1).clamp(0, w as i32) as u32;
    let out_y0 = (clip[1].floor() as i32 - 1).clamp(0, h as i32) as u32;
    let out_x1 = (clip[2].ceil() as i32 + 1).clamp(0, w as i32) as u32;
    let out_y1 = (clip[3].ceil() as i32 + 1).clamp(0, h as i32) as u32;

    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let got = &clipped[at..at + 4];
            if x >= in_x0 && x < in_x1 && y >= in_y0 && y < in_y1 {
                assert_eq!(
                    got,
                    &unclipped[at..at + 4],
                    "{label}: clip interior ({x},{y}) drifted from unclipped GPU render"
                );
            } else if x < out_x0 || x >= out_x1 || y < out_y0 || y >= out_y1 {
                assert_eq!(got, &clear_px, "{label}: pixel ({x},{y}) outside clip was not clear");
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_vs_clip_matches_cpu_and_unclipped_across_cards_shadows_images_glyphs_and_layers() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (192u32, 160u32);
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let clear = [16.0 / 255.0, 20.0 / 255.0, 32.0 / 255.0, 1.0];

    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    text.atlas.data.resize((crate::text::ATLAS_SIZE * crate::text::ATLAS_SIZE) as usize, 0);
    for y in 0..24usize {
        for x in 0..24usize {
            let v = if (2..22).contains(&x) && (2..22).contains(&y) {
                (((x * 11 + y * 7) % 200) + 55) as u8
            } else {
                0
            };
            text.atlas.data[(y + 4) * crate::text::ATLAS_SIZE as usize + (x + 4)] = v;
        }
    }
    text.atlas.dirty = Some((0, 32));

    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            rgba.extend_from_slice(&[x * 16, y * 16, 255 - x * 12, if y < 12 { 255 } else { 180 }]);
        }
    }
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let decoded = cache.rgba(16, 16, rgba);
    decoded.wait().expect("decode image");
    let guard = crate::pixels::Pixels::from_rgba(16, 16, [255, 0, 255, 255].repeat(256));
    let mut images = crate::pixels::ImageAtlas::default();
    assert!(images.place(&guard, [16.0, 16.0]).is_some());
    let placed = images.place(decoded.pixels(), [64.0, 64.0]).expect("place image");
    assert!(images.place(&guard, [16.0, 16.0]).is_some());
    let uv = placed.rect.map(|v| v as f32);
    let pm = shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32;

    let soft_clip = [14.0, 12.0, 74.0, 56.0];
    let round_clip = [104.0, 14.0, 172.0, 68.0];
    let mut round_fade = [0u32; 4];
    round_fade[3] = pack_clip_radii(round_clip, [-12.0; 4]);

    let instances = vec![
        // 1. Partially clipped rounded card with border + soft fade clip.
        Instance {
            rect: [4.0, 4.0, 96.0, 68.0],
            radii: [10.0; 4],
            fill: [0.22, 0.48, 0.85, 0.95],
            border: [0.92, 0.95, 1.0, 1.0],
            params: [2.0, KIND_RECT, 0.0, 0.95],
            clip: soft_clip,
            fade: pack_fade([8.0, 6.0, 8.0, 6.0], soft_clip, soft_clip),
            ..Instance::zeroed()
        },
        // 2. Partially clipped drop shadow (`sigma = 8.0`, blur apron extends 25 px).
        Instance {
            rect: [96.0, 8.0, 84.0, 68.0],
            radii: [10.0; 4],
            fill: [0.0, 0.0, 0.0, 0.65],
            params: [0.0, KIND_SHADOW, 8.0, 1.0],
            clip: round_clip,
            fade: round_fade,
            ..Instance::zeroed()
        },
        // 3. Partially clipped image with fractional clip edge (checks UV invariance + AA apron).
        Instance {
            rect: [8.0, 82.0, 76.0, 64.0],
            radii: [6.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
            uv,
            clip: [20.3, 90.6, 72.7, 136.4],
            ..Instance::zeroed()
        },
        // 4. Partially clipped upright + rotated glyphs.
        Instance {
            rect: [96.0, 86.0, 24.0, 24.0],
            fill: [0.95, 0.9, 0.25, 1.0],
            params: [0.0, KIND_GLYPH, 0.0, 1.2],
            uv: [4.0, 4.0, 0.0, 0.0],
            clip: [102.0, 90.0, 118.0, 106.0],
            ..Instance::zeroed()
        },
        Instance {
            rect: [132.0, 88.0, 36.0, 20.0],
            fill: [0.35, 0.95, 0.65, 1.0],
            params: [0.45, KIND_GLYPH, 0.0, 1.2],
            uv: [4.0, 4.0, 24.0, 24.0],
            clip: [138.0, 86.0, 164.0, 110.0],
            ..Instance::zeroed()
        },
        // 5. Fully clipped / empty / inverted bright-magenta quads: must emit zero fragments.
        Instance {
            rect: [10.0, 10.0, 170.0, 140.0],
            fill: [1.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: [250.0, 250.0, 300.0, 300.0],
            ..Instance::zeroed()
        },
        Instance {
            rect: [10.0, 10.0, 170.0, 140.0],
            fill: [1.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: [90.0, 40.0, 90.0, 120.0],
            ..Instance::zeroed()
        },
        Instance {
            rect: [10.0, 10.0, 170.0, 140.0],
            fill: [1.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: [120.0, 40.0, 80.0, 120.0],
            ..Instance::zeroed()
        },
    ];

    let mut renderer = Renderer::new(device, format);
    renderer.set_srgb_blend(true);
    renderer.upload_images(device, queue, &mut images);
    renderer.prepare(device, queue, &mut text.atlas, &instances, (w, h));
    let target = Offscreen::with_format(device, w, h, format);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(queue, enc);
    let gpu_px = target.read(device);

    let scene = cpu_boot::Scene::new(&instances, &text.atlas, &images, (w, h), clear).srgb_blend(true);
    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut cpu_px, w, h), 1).expect("cpu paint");

    let mut max_diff = 0u8;
    for (&a, &b) in gpu_px.iter().zip(&cpu_px) {
        max_diff = max_diff.max(a.abs_diff(b));
    }
    assert!(max_diff <= 2, "GPU VS-clipped scene drifted from CPU reference by {max_diff} LSB");

    // Verify fully-clipped quads alone leave every pixel at the exact clear color.
    let only_hidden = &instances[5..];
    renderer.prepare(device, queue, &mut text.atlas, only_hidden, (w, h));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(queue, enc);
    let hidden_px = target.read(device);
    let clear_bgra = [32u8, 20, 16, 255];
    for chunk in hidden_px.chunks_exact(4) {
        assert_eq!(chunk, &clear_bgra, "fully-clipped/empty/inverted quad leaked non-clear pixel");
    }

    // Verify upright & turned clipped layers match NO_CLIP bit-for-bit strictly inside the clip.
    for turned in [false, true] {
        let clip = [36.0, 28.0, 124.0, 108.0];
        let build_layer = |layer_clip: [f32; 4]| {
            let open = Instance::begin_layer([20.0, 20.0, 120.0, 100.0], layer_clip, LayerSpec { opacity: 0.85, ..Default::default() });
            let open = if turned { open.turned(0.35, [80.0, 70.0]) } else { open };
            vec![
                open,
                Instance {
                    rect: [28.0, 28.0, 104.0, 84.0],
                    radii: [8.0; 4],
                    fill: [0.85, 0.35, 0.25, 1.0],
                    params: [0.0, KIND_RECT, 0.0, 1.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                },
                Instance::end_layer(),
            ]
        };
        let mut render = |insts: &[Instance]| {
            renderer.prepare(device, queue, &mut text.atlas, insts, (w, h));
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, clear);
            target.copy(&mut enc);
            renderer.submit(queue, enc);
            target.read(device)
        };
        let clipped_px = render(&build_layer(clip));
        let unclipped_px = render(&build_layer(NO_CLIP));
        assert_interior_exact_and_outside_clear(
            if turned { "turned_layer" } else { "upright_layer" },
            &clipped_px,
            &unclipped_px,
            clear_bgra,
            (w, h),
            clip,
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_vs_clip_image_fast_and_backdrop_composite_preserve_interior_bits_and_drop_outside() {
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (160u32, 128u32);
    let clear = [0.1, 0.14, 0.2, 1.0];

    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            rgba.extend_from_slice(&[x * 16, y * 16, 240 - x * 12, 255]);
        }
    }
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let decoded = cache.rgba(16, 16, rgba);
    decoded.wait().expect("decode image");
    let guard = crate::pixels::Pixels::from_rgba(16, 16, [255, 0, 255, 255].repeat(256));
    let pm = shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32;

    // 1. `image_fast.wgsl`: partially clipped scaled image must match unclipped bit-for-bit
    //    inside the clip (verifying UV invariance) and match uber `shader.wgsl` across the clip.
    for format in [OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR] {
        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut images = crate::pixels::ImageAtlas::default();
        assert!(images.place(&guard, [16.0, 16.0]).is_some());
        let placed = images.place(decoded.pixels(), [96.0, 80.0]).expect("place image");
        assert!(images.place(&guard, [16.0, 16.0]).is_some());
        let uv = placed.rect.map(|v| v as f32);

        let clip = [36.25, 28.75, 116.5, 92.25];
        let mut round_fade = [0u32; 4];
        round_fade[3] = pack_clip_radii(clip, [10.0; 4]);
        let make_img = |c: [f32; 4], fade: [u32; 4]| {
            vec![Instance {
                rect: [16.0, 12.0, 128.0, 104.0],
                radii: [8.0; 4],
                fill: [0.0, 0.0, 0.0, 0.95],
                params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
                uv,
                clip: c,
                fade,
                ..Instance::zeroed()
            }]
        };

        let mut renderer = Renderer::try_create(device, format, false).expect("windfoil renderer");
        renderer.upload_images(device, queue, &mut images);
        let fast_shader = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("vs clip test image_fast"),
            source: rune_gpu::ShaderSource::Wgsl(variant::image_fast_wgsl().into()),
        }));
        let fast_pipe = Renderer::pipeline_with(
            device,
            &renderer.layout,
            &fast_shader,
            format,
            renderer.vertex_entry,
            "vs clip test image_fast",
            blend_state(Blend::SourceOver),
        );
        let target = Offscreen::with_format(device, w, h, format);

        let draw_once = |renderer: &mut Renderer, text: &mut crate::text::TextSystem, insts: &[Instance]| {
            renderer.prepare(device, queue, &mut text.atlas, insts, (w, h));
            assert_eq!(renderer.kinds, vec![RunKind::FastImageLarge]);
            let mut enc = device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, clear);
            target.copy(&mut enc);
            renderer.submit(queue, enc);
            target.read(device)
        };

        let clipped_insts = make_img(clip, round_fade);
        let unclipped_insts = make_img(NO_CLIP, [0; 4]);
        renderer.pinned_building.cancel_and_join();
        renderer.pinned = Some(Vec::new());
        let uber_clipped = draw_once(&mut renderer, &mut text, &clipped_insts);

        renderer.pinned = Some(vec![None, None, None, None, Some(fast_pipe)]);
        let fast_unclipped = draw_once(&mut renderer, &mut text, &unclipped_insts);
        let fast_clipped = draw_once(&mut renderer, &mut text, &clipped_insts);

        let mut max_diff = 0u8;
        for (&a, &b) in uber_clipped.iter().zip(&fast_clipped) {
            max_diff = max_diff.max(a.abs_diff(b));
        }
        assert!(max_diff <= 1, "{format:?}: image_fast clipped drifted from uber by {max_diff} LSB");

        // Compare clear pixel from corner (0, 0) which is outside `rect`.
        let clear_px: [u8; 4] = fast_clipped[0..4].try_into().unwrap();
        // Rounded clip has radius 10 at corners, so check bit-exact interior inset past corner radius.
        let inner = [clip[0] + 10.0, clip[1] + 10.0, clip[2] - 10.0, clip[3] - 10.0];
        for y in (inner[1].ceil() as u32)..(inner[3].floor() as u32) {
            for x in (inner[0].ceil() as u32)..(inner[2].floor() as u32) {
                let at = ((y * w + x) * 4) as usize;
                assert_eq!(
                    &fast_clipped[at..at + 4],
                    &fast_unclipped[at..at + 4],
                    "{format:?}: image_fast interior ({x},{y}) drifted from NO_CLIP"
                );
            }
        }
        // Fully clipped `image_fast` emits zero fragments.
        let hidden = make_img([200.0, 200.0, 240.0, 240.0], [0; 4]);
        let hidden_px = draw_once(&mut renderer, &mut text, &hidden);
        for chunk in hidden_px.chunks_exact(4) {
            assert_eq!(chunk, &clear_px, "{format:?}: disjoint image_fast quad leaked non-clear pixel");
        }
    }

    // 2. `backdrop_composite.wgsl`: partially clipped backdrop blur matches unclipped interior
    //    bit-for-bit and leaves pixels outside the clip untouched.
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let target = Offscreen::with_format(device, w, h, OFFSCREEN_FORMAT);
    let clip = [36.0, 24.0, 124.0, 100.0];
    let build_scene = |blur_clip: [f32; 4]| {
        let mut scene = Vec::new();
        for x in (0..w).step_by(8) {
            let fill = if (x / 8) % 2 == 0 { [0.9, 0.2, 0.15, 1.0] } else { [0.15, 0.85, 0.3, 1.0] };
            scene.push(Instance {
                rect: [x as f32, 0.0, 8.0, h as f32],
                fill,
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            });
        }
        scene.push(Instance {
            rect: [12.0, 10.0, 136.0, 108.0],
            radii: [8.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: blur_clip,
            ..Instance::zeroed()
        });
        scene
    };
    let render_bd = |renderer: &mut Renderer, text: &mut crate::text::TextSystem, insts: &[Instance]| {
        renderer.prepare(device, queue, &mut text.atlas, insts, (w, h));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        target.read(device)
    };
    let stripes_only = &build_scene(NO_CLIP)[..20];
    let bg_px = render_bd(&mut renderer, &mut text, stripes_only);
    let bd_unclipped = render_bd(&mut renderer, &mut text, &build_scene(NO_CLIP));
    let bd_clipped = render_bd(&mut renderer, &mut text, &build_scene(clip));
    let bd_hidden = render_bd(&mut renderer, &mut text, &build_scene([200.0, 200.0, 240.0, 240.0]));
    assert_eq!(bd_hidden, bg_px, "disjoint backdrop_composite quad must not alter background");

    // Inside the clip interior, backdrop blur samples must match unclipped bit-for-bit,
    // and outside the clip ±1 px apron, pixels must match the unblurred stripes bit-for-bit.
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            if x >= 38 && x < 122 && y >= 26 && y < 98 {
                assert_eq!(
                    &bd_clipped[at..at + 4],
                    &bd_unclipped[at..at + 4],
                    "backdrop_composite interior ({x},{y}) drifted from unclipped"
                );
            } else if x < 35 || x >= 125 || y < 23 || y >= 101 {
                assert_eq!(
                    &bd_clipped[at..at + 4],
                    &bg_px[at..at + 4],
                    "backdrop_composite outside clip ({x},{y}) modified background"
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_multi_stop_linear_gradient_strips_match_unshrunk_and_reduce_fragments() {
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (320u32, 240u32);
    let clear = [0.08, 0.10, 0.14, 1.0];
    let format = OFFSCREEN_FORMAT;

    let src = variant::windfoil_wgsl().replace("\r\n", "\n");
    let strip_needle = "if (kind > 10.5 && kind < 11.5 && i.uv.z == 0.0";
    assert_eq!(src.matches(strip_needle).count(), 1, "expected unique gradient-strip guard in base_vs");
    let unshrunk_src = src.replacen(strip_needle, "if (false && kind > 10.5 && kind < 11.5 && i.uv.z == 0.0", 1);

    let mark_needle = "if ((lower_open && t < t0) || (upper_open && t >= t1)) {\n                col = vec4<f32>(0.0);";
    assert_eq!(src.matches(mark_needle).count(), 1, "expected unique outside-stop branch in fs");
    let mark_repl = "if ((lower_open && t < t0) || (upper_open && t >= t1)) {\n                return vec4<f32>(1.0, 0.0, 1.0, 1.0);";
    let shrunk_marked_src = src.replacen(mark_needle, mark_repl, 1);
    let unshrunk_marked_src = unshrunk_src.replacen(mark_needle, mark_repl, 1);

    let mut renderer = Renderer::try_create(device, format, false).expect("windfoil renderer");
    renderer.pinned_building.cancel_and_join();
    renderer.pinned = Some(Vec::new());
    let make_pipe = |wgsl: &str, label: &str| {
        let sh = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some(label),
            source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
        }));
        Renderer::pipeline_with(
            device,
            &renderer.layout,
            &sh,
            format,
            renderer.vertex_entry,
            label,
            blend_state(Blend::SourceOver),
        )
    };
    let pipe_shrunk = make_pipe(&src, "grad strip shrunk");
    let pipe_unshrunk = make_pipe(&unshrunk_src, "grad strip unshrunk");
    let pipe_shrunk_marked = make_pipe(&shrunk_marked_src, "grad strip shrunk marked");
    let pipe_unshrunk_marked = make_pipe(&unshrunk_marked_src, "grad strip unshrunk marked");

    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let target = Offscreen::with_format(device, w, h, format);
    let mut render_with = |pipe: &rune_gpu::RenderPipeline, insts: &[Instance]| {
        renderer.pipeline = pipe.clone();
        renderer.prepare(device, queue, &mut text.atlas, insts, (w, h));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        target.read(device)
    };

    let push_linear = |out: &mut Vec<Instance>, rect: [f32; 4], angle: f32, radii: [f32; 4], blur: f32, slant: f32, clip: [f32; 4], stops: &[(f32, [f32; 4])]| {
        let (sin, cos) = angle.sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * rect[2] + dy.abs() * rect[3]).max(1e-3);
        let segs = stops.len() - 1;
        for seg in 0..segs {
            let t0 = stops[seg].0 + if seg > 0 { 2.0 } else { 0.0 };
            let t1 = stops[seg + 1].0 + if seg + 1 < segs { 2.0 } else { 0.0 };
            out.push(Instance {
                rect,
                radii,
                fill: stops[seg].1,
                border: stops[seg + 1].1,
                params: [t0, super::KIND_RADIAL, blur, t1],
                uv: [dx / span, dy / span, 0.0, slant],
                clip,
                ..Instance::zeroed()
            });
        }
    };

    let stops = [
        (0.0, [0.85, 0.15, 0.10, 0.9]),
        (0.25, [0.10, 0.65, 0.25, 0.6]),
        (0.25, [0.20, 0.30, 0.90, 0.8]),
        (0.72, [0.90, 0.75, 0.10, 0.5]),
        (1.0, [0.05, 0.10, 0.20, 0.95]),
    ];
    let mut scene = Vec::new();
    push_linear(&mut scene, [8.0, 8.0, 96.0, 68.0], 0.0, [0.0; 4], 0.0, 0.0, NO_CLIP, &stops);
    push_linear(&mut scene, [112.0, 8.0, 96.0, 68.0], std::f32::consts::FRAC_PI_2, [14.0; 4], 0.0, 0.0, NO_CLIP, &stops);
    push_linear(&mut scene, [216.0, 8.0, 96.0, 68.0], std::f32::consts::PI, [-12.0; 4], 0.0, 0.0, NO_CLIP, &stops);
    push_linear(&mut scene, [8.0, 84.0, 96.0, 68.0], -std::f32::consts::FRAC_PI_2, [6.0, 18.0, 0.0, 10.0], 2.0, 0.0, NO_CLIP, &stops);
    push_linear(&mut scene, [112.0, 84.0, 96.0, 68.0], std::f32::consts::FRAC_PI_4, [10.0; 4], 0.0, 0.25, NO_CLIP, &stops);
    push_linear(&mut scene, [216.0, 84.0, 96.0, 68.0], 0.7, [0.0; 4], 0.0, 0.0, [230.25, 92.5, 290.75, 140.5], &stops);
    // Partially clipped so early/late segments fall completely outside the clip rect.
    push_linear(&mut scene, [8.0, 160.0, 300.0, 70.0], std::f32::consts::FRAC_PI_2, [8.0; 4], 0.0, 0.0, [100.0, 165.0, 200.0, 225.0], &stops);

    let got = render_with(&pipe_shrunk, &scene);
    let want = render_with(&pipe_unshrunk, &scene);
    assert_eq!(got, want, "multi-stop linear gradient strip must match unshrunk quad bit-for-bit");

    let count_magenta = |px: &[u8]| {
        px.chunks_exact(4).filter(|c| c[0] == 255 && c[1] == 0 && c[2] == 255).count()
    };
    let rect = [20.0, 20.0, 240.0, 160.0];
    for (label, angle, t0, t1, divisor) in [
        ("horizontal", std::f32::consts::FRAC_PI_2, 2.25, 2.5, 4usize),
        ("vertical", std::f32::consts::PI, 2.25, 2.5, 4usize),
        ("diagonal", std::f32::consts::FRAC_PI_4, 2.25, 2.5, 2usize),
        ("hard-stop", std::f32::consts::FRAC_PI_2, 2.5, 2.5, 0usize),
    ] {
        let (sin, cos) = angle.sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = dx.abs() * rect[2] + dy.abs() * rect[3];
        let seg = [Instance {
            rect,
            fill: [0.2, 0.6, 0.3, 1.0],
            border: [0.2, 0.3, 0.6, 1.0],
            params: [t0, super::KIND_RADIAL, 0.0, t1],
            uv: [dx / span, dy / span, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }];
        let m_shrunk = count_magenta(&render_with(&pipe_shrunk_marked, &seg));
        let m_full = count_magenta(&render_with(&pipe_unshrunk_marked, &seg));
        assert!(m_full > 10_000, "{label}: expected substantial outside-stop area, got {m_full}");
        if divisor == 0 {
            assert_eq!(m_shrunk, 0, "{label}: empty interior hard-stop segment must emit 0 fragments");
        } else {
            assert!(
                m_shrunk < m_full / divisor,
                "{label}: expected shrunk outside-stop fragments ({m_shrunk}) < {m_full}/{divisor}",
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_rect_fast_and_image_fast_core_rim_matches_full_and_uses_core() {
    let Some(gpu) = Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (320u32, 220u32);
    let clear = [0.09, 0.12, 0.17, 1.0];
    let count_magenta_in = |px: &[u8], x0: u32, y0: u32, x1: u32, y1: u32| {
        let mut n = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let at = ((y * w + x) * 4) as usize;
                if px[at] == 255 && px[at + 1] == 0 && px[at + 2] == 255 {
                    n += 1;
                }
            }
        }
        n
    };

    // 1. `rect_fast.wgsl`: core+rim vs disabled-core parity (0 LSB), core hit proof, and hollow
    //    border-only core collapse.
    let rect_src = variant::rect_fast_wgsl().replace("\r\n", "\n");
    let has_core_line = "has_core = (core.z - core.x) >= 4.0 && (core.w - core.y) >= 4.0;";
    assert_eq!(rect_src.matches(has_core_line).count(), 1);
    let rect_no_core = rect_src.replacen(has_core_line, "has_core = false;", 1);
    let rect_mark_line = "if (i.core > 0.5) {\n        return i.fill;\n    }";
    assert_eq!(rect_src.matches(rect_mark_line).count(), 1);
    let rect_marked = rect_src.replacen(rect_mark_line, "if (i.core > 0.5) { return vec4<f32>(1.0, 0.0, 1.0, 1.0); }", 1);

    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let target = Offscreen::with_format(device, w, h, OFFSCREEN_FORMAT);
    let mut renderer = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("renderer");
    renderer.pinned_building.cancel_and_join();
    let make_rect_pipe = |wgsl: &str, label: &str| {
        let sh = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some(label),
            source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
        }));
        Renderer::pipeline_with(device, &renderer.layout, &sh, OFFSCREEN_FORMAT, "vs", label, blend_state(Blend::SourceOver))
    };
    let rp_core = make_rect_pipe(&rect_src, "rect_fast core");
    let rp_full = make_rect_pipe(&rect_no_core, "rect_fast no core");
    let rp_mark = make_rect_pipe(&rect_marked, "rect_fast marked");

    let nodes = [
        rune_paint::SpatialNode::IDENTITY,
        rune_paint::SpatialNode {
            offset: [3.0, -4.0],
            opacity: 1.0,
            clip: [4.0, 4.0, 312.0, 212.0],
            ..rune_paint::SpatialNode::IDENTITY
        },
        rune_paint::SpatialNode {
            offset: [1.25, 2.5],
            opacity: 0.65,
            clip: [6.5, 6.5, 308.5, 208.5],
            ..rune_paint::SpatialNode::IDENTITY
        },
    ];
    let rect_scene = vec![
        // Large translucent rounded bordered card (exercises `flat_fill` / border / seam).
        Instance {
            rect: [10.0, 10.0, 120.0, 80.0],
            radii: [16.0, 8.0, 20.0, 4.0],
            fill: [0.12, 0.35, 0.28, 0.55],
            border: [0.3, 0.25, 0.1, 0.45],
            params: [3.0, KIND_RECT, 0.0, 0.8],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Large hollow border-only card (core must collapse to 0 fragments).
        Instance {
            rect: [150.0, 10.0, 120.0, 80.0],
            radii: [14.0; 4],
            fill: [0.0; 4],
            border: [0.2, 0.6, 0.4, 0.9],
            params: [3.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        // Large feathered translucent rect (no border -> `flat_fill` rounding path).
        Instance {
            rect: [10.3, 110.4, 120.0, 80.0],
            radii: [12.0; 4],
            fill: [0.2, 0.15, 0.4, 0.47],
            params: [0.0, KIND_RECT, 3.0, 1.0],
            clip: [18.5, 116.25, 118.75, 182.5],
            ..Instance::zeroed()
        },
        // Spatial-node-scrolled rounded rect + tiny no-core rect.
        Instance {
            rect: [150.0, 110.0, 120.0, 80.0],
            radii: [24.0; 4],
            fill: [0.15, 0.4, 0.2, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: [155.0, 115.0, 260.0, 185.0],
            ..Instance::zeroed()
        }
        .with_spatial_id(1),
        Instance {
            rect: [285.0, 12.0, 6.0, 6.0],
            radii: [2.0; 4],
            fill: [0.3, 0.5, 0.2, 0.7],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
    ];
    let mut draw_rect = |pipe: &rune_gpu::RenderPipeline| {
        let mut slots: Vec<Option<rune_gpu::RenderPipeline>> = (0..variant::PINNED_SLOTS).map(|_| None).collect();
        slots[variant::PINNED_SLOT_RECT_FAST] = Some(pipe.clone());
        renderer.pinned = Some(slots);
        // Only pass unit-opacity spatial nodes so `PINNED_SLOT_RECT_FAST` stays enabled.
        renderer.set_spatial_nodes(&nodes[..2]);
        renderer.prepare(device, queue, &mut text.atlas, &rect_scene, (w, h));
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        target.read(device)
    };
    let r_core = draw_rect(&rp_core);
    let r_full = draw_rect(&rp_full);
    let r_mark = draw_rect(&rp_mark);
    assert_eq!(r_core, r_full, "rect_fast core+rim must match full-shader quad bit-for-bit");
    let filled_core_px = count_magenta_in(&r_mark, 10, 10, 130, 90);
    assert!(filled_core_px > 5_000, "expected filled card interior to take rect_fast core path, got {filled_core_px}");
    let hollow_core_px = count_magenta_in(&r_mark, 150, 10, 270, 90);
    assert_eq!(hollow_core_px, 0, "hollow border-only rect must collapse its core to 0 fragments");

    // 2. `image_fast.wgsl`: core+rim vs disabled-core parity (0 LSB) and core hit proof for both
    //    opaque sRGB-blend (`images_plain`) and linear-blend (`images`).
    let img_src = variant::image_fast_wgsl().replace("\r\n", "\n");
    assert_eq!(img_src.matches(has_core_line).count(), 1);
    let img_no_core = img_src.replacen(has_core_line, "has_core = false;", 1);
    let img_mark_line = "if (i.core.x > 0.5) {";
    assert_eq!(img_src.matches(img_mark_line).count(), 1);
    let img_marked = img_src.replacen(
        img_mark_line,
        "if (i.core.x > 0.5) { return vec4<f32>(1.0, 0.0, 1.0, 1.0); }\n    if (false) {",
        1,
    );

    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            rgba.extend_from_slice(&[x * 12, 40 + y * 10, 180 - x * 8, 255]);
        }
    }
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let decoded = cache.rgba(16, 16, rgba);
    decoded.wait().expect("decode image");
    let flags = (shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_OPAQUE) as f32;

    for (format, srgb_blend) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
        let mut images = crate::pixels::ImageAtlas::default();
        let placed = images.place(decoded.pixels(), [96.0, 80.0]).expect("place image");
        let uv = placed.rect.map(|v| v as f32);
        let mut ren = Renderer::try_create(device, format, false).expect("image renderer");
        ren.set_srgb_blend(srgb_blend);
        ren.pinned_building.cancel_and_join();
        ren.upload_images(device, queue, &mut images);
        let make_img_pipe = |wgsl: &str, label: &str| {
            let sh = dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                label: Some(label),
                source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
            }));
            Renderer::pipeline_with(device, &ren.layout, &sh, format, "vs", label, blend_state(Blend::SourceOver))
        };
        let ip_core = make_img_pipe(&img_src, "image_fast core");
        let ip_full = make_img_pipe(&img_no_core, "image_fast no core");
        let ip_mark = make_img_pipe(&img_marked, "image_fast marked");
        let rclip = [20.25, 18.5, 132.75, 106.25];
        let mut rfade = [0u32; 4];
        rfade[3] = pack_clip_radii(rclip, [12.0; 4]);
        let img_scene = vec![
            Instance {
                rect: [12.0, 12.0, 128.0, 104.0],
                radii: [14.0; 4],
                fill: [0.0, 0.0, 0.0, 0.9],
                params: [placed.page as f32, KIND_IMAGE, flags, 1.0],
                uv,
                clip: rclip,
                fade: rfade,
                ..Instance::zeroed()
            },
            Instance {
                rect: [160.0, 12.0, 128.0, 104.0],
                radii: [10.0; 4],
                fill: [0.0, 0.0, 0.0, 0.85],
                params: [placed.page as f32, KIND_IMAGE, flags, 1.0],
                uv,
                clip: NO_CLIP,
                ..Instance::zeroed()
            }
            .with_spatial_id(2),
        ];
        let tgt = Offscreen::with_format(device, w, h, format);
        let mut draw_img = |pipe: &rune_gpu::RenderPipeline| {
            let mut slots: Vec<Option<rune_gpu::RenderPipeline>> = (0..variant::PINNED_SLOTS).map(|_| None).collect();
            slots[variant::PINNED_SLOT_IMAGE_FAST] = Some(pipe.clone());
            ren.pinned = Some(slots);
            ren.set_spatial_nodes(&nodes);
            ren.prepare(device, queue, &mut text.atlas, &img_scene, (w, h));
            let mut enc = device.create_command_encoder(&Default::default());
            ren.draw(&mut enc, &tgt.view, clear);
            tgt.copy(&mut enc);
            ren.submit(queue, enc);
            tgt.read(device)
        };
        let i_core = draw_img(&ip_core);
        let i_full = draw_img(&ip_full);
        let i_mark = draw_img(&ip_mark);
        assert_eq!(i_core, i_full, "{format:?}: image_fast core+rim must match full-shader quad bit-for-bit");
        let core_px = count_magenta_in(&i_mark, 12, 12, 140, 116);
        assert!(core_px > 4_000, "{format:?}: expected rounded-clipped image to take core path, got {core_px}");
        let sp_core_px = count_magenta_in(&i_mark, 160, 12, 292, 120);
        assert!(sp_core_px > 4_000, "{format:?}: expected spatial-node image to take core path, got {sp_core_px}");
    }
}
