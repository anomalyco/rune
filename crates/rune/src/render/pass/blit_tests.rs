use super::{
    BackdropBlit, BackdropCopyMode, BackdropCopyPath, CopyPlan, OFFSET_BIAS, backdrop_copy_path,
    blit_load_op, pack_texel_offset, plan_copy, supports_render_pass_blit, texel_offset,
    unpack_texel_offset,
};
use super::super::{ActivePass, CopyRect, clamp_copy_rect};
use super::super::super::*;

fn supports_first_instance(gpu: &Gpu) -> bool {
    gpu.adapter
        .get_downlevel_capabilities()
        .flags
        .contains(rune_gpu::DownlevelFlags::BASE_VERTEX)
}

fn force_backdrop_mode(renderer: &mut Renderer, device: &rune_gpu::Device, prefer_blit: bool) {
    for bd in &mut renderer.backdrops {
        bd.last_copy.clear();
        bd.copy = if prefer_blit {
            BackdropCopyMode::PreferBlit(BackdropBlit::new(device, bd.format))
        } else {
            BackdropCopyMode::CopyTexture
        };
    }
}

fn last_copy_for(renderer: &Renderer, format: rune_gpu::TextureFormat) -> Option<BackdropCopyPath> {
    renderer.backdrops.iter().find(|b| b.format == format)?.last_copy.get()
}

#[test]
fn backdrop_copy_path_prefers_render_pass_blit_on_metal_when_sampleable() {
    use rune_gpu::{Backend, TextureUsages as U};

    let ra = U::RENDER_ATTACHMENT;
    let copy_only = ra | U::COPY_SRC;
    let sample_only = ra | U::TEXTURE_BINDING;
    let both = ra | U::COPY_SRC | U::TEXTURE_BINDING;

    // Metal prefers the exact-texel textureLoad render pass whenever TEXTURE_BINDING is present
    // and the pipeline is ready, avoiding MTLBlitCommandEncoder (#4136, #4145).
    assert_eq!(backdrop_copy_path(both, Backend::Metal, true), Some(BackdropCopyPath::RenderPassBlit));
    assert_eq!(backdrop_copy_path(sample_only, Backend::Metal, true), Some(BackdropCopyPath::RenderPassBlit));
    // Metal falls back cleanly to copy_texture_to_texture when only COPY_SRC is exposed
    // (for example Offscreen targets, wgpu-hal Metal drawables, or CAMetalLayer with COPY_SRC).
    assert_eq!(backdrop_copy_path(copy_only, Backend::Metal, true), Some(BackdropCopyPath::CopyTexture));
    // If blit pipeline is unavailable (multisampled or non-float), fall back to COPY_SRC only.
    assert_eq!(backdrop_copy_path(both, Backend::Metal, false), Some(BackdropCopyPath::CopyTexture));
    assert_eq!(backdrop_copy_path(copy_only, Backend::Metal, false), Some(BackdropCopyPath::CopyTexture));
    assert_eq!(backdrop_copy_path(sample_only, Backend::Metal, false), None);
    // framebufferOnly = YES (RENDER_ATTACHMENT alone) cannot split on any backend.
    assert_eq!(backdrop_copy_path(ra, Backend::Metal, true), None);
    assert_eq!(backdrop_copy_path(U::empty(), Backend::Metal, true), None);

    // All non-Metal backends keep direct copy_texture_to_texture gated strictly on COPY_SRC.
    for backend in [Backend::Dx12, Backend::Vulkan, Backend::Gl, Backend::BrowserWebGpu, Backend::Noop] {
        for blit_ready in [false, true] {
            assert_eq!(backdrop_copy_path(both, backend, blit_ready), Some(BackdropCopyPath::CopyTexture), "{backend:?}");
            assert_eq!(backdrop_copy_path(copy_only, backend, blit_ready), Some(BackdropCopyPath::CopyTexture), "{backend:?}");
            assert_eq!(backdrop_copy_path(sample_only, backend, blit_ready), None, "{backend:?}");
            assert_eq!(backdrop_copy_path(ra, backend, blit_ready), None, "{backend:?}");
        }
    }
}

#[test]
fn supports_render_pass_blit_accepts_float_and_rejects_integer_and_depth_formats() {
    for fmt in [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::Rgba16Float,
        rune_gpu::TextureFormat::Rgb10a2Unorm,
    ] {
        assert!(supports_render_pass_blit(fmt), "{fmt:?} should support float textureLoad");
    }
    for fmt in [
        rune_gpu::TextureFormat::Rgba8Uint,
        rune_gpu::TextureFormat::Rgba8Sint,
        rune_gpu::TextureFormat::Depth32Float,
        rune_gpu::TextureFormat::Stencil8,
    ] {
        assert!(!supports_render_pass_blit(fmt), "{fmt:?} must not use float textureLoad");
    }
}

#[test]
fn texel_offset_and_pack_round_trip_and_reject_overflow() {
    let samples = [
        (0, 0),
        (1, 0),
        (0, 1),
        (-1, -1),
        (24, -18),
        (-15, 25),
        (-16_383, 16_383),
        (16_383, -16_383),
        (-OFFSET_BIAS, -OFFSET_BIAS),
        (-OFFSET_BIAS, OFFSET_BIAS - 1),
        (OFFSET_BIAS - 1, -OFFSET_BIAS),
        (OFFSET_BIAS - 1, OFFSET_BIAS - 2),
        (OFFSET_BIAS - 2, OFFSET_BIAS - 1),
    ];
    for (dx, dy) in samples {
        let packed = pack_texel_offset(dx, dy).unwrap_or_else(|| panic!("({dx}, {dy}) should pack"));
        assert!(packed.checked_add(1).is_some(), "({dx}, {dy}) draw range must not overflow u32");
        assert_eq!(unpack_texel_offset(packed), [dx, dy], "round-trip for ({dx}, {dy})");
    }

    // (32767, 32767) packs to u32::MAX, so packed..packed+1 would wrap; must return None.
    assert_eq!(pack_texel_offset(OFFSET_BIAS - 1, OFFSET_BIAS - 1), None);
    // Anything outside [-32768, 32767] must return None.
    for bad in [
        (-OFFSET_BIAS - 1, 0),
        (OFFSET_BIAS, 0),
        (0, -OFFSET_BIAS - 1),
        (0, OFFSET_BIAS),
        (i32::MIN, 0),
        (0, i32::MAX),
    ] {
        assert_eq!(pack_texel_offset(bad.0, bad.1), None, "expected None for {bad:?}");
    }

    // Extreme u32 deltas outside i32 fail cleanly without wraparound.
    let huge = CopyRect { src_x: u32::MAX, src_y: 0, dst_x: 0, dst_y: 0, w: 1, h: 1 };
    assert_eq!(texel_offset(huge), None);
    assert_eq!(huge.pack_offset(), None);

    // Every clamped rect in a single split shares the exact same (bd_origin - origin.ceil()) offset.
    let origin = [40.0, 50.0];
    let src_size = [200, 200];
    let bd_origin = [64, 32];
    let bd_size = [128, 128];
    let rects = [[70.0, 60.0, 110.0, 90.0], [120.0, 100.0, 180.0, 140.0]];
    let c0 = clamp_copy_rect(rects[0], origin, src_size, bd_origin, bd_size).unwrap();
    let c1 = clamp_copy_rect(rects[1], origin, src_size, bd_origin, bd_size).unwrap();
    assert_eq!(texel_offset(c0), Some([24, -18]));
    assert_eq!(texel_offset(c1), Some([24, -18]));
    assert_eq!(texel_offset(c0.union(c1)), Some([24, -18]));
}

#[test]
fn blit_load_op_and_plan_copy_semantics() {
    assert!(matches!(blit_load_op(true, false), rune_gpu::LoadOp::Clear(_)));
    assert!(matches!(blit_load_op(true, true), rune_gpu::LoadOp::Clear(_)));
    assert!(matches!(blit_load_op(false, true), rune_gpu::LoadOp::Clear(_)));
    assert!(matches!(blit_load_op(false, false), rune_gpu::LoadOp::Load));

    // Full copy with negative origin clips source top-left.
    assert_eq!(
        plan_copy(None, [-10.0, -20.0], [100, 100], [0, 0], [80, 80]),
        CopyPlan::Single(CopyRect { src_x: 10, src_y: 20, dst_x: 0, dst_y: 0, w: 80, h: 80 }),
    );
    // Full copy with positive origin shifts destination top-left.
    assert_eq!(
        plan_copy(None, [15.0, 25.0], [40, 30], [0, 0], [128, 128]),
        CopyPlan::Single(CopyRect { src_x: 0, src_y: 0, dst_x: 15, dst_y: 25, w: 40, h: 30 }),
    );
    // Completely off-target full copy yields Empty.
    assert_eq!(plan_copy(None, [200.0, 0.0], [40, 30], [0, 0], [128, 128]), CopyPlan::Empty);

    // Compact pair merges into Single union (union area <= 2 * sum_area).
    let close = [[10.0, 10.0, 30.0, 30.0], [30.0, 10.0, 50.0, 30.0]];
    assert_eq!(
        plan_copy(Some(&close), [0.0, 0.0], [128, 128], [0, 0], [128, 128]),
        CopyPlan::Single(CopyRect { src_x: 10, src_y: 10, dst_x: 10, dst_y: 10, w: 40, h: 20 }),
    );
    // Far-apart corners stay Many (union area 128*128 > 2 * (8*8 + 8*8)).
    let far = [[0.0, 0.0, 8.0, 8.0], [120.0, 120.0, 128.0, 128.0]];
    assert!(matches!(
        plan_copy(Some(&far), [0.0, 0.0], [128, 128], [0, 0], [128, 128]),
        CopyPlan::Many(_),
    ));
}

#[allow(clippy::too_many_arguments)]
fn run_split_case(
    gpu: &Gpu,
    tex_format: rune_gpu::TextureFormat,
    view_format: rune_gpu::TextureFormat,
    src_size: [u32; 2],
    bd_origin: [u32; 2],
    bd_size: [u32; 2],
    origin: [f32; 2],
    in_layer: bool,
    copy: Option<&[[f32; 4]]>,
    seed_sentinel: rune_gpu::Color,
    prefer_blit: bool,
    src_data: &[u8],
) -> (Vec<u8>, Option<BackdropCopyPath>) {
    let device = &gpu.device;
    let queue = &gpu.queue;
    let view_formats = if view_format != tex_format { &[view_format][..] } else { &[] };
    let src_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("backdrop blit test src"),
        size: rune_gpu::Extent3d { width: src_size[0], height: src_size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: tex_format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats,
    });
    let bpp = tex_format.block_copy_size(None).expect("bpp");
    queue.write_texture(
        src_tex.as_image_copy(),
        src_data,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(src_size[0] * bpp), rows_per_image: None },
        rune_gpu::Extent3d { width: src_size[0], height: src_size[1], depth_or_array_layers: 1 },
    );
    let src_view = src_tex.create_view(&rune_gpu::TextureViewDescriptor {
        format: (view_format != tex_format).then_some(view_format),
        ..Default::default()
    });

    let mut renderer = Renderer::new(device, view_format);
    renderer.ensure_backdrop(device, view_format, bd_origin, bd_size);
    force_backdrop_mode(&mut renderer, device, prefer_blit);

    let readback = rune_staging::Readback::new(device, "backdrop blit readback", bd_size[0], bd_size[1], bpp);
    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    // Seed the backdrop texture with a sentinel color so partial LoadOp::Load and in_layer Clear
    // behavior are both verified byte-for-byte against copy_texture_to_texture.
    {
        let bd_view = &renderer.backdrops.iter().find(|b| b.format == view_format).unwrap().view;
        let _seed = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("seed sentinel"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: bd_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(seed_sentinel), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let pass = encoder
        .begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("active"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &src_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    let mut active = ActivePass::owned(pass, &mut encoder, &src_view);
    let split = active.split(&renderer, view_format, origin, src_size, in_layer, copy, |enc, bd| {
        readback.copy_from(enc, &bd.texture);
    });
    assert!(split.is_some(), "expected split to succeed");
    drop(active);
    queue.submit([encoder.finish()]);
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_none(), "validation error for {tex_format:?}/{view_format:?}: {err:?}");
    let path = last_copy_for(&renderer, view_format);
    (readback.read(device), path)
}

fn pattern_bytes(format: rune_gpu::TextureFormat, w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm
        | rune_gpu::TextureFormat::Bgra8Unorm
        | rune_gpu::TextureFormat::Rgba8UnormSrgb
        | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            out.reserve((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let idx = y * w + x;
                    out.push((idx & 0xff) as u8);
                    out.push(((x * 7 + y * 13) & 0xff) as u8);
                    out.push(((255 - (idx & 0xff)) ^ 0x5a) as u8);
                    out.push(((x * 3 + y * 5 + 17) & 0xff) as u8);
                }
            }
        }
        rune_gpu::TextureFormat::Rgba16Float => {
            out.reserve((w * h * 8) as usize);
            for y in 0..h {
                for x in 0..w {
                    // Mix negative, in-gamut, and > 1.0 extended HDR values.
                    let r = -0.35 + (x as f32 / w as f32) * 2.5;
                    let g = (y as f32 / h as f32) * 1.75;
                    let b = 4.0 - ((x + y) as f32 / (w + h) as f32) * 4.5;
                    let a = 0.25 + ((x ^ y) & 7) as f32 * 0.1;
                    for c in [r, g, b, a] {
                        out.extend_from_slice(&half_bits(c).to_le_bytes());
                    }
                }
            }
        }
        other => panic!("unsupported test format {other:?}"),
    }
    out
}

fn half_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x7f_ffff;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((exp as u16) << 10) | ((mant >> 13) as u16)
    }
}

#[test]
fn gpu_backdrop_blit_matches_copy_texture_byte_for_byte_across_formats() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !supports_first_instance(&gpu) { return; }
    let sentinel = rune_gpu::Color { r: 0.2, g: 0.4, b: 0.6, a: 0.8 };
    let disjoint = [[4.0, 6.0, 14.0, 16.0], [50.0, 44.0, 62.0, 58.0]];
    let shifted_pair = [[70.0, 60.0, 96.0, 82.0], [100.0, 62.0, 118.0, 86.0]];

    for format in [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::Rgba16Float,
    ] {
        let src_data = pattern_bytes(format, 64, 64);
        let cases: &[(&str, [u32; 2], [u32; 2], [f32; 2], bool, Option<&[[f32; 4]]>)] = &[
            ("full_exact", [0, 0], [64, 64], [0.0, 0.0], false, None),
            ("full_neg_origin", [0, 0], [48, 40], [-11.0, -17.0], false, None),
            ("full_pos_origin_in_layer", [0, 0], [80, 72], [13.0, 7.0], true, None),
            ("partial_preserves_sentinel", [0, 0], [64, 64], [0.0, 0.0], false, Some(&[[8.0, 12.0, 36.0, 34.0]])),
            ("disjoint_many_rects", [0, 0], [64, 64], [0.0, 0.0], false, Some(&disjoint)),
            ("disjoint_many_in_layer", [0, 0], [64, 64], [0.0, 0.0], true, Some(&disjoint)),
            ("shifted_layer_union", [64, 32], [64, 64], [56.0, 44.0], true, Some(&shifted_pair)),
            ("empty_in_layer_clears", [0, 0], [32, 32], [200.0, 200.0], true, None),
        ];
        for &(name, bd_origin, bd_size, origin, in_layer, copy) in cases {
            let (blit_px, blit_path) = run_split_case(
                &gpu, format, format, [64, 64], bd_origin, bd_size, origin, in_layer, copy, sentinel, true, &src_data,
            );
            let (copy_px, copy_path) = run_split_case(
                &gpu, format, format, [64, 64], bd_origin, bd_size, origin, in_layer, copy, sentinel, false, &src_data,
            );
            assert_eq!(blit_path, Some(BackdropCopyPath::RenderPassBlit), "{format:?}/{name}");
            assert_eq!(copy_path, Some(BackdropCopyPath::CopyTexture), "{format:?}/{name}");
            assert_eq!(blit_px, copy_px, "{format:?}/{name}: render-pass blit must match copy_texture_to_texture byte-for-byte");
        }
    }
}

#[test]
fn gpu_backdrop_blit_mixed_srgb_texture_and_unorm_view_matches_copy() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !supports_first_instance(&gpu) { return; }
    let src_data = pattern_bytes(OFFSCREEN_FORMAT, 64, 48);
    let sentinel = rune_gpu::Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
    let (blit_px, blit_path) = run_split_case(
        &gpu,
        OFFSCREEN_FORMAT_LINEAR,
        OFFSCREEN_FORMAT,
        [64, 48],
        [0, 0],
        [64, 48],
        [-5.0, -3.0],
        false,
        Some(&[[6.0, 4.0, 50.0, 38.0]]),
        sentinel,
        true,
        &src_data,
    );
    let (copy_px, copy_path) = run_split_case(
        &gpu,
        OFFSCREEN_FORMAT_LINEAR,
        OFFSCREEN_FORMAT,
        [64, 48],
        [0, 0],
        [64, 48],
        [-5.0, -3.0],
        false,
        Some(&[[6.0, 4.0, 50.0, 38.0]]),
        sentinel,
        false,
        &src_data,
    );
    assert_eq!(blit_path, Some(BackdropCopyPath::RenderPassBlit));
    assert_eq!(copy_path, Some(BackdropCopyPath::CopyTexture));
    assert_eq!(blit_px, copy_px, "mixed sRGB-texture / unorm-view blit must copy raw texels identically");
}

#[test]
fn gpu_backdrop_blit_shares_cached_pipeline_and_handles_restricted_view_usage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !supports_first_instance(&gpu) { return; }
    let (device, queue) = (&gpu.device, &gpu.queue);

    // Two BackdropBlit instances on the same device share the DevicePipelineCache entry.
    let first = BackdropBlit::new(device, OFFSCREEN_FORMAT);
    let second = BackdropBlit::new(device, OFFSCREEN_FORMAT);
    assert_eq!(first.pipeline, second.pipeline);
    assert_eq!(first.layout, second.layout);
    if let Some(cache) = super::super::super::pipelines::cache::for_device(device) {
        assert!(cache.get_backdrop_blit_base().is_some());
        assert!(cache.get_backdrop_blit(OFFSCREEN_FORMAT).is_some());
    }

    // Caller supplies a TextureView restricted to RENDER_ATTACHMENT on a sampleable texture.
    let src_data = pattern_bytes(OFFSCREEN_FORMAT, 32, 32);
    let src_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("restricted view src"),
        size: rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    queue.write_texture(
        src_tex.as_image_copy(),
        &src_data,
        rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32 * 4), rows_per_image: None },
        rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
    );
    let restricted_view = src_tex.create_view(&rune_gpu::TextureViewDescriptor {
        usage: Some(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        ..Default::default()
    });
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.ensure_backdrop(device, OFFSCREEN_FORMAT, [0, 0], [32, 32]);
    force_backdrop_mode(&mut renderer, device, true);
    let readback = rune_staging::Readback::new(device, "restricted view readback", 32, 32, 4);
    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    let pass = encoder
        .begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("active"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &restricted_view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    let mut active = ActivePass::owned(pass, &mut encoder, &restricted_view);
    assert!(active.split(&renderer, OFFSCREEN_FORMAT, [0.0, 0.0], [32, 32], false, None, |enc, bd| {
        readback.copy_from(enc, &bd.texture);
    }).is_some());
    drop(active);
    queue.submit([encoder.finish()]);
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_none(), "restricted RENDER_ATTACHMENT view must blit via transient D2 view: {err:?}");
    assert_eq!(last_copy_for(&renderer, OFFSCREEN_FORMAT), Some(BackdropCopyPath::RenderPassBlit));
    assert_eq!(readback.read(device), src_data);
}

#[test]
fn gpu_backdrop_blur_render_pass_blit_matches_copy_and_falls_back_without_texture_binding() {
    let Some(gpu) = Gpu::test_headless() else { return };
    if !supports_first_instance(&gpu) { return; }
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (160u32, 96u32);
    let view = |_: &(), _: &mut crate::Cx<()>| {
        crate::el()
            .w_full()
            .h_full()
            .fill(crate::Color { r: 0.1, g: 0.15, b: 0.25, a: 1.0 })
            .child(crate::el().absolute(8.0, 8.0).size(60.0, 80.0).fill(crate::Color { r: 0.9, g: 0.25, b: 0.15, a: 1.0 }))
            .child(crate::el().absolute(92.0, 8.0).size(60.0, 80.0).fill(crate::Color { r: 0.15, g: 0.85, b: 0.35, a: 1.0 }))
            // Two disjoint sibling backdrop blurs (batched into one split with Many or Single copy).
            .child(
                crate::el()
                    .absolute(16.0, 16.0)
                    .size(44.0, 36.0)
                    .fill(crate::Color { r: 1.0, g: 1.0, b: 1.0, a: 0.18 })
                    .backdrop_blur(6.0),
            )
            .child(
                crate::el()
                    .absolute(100.0, 42.0)
                    .size(44.0, 36.0)
                    .fill(crate::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.2 })
                    .backdrop_blur(6.0),
            )
            // Isolated opacity layer with its own backdrop blur (tests in_layer = true).
            .child(
                crate::el()
                    .absolute(52.0, 20.0)
                    .size(56.0, 56.0)
                    .opacity(0.85)
                    .child(crate::el().w_full().h_full().fill(crate::Color { r: 0.8, g: 0.7, b: 0.1, a: 0.9 }))
                    .child(
                        crate::el()
                            .absolute(8.0, 8.0)
                            .size(40.0, 40.0)
                            .fill(crate::Color { r: 0.2, g: 0.2, b: 0.8, a: 0.25 })
                            .backdrop_blur(4.0),
                    ),
            )
    };

    let render = |usage: rune_gpu::TextureUsages, prefer_blit: bool, can_readback: bool| -> (Option<Vec<u8>>, Option<BackdropCopyPath>) {
        let mut rt = crate::Runtime::new((), view, (size.0 as f32, size.1 as f32), crate::Env::new(true, 1.0));
        rt.frame(0.0);
        let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        renderer.prepare_ui(device, queue, &mut rt.text.atlas, &rt.instances, size);
        force_backdrop_mode(&mut renderer, device, prefer_blit);

        let target = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("blur blit target"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage,
            view_formats: &[],
        });
        let target_view = target.create_view(&Default::default());
        let readback = can_readback.then(|| rune_staging::Readback::new(device, "blur blit readback", size.0, size.1, 4));
        let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target_view, rt.clear_color());
        if let Some(rb) = &readback {
            rb.copy_from(&mut encoder, &target);
        }
        renderer.submit(queue, encoder);
        let err = rune_core::task::block_on(scope.pop());
        assert!(err.is_none(), "validation error (usage={usage:?}, prefer_blit={prefer_blit}): {err:?}");
        let px = readback.map(|rb| rb.read(device));
        (px, last_copy_for(&renderer, OFFSCREEN_FORMAT))
    };

    use rune_gpu::TextureUsages as U;
    let (copy_px, copy_path) = render(U::RENDER_ATTACHMENT | U::COPY_SRC | U::TEXTURE_BINDING, false, true);
    let (blit_px, blit_path) = render(U::RENDER_ATTACHMENT | U::COPY_SRC | U::TEXTURE_BINDING, true, true);
    assert_eq!(copy_path, Some(BackdropCopyPath::CopyTexture));
    assert_eq!(blit_path, Some(BackdropCopyPath::RenderPassBlit));
    assert_eq!(blit_px, copy_px, "backdrop_blur with RenderPassBlit must match CopyTexture byte-for-byte");

    // TEXTURE_BINDING without COPY_SRC still splits cleanly via RenderPassBlit (no validation error).
    let (_, sample_only_path) = render(U::RENDER_ATTACHMENT | U::TEXTURE_BINDING, true, false);
    assert_eq!(sample_only_path, Some(BackdropCopyPath::RenderPassBlit));

    // COPY_SRC without TEXTURE_BINDING (Offscreen / current CAMetalLayer) falls back to CopyTexture.
    let (fallback_px, fallback_path) = render(U::RENDER_ATTACHMENT | U::COPY_SRC, true, true);
    assert_eq!(fallback_path, Some(BackdropCopyPath::CopyTexture));
    assert_eq!(fallback_px, copy_px, "fallback CopyTexture must match reference byte-for-byte");

    // Resize retains PreferBlit mode without rebuilding to CopyTexture.
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.ensure_backdrop(device, OFFSCREEN_FORMAT, [0, 0], [64, 64]);
    force_backdrop_mode(&mut renderer, device, true);
    renderer.ensure_backdrop(device, OFFSCREEN_FORMAT, [0, 0], [128, 128]);
    assert!(matches!(renderer.backdrops[0].copy, BackdropCopyMode::PreferBlit(_)));
}
