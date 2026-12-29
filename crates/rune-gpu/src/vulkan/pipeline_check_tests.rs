use super::pipeline::{ColorTargetDesc, VertexBufferDesc};
use super::pipeline_check::{
    RenderPipelineCaps, VulkanPipelineLimits, check_requested_raster_features,
    clamp_pipeline_limits, first_non_renderable_color_target, mask_unsupported_raster_features,
    probe_immediate_features, probe_raster_features, resolve_device_limits, validate_color_targets,
    validate_multisample_count, validate_primitive_features, validate_vertex_input,
};
use super::query::validate::check_attachment_samples;
use super::{VulkanError, try_sample_count_to_vk, vk_ffi as vk};
use crate::types::{
    Features, Limits, PolygonMode, PrimitiveState, TextureFormat, VertexAttribute, VertexFormat,
    VertexStepMode,
};

fn default_pipeline_limits() -> VulkanPipelineLimits {
    let counts = vk::SampleCountFlags::TYPE_1
        | vk::SampleCountFlags::TYPE_2
        | vk::SampleCountFlags::TYPE_4
        | vk::SampleCountFlags::TYPE_8;
    VulkanPipelineLimits {
        max_vertex_input_attribute_offset: 2047,
        framebuffer_color_sample_counts: counts,
        framebuffer_depth_sample_counts: counts,
        framebuffer_stencil_sample_counts: counts,
        framebuffer_no_attachments_sample_counts: counts,
    }
}

fn default_caps() -> RenderPipelineCaps {
    let limits = Limits::defaults();
    RenderPipelineCaps {
        max_vertex_buffers: limits.max_vertex_buffers,
        max_vertex_attributes: limits.max_vertex_attributes,
        max_vertex_buffer_array_stride: limits.max_vertex_buffer_array_stride,
        max_color_attachments: limits.max_color_attachments,
        has_depth_clamp: true,
        has_fill_mode_non_solid: true,
        features: Features::DEPTH_CLIP_CONTROL
            | Features::POLYGON_MODE_LINE
            | Features::POLYGON_MODE_POINT,
        pipeline_limits: default_pipeline_limits(),
    }
}

#[test]
fn vertex_input_rejects_u64_stride_and_offset_truncation_alignment_and_limit_overflow() {
    let caps = default_caps();
    let ok_attr = [VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        shader_location: 0,
    }];

    // Stride values that would silently wrap to 16 or 0 via `as u32`, exceed limit, or miss 4B alignment.
    for bad_stride in [
        (1u64 << 32) + 16,
        1u64 << 32,
        u64::MAX,
        u64::from(caps.max_vertex_buffer_array_stride) + 4,
        2,
        6,
        14,
    ] {
        let vbs = [Some(VertexBufferDesc {
            array_stride: bad_stride,
            step_mode: VertexStepMode::Vertex,
            attributes: &ok_attr,
        })];
        assert!(
            matches!(validate_vertex_input(&vbs, &caps), Err(VulkanError::InvalidArgument(_))),
            "expected InvalidArgument for array_stride={bad_stride}",
        );
    }

    // Offset values that would silently wrap via `as u32` or exceed max_vertex_input_attribute_offset (2047).
    for bad_offset in [
        (1u64 << 32) + 16,
        1u64 << 32,
        u64::MAX,
        u64::from(caps.pipeline_limits.max_vertex_input_attribute_offset) + 1,
    ] {
        let bad_attrs = [VertexAttribute {
            format: VertexFormat::Float32,
            offset: bad_offset,
            shader_location: 0,
        }];
        let vbs = [Some(VertexBufferDesc {
            array_stride: 16,
            step_mode: VertexStepMode::Vertex,
            attributes: &bad_attrs,
        })];
        assert!(
            matches!(validate_vertex_input(&vbs, &caps), Err(VulkanError::InvalidArgument(_))),
            "expected InvalidArgument for offset={bad_offset}",
        );
    }

    // Even when hardware max_vertex_input_attribute_offset is u32::MAX, WebGPU stride cap still bounds offset.
    let mut high_hw_offset = caps;
    high_hw_offset.pipeline_limits.max_vertex_input_attribute_offset = u32::MAX;
    let over_stride_cap = [VertexAttribute {
        format: VertexFormat::Float32,
        offset: u64::from(high_hw_offset.max_vertex_buffer_array_stride) + 4,
        shader_location: 0,
    }];
    let vbs = [Some(VertexBufferDesc {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &over_stride_cap,
    })];
    assert!(matches!(
        validate_vertex_input(&vbs, &high_hw_offset),
        Err(VulkanError::InvalidArgument(_)),
    ));
}

#[test]
fn vertex_input_validates_attribute_count_locations_duplicates_and_preserves_sparse_slots() {
    let caps = default_caps();

    // Valid sparse slots (slot 0 = None, slot 1 = Vertex stride 0, slot 3 = Instance stride 2048).
    let a1 = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
    let a3 = [VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: u64::from(caps.pipeline_limits.max_vertex_input_attribute_offset),
        shader_location: caps.max_vertex_attributes - 1,
    }];
    let valid_vbs = [
        None,
        Some(VertexBufferDesc {
            array_stride: 0,
            step_mode: VertexStepMode::Vertex,
            attributes: &a1,
        }),
        None,
        Some(VertexBufferDesc {
            array_stride: u64::from(caps.max_vertex_buffer_array_stride),
            step_mode: VertexStepMode::Instance,
            attributes: &a3,
        }),
    ];
    let validated = validate_vertex_input(&valid_vbs, &caps).expect("valid sparse vertex input");
    assert_eq!(validated.required_vertex_slots, (1u32 << 1) | (1u32 << 3));
    assert_eq!(validated.bindings.len(), 2);
    assert_eq!(validated.bindings[0].binding, 1);
    assert_eq!(validated.bindings[0].stride, 0);
    assert_eq!(validated.bindings[1].binding, 3);
    assert_eq!(validated.bindings[1].stride, caps.max_vertex_buffer_array_stride);
    assert_eq!(validated.attributes.len(), 2);
    assert_eq!(validated.attributes[1].offset, caps.pipeline_limits.max_vertex_input_attribute_offset);

    // Exceeding max_vertex_attributes total across slots fails.
    let mut too_many = Vec::new();
    for i in 0..=caps.max_vertex_attributes {
        too_many.push(VertexAttribute {
            format: VertexFormat::Float32,
            offset: u64::from(i) * 4,
            shader_location: i % caps.max_vertex_attributes,
        });
    }
    let vbs_many = [Some(VertexBufferDesc {
        array_stride: 128,
        step_mode: VertexStepMode::Vertex,
        attributes: &too_many,
    })];
    assert!(matches!(
        validate_vertex_input(&vbs_many, &caps),
        Err(VulkanError::InvalidArgument(_)),
    ));

    // Out-of-range shader_location fails.
    let bad_loc = [VertexAttribute {
        format: VertexFormat::Float32,
        offset: 0,
        shader_location: caps.max_vertex_attributes,
    }];
    let vbs_loc = [Some(VertexBufferDesc {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &bad_loc,
    })];
    assert!(matches!(
        validate_vertex_input(&vbs_loc, &caps),
        Err(VulkanError::InvalidArgument(_)),
    ));

    // Duplicate shader_location across two slots fails.
    let dup_a = [VertexAttribute { format: VertexFormat::Float32, offset: 0, shader_location: 2 }];
    let dup_b = [VertexAttribute { format: VertexFormat::Float32, offset: 4, shader_location: 2 }];
    let vbs_dup = [
        Some(VertexBufferDesc { array_stride: 16, step_mode: VertexStepMode::Vertex, attributes: &dup_a }),
        Some(VertexBufferDesc { array_stride: 16, step_mode: VertexStepMode::Instance, attributes: &dup_b }),
    ];
    assert!(matches!(
        validate_vertex_input(&vbs_dup, &caps),
        Err(VulkanError::InvalidArgument(_)),
    ));

    // Exceeding max_vertex_buffers fails.
    let too_many_slots = vec![None; caps.max_vertex_buffers as usize + 1];
    assert!(matches!(
        validate_vertex_input(&too_many_slots, &caps),
        Err(VulkanError::InvalidArgument(_)),
    ));
}

#[test]
fn primitive_feature_guards_require_both_device_support_and_feature_flags() {
    let base = PrimitiveState::default();
    let mut no_caps = default_caps();
    no_caps.has_depth_clamp = false;
    no_caps.has_fill_mode_non_solid = false;
    no_caps.features = Features::empty();

    // Default solid fill + clipped depth always succeeds without optional features.
    assert!(validate_primitive_features(&base, &no_caps).is_ok());

    let unclipped = PrimitiveState { unclipped_depth: true, ..base };
    let line = PrimitiveState { polygon_mode: PolygonMode::Line, ..base };
    let point = PrimitiveState { polygon_mode: PolygonMode::Point, ..base };

    // Missing both hardware support and feature flag -> Unsupported.
    assert!(matches!(validate_primitive_features(&unclipped, &no_caps), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&line, &no_caps), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&point, &no_caps), Err(VulkanError::Unsupported(_))));

    // Hardware bit false even if feature flag present -> Unsupported.
    let mut hw_false = default_caps();
    hw_false.has_depth_clamp = false;
    hw_false.has_fill_mode_non_solid = false;
    assert!(matches!(validate_primitive_features(&unclipped, &hw_false), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&line, &hw_false), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&point, &hw_false), Err(VulkanError::Unsupported(_))));

    // Feature flag absent even if hardware bit true -> Unsupported.
    let mut flag_false = default_caps();
    flag_false.features = Features::empty();
    assert!(matches!(validate_primitive_features(&unclipped, &flag_false), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&line, &flag_false), Err(VulkanError::Unsupported(_))));
    assert!(matches!(validate_primitive_features(&point, &flag_false), Err(VulkanError::Unsupported(_))));

    // Both hardware bit and matching feature flag enabled -> Ok.
    let full = default_caps();
    assert!(validate_primitive_features(&unclipped, &full).is_ok());
    assert!(validate_primitive_features(&line, &full).is_ok());
    assert!(validate_primitive_features(&point, &full).is_ok());

    // Probing, requesting, and masking helpers agree on depth_clamp / fill_mode_non_solid.
    let unsupported_v10 = vk::PhysicalDeviceFeatures::default();
    assert_eq!(probe_raster_features(&unsupported_v10), Features::empty());
    assert!(check_requested_raster_features(Features::empty(), &unsupported_v10).is_ok());
    assert!(matches!(
        check_requested_raster_features(Features::DEPTH_CLIP_CONTROL, &unsupported_v10),
        Err(VulkanError::Unsupported(_)),
    ));
    assert!(matches!(
        check_requested_raster_features(Features::POLYGON_MODE_LINE, &unsupported_v10),
        Err(VulkanError::Unsupported(_)),
    ));
    assert!(matches!(
        check_requested_raster_features(Features::POLYGON_MODE_POINT, &unsupported_v10),
        Err(VulkanError::Unsupported(_)),
    ));

    let supported_v10 = vk::PhysicalDeviceFeatures {
        depth_clamp: vk::TRUE,
        fill_mode_non_solid: vk::TRUE,
        ..Default::default()
    };
    let probed = probe_raster_features(&supported_v10);
    assert!(probed.contains(Features::DEPTH_CLIP_CONTROL));
    assert!(probed.contains(Features::POLYGON_MODE_LINE | Features::POLYGON_MODE_POINT));
    assert!(check_requested_raster_features(probed, &supported_v10).is_ok());

    let mut masked = probed | Features::PIPELINE_CACHE;
    mask_unsupported_raster_features(&mut masked, false, false);
    assert_eq!(masked, Features::PIPELINE_CACHE);
}

#[test]
fn multisample_validation_rejects_invalid_and_hardware_unsupported_counts() {
    assert_eq!(try_sample_count_to_vk(1), Some(vk::SampleCountFlags::TYPE_1));
    assert_eq!(try_sample_count_to_vk(2), Some(vk::SampleCountFlags::TYPE_2));
    assert_eq!(try_sample_count_to_vk(4), Some(vk::SampleCountFlags::TYPE_4));
    assert_eq!(try_sample_count_to_vk(8), Some(vk::SampleCountFlags::TYPE_8));
    assert_eq!(try_sample_count_to_vk(16), Some(vk::SampleCountFlags::TYPE_16));
    for bad in [0, 3, 5, 6, 7, 15, 32, 64, u32::MAX] {
        assert_eq!(try_sample_count_to_vk(bad), None, "expected None for count={bad}");
    }

    let limits = default_pipeline_limits(); // supports 1, 2, 4, 8 (not 16)
    for bad in [0, 3, 32, u32::MAX] {
        assert!(
            matches!(
                validate_multisample_count(bad, true, None, limits),
                Err(VulkanError::InvalidArgument(_)),
            ),
            "expected InvalidArgument for count={bad}",
        );
        let mut expected = None;
        assert!(
            matches!(check_attachment_samples(&mut expected, bad), Err(VulkanError::InvalidArgument(_))),
            "expected render pass attachment sample rejection for count={bad}",
        );
    }

    // 16x is a valid Vulkan bit, but unsupported on this 8x-max GPU.
    assert!(matches!(
        validate_multisample_count(16, true, None, limits),
        Err(VulkanError::Unsupported(_)),
    ));
    assert_eq!(
        validate_multisample_count(1, true, Some(TextureFormat::Depth24PlusStencil8), limits).unwrap(),
        vk::SampleCountFlags::TYPE_1,
    );
    assert_eq!(
        validate_multisample_count(4, true, Some(TextureFormat::Depth24PlusStencil8), limits).unwrap(),
        vk::SampleCountFlags::TYPE_4,
    );

    // Depth-only vs stencil-only vs combined depth-stencil masks are checked per aspect.
    let split_limits = VulkanPipelineLimits {
        max_vertex_input_attribute_offset: 2047,
        framebuffer_color_sample_counts: vk::SampleCountFlags::TYPE_1 | vk::SampleCountFlags::TYPE_8,
        framebuffer_depth_sample_counts: vk::SampleCountFlags::TYPE_1 | vk::SampleCountFlags::TYPE_8,
        framebuffer_stencil_sample_counts: vk::SampleCountFlags::TYPE_1 | vk::SampleCountFlags::TYPE_4,
        framebuffer_no_attachments_sample_counts: vk::SampleCountFlags::TYPE_1,
    };
    assert_eq!(
        validate_multisample_count(8, true, Some(TextureFormat::Depth32Float), split_limits).unwrap(),
        vk::SampleCountFlags::TYPE_8,
    );
    assert!(matches!(
        validate_multisample_count(8, true, Some(TextureFormat::Depth24PlusStencil8), split_limits),
        Err(VulkanError::Unsupported(_)),
    ));
    assert!(matches!(
        validate_multisample_count(8, false, Some(TextureFormat::Stencil8), split_limits),
        Err(VulkanError::Unsupported(_)),
    ));
    assert!(matches!(
        validate_multisample_count(4, false, None, split_limits),
        Err(VulkanError::Unsupported(_)),
    ));
    assert_eq!(
        validate_multisample_count(1, false, None, split_limits).unwrap(),
        vk::SampleCountFlags::TYPE_1,
    );
}

#[test]
fn clamp_pipeline_limits_respects_smaller_physical_device_limits_and_preserves_defaults() {
    let defaults = Limits::defaults();
    let mut clamped = defaults.clone();
    let small_props = vk::PhysicalDeviceLimits {
        max_color_attachments: 4,
        max_vertex_input_bindings: 6,
        max_vertex_input_attributes: 12,
        max_vertex_input_binding_stride: 1024,
        ..Default::default()
    };
    clamp_pipeline_limits(&mut clamped, &small_props);
    assert_eq!(clamped.max_color_attachments, 4);
    assert_eq!(clamped.max_vertex_buffers, 6);
    assert_eq!(clamped.max_vertex_attributes, 12);
    assert_eq!(clamped.max_vertex_buffer_array_stride, 1024);

    // Larger hardware limits must not inflate defaults.
    let mut kept = defaults.clone();
    let large_props = vk::PhysicalDeviceLimits {
        max_color_attachments: 16,
        max_vertex_input_bindings: 32,
        max_vertex_input_attributes: 32,
        max_vertex_input_binding_stride: 4096,
        ..Default::default()
    };
    clamp_pipeline_limits(&mut kept, &large_props);
    assert_eq!(kept.max_color_attachments, defaults.max_color_attachments);
    assert_eq!(kept.max_vertex_buffers, defaults.max_vertex_buffers);
    assert_eq!(kept.max_vertex_attributes, defaults.max_vertex_attributes);
    assert_eq!(kept.max_vertex_buffer_array_stride, defaults.max_vertex_buffer_array_stride);
}

#[test]
fn live_render_pipeline_rejects_truncating_vertex_layout_and_invalid_multisample() {
    use super::exports;
    use crate::types::{
        ColorTargetState, ColorWrites, DeviceDescriptor, ErrorFilter, InstanceDescriptor,
        MultisampleState, PipelineCompilationOptions, RequestAdapterOptions, ShaderSource,
        VertexBufferLayout,
    };
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };
    #[cfg(feature = "wgsl-compiler")]
    crate::register_wgsl_compiler();
    let wgsl = r#"
@vertex fn vs_main(@location(0) pos: vec2<f32>) -> @builtin(position) vec4<f32> { return vec4<f32>(pos, 0.0, 1.0); }
@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }
"#;
    let shader = device.create_shader_module(crate::types::ShaderModuleDescriptor {
        label: Some("pipe_check_wgsl"),
        source: ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wgsl)),
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("pipe_check_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let target = ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    };
    let check_rejected = |buffers: &[Option<VertexBufferLayout<'_>>], count: u32, label: &str| {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let pipe = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pl),
            vertex: exports::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers,
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState { count, ..MultisampleState::default() },
            fragment: Some(exports::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &[Some(target.clone())],
            }),
            multiview_mask: None,
            cache: None,
        });
        assert!(pipe.0.raw.is_none(), "{label}: invalid pipeline must be rejected");
        assert!(
            rune_core::task::block_on(scope.pop()).is_some(),
            "{label}: expected validation error",
        );
    };

    let ok_attrs = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
    let wrap_stride = VertexBufferLayout {
        array_stride: (1u64 << 32) + 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &ok_attrs,
    };
    check_rejected(&[Some(wrap_stride)], 1, "u64_stride_wrap");

    let unaligned_stride = VertexBufferLayout {
        array_stride: 6,
        step_mode: VertexStepMode::Vertex,
        attributes: &ok_attrs,
    };
    check_rejected(&[Some(unaligned_stride)], 1, "unaligned_stride");

    let wrap_attrs = [VertexAttribute {
        format: VertexFormat::Float32x2,
        offset: (1u64 << 32) + 16,
        shader_location: 0,
    }];
    let wrap_offset = VertexBufferLayout {
        array_stride: 16,
        step_mode: VertexStepMode::Vertex,
        attributes: &wrap_attrs,
    };
    check_rejected(&[Some(wrap_offset)], 1, "u64_offset_wrap");

    let valid_vb = VertexBufferLayout {
        array_stride: 8,
        step_mode: VertexStepMode::Vertex,
        attributes: &ok_attrs,
    };
    for bad_samples in [0, 3, 32] {
        check_rejected(&[Some(valid_vb.clone())], bad_samples, "bad_samples");
    }
}

#[test]
fn resolve_device_limits_honors_lowered_requests_and_clamps_to_adapter() {
    let mut adapter = Limits::defaults();
    adapter.max_texture_dimension_2d = 16_384;
    adapter.max_non_sampler_bindings = 1_000_000;
    adapter.max_immediate_size = 128;
    adapter.max_color_attachments = 4;
    adapter.min_uniform_buffer_offset_alignment = 64;
    adapter.min_storage_buffer_offset_alignment = 128;

    let mut required = Limits::defaults();
    required.max_texture_dimension_2d = 4_096;
    required.max_non_sampler_bindings = 32_768;
    required.max_immediate_size = 0;
    required.max_color_attachments = 8;
    required.min_uniform_buffer_offset_alignment = 256;
    required.min_storage_buffer_offset_alignment = 32;

    let resolved = resolve_device_limits(&required, &adapter);
    assert_eq!(resolved.max_texture_dimension_2d, 4_096);
    assert_eq!(resolved.max_non_sampler_bindings, 32_768);
    assert_eq!(resolved.max_immediate_size, 0);
    assert_eq!(resolved.max_color_attachments, 4);
    assert_eq!(resolved.min_uniform_buffer_offset_alignment, 256);
    assert_eq!(resolved.min_storage_buffer_offset_alignment, 128);

    required.max_immediate_size = 16;
    assert_eq!(resolve_device_limits(&required, &adapter).max_immediate_size, 16);
    required.max_immediate_size = 256;
    assert_eq!(resolve_device_limits(&required, &adapter).max_immediate_size, 128);
}

#[test]
fn probe_immediate_features_requires_at_least_one_aligned_word() {
    for too_small in [0, 1, 3] {
        assert_eq!(probe_immediate_features(too_small), Features::empty());
    }
    for supported in [4, 128, 256] {
        assert_eq!(probe_immediate_features(supported), Features::IMMEDIATES);
    }
}

#[test]
fn validate_color_targets_rejects_non_renderable_and_excess_targets() {
    use crate::types::ColorWrites;

    let mk = |format| Some(ColorTargetDesc { format, blend: None, write_mask: ColorWrites::ALL });
    let mut caps = default_caps();
    caps.features = Features::empty();

    for ok in [
        TextureFormat::R8Unorm,
        TextureFormat::Rgba8Unorm,
        TextureFormat::Bgra8Unorm,
        TextureFormat::Bgra8UnormSrgb,
        TextureFormat::Rgb10a2Unorm,
        TextureFormat::Rgba16Float,
    ] {
        assert!(validate_color_targets(&[mk(ok)], &caps).is_ok(), "{ok:?} must be accepted");
    }

    for bad in [
        TextureFormat::R8Snorm,
        TextureFormat::Rg8Snorm,
        TextureFormat::Rgba8Snorm,
        TextureFormat::R16Snorm,
        TextureFormat::Rgb9e5Ufloat,
        TextureFormat::R64Uint,
        TextureFormat::Depth32Float,
        TextureFormat::Stencil8,
        TextureFormat::Bc1RgbaUnorm,
        TextureFormat::NV12,
    ] {
        assert_eq!(
            first_non_renderable_color_target(&[None, mk(bad)], Features::all()),
            Some((1, bad)),
            "{bad:?} must be rejected even with all features enabled",
        );
        assert!(matches!(
            validate_color_targets(&[mk(bad)], &caps),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }

    // Rg11b10Ufloat is color-renderable only when RG11B10UFLOAT_RENDERABLE is enabled.
    assert!(validate_color_targets(&[mk(TextureFormat::Rg11b10Ufloat)], &caps).is_err());
    caps.features = Features::RG11B10UFLOAT_RENDERABLE;
    assert!(validate_color_targets(&[mk(TextureFormat::Rg11b10Ufloat)], &caps).is_ok());

    let too_many: Vec<Option<ColorTargetDesc>> =
        (0..=caps.max_color_attachments).map(|_| None).collect();
    assert!(matches!(
        validate_color_targets(&too_many, &caps),
        Err(VulkanError::InvalidArgument(_)),
    ));
}

#[test]
fn live_device_honors_required_limits_and_rejects_non_renderable_color_target() {
    use super::exports;
    use crate::types::{DeviceDescriptor, InstanceDescriptor, RequestAdapterOptions};

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let adapter_limits = adapter.limits();
    let mut required_limits = Limits::defaults();
    required_limits.max_texture_dimension_2d = 1_024.min(adapter_limits.max_texture_dimension_2d);
    required_limits.max_non_sampler_bindings = 32_768.min(adapter_limits.max_non_sampler_bindings);
    required_limits.max_immediate_size = 0;
    let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        label: Some("limits_check"),
        required_limits: required_limits.clone(),
        ..DeviceDescriptor::default()
    })) else {
        return;
    };
    let got = device.limits();
    assert_eq!(got.max_texture_dimension_2d, required_limits.max_texture_dimension_2d);
    assert_eq!(got.max_non_sampler_bindings, required_limits.max_non_sampler_bindings);
    assert_eq!(got.max_immediate_size, 0);

    #[cfg(feature = "wgsl-compiler")]
    {
        use crate::types::{
            ColorTargetState, ColorWrites, ErrorFilter, MultisampleState,
            PipelineCompilationOptions, ShaderSource,
        };
        crate::register_wgsl_compiler();
        let wgsl = r#"
@vertex fn vs_main() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }
"#;
        let shader = device.create_shader_module(crate::types::ShaderModuleDescriptor {
            label: Some("bad_ct_wgsl"),
            source: ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wgsl)),
        });
        let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
            label: Some("bad_ct_pl"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let pipe = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some("bad_ct"),
            layout: Some(&pl),
            vertex: exports::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(exports::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &[Some(ColorTargetState {
                    format: TextureFormat::Rgba8Snorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        assert!(pipe.0.raw.is_none(), "Rgba8Snorm color target must be rejected");
        let err = rune_core::task::block_on(scope.pop()).expect("expected validation error");
        let msg = err.to_string();
        assert!(msg.contains("bad_ct") && msg.contains("not color-renderable"), "unexpected: {msg}");
    }
}
