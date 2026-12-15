//! Process-wide startup GPU device limit modifier.
//!
//! Lets apps raise `wgpu::Limits` fields up to the adapter's capabilities while preserving
//! Rune's own baseline minimums (such as `MAX_VIEWS` on native) and keeping feature-gated
//! limits disabled unless their corresponding `wgpu::Features` flag is enabled.

use std::sync::{Arc, Mutex};

/// Process-wide closure that adjusts requested device limits from `(adapter_limits, &mut limits)`.
pub type LimitsModifier = Arc<dyn Fn(&crate::Limits, &mut crate::Limits) + Send + Sync>;

static MODIFIER: Mutex<Option<LimitsModifier>> = Mutex::new(None);

/// Installs `modify` as the process-wide startup GPU limit modifier for devices created from now on.
pub fn set(modify: impl Fn(&crate::Limits, &mut crate::Limits) + Send + Sync + 'static) {
    *MODIFIER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(modify));
}

/// Clears any installed process-wide GPU limit modifier.
#[doc(hidden)]
pub fn clear() {
    *MODIFIER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Returns a clone of the currently installed modifier, releasing the lock before invoking it.
pub fn current() -> Option<LimitsModifier> {
    MODIFIER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Applies the currently installed process-wide limit modifier (if any) to `baseline`, clamping
/// every field to `[baseline, adapter]` and gating feature-dependent limits on `required_features`.
pub fn apply(
    baseline: crate::Limits,
    adapter: &crate::Limits,
    required_features: crate::Features,
) -> crate::Limits {
    match current() {
        Some(modify) => apply_with(baseline, adapter, required_features, modify.as_ref()),
        None => baseline,
    }
}

/// Applies `modify` to `baseline` for an adapter exposing `adapter` limits and `required_features`.
///
/// 1. Starts from `baseline` (Rune's own minimums), so raising one limit never silently raises
///    unrelated fields such as `max_non_sampler_bindings`.
/// 2. Rounds non-power-of-two buffer offset alignments up to the next power of two so WebGPU
///    never rejects an override.
/// 3. Clamps every field to `[baseline, adapter]`: never worse than Rune's baseline and never
///    better than `adapter`.
/// 4. Keeps feature-gated limits at `0` unless their corresponding feature is enabled in
///    `required_features`, so requesting `u32::MAX` or `*limits = adapter.clone()` cannot make
///    `request_device` fail.
pub fn apply_with(
    baseline: crate::Limits,
    adapter: &crate::Limits,
    required_features: crate::Features,
    modify: impl FnOnce(&crate::Limits, &mut crate::Limits),
) -> crate::Limits {
    let mut requested = baseline.clone();
    modify(adapter, &mut requested);
    resolve_requested(baseline, adapter, required_features, requested)
}

/// Non-generic body of [`apply_with`] (steps 2–4), so each `modify` closure type only
/// instantiates the thin shell above.
fn resolve_requested(
    baseline: crate::Limits,
    adapter: &crate::Limits,
    required_features: crate::Features,
    mut requested: crate::Limits,
) -> crate::Limits {
    requested.min_uniform_buffer_offset_alignment =
        normalize_alignment(requested.min_uniform_buffer_offset_alignment);
    requested.min_storage_buffer_offset_alignment =
        normalize_alignment(requested.min_storage_buffer_offset_alignment);
    let mut resolved = baseline.or_better_values_from(&requested.or_worse_values_from(adapter));
    gate_feature_limits(&mut resolved, required_features);
    resolved
}

/// Rounds a minimum offset alignment up to a power of two (worse/safer alignment); `0` becomes
/// `1` so clamping against the adapter yields the adapter's own alignment.
fn normalize_alignment(value: u32) -> u32 {
    if value.is_power_of_two() {
        value
    } else {
        value.checked_next_power_of_two().unwrap_or(u32::MAX)
    }
}

/// Zeroes feature-gated limits whose required `wgpu::Features` flag is absent from
/// `required_features` so `request_device` cannot fail when a modifier raises all limits.
fn gate_feature_limits(limits: &mut crate::Limits, required_features: crate::Features) {
    if !required_features.contains(crate::Features::IMMEDIATES) {
        limits.max_immediate_size = 0;
    }
    if !required_features.contains(crate::Features::MULTIVIEW) {
        limits.max_multiview_view_count = 0;
    }
    let any_binding_array = crate::Features::TEXTURE_BINDING_ARRAY
        | crate::Features::BUFFER_BINDING_ARRAY
        | crate::Features::STORAGE_RESOURCE_BINDING_ARRAY
        | crate::Features::ACCELERATION_STRUCTURE_BINDING_ARRAY;
    if !required_features.intersects(any_binding_array) {
        limits.max_binding_array_elements_per_shader_stage = 0;
        limits.max_binding_array_sampler_elements_per_shader_stage = 0;
    }
    if !required_features.contains(crate::Features::ACCELERATION_STRUCTURE_BINDING_ARRAY) {
        limits.max_binding_array_acceleration_structure_elements_per_shader_stage = 0;
    }
    if !required_features.contains(crate::Features::EXPERIMENTAL_MESH_SHADER) {
        limits.max_task_workgroup_total_count = 0;
        limits.max_task_workgroups_per_dimension = 0;
        limits.max_mesh_workgroup_total_count = 0;
        limits.max_mesh_workgroups_per_dimension = 0;
        limits.max_task_invocations_per_workgroup = 0;
        limits.max_task_invocations_per_dimension = 0;
        limits.max_mesh_invocations_per_workgroup = 0;
        limits.max_mesh_invocations_per_dimension = 0;
        limits.max_task_payload_size = 0;
        limits.max_mesh_output_vertices = 0;
        limits.max_mesh_output_primitives = 0;
        limits.max_mesh_output_layers = 0;
        limits.max_mesh_multiview_view_count = 0;
    } else if !required_features.contains(crate::Features::EXPERIMENTAL_MESH_SHADER_MULTIVIEW) {
        limits.max_mesh_multiview_view_count = 0;
    }
    if !required_features.contains(crate::Features::EXPERIMENTAL_RAY_QUERY) {
        limits.max_blas_primitive_count = 0;
        limits.max_blas_geometry_count = 0;
        limits.max_tlas_instance_count = 0;
        limits.max_acceleration_structures_per_shader_stage = 0;
    }
    if !required_features.contains(crate::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES) {
        limits.max_ray_dispatch_count = 0;
        limits.max_ray_recursion_depth = 0;
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
