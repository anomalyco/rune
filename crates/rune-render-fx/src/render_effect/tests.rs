//! GPU-vs-CPU parity tests for `RenderEffectPass` reusing `layer_blur::ScratchPool`.

#![forbid(unsafe_code)]

use rune_core::{BlendMode, ColorMatrix};
use rune_paint::{BlurStyle, ColorFilter, RenderEffect, RenderEffectChain, TileMode};

use super::RenderEffectPass;
use crate::layer_blur::ScratchPool;
use crate::{OFFSCREEN_FORMAT, Offscreen};

fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let pick = match rune_gpu::pick::pick(&instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return None;
        }
    };
    let limits = rune_gpu::Limits::downlevel_defaults()
        .using_resolution(pick.adapter.limits())
        .using_alignment(pick.adapter.limits());
    let (device, queue) =
        rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("render-effect-test"),
            required_features: rune_gpu::backend::free_features(&pick.adapter),
            required_limits: limits,
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .expect("request_device failed");
    Some((device, queue))
}

fn upload_rgba(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    w: u32,
    h: u32,
    data: &[u8],
) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("render effect src"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: rune_gpu::Origin3d::ZERO,
            aspect: rune_gpu::TextureAspect::All,
        },
        data,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 4),
            rows_per_image: Some(h),
        },
        rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&Default::default());
    (tex, view)
}

fn max_diff(a: &[u8], b: &[u8]) -> u8 {
    a.iter().zip(b).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0)
}

#[test]
fn gpu_render_effect_chains_match_cpu_and_reuse_scratch_pool() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let (w, h) = (64u32, 64u32);
    let mut src = vec![0u8; (w * h * 4) as usize];
    for y in 16..40 {
        for x in 16..40 {
            let at = ((y * w + x) * 4) as usize;
            src[at..at + 4].copy_from_slice(&[240, 120, 40, 255]);
        }
    }
    let (_src_tex, src_view) = upload_rgba(&device, &queue, w, h, &src);
    let target = Offscreen::new(&device, w, h);
    let mut pool = ScratchPool::default();
    let mut pass = RenderEffectPass::new();

    let cases: [(&str, RenderEffectChain, u8); 7] = [
        (
            "anisotropic_blur_clamp",
            RenderEffectChain::new().then(RenderEffect::Blur {
                sigma_x: 6.0,
                sigma_y: 1.5,
                tile: TileMode::Clamp,
            }),
            2,
        ),
        (
            "blur_sigma_over_64_decal",
            RenderEffectChain::new().then(RenderEffect::Blur {
                sigma_x: 96.0,
                sigma_y: 0.0,
                tile: TileMode::Decal,
            }),
            3,
        ),
        (
            "blur_mask_solid",
            RenderEffectChain::new().then(RenderEffect::blur_mask(BlurStyle::Solid, 3.0)),
            2,
        ),
        (
            "blur_mask_outer",
            RenderEffectChain::new().then(RenderEffect::blur_mask(BlurStyle::Outer, 3.0)),
            2,
        ),
        (
            "blur_mask_inner",
            RenderEffectChain::new().then(RenderEffect::blur_mask(BlurStyle::Inner, 3.0)),
            2,
        ),
        (
            "drop_shadow_only",
            RenderEffectChain::new().then(RenderEffect::DropShadow {
                dx: 5.0,
                dy: 7.0,
                sigma_x: 2.5,
                sigma_y: 2.5,
                color: [0.0, 0.2, 0.8, 0.8],
                shadow_only: true,
            }),
            2,
        ),
        (
            "android_style_chain",
            RenderEffectChain::new()
                .then(RenderEffect::Offset { dx: 3.0, dy: -2.0 })
                .then(RenderEffect::DropShadow {
                    dx: 4.0,
                    dy: 6.0,
                    sigma_x: 3.0,
                    sigma_y: 3.0,
                    color: [0.0, 0.0, 0.0, 0.75],
                    shadow_only: false,
                })
                .then(RenderEffect::ColorFilter(
                    ColorFilter::Matrix(ColorMatrix::saturate(0.5)).then(ColorFilter::Blend {
                        color: [0.1, 0.2, 0.3, 0.25],
                        mode: BlendMode::SrcAtop,
                    }),
                ))
                .clip([4.0, 4.0, 60.0, 60.0])
                .alpha(0.8),
            4,
        ),
    ];

    for (name, chain, tol) in &cases {
        pass.begin_frame();
        let mut encoder = device.create_command_encoder(&Default::default());
        let ok = pass.encode_chain(
            &device,
            &queue,
            &mut encoder,
            &mut pool,
            &src_view,
            &target.view,
            OFFSCREEN_FORMAT,
            [w, h],
            chain,
            true,
        );
        assert!(ok, "{name}: encode_chain returned false");
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        let gpu = target.read(&device);
        let cpu = chain.apply_rgba_premul_u8(&src, w, h, true);
        let diff = max_diff(&gpu, &cpu);
        assert!(diff <= *tol, "{name}: max GPU/CPU diff {diff} > {tol}");
    }
    assert!(pool.allocations() <= 2);
    pass.release();
    pool.release();
    assert_eq!(pass.aux_bytes(), 0);
    assert!(pool.is_empty());
}

#[test]
fn gpu_render_effect_tile_modes_compose_blend_and_in_place() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let (w, h) = (48u32, 48u32);
    // Edge-touching asymmetric pattern so Clamp, Repeat, Mirror, and Decal all differ.
    let mut src = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            if x < 10 && y < 24 {
                src[at..at + 4].copy_from_slice(&[240, 40, 20, 255]);
            } else if (16..32).contains(&x) && (16..32).contains(&y) {
                src[at..at + 4].copy_from_slice(&[30, 180, 220, 255]);
            }
        }
    }
    let (_src_tex, src_view) = upload_rgba(&device, &queue, w, h, &src);
    let target = Offscreen::new(&device, w, h);
    let mut pool = ScratchPool::default();
    let mut pass = RenderEffectPass::new();

    let cases: Vec<(&str, RenderEffectChain, u8)> = vec![
        (
            "blur_tile_clamp",
            RenderEffectChain::new().then(RenderEffect::blur_radius(5.0, 3.0, TileMode::Clamp)),
            2,
        ),
        (
            "blur_tile_repeat",
            RenderEffectChain::new().then(RenderEffect::blur_radius(5.0, 3.0, TileMode::Repeat)),
            2,
        ),
        (
            "blur_tile_mirror",
            RenderEffectChain::new().then(RenderEffect::blur_radius(5.0, 3.0, TileMode::Mirror)),
            2,
        ),
        (
            "blur_tile_decal",
            RenderEffectChain::new().then(RenderEffect::blur_radius(5.0, 3.0, TileMode::Decal)),
            2,
        ),
        (
            "blur_mask_normal_radius",
            RenderEffectChain::new().then(RenderEffect::blur_mask_radius(BlurStyle::Normal, 4.0)),
            2,
        ),
        (
            "fractional_offset",
            RenderEffectChain::new().then(RenderEffect::Offset { dx: 2.5, dy: -1.25 }),
            2,
        ),
        (
            "compose_blur_then_lighting",
            RenderEffectChain::new().then(RenderEffect::compose(
                RenderEffect::ColorFilter(ColorFilter::Lighting {
                    mul: [0.8, 1.0, 0.6],
                    add: [0.05, 0.0, 0.1],
                }),
                RenderEffect::Blur { sigma_x: 2.0, sigma_y: 2.0, tile: TileMode::Decal },
            )),
            3,
        ),
        (
            "blend_two_branches_screen",
            RenderEffectChain::new().then(RenderEffect::blend(
                RenderEffectChain::new()
                    .then(RenderEffect::blur_mask(BlurStyle::Outer, 3.0))
                    .then(RenderEffect::Offset { dx: -2.0, dy: 2.0 }),
                RenderEffectChain::new()
                    .then(RenderEffect::Offset { dx: 3.0, dy: -2.0 })
                    .then(RenderEffect::ColorFilter(ColorFilter::Matrix(ColorMatrix::hue_rotate(1.0)))),
                BlendMode::Screen,
            )),
            4,
        ),
        (
            "android_blur_offset_color_shadow_chain",
            RenderEffectChain::new()
                .then(RenderEffect::blur_radius(3.0, 2.0, TileMode::Decal))
                .then(RenderEffect::Offset { dx: 2.0, dy: 3.0 })
                .then(RenderEffect::ColorFilter(ColorFilter::Matrix(ColorMatrix::contrast(1.2))))
                .then(RenderEffect::DropShadow {
                    dx: 3.0,
                    dy: 4.0,
                    sigma_x: 2.0,
                    sigma_y: 2.0,
                    color: [0.0, 0.0, 0.0, 0.6],
                    shadow_only: false,
                })
                .clip([2.0, 2.0, 46.0, 46.0])
                .alpha(0.75),
            5,
        ),
    ];

    for (name, chain, tol) in &cases {
        pass.begin_frame();
        let mut encoder = device.create_command_encoder(&Default::default());
        let ok = pass.encode_chain(
            &device,
            &queue,
            &mut encoder,
            &mut pool,
            &src_view,
            &target.view,
            OFFSCREEN_FORMAT,
            [w, h],
            chain,
            true,
        );
        assert!(ok, "{name}: encode_chain returned false");
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        let gpu = target.read(&device);
        let cpu = chain.apply_rgba_premul_u8(&src, w, h, true);
        let diff = max_diff(&gpu, &cpu);
        assert!(diff <= *tol, "{name}: max GPU/CPU diff {diff} > {tol}");
    }

    // Verify in-place execution (both single-pass and multi-pass with aux preservation).
    let in_place_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("render effect in-place"),
        size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING
            | rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let in_place_view = in_place_tex.create_view(&Default::default());
    for (name, chain, tol) in [&cases[5], &cases[8]] {
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: &in_place_tex,
                mip_level: 0,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            &src,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        pass.begin_frame();
        let mut encoder = device.create_command_encoder(&Default::default());
        assert!(pass.encode_chain_in_place(
            &device,
            &queue,
            &mut encoder,
            &mut pool,
            &in_place_view,
            OFFSCREEN_FORMAT,
            [w, h],
            chain,
            true,
        ));
        // Copy out to `target` via a no-op out-of-place chain for readback.
        assert!(pass.encode_chain(
            &device,
            &queue,
            &mut encoder,
            &mut pool,
            &in_place_view,
            &target.view,
            OFFSCREEN_FORMAT,
            [w, h],
            &RenderEffectChain::new(),
            true,
        ));
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        let gpu = target.read(&device);
        let cpu = chain.apply_rgba_premul_u8(&src, w, h, true);
        let diff = max_diff(&gpu, &cpu);
        assert!(diff <= *tol, "in_place {name}: max GPU/CPU diff {diff} > {tol}");
    }

    pass.release();
    pool.release();
    assert_eq!(pass.aux_bytes(), 0);
}

#[cfg(feature = "sksl")]
#[test]
fn render_effect_wgsl_parses_and_validates() {
    let src = [crate::paint_shader::wgsl::COMMON_WGSL, "\n", super::wgsl::BODY_WGSL].concat();
    rune_wgsl::parse_and_validate(&src)
        .unwrap_or_else(|err| panic!("render effect WGSL failed validation: {err}"));
}
