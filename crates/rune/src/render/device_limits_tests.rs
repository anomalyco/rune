//! Regression tests for `Gpu::required_device_limits` `max_non_sampler_bindings` capping
//! (`MAX_VIEWS = 16_384`), which sizes D3D12's static shader-visible descriptor heap on Windows.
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
