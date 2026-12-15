//! Minimum wgpu limits and feature checks for devices Rune draws with.

/// Minimum uniform buffer binding size Rune's blur passes bind (`layer_blur::Uniforms` is 2080 bytes).
const MIN_UNIFORM_BINDING_BYTES: u64 = 2080;
/// Minimum buffer size needed for globals, blur uniforms, and the initial instance buffer.
const MIN_BUFFER_BYTES: u64 = 4096;
/// Number of inter-stage shader variables `shader.wgsl` `struct Out` passes (`@location(0..=8)`).
const MIN_INTER_STAGE_VARIABLES: u32 = 9;

/// Checks that `limits` satisfies the minimum hardware limits Rune's renderer depends on.
pub(in crate::render) fn validate_wgpu_limits(limits: &rune_gpu::Limits) -> Result<(), String> {
    let min_tex = crate::text::ATLAS_SIZE;
    let min_attrs = crate::render::metallib::UBER_VERTEX_ATTRS.len() as u32;
    let min_stride = std::mem::size_of::<crate::render::Instance>() as u32;
    let checks_u32: [(&str, u32, u32); 12] = [
        ("max_texture_dimension_2d", limits.max_texture_dimension_2d, min_tex),
        ("max_bind_groups", limits.max_bind_groups, 1),
        ("max_bindings_per_bind_group", limits.max_bindings_per_bind_group, 5),
        ("max_uniform_buffers_per_shader_stage", limits.max_uniform_buffers_per_shader_stage, 2),
        ("max_sampled_textures_per_shader_stage", limits.max_sampled_textures_per_shader_stage, 3),
        ("max_samplers_per_shader_stage", limits.max_samplers_per_shader_stage, 1),
        ("max_dynamic_uniform_buffers_per_pipeline_layout", limits.max_dynamic_uniform_buffers_per_pipeline_layout, 1),
        ("max_vertex_buffers", limits.max_vertex_buffers, 1),
        ("max_vertex_attributes", limits.max_vertex_attributes, min_attrs),
        ("max_vertex_buffer_array_stride", limits.max_vertex_buffer_array_stride, min_stride),
        ("max_inter_stage_shader_variables", limits.max_inter_stage_shader_variables, MIN_INTER_STAGE_VARIABLES),
        ("max_color_attachments", limits.max_color_attachments, 1),
    ];
    for (name, actual, min) in checks_u32 {
        if actual < min {
            return Err(format!("wgpu device limit {name} is {actual}, but Rune requires at least {min}"));
        }
    }
    let checks_u64: [(&str, u64, u64); 2] = [
        ("max_uniform_buffer_binding_size", limits.max_uniform_buffer_binding_size, MIN_UNIFORM_BINDING_BYTES),
        ("max_buffer_size", limits.max_buffer_size, MIN_BUFFER_BYTES),
    ];
    for (name, actual, min) in checks_u64 {
        if actual < min {
            return Err(format!("wgpu device limit {name} is {actual}, but Rune requires at least {min}"));
        }
    }
    if limits.min_uniform_buffer_offset_alignment == 0 || limits.min_uniform_buffer_offset_alignment > 256 {
        return Err(format!(
            "wgpu device limit min_uniform_buffer_offset_alignment is {}, but Rune requires 1..=256",
            limits.min_uniform_buffer_offset_alignment,
        ));
    }
    Ok(())
}

/// Validates that an externally supplied `adapter` and `device` match and meet Rune's minimum
/// renderer limits and feature requirements.
pub(in crate::render) fn validate_wgpu_device(adapter: &rune_gpu::Adapter, device: &rune_gpu::Device) -> Result<(), String> {
    let adapter_info = adapter.get_info();
    let device_info = device.adapter_info();
    if adapter_info != device_info {
        return Err(format!(
            "wgpu device adapter ({}, {:?}) does not match the provided adapter ({}, {:?})",
            device_info.name, device_info.backend, adapter_info.name, adapter_info.backend,
        ));
    }
    if !adapter.features().contains(device.features()) {
        return Err("wgpu device enables features not supported by the provided adapter".into());
    }
    validate_wgpu_limits(&device.limits())
}
