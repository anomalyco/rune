//! GPU resource limits across Rune's direct GPU backends.

use core::cmp::Ordering;

macro_rules! with_limits {
    ($m:ident) => {
        $m!(max_texture_dimension_1d, Ordering::Less);
        $m!(max_texture_dimension_2d, Ordering::Less);
        $m!(max_texture_dimension_3d, Ordering::Less);
        $m!(max_texture_array_layers, Ordering::Less);
        $m!(max_bind_groups, Ordering::Less);
        $m!(max_bind_groups_plus_vertex_buffers, Ordering::Less);
        $m!(max_bindings_per_bind_group, Ordering::Less);
        $m!(max_dynamic_uniform_buffers_per_pipeline_layout, Ordering::Less);
        $m!(max_dynamic_storage_buffers_per_pipeline_layout, Ordering::Less);
        $m!(max_sampled_textures_per_shader_stage, Ordering::Less);
        $m!(max_samplers_per_shader_stage, Ordering::Less);
        $m!(max_storage_buffers_per_shader_stage, Ordering::Less);
        $m!(max_storage_textures_per_shader_stage, Ordering::Less);
        $m!(max_uniform_buffers_per_shader_stage, Ordering::Less);
        $m!(max_uniform_buffer_binding_size, Ordering::Less);
        $m!(max_storage_buffer_binding_size, Ordering::Less);
        $m!(max_vertex_buffers, Ordering::Less);
        $m!(max_buffer_size, Ordering::Less);
        $m!(max_vertex_attributes, Ordering::Less);
        $m!(max_vertex_buffer_array_stride, Ordering::Less);
        $m!(max_inter_stage_shader_variables, Ordering::Less);
        $m!(min_uniform_buffer_offset_alignment, Ordering::Greater);
        $m!(min_storage_buffer_offset_alignment, Ordering::Greater);
        $m!(max_color_attachments, Ordering::Less);
        $m!(max_color_attachment_bytes_per_sample, Ordering::Less);
        $m!(max_compute_workgroup_storage_size, Ordering::Less);
        $m!(max_compute_invocations_per_workgroup, Ordering::Less);
        $m!(max_compute_workgroup_size_x, Ordering::Less);
        $m!(max_compute_workgroup_size_y, Ordering::Less);
        $m!(max_compute_workgroup_size_z, Ordering::Less);
        $m!(max_compute_workgroups_per_dimension, Ordering::Less);
        $m!(max_immediate_size, Ordering::Less);
        $m!(max_non_sampler_bindings, Ordering::Less);
        $m!(max_multiview_view_count, Ordering::Less);
    };
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    pub max_texture_dimension_1d: u32,
    pub max_texture_dimension_2d: u32,
    pub max_texture_dimension_3d: u32,
    pub max_texture_array_layers: u32,
    pub max_bind_groups: u32,
    pub max_bind_groups_plus_vertex_buffers: u32,
    pub max_bindings_per_bind_group: u32,
    pub max_dynamic_uniform_buffers_per_pipeline_layout: u32,
    pub max_dynamic_storage_buffers_per_pipeline_layout: u32,
    pub max_sampled_textures_per_shader_stage: u32,
    pub max_samplers_per_shader_stage: u32,
    pub max_storage_buffers_per_shader_stage: u32,
    pub max_storage_textures_per_shader_stage: u32,
    pub max_uniform_buffers_per_shader_stage: u32,
    pub max_uniform_buffer_binding_size: u64,
    pub max_storage_buffer_binding_size: u64,
    pub max_vertex_buffers: u32,
    pub max_buffer_size: u64,
    pub max_vertex_attributes: u32,
    pub max_vertex_buffer_array_stride: u32,
    pub max_inter_stage_shader_variables: u32,
    pub min_uniform_buffer_offset_alignment: u32,
    pub min_storage_buffer_offset_alignment: u32,
    pub max_color_attachments: u32,
    pub max_color_attachment_bytes_per_sample: u32,
    pub max_compute_workgroup_storage_size: u32,
    pub max_compute_invocations_per_workgroup: u32,
    pub max_compute_workgroup_size_x: u32,
    pub max_compute_workgroup_size_y: u32,
    pub max_compute_workgroup_size_z: u32,
    pub max_compute_workgroups_per_dimension: u32,
    pub max_immediate_size: u32,
    pub max_non_sampler_bindings: u32,
    pub max_multiview_view_count: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Limits {
    #[must_use]
    pub const fn defaults() -> Self {
        Self {
            max_texture_dimension_1d: 8192,
            max_texture_dimension_2d: 8192,
            max_texture_dimension_3d: 2048,
            max_texture_array_layers: 256,
            max_bind_groups: 4,
            max_bind_groups_plus_vertex_buffers: 24,
            max_bindings_per_bind_group: 1000,
            max_dynamic_uniform_buffers_per_pipeline_layout: 8,
            max_dynamic_storage_buffers_per_pipeline_layout: 4,
            max_sampled_textures_per_shader_stage: 16,
            max_samplers_per_shader_stage: 16,
            max_storage_buffers_per_shader_stage: 8,
            max_storage_textures_per_shader_stage: 4,
            max_uniform_buffers_per_shader_stage: 12,
            max_uniform_buffer_binding_size: 64 << 10,
            max_storage_buffer_binding_size: 128 << 20,
            max_vertex_buffers: 8,
            max_buffer_size: 256 << 20,
            max_vertex_attributes: 16,
            max_vertex_buffer_array_stride: 2048,
            max_inter_stage_shader_variables: 16,
            min_uniform_buffer_offset_alignment: 256,
            min_storage_buffer_offset_alignment: 256,
            max_color_attachments: 8,
            max_color_attachment_bytes_per_sample: 32,
            max_compute_workgroup_storage_size: 16384,
            max_compute_invocations_per_workgroup: 256,
            max_compute_workgroup_size_x: 256,
            max_compute_workgroup_size_y: 256,
            max_compute_workgroup_size_z: 64,
            max_compute_workgroups_per_dimension: 65535,
            max_immediate_size: 0,
            max_non_sampler_bindings: 1_000_000,
            max_multiview_view_count: 0,
        }
    }

    #[must_use]
    pub const fn downlevel_defaults() -> Self {
        Self {
            max_texture_dimension_1d: 2048,
            max_texture_dimension_2d: 2048,
            max_texture_dimension_3d: 256,
            max_texture_array_layers: 256,
            max_bind_groups: 4,
            max_bind_groups_plus_vertex_buffers: 24,
            max_bindings_per_bind_group: 1000,
            max_dynamic_uniform_buffers_per_pipeline_layout: 8,
            max_dynamic_storage_buffers_per_pipeline_layout: 4,
            max_sampled_textures_per_shader_stage: 16,
            max_samplers_per_shader_stage: 16,
            max_storage_buffers_per_shader_stage: 4,
            max_storage_textures_per_shader_stage: 4,
            max_uniform_buffers_per_shader_stage: 12,
            max_uniform_buffer_binding_size: 16 << 10,
            max_storage_buffer_binding_size: 128 << 20,
            max_vertex_buffers: 8,
            max_buffer_size: 256 << 20,
            max_vertex_attributes: 16,
            max_vertex_buffer_array_stride: 2048,
            max_inter_stage_shader_variables: 15,
            min_uniform_buffer_offset_alignment: 256,
            min_storage_buffer_offset_alignment: 256,
            max_color_attachments: 4,
            max_color_attachment_bytes_per_sample: 32,
            max_compute_workgroup_storage_size: 16352,
            max_compute_invocations_per_workgroup: 256,
            max_compute_workgroup_size_x: 256,
            max_compute_workgroup_size_y: 256,
            max_compute_workgroup_size_z: 64,
            max_compute_workgroups_per_dimension: 65535,
            max_immediate_size: 0,
            max_non_sampler_bindings: 1_000_000,
            max_multiview_view_count: 0,
        }
    }

    #[must_use]
    pub const fn downlevel_webgl2_defaults() -> Self {
        Self {
            max_uniform_buffers_per_shader_stage: 11,
            max_storage_buffers_per_shader_stage: 0,
            max_storage_textures_per_shader_stage: 0,
            max_dynamic_storage_buffers_per_pipeline_layout: 0,
            max_storage_buffer_binding_size: 0,
            max_compute_workgroup_storage_size: 0,
            max_compute_invocations_per_workgroup: 0,
            max_compute_workgroup_size_x: 0,
            max_compute_workgroup_size_y: 0,
            max_compute_workgroup_size_z: 0,
            max_compute_workgroups_per_dimension: 0,
            max_color_attachments: 4,
            ..Self::downlevel_defaults()
        }
    }

    #[must_use]
    pub const fn unlimited() -> Self {
        Self {
            max_texture_dimension_1d: u32::MAX,
            max_texture_dimension_2d: u32::MAX,
            max_texture_dimension_3d: u32::MAX,
            max_texture_array_layers: u32::MAX,
            max_bind_groups: u32::MAX,
            max_bind_groups_plus_vertex_buffers: u32::MAX,
            max_bindings_per_bind_group: u32::MAX,
            max_dynamic_uniform_buffers_per_pipeline_layout: u32::MAX,
            max_dynamic_storage_buffers_per_pipeline_layout: u32::MAX,
            max_sampled_textures_per_shader_stage: u32::MAX,
            max_samplers_per_shader_stage: u32::MAX,
            max_storage_buffers_per_shader_stage: u32::MAX,
            max_storage_textures_per_shader_stage: u32::MAX,
            max_uniform_buffers_per_shader_stage: u32::MAX,
            max_uniform_buffer_binding_size: u64::MAX,
            max_storage_buffer_binding_size: u64::MAX,
            max_vertex_buffers: u32::MAX,
            max_buffer_size: u64::MAX,
            max_vertex_attributes: u32::MAX,
            max_vertex_buffer_array_stride: u32::MAX,
            max_inter_stage_shader_variables: u32::MAX,
            min_uniform_buffer_offset_alignment: 1,
            min_storage_buffer_offset_alignment: 1,
            max_color_attachments: u32::MAX,
            max_color_attachment_bytes_per_sample: u32::MAX,
            max_compute_workgroup_storage_size: u32::MAX,
            max_compute_invocations_per_workgroup: u32::MAX,
            max_compute_workgroup_size_x: u32::MAX,
            max_compute_workgroup_size_y: u32::MAX,
            max_compute_workgroup_size_z: u32::MAX,
            max_compute_workgroups_per_dimension: u32::MAX,
            max_immediate_size: u32::MAX,
            max_non_sampler_bindings: u32::MAX,
            max_multiview_view_count: u32::MAX,
        }
    }

    #[must_use]
    pub const fn using_resolution(self, other: Self) -> Self {
        Self {
            max_texture_dimension_1d: other.max_texture_dimension_1d,
            max_texture_dimension_2d: other.max_texture_dimension_2d,
            max_texture_dimension_3d: other.max_texture_dimension_3d,
            ..self
        }
    }

    #[must_use]
    pub const fn using_alignment(self, other: Self) -> Self {
        Self {
            min_uniform_buffer_offset_alignment: other.min_uniform_buffer_offset_alignment,
            min_storage_buffer_offset_alignment: other.min_storage_buffer_offset_alignment,
            ..self
        }
    }

    #[must_use]
    pub fn check_limits(&self, allowed: &Self) -> bool {
        let mut within = true;
        self.check_limits_with_fail_fn(allowed, true, |_, _, _| within = false);
        within
    }

    pub fn check_limits_with_fail_fn(
        &self,
        allowed: &Self,
        fatal: bool,
        mut fail_fn: impl FnMut(&'static str, u64, u64),
    ) {
        macro_rules! check_with_fail_fn {
            ($name:ident, $better_than:expr) => {
                let better: fn(_, _) -> bool = match $better_than {
                    Ordering::Less => |a, b| a < b,
                    Ordering::Greater => |a, b| a > b,
                    Ordering::Equal => unreachable!(),
                };
                if better(allowed.$name, self.$name) {
                    fail_fn(stringify!($name), self.$name as u64, allowed.$name as u64);
                    if fatal {
                        return;
                    }
                }
            };
        }
        with_limits!(check_with_fail_fn);
    }

    #[must_use]
    pub fn or_better_values_from(mut self, other: &Self) -> Self {
        macro_rules! better {
            ($name:ident, $ordering:expr) => {
                self.$name = match $ordering {
                    Ordering::Less => self.$name.max(other.$name),
                    Ordering::Greater => self.$name.min(other.$name),
                    Ordering::Equal => unreachable!(),
                };
            };
        }
        with_limits!(better);
        self
    }

    #[must_use]
    pub fn or_worse_values_from(mut self, other: &Self) -> Self {
        macro_rules! worse {
            ($name:ident, $ordering:expr) => {
                self.$name = match $ordering {
                    Ordering::Less => self.$name.min(other.$name),
                    Ordering::Greater => self.$name.max(other.$name),
                    Ordering::Equal => unreachable!(),
                };
            };
        }
        with_limits!(worse);
        self
    }

    #[must_use]
    pub const fn zero_native_only(mut self) -> Self {
        self.max_immediate_size = 0;
        self.max_non_sampler_bindings = 0;
        self.max_multiview_view_count = 0;
        self
    }
}
