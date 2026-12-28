//! GPU conformance tests for `RuntimeShader` / `RuntimeShaderPass` (SkSL / Android AGSL).

#![forbid(unsafe_code)]

use rune_paint::{
    GradientInterpolation, GradientKind, GradientStop, LocalMatrix, PaintShader, ShaderSampling,
    TileMode,
};

use super::{
    MAX_CACHED_PIPELINES, RuntimeShader, RuntimeShaderChild, RuntimeShaderError, RuntimeShaderPass,
    SkslOptions,
};
use crate::paint_shader::PaintShaderPass;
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
            label: Some("runtime-shader-test"),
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
        label: Some("runtime shader test image"),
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

fn render_once(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    pass: &mut RuntimeShaderPass,
    shader: &RuntimeShader,
    children: &[(&str, RuntimeShaderChild<'_>)],
    w: u32,
    h: u32,
    origin: [f32; 2],
) -> Vec<u8> {
    let target = Offscreen::new(device, w, h);
    pass.begin_frame();
    let mut encoder = device.create_command_encoder(&Default::default());
    pass.encode(device, queue, &mut encoder, shader, children, &target.view, OFFSCREEN_FORMAT, [w, h], origin)
        .expect("encode runtime shader");
    target.copy(&mut encoder);
    queue.submit([encoder.finish()]);
    target.read(device)
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[test]
fn gpu_renders_android_docs_agsl_gradient_sample() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    // Sample AGSL shader from Android's AGSL / RuntimeShader documentation
    // (resolution-normalized UV, `layout(color)` uniforms, `distance`, `mix`).
    let src = r#"
        uniform float2 resolution;
        layout(color) uniform half4 color;
        layout(color) uniform half4 color2;

        half4 main(in float2 fragCoord) {
            float2 uv = fragCoord / resolution.xy;
            float mixValue = distance(uv, vec2(0, 1));
            return mix(color, color2, clamp(mixValue, 0.0, 1.0));
        }
    "#;
    let (w, h) = (32u32, 32u32);
    let c1 = [0.9f32, 0.1, 0.2, 1.0];
    let c2 = [0.1f32, 0.6, 0.95, 1.0];
    let mut shader = RuntimeShader::compile(src).expect("compile AGSL");
    shader.set_float2("resolution", [w as f32, h as f32]).unwrap();
    shader.set_color("color", c1).unwrap();
    shader.set_color("color2", c2).unwrap();

    let mut pass = RuntimeShaderPass::new();
    let gpu = render_once(&device, &queue, &mut pass, &shader, &[], w, h, [0.0, 0.0]);
    for y in 0..h {
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let v = (y as f32 + 0.5) / h as f32;
            let t = (u * u + (v - 1.0) * (v - 1.0)).sqrt().clamp(0.0, 1.0);
            let at = ((y * w + x) * 4) as usize;
            for ch in 0..4 {
                let want = to_u8(c1[ch] + (c2[ch] - c1[ch]) * t);
                let got = gpu[at + ch];
                assert!(got.abs_diff(want) <= 1, "({x},{y}) ch {ch}: got {got}, want {want}");
            }
        }
    }

    // Also verify Android docs `COLOR_SHADER_SRC` with a 3x3 local matrix and origin.
    let mut shifted = shader.clone();
    shifted.set_local_matrix(LocalMatrix::translate(8.0, 0.0));
    let gpu_shifted = render_once(&device, &queue, &mut pass, &shifted, &[], w, h, [8.0, 0.0]);
    assert_eq!(gpu, gpu_shifted, "origin +8 with translate +8 must sample identical local coords");
    // Clones share the cached pipeline.
    assert_eq!(pass.cached_pipeline_count(), 1);
}

#[test]
fn gpu_renders_agsl_child_shader_texture_and_paint_shader() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    // 2x1 image: red at (0,0), green at (1,0).
    let px = [255u8, 0, 0, 255, 0, 255, 0, 255];
    let (_tex, view) = upload_rgba(&device, &queue, 2, 1, &px);

    let src = r#"
        uniform shader inputShader;
        uniform float2 offset;
        half4 main(float2 fragCoord) {
            half4 c = inputShader.eval(fragCoord + offset);
            return half4(c.g, c.r, c.b, c.a);
        }
    "#;
    let mut shader = RuntimeShader::compile(src).unwrap();
    shader.set_float2("offset", [0.0, 0.0]).unwrap();
    let mut pass = RuntimeShaderPass::new();

    let child_decal = RuntimeShaderChild::image(&view, [2, 1])
        .with_tile_mode(TileMode::Decal, TileMode::Clamp)
        .with_sampling(ShaderSampling::Nearest);
    let out = render_once(&device, &queue, &mut pass, &shader, &[("inputShader", child_decal)], 4, 1, [0.0, 0.0]);
    // Swapped R/G: (0,0) -> green, (1,0) -> red, (2,0) & (3,0) -> transparent (decal).
    assert_eq!(&out[0..4], &[0, 255, 0, 255]);
    assert_eq!(&out[4..8], &[255, 0, 0, 255]);
    assert_eq!(&out[8..12], &[0, 0, 0, 0]);
    assert_eq!(&out[12..16], &[0, 0, 0, 0]);

    // Repeat mode wraps (2,0) -> (0,0) and (3,0) -> (1,0).
    let child_rep = RuntimeShaderChild::image(&view, [2, 1])
        .with_tile_mode(TileMode::Repeat, TileMode::Clamp)
        .with_sampling(ShaderSampling::Nearest);
    let out_rep = render_once(&device, &queue, &mut pass, &shader, &[("inputShader", child_rep)], 4, 1, [0.0, 0.0]);
    assert_eq!(&out_rep[8..12], &[0, 255, 0, 255]);
    assert_eq!(&out_rep[12..16], &[255, 0, 0, 255]);

    // Unbound child evaluates to transparent black.
    let out_unbound = render_once(&device, &queue, &mut pass, &shader, &[], 2, 1, [0.0, 0.0]);
    assert_eq!(out_unbound, vec![0u8; 8]);

    // Compose an AGSL shader over a `PaintShader::Gradient` child.
    let grad = PaintShader::Gradient {
        kind: GradientKind::Linear { start: [0.0, 0.0], end: [8.0, 0.0] },
        stops: vec![
            GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
            GradientStop::new(1.0, [0.0, 0.0, 1.0, 1.0]),
        ],
        tile: TileMode::Clamp,
        interpolation: GradientInterpolation::Unpremul,
        local_matrix: LocalMatrix::IDENTITY,
    };
    let mut paint_pass = PaintShaderPass::new();
    let target = Offscreen::new(&device, 8, 2);
    pass.begin_frame();
    paint_pass.begin_frame();
    let mut enc = device.create_command_encoder(&Default::default());
    pass.encode_with_paint_shaders(
        &device,
        &queue,
        &mut enc,
        &shader,
        &[("inputShader", RuntimeShaderChild::Paint(&grad))],
        &mut paint_pass,
        &[],
        true,
        &target.view,
        OFFSCREEN_FORMAT,
        [8, 2],
        [0.0, 0.0],
    )
    .expect("encode with paint shader child");
    target.copy(&mut enc);
    queue.submit([enc.finish()]);
    let out_grad = target.read(&device);
    // Leftmost pixel (x=0.5/8): grad is mostly red -> swapped to mostly green.
    assert!(out_grad[1] > 220 && out_grad[0] == 0 && out_grad[3] == 255, "got {:?}", &out_grad[0..4]);
    // Rightmost pixel (x=7.5/8): grad is mostly blue -> stays mostly blue.
    let r = 7 * 4;
    assert!(out_grad[r + 2] > 220 && out_grad[r + 3] == 255, "got {:?}", &out_grad[r..r + 4]);
    assert!(pass.scratch_bytes() > 0);
    pass.release();
    assert_eq!(pass.scratch_bytes(), 0);
}

#[test]
fn gpu_agsl_builtins_matrices_loops_and_bounded_guard() {
    let Some((device, queue)) = test_gpu() else { return };
    if !crate::layers::filter::can_compile_runtime_wgsl(&device) {
        return;
    }
    let src = r#"
        uniform float2x2 uMat;
        uniform int uSteps;
        uniform bool uUseLinear;

        half4 main(float2 fragCoord) {
            // mod(-0.25, 1.0) == 0.75 (GLSL/SkSL floor-mod, not truncated -0.25).
            float m = mod(-0.25, 1.0);
            // Column-major uMat = [0.5, 0.0, 0.0, 0.25] * (1, 1) = (0.5, 0.25).
            float2 mv = uMat * float2(1.0, 1.0);
            // unpremul((0.2, 0.4, 0.0, 0.5)) = (0.4, 0.8, 0.0, 0.5).
            half4 up = unpremul(half4(0.2, 0.4, 0.0, 0.5));
            // Round-trip sRGB <-> linear.
            half3 rt = fromLinearSrgb(toLinearSrgb(half3(m, mv.x, up.g)));
            float acc = 0.0;
            for (int i = 0; i < 16; i++) {
                if (i >= uSteps) break;
                acc += 0.25;
            }
            half3 outRgb = uUseLinear ? rt : half3(0.0);
            return half4(outRgb.r, outRgb.g, outRgb.b, acc + fragCoord.x * 0.0);
        }
    "#;
    let mut shader = RuntimeShader::compile(src).unwrap();
    shader.set_mat2("uMat", [0.5, 0.0, 0.0, 0.25]).unwrap();
    shader.set_int("uSteps", 4).unwrap();
    shader.set_bool("uUseLinear", true).unwrap();
    assert!(matches!(shader.set_float("missing", 1.0), Err(RuntimeShaderError::UnknownUniform(_))));
    assert!(matches!(shader.set_float("uMat", 1.0), Err(RuntimeShaderError::UniformTypeMismatch { .. })));

    let mut pass = RuntimeShaderPass::new();
    let out = render_once(&device, &queue, &mut pass, &shader, &[], 1, 1, [0.0, 0.0]);
    let want = [to_u8(0.75), to_u8(0.5), to_u8(0.8), 255];
    for ch in 0..4 {
        assert!(out[ch].abs_diff(want[ch]) <= 2, "ch {ch}: got {out:?}, want {want:?}");
    }

    // Infinite `while (true)` terminates cleanly at the configured iteration cap.
    let inf_src = r#"
        half4 main(float2 fragCoord) {
            int n = 0;
            while (true) {
                n++;
            }
            return half4(float(n) / 16.0, 0.0, 0.0, 1.0);
        }
    "#;
    let inf = RuntimeShader::compile_with_options(
        inf_src,
        &SkslOptions { max_loop_iterations: Some(8), validate: true },
    )
    .unwrap();
    let out_inf = render_once(&device, &queue, &mut pass, &inf, &[], 1, 1, [0.0, 0.0]);
    assert!(out_inf[0].abs_diff(to_u8(0.5)) <= 1, "expected 8/16 = 0.5, got {out_inf:?}");

    // Idle trim drops shader modules while keeping pipelines warm.
    assert!(pass.cached_module_count() > 0);
    pass.drop_shader_modules();
    assert_eq!(pass.cached_module_count(), 0);
    assert!(pass.cached_pipeline_count() <= MAX_CACHED_PIPELINES);
    pass.release();
    assert_eq!(pass.cached_pipeline_count(), 0);
}
