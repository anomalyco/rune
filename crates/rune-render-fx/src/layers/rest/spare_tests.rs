#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use super::*;

#[test]
fn cpu_gauges_are_heap_kind_and_per_owner_leases_sum_and_release_on_drop() {
    crate::install_fx_bootstrap();
    assert_eq!(LAYERS_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
    assert_eq!(STAGING_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let mut core_a = crate::layers_core::LayersCore::default();
    let mut a = Layers::default();
    let mut b = Layers::default();
    assert_eq!(a.cpu_heap_bytes().saturating_add(core_a.core_cpu_heap_bytes()), 0);
    assert_eq!(a.expire_aged_spares(200, SPARE_TRIM_GRACE_FRAMES), 0);
    assert_eq!(a.expire_excess_spares(200, APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES, WARM_SPARE_TARGETS), 0);
    assert_eq!(
        a.expire_excess_spares_within(
            200,
            APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES,
            WARM_SPARE_TARGETS,
            WARM_SPARE_BYTES,
        ),
        0,
    );

    a.plan.reserve(32);
    core_a.top_scopes.reserve(64);
    core_a.hazards.scopes.reserve(16);
    b.plan.reserve(16);
    let min_a = a.plan.capacity() * std::mem::size_of::<Layer>()
        + (core_a.top_scopes.capacity() + core_a.hazards.scopes.capacity())
            * std::mem::size_of::<(u32, u32)>();
    let total_a = a.cpu_heap_bytes().saturating_add(core_a.core_cpu_heap_bytes());
    assert!(total_a >= min_a);

    crate::layers::register_layer_effects();
    a.sync_cpu_gauge(core_a.core_cpu_heap_bytes());
    b.sync_cpu_gauge(0);
    if procwatch::gauges_enabled() {
        let leased_a = a.layers_cpu_gauge.bytes();
        let leased_b = b.layers_cpu_gauge.bytes();
        assert_eq!(leased_a, total_a);
        assert_eq!(leased_b, b.cpu_heap_bytes());
        assert!(LAYERS_CPU_GAUGE.get() >= (leased_a + leased_b) as i64);
        drop(a);
        assert!(LAYERS_CPU_GAUGE.get() >= leased_b as i64);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn expire_aged_spares_runs_on_prepare_and_kept_layer_cadence() {
    crate::install_fx_bootstrap();
    use bytemuck::Zeroable;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    let rect = Instance {
        rect: [0.0, 0.0, 24.0, 24.0],
        fill: [0.2, 0.5, 0.8, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    let isolated = [
        Instance::begin_layer(
            [0.0, 0.0, 24.0, 24.0],
            NO_CLIP,
            LayerSpec {
                opacity: 0.5,
                ..Default::default()
            },
        ),
        rect,
        Instance::end_layer(),
    ];

    // 1. Full prepare_layers cadence keeps spares < 120 frames and evicts within 120-135.
    renderer.prepare_layers(&device, &queue, &isolated, (128, 64));
    renderer.prepare_layers(&device, &queue, &[], (128, 64));
    assert_eq!(renderer.spare_layers(), 1);
    let parked_stamp = renderer.layers_fx().spare[0].last_used;
    assert_eq!(parked_stamp, 1);
    assert_eq!(
        renderer.layers_fx_mut().expire_aged_spares(
            parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1,
            SPARE_TRIM_GRACE_FRAMES,
        ),
        0,
    );
    while renderer.layers_fx().frame_stamp < parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1 {
        renderer.prepare_layers(&device, &queue, &[], (128, 64));
    }
    assert_eq!(renderer.spare_layers(), 1, "spare < 120 frames stays warm");
    for _ in 0..16 {
        renderer.prepare_layers(&device, &queue, &[], (128, 64));
        if renderer.spare_layers() == 0 {
            break;
        }
    }
    assert_eq!(renderer.spare_layers(), 0);
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));

    // 2. Kept-layer / pose-only tick cadence also expires spares without full prepare_layers.
    renderer.prepare_layers(&device, &queue, &isolated, (128, 64));
    renderer.prepare_layers(&device, &queue, &[], (128, 64));
    assert_eq!(renderer.spare_layers(), 1);
    let parked2 = renderer.layers_fx().spare[0].last_used;
    while renderer.layers_fx().frame_stamp < parked2 + SPARE_TRIM_GRACE_FRAMES - 1 {
        renderer.tick_retained_age_and_expire_spares(&device);
    }
    assert_eq!(renderer.spare_layers(), 1);
    for _ in 0..16 {
        renderer.tick_retained_age_and_expire_spares(&device);
        if renderer.spare_layers() == 0 {
            break;
        }
    }
    assert_eq!(
        renderer.spare_layers(),
        0,
        "kept/pose cadence must evict aged spares"
    );
    assert_eq!(renderer.layers_fx().slabs.buffer_bytes(), (0, 0));
    assert!(
        renderer
            .uploads
            .staging
            .as_ref()
            .is_some_and(|s| s.cpu_heap_bytes() > 0),
    );
    renderer.sync_layers_and_staging_gauges();
}

#[test]
fn spare_policy_selects_tight_igpu_caps_and_standard_defaults() {
    crate::install_fx_bootstrap();
    let igpu = SparePolicy::for_device_type(rune_gpu::DeviceType::IntegratedGpu);
    assert_eq!(igpu, SparePolicy::INTEGRATED_GPU);
    assert_eq!(igpu.max_targets, IGPU_MAX_SPARE_TARGETS);
    assert_eq!(igpu.max_bytes_for_bpp(4), 2 * 1024 * 1024);
    assert_eq!(igpu.max_bytes_for_bpp(8), 4 * 1024 * 1024);
    assert_eq!(igpu.excess_trim_grace_frames, Some(IGPU_EXCESS_SPARE_GRACE_FRAMES));

    for dt in [
        rune_gpu::DeviceType::DiscreteGpu,
        rune_gpu::DeviceType::VirtualGpu,
        rune_gpu::DeviceType::Cpu,
        rune_gpu::DeviceType::Other,
    ] {
        let std = SparePolicy::for_device_type(dt);
        assert_eq!(std, SparePolicy::STANDARD);
        assert_eq!(std.max_targets, MAX_SPARE_TARGETS);
        assert_eq!(std.max_bytes_for_bpp(4), spare_bytes_for_bpp(4));
        assert_eq!(std.max_bytes_for_bpp(8), spare_bytes_for_bpp(8));
        assert_eq!(std.excess_trim_grace_frames, None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn igpu_spare_pool_caps_targets_and_bytes_and_trims_excess_after_grace_frames() {
    crate::install_fx_bootstrap();
    use bytemuck::Zeroable;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    renderer.layers.spare_policy = SparePolicy::INTEGRATED_GPU;

    let mk_group = |x: f32, y: f32, w: f32, h: f32| -> [Instance; 3] {
        let rect = Instance {
            rect: [x, y, w, h],
            fill: [0.2, 0.5, 0.8, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        };
        [
            Instance::begin_layer(
                [x, y, w, h],
                NO_CLIP,
                LayerSpec {
                    opacity: 0.5,
                    ..Default::default()
                },
            ),
            rect,
            Instance::end_layer(),
        ]
    };

    // 1. Burst of 19 isolated layers dropping to 0 immediately caps spares at 6 (not 19!).
    let burst: Vec<Instance> = (0..19)
        .flat_map(|i| mk_group((i as f32) * 28.0, 0.0, 24.0, 24.0))
        .collect();
    renderer.prepare_layers(&device, &queue, &burst, (600, 64));
    renderer.prepare_layers(&device, &queue, &[], (600, 64));
    assert_eq!(
        renderer.spare_layers(),
        IGPU_MAX_SPARE_TARGETS,
        "iGPU spare pool must cap 19 closed layers to 6 targets immediately",
    );
    let parked_stamp = renderer.layers_fx().spare[0].last_used;

    // 2. For the first 15 drawn frames (age < 16), all 6 spares remain warm.
    while renderer.layers_fx().frame_stamp < parked_stamp + IGPU_EXCESS_SPARE_GRACE_FRAMES - 1 {
        renderer.prepare_layers(&device, &queue, &[], (600, 64));
    }
    assert_eq!(
        renderer.spare_layers(),
        IGPU_MAX_SPARE_TARGETS,
        "spares younger than 16 drawn frames stay warm",
    );

    // 3. On the 16th drawn frame (age == 16), excess spares above WARM_SPARE_TARGETS (4) trim promptly.
    renderer.prepare_layers(&device, &queue, &[], (600, 64));
    assert_eq!(
        renderer.spare_layers(),
        WARM_SPARE_TARGETS,
        "iGPU excess spares above 4 must trim after 16 drawn frames",
    );

    // 4. Kept-layer / pose-only tick cadence also trims excess iGPU spares after 16 drawn frames.
    renderer.prepare_layers(&device, &queue, &burst, (600, 64));
    renderer.prepare_layers(&device, &queue, &[], (600, 64));
    assert_eq!(renderer.spare_layers(), IGPU_MAX_SPARE_TARGETS);
    let parked2 = renderer.layers_fx().spare[0].last_used;
    while renderer.layers_fx().frame_stamp < parked2 + IGPU_EXCESS_SPARE_GRACE_FRAMES - 1 {
        renderer.tick_retained_age_and_expire_spares(&device);
    }
    assert_eq!(renderer.spare_layers(), IGPU_MAX_SPARE_TARGETS);
    renderer.tick_retained_age_and_expire_spares(&device);
    assert_eq!(
        renderer.spare_layers(),
        WARM_SPARE_TARGETS,
        "kept/pose cadence must also trim iGPU excess spares after 16 drawn frames",
    );

    // 5. Byte cap on iGPU SDR (4 B/px): 6 x 500x240 rects (+1 px pad -> 502x242 -> exact
    //    512x256 64-px bucket = 512 KiB each = 3 MiB total) trims to <= 2 MiB (4 targets).
    let mut renderer2 = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    renderer2.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
    let medium: Vec<Instance> = (0..6)
        .flat_map(|i| {
            mk_group(
                (i % 3) as f32 * 512.0 + 4.0,
                (i / 3) as f32 * 256.0 + 4.0,
                500.0,
                240.0,
            )
        })
        .collect();
    renderer2.prepare_layers(&device, &queue, &medium, (2048, 512));
    renderer2.prepare_layers(&device, &queue, &[], (2048, 512));
    assert_eq!(renderer2.spare_layers(), 4);
    assert_eq!(
        <Renderer as crate::RendererFxAccessExt>::target_bytes(&renderer2.layers_fx().spare[0]),
        512 * 256 * 4,
        "500x240 rect + 1 px AA pad must land in the 512x256 (512 KiB) bucket",
    );
    let spare_bytes: u64 = renderer2
        .layers_fx()
        .spare
        .iter()
        .map(<Renderer as crate::RendererFxAccessExt>::target_bytes)
        .sum();
    assert_eq!(
        spare_bytes,
        SparePolicy::INTEGRATED_GPU.max_bytes_for_bpp(4),
        "iGPU SDR spare pool must cap 3 MiB down to exact 2 MiB (4 x 512 KiB)",
    );
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_spare_to_warm_enforces_discrete_and_igpu_floors_immediately() {
    crate::install_fx_bootstrap();
    use bytemuck::Zeroable;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mk_group = |x: f32, y: f32, w: f32, h: f32| -> [Instance; 3] {
        let rect = Instance {
            rect: [x, y, w, h],
            fill: [0.2, 0.5, 0.8, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        };
        [
            Instance::begin_layer(
                [x, y, w, h],
                NO_CLIP,
                LayerSpec {
                    opacity: 0.5,
                    ..Default::default()
                },
            ),
            rect,
            Instance::end_layer(),
        ]
    };

    // 1. Discrete GPU policy: 6 parked small spares trim immediately to WARM_SPARE_TARGETS (4).
    let mut discrete = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    discrete.layers.spare_policy = SparePolicy::STANDARD;
    let six_small: Vec<Instance> = (0..6)
        .flat_map(|i| mk_group(i as f32 * 140.0 + 4.0, 4.0, 120.0, 60.0))
        .collect();
    discrete.prepare_layers(&device, &queue, &six_small, (1024, 128));
    discrete.prepare_layers(&device, &queue, &[], (1024, 128));
    assert_eq!(discrete.spare_layers(), 6);
    discrete.trim_spare_to_warm();
    assert_eq!(
        discrete.spare_layers(),
        WARM_SPARE_TARGETS,
        "discrete trim_spare_to_warm must trim immediately to WARM_SPARE_TARGETS",
    );

    // 2. Integrated GPU policy: 6 small spares trim immediately to IGPU_WARM_SPARE_TARGETS (2).
    let mut igpu = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    igpu.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
    igpu.prepare_layers(&device, &queue, &six_small, (1024, 128));
    igpu.prepare_layers(&device, &queue, &[], (1024, 128));
    assert_eq!(igpu.spare_layers(), 6);
    igpu.trim_spare_to_warm();
    assert_eq!(
        igpu.spare_layers(),
        IGPU_WARM_SPARE_TARGETS,
        "iGPU trim_spare_to_warm must trim immediately to <= 2 targets",
    );

    // 3. Integrated GPU SDR byte cap: 4 x 512 KiB spares (2 MiB) trim to <= 1 MiB / <= 2 targets.
    let mut igpu_bytes = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    igpu_bytes.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
    let four_med: Vec<Instance> = (0..4)
        .flat_map(|i| {
            mk_group(
                (i % 2) as f32 * 512.0 + 4.0,
                (i / 2) as f32 * 256.0 + 4.0,
                500.0,
                240.0,
            )
        })
        .collect();
    igpu_bytes.prepare_layers(&device, &queue, &four_med, (1024, 512));
    igpu_bytes.prepare_layers(&device, &queue, &[], (1024, 512));
    assert_eq!(igpu_bytes.spare_layers(), 4);
    igpu_bytes.trim_spare_to_warm();
    let bytes_after: u64 = igpu_bytes
        .layers_fx()
        .spare
        .iter()
        .map(<Renderer as crate::RendererFxAccessExt>::target_bytes)
        .sum();
    assert!(igpu_bytes.spare_layers() <= IGPU_WARM_SPARE_TARGETS);
    assert!(
        bytes_after <= warm_spare_bytes(4),
        "iGPU SDR trim_spare_to_warm must cap spares at <= 1 MiB (got {bytes_after})",
    );
}

#[test]
fn mobile_tbdr_policy_selects_mobile_hardware_gpus_and_preserves_desktop_igpu_cap() {
    crate::install_fx_bootstrap();
    let info = |backend, device_type, vendor, name: &str| rune_gpu::AdapterInfo {
        name: name.into(),
        vendor,
        ..rune_gpu::AdapterInfo::new(device_type, backend)
    };

    let adreno = info(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::IntegratedGpu,
        rune_gpu::present_policy::QUALCOMM_VENDOR_ID,
        "Adreno (TM) 740",
    );
    let mali_gles = info(
        rune_gpu::Backend::Gl,
        rune_gpu::DeviceType::Other,
        rune_gpu::present_policy::ARM_VENDOR_ID,
        "Mali-G715",
    );
    let apple_a = info(
        rune_gpu::Backend::Metal,
        rune_gpu::DeviceType::IntegratedGpu,
        0x106B,
        "Apple A18 Pro",
    );
    let swiftshader = info(
        rune_gpu::Backend::Vulkan,
        rune_gpu::DeviceType::Cpu,
        0x1AE0,
        "SwiftShader Device (LLVM 16.0.0)",
    );
    let desktop_intel = info(
        rune_gpu::Backend::Dx12,
        rune_gpu::DeviceType::IntegratedGpu,
        rune_gpu::present_policy::INTEL_VENDOR_ID,
        "Intel(R) Iris(R) Xe Graphics",
    );
    let desktop_adreno = info(
        rune_gpu::Backend::Dx12,
        rune_gpu::DeviceType::IntegratedGpu,
        rune_gpu::present_policy::QUALCOMM_VENDOR_ID,
        "Qualcomm(R) Adreno(TM) X1-85 GPU",
    );

    for mobile_hw in [&adreno, &mali_gles, &apple_a] {
        let p = SparePolicy::for_adapter_info_for_target(mobile_hw, true);
        assert_eq!(p, SparePolicy::MOBILE_TBDR, "mobile hardware {}", mobile_hw.name);
        assert_eq!(p.max_targets, MOBILE_TBDR_MAX_SPARE_TARGETS);
        assert_eq!(p.max_bytes_for_bpp(4), 16 * 1024 * 1024);
        assert_eq!(p.max_bytes_for_bpp(8), 32 * 1024 * 1024);
        assert_eq!(p.trim_grace_frames, MOBILE_TBDR_SPARE_GRACE_FRAMES);
        assert_eq!(p.excess_trim_grace_frames, None);
    }
    assert_eq!(
        SparePolicy::for_adapter_info_for_target(&swiftshader, true),
        SparePolicy::STANDARD,
        "mobile software CPU adapter must not take MOBILE_TBDR",
    );
    for desktop_igpu in [&desktop_intel, &desktop_adreno] {
        let p = SparePolicy::for_adapter_info_for_target(desktop_igpu, false);
        assert_eq!(p, SparePolicy::INTEGRATED_GPU);
        assert_eq!(p.max_bytes_for_bpp(4), 2 * 1024 * 1024);
    }
    for desktop_apple in [
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0x106B, "Apple M4"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0, "Apple M4"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0, "Apple M1"),
    ] {
        let p = SparePolicy::for_adapter_info_for_target(&desktop_apple, false);
        assert_eq!(p, SparePolicy::APPLE_SILICON);
        assert_eq!(p.max_targets, APPLE_SILICON_MAX_SPARE_TARGETS);
        assert_eq!(p.max_bytes_for_bpp(4), 4 * 1024 * 1024);
        assert_eq!(p.max_bytes_for_bpp(8), 8 * 1024 * 1024);
        assert_eq!(p.trim_grace_frames, SPARE_TRIM_GRACE_FRAMES);
        assert_eq!(p.excess_trim_grace_frames, Some(APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES));
    }
    for non_hw_apple in [
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0, "Apple Paravirtual device"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::DiscreteGpu, 0, "Apple Paravirtual device"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0x106B, "Apple Paravirtual device GPU"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::VirtualGpu, 0x106B, "Apple M4"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::VirtualGpu, 0, "Apple M4"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::Cpu, 0x106B, "Apple M4"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::Cpu, 0, "Apple Software"),
    ] {
        assert_eq!(
            SparePolicy::for_adapter_info_for_target(&non_hw_apple, false),
            SparePolicy::STANDARD,
            "virtual/CPU/paravirtual Apple Metal adapter must stay on STANDARD: {} ({:?})",
            non_hw_apple.name,
            non_hw_apple.device_type,
        );
    }
    for intel_metal in [
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, rune_gpu::present_policy::INTEL_VENDOR_ID, "Intel(R) Iris(TM) Plus Graphics 655"),
        info(rune_gpu::Backend::Metal, rune_gpu::DeviceType::IntegratedGpu, 0, "Intel(R) UHD Graphics 630"),
    ] {
        assert_eq!(SparePolicy::for_adapter_info_for_target(&intel_metal, false), SparePolicy::INTEGRATED_GPU);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mobile_tbdr_retains_fullscreen_sheet_spare_across_reopen_and_releases_on_give_back() {
    crate::install_fx_bootstrap();
    use bytemuck::Zeroable;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let viewport = (1220u32, 2712u32);
    let sheet = [
        Instance::begin_layer(
            [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
            NO_CLIP,
            LayerSpec {
                opacity: 0.9,
                ..Default::default()
            },
        ),
        Instance {
            rect: [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
            fill: [0.1, 0.1, 0.12, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        },
        Instance::end_layer(),
    ];

    // 1. Mobile TBDR keeps the ~12.6 MiB (1280x2752 bucketed = 13.44 MiB) SDR target parked
    //    across sheet close, holds it past 120 frames, recycles it on reopen with zero new
    //    allocation, and drops it immediately on give_back().
    let mut mobile = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    if mobile.max_texture_dim < 2752 {
        return;
    }
    mobile.layers.spare_policy = SparePolicy::MOBILE_TBDR;
    mobile.prepare_layers(&device, &queue, &sheet, viewport);
    let allocs_after_first_open = mobile.layers_fx().allocations;
    assert_eq!(allocs_after_first_open, 1);
    mobile.prepare_layers(&device, &queue, &[], viewport);
    assert_eq!(mobile.spare_layers(), 1, "MOBILE_TBDR must retain 1220x2712 SDR sheet spare");
    let spare_bytes = <Renderer as crate::RendererFxAccessExt>::target_bytes(&mobile.layers_fx().spare[0]);
    assert!(spare_bytes >= u64::from(viewport.0) * u64::from(viewport.1) * 4);
    assert!(spare_bytes <= SparePolicy::MOBILE_TBDR.max_bytes_for_bpp(4));

    // Stays warm past desktop's 120-frame grace while foregrounded.
    let parked_stamp = mobile.layers_fx().spare[0].last_used;
    while mobile.layers_fx().frame_stamp < parked_stamp + SPARE_TRIM_GRACE_FRAMES + 32 {
        mobile.tick_retained_age_and_expire_spares(&device);
    }
    assert_eq!(
        mobile.spare_layers(),
        1,
        "MOBILE_TBDR spare must stay warm past 120 frames while foregrounded",
    );

    // Reopening the sheet recycles the parked spare with zero new texture allocation.
    mobile.prepare_layers(&device, &queue, &sheet, viewport);
    assert_eq!(mobile.spare_layers(), 0);
    assert_eq!(
        mobile.layers_fx().allocations,
        allocs_after_first_open,
        "reopening sheet must recycle spare without allocating a new texture",
    );

    // Offscreen -> Inline -> Offscreen (e.g. sheet settles to opacity 1.0 then animates
    // again) must also park and recycle through Planner::decide_with_target_cap without
    // hitting desktop's 8 MiB SDR cap or allocating a new texture.
    let inline_sheet = [
        Instance::begin_layer(
            [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
            NO_CLIP,
            LayerSpec {
                opacity: 1.0,
                ..Default::default()
            },
        ),
        sheet[1],
        Instance::end_layer(),
    ];
    mobile.prepare_layers(&device, &queue, &inline_sheet, viewport);
    assert_eq!(
        mobile.spare_layers(),
        1,
        "MOBILE_TBDR must park 1220x2712 target when sheet settles inline",
    );
    mobile.prepare_layers(&device, &queue, &sheet, viewport);
    assert_eq!(mobile.spare_layers(), 0);
    assert_eq!(
        mobile.layers_fx().allocations,
        allocs_after_first_open,
        "Offscreen -> Inline -> Offscreen must recycle parked sheet target with zero alloc",
    );

    // Closing and calling give_back() (rest / onTrimMemory / backgrounding) releases it.
    mobile.prepare_layers(&device, &queue, &[], viewport);
    assert_eq!(mobile.spare_layers(), 1);
    let mut resident = Default::default();
    let images = rune_image::pixels::ImageAtlas::default();
    mobile.give_back(false, &mut resident, &images);
    assert_eq!(mobile.spare_layers(), 0, "give_back() must release parked mobile spares");

    // 2. Desktop IntegratedGpu keeps its tight 2 MiB SDR cap and drops the 1220x2712 target.
    let mut igpu = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    igpu.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
    igpu.prepare_layers(&device, &queue, &sheet, viewport);
    igpu.prepare_layers(&device, &queue, &[], viewport);
    assert_eq!(
        igpu.spare_layers(),
        0,
        "desktop IntegratedGpu must keep its 2 MiB SDR cap and drop 1220x2712 targets",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn apple_silicon_policy_caps_burst_spares_and_trims_excess_bytes_after_grace() {
    crate::install_fx_bootstrap();
    use bytemuck::Zeroable;

    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mk_group = |x: f32, y: f32, w: f32, h: f32| -> [Instance; 3] {
        let rect = Instance {
            rect: [x, y, w, h],
            fill: [0.2, 0.5, 0.8, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        };
        [
            Instance::begin_layer(
                [x, y, w, h],
                NO_CLIP,
                LayerSpec {
                    opacity: 0.5,
                    ..Default::default()
                },
            ),
            rect,
            Instance::end_layer(),
        ]
    };

    // 1. Burst target cap is 16 (20 tiny layers cap to 16 immediately) and trims to 4 at age 16.
    let mut renderer = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    renderer.layers.spare_policy = SparePolicy::APPLE_SILICON;
    let burst: Vec<Instance> = (0..20)
        .flat_map(|i| mk_group((i as f32) * 28.0, 0.0, 24.0, 24.0))
        .collect();
    renderer.prepare_layers(&device, &queue, &burst, (600, 64));
    renderer.prepare_layers(&device, &queue, &[], (600, 64));
    assert_eq!(renderer.spare_layers(), APPLE_SILICON_MAX_SPARE_TARGETS);
    let burst_stamp = renderer.layers_fx().spare[0].last_used;
    while renderer.layers_fx().frame_stamp < burst_stamp + APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES - 1 {
        renderer.prepare_layers(&device, &queue, &[], (600, 64));
    }
    assert_eq!(renderer.spare_layers(), APPLE_SILICON_MAX_SPARE_TARGETS);
    renderer.prepare_layers(&device, &queue, &[], (600, 64));
    assert_eq!(renderer.spare_layers(), WARM_SPARE_TARGETS);

    // 2. Byte-aware excess trim with `spare.len() <= WARM_SPARE_TARGETS`: 3 x 500x240 SDR layers
    //    (512x256 = 512 KiB each = 1.5 MiB > 1 MiB warm floor) stay parked for < 16 frames, trim
    //    to 2 (1 MiB) on age 16, and keep those 2 warm through frame 119.
    let mut warm = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    warm.layers.spare_policy = SparePolicy::APPLE_SILICON;
    let trio: Vec<Instance> = (0..3)
        .flat_map(|i| mk_group((i as f32) * 512.0 + 4.0, 4.0, 500.0, 240.0))
        .collect();
    warm.prepare_layers(&device, &queue, &trio, (2048, 512));
    warm.prepare_layers(&device, &queue, &[], (2048, 512));
    assert_eq!(warm.spare_layers(), 3);
    assert_eq!(
        <Renderer as crate::RendererFxAccessExt>::target_bytes(&warm.layers_fx().spare[0]),
        512 * 256 * 4,
    );
    let trio_stamp = warm.layers_fx().spare[0].last_used;
    while warm.layers_fx().frame_stamp < trio_stamp + APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES - 1 {
        warm.prepare_layers(&device, &queue, &[], (2048, 512));
    }
    assert_eq!(warm.spare_layers(), 3);
    warm.prepare_layers(&device, &queue, &[], (2048, 512));
    assert_eq!(warm.spare_layers(), 2, "excess bytes above 1 MiB SDR warm floor must trim at age 16");
    let kept_bytes: u64 = warm
        .layers_fx()
        .spare
        .iter()
        .map(<Renderer as crate::RendererFxAccessExt>::target_bytes)
        .sum();
    assert_eq!(kept_bytes, warm_spare_bytes(4));
    while warm.layers_fx().frame_stamp < trio_stamp + SPARE_TRIM_GRACE_FRAMES - 1 {
        warm.prepare_layers(&device, &queue, &[], (2048, 512));
    }
    assert_eq!(warm.spare_layers(), 2, "spares within warm floor stay warm through 119 frames");

    // 3. Burst byte cap is 4 MiB SDR (3 x 1000x480 -> 1024x512 = 2 MiB each caps to 2 targets =
    //    4 MiB), and kept-layer tick cadence trims both at age 16 because each exceeds 1 MiB.
    let mut big = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    if big.max_texture_dim < 2048 {
        return;
    }
    big.layers.spare_policy = SparePolicy::APPLE_SILICON;
    let large: Vec<Instance> = [(4.0, 4.0), (1028.0, 4.0), (4.0, 516.0)]
        .into_iter()
        .flat_map(|(x, y)| mk_group(x, y, 1000.0, 480.0))
        .collect();
    big.prepare_layers(&device, &queue, &large, (2048, 1024));
    big.prepare_layers(&device, &queue, &[], (2048, 1024));
    assert_eq!(big.spare_layers(), 2);
    assert_eq!(
        <Renderer as crate::RendererFxAccessExt>::target_bytes(&big.layers_fx().spare[0]),
        1024 * 512 * 4,
    );
    let big_bytes: u64 = big
        .layers_fx()
        .spare
        .iter()
        .map(<Renderer as crate::RendererFxAccessExt>::target_bytes)
        .sum();
    assert_eq!(big_bytes, SparePolicy::APPLE_SILICON.max_bytes_for_bpp(4));
    let big_stamp = big.layers_fx().spare[0].last_used;
    while big.layers_fx().frame_stamp < big_stamp + APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES - 1 {
        big.tick_retained_age_and_expire_spares(&device);
    }
    assert_eq!(big.spare_layers(), 2);
    big.tick_retained_age_and_expire_spares(&device);
    assert_eq!(big.spare_layers(), 0, "oversized spares above warm floor must trim after 16 ticks");
}
