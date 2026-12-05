//! Regression tests for `Gpu::required_device_limits` (`MAX_VIEWS = 16_384` descriptor-heap cap)
//! and startup GPU device limit overrides (`set_gpu_limits` / `App::gpu_limits`).
#![cfg(not(target_arch = "wasm32"))]

use super::{Gpu, MAX_VIEWS};

#[test]
fn required_device_limits_caps_max_non_sampler_bindings_at_16384() {
    assert_eq!(MAX_VIEWS, 16_384);

    for adapter_cap in [1_000_000, 65_536, 16_384] {
        let mut adapter = wgpu::Limits::default();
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
        let mut adapter = wgpu::Limits::default();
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
        let mut downlevel = wgpu::Limits::downlevel_defaults();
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
        |_adapter: &wgpu::Limits, _limits: &mut wgpu::Limits| {},
        |_| log.borrow_mut().push("install"),
        || log.borrow_mut().push("invalidate"),
    );
    assert_eq!(*log.borrow(), ["install", "invalidate"]);
}

#[test]
fn modifier_clamps_to_adapter_and_preserves_runes_baselines_across_targets() {
    let mut adapter = wgpu::Limits::default();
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
    let raised = crate::gpu::limits::apply_with(native_base.clone(), &adapter, wgpu::Features::empty(), |a, limits| {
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
    let with_imm = crate::gpu::limits::apply_with(native_imm_base, &adapter, wgpu::Features::IMMEDIATES, |_, limits| {
        limits.max_immediate_size = 0;
        limits.max_texture_array_layers = 1024;
    });
    assert_eq!(with_imm.max_immediate_size, 128);
    assert_eq!(with_imm.max_texture_array_layers, 1024);
    assert!(with_imm.check_limits(&adapter));

    // WebGPU baseline raises requested limits up to adapter while clamping non-power-of-two alignments.
    let mut webgpu_adapter = adapter.clone();
    webgpu_adapter.min_uniform_buffer_offset_alignment = 64;
    let webgpu_base = Gpu::webgpu_required_limits(&webgpu_adapter);
    let webgpu_raised = crate::gpu::limits::apply_with(webgpu_base, &webgpu_adapter, wgpu::Features::empty(), |_, limits| {
        limits.max_texture_array_layers = u32::MAX;
        limits.min_uniform_buffer_offset_alignment = 100;
    });
    assert_eq!(webgpu_raised.max_texture_array_layers, 2048);
    assert_eq!(webgpu_raised.min_uniform_buffer_offset_alignment, 128);
    assert!(webgpu_raised.check_limits(&webgpu_adapter));

    // WebGL2 baseline never exceeds WebGL2 adapter caps.
    let mut webgl2_adapter = wgpu::Limits::downlevel_webgl2_defaults();
    webgl2_adapter.max_texture_array_layers = 512;
    let webgl2_base = Gpu::webgl2_required_limits(&webgl2_adapter);
    let webgl2_raised = crate::gpu::limits::apply_with(webgl2_base, &webgl2_adapter, wgpu::Features::empty(), |_, limits| {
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
                gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("raised-array-layers"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: device_limits.max_texture_array_layers,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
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
                    gpu.device.features().contains(wgpu::Features::IMMEDIATES),
                    "free on the native backend, so always enabled",
                );
                assert_eq!(device_limits.max_immediate_size, adapter_limits.max_immediate_size);
                assert_eq!(
                    Gpu::required_device_limits_for(&adapter_limits, wgpu::Features::empty()).max_immediate_size,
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
            let webgpu = wgpu::Limits {
                max_texture_array_layers: 2048,
                max_immediate_size: 128,
                ..wgpu::Limits::default()
            };
            let got_webgpu = Gpu::webgpu_required_limits(&webgpu);
            assert_eq!(got_webgpu.max_texture_array_layers, 2048);
            assert_eq!(got_webgpu.max_immediate_size, 0);

            let mut webgl2 = wgpu::Limits::downlevel_webgl2_defaults();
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
                let renderer = super::super::Renderer::new(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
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
