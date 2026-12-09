use bytemuck::Zeroable;

use super::{
    BackdropFilterBackend, ComputeDownCaps, ResolvedBackend, StorageTargetFormat, WORKGROUP_SIZE,
    resolve_backend, workgroup_counts,
};
use crate::render::backdrop_blur::plan::plan_batches;
use crate::render::{
    Gpu, Instance, KIND_BACKDROP_BLUR, NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer,
    f16_bits_to_f32, pass,
};

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        fill: [0.0, 0.0, 0.0, 1.0],
        clip: NO_CLIP,
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        ..Zeroable::zeroed()
    }
}

#[test]
fn bgra8unorm_storage_is_forbidden_and_maps_to_legal_rgba_or_raster_fallback() {
    use wgpu::TextureFormat as F;

    // BGRA8 never uses a bgra8unorm storage texture (Chrome 140 WebGPU deprecation):
    // it samples filterable BGRA8 and writes legal write-only RGBA8 offscreen mip views.
    let bgra = StorageTargetFormat::for_pyramid(F::Bgra8Unorm).expect("legal RGBA8 target");
    assert_eq!(bgra, StorageTargetFormat::Rgba8Unorm);
    assert_eq!(bgra.wgpu_format(), F::Rgba8Unorm);
    assert_ne!(bgra.wgpu_format(), F::Bgra8Unorm);
    assert_eq!(bgra.wgsl_token(), "rgba8unorm");

    assert_eq!(
        StorageTargetFormat::for_pyramid(F::Rgba8Unorm),
        Some(StorageTargetFormat::Rgba8Unorm),
    );
    assert_eq!(
        StorageTargetFormat::for_pyramid(F::Rgba16Float),
        Some(StorageTargetFormat::Rgba16Float),
    );
    // Hardware *Srgb formats prohibit STORAGE_BINDING and stay on raster for exact hw sRGB.
    assert_eq!(StorageTargetFormat::for_pyramid(F::Rgba8UnormSrgb), None);
    assert_eq!(StorageTargetFormat::for_pyramid(F::Bgra8UnormSrgb), None);
    assert_eq!(StorageTargetFormat::for_pyramid(F::Rgb10a2Unorm), None);
    assert_eq!(StorageTargetFormat::for_pyramid(F::Rgba32Float), None);
}

#[test]
fn capability_gating_selects_safe_backend_across_limits_and_policies() {
    use wgpu::TextureFormat as F;
    let size = [256, 256];

    let webgpu = wgpu::Limits::default();
    let webgl2 = wgpu::Limits::downlevel_webgl2_defaults();

    // Default `prefer_raster_in_auto = true`: Auto preserves precompiled raster path,
    // while explicit ComputeDown enables compute on legal RGBA formats.
    let caps_prefer_raster = ComputeDownCaps::from_limits(&webgpu, true);
    assert!(caps_prefer_raster.supports_compute());
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Rgba16Float,
            size,
            caps_prefer_raster
        ),
        ResolvedBackend::RasterDual,
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Rgba16Float,
            size,
            caps_prefer_raster
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba16Float),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Bgra8Unorm,
            size,
            caps_prefer_raster
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba8Unorm),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Bgra8UnormSrgb,
            size,
            caps_prefer_raster
        ),
        ResolvedBackend::RasterDual,
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::RasterDual,
            F::Rgba16Float,
            size,
            caps_prefer_raster
        ),
        ResolvedBackend::RasterDual,
    );

    // When compute is preferred in Auto, Auto picks ComputeDown for legal formats and
    // falls back to RasterDual for *Srgb.
    let caps_allow_auto = ComputeDownCaps::from_limits(&webgpu, false);
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Rgba8Unorm,
            size,
            caps_allow_auto
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba8Unorm),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Bgra8Unorm,
            size,
            caps_allow_auto
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba8Unorm),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Rgba16Float,
            size,
            caps_allow_auto
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba16Float),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Rgba8UnormSrgb,
            size,
            caps_allow_auto
        ),
        ResolvedBackend::RasterDual,
    );

    // WebGL2 / downlevel device with zero storage textures always selects RasterDual.
    let caps_webgl2 = ComputeDownCaps::from_limits(&webgl2, false);
    assert!(!caps_webgl2.supports_compute());
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Rgba16Float,
            size,
            caps_webgl2
        ),
        ResolvedBackend::RasterDual,
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::Auto,
            F::Rgba8Unorm,
            size,
            caps_webgl2
        ),
        ResolvedBackend::RasterDual,
    );

    // Tight workgroup invocation count or dispatch cap forces safe raster fallback.
    let mut low_inv = caps_allow_auto;
    low_inv.max_compute_invocations_per_workgroup = WORKGROUP_SIZE * WORKGROUP_SIZE - 1;
    assert!(!low_inv.supports_compute());
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Rgba8Unorm,
            size,
            low_inv
        ),
        ResolvedBackend::RasterDual,
    );

    let mut low_dispatch = caps_allow_auto;
    low_dispatch.max_compute_workgroups_per_dimension = 16;
    assert_eq!(workgroup_counts(128, 128), (16, 16));
    assert_eq!(workgroup_counts(129, 1), (17, 1));
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Rgba8Unorm,
            [128, 128],
            low_dispatch
        ),
        ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba8Unorm),
    );
    assert_eq!(
        resolve_backend(
            BackdropFilterBackend::ComputeDown,
            F::Rgba8Unorm,
            [129, 64],
            low_dispatch
        ),
        ResolvedBackend::RasterDual,
    );
}

#[test]
fn empty_region_list_performs_zero_batch_or_gpu_allocations() {
    let groups = plan_batches(&[], &[], &[], true, 4096, 4096 * 4096, |_| None);
    assert!(groups.is_empty());
    assert_eq!(
        groups.capacity(),
        0,
        "empty input list must not allocate batch Vec"
    );

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_backdrop_filter_backend(BackdropFilterBackend::ComputeDown);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let plain = [rect_inst([0.0, 0.0, 128.0, 128.0], [0.2, 0.4, 0.6, 1.0])];
    renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &plain, (128, 128));
    assert!(
        renderer.backdrop_blur.is_none(),
        "no blur records => zero BackdropBlur allocation"
    );
    assert!(
        renderer.backdrops.is_empty(),
        "no blur records => zero backdrop texture allocation"
    );

    // Off-viewport blur record also allocates nothing.
    let offscreen_blur = [blur_inst([500.0, 500.0, 40.0, 40.0], 8.0)];
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &mut text.atlas,
        &offscreen_blur,
        (128, 128),
    );
    assert!(
        renderer.backdrop_blur.is_none(),
        "off-viewport blur => zero allocation"
    );
    assert!(renderer.backdrops.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compute_down_wgsl_variants_validate_and_match_down_level_abi() {
    use super::{DOWN_WGSL, DownLevel, compute_down_wgsl};
    use std::mem::{offset_of, size_of};
    use wgpu::naga::{
        TypeInner,
        front::wgsl,
        proc::Layouter,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    for fmt in [
        StorageTargetFormat::Rgba8Unorm,
        StorageTargetFormat::Rgba16Float,
    ] {
        let raw = compute_down_wgsl(fmt);
        let minified = crate::render::wgsl_minify::minify(&raw);
        assert!(
            !raw.contains("bgra8unorm") && !minified.contains("bgra8unorm"),
            "BGRA8 storage must never appear in WGSL"
        );
        assert!(
            raw.contains(&format!("texture_storage_2d<{}, write>", fmt.wgsl_token())),
            "missing expected storage texture format for {fmt:?}",
        );
        assert!(
            minified.contains(&format!("texture_storage_2d<{}, write>", fmt.wgsl_token())),
            "minified WGSL lost storage texture declaration for {fmt:?}",
        );
        assert!(!minified.contains("//") && !minified.contains("/*"));

        for (label, src) in [("raw", raw.as_str()), ("minified", minified.as_str())] {
            let module = wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("{fmt:?} ({label}):\n{}", e.emit_to_string(src)));
            // Validate strictly against default WebGPU core capabilities (no extensions!).
            Validator::new(ValidationFlags::all(), Capabilities::default())
                .validate(&module)
                .unwrap_or_else(|e| panic!("{fmt:?} ({label}) validation failed: {e}"));
            let mut layouter = Layouter::default();
            layouter.update(module.to_ctx()).expect("layout DownLevel");
            let (handle, ty) = module
                .types
                .iter()
                .find(|(_, t)| t.name.as_deref() == Some("DownLevel"))
                .expect("WGSL struct DownLevel missing");
            assert_eq!(layouter[handle].size as usize, size_of::<DownLevel>());
            let TypeInner::Struct { members, span } = &ty.inner else {
                panic!("DownLevel is not a struct");
            };
            assert_eq!(*span as usize, size_of::<DownLevel>());
            let expected = [
                ("w", 0usize),
                ("region", 16),
                ("map", 32),
                ("place", 48),
                ("scissor", offset_of!(DownLevel, scissor)),
            ];
            assert_eq!(members.len(), expected.len());
            for (member, (name, off)) in members.iter().zip(expected) {
                assert_eq!(member.name.as_deref(), Some(name));
                assert_eq!(member.offset as usize, off);
            }
        }
    }

    // Confirm raw template weight expression matches backdrop_blur.wgsl verbatim.
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let expr = "(d + e + i + j) * 0.125 + (a + b + g + f) * 0.03125 + (b + c + h + g) * 0.03125 + (f + g + l + k) * 0.03125 + (g + h + m + l) * 0.03125";
    assert!(norm(DOWN_WGSL).contains(expr));
    assert!(norm(super::super::BLUR_WGSL).contains(expr));
}

#[test]
fn gpu_compute_down_matches_raster_dual_for_sdr_bgra_and_extended_hdr() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let size = (160u32, 120u32);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));

    let render_with = |format: wgpu::TextureFormat,
                       backend: BackdropFilterBackend,
                       insts: &[Instance],
                       clear: [f32; 4],
                       text: &mut crate::text::TextSystem|
     -> (Vec<u8>, ResolvedBackend) {
        let mut renderer = Renderer::new(device, format);
        renderer.set_backdrop_filter_backend(backend);
        let target = Offscreen::with_format(device, size.0, size.1, format);
        renderer.prepare(device, queue, &mut text.atlas, insts, size);
        let resolved = renderer
            .backdrop_blur
            .as_ref()
            .and_then(|b| b.resolved_backend())
            .expect("prepared pyramid backend");
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, clear);
        target.copy(&mut encoder);
        queue.submit([encoder.finish()]);
        (target.read(device), resolved)
    };

    // 1. 8-bit SDR Rgba8Unorm and Bgra8Unorm (verifies BGRA8 samples filterable input and writes
    //    legal RGBA8 storage mips with <= 1 LSB parity vs raster dual-filter).
    let sdr_scene = [
        rect_inst([0.0, 0.0, 80.0, 120.0], [0.9, 0.2, 0.1, 1.0]),
        rect_inst([80.0, 0.0, 80.0, 120.0], [0.1, 0.4, 0.95, 1.0]),
        blur_inst([30.0, 20.0, 100.0, 80.0], 10.0),
    ];
    for fmt in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8Unorm,
    ] {
        let (raster_px, r_mode) = render_with(
            fmt,
            BackdropFilterBackend::RasterDual,
            &sdr_scene,
            [0.0, 0.0, 0.0, 1.0],
            &mut text,
        );
        let (comp_px, c_mode) = render_with(
            fmt,
            BackdropFilterBackend::ComputeDown,
            &sdr_scene,
            [0.0, 0.0, 0.0, 1.0],
            &mut text,
        );
        assert_eq!(r_mode, ResolvedBackend::RasterDual);
        if ComputeDownCaps::from_device(device).supports_compute() {
            assert_eq!(
                c_mode,
                ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba8Unorm)
            );
        }
        assert_eq!(raster_px.len(), comp_px.len());
        for (i, (&a, &b)) in raster_px.iter().zip(&comp_px).enumerate() {
            assert!(
                a.abs_diff(b) <= 1,
                "{fmt:?} byte {i} drifted: raster={a} compute={b}",
            );
        }
    }

    // 2. Hardware *Srgb format falls back cleanly to RasterDual even when ComputeDown is requested.
    let (_, srgb_mode) = render_with(
        wgpu::TextureFormat::Bgra8UnormSrgb,
        BackdropFilterBackend::ComputeDown,
        &sdr_scene,
        [0.0, 0.0, 0.0, 1.0],
        &mut text,
    );
    assert_eq!(srgb_mode, ResolvedBackend::RasterDual);

    // 3. Extended-linear Rgba16Float preserves > 1.0 EDR highlights, negative wide-gamut channels,
    //    and partial premultiplied alpha across both RasterDual and ComputeDown.
    let hdr_scene = [
        // Left half: premultiplied HDR bright P3-like wide color (R=4.0, G=-0.25, B=0.5, A=0.5).
        rect_inst([0.0, 0.0, 80.0, 120.0], [4.0, -0.25, 0.5, 0.5]),
        // Right half: neutral HDR highlight (R=G=B=6.0, A=1.0).
        rect_inst([80.0, 0.0, 80.0, 120.0], [6.0, 6.0, 6.0, 1.0]),
        blur_inst([16.0, 16.0, 128.0, 88.0], 8.0),
    ];
    let (hdr_raster, _) = render_with(
        wgpu::TextureFormat::Rgba16Float,
        BackdropFilterBackend::RasterDual,
        &hdr_scene,
        [0.0, 0.0, 0.0, 0.0],
        &mut text,
    );
    let (hdr_comp, hdr_mode) = render_with(
        wgpu::TextureFormat::Rgba16Float,
        BackdropFilterBackend::ComputeDown,
        &hdr_scene,
        [0.0, 0.0, 0.0, 0.0],
        &mut text,
    );
    if ComputeDownCaps::from_device(device).supports_compute() {
        assert_eq!(
            hdr_mode,
            ResolvedBackend::ComputeDown(StorageTargetFormat::Rgba16Float)
        );
    }
    let sample = |buf: &[u8], x: u32, y: u32| -> [f32; 4] {
        let i = ((y * size.0 + x) * 8) as usize;
        [
            f16_bits_to_f32(u16::from_le_bytes([buf[i], buf[i + 1]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 2], buf[i + 3]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 4], buf[i + 5]])),
            f16_bits_to_f32(u16::from_le_bytes([buf[i + 6], buf[i + 7]])),
        ]
    };
    // Far-left blurred interior retains R > 1.0, negative G, and partial alpha ~0.5.
    let left_c = sample(&hdr_comp, 24, 60);
    assert!(
        left_c[0] > 3.5,
        "EDR red highlight must stay > 1.0, got {left_c:?}"
    );
    assert!(
        left_c[1] < -0.15,
        "negative wide-gamut G must stay < 0, got {left_c:?}"
    );
    assert!(
        (left_c[3] - 0.5).abs() < 0.08,
        "partial alpha preserved, got {left_c:?}"
    );
    // Far-right blurred interior retains neutral > 1.0 HDR highlight (~6.0).
    let right_c = sample(&hdr_comp, 136, 60);
    assert!(
        right_c[0] > 5.5 && right_c[1] > 5.5 && right_c[2] > 5.5,
        "neutral EDR 6x: {right_c:?}"
    );
    // Compute and raster pyramids agree across the entire HDR target.
    for y in (18..102).step_by(4) {
        for x in (18..142).step_by(4) {
            let a = sample(&hdr_raster, x, y);
            let b = sample(&hdr_comp, x, y);
            for ch in 0..4 {
                assert!(
                    (a[ch] - b[ch]).abs() <= 0.02,
                    "HDR parity at ({x},{y}) ch {ch}: raster={a:?} compute={b:?}",
                );
            }
        }
    }

    // 4. Idle retention releases the compute pyramid and pooled backdrop cleanly after cooldown.
    let mut renderer = Renderer::new(device, wgpu::TextureFormat::Rgba16Float);
    renderer.set_backdrop_filter_backend(BackdropFilterBackend::ComputeDown);
    renderer.prepare(device, queue, &mut text.atlas, &hdr_scene, size);
    assert!(
        renderer
            .backdrop_blur
            .as_ref()
            .unwrap()
            .pyramid_size()
            .is_some()
    );
    let plain = [rect_inst([0.0, 0.0, 160.0, 120.0], [0.1, 0.1, 0.1, 1.0])];
    for _ in 0..pass::BACKDROP_IDLE_FRAMES {
        renderer.prepare(device, queue, &mut text.atlas, &plain, size);
    }
    assert!(
        renderer
            .backdrop_blur
            .as_ref()
            .unwrap()
            .pyramid_size()
            .is_none(),
        "compute pyramid must release after idle cooldown",
    );
    assert!(
        renderer.backdrops.is_empty(),
        "pooled backdrop must release after idle cooldown"
    );
}
