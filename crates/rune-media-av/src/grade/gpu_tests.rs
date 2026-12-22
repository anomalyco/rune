use super::cpu::{RgbaImageF32, evaluate_chain};
use super::config::{GradeConfig, GradeError};
use super::lut::{FNV1A_OFFSET_BASIS, Lut3d, LutInterpolation, f16_to_f32, f32_to_f16, fnv1a_update};
use super::params::{
    AscCdl, CustomPass, FilmGrain, GradeChain, LutStage, PreviewBlur, PrimaryGrade, WipeComposite,
};
use super::runner::{
    GradeInput, GradeOutput, GradeRunner, MIN_UNIFORM_SLOTS, align_uniform_stride,
    plan_uniform_slab_slots,
};
use super::shader::{
    BuiltInPass, PASS_DUAL_WGSL, PASS_EXTERNAL_WGSL, PASS_LUT_WGSL, PASS_SINGLE_WGSL,
    PipelineCache, PipelineKey, UNIFORM_SIZE_BYTES,
};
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
fn runtime_fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = FNV1A_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

#[test]
fn const_fnv1a_and_builtin_pipeline_keys_match_runtime_hash() {
    const SINGLE: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_SINGLE_WGSL.as_bytes());
    const LUT: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_LUT_WGSL.as_bytes());
    const DUAL: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_DUAL_WGSL.as_bytes());
    const EXTERNAL: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_EXTERNAL_WGSL.as_bytes());
    const EMPTY: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, b"");

    assert_eq!(EMPTY, FNV1A_OFFSET_BASIS);
    assert_eq!(SINGLE, runtime_fnv1a(PASS_SINGLE_WGSL.as_bytes()));
    assert_eq!(LUT, runtime_fnv1a(PASS_LUT_WGSL.as_bytes()));
    assert_eq!(DUAL, runtime_fnv1a(PASS_DUAL_WGSL.as_bytes()));
    assert_eq!(EXTERNAL, runtime_fnv1a(PASS_EXTERNAL_WGSL.as_bytes()));

    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let cases = [
        (BuiltInPass::Blit, PASS_SINGLE_WGSL, "fs_blit"),
        (BuiltInPass::Primary, PASS_SINGLE_WGSL, "fs_primary"),
        (BuiltInPass::Cdl, PASS_SINGLE_WGSL, "fs_cdl"),
        (BuiltInPass::LutTrilinear, PASS_LUT_WGSL, "fs_lut_trilinear"),
        (BuiltInPass::LutTetrahedral, PASS_LUT_WGSL, "fs_lut_tetrahedral"),
        (BuiltInPass::Grain, PASS_SINGLE_WGSL, "fs_grain"),
        (BuiltInPass::Blur, PASS_SINGLE_WGSL, "fs_blur"),
        (BuiltInPass::Wipe, PASS_DUAL_WGSL, "fs_wipe"),
        (BuiltInPass::Ingest, PASS_DUAL_WGSL, "fs_ingest"),
        (BuiltInPass::External, PASS_EXTERNAL_WGSL, "fs_external"),
    ];
    for (pass, wgsl, entry) in cases {
        let key = PipelineKey::for_builtin(pass, fmt);
        assert_eq!(key.shader_hash, runtime_fnv1a(wgsl.as_bytes()), "{pass:?} shader_hash");
        assert_eq!(key.variant_hash, runtime_fnv1a(entry.as_bytes()), "{pass:?} variant_hash");
    }
}

#[test]
fn custom_pass_variant_hash_matches_reference_across_inline_and_heap_counts() {
    let reference = |defines: &[(String, String)]| -> u64 {
        let mut sorted: Vec<(&str, &str)> =
            defines.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        sorted.sort_unstable();
        let mut h = FNV1A_OFFSET_BASIS;
        for (k, v) in sorted {
            h = fnv1a_update(h, k.as_bytes());
            h = fnv1a_update(h, b"=");
            h = fnv1a_update(h, v.as_bytes());
            h = fnv1a_update(h, b";");
        }
        h
    };

    for count in [0usize, 1, 2, 8, 9, 16] {
        // Include unsorted keys and duplicate keys with both matching and distinct values.
        let mut defines: Vec<(String, String)> = (0..count)
            .map(|i| {
                let key_idx = (i * 5 + 3) % count.max(1);
                let name = if i % 4 == 2 && count >= 4 {
                    "DUP_KEY".to_string()
                } else {
                    format!("DEF_{key_idx:02}")
                };
                let value = format!("{}.0", (i * 7 + 1) % 3);
                (name, value)
            })
            .collect();
        let mut reversed = defines.clone();
        reversed.reverse();
        if count >= 2 {
            defines.swap(0, count - 1);
        }

        let mut pass_a = CustomPass::new("fn grade_custom() {}");
        pass_a.defines = defines.clone();
        let mut pass_b = CustomPass::new("fn grade_custom() {}")
            .with_params([[9.0; 4]; 4]);
        pass_b.defines = reversed;

        let expected = reference(&defines);
        assert_eq!(pass_a.variant_hash(), expected, "count={count}");
        assert_eq!(pass_b.variant_hash(), expected, "count={count} reversed");
    }
}

#[test]
fn uniform_slab_stride_and_slot_hysteresis_and_limits() {
    assert_eq!(UNIFORM_SIZE_BYTES, 80);
    assert_eq!(MIN_UNIFORM_SLOTS, 4);
    assert_eq!(align_uniform_stride(0), 80);
    assert_eq!(align_uniform_stride(1), 80);
    assert_eq!(align_uniform_stride(4), 80);
    assert_eq!(align_uniform_stride(16), 80);
    assert_eq!(align_uniform_stride(32), 96);
    assert_eq!(align_uniform_stride(64), 128);
    assert_eq!(align_uniform_stride(128), 128);
    assert_eq!(align_uniform_stride(256), 256);
    assert_eq!(align_uniform_stride(512), 512);
    assert_eq!(
        align_uniform_stride(u32::MAX),
        u64::from(u32::MAX).next_multiple_of(rune_gpu::COPY_BUFFER_ALIGNMENT)
    );

    let max = 1u64 << 28;
    assert_eq!(plan_uniform_slab_slots(0, 0, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(4, 0, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(0, 1, 256, max), Ok(Some(4)));
    assert_eq!(plan_uniform_slab_slots(0, 4, 256, max), Ok(Some(4)));
    assert_eq!(plan_uniform_slab_slots(4, 1, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(4, 4, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(4, 5, 256, max), Ok(Some(8)));
    assert_eq!(plan_uniform_slab_slots(8, 1, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(8, 8, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(8, 9, 256, max), Ok(Some(16)));
    assert_eq!(plan_uniform_slab_slots(16, 5, 256, max), Ok(None));
    assert_eq!(plan_uniform_slab_slots(16, 4, 256, max), Ok(Some(4)));
    assert_eq!(plan_uniform_slab_slots(16, 1, 256, max), Ok(Some(4)));
    assert_eq!(plan_uniform_slab_slots(32, 5, 256, max), Ok(Some(8)));

    // Exact-floor fallback when power-of-two rounding exceeds max_buffer_size, and overflow guard.
    assert_eq!(plan_uniform_slab_slots(0, 3, 256, 768), Ok(Some(3)));
    assert_eq!(plan_uniform_slab_slots(0, 4, 256, 768), Err(1024));
    assert_eq!(plan_uniform_slab_slots(0, 5, 256, 1536), Ok(Some(5)));
    assert_eq!(plan_uniform_slab_slots(0, usize::MAX, 256, u64::MAX), Err(u64::MAX));
    assert_eq!(plan_uniform_slab_slots(0, 1, 0, max), Err(u64::MAX));
}

#[test]
fn gpu_uniform_slab_pack_grow_shrink_clear_and_bind_invalidation() {
    let Some(gpu) = headless_gpu() else { return };
    let mut runner = GradeRunner::new(&gpu.device);
    let min_align = u64::from(gpu.device.limits().min_uniform_buffer_offset_alignment.max(1));
    let (init_snap, init_steps_cap) = runner.uniform_slab_snapshot();
    assert_eq!((init_snap.buffer_bytes, init_snap.slot_capacity, init_snap.staging_capacity), (None, 0, 0));
    assert_eq!(init_steps_cap, 0);
    assert!(init_snap.stride >= UNIFORM_SIZE_BYTES);
    assert_eq!(init_snap.stride % min_align, 0);
    assert_eq!(init_snap.stride % rune_gpu::COPY_BUFFER_ALIGNMENT, 0);
    let stride = init_snap.stride;
    let stride_usize = stride as usize;

    // 1. Validate custom defines on direct PipelineCache::get_custom(..., false) and encode precedence.
    let bad_custom = CustomPass::new("fn grade_custom(a: vec4<f32>, b: vec4<f32>, uv: vec2<f32>, p: array<vec4<f32>, 4>) -> vec4<f32> { return a; }")
        .with_define("1BAD", "1.0");
    let mut cache = PipelineCache::new(&gpu.device, 4);
    assert!(matches!(
        cache.get_custom(&gpu.device, &bad_custom, rune_gpu::TextureFormat::Rgba16Float, false),
        Err(GradeError::InvalidCustomShader(_))
    ));
    let (_src_t, src_v) = upload_f16_image(&gpu, &RgbaImageF32::solid(4, 4, [0.1, 0.2, 0.05, 1.0]).expect("solid"));
    let (dst_t, dst_v) = make_f16_target(&gpu, 4, 4);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let bad_only = GradeChain::new().with_custom(bad_custom.clone());
    let bad_and_wipe = GradeChain::new().with_custom(bad_custom).with_wipe(WipeComposite::vertical(0.5));
    let err = runner.encode(
        &gpu.device,
        &gpu.queue,
        &mut enc,
        GradeInput::Texture2d { view: &src_v, size: [4, 4] },
        None,
        &bad_and_wipe,
        GradeOutput { view: &dst_v, format: rune_gpu::TextureFormat::Rgba16Float, size: [4, 4] },
    );
    assert_eq!(err, Err(GradeError::MissingSecondaryInput));
    let err = runner.encode(
        &gpu.device,
        &gpu.queue,
        &mut enc,
        GradeInput::Texture2d { view: &src_v, size: [4, 4] },
        None,
        &bad_only,
        GradeOutput { view: &dst_v, format: rune_gpu::TextureFormat::Rgba16Float, size: [4, 4] },
    );
    assert!(matches!(err, Err(GradeError::InvalidCustomShader(_))));
    assert_eq!(runner.uniform_slab_snapshot().0.buffer_bytes, None);
    drop(enc);

    // 2. Non-commutative 16-pass chain verifies every packed slot binds its own aligned offset.
    let mut burst_chain = GradeChain::new();
    for i in 0..16u32 {
        if i % 2 == 0 {
            burst_chain.push(super::params::GradeStage::Primary(
                PrimaryGrade::identity().with_exposure(if i % 4 == 0 { 0.15 } else { -0.1 }),
            ));
        } else {
            let f = (i + 1) as f32 * 0.004;
            burst_chain.push(super::params::GradeStage::Cdl(
                AscCdl::identity().with_offset([f, f * 0.5, 0.07 - f]),
            ));
        }
    }
    let primary_img = RgbaImageF32::solid(4, 4, [0.12, 0.2, 0.08, 1.0]).expect("img");
    let expected = evaluate_chain(&primary_img, None, &burst_chain).expect("cpu ref");
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let (_bsrc_t, bsrc_v) = upload_f16_image(&gpu, &primary_img);
    let report = runner
        .encode(
            &gpu.device,
            &gpu.queue,
            &mut enc,
            GradeInput::Texture2d { view: &bsrc_v, size: [4, 4] },
            None,
            &burst_chain,
            GradeOutput { view: &dst_v, format: rune_gpu::TextureFormat::Rgba16Float, size: [4, 4] },
        )
        .expect("encode 16-pass burst");
    assert_eq!(report.passes_executed, 16);
    gpu.queue.submit([enc.finish()]);
    let actual = readback_f16(&gpu, &dst_t, 4, 4);
    assert_images_close(&actual, &expected, 1e-2, "16-pass packed uniform slab");

    let (burst_snap, burst_steps_cap) = runner.uniform_slab_snapshot();
    assert_eq!(burst_snap.slot_capacity, 16);
    assert_eq!(burst_snap.buffer_bytes, Some(16 * stride));
    assert!(burst_snap.staging_capacity >= 16 * stride_usize);
    assert!(burst_steps_cap >= 16);

    // 3. Steady-state shrink from 16 -> 4 invalidates uniform bind groups while keeping plane views warm.
    let mut nv12_runner = GradeRunner::for_adapter(&gpu.adapter, &gpu.device);
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    let (_nv12_dst_t, nv12_dst_v) = make_f16_target(&gpu, 8, 8);
    surface
        .push_bytes(
            ByteFrame {
                width: 8,
                height: 8,
                format: Format::Nv12Video,
                color: ColorInfo::default(),
                planes: [vec![126u8; 64], vec![128u8; 32]],
            },
            1,
        )
        .expect("push nv12");
    let imported = importer.import(&gpu.queue, &surface).expect("import").expect("frame");
    let run_nv12 = |r: &mut GradeRunner, chain: &GradeChain| {
        let mut e = gpu.device.create_command_encoder(&Default::default());
        r.encode(
            &gpu.device,
            &gpu.queue,
            &mut e,
            GradeInput::Imported(&imported),
            None,
            chain,
            GradeOutput { view: &nv12_dst_v, format: rune_gpu::TextureFormat::Rgba16Float, size: [8, 8] },
        )
        .expect("encode nv12");
        gpu.queue.submit([e.finish()]);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };
    let identity = GradeChain::new();
    run_nv12(&mut nv12_runner, &identity);
    run_nv12(&mut nv12_runner, &identity);
    let warm_stats = nv12_runner.bind_cache_stats();
    let warm_counts = nv12_runner.bind_cache_counts();
    let (warm_snap, _) = nv12_runner.uniform_slab_snapshot();
    assert_eq!(warm_snap.slot_capacity, 4);
    assert_eq!(warm_snap.staging_len, stride_usize);
    assert_eq!((warm_counts.plane_views, warm_counts.dual_binds), (1, 1));

    let mut burst_nv12 =
        GradeChain::new().with_lut(LutStage::new(Arc::new(Lut3d::identity(2).expect("id lut"))));
    for _ in 0..14 {
        burst_nv12 = burst_nv12.with_primary(PrimaryGrade::identity().with_exposure(0.05));
    }
    run_nv12(&mut nv12_runner, &burst_nv12);
    let burst_stats = nv12_runner.bind_cache_stats();
    let burst_counts = nv12_runner.bind_cache_counts();
    let (nv12_burst_snap, _) = nv12_runner.uniform_slab_snapshot();
    assert_eq!(nv12_burst_snap.slot_capacity, 16);
    assert_eq!(nv12_burst_snap.staging_len, 16 * stride_usize);
    assert_eq!(burst_stats.plane_view_creations, warm_stats.plane_view_creations);
    assert_eq!(burst_stats.bind_group_creations, warm_stats.bind_group_creations + 16);
    assert_eq!((burst_counts.single_binds, burst_counts.dual_binds, burst_counts.lut_binds), (14, 1, 1));

    run_nv12(&mut nv12_runner, &identity);
    let shrink_stats = nv12_runner.bind_cache_stats();
    let shrink_counts = nv12_runner.bind_cache_counts();
    let (shrink_snap, shrink_steps_cap) = nv12_runner.uniform_slab_snapshot();
    assert_eq!(shrink_snap.slot_capacity, 4);
    assert_eq!(shrink_snap.buffer_bytes, Some(4 * stride));
    assert_eq!(shrink_snap.staging_len, 4 * stride_usize);
    assert!(shrink_snap.staging_capacity < nv12_burst_snap.staging_capacity);
    assert!(shrink_snap.staging_capacity <= 4 * stride_usize);
    assert_eq!(shrink_stats.plane_view_creations, warm_stats.plane_view_creations);
    assert_eq!(shrink_stats.bind_group_creations, burst_stats.bind_group_creations + 1);
    assert_eq!(
        (shrink_counts.plane_views, shrink_counts.single_binds, shrink_counts.dual_binds, shrink_counts.lut_binds),
        (1, 0, 1, 0)
    );
    assert!(shrink_steps_cap <= 4);

    // Repeated steady-state frame performs zero extra bind-group creations or scratch growth.
    run_nv12(&mut nv12_runner, &identity);
    let (steady_snap, steady_steps_cap) = nv12_runner.uniform_slab_snapshot();
    assert_eq!(steady_snap, shrink_snap);
    assert_eq!(steady_steps_cap, shrink_steps_cap);
    assert_eq!(nv12_runner.bind_cache_stats(), shrink_stats);

    // 4. clear_pool releases the uniform slab, CPU staging, scratch steps, and cached bind groups.
    nv12_runner.clear_pool();
    let (cleared_snap, cleared_steps_cap) = nv12_runner.uniform_slab_snapshot();
    let cleared_counts = nv12_runner.bind_cache_counts();
    assert_eq!(
        (cleared_snap.buffer_bytes, cleared_snap.slot_capacity, cleared_snap.staging_len, cleared_snap.staging_capacity),
        (None, 0, 0, 0)
    );
    assert_eq!(cleared_steps_cap, 0);
    assert_eq!(
        (cleared_counts.plane_views, cleared_counts.single_binds, cleared_counts.dual_binds, cleared_counts.lut_binds),
        (0, 0, 0, 0)
    );
}
