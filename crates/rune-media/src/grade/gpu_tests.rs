use super::cpu::{RgbaImageF32, evaluate_chain};
use super::lut::{Lut3d, LutInterpolation, f16_to_f32, f32_to_f16};
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, LutStage, PreviewBlur, PrimaryGrade, WipeComposite,
};
use super::config::GradeConfig;
use super::runner::{GradeInput, GradeOutput, GradeRunner};
use crate::native_surface::{
    ByteFrame, ColorInfo, ExternalTextureOptions, Format, NativeSurface, SurfaceImporter,
};
use std::sync::{Arc, Mutex, OnceLock};

static GPU_INIT: Mutex<()> = Mutex::new(());

struct HeadlessGpu {
    adapter: rune_gpu::Adapter,
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
}

fn headless_gpu() -> Option<HeadlessGpu> {
    static INSTANCE: OnceLock<rune_gpu::Instance> = OnceLock::new();
    let instance = INSTANCE.get_or_init(|| {
        let _guard = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
        #[cfg(target_os = "windows")]
        {
            desc.backends = rune_gpu::Backends::DX12;
        }
        desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
        rune_gpu::Instance::new(desc)
    });
    let _guard = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
    let pick = match rune_gpu::pick::pick(instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return None;
        }
    };
    let required_features = pick.adapter.features()
        & (rune_gpu::Features::EXTERNAL_TEXTURE | rune_gpu::backend::free_features(&pick.adapter));
    let adapter_limits = pick.adapter.limits();
    let required_limits = if adapter_limits.max_inter_stage_shader_variables
        < rune_gpu::Limits::default().max_inter_stage_shader_variables
        || adapter_limits.max_color_attachments < rune_gpu::Limits::default().max_color_attachments
        || adapter_limits.max_compute_workgroup_storage_size
            < rune_gpu::Limits::default().max_compute_workgroup_storage_size
    {
        rune_gpu::Limits::downlevel_defaults()
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits)
    } else {
        rune_gpu::Limits::default()
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits)
    };
    let (device, queue) = rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
        label: Some("rune-media-grade-test"),
        required_features,
        required_limits,
        memory_hints: rune_gpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .expect("request GPU device");
    Some(HeadlessGpu { adapter: pick.adapter, device, queue })
}

fn upload_f16_image(gpu: &HeadlessGpu, img: &RgbaImageF32) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let mut bytes = Vec::with_capacity(img.pixels.len() * 8);
    for px in &img.pixels {
        for &c in px {
            bytes.extend_from_slice(&f32_to_f16(c).to_le_bytes());
        }
    }
    let size = rune_gpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 };
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("grade test src"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba16Float,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    gpu.queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: rune_gpu::Origin3d::ZERO,
            aspect: rune_gpu::TextureAspect::All,
        },
        &bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(img.width * 8),
            rows_per_image: Some(img.height),
        },
        size,
    );
    let view = tex.create_view(&rune_gpu::TextureViewDescriptor::default());
    (tex, view)
}

fn make_f16_target(gpu: &HeadlessGpu, width: u32, height: u32) -> (rune_gpu::Texture, rune_gpu::TextureView) {
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("grade test dst"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba16Float,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&rune_gpu::TextureViewDescriptor::default());
    (tex, view)
}

fn readback_f16(gpu: &HeadlessGpu, tex: &rune_gpu::Texture, width: u32, height: u32) -> RgbaImageF32 {
    let row_bytes = width * 8;
    let padded_row = row_bytes.div_ceil(256) * 256;
    let buf = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("grade test readback"),
        size: u64::from(padded_row) * u64::from(height),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        rune_gpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: rune_gpu::Origin3d::ZERO,
            aspect: rune_gpu::TextureAspect::All,
        },
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(height),
            },
        },
        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll readback");
    let pixels = {
        let data = slice.get_mapped_range().expect("mapped range");
        let mut out = Vec::with_capacity((width * height) as usize);
        for y in 0..height as usize {
            let row_start = y * padded_row as usize;
            for x in 0..width as usize {
                let off = row_start + x * 8;
                let r = f16_to_f32(u16::from_le_bytes([data[off], data[off + 1]]));
                let g = f16_to_f32(u16::from_le_bytes([data[off + 2], data[off + 3]]));
                let b = f16_to_f32(u16::from_le_bytes([data[off + 4], data[off + 5]]));
                let a = f16_to_f32(u16::from_le_bytes([data[off + 6], data[off + 7]]));
                out.push([r, g, b, a]);
            }
        }
        out
    };
    buf.unmap();
    RgbaImageF32 { width, height, pixels }
}

fn gradient_image(w: u32, h: u32) -> RgbaImageF32 {
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let v = (y as f32 + 0.5) / h as f32;
            pixels.push([0.1 + 0.7 * u, 0.15 + 0.65 * v, 0.2 + 0.5 * (1.0 - u), 1.0]);
        }
    }
    RgbaImageF32 { width: w, height: h, pixels }
}

fn assert_images_close(actual: &RgbaImageF32, expected: &RgbaImageF32, tol: f32, label: &str) {
    assert_eq!((actual.width, actual.height), (expected.width, expected.height));
    let mut max_diff = 0.0f32;
    for (i, (a, e)) in actual.pixels.iter().zip(expected.pixels.iter()).enumerate() {
        for c in 0..4 {
            let d = (a[c] - e[c]).abs();
            if d > max_diff {
                max_diff = d;
            }
            assert!(
                d <= tol,
                "{label}: pixel {i} ch {c} GPU={} CPU={} (diff={d} > tol={tol})",
                a[c],
                e[c]
            );
        }
    }
}

fn run_chain_gpu(
    gpu: &HeadlessGpu,
    runner: &mut GradeRunner,
    primary: &RgbaImageF32,
    secondary: Option<&RgbaImageF32>,
    chain: &GradeChain,
) -> (RgbaImageF32, super::runner::GradePassReport) {
    let (_src_t, src_v) = upload_f16_image(gpu, primary);
    let sec_pair = secondary.map(|s| upload_f16_image(gpu, s));
    let (dst_t, dst_v) = make_f16_target(gpu, primary.width, primary.height);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let sec_in = sec_pair.as_ref().map(|(_, v)| GradeInput::Texture2d {
        view: v,
        size: [primary.width, primary.height],
    });
    let report = runner
        .encode(
            &gpu.device,
            &gpu.queue,
            &mut enc,
            GradeInput::Texture2d { view: &src_v, size: [primary.width, primary.height] },
            sec_in,
            chain,
            GradeOutput {
                view: &dst_v,
                format: rune_gpu::TextureFormat::Rgba16Float,
                size: [primary.width, primary.height],
            },
        )
        .expect("encode grade chain");
    gpu.queue.submit([enc.finish()]);
    let out = readback_f16(gpu, &dst_t, primary.width, primary.height);
    (out, report)
}

#[test]
fn gpu_cpu_parity_for_primary_cdl_lut_grain_blur_and_wipe() {
    let Some(gpu) = headless_gpu() else { return };
    let mut runner = GradeRunner::for_adapter(&gpu.adapter, &gpu.device);
    let primary = gradient_image(16, 12);
    let secondary = RgbaImageF32::solid(16, 12, [0.15, 0.75, 0.25, 1.0]).expect("sec");

    // Non-linear cross-coupled 3D LUT (5x5x5).
    let mut lut_data = Vec::with_capacity(125);
    for b in 0..5 {
        for g in 0..5 {
            for r in 0..5 {
                let fr = r as f32 / 4.0;
                let fg = g as f32 / 4.0;
                let fb = b as f32 / 4.0;
                lut_data.push([
                    (fr * 0.85 + fg * 0.1).clamp(0.0, 1.2),
                    (fg * 0.9 + fb * 0.08).clamp(0.0, 1.2),
                    (fb * 0.8 + fr * 0.12).clamp(0.0, 1.2),
                ]);
            }
        }
    }
    let lut = Arc::new(Lut3d::from_rgb_data(5, [0.0; 3], [1.0; 3], lut_data).expect("lut"));

    let chains: Vec<(&str, GradeChain, f32)> = vec![
        (
            "primary+cdl",
            GradeChain::new()
                .with_primary(
                    PrimaryGrade::identity()
                        .with_exposure(0.35)
                        .with_lift([0.02, -0.01, 0.01])
                        .with_gamma([1.1, 0.95, 1.05])
                        .with_gain([1.05, 1.0, 0.95])
                        .with_temperature(0.25)
                        .with_tint(-0.1)
                        .with_contrast(1.15)
                        .with_saturation(1.2),
                )
                .with_cdl(
                    AscCdl::identity()
                        .with_slope([1.05, 0.98, 1.02])
                        .with_offset([0.01, -0.02, 0.03])
                        .with_power([1.08, 1.0, 0.94])
                        .with_saturation(0.9),
                ),
            5e-3,
        ),
        (
            "lut_trilinear",
            GradeChain::new().with_lut(
                LutStage::new(lut.clone())
                    .with_intensity(0.85)
                    .with_interpolation(LutInterpolation::Trilinear),
            ),
            5e-3,
        ),
        (
            "lut_tetrahedral",
            GradeChain::new().with_lut(
                LutStage::new(lut.clone())
                    .with_intensity(0.9)
                    .with_interpolation(LutInterpolation::Tetrahedral),
            ),
            5e-3,
        ),
        (
            "film_grain",
            GradeChain::new().with_grain(
                FilmGrain::new(0.75, 1337).with_size(2.0).with_roughness(0.35).with_monochrome(false),
            ),
            3e-3,
        ),
        ("separable_blur", GradeChain::new().with_blur(PreviewBlur::new(1.8)), 5e-3),
        (
            "wipe_vertical_feathered_divider",
            GradeChain::new().with_wipe(
                WipeComposite::vertical(0.5)
                    .with_feather(0.15)
                    .with_divider(0.03, [1.0, 1.0, 1.0, 0.8]),
            ),
            4e-3,
        ),
        (
            "wipe_blend",
            GradeChain::new().with_wipe(WipeComposite::blend(0.35)),
            3e-3,
        ),
        (
            "wipe_difference",
            GradeChain::new().with_wipe(WipeComposite::difference(2.0)),
            3e-3,
        ),
    ];

    for (name, chain, tol) in chains {
        let sec = chain.uses_secondary().then_some(&secondary);
        let expected = evaluate_chain(&primary, sec, &chain).expect("cpu ref");
        let (actual, _report) = run_chain_gpu(&gpu, &mut runner, &primary, sec, &chain);
        assert_images_close(&actual, &expected, tol, name);
    }

    assert_eq!(runner.cached_lut_count(), 1, "3D LUT texture must be cached and reused");
}

#[test]
fn gpu_pass_ordering_uniform_updates_and_pool_reuse_without_rebuilds() {
    let Some(gpu) = headless_gpu() else { return };
    let mut runner = GradeRunner::new(&gpu.device);
    let primary = RgbaImageF32::solid(16, 16, [0.25, 0.4, 0.6, 1.0]).expect("solid");
    let secondary = RgbaImageF32::solid(16, 16, [0.8, 0.2, 0.1, 1.0]).expect("sec");

    // Identity bypass allocates zero intermediate targets.
    let (_id_out, id_report) =
        run_chain_gpu(&gpu, &mut runner, &primary, None, &GradeChain::new());
    assert!(id_report.bypassed);
    assert_eq!(id_report.passes_executed, 1);
    assert_eq!(id_report.pool_stats.allocations, 0);

    // 4-pass chain (Primary -> CDL -> BlurH -> BlurV -> Wipe = 5 passes) allocates 2 ping-pong targets.
    let make_chain = |exposure: f32, wipe_pos: f32| {
        GradeChain::new()
            .with_primary(PrimaryGrade::identity().with_exposure(exposure))
            .with_cdl(AscCdl::identity().with_offset([0.05, 0.0, 0.0]))
            .with_blur(PreviewBlur::new(1.0))
            .with_wipe(WipeComposite::vertical(wipe_pos))
    };

    let (_out0, r0) =
        run_chain_gpu(&gpu, &mut runner, &primary, Some(&secondary), &make_chain(0.5, 0.5));
    let compiles_after_first = r0.pipeline_stats.compiles;
    let allocs_after_first = r0.pool_stats.allocations;
    assert_eq!(allocs_after_first, 2, "multi-pass chain must use exactly 2 ping-pong targets");

    // 5 subsequent frames changing uniform parameters: ZERO pipeline compiles and ZERO new pool allocations!
    for frame in 1..=5 {
        let exp = 0.2 * frame as f32;
        let pos = 0.15 * frame as f32;
        let (_out, r) =
            run_chain_gpu(&gpu, &mut runner, &primary, Some(&secondary), &make_chain(exp, pos));
        assert_eq!(
            r.pipeline_stats.compiles, compiles_after_first,
            "uniform updates must never trigger pipeline rebuilds (frame {frame})"
        );
        assert_eq!(
            r.pool_stats.allocations, allocs_after_first,
            "steady-state frames must reuse pooled Rgba16Float targets without reallocation"
        );
        assert!(r.pool_stats.cache_hits >= frame as u64 * 2);
    }

    // Pass ordering parity on GPU: Primary -> CDL != CDL -> Primary.
    let p = PrimaryGrade::identity().with_exposure(1.0);
    let c = AscCdl::identity().with_offset([0.2, 0.2, 0.2]);
    let (gpu_ab, _) = run_chain_gpu(
        &gpu,
        &mut runner,
        &primary,
        None,
        &GradeChain::new().with_primary(p).with_cdl(c),
    );
    let (gpu_ba, _) = run_chain_gpu(
        &gpu,
        &mut runner,
        &primary,
        None,
        &GradeChain::new().with_cdl(c).with_primary(p),
    );
    assert!((gpu_ab.pixel(4, 4)[0] - 0.7).abs() < 3e-3);
    assert!((gpu_ba.pixel(4, 4)[0] - 0.9).abs() < 3e-3);
}

#[test]
fn gpu_custom_pass_caches_by_shader_and_defines_not_uniforms() {
    let Some(gpu) = headless_gpu() else { return };
    let mut runner = GradeRunner::new(&gpu.device);
    let primary = RgbaImageF32::solid(8, 8, [0.25, 0.5, 0.75, 1.0]).expect("solid");

    let wgsl = r#"
fn grade_custom(
    primary: vec4<f32>,
    _secondary: vec4<f32>,
    _uv: vec2<f32>,
    params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    return vec4<f32>(primary.rgb * SCALE + params[0].rgb, primary.a);
}
"#;

    let c1 = CustomPass::new(wgsl)
        .with_define("SCALE", "2.0")
        .with_params([[0.1, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4], [0.0; 4]]);
    let (out1, r1) = run_chain_gpu(&gpu, &mut runner, &primary, None, &GradeChain::new().with_custom(c1));
    assert!((out1.pixel(2, 2)[0] - 0.6).abs() < 3e-3);
    let compiles1 = r1.pipeline_stats.compiles;

    // Changing only uniform params hits the cached pipeline without recompiling.
    let c2 = CustomPass::new(wgsl)
        .with_define("SCALE", "2.0")
        .with_params([[0.25, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4], [0.0; 4]]);
    let (out2, r2) = run_chain_gpu(&gpu, &mut runner, &primary, None, &GradeChain::new().with_custom(c2));
    assert!((out2.pixel(2, 2)[0] - 0.75).abs() < 3e-3);
    assert_eq!(r2.pipeline_stats.compiles, compiles1);
    assert!(r2.pipeline_stats.hits >= 1);

    // Changing a compile-time define compiles a distinct variant.
    let c3 = CustomPass::new(wgsl)
        .with_define("SCALE", "0.5")
        .with_params([[0.0; 4]; 4]);
    let (out3, r3) = run_chain_gpu(&gpu, &mut runner, &primary, None, &GradeChain::new().with_custom(c3));
    assert!((out3.pixel(2, 2)[0] - 0.125).abs() < 3e-3);
    assert_eq!(r3.pipeline_stats.compiles, compiles1 + 1);
}

#[test]
fn gpu_single_turn_external_surface_and_rgba8_fallback() {
    let Some(gpu) = headless_gpu() else { return };
    let surface = NativeSurface::new();
    // Neutral grey NV12 video-range frame (Y=126, Cb=128, Cr=128).
    let y_plane = vec![126u8; 8 * 8];
    let uv_plane = vec![128u8; 8 * 4];
    surface
        .push_bytes(
            ByteFrame {
                width: 8,
                height: 8,
                format: Format::Nv12Video,
                color: ColorInfo::default(),
                planes: [y_plane, uv_plane],
            },
            1,
        )
        .expect("push nv12");

    let mut importer = SurfaceImporter::new(&gpu.device);
    let mut runner = GradeRunner::with_config(
        &gpu.device,
        GradeConfig::default()
            .with_intermediate_format(rune_gpu::TextureFormat::Rgba8Unorm)
            .with_lut_format(rune_gpu::TextureFormat::Rgba8Unorm),
    );
    assert_eq!(runner.intermediate_format(), rune_gpu::TextureFormat::Rgba8Unorm);

    let (dst_t, dst_v) = make_f16_target(&gpu, 8, 8);
    let chain = GradeChain::new()
        .with_primary(PrimaryGrade::identity().with_exposure(0.5))
        .with_cdl(AscCdl::identity().with_slope([1.1, 1.0, 0.9]));
    let result = runner
        .run_external_single_turn(
            &gpu.device,
            &gpu.queue,
            &mut importer,
            &surface,
            None,
            ExternalTextureOptions::default(),
            &chain,
            GradeOutput {
                view: &dst_v,
                format: rune_gpu::TextureFormat::Rgba16Float,
                size: [8, 8],
            },
        )
        .expect("single-turn run")
        .expect("frame present");
    assert!(!result.0.bypassed);
    let out = readback_f16(&gpu, &dst_t, 8, 8);
    let px = out.pixel(4, 4);
    assert!(px[0] > px[1] && px[1] > px[2], "expected warm slope ordering, got {px:?}");
}