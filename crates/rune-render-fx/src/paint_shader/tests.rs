//! GPU-vs-CPU parity tests for `PaintShaderPass`.

#![forbid(unsafe_code)]

use rune_core::{BlendMode, ColorMatrix};
use rune_paint::{
    ColorFilter, GradientInterpolation, GradientKind, GradientStop, LocalMatrix, PaintShader,
    ShaderImage, ShaderSampling, TileMode,
};

use super::{GpuShaderImage, PaintShaderPass};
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
            label: Some("paint-shader-test"),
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
        label: Some("test image"),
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
fn gpu_paint_shaders_and_color_filters_match_cpu() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let (w, h) = (32u32, 32u32);
    let img_px = [
        255u8, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 200, 100, 50, 200,
    ];
    let cpu_img = ShaderImage::new(2, 2, &img_px).unwrap();
    let (_img_tex, img_view) = upload_rgba(&device, &queue, 2, 2, &img_px);
    let gpu_img = GpuShaderImage { view: &img_view, size: [2, 2] };

    let stops = vec![
        GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
        GradientStop::new(0.5, [0.0, 1.0, 0.0, 0.5]),
        GradientStop::new(1.0, [0.0, 0.0, 1.0, 1.0]),
    ];

    let cases: [(&str, PaintShader, u8); 6] = [
        (
            "image_decal_rotated",
            PaintShader::Image {
                image: 0,
                tile_x: TileMode::Decal,
                tile_y: TileMode::Mirror,
                sampling: ShaderSampling::Linear,
                local_matrix: LocalMatrix::scale(6.0, 6.0)
                    .then(LocalMatrix::rotate(0.4))
                    .then(LocalMatrix::translate(10.0, 8.0)),
            },
            2,
        ),
        (
            "image_repeat_nearest",
            PaintShader::Image {
                image: 0,
                tile_x: TileMode::Repeat,
                tile_y: TileMode::Clamp,
                sampling: ShaderSampling::Nearest,
                local_matrix: LocalMatrix::scale(3.0, 3.0).then(LocalMatrix::translate(4.0, 6.0)),
            },
            1,
        ),
        (
            "linear_unpremul_mirror",
            PaintShader::Gradient {
                kind: GradientKind::Linear { start: [4.0, 4.0], end: [20.0, 16.0] },
                stops: stops.clone(),
                tile: TileMode::Mirror,
                interpolation: GradientInterpolation::Unpremul,
                local_matrix: LocalMatrix::IDENTITY,
            },
            2,
        ),
        (
            "two_point_conical_premul",
            PaintShader::Gradient {
                kind: GradientKind::TwoPointConical {
                    start: [10.0, 16.0],
                    start_radius: 3.0,
                    end: [20.0, 16.0],
                    end_radius: 14.0,
                },
                stops: stops.clone(),
                tile: TileMode::Decal,
                interpolation: GradientInterpolation::Premul,
                local_matrix: LocalMatrix::IDENTITY,
            },
            2,
        ),
        (
            "sweep_gradient",
            PaintShader::Gradient {
                kind: GradientKind::Sweep {
                    center: [16.0, 16.0],
                    start_angle_deg: 30.0,
                    end_angle_deg: 300.0,
                },
                stops: stops.clone(),
                tile: TileMode::Clamp,
                interpolation: GradientInterpolation::Unpremul,
                local_matrix: LocalMatrix::IDENTITY,
            },
            2,
        ),
        (
            "compose_with_color_filter",
            PaintShader::WithColorFilter {
                shader: Box::new(PaintShader::Compose {
                    dst: Box::new(PaintShader::Gradient {
                        kind: GradientKind::Radial { center: [16.0, 16.0], radius: 16.0 },
                        stops,
                        tile: TileMode::Clamp,
                        interpolation: GradientInterpolation::Premul,
                        local_matrix: LocalMatrix::IDENTITY,
                    }),
                    src: Box::new(PaintShader::Color([0.2, 0.4, 0.1, 0.5])),
                    mode: BlendMode::Screen,
                }),
                filter: ColorFilter::Lighting { mul: [0.8, 1.0, 0.5], add: [0.05, 0.0, 0.1] }
                    .then(ColorFilter::Matrix(ColorMatrix::saturate(1.2))),
            },
            4,
        ),
    ];

    let mut pass = PaintShaderPass::new();
    let target = Offscreen::new(&device, w, h);
    for (name, shader, tol) in &cases {
        pass.begin_frame();
        let mut encoder = device.create_command_encoder(&Default::default());
        let ok = pass.encode_shader(
            &device,
            &queue,
            &mut encoder,
            shader,
            &[gpu_img],
            &target.view,
            OFFSCREEN_FORMAT,
            [w, h],
            [0.0, 0.0],
            true,
        );
        assert!(ok, "{name}: encode_shader returned false");
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        let gpu = target.read(&device);
        let mut cpu = vec![0u8; (w * h * 4) as usize];
        shader.rasterize_rgba_premul(w, h, [0.0, 0.0], &[cpu_img], true, &mut cpu);
        let diff = max_diff(&gpu, &cpu);
        assert!(diff <= *tol, "{name}: max GPU/CPU diff {diff} > {tol}");
    }
    pass.release();
    assert_eq!(pass.scratch_bytes(), 0);
}

#[test]
fn gpu_conformance_all_shader_kinds_tile_modes_and_perspective() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let (w, h) = (24u32, 24u32);
    let img_px = [
        255u8, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 180, 90, 40, 200,
    ];
    let cpu_img = ShaderImage::new(2, 2, &img_px).unwrap();
    let (_img_tex, img_view) = upload_rgba(&device, &queue, 2, 2, &img_px);
    let gpu_img = GpuShaderImage { view: &img_view, size: [2, 2] };

    let hard_stops = vec![
        GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
        GradientStop::new(0.5, [1.0, 1.0, 0.0, 1.0]),
        GradientStop::new(0.5, [0.0, 0.0, 1.0, 1.0]),
        GradientStop::new(1.0, [0.0, 1.0, 1.0, 0.5]),
    ];
    let persp = LocalMatrix::from_array([
        6.0, 0.8, 4.0,
        -0.5, 5.5, 3.0,
        0.02, 0.01, 1.0,
    ]);

    let mut cases: Vec<(String, PaintShader, u8)> = vec![
        ("solid_color".into(), PaintShader::Color([0.3, 0.5, 0.2, 0.75]), 1),
        (
            "image_perspective_3x3".into(),
            PaintShader::Image {
                image: 0,
                tile_x: TileMode::Repeat,
                tile_y: TileMode::Mirror,
                sampling: ShaderSampling::Linear,
                local_matrix: persp,
            },
            2,
        ),
        (
            "radial_repeat_premul".into(),
            PaintShader::Gradient {
                kind: GradientKind::Radial { center: [12.0, 12.0], radius: 7.0 },
                stops: hard_stops.clone(),
                tile: TileMode::Repeat,
                interpolation: GradientInterpolation::Premul,
                local_matrix: LocalMatrix::scale(1.2, 0.8),
            },
            2,
        ),
        (
            "linear_hard_stops_decal".into(),
            PaintShader::Gradient {
                kind: GradientKind::Linear { start: [2.0, 0.0], end: [22.0, 0.0] },
                stops: hard_stops.clone(),
                tile: TileMode::Decal,
                interpolation: GradientInterpolation::Unpremul,
                local_matrix: LocalMatrix::IDENTITY,
            },
            2,
        ),
        (
            "conical_tangent_degenerate".into(),
            PaintShader::Gradient {
                kind: GradientKind::TwoPointConical {
                    start: [6.0, 12.0],
                    start_radius: 0.0,
                    end: [16.0, 12.0],
                    end_radius: 10.0,
                },
                stops: vec![
                    GradientStop::new(0.0, [1.0, 0.2, 0.0, 1.0]),
                    GradientStop::new(1.0, [0.0, 0.5, 1.0, 1.0]),
                ],
                tile: TileMode::Clamp,
                interpolation: GradientInterpolation::Unpremul,
                local_matrix: LocalMatrix::IDENTITY,
            },
            2,
        ),
        (
            "sweep_mirror_local_matrix".into(),
            PaintShader::Gradient {
                kind: GradientKind::Sweep {
                    center: [0.0, 0.0],
                    start_angle_deg: 0.0,
                    end_angle_deg: 180.0,
                },
                stops: vec![
                    GradientStop::new(0.0, [0.9, 0.1, 0.2, 1.0]),
                    GradientStop::new(1.0, [0.1, 0.8, 0.4, 0.6]),
                ],
                tile: TileMode::Mirror,
                interpolation: GradientInterpolation::Premul,
                local_matrix: LocalMatrix::translate(12.0, 12.0),
            },
            2,
        ),
        (
            "with_local_matrix_singular".into(),
            PaintShader::WithLocalMatrix {
                shader: Box::new(PaintShader::Color([1.0, 0.0, 0.0, 1.0])),
                matrix: LocalMatrix::scale(0.0, 1.0),
            },
            0,
        ),
    ];
    for mode in [TileMode::Clamp, TileMode::Repeat, TileMode::Mirror, TileMode::Decal] {
        cases.push((
            format!("image_tile_{mode:?}"),
            PaintShader::Image {
                image: 0,
                tile_x: mode,
                tile_y: mode,
                sampling: ShaderSampling::Nearest,
                local_matrix: LocalMatrix::scale(4.0, 4.0).then(LocalMatrix::translate(8.0, 8.0)),
            },
            1,
        ));
    }

    let mut pass = PaintShaderPass::new();
    let target = Offscreen::new(&device, w, h);
    for (name, shader, tol) in &cases {
        pass.begin_frame();
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(
            pass.encode_shader(
                &device, &queue, &mut enc, shader, &[gpu_img], &target.view, OFFSCREEN_FORMAT, [w, h], [0.0, 0.0], true,
            ),
            "{name}: encode_shader failed"
        );
        target.copy(&mut enc);
        queue.submit([enc.finish()]);
        let gpu = target.read(&device);
        let mut cpu = vec![0u8; (w * h * 4) as usize];
        shader.rasterize_rgba_premul(w, h, [0.0, 0.0], &[cpu_img], true, &mut cpu);
        let diff = max_diff(&gpu, &cpu);
        assert!(diff <= *tol, "{name}: max GPU/CPU diff {diff} > {tol}");
    }
}

#[test]
fn gpu_conformance_all_29_blend_modes_and_color_filters() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let (w, h) = (4u32, 1u32);
    // Four premultiplied destination pixels covering opaque, translucent, dark, and transparent.
    let dst_px = [
        200u8, 120, 60, 255,
        100, 140, 40, 180,
        20, 30, 80, 255,
        0, 0, 0, 0,
    ];
    let (_dst_tex, dst_view) = upload_rgba(&device, &queue, w, h, &dst_px);
    let src_color = [0.35f32, 0.55, 0.2, 0.75];

    let mut pass = PaintShaderPass::new();
    let target = Offscreen::new(&device, w, h);

    // 1. All 29 BlendModes via `ColorFilter::Blend` and `PaintShader::Compose`.
    for mode in BlendMode::ALL {
        let filter = ColorFilter::Blend { color: src_color, mode };
        pass.begin_frame();
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(
            pass.encode_color_filter(
                &device, &queue, &mut enc, &filter, &dst_view, &target.view, OFFSCREEN_FORMAT, [w, h], true,
            ),
            "encode_color_filter failed for {mode:?}"
        );
        target.copy(&mut enc);
        queue.submit([enc.finish()]);
        let gpu = target.read(&device);
        for x in 0..w as usize {
            let d = [
                dst_px[x * 4] as f32 / 255.0,
                dst_px[x * 4 + 1] as f32 / 255.0,
                dst_px[x * 4 + 2] as f32 / 255.0,
                dst_px[x * 4 + 3] as f32 / 255.0,
            ];
            let want = filter.apply_premul(d, true);
            for ch in 0..4 {
                let wu = (want[ch].clamp(0.0, 1.0) * 255.0).round() as u8;
                let gu = gpu[x * 4 + ch];
                assert!(gu.abs_diff(wu) <= 2, "filter {mode:?} px {x} ch {ch}: got {gu}, want {wu}");
            }
        }

        let compose = PaintShader::Compose {
            dst: Box::new(PaintShader::Color([0.4, 0.55, 0.2, 0.8])),
            src: Box::new(PaintShader::Color(src_color)),
            mode,
        };
        pass.begin_frame();
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(
            pass.encode_shader(
                &device, &queue, &mut enc, &compose, &[], &target.view, OFFSCREEN_FORMAT, [1, 1], [0.0, 0.0], true,
            ),
            "encode_shader Compose failed for {mode:?}"
        );
        target.copy(&mut enc);
        queue.submit([enc.finish()]);
        let gpu_c = target.read(&device);
        let mut cpu_c = [0u8; 4];
        compose.rasterize_rgba_premul(1, 1, [0.0, 0.0], &[], true, &mut cpu_c);
        // Allow 3 LSB because intermediate `dst`/`src` scratch textures quantize to RGBA8.
        let diff = max_diff(&gpu_c[..4], &cpu_c);
        assert!(diff <= 3, "compose {mode:?}: got {:?}, want {cpu_c:?}", &gpu_c[..4]);
    }

    // 2. Standalone Matrix (with alpha bias on transparent pixel), Lighting, and 3-step Compose.
    let alpha_bias = ColorMatrix::from_rows([
        [0.5, 0.0, 0.0, 0.0, 0.2],
        [0.0, 0.5, 0.0, 0.0, 0.1],
        [0.0, 0.0, 0.5, 0.0, 0.3],
        [0.0, 0.0, 0.0, 1.0, 0.4],
    ]);
    let filters = [
        ("matrix_alpha_bias", ColorFilter::Matrix(alpha_bias), 2u8),
        ("lighting", ColorFilter::Lighting { mul: [0.6, 1.0, 0.25], add: [0.1, 0.05, 0.2] }, 2),
        (
            "compose_3_step",
            ColorFilter::Matrix(ColorMatrix::saturate(0.5))
                .then(ColorFilter::Blend { color: [0.2, 0.1, 0.4, 0.5], mode: BlendMode::Overlay })
                .then(ColorFilter::Lighting { mul: [0.9, 0.8, 1.0], add: [0.05, 0.0, 0.05] }),
            4,
        ),
    ];
    for (name, filter, tol) in &filters {
        pass.begin_frame();
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(pass.encode_color_filter(
            &device, &queue, &mut enc, filter, &dst_view, &target.view, OFFSCREEN_FORMAT, [w, h], true,
        ));
        target.copy(&mut enc);
        queue.submit([enc.finish()]);
        let gpu = target.read(&device);
        for x in 0..w as usize {
            let d = [
                dst_px[x * 4] as f32 / 255.0,
                dst_px[x * 4 + 1] as f32 / 255.0,
                dst_px[x * 4 + 2] as f32 / 255.0,
                dst_px[x * 4 + 3] as f32 / 255.0,
            ];
            let want = filter.apply_premul(d, true);
            for ch in 0..4 {
                let wu = (want[ch].clamp(0.0, 1.0) * 255.0).round() as u8;
                let gu = gpu[x * 4 + ch];
                assert!(gu.abs_diff(wu) <= *tol, "{name} px {x} ch {ch}: got {gu}, want {wu}");
            }
        }
    }
}

#[cfg(feature = "sksl")]
#[test]
fn paint_shader_wgsl_parses_and_validates() {
    let src = [super::wgsl::COMMON_WGSL, "\n", super::wgsl::BODY_WGSL].concat();
    rune_wgsl::parse_and_validate(&src)
        .unwrap_or_else(|err| panic!("paint shader WGSL failed validation: {err}"));
}
