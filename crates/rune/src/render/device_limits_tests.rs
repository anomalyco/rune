//! Regression tests for `Gpu::required_device_limits` (`MAX_VIEWS = 16_384` descriptor-heap cap)
//! and startup GPU device limit overrides (`set_gpu_limits` / `App::gpu_limits`).
#![cfg(not(target_arch = "wasm32"))]

use super::{Gpu, MAX_VIEWS};

#[test]
fn required_device_limits_caps_max_non_sampler_bindings_at_16384() {
    assert_eq!(MAX_VIEWS, 16_384);

    for adapter_cap in [1_000_000, 65_536, 16_384] {
        let mut adapter = rune_gpu::Limits::default();
        #[allow(clippy::field_reassign_with_default, reason = "wgpu::Limits is non_exhaustive: it can't be a literal")]
        {
            adapter.max_non_sampler_bindings = adapter_cap;
        }
        let requested = Gpu::required_device_limits(&adapter, 0);
        assert_eq!(
            requested.max_non_sampler_bindings, 16_384,
            "adapter cap {adapter_cap} must clamp to MAX_VIEWS (16_384)",
        );
        assert!(requested.check_limits(&adapter));
    }

    for smaller_cap in [8_192, 4_096, 1_024] {
        let mut adapter = rune_gpu::Limits::default();
        #[allow(clippy::field_reassign_with_default, reason = "wgpu::Limits is non_exhaustive: it can't be a literal")]
        {
            adapter.max_non_sampler_bindings = smaller_cap;
        }
        let requested = Gpu::required_device_limits(&adapter, 0);
        assert_eq!(
            requested.max_non_sampler_bindings, smaller_cap,
            "smaller adapter cap {smaller_cap} must not be exceeded",
        );
        assert!(requested.check_limits(&adapter));
    }

    // Downlevel fallback adapters follow the same `MAX_VIEWS.min(adapter_cap)` rule.
    for (adapter_cap, expected) in [(65_536, 16_384), (4_096, 4_096)] {
        let mut downlevel = rune_gpu::Limits::downlevel_defaults();
        downlevel.max_non_sampler_bindings = adapter_cap;
        let requested = Gpu::required_device_limits(&downlevel, 0);
        assert_eq!(requested.max_non_sampler_bindings, expected);
        assert!(requested.check_limits(&downlevel));
    }
}

#[test]
fn headless_device_requests_16384_max_non_sampler_bindings() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let adapter_cap = gpu.adapter.limits().max_non_sampler_bindings;
    let expected = MAX_VIEWS.min(adapter_cap);
    assert_eq!(
        gpu.device.limits().max_non_sampler_bindings,
        expected,
        "device must request MAX_VIEWS (16_384) clamped to adapter cap ({adapter_cap})",
    );
    assert!(gpu.device.limits().max_non_sampler_bindings <= 16_384);
    assert!(!gpu.is_lost());
}

#[test]
fn apply_gpu_limits_installs_before_invalidating_prewarm() {
    let log = std::cell::RefCell::new(Vec::new());
    super::apply_gpu_limits(
        |_adapter: &rune_gpu::Limits, _limits: &mut rune_gpu::Limits| {},
        |_| log.borrow_mut().push("install"),
        || log.borrow_mut().push("invalidate"),
    );
    assert_eq!(*log.borrow(), ["install", "invalidate"]);
}

#[test]
fn modifier_clamps_to_adapter_and_preserves_runes_baselines_across_targets() {
    let mut adapter = rune_gpu::Limits::default();
    #[allow(clippy::field_reassign_with_default, reason = "wgpu::Limits is non_exhaustive: it can't be a literal")]
    {
        adapter.max_texture_array_layers = 2048;
    }
    adapter.max_bind_groups = 8;
    adapter.max_non_sampler_bindings = 1_000_000;
    adapter.max_immediate_size = 128;
    adapter.max_buffer_size = 1 << 30;
    adapter.max_storage_buffer_binding_size = 512 << 20;

    // Native baseline keeps MAX_VIEWS (16,384) when raising an unrelated limit, clamps above
    // adapter caps, keeps Rune's minimums when lowered, and gates max_immediate_size.
    let native_base = Gpu::required_device_limits(&adapter, 0);
    let raised = crate::gpu::limits::apply_with(native_base.clone(), &adapter, rune_gpu::Features::empty(), |a, limits| {
        limits.max_texture_array_layers = a.max_texture_array_layers;
        limits.max_bind_groups = u32::MAX;
        limits.max_immediate_size = u32::MAX;
        limits.max_buffer_size = 1024;
    });
    assert_eq!(raised.max_texture_array_layers, 2048);
    assert_eq!(raised.max_bind_groups, 8);
    assert_eq!(raised.max_non_sampler_bindings, MAX_VIEWS);
    assert_eq!(raised.max_immediate_size, 0, "IMMEDIATES not enabled");
    assert_eq!(raised.max_buffer_size, adapter.max_buffer_size, "Rune's buffer baseline preserved");
    assert!(raised.check_limits(&adapter));

    // When IMMEDIATES is enabled, max_immediate_size is kept at adapter's cap.
    let native_imm_base = Gpu::required_device_limits(&adapter, adapter.max_immediate_size);
    let with_imm = crate::gpu::limits::apply_with(native_imm_base, &adapter, rune_gpu::Features::IMMEDIATES, |_, limits| {
        limits.max_immediate_size = 0;
        limits.max_texture_array_layers = 1024;
    });
    assert_eq!(with_imm.max_immediate_size, 128);
    assert_eq!(with_imm.max_texture_array_layers, 1024);
    assert!(with_imm.check_limits(&adapter));

    // WebGPU baseline adopts adapter alignment, caps baseline max_buffer_size at 256 MiB, and
    // lets modifiers raise buffer sizes and unrelated limits up to adapter caps.
    let mut webgpu_adapter = adapter.clone();
    webgpu_adapter.min_uniform_buffer_offset_alignment = 64;
    let webgpu_base = Gpu::webgpu_required_limits(&webgpu_adapter);
    assert_eq!(webgpu_base.max_buffer_size, 256 << 20);
    assert_eq!(webgpu_base.max_storage_buffer_binding_size, 256 << 20);
    assert_eq!(webgpu_base.min_uniform_buffer_offset_alignment, 64);
    let webgpu_raised = crate::gpu::limits::apply_with(webgpu_base, &webgpu_adapter, rune_gpu::Features::empty(), |a, limits| {
        limits.max_texture_array_layers = u32::MAX;
        limits.max_buffer_size = a.max_buffer_size;
        limits.max_storage_buffer_binding_size = a.max_storage_buffer_binding_size;
        limits.min_uniform_buffer_offset_alignment = 100;
    });
    assert_eq!(webgpu_raised.max_texture_array_layers, 2048);
    assert_eq!(webgpu_raised.max_buffer_size, 1 << 30);
    assert_eq!(webgpu_raised.max_storage_buffer_binding_size, 512 << 20);
    assert_eq!(webgpu_raised.min_uniform_buffer_offset_alignment, 64);
    assert!(webgpu_raised.check_limits(&webgpu_adapter));

    // WebGL2 baseline never exceeds WebGL2 adapter caps.
    let mut webgl2_adapter = rune_gpu::Limits::downlevel_webgl2_defaults();
    webgl2_adapter.max_texture_array_layers = 512;
    let webgl2_base = Gpu::webgl2_required_limits(&webgl2_adapter);
    let webgl2_raised = crate::gpu::limits::apply_with(webgl2_base, &webgl2_adapter, rune_gpu::Features::empty(), |_, limits| {
        limits.max_texture_array_layers = 4096;
        limits.max_color_attachments = 16;
    });
    assert_eq!(webgl2_raised.max_texture_array_layers, 512);
    assert_eq!(webgl2_raised.max_color_attachments, webgl2_adapter.max_color_attachments);
    assert!(webgl2_raised.check_limits(&webgl2_adapter));
}

#[test]
#[ignore]
fn gpu_limits_child() {
    let mode = crate::env::var("RUNE_TEST_GPU_LIMITS").expect("limits test mode");
    match mode.as_str() {
        "default" => {
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            assert_eq!(gpu.device.limits().max_texture_array_layers, 256);
            assert!(gpu.device.limits().max_non_sampler_bindings <= MAX_VIEWS);
        }
        "setter-raise-layers" => {
            crate::set_gpu_limits(|adapter, limits| {
                limits.max_texture_array_layers = adapter.max_texture_array_layers;
            });
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            let adapter_limits = gpu.adapter.limits();
            let device_limits = gpu.device.limits();
            assert_eq!(device_limits.max_texture_array_layers, adapter_limits.max_texture_array_layers);
            assert_eq!(
                device_limits.max_non_sampler_bindings,
                MAX_VIEWS.min(adapter_limits.max_non_sampler_bindings),
                "raising max_texture_array_layers must not raise max_non_sampler_bindings",
            );
            // Prove the raised layer limit actually allows creating a matching 2D texture array.
            let (tex, errors) = rune_gpu::health::with_error_scopes(&gpu.device, || {
                gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                    label: Some("raised-array-layers"),
                    size: rune_gpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: device_limits.max_texture_array_layers,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: rune_gpu::TextureDimension::D2,
                    format: rune_gpu::TextureFormat::Rgba8Unorm,
                    usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
            });
            assert!(errors.validation.is_none(), "unexpected validation error: {:?}", errors.validation);
            assert!(errors.memory.is_none(), "unexpected OOM error: {:?}", errors.memory);
            assert!(errors.internal.is_none(), "unexpected internal error: {:?}", errors.internal);
            drop(tex);
        }
        "app-builder-raise-layers" => {
            let _app = crate::App::new(crate::AppSpec::new("test", (40.0, 30.0), || (), |_, _| crate::el()))
                .gpu_limits(|_, limits| {
                    limits.max_texture_array_layers = u32::MAX;
                });
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            assert_eq!(
                gpu.device.limits().max_texture_array_layers,
                gpu.adapter.limits().max_texture_array_layers,
            );
        }
        "copy-adapter-safe" => {
            crate::set_gpu_limits(|adapter, limits| {
                *limits = adapter.clone();
                limits.max_immediate_size = u32::MAX;
            });
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            let adapter_limits = gpu.adapter.limits();
            let device_limits = gpu.device.limits();
            if crate::gpu::backend::native(&gpu.device) {
                // Rune's native Metal backend enables `IMMEDIATES` via `free_features`, so
                // `max_immediate_size` clamps to the adapter's cap (4096) when enabled and still
                // gates to 0 when `IMMEDIATES` is absent.
                assert!(
                    gpu.device.features().contains(rune_gpu::Features::IMMEDIATES),
                    "free on the native backend, so always enabled",
                );
                assert_eq!(device_limits.max_immediate_size, adapter_limits.max_immediate_size);
                assert_eq!(
                    Gpu::required_device_limits_for(&adapter_limits, rune_gpu::Features::empty()).max_immediate_size,
                    0,
                    "IMMEDIATES was not requested",
                );
            } else {
                assert_eq!(device_limits.max_immediate_size, 0, "IMMEDIATES was not requested");
            }
            assert_eq!(
                device_limits.max_texture_array_layers,
                adapter_limits.max_texture_array_layers,
            );
        }
        "web-paths" => {
            crate::set_gpu_limits(|_, limits| {
                limits.max_texture_array_layers = u32::MAX;
                limits.max_immediate_size = u32::MAX;
            });
            let webgpu = rune_gpu::Limits {
                max_texture_array_layers: 2048,
                max_immediate_size: 128,
                ..rune_gpu::Limits::default()
            };
            let got_webgpu = Gpu::webgpu_required_limits(&webgpu);
            assert_eq!(got_webgpu.max_texture_array_layers, 2048);
            assert_eq!(got_webgpu.max_immediate_size, 0);

            let mut webgl2 = rune_gpu::Limits::downlevel_webgl2_defaults();
            webgl2.max_texture_array_layers = 512;
            webgl2.max_immediate_size = 128;
            let got_webgl2 = Gpu::webgl2_required_limits(&webgl2);
            assert_eq!(got_webgl2.max_texture_array_layers, 512);
            assert_eq!(got_webgl2.max_immediate_size, 0);
        }
        "parked-invalidation" => {
            #[cfg(not(target_os = "macos"))]
            {
                let _prewarm = crate::render::lock_prewarm_for_test();
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer = super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);
                crate::set_gpu_limits(|adapter, limits| {
                    limits.max_texture_array_layers = adapter.max_texture_array_layers;
                });
                assert!(
                    super::super::prewarm::take().is_none(),
                    "updating gpu limits must discard any parked GPU",
                );
            }
        }
        other => panic!("unexpected RUNE_TEST_GPU_LIMITS: {other}"),
    }
}

/// Verifies `set_gpu_limits` and `App::gpu_limits` end-to-end in isolated child processes so
/// parallel tests never race on process-wide limit state or the parked warm-up slot.
#[test]
fn gpu_limits_reach_offscreen_device_and_invalidate_parked_gpu() {
    let exe = std::env::current_exe().expect("test binary path");
    for mode in [
        "default",
        "setter-raise-layers",
        "app-builder-raise-layers",
        "copy-adapter-safe",
        "web-paths",
        "parked-invalidation",
    ] {
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "render::device::limits_tests::gpu_limits_child",
                "--ignored",
                "--nocapture",
            ])
            .env("RUNE_TEST_GPU_LIMITS", mode)
            .output()
            .expect("spawn child test");
        assert!(
            output.status.success(),
            "mode={mode} failed: status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn required_device_limits_clamps_computeless_gles_adapters_within_caps() {
    // GLES ES 3.0 SwiftShader adapter without compute shaders (issue #4059): reports zero for all
    // compute and storage limits, 16 KiB UBOs, and stricter (larger) offset alignment.
    let gles_es3 = rune_gpu::Limits {
        max_uniform_buffer_binding_size: 16_384,
        max_uniform_buffers_per_shader_stage: 11,
        max_storage_buffers_per_shader_stage: 0,
        max_storage_textures_per_shader_stage: 0,
        max_dynamic_storage_buffers_per_pipeline_layout: 0,
        max_storage_buffer_binding_size: 0,
        max_compute_workgroups_per_dimension: 0,
        max_compute_workgroup_storage_size: 0,
        max_compute_invocations_per_workgroup: 0,
        max_compute_workgroup_size_x: 0,
        max_compute_workgroup_size_y: 0,
        max_compute_workgroup_size_z: 0,
        max_vertex_buffer_array_stride: 255,
        max_buffers_and_acceleration_structures_per_shader_stage: 19,
        min_uniform_buffer_offset_alignment: 256,
        min_storage_buffer_offset_alignment: 512,
        ..rune_gpu::Limits::downlevel_webgl2_defaults()
    };

    for (label, adapter) in [
        ("gles_es3_swiftshader", gles_es3.clone()),
        ("downlevel_webgl2_defaults", rune_gpu::Limits::downlevel_webgl2_defaults()),
    ] {
        let requested = Gpu::required_device_limits(&adapter, 0);
        assert_eq!(requested.max_compute_workgroups_per_dimension, 0, "{label}");
        assert_eq!(requested.max_compute_workgroup_storage_size, 0, "{label}");
        assert_eq!(requested.max_compute_invocations_per_workgroup, 0, "{label}");
        assert_eq!(requested.max_compute_workgroup_size_x, 0, "{label}");
        assert_eq!(requested.max_compute_workgroup_size_y, 0, "{label}");
        assert_eq!(requested.max_compute_workgroup_size_z, 0, "{label}");
        assert_eq!(requested.max_storage_buffers_per_shader_stage, 0, "{label}");
        assert_eq!(requested.max_storage_textures_per_shader_stage, 0, "{label}");
        assert_eq!(requested.max_dynamic_storage_buffers_per_pipeline_layout, 0, "{label}");
        assert_eq!(requested.min_storage_buffer_offset_alignment, adapter.min_storage_buffer_offset_alignment, "{label}");
        assert!(requested.check_limits(&adapter), "{label}: requested limits must never exceed adapter caps");
        assert!(
            super::super::gpu_loss::validate_wgpu_limits(&requested).is_ok(),
            "{label}: clamped GLES 3.0 limits must still satisfy Rune's fragment renderer minimums",
        );
    }

    // Adapter whose ONLY shortfall is max_compute_workgroups_per_dimension == 0 (desktop defaults
    // elsewhere) still clamps compute dispatch dimension to 0 without failing check_limits.
    let no_dispatch = rune_gpu::Limits {
        max_compute_workgroups_per_dimension: 0,
        ..rune_gpu::Limits::default()
    };
    let requested_no_dispatch = Gpu::required_device_limits_for(&no_dispatch, rune_gpu::Features::empty());
    assert_eq!(requested_no_dispatch.max_compute_workgroups_per_dimension, 0);
    assert!(requested_no_dispatch.check_limits(&no_dispatch));

    // A user set_gpu_limits modifier attempting to raise compute limits on a compute-less GLES
    // adapter must remain clamped to 0.
    let base = Gpu::required_device_limits_for(&gles_es3, rune_gpu::Features::empty());
    let modified = crate::gpu::limits::apply_with(base, &gles_es3, rune_gpu::Features::empty(), |_, limits| {
        limits.max_compute_workgroups_per_dimension = 65_535;
        limits.max_compute_workgroup_storage_size = 16_384;
        limits.max_compute_invocations_per_workgroup = 256;
        limits.min_uniform_buffer_offset_alignment = 64;
    });
    assert_eq!(modified.max_compute_workgroups_per_dimension, 0);
    assert_eq!(modified.max_compute_workgroup_storage_size, 0);
    assert_eq!(modified.max_compute_invocations_per_workgroup, 0);
    assert_eq!(modified.min_uniform_buffer_offset_alignment, 256);
    assert!(modified.check_limits(&gles_es3));

    // Desktop adapters retain default compute limits untouched.
    let desktop = rune_gpu::Limits::default();
    let requested_desktop = Gpu::required_device_limits_for(&desktop, rune_gpu::Features::empty());
    assert_eq!(requested_desktop.max_compute_workgroups_per_dimension, desktop.max_compute_workgroups_per_dimension);
    assert_eq!(requested_desktop.max_compute_workgroup_storage_size, desktop.max_compute_workgroup_storage_size);
    assert_eq!(requested_desktop.max_compute_invocations_per_workgroup, desktop.max_compute_invocations_per_workgroup);
    assert!(requested_desktop.check_limits(&desktop));
}

#[test]
fn webgpu_required_limits_clamps_mobile_adapters_and_caps_baseline_buffer_size() {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    // Mobile Safari / Android WebGPU adapter with tighter non-resolution limits, stricter buffer
    // alignments, smaller texture cap, and smaller buffer limits than wgpu::Limits::default().
    let mobile = rune_gpu::Limits {
        max_texture_dimension_1d: 4096,
        max_texture_dimension_2d: 4096,
        max_texture_dimension_3d: 256,
        max_texture_array_layers: 128,
        max_bind_groups: 4,
        max_storage_buffers_per_shader_stage: 4,
        max_storage_textures_per_shader_stage: 2,
        max_uniform_buffer_binding_size: 16_384,
        max_storage_buffer_binding_size: 64 * MIB,
        max_buffer_size: 128 * MIB,
        max_inter_stage_shader_variables: 12,
        max_color_attachments: 4,
        max_color_attachment_bytes_per_sample: 16,
        max_compute_workgroup_storage_size: 8_192,
        max_compute_invocations_per_workgroup: 128,
        max_compute_workgroups_per_dimension: 32_768,
        min_uniform_buffer_offset_alignment: 512,
        min_storage_buffer_offset_alignment: 512,
        ..rune_gpu::Limits::default()
    };

    let requested = Gpu::webgpu_required_limits_for(&mobile, rune_gpu::Features::empty());
    assert!(requested.check_limits(&mobile), "clamped mobile WebGPU limits must stay within adapter caps");
    assert_eq!(requested.max_texture_dimension_2d, 4096);
    assert_eq!(requested.max_storage_buffers_per_shader_stage, 4);
    assert_eq!(requested.max_uniform_buffer_binding_size, 16_384);
    assert_eq!(requested.max_inter_stage_shader_variables, 12);
    assert_eq!(requested.max_color_attachments, 4);
    assert_eq!(requested.max_compute_workgroup_storage_size, 8_192);
    assert_eq!(requested.min_uniform_buffer_offset_alignment, 512);
    assert_eq!(requested.min_storage_buffer_offset_alignment, 512);
    assert_eq!(requested.max_buffer_size, 128 * MIB);
    assert_eq!(requested.max_storage_buffer_binding_size, 64 * MIB);

    // High-memory mobile/desktop WebGPU adapter: baseline max_buffer_size caps at 256 MiB (with
    // max_storage_buffer_binding_size <= max_buffer_size), while App::gpu_limits can still opt in.
    let large = rune_gpu::Limits {
        max_texture_dimension_2d: 16_384,
        max_buffer_size: 4 * GIB,
        max_storage_buffer_binding_size: 2 * GIB,
        ..rune_gpu::Limits::default()
    };
    let baseline = Gpu::webgpu_required_limits_for(&large, rune_gpu::Features::empty());
    assert!(baseline.check_limits(&large));
    assert_eq!(baseline.max_texture_dimension_2d, 16_384);
    assert_eq!(baseline.max_buffer_size, 256 * MIB);
    assert_eq!(baseline.max_storage_buffer_binding_size, 256 * MIB);
    assert!(baseline.max_storage_buffer_binding_size <= baseline.max_buffer_size);

    let raised = crate::gpu::limits::apply_with(baseline, &large, rune_gpu::Features::empty(), |a, limits| {
        limits.max_buffer_size = a.max_buffer_size;
        limits.max_storage_buffer_binding_size = a.max_storage_buffer_binding_size;
    });
    assert_eq!(raised.max_buffer_size, 4 * GIB);
    assert_eq!(raised.max_storage_buffer_binding_size, 2 * GIB);
    assert!(raised.check_limits(&large));
}
