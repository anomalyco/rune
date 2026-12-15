//! Parity tests verifying that `crate::types::*` matches `::wgpu::*` (wgpu-types 30.0.1)
//! bit-for-bit across formats, vertex attributes, limits, constants, bitflags, and helpers.

use crate::types as t;

macro_rules! check_bits {
    ($ty_t:ty, $ty_w:ty, [$($flag:ident),* $(,)?]) => {
        $(
            assert_eq!(
                <$ty_t>::$flag.bits(),
                <$ty_w>::$flag.bits(),
                concat!("bit mismatch for ", stringify!($ty_t), "::", stringify!($flag)),
            );
        )*
    };
}

macro_rules! check_limits_eq {
    ($a:expr, $b:expr, [$($field:ident),* $(,)?]) => {
        $(assert_eq!($a.$field, $b.$field, concat!("Limits::", stringify!($field)));)*
    };
}

macro_rules! fmt_pairs {
    ($($v:ident),* $(,)?) => {
        [
            $((t::TextureFormat::$v, ::wgpu::TextureFormat::$v),)*
            (
                t::TextureFormat::Astc { block: t::AstcBlock::B4x4, channel: t::AstcChannel::Unorm },
                ::wgpu::TextureFormat::Astc { block: ::wgpu::AstcBlock::B4x4, channel: ::wgpu::AstcChannel::Unorm },
            ),
            (
                t::TextureFormat::Astc { block: t::AstcBlock::B6x5, channel: t::AstcChannel::UnormSrgb },
                ::wgpu::TextureFormat::Astc { block: ::wgpu::AstcBlock::B6x5, channel: ::wgpu::AstcChannel::UnormSrgb },
            ),
            (
                t::TextureFormat::Astc { block: t::AstcBlock::B12x12, channel: t::AstcChannel::Hdr },
                ::wgpu::TextureFormat::Astc { block: ::wgpu::AstcBlock::B12x12, channel: ::wgpu::AstcChannel::Hdr },
            ),
        ]
    };
}

fn assert_limits_match(a: &t::Limits, b: &::wgpu::Limits) {
    check_limits_eq!(
        a,
        b,
        [
            max_texture_dimension_1d,
            max_texture_dimension_2d,
            max_texture_dimension_3d,
            max_texture_array_layers,
            max_bind_groups,
            max_bind_groups_plus_vertex_buffers,
            max_bindings_per_bind_group,
            max_dynamic_uniform_buffers_per_pipeline_layout,
            max_dynamic_storage_buffers_per_pipeline_layout,
            max_sampled_textures_per_shader_stage,
            max_samplers_per_shader_stage,
            max_storage_buffers_per_shader_stage,
            max_storage_textures_per_shader_stage,
            max_uniform_buffers_per_shader_stage,
            max_binding_array_elements_per_shader_stage,
            max_binding_array_acceleration_structure_elements_per_shader_stage,
            max_binding_array_sampler_elements_per_shader_stage,
            max_uniform_buffer_binding_size,
            max_storage_buffer_binding_size,
            max_vertex_buffers,
            max_buffer_size,
            max_vertex_attributes,
            max_vertex_buffer_array_stride,
            max_inter_stage_shader_variables,
            min_uniform_buffer_offset_alignment,
            min_storage_buffer_offset_alignment,
            max_color_attachments,
            max_color_attachment_bytes_per_sample,
            max_compute_workgroup_storage_size,
            max_compute_invocations_per_workgroup,
            max_compute_workgroup_size_x,
            max_compute_workgroup_size_y,
            max_compute_workgroup_size_z,
            max_compute_workgroups_per_dimension,
            max_immediate_size,
            max_non_sampler_bindings,
            max_task_workgroup_total_count,
            max_task_workgroups_per_dimension,
            max_mesh_workgroup_total_count,
            max_mesh_workgroups_per_dimension,
            max_task_invocations_per_workgroup,
            max_task_invocations_per_dimension,
            max_mesh_invocations_per_workgroup,
            max_mesh_invocations_per_dimension,
            max_task_payload_size,
            max_mesh_output_vertices,
            max_mesh_output_primitives,
            max_mesh_output_layers,
            max_mesh_multiview_view_count,
            max_blas_primitive_count,
            max_blas_geometry_count,
            max_tlas_instance_count,
            max_acceleration_structures_per_shader_stage,
            max_buffers_and_acceleration_structures_per_shader_stage,
            max_multiview_view_count,
            max_ray_dispatch_count,
            max_ray_recursion_depth,
        ]
    );
}

#[test]
fn alignment_and_query_constants_match_wgpu() {
    let pairs_u32 = [
        (
            t::COPY_BYTES_PER_ROW_ALIGNMENT,
            ::wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
        ),
        (
            t::IMMEDIATE_DATA_ALIGNMENT,
            ::wgpu::IMMEDIATE_DATA_ALIGNMENT,
        ),
        (
            t::STORAGE_BINDING_SIZE_ALIGNMENT,
            ::wgpu::wgt::STORAGE_BINDING_SIZE_ALIGNMENT,
        ),
        (t::QUERY_SET_MAX_QUERIES, ::wgpu::QUERY_SET_MAX_QUERIES),
        (t::QUERY_SIZE, ::wgpu::QUERY_SIZE),
        (
            t::MINIMUM_SUBGROUP_MIN_SIZE,
            ::wgpu::MINIMUM_SUBGROUP_MIN_SIZE,
        ),
        (
            t::MAXIMUM_SUBGROUP_MAX_SIZE,
            ::wgpu::MAXIMUM_SUBGROUP_MAX_SIZE,
        ),
        (
            t::TextureFormat::MAX_TARGET_PIXEL_BYTE_COST,
            ::wgpu::TextureFormat::MAX_TARGET_PIXEL_BYTE_COST,
        ),
    ];
    for (a, b) in pairs_u32 {
        assert_eq!(a, b);
    }
    let pairs_u64 = [
        (
            t::QUERY_RESOLVE_BUFFER_ALIGNMENT,
            ::wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT,
        ),
        (t::COPY_BUFFER_ALIGNMENT, ::wgpu::COPY_BUFFER_ALIGNMENT),
        (t::MAP_ALIGNMENT, ::wgpu::MAP_ALIGNMENT),
        (t::VERTEX_ALIGNMENT, ::wgpu::VERTEX_ALIGNMENT),
        (
            t::AABB_GEOMETRY_MIN_STRIDE,
            ::wgpu::wgt::AABB_GEOMETRY_MIN_STRIDE,
        ),
        (
            t::TRANSFORM_BUFFER_ALIGNMENT,
            ::wgpu::wgt::TRANSFORM_BUFFER_ALIGNMENT,
        ),
        (
            t::INSTANCE_BUFFER_ALIGNMENT,
            ::wgpu::wgt::INSTANCE_BUFFER_ALIGNMENT,
        ),
    ];
    for (a, b) in pairs_u64 {
        assert_eq!(a, b);
    }
}

#[test]
fn all_bitflags_match_wgpu_bit_values() {
    check_bits!(
        t::Backends,
        ::wgpu::Backends,
        [
            NOOP,
            VULKAN,
            GL,
            METAL,
            DX12,
            BROWSER_WEBGPU,
            PRIMARY,
            SECONDARY
        ]
    );
    assert_eq!(t::Backends::all().bits(), ::wgpu::Backends::all().bits());
    check_bits!(
        t::InstanceFlags,
        ::wgpu::InstanceFlags,
        [
            DEBUG,
            VALIDATION,
            DISCARD_HAL_LABELS,
            ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER,
            GPU_BASED_VALIDATION,
            VALIDATION_INDIRECT_CALL,
            AUTOMATIC_TIMESTAMP_NORMALIZATION,
            STRICT_WEBGPU_COMPLIANCE,
        ]
    );
    assert_eq!(
        t::InstanceFlags::debugging().bits(),
        ::wgpu::InstanceFlags::debugging().bits()
    );
    assert_eq!(
        t::InstanceFlags::default().bits(),
        ::wgpu::InstanceFlags::default().bits()
    );
    check_bits!(
        t::BufferUsages,
        ::wgpu::BufferUsages,
        [
            MAP_READ,
            MAP_WRITE,
            COPY_SRC,
            COPY_DST,
            INDEX,
            VERTEX,
            UNIFORM,
            STORAGE,
            INDIRECT,
            QUERY_RESOLVE,
            BLAS_INPUT,
            TLAS_INPUT,
        ]
    );
    check_bits!(
        t::BufferUses,
        ::wgpu::BufferUses,
        [
            MAP_READ,
            MAP_WRITE,
            COPY_SRC,
            COPY_DST,
            INDEX,
            VERTEX,
            UNIFORM,
            STORAGE_READ_ONLY,
            STORAGE_READ_WRITE,
            INDIRECT,
            QUERY_RESOLVE,
            ACCELERATION_STRUCTURE_SCRATCH,
            BOTTOM_LEVEL_ACCELERATION_STRUCTURE_INPUT,
            TOP_LEVEL_ACCELERATION_STRUCTURE_INPUT,
            ACCELERATION_STRUCTURE_QUERY,
            RAY_TRACING_PIPELINE_SHADER_DATA,
            INCLUSIVE,
            EXCLUSIVE,
        ]
    );
    check_bits!(
        t::TextureUsages,
        ::wgpu::TextureUsages,
        [
            COPY_SRC,
            COPY_DST,
            TEXTURE_BINDING,
            STORAGE_BINDING,
            RENDER_ATTACHMENT,
            TRANSIENT_ATTACHMENT,
            STORAGE_ATOMIC,
        ]
    );
    check_bits!(
        t::TextureUses,
        ::wgpu::TextureUses,
        [
            UNINITIALIZED,
            PRESENT,
            COPY_SRC,
            COPY_DST,
            RESOURCE,
            COLOR_TARGET,
            DEPTH_STENCIL_READ,
            DEPTH_STENCIL_WRITE,
            STORAGE_READ_ONLY,
            STORAGE_WRITE_ONLY,
            STORAGE_READ_WRITE,
            STORAGE_ATOMIC,
            TRANSIENT,
            INCLUSIVE,
            EXCLUSIVE,
            COMPLEX,
            UNKNOWN,
        ]
    );
    check_bits!(
        t::TextureChannel,
        ::wgpu::TextureChannel,
        [
            RED,
            GREEN,
            BLUE,
            ALPHA,
            STENCIL,
            DEPTH,
            LUMINANCE,
            CHROMINANCE_BLUE,
            CHROMINANCE_RED,
            RG,
            RGB,
            RGBA,
            DEPTH_STENCIL,
            LUMINANCE_CHROMINANCE,
        ]
    );
    check_bits!(
        t::TextureFormatFeatureFlags,
        ::wgpu::TextureFormatFeatureFlags,
        [
            FILTERABLE,
            MULTISAMPLE_X2,
            MULTISAMPLE_X4,
            MULTISAMPLE_X8,
            MULTISAMPLE_X16,
            MULTISAMPLE_RESOLVE,
            STORAGE_READ_ONLY,
            STORAGE_WRITE_ONLY,
            STORAGE_READ_WRITE,
            STORAGE_ATOMIC,
            BLENDABLE,
        ]
    );
    check_bits!(
        t::ShaderStages,
        ::wgpu::ShaderStages,
        [
            NONE,
            VERTEX,
            FRAGMENT,
            COMPUTE,
            VERTEX_FRAGMENT,
            TASK,
            MESH,
            RAY_GENERATION,
            ANY_HIT,
            CLOSEST_HIT,
            MISS,
        ]
    );
    check_bits!(
        t::ColorWrites,
        ::wgpu::ColorWrites,
        [RED, GREEN, BLUE, ALPHA, COLOR, ALL]
    );
    check_bits!(
        t::DownlevelFlags,
        ::wgpu::DownlevelFlags,
        [
            COMPUTE_SHADERS,
            FRAGMENT_WRITABLE_STORAGE,
            INDIRECT_EXECUTION,
            BASE_VERTEX,
            READ_ONLY_DEPTH_STENCIL,
            NON_POWER_OF_TWO_MIPMAPPED_TEXTURES,
            CUBE_ARRAY_TEXTURES,
            COMPARISON_SAMPLERS,
            INDEPENDENT_BLEND,
            VERTEX_STORAGE,
            ANISOTROPIC_FILTERING,
            FRAGMENT_STORAGE,
            MULTISAMPLED_SHADING,
            DEPTH_TEXTURE_AND_BUFFER_COPIES,
            WEBGPU_TEXTURE_FORMAT_SUPPORT,
            BUFFER_BINDINGS_NOT_16_BYTE_ALIGNED,
            UNRESTRICTED_INDEX_BUFFER,
            FULL_DRAW_INDEX_UINT32,
            DEPTH_BIAS_CLAMP,
            VIEW_FORMATS,
            UNRESTRICTED_EXTERNAL_TEXTURE_COPIES,
            SURFACE_VIEW_FORMATS,
            NONBLOCKING_QUERY_RESOLVE,
            SHADER_F16_IN_F32,
            MSL2_1,
            TEXTURE_COMPRESSION,
        ]
    );
    assert_eq!(
        t::DownlevelFlags::compliant().bits(),
        ::wgpu::DownlevelFlags::compliant().bits()
    );
    check_bits!(
        t::PipelineStatisticsTypes,
        ::wgpu::PipelineStatisticsTypes,
        [
            VERTEX_SHADER_INVOCATIONS,
            CLIPPER_INVOCATIONS,
            CLIPPER_PRIMITIVES_OUT,
            FRAGMENT_SHADER_INVOCATIONS,
            COMPUTE_SHADER_INVOCATIONS,
        ]
    );
    check_bits!(
        t::SurfaceColorSpaces,
        ::wgpu::SurfaceColorSpaces,
        [
            SRGB,
            EXTENDED_SRGB_LINEAR,
            DISPLAY_P3,
            BT2100_PQ,
            BT2100_HLG,
            EXTENDED_SRGB,
            EXTENDED_DISPLAY_P3,
        ]
    );
    check_bits!(
        t::AccelerationStructureFlags,
        ::wgpu::AccelerationStructureFlags,
        [
            ALLOW_UPDATE,
            ALLOW_COMPACTION,
            PREFER_FAST_TRACE,
            PREFER_FAST_BUILD,
            LOW_MEMORY,
            USE_TRANSFORM,
            ALLOW_RAY_HIT_VERTEX_RETURN,
        ]
    );
    check_bits!(
        t::AccelerationStructureGeometryFlags,
        ::wgpu::AccelerationStructureGeometryFlags,
        [OPAQUE, NO_DUPLICATE_ANY_HIT_INVOCATION,]
    );
    check_bits!(
        t::WgslLanguageFeatures,
        ::wgpu::WgslLanguageFeatures,
        [
            ReadOnlyAndReadWriteStorageTextures,
            Packed4x8IntegerDotProduct,
            UnrestrictedPointerParameters,
            PointerCompositeAccess,
        ]
    );
}

#[test]
fn feature_flags_and_masks_match_wgpu() {
    check_bits!(
        t::FeaturesWebGPU,
        ::wgpu::FeaturesWebGPU,
        [
            DEPTH_CLIP_CONTROL,
            DEPTH32FLOAT_STENCIL8,
            TEXTURE_COMPRESSION_BC,
            TEXTURE_COMPRESSION_BC_SLICED_3D,
            TEXTURE_COMPRESSION_ETC2,
            TEXTURE_COMPRESSION_ASTC,
            TEXTURE_COMPRESSION_ASTC_SLICED_3D,
            TIMESTAMP_QUERY,
            INDIRECT_FIRST_INSTANCE,
            SHADER_F16,
            RG11B10UFLOAT_RENDERABLE,
            BGRA8UNORM_STORAGE,
            FLOAT32_FILTERABLE,
            FLOAT32_BLENDABLE,
            DUAL_SOURCE_BLENDING,
            CLIP_DISTANCES,
            IMMEDIATES,
            PRIMITIVE_INDEX,
        ]
    );
    check_bits!(
        t::FeaturesWGPU,
        ::wgpu::FeaturesWGPU,
        [
            SHADER_FLOAT32_ATOMIC,
            TEXTURE_FORMAT_16BIT_NORM,
            TEXTURE_COMPRESSION_ASTC_HDR,
            TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            PIPELINE_STATISTICS_QUERY,
            TIMESTAMP_QUERY_INSIDE_ENCODERS,
            TIMESTAMP_QUERY_INSIDE_PASSES,
            MAPPABLE_PRIMARY_BUFFERS,
            TEXTURE_BINDING_ARRAY,
            BUFFER_BINDING_ARRAY,
            STORAGE_RESOURCE_BINDING_ARRAY,
            SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
            STORAGE_TEXTURE_ARRAY_NON_UNIFORM_INDEXING,
            PARTIALLY_BOUND_BINDING_ARRAY,
            MULTI_DRAW_INDIRECT_COUNT,
            ADDRESS_MODE_CLAMP_TO_ZERO,
            ADDRESS_MODE_CLAMP_TO_BORDER,
            POLYGON_MODE_LINE,
            POLYGON_MODE_POINT,
            CONSERVATIVE_RASTERIZATION,
            VERTEX_WRITABLE_STORAGE,
            CLEAR_TEXTURE,
            EXPERIMENTAL_RAY_TRACING_PIPELINES,
            MULTIVIEW,
            VERTEX_ATTRIBUTE_64BIT,
            TEXTURE_ATOMIC,
            TEXTURE_FORMAT_NV12,
            TEXTURE_FORMAT_P010,
            EXTERNAL_TEXTURE,
            EXPERIMENTAL_RAY_QUERY,
            SHADER_F64,
            SHADER_I16,
            VULKAN_EXTERNAL_MEMORY_FD,
            SHADER_EARLY_DEPTH_TEST,
            SHADER_INT64,
            SUBGROUP,
            SUBGROUP_VERTEX,
            SUBGROUP_BARRIER,
            PIPELINE_CACHE,
            SHADER_INT64_ATOMIC_MIN_MAX,
            SHADER_INT64_ATOMIC_ALL_OPS,
            VULKAN_GOOGLE_DISPLAY_TIMING,
            VULKAN_EXTERNAL_MEMORY_WIN32,
            TEXTURE_INT64_ATOMIC,
            UNIFORM_BUFFER_BINDING_ARRAYS,
            EXPERIMENTAL_MESH_SHADER,
            EXPERIMENTAL_RAY_HIT_VERTEX_RETURN,
            EXPERIMENTAL_MESH_SHADER_MULTIVIEW,
            EXTENDED_ACCELERATION_STRUCTURE_VERTEX_FORMATS,
            PASSTHROUGH_SHADERS,
            SHADER_BARYCENTRICS,
            SELECTIVE_MULTIVIEW,
            EXPERIMENTAL_MESH_SHADER_POINTS,
            MULTISAMPLE_ARRAY,
            EXPERIMENTAL_COOPERATIVE_MATRIX,
            SHADER_PER_VERTEX,
            SHADER_DRAW_INDEX,
            ACCELERATION_STRUCTURE_BINDING_ARRAY,
            MEMORY_DECORATION_COHERENT,
            MEMORY_DECORATION_VOLATILE,
            VULKAN_EXTERNAL_MEMORY_DMA_BUF,
        ]
    );
    for (tf, wf) in [
        (
            t::Features::all_webgpu_mask(),
            ::wgpu::Features::all_webgpu_mask(),
        ),
        (
            t::Features::all_native_mask(),
            ::wgpu::Features::all_native_mask(),
        ),
        (
            t::Features::all_experimental_mask(),
            ::wgpu::Features::all_experimental_mask(),
        ),
    ] {
        assert_eq!(tf.features_webgpu.bits(), wf.features_webgpu.bits());
        assert_eq!(tf.features_wgpu.bits(), wf.features_wgpu.bits());
    }
    let mut f = t::Features::SHADER_F16 | t::Features::CLEAR_TEXTURE;
    assert_eq!(t::Features::from_bits(f.bits()), Some(f));
    assert_eq!(f.iter().count(), 2);
    f.toggle(t::Features::SHADER_F16);
    assert_eq!(f, t::Features::CLEAR_TEXTURE);
}

#[test]
fn limits_presets_and_helpers_match_wgpu() {
    for (tl, wl) in [
        (t::Limits::default(), ::wgpu::Limits::default()),
        (
            t::Limits::downlevel_defaults(),
            ::wgpu::Limits::downlevel_defaults(),
        ),
        (
            t::Limits::downlevel_webgl2_defaults(),
            ::wgpu::Limits::downlevel_webgl2_defaults(),
        ),
        (t::Limits::unlimited(), ::wgpu::Limits::unlimited()),
        (
            t::Limits::default().using_resolution(t::Limits::downlevel_defaults()),
            ::wgpu::Limits::default().using_resolution(::wgpu::Limits::downlevel_defaults()),
        ),
        (
            t::Limits::default().using_alignment(t::Limits::unlimited()),
            ::wgpu::Limits::default().using_alignment(::wgpu::Limits::unlimited()),
        ),
        (
            t::Limits::default().using_minimum_supported_acceleration_structure_values(),
            ::wgpu::Limits::default().using_minimum_supported_acceleration_structure_values(),
        ),
        (
            t::Limits::default().using_recommended_minimum_mesh_shader_values(),
            ::wgpu::Limits::default().using_recommended_minimum_mesh_shader_values(),
        ),
        (
            t::Limits::downlevel_defaults().or_better_values_from(&t::Limits::default()),
            ::wgpu::Limits::downlevel_defaults().or_better_values_from(&::wgpu::Limits::default()),
        ),
        (
            t::Limits::default().or_worse_values_from(&t::Limits::downlevel_defaults()),
            ::wgpu::Limits::default().or_worse_values_from(&::wgpu::Limits::downlevel_defaults()),
        ),
    ] {
        assert_limits_match(&tl, &wl);
    }
    let (mut t_zero, mut w_zero) = (t::Limits::unlimited(), ::wgpu::Limits::unlimited());
    t_zero.zero_native_only();
    w_zero.zero_native_only();
    assert_limits_match(&t_zero, &w_zero);
    assert!(t::Limits::downlevel_defaults().check_limits(&t::Limits::default()));
    assert!(!t::Limits::default().check_limits(&t::Limits::downlevel_defaults()));
}

#[test]
fn vertex_format_sizes_and_attr_array_macro_match_wgpu() {
    macro_rules! check_vf {
        ($($v:ident),* $(,)?) => {
            $(assert_eq!(t::VertexFormat::$v.size(), ::wgpu::VertexFormat::$v.size());)*
        };
    }
    check_vf!(
        Uint8,
        Uint8x2,
        Uint8x4,
        Sint8,
        Sint8x2,
        Sint8x4,
        Unorm8,
        Unorm8x2,
        Unorm8x4,
        Snorm8,
        Snorm8x2,
        Snorm8x4,
        Uint16,
        Uint16x2,
        Uint16x4,
        Sint16,
        Sint16x2,
        Sint16x4,
        Unorm16,
        Unorm16x2,
        Unorm16x4,
        Snorm16,
        Snorm16x2,
        Snorm16x4,
        Float16,
        Float16x2,
        Float16x4,
        Float32,
        Float32x2,
        Float32x3,
        Float32x4,
        Uint32,
        Uint32x2,
        Uint32x3,
        Uint32x4,
        Sint32,
        Sint32x2,
        Sint32x3,
        Sint32x4,
        Float64,
        Float64x2,
        Float64x3,
        Float64x4,
        Unorm10_10_10_2,
        Unorm8x4Bgra,
    );

    let t_attrs = crate::types::macros::types_vertex_attr_array![
        0 => Float32x2, 1 => Float32, 2 => Uint16x4, 5 => Unorm8x4, 6 => Float16x2, 7 => Float64x3,
    ];
    let w_attrs = ::wgpu::vertex_attr_array![
        0 => Float32x2, 1 => Float32, 2 => Uint16x4, 5 => Unorm8x4, 6 => Float16x2, 7 => Float64x3,
    ];
    assert_eq!(t_attrs.len(), w_attrs.len());
    for (ta, wa) in t_attrs.iter().zip(w_attrs.iter()) {
        assert_eq!(
            (ta.offset, ta.shader_location, ta.format.size()),
            (wa.offset, wa.shader_location, wa.format.size())
        );
    }
}

fn check_sample_type(
    a: Option<t::TextureSampleType>,
    b: Option<::wgpu::TextureSampleType>,
    ctx: &str,
) {
    let ok = match (a, b) {
        (None, None) => true,
        (
            Some(t::TextureSampleType::Float { filterable: x }),
            Some(::wgpu::TextureSampleType::Float { filterable: y }),
        ) => x == y,
        (Some(t::TextureSampleType::Depth), Some(::wgpu::TextureSampleType::Depth))
        | (Some(t::TextureSampleType::Sint), Some(::wgpu::TextureSampleType::Sint))
        | (Some(t::TextureSampleType::Uint), Some(::wgpu::TextureSampleType::Uint)) => true,
        _ => false,
    };
    assert!(ok, "sample_type mismatch for {ctx}: {a:?} vs {b:?}");
}

#[test]
fn texture_format_all_20_methods_match_wgpu() {
    #[rustfmt::skip]
    let pairs = fmt_pairs!(
        R8Unorm, R8Snorm, R8Uint, R8Sint, R16Uint, R16Sint, R16Unorm, R16Snorm, R16Float,
        Rg8Unorm, Rg8Snorm, Rg8Uint, Rg8Sint, R32Uint, R32Sint, R32Float, Rg16Uint, Rg16Sint,
        Rg16Unorm, Rg16Snorm, Rg16Float, Rgba8Unorm, Rgba8UnormSrgb, Rgba8Snorm, Rgba8Uint,
        Rgba8Sint, Bgra8Unorm, Bgra8UnormSrgb, Rgb9e5Ufloat, Rgb10a2Uint, Rgb10a2Unorm,
        Rg11b10Ufloat, R64Uint, Rg32Uint, Rg32Sint, Rg32Float, Rgba16Uint, Rgba16Sint,
        Rgba16Unorm, Rgba16Snorm, Rgba16Float, Rgba32Uint, Rgba32Sint, Rgba32Float, Stencil8,
        Depth16Unorm, Depth24Plus, Depth24PlusStencil8, Depth32Float, Depth32FloatStencil8,
        NV12, P010, Bc1RgbaUnorm, Bc1RgbaUnormSrgb, Bc2RgbaUnorm, Bc2RgbaUnormSrgb, Bc3RgbaUnorm,
        Bc3RgbaUnormSrgb, Bc4RUnorm, Bc4RSnorm, Bc5RgUnorm, Bc5RgSnorm, Bc6hRgbUfloat,
        Bc6hRgbFloat, Bc7RgbaUnorm, Bc7RgbaUnormSrgb, Etc2Rgb8Unorm, Etc2Rgb8UnormSrgb,
        Etc2Rgb8A1Unorm, Etc2Rgb8A1UnormSrgb, Etc2Rgba8Unorm, Etc2Rgba8UnormSrgb, EacR11Unorm,
        EacR11Snorm, EacRg11Unorm, EacRg11Snorm,
    );
    let aspects = [
        (t::TextureAspect::All, ::wgpu::TextureAspect::All),
        (
            t::TextureAspect::DepthOnly,
            ::wgpu::TextureAspect::DepthOnly,
        ),
        (
            t::TextureAspect::StencilOnly,
            ::wgpu::TextureAspect::StencilOnly,
        ),
        (t::TextureAspect::Plane0, ::wgpu::TextureAspect::Plane0),
        (t::TextureAspect::Plane1, ::wgpu::TextureAspect::Plane1),
        (t::TextureAspect::Plane2, ::wgpu::TextureAspect::Plane2),
    ];
    let rich_t = t::Features::TEXTURE_ATOMIC
        | t::Features::RG11B10UFLOAT_RENDERABLE
        | t::Features::BGRA8UNORM_STORAGE
        | t::Features::FLOAT32_FILTERABLE
        | t::Features::FLOAT32_BLENDABLE;
    let rich_w = ::wgpu::Features::TEXTURE_ATOMIC
        | ::wgpu::Features::RG11B10UFLOAT_RENDERABLE
        | ::wgpu::Features::BGRA8UNORM_STORAGE
        | ::wgpu::Features::FLOAT32_FILTERABLE
        | ::wgpu::Features::FLOAT32_BLENDABLE;

    for (tf, wf) in pairs {
        let name = format!("{wf:?}");
        assert_eq!(
            tf.is_depth_stencil_format(),
            wf.is_depth_stencil_format(),
            "{name}"
        );
        assert_eq!(
            tf.is_combined_depth_stencil_format(),
            wf.is_combined_depth_stencil_format(),
            "{name}"
        );
        assert_eq!(
            tf.is_depth_stencil_component(t::TextureFormat::Depth24PlusStencil8),
            wf.is_depth_stencil_component(::wgpu::TextureFormat::Depth24PlusStencil8),
            "{name}"
        );
        assert_eq!(
            tf.is_depth_stencil_component(t::TextureFormat::Depth32FloatStencil8),
            wf.is_depth_stencil_component(::wgpu::TextureFormat::Depth32FloatStencil8),
            "{name}"
        );
        assert_eq!(
            tf.is_multi_planar_format(),
            wf.is_multi_planar_format(),
            "{name}"
        );
        assert_eq!(tf.planes(), wf.planes(), "{name}");
        if tf.is_multi_planar_format() {
            assert_eq!(
                tf.subsampling_factors(Some(0)),
                wf.subsampling_factors(Some(0)),
                "{name}"
            );
            assert_eq!(
                tf.subsampling_factors(Some(1)),
                wf.subsampling_factors(Some(1)),
                "{name}"
            );
        } else {
            assert_eq!(
                tf.subsampling_factors(None),
                wf.subsampling_factors(None),
                "{name}"
            );
        }
        assert_eq!(tf.channels().bits(), wf.channels().bits(), "{name}");
        assert_eq!(tf.has_color_aspect(), wf.has_color_aspect(), "{name}");
        assert_eq!(tf.has_depth_aspect(), wf.has_depth_aspect(), "{name}");
        assert_eq!(tf.has_stencil_aspect(), wf.has_stencil_aspect(), "{name}");
        assert_eq!(
            tf.size_multiple_requirement(),
            wf.size_multiple_requirement(),
            "{name}"
        );
        assert_eq!(tf.block_dimensions(), wf.block_dimensions(), "{name}");
        assert_eq!(tf.is_compressed(), wf.is_compressed(), "{name}");
        assert_eq!(tf.is_bcn(), wf.is_bcn(), "{name}");
        assert_eq!(tf.is_astc(), wf.is_astc(), "{name}");
        assert_eq!(
            tf.required_features().features_wgpu.bits(),
            wf.required_features().features_wgpu.bits(),
            "{name}"
        );
        assert_eq!(
            tf.required_features().features_webgpu.bits(),
            wf.required_features().features_webgpu.bits(),
            "{name}"
        );
        assert_eq!(tf.block_copy_size(None), wf.block_copy_size(None), "{name}");
        assert_eq!(
            tf.target_pixel_byte_cost(),
            wf.target_pixel_byte_cost(),
            "{name}"
        );
        assert_eq!(
            tf.target_component_alignment(),
            wf.target_component_alignment(),
            "{name}"
        );
        assert_eq!(tf.components(), wf.components(), "{name}");
        assert_eq!(tf.is_srgb(), wf.is_srgb(), "{name}");
        assert_eq!(
            format!("{:?}", tf.remove_srgb_suffix()),
            format!("{:?}", wf.remove_srgb_suffix()),
            "{name}"
        );
        assert_eq!(
            format!("{:?}", tf.add_srgb_suffix()),
            format!("{:?}", wf.add_srgb_suffix()),
            "{name}"
        );
        assert_eq!(
            tf.theoretical_memory_footprint(t::Extent3d {
                width: 17,
                height: 13,
                depth_or_array_layers: 2
            }),
            wf.theoretical_memory_footprint(::wgpu::Extent3d {
                width: 17,
                height: 13,
                depth_or_array_layers: 2
            }),
            "{name}",
        );
        for (ft, fw) in [
            (t::Features::empty(), ::wgpu::Features::empty()),
            (rich_t, rich_w),
        ] {
            let (gt, gw) = (
                tf.guaranteed_format_features(ft),
                wf.guaranteed_format_features(fw),
            );
            assert_eq!(
                (gt.allowed_usages.bits(), gt.flags.bits()),
                (gw.allowed_usages.bits(), gw.flags.bits()),
                "{name}"
            );
        }
        check_sample_type(
            tf.sample_type(None, None),
            wf.sample_type(None, None),
            &name,
        );
        check_sample_type(
            tf.sample_type(None, Some(rich_t)),
            wf.sample_type(None, Some(rich_w)),
            &name,
        );
        for (ta, wa) in aspects {
            assert_eq!(
                tf.block_copy_size(Some(ta)),
                wf.block_copy_size(Some(wa)),
                "{name} {wa:?}"
            );
            assert_eq!(
                tf.components_with_aspect(ta),
                wf.components_with_aspect(wa),
                "{name} {wa:?}"
            );
            assert_eq!(
                tf.aspect_specific_format(ta).is_some(),
                wf.aspect_specific_format(wa).is_some(),
                "{name} {wa:?}"
            );
            check_sample_type(
                tf.sample_type(Some(ta), Some(rich_t)),
                wf.sample_type(Some(wa), Some(rich_w)),
                &name,
            );
        }
    }
}

#[test]
fn copy_info_extent_and_hdr_helpers_match_wgpu() {
    let t_layout = t::TexelCopyBufferLayout {
        offset: 64,
        bytes_per_row: Some(512),
        rows_per_image: Some(16),
    };
    let w_layout = ::wgpu::TexelCopyBufferLayout {
        offset: 64,
        bytes_per_row: Some(512),
        rows_per_image: Some(16),
    };
    let t_info = t_layout
        .get_buffer_texture_copy_info(
            t::TextureFormat::Rgba8Unorm,
            t::TextureAspect::All,
            &t::Extent3d {
                width: 100,
                height: 12,
                depth_or_array_layers: 3,
            },
        )
        .unwrap();
    let w_info = w_layout
        .get_buffer_texture_copy_info(
            ::wgpu::TextureFormat::Rgba8Unorm,
            ::wgpu::TextureAspect::All,
            &::wgpu::Extent3d {
                width: 100,
                height: 12,
                depth_or_array_layers: 3,
            },
        )
        .unwrap();
    assert_eq!(
        (
            t_info.bytes_in_copy,
            t_info.row_bytes_dense,
            t_info.image_stride_bytes
        ),
        (
            w_info.bytes_in_copy,
            w_info.row_bytes_dense,
            w_info.image_stride_bytes
        )
    );
    let te = t::Extent3d {
        width: 13,
        height: 17,
        depth_or_array_layers: 4,
    };
    let we = ::wgpu::Extent3d {
        width: 13,
        height: 17,
        depth_or_array_layers: 4,
    };
    let (tp, wp) = (
        te.physical_size(t::TextureFormat::Bc7RgbaUnorm),
        we.physical_size(::wgpu::TextureFormat::Bc7RgbaUnorm),
    );
    assert_eq!(
        (tp.width, tp.height, tp.depth_or_array_layers),
        (wp.width, wp.height, wp.depth_or_array_layers)
    );
    assert_eq!(
        te.max_mips(t::TextureDimension::D2),
        we.max_mips(::wgpu::TextureDimension::D2)
    );
    let hdr = t::DisplayHdrInfo {
        luminance: Some(t::DisplayLuminance {
            max_nits: Some(1000.0),
            sdr_white_nits: Some(200.0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(hdr.tone_map_headroom(), Some(5.0));
}
