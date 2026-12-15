//! Unit tests for `crate::limits` clamping, alignment normalization, and feature gating.

use std::sync::Mutex;

use super::{apply, apply_with, clear, current, set};

static TEST_LOCK: Mutex<()> = Mutex::new(());

struct ResetGuard;
impl Drop for ResetGuard {
    fn drop(&mut self) {
        clear();
    }
}

fn desktop_adapter() -> crate::Limits {
    crate::Limits {
        max_texture_array_layers: 2048,
        max_bind_groups: 8,
        max_sampled_textures_per_shader_stage: 48,
        max_storage_buffers_per_shader_stage: 16,
        max_non_sampler_bindings: 1_000_000,
        max_immediate_size: 128,
        min_uniform_buffer_offset_alignment: 64,
        min_storage_buffer_offset_alignment: 32,
        max_multiview_view_count: 4,
        max_binding_array_elements_per_shader_stage: 500_000,
        max_binding_array_sampler_elements_per_shader_stage: 1_000,
        max_binding_array_acceleration_structure_elements_per_shader_stage: 16,
        max_mesh_output_vertices: 256,
        max_mesh_multiview_view_count: 4,
        max_blas_primitive_count: 1 << 24,
        max_ray_dispatch_count: 1 << 20,
        ..crate::Limits::default()
    }
}

fn runes_baseline(adapter: &crate::Limits) -> crate::Limits {
    crate::Limits {
        max_non_sampler_bindings: 16_384u32.min(adapter.max_non_sampler_bindings),
        max_buffer_size: adapter.max_buffer_size,
        max_storage_buffer_binding_size: adapter.max_storage_buffer_binding_size,
        ..crate::Limits::default()
    }
}

#[test]
fn raises_requested_fields_up_to_adapter_without_disturbing_unrelated_limits() {
    let adapter = desktop_adapter();
    let baseline = runes_baseline(&adapter);

    let resolved = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |a, limits| {
        limits.max_texture_array_layers = a.max_texture_array_layers;
        limits.max_bind_groups = u32::MAX;
    });

    assert_eq!(resolved.max_texture_array_layers, 2048);
    assert_eq!(resolved.max_bind_groups, 8, "u32::MAX clamps to adapter's cap");
    assert_eq!(
        resolved.max_non_sampler_bindings, 16_384,
        "raising unrelated limits must preserve Rune's 16,384 descriptor-heap cap",
    );
    assert!(resolved.check_limits(&adapter));
}

#[test]
fn preserves_runes_baseline_when_modifier_lowers_limits() {
    let adapter = desktop_adapter();
    let baseline = runes_baseline(&adapter);

    let resolved = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |_, limits| {
        limits.max_texture_array_layers = 16;
        limits.max_bind_groups = 1;
        limits.max_non_sampler_bindings = 512;
        limits.min_uniform_buffer_offset_alignment = 1024;
        limits.min_storage_buffer_offset_alignment = 512;
    });

    assert_eq!(resolved.max_texture_array_layers, baseline.max_texture_array_layers);
    assert_eq!(resolved.max_bind_groups, baseline.max_bind_groups);
    assert_eq!(resolved.max_non_sampler_bindings, baseline.max_non_sampler_bindings);
    assert_eq!(resolved.min_uniform_buffer_offset_alignment, baseline.min_uniform_buffer_offset_alignment);
    assert_eq!(resolved.min_storage_buffer_offset_alignment, baseline.min_storage_buffer_offset_alignment);
    assert!(resolved.check_limits(&adapter));
}

#[test]
fn explicit_non_sampler_bindings_raise_is_honored_and_clamped() {
    let adapter = desktop_adapter();
    let baseline = runes_baseline(&adapter);

    let raised = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |_, limits| {
        limits.max_non_sampler_bindings = 65_536;
    });
    assert_eq!(raised.max_non_sampler_bindings, 65_536);

    let clamped = apply_with(baseline, &adapter, crate::Features::empty(), |_, limits| {
        limits.max_non_sampler_bindings = u32::MAX;
    });
    assert_eq!(clamped.max_non_sampler_bindings, adapter.max_non_sampler_bindings);
}

#[test]
fn normalizes_buffer_offset_alignments_to_valid_powers_of_two_within_range() {
    let adapter = desktop_adapter(); // uniform=64, storage=32
    let baseline = runes_baseline(&adapter); // uniform=256, storage=256

    // Non-power-of-two rounds up safely within [adapter, baseline].
    let mid = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |_, limits| {
        limits.min_uniform_buffer_offset_alignment = 100;
        limits.min_storage_buffer_offset_alignment = 48;
    });
    assert_eq!(mid.min_uniform_buffer_offset_alignment, 128);
    assert_eq!(mid.min_storage_buffer_offset_alignment, 64);

    // Zero or better-than-adapter clamps to adapter's alignment.
    let best = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |_, limits| {
        limits.min_uniform_buffer_offset_alignment = 0;
        limits.min_storage_buffer_offset_alignment = 16;
    });
    assert_eq!(best.min_uniform_buffer_offset_alignment, 64);
    assert_eq!(best.min_storage_buffer_offset_alignment, 32);

    // Worse-than-baseline or u32::MAX preserves baseline.
    let worst = apply_with(baseline, &adapter, crate::Features::empty(), |_, limits| {
        limits.min_uniform_buffer_offset_alignment = u32::MAX;
        limits.min_storage_buffer_offset_alignment = 512;
    });
    assert_eq!(worst.min_uniform_buffer_offset_alignment, 256);
    assert_eq!(worst.min_storage_buffer_offset_alignment, 256);
}

#[test]
fn feature_gated_limits_stay_zero_unless_required_features_enable_them() {
    let adapter = desktop_adapter();
    let baseline = runes_baseline(&adapter);

    // Copying the entire adapter without enabling optional features must keep gated limits at 0.
    let no_features = apply_with(baseline.clone(), &adapter, crate::Features::empty(), |a, limits| {
        *limits = a.clone();
    });
    assert_eq!(no_features.max_immediate_size, 0);
    assert_eq!(no_features.max_multiview_view_count, 0);
    assert_eq!(no_features.max_binding_array_elements_per_shader_stage, 0);
    assert_eq!(no_features.max_binding_array_sampler_elements_per_shader_stage, 0);
    assert_eq!(no_features.max_binding_array_acceleration_structure_elements_per_shader_stage, 0);
    assert_eq!(no_features.max_mesh_output_vertices, 0);
    assert_eq!(no_features.max_mesh_multiview_view_count, 0);
    assert_eq!(no_features.max_blas_primitive_count, 0);
    assert_eq!(no_features.max_ray_dispatch_count, 0);
    assert_eq!(no_features.max_texture_array_layers, 2048);
    assert!(no_features.check_limits(&adapter));

    // Enabling specific features unlocks only their corresponding limits.
    let enabled = crate::Features::IMMEDIATES
        | crate::Features::MULTIVIEW
        | crate::Features::TEXTURE_BINDING_ARRAY
        | crate::Features::EXPERIMENTAL_MESH_SHADER;
    let with_features = apply_with(baseline, &adapter, enabled, |a, limits| {
        *limits = a.clone();
    });
    assert_eq!(with_features.max_immediate_size, 128);
    assert_eq!(with_features.max_multiview_view_count, 4);
    assert_eq!(with_features.max_binding_array_elements_per_shader_stage, 500_000);
    assert_eq!(with_features.max_binding_array_sampler_elements_per_shader_stage, 1_000);
    assert_eq!(with_features.max_binding_array_acceleration_structure_elements_per_shader_stage, 0);
    assert_eq!(with_features.max_mesh_output_vertices, 256);
    assert_eq!(with_features.max_mesh_multiview_view_count, 0, "requires EXPERIMENTAL_MESH_SHADER_MULTIVIEW");
    assert_eq!(with_features.max_blas_primitive_count, 0);
    assert_eq!(with_features.max_ray_dispatch_count, 0);
    assert!(with_features.check_limits(&adapter));
}

#[test]
fn process_wide_set_and_clear_round_trip() {
    let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = ResetGuard;
    let adapter = desktop_adapter();
    let baseline = runes_baseline(&adapter);

    clear();
    assert!(current().is_none());
    assert_eq!(
        apply(baseline.clone(), &adapter, crate::Features::empty()).max_texture_array_layers,
        256,
    );

    set(|a, limits| {
        limits.max_texture_array_layers = a.max_texture_array_layers;
    });
    assert!(current().is_some());
    assert_eq!(
        apply(baseline.clone(), &adapter, crate::Features::empty()).max_texture_array_layers,
        2048,
    );

    clear();
    assert_eq!(
        apply(baseline, &adapter, crate::Features::empty()).max_texture_array_layers,
        256,
    );
}
