//! Unit tests for DX12 adapter/device limits and texture extent validation.

use crate::types::{Extent3d, Features, Limits, TextureDimension};

use super::{
    D3D12_MAX_TEXTURE_ARRAY_LAYERS, D3D12_MAX_TEXTURE_DIMENSION_1D, D3D12_MAX_TEXTURE_DIMENSION_2D,
    D3D12_MAX_TEXTURE_DIMENSION_3D, GENERAL_HEAP_CAPACITY, adapter_limits, device_limits,
    resolve_device_limits, validate_texture_extent,
};

#[test]
fn adapter_limits_report_d3d12_texture_guarantees_and_preserve_defaults() {
    let adapter = adapter_limits();
    let defaults = Limits::default();

    assert_eq!(adapter.max_texture_dimension_1d, 16_384);
    assert_eq!(adapter.max_texture_dimension_2d, 16_384);
    assert_eq!(adapter.max_texture_dimension_3d, 2_048);
    assert_eq!(adapter.max_texture_array_layers, 2_048);
    assert_eq!(adapter.max_non_sampler_bindings, GENERAL_HEAP_CAPACITY);

    // Non-texture defaults must not move.
    assert_eq!(adapter.max_bind_groups, defaults.max_bind_groups);
    assert_eq!(adapter.max_buffer_size, defaults.max_buffer_size);
    assert_eq!(adapter.max_color_attachments, defaults.max_color_attachments);
    assert_eq!(
        adapter.min_uniform_buffer_offset_alignment,
        defaults.min_uniform_buffer_offset_alignment,
    );
    assert_eq!(
        adapter.min_storage_buffer_offset_alignment,
        defaults.min_storage_buffer_offset_alignment,
    );
    assert_eq!(adapter.max_immediate_size, defaults.max_immediate_size);
}

#[test]
fn device_limits_clamps_non_sampler_bindings_and_keeps_texture_caps() {
    assert_eq!(device_limits(0).max_non_sampler_bindings, 1);
    assert_eq!(device_limits(16_384).max_non_sampler_bindings, 16_384);
    assert_eq!(device_limits(32_768).max_non_sampler_bindings, 32_768);
    assert_eq!(device_limits(GENERAL_HEAP_CAPACITY).max_non_sampler_bindings, 65_536);
    assert_eq!(device_limits(1_000_000).max_non_sampler_bindings, 65_536);
    assert_eq!(device_limits(u32::MAX).max_non_sampler_bindings, 65_536);
    assert_eq!(device_limits(32_768).max_texture_dimension_1d, D3D12_MAX_TEXTURE_DIMENSION_1D);
    assert_eq!(device_limits(32_768).max_texture_dimension_2d, D3D12_MAX_TEXTURE_DIMENSION_2D);
    assert_eq!(device_limits(32_768).max_texture_dimension_3d, D3D12_MAX_TEXTURE_DIMENSION_3D);
    assert_eq!(device_limits(32_768).max_texture_array_layers, D3D12_MAX_TEXTURE_ARRAY_LAYERS);
}

#[test]
fn resolve_device_limits_honors_requests_up_to_adapter_caps_and_clamps_extremes() {
    let adapter = adapter_limits();

    // Default descriptor keeps WebGPU baseline texture dimensions while clamping views to the heap.
    let from_default = resolve_device_limits(&Limits::default());
    assert_eq!(from_default.max_texture_dimension_1d, 8_192);
    assert_eq!(from_default.max_texture_dimension_2d, 8_192);
    assert_eq!(from_default.max_texture_dimension_3d, 2_048);
    assert_eq!(from_default.max_texture_array_layers, 256);
    assert_eq!(from_default.max_non_sampler_bindings, GENERAL_HEAP_CAPACITY);

    // Requesting adapter resolution (as Rune's native baseline does via `using_resolution`) yields 16,384.
    let rune_baseline = Limits {
        max_non_sampler_bindings: 32_768,
        ..Limits::default().using_resolution(adapter.clone())
    };
    let resolved_baseline = resolve_device_limits(&rune_baseline);
    assert_eq!(resolved_baseline.max_texture_dimension_1d, 16_384);
    assert_eq!(resolved_baseline.max_texture_dimension_2d, 16_384);
    assert_eq!(resolved_baseline.max_texture_dimension_3d, 2_048);
    assert_eq!(resolved_baseline.max_texture_array_layers, 256);
    assert_eq!(resolved_baseline.max_non_sampler_bindings, 32_768);

    // Raising array layers via `limits::apply_with` reaches 2,048 without disturbing views.
    let raised = crate::limits::apply_with(rune_baseline, &adapter, Features::empty(), |a, l| {
        l.max_texture_array_layers = a.max_texture_array_layers;
    });
    let resolved_raised = resolve_device_limits(&raised);
    assert_eq!(resolved_raised.max_texture_dimension_2d, 16_384);
    assert_eq!(resolved_raised.max_texture_array_layers, 2_048);
    assert_eq!(resolved_raised.max_non_sampler_bindings, 32_768);

    // Values beyond D3D12 capabilities clamp to adapter limits; zero views clamps to 1; tighter
    // alignments clamp up to D3D12's 256-byte minimum.
    let extreme = Limits {
        max_texture_dimension_1d: 32_768,
        max_texture_dimension_2d: 32_768,
        max_texture_dimension_3d: 4_096,
        max_texture_array_layers: 8_192,
        max_non_sampler_bindings: 0,
        min_uniform_buffer_offset_alignment: 64,
        min_storage_buffer_offset_alignment: 32,
        ..Limits::default()
    };
    let clamped = resolve_device_limits(&extreme);
    assert_eq!(clamped.max_texture_dimension_1d, 16_384);
    assert_eq!(clamped.max_texture_dimension_2d, 16_384);
    assert_eq!(clamped.max_texture_dimension_3d, 2_048);
    assert_eq!(clamped.max_texture_array_layers, 2_048);
    assert_eq!(clamped.max_non_sampler_bindings, 1);
    assert_eq!(clamped.min_uniform_buffer_offset_alignment, 256);
    assert_eq!(clamped.min_storage_buffer_offset_alignment, 256);
    assert!(clamped.check_limits(&adapter));

    // Lowered texture limits (such as downlevel tests) are preserved.
    let lowered = resolve_device_limits(&Limits {
        max_texture_dimension_2d: 2_048,
        ..Limits::default()
    });
    assert_eq!(lowered.max_texture_dimension_2d, 2_048);
}

#[test]
fn validate_texture_extent_enforces_device_limits() {
    let adapter = adapter_limits();

    assert!(validate_texture_extent(
        TextureDimension::D1,
        Extent3d { width: 16_384, height: 1, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_ok());
    assert!(validate_texture_extent(
        TextureDimension::D1,
        Extent3d { width: 16_385, height: 1, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_err());
    assert!(validate_texture_extent(
        TextureDimension::D1,
        Extent3d { width: 16, height: 2, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_err());
    assert!(validate_texture_extent(
        TextureDimension::D1,
        Extent3d { width: 16, height: 1, depth_or_array_layers: 2 },
        &adapter,
    )
    .is_err());

    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 16_384, height: 16, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_ok());
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 16, height: 16_384, depth_or_array_layers: 2_048 },
        &adapter,
    )
    .is_ok());
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 16_385, height: 16, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_err());
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 16, height: 16_385, depth_or_array_layers: 1 },
        &adapter,
    )
    .is_err());
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 16, height: 16, depth_or_array_layers: 2_049 },
        &adapter,
    )
    .is_err());

    assert!(validate_texture_extent(
        TextureDimension::D3,
        Extent3d { width: 2_048, height: 2_048, depth_or_array_layers: 2_048 },
        &adapter,
    )
    .is_ok());
    assert!(validate_texture_extent(
        TextureDimension::D3,
        Extent3d { width: 16, height: 16, depth_or_array_layers: 2_049 },
        &adapter,
    )
    .is_err());

    // Lowered device limits reject textures exceeding the device's requested cap.
    let small = Limits { max_texture_dimension_2d: 2_048, ..adapter };
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 2_048, height: 2_048, depth_or_array_layers: 1 },
        &small,
    )
    .is_ok());
    assert!(validate_texture_extent(
        TextureDimension::D2,
        Extent3d { width: 2_049, height: 16, depth_or_array_layers: 1 },
        &small,
    )
    .is_err());
}
