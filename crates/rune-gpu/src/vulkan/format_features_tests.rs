use super::VulkanError;
use super::format_features::{
    DRM_FORMAT_MOD_INVALID, NORM16_FORMATS, UNSUPPORTED_SAMPLE_COUNT_ERR,
    build_enabled_v10_features, can_query_dmabuf_modifiers, format_unsupported_sample_count_error,
    framebuffer_sample_counts_for_format, has_importable_dmabuf_modifier,
    has_importable_sampled_planar_modifier, resolve_device_features,
    sample_counts_to_format_flags, supports_16bit_norm_with, texture_format_features_with,
    validate_multisampled_view_dim, validate_required_features, validate_sample_count_with,
};
use super::pipeline_check::VulkanPipelineLimits;
use super::shader_f16::ShaderF16Mode;
use super::vk_ffi as vk;
use crate::types::{
    Backends, BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor,
    ErrorFilter, Extent3d, Features, InstanceDescriptor, Label, Limits, LoadOp, MapMode,
    Operations, Origin3d, PollType, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TexelCopyTextureInfo, TextureAspect, TextureDescriptor, TextureDimension, TextureFormat,
    TextureFormatFeatureFlags, TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

#[test]
fn supports_16bit_norm_requires_sampled_and_linear_for_all_six_formats() {
    let both =
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    assert!(supports_16bit_norm_with(|_| both));

    for missing in NORM16_FORMATS {
        assert!(
            !supports_16bit_norm_with(|fmt| {
                if fmt == missing { vk::FormatFeatureFlags::SAMPLED_IMAGE } else { both }
            }),
            "missing linear filter on {missing:?} must disable TEXTURE_FORMAT_16BIT_NORM",
        );
        assert!(
            !supports_16bit_norm_with(|fmt| {
                if fmt == missing {
                    vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                } else {
                    both
                }
            }),
            "missing SAMPLED_IMAGE on {missing:?} must disable TEXTURE_FORMAT_16BIT_NORM",
        );
    }
}

#[test]
fn can_query_dmabuf_modifiers_enforces_version_props2_and_extension_chain() {
    let all_exts = [
        vk::KHR_EXTERNAL_MEMORY_FD_NAME,
        vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME,
        vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME,
        vk::KHR_IMAGE_FORMAT_LIST_NAME,
    ];
    let has_all = |ext: &core::ffi::CStr| all_exts.contains(&ext);

    assert!(!can_query_dmabuf_modifiers(vk::API_VERSION_1_0, true, has_all));
    assert!(!can_query_dmabuf_modifiers(vk::API_VERSION_1_2, false, has_all));
    assert!(can_query_dmabuf_modifiers(vk::API_VERSION_1_1, true, has_all));
    assert!(can_query_dmabuf_modifiers(vk::API_VERSION_1_2, true, has_all));

    // Pre-1.2 requires VK_KHR_image_format_list; 1.2+ promotes it to core.
    let without_fmt_list =
        |ext: &core::ffi::CStr| ext != vk::KHR_IMAGE_FORMAT_LIST_NAME && has_all(ext);
    assert!(!can_query_dmabuf_modifiers(vk::API_VERSION_1_1, true, without_fmt_list));
    assert!(can_query_dmabuf_modifiers(vk::API_VERSION_1_2, true, without_fmt_list));

    for dropped in [
        vk::KHR_EXTERNAL_MEMORY_FD_NAME,
        vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME,
        vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME,
    ] {
        assert!(
            !can_query_dmabuf_modifiers(vk::API_VERSION_1_3, true, |ext| {
                ext != dropped && has_all(ext)
            }),
            "missing {dropped:?} must disable DMA-BUF modifier probing",
        );
    }
}

fn modifier_entry(
    modifier: u64,
    planes: u32,
    tiling: vk::FormatFeatureFlags,
) -> vk::DrmFormatModifierPropertiesEXT {
    vk::DrmFormatModifierPropertiesEXT {
        drm_format_modifier: modifier,
        drm_format_modifier_plane_count: planes,
        drm_format_modifier_tiling_features: tiling,
    }
}

#[test]
fn has_importable_dmabuf_modifier_filters_invalid_and_handles_disjoint() {
    let xfer = vk::FormatFeatureFlags::TRANSFER_SRC;
    let xfer_disjoint = xfer | vk::FormatFeatureFlags::DISJOINT;

    // Invalid sentinel, bad plane counts, and missing TRANSFER_SRC are skipped without probing.
    let bad = [
        modifier_entry(DRM_FORMAT_MOD_INVALID, 2, xfer_disjoint),
        modifier_entry(0, 0, xfer),
        modifier_entry(0, 5, xfer_disjoint),
        modifier_entry(0, 2, vk::FormatFeatureFlags::SAMPLED_IMAGE),
    ];
    assert!(!has_importable_dmabuf_modifier(&bad, |_, _| {
        panic!("invalid modifier entry must not be queried")
    }));

    // Single-plane modifier never probes DISJOINT.
    let mut seen = Vec::new();
    let single = [modifier_entry(0, 1, xfer_disjoint)];
    assert!(!has_importable_dmabuf_modifier(&single, |m, flags| {
        seen.push((m, flags));
        false
    }));
    assert_eq!(seen, vec![(0, vk::ImageCreateFlags::empty())]);

    // Multi-plane modifier without DISJOINT flag does not probe DISJOINT.
    seen.clear();
    let no_disjoint = [modifier_entry(1, 2, xfer)];
    assert!(!has_importable_dmabuf_modifier(&no_disjoint, |m, flags| {
        seen.push((m, flags));
        false
    }));
    assert_eq!(seen, vec![(1, vk::ImageCreateFlags::empty())]);

    // Multi-plane modifier that is only importable as DISJOINT succeeds.
    let disjoint_only = [modifier_entry(2, 2, xfer_disjoint)];
    assert!(has_importable_dmabuf_modifier(&disjoint_only, |_, flags| {
        flags == vk::ImageCreateFlags::DISJOINT
    }));

    // Short-circuits after the first importable modifier.
    let mut calls = 0usize;
    let two = [modifier_entry(10, 1, xfer), modifier_entry(20, 1, xfer)];
    assert!(has_importable_dmabuf_modifier(&two, |_, _| {
        calls += 1;
        true
    }));
    assert_eq!(calls, 1);
}

#[test]
fn has_importable_sampled_planar_modifier_requires_linear_and_mutable_flags() {
    let sampled_only = vk::FormatFeatureFlags::SAMPLED_IMAGE;
    let sampled_linear = sampled_only | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    let sampled_disjoint = sampled_linear | vk::FormatFeatureFlags::DISJOINT;
    let base_flags = vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;

    let bad = [
        modifier_entry(DRM_FORMAT_MOD_INVALID, 2, sampled_disjoint),
        modifier_entry(0, 0, sampled_linear),
        modifier_entry(0, 5, sampled_disjoint),
        modifier_entry(0, 2, sampled_only),
        modifier_entry(0, 2, vk::FormatFeatureFlags::TRANSFER_SRC),
    ];
    assert!(!has_importable_sampled_planar_modifier(&bad, |_, _| {
        panic!("unusable planar modifier must not be queried")
    }));

    let mut seen = Vec::new();
    let non_disjoint = [modifier_entry(1, 2, sampled_linear)];
    assert!(!has_importable_sampled_planar_modifier(&non_disjoint, |m, flags| {
        seen.push((m, flags));
        false
    }));
    assert_eq!(seen, vec![(1, base_flags)]);

    seen.clear();
    let disjoint = [modifier_entry(2, 2, sampled_disjoint)];
    assert!(has_importable_sampled_planar_modifier(&disjoint, |m, flags| {
        seen.push((m, flags));
        flags == (base_flags | vk::ImageCreateFlags::DISJOINT)
    }));
    assert_eq!(seen, vec![(2, base_flags), (2, base_flags | vk::ImageCreateFlags::DISJOINT)]);
}

#[test]
fn validate_required_features_rejects_missing_features_and_tracks_shader_f16() {
    let supported = Features::PIPELINE_CACHE | Features::TEXTURE_FORMAT_16BIT_NORM;
    assert_eq!(
        validate_required_features(supported, Features::empty()).unwrap(),
        ShaderF16Mode::Disabled,
    );
    assert_eq!(
        validate_required_features(supported, Features::TEXTURE_FORMAT_16BIT_NORM).unwrap(),
        ShaderF16Mode::Disabled,
    );
    assert_eq!(
        validate_required_features(
            supported | Features::SHADER_F16_ARITHMETIC,
            Features::SHADER_F16_ARITHMETIC,
        )
        .unwrap(),
        ShaderF16Mode::ArithmeticOnly,
    );
    assert_eq!(
        validate_required_features(supported | Features::SHADER_F16, Features::SHADER_F16).unwrap(),
        ShaderF16Mode::Full,
    );

    for missing in [
        Features::SHADER_F16,
        Features::SHADER_F16_ARITHMETIC,
        Features::TEXTURE_FORMAT_NV12,
        Features::TEXTURE_FORMAT_P010,
        Features::EXPERIMENTAL_MESH_SHADER,
    ] {
        assert!(
            matches!(
                validate_required_features(supported, missing),
                Err(VulkanError::Unsupported(_))
            ),
            "missing {missing:?} must be rejected",
        );
    }
    assert!(matches!(
        validate_required_features(Features::empty(), Features::TEXTURE_FORMAT_16BIT_NORM),
        Err(VulkanError::Unsupported(_))
    ));
}

#[test]
fn request_device_rejects_unsupported_required_feature_when_adapter_present() {
    let instance = super::exports::Instance::new(InstanceDescriptor {
        backends: Backends::VULKAN,
        ..InstanceDescriptor::new_without_display_handle()
    });
    let Some(adapter) =
        rune_core::task::block_on(instance.enumerate_adapters(Backends::VULKAN)).into_iter().next()
    else {
        return;
    };
    let unsupported = Features::EXPERIMENTAL_MESH_SHADER;
    assert!(!adapter.features().contains(unsupported));
    let res = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: unsupported,
        ..Default::default()
    }));
    let Err(err) = res else {
        panic!("request_device must fail for an unsupported required feature");
    };
    assert!(
        err.to_string().contains("EXPERIMENTAL_MESH_SHADER"),
        "error should name the missing feature, got: {err}",
    );
}

#[test]
fn build_enabled_v10_features_enables_robust_buffer_access_when_supported() {
    let supported = vk::PhysicalDeviceFeatures {
        robust_buffer_access: vk::TRUE,
        full_draw_index_uint32: vk::TRUE,
        ..Default::default()
    };
    let enabled = build_enabled_v10_features(&supported);
    assert_eq!(enabled.robust_buffer_access, vk::TRUE);
    assert_eq!(enabled.full_draw_index_uint32, vk::FALSE);

    let unsupported = build_enabled_v10_features(&vk::PhysicalDeviceFeatures::default());
    assert_eq!(unsupported.robust_buffer_access, vk::FALSE);
}

#[test]
fn resolve_device_features_keeps_only_requested_and_masks_disabled_guards() {
    let dma_exts = [vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME, vk::KHR_EXTERNAL_MEMORY_FD_NAME];
    let full_v10 = vk::PhysicalDeviceFeatures {
        depth_clamp: vk::TRUE,
        fill_mode_non_solid: vk::TRUE,
        ..Default::default()
    };
    let empty_v10 = vk::PhysicalDeviceFeatures::default();

    assert_eq!(
        resolve_device_features(Features::empty(), &dma_exts, ShaderF16Mode::Full, &full_v10),
        Features::empty(),
    );

    let subset = Features::PIPELINE_CACHE | Features::TIMESTAMP_QUERY;
    assert_eq!(resolve_device_features(subset, &dma_exts, ShaderF16Mode::Full, &full_v10), subset);
    assert_eq!(
        resolve_device_features(Features::IMMEDIATES, &[], ShaderF16Mode::Disabled, &empty_v10),
        Features::IMMEDIATES,
    );

    let guarded = Features::PIPELINE_CACHE
        | Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
        | Features::SHADER_F16
        | Features::SHADER_F16_ARITHMETIC
        | Features::DEPTH_CLIP_CONTROL
        | Features::POLYGON_MODE_LINE
        | Features::POLYGON_MODE_POINT;
    assert_eq!(
        resolve_device_features(guarded, &dma_exts, ShaderF16Mode::Full, &full_v10),
        guarded,
    );

    for partial in [
        &[vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME][..],
        &[vk::KHR_EXTERNAL_MEMORY_FD_NAME][..],
        &[][..],
    ] {
        assert_eq!(
            resolve_device_features(guarded, partial, ShaderF16Mode::Full, &full_v10),
            guarded - Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF,
        );
    }

    assert_eq!(
        resolve_device_features(guarded, &dma_exts, ShaderF16Mode::ArithmeticOnly, &full_v10),
        guarded - Features::SHADER_F16,
    );
    assert_eq!(
        resolve_device_features(guarded, &dma_exts, ShaderF16Mode::Disabled, &full_v10),
        guarded - (Features::SHADER_F16 | Features::SHADER_F16_ARITHMETIC),
    );
    assert_eq!(
        resolve_device_features(guarded, &dma_exts, ShaderF16Mode::Full, &empty_v10),
        guarded
            - (Features::DEPTH_CLIP_CONTROL
                | Features::POLYGON_MODE_LINE
                | Features::POLYGON_MODE_POINT),
    );
}

#[test]
fn request_device_reports_only_requested_features_when_adapter_present() {
    let instance = super::exports::Instance::new(InstanceDescriptor {
        backends: Backends::VULKAN,
        ..InstanceDescriptor::new_without_display_handle()
    });
    let Some(adapter) =
        rune_core::task::block_on(instance.enumerate_adapters(Backends::VULKAN)).into_iter().next()
    else {
        return;
    };
    let supported = adapter.features();
    assert!(
        supported.contains(Features::PIPELINE_CACHE),
        "Vulkan adapters always advertise PIPELINE_CACHE",
    );

    let (empty_dev, _q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::empty(),
        ..Default::default()
    }))
    .expect("open Vulkan device with no required features");
    assert_eq!(empty_dev.features(), Features::empty());

    let (cache_dev, _q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::PIPELINE_CACHE,
        ..Default::default()
    }))
    .expect("open Vulkan device with PIPELINE_CACHE");
    assert_eq!(cache_dev.features(), Features::PIPELINE_CACHE);

    if supported.contains(Features::TIMESTAMP_QUERY) {
        let (ts_dev, _q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
            required_features: Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
        .expect("open Vulkan device with TIMESTAMP_QUERY");
        assert_eq!(ts_dev.features(), Features::TIMESTAMP_QUERY);
    }

    let adapter_max_imm = adapter.limits().max_immediate_size;
    assert!(adapter_max_imm >= 128, "Vulkan guarantees maxPushConstantsSize >= 128");
    assert!(
        supported.contains(Features::IMMEDIATES),
        "Vulkan adapters with push constants must advertise IMMEDIATES",
    );
    assert_eq!(empty_dev.limits().max_immediate_size, 0);
    let (imm_dev, _q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::IMMEDIATES,
        required_limits: Limits { max_immediate_size: adapter_max_imm, ..Limits::defaults() },
        ..Default::default()
    }))
    .expect("open Vulkan device with IMMEDIATES");
    assert_eq!(imm_dev.features(), Features::IMMEDIATES);
    assert_eq!(imm_dev.limits().max_immediate_size, adapter_max_imm);
    let scope = imm_dev.push_error_scope(ErrorFilter::Validation);
    let _layout = imm_dev.create_pipeline_layout(&super::exports::PipelineLayoutDescriptor {
        label: Some("imm_16"),
        bind_group_layouts: &[],
        immediate_size: 16,
    });
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "16-byte immediate pipeline layout must succeed when IMMEDIATES is enabled",
    );
}

fn sample_limits(
    color: vk::SampleCountFlags,
    depth: vk::SampleCountFlags,
    stencil: vk::SampleCountFlags,
) -> VulkanPipelineLimits {
    VulkanPipelineLimits {
        max_vertex_input_attribute_offset: 2047,
        framebuffer_color_sample_counts: color,
        framebuffer_depth_sample_counts: depth,
        framebuffer_stencil_sample_counts: stencil,
        framebuffer_no_attachments_sample_counts: vk::SampleCountFlags::TYPE_1,
    }
}

fn img_props(
    sample_counts: vk::SampleCountFlags,
    max_array_layers: u32,
) -> vk::ImageFormatProperties {
    vk::ImageFormatProperties { sample_counts, max_array_layers, ..Default::default() }
}

fn msaa_desc(
    format: TextureFormat,
    sample_count: u32,
    layers: u32,
    usage: TextureUsages,
) -> TextureDescriptor<Label<'static>, &'static [TextureFormat]> {
    TextureDescriptor {
        label: None,
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    }
}

#[test]
fn texture_format_features_intersects_image_props_and_framebuffer_limits() {
    use TextureFormatFeatureFlags as FF;
    use vk::SampleCountFlags as SC;

    assert_eq!(
        sample_counts_to_format_flags(SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_8),
        FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X8,
    );
    assert_eq!(
        sample_counts_to_format_flags(SC::TYPE_4 | SC::TYPE_16),
        FF::MULTISAMPLE_X4 | FF::MULTISAMPLE_X16,
    );

    let limits = sample_limits(
        SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4,
        SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4 | SC::TYPE_8,
        SC::TYPE_1 | SC::TYPE_4,
    );
    assert_eq!(
        framebuffer_sample_counts_for_format(TextureFormat::Rgba8Unorm, limits),
        SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4,
    );
    assert_eq!(
        framebuffer_sample_counts_for_format(TextureFormat::Depth32Float, limits),
        SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4 | SC::TYPE_8,
    );
    assert_eq!(
        framebuffer_sample_counts_for_format(TextureFormat::Stencil8, limits),
        SC::TYPE_1 | SC::TYPE_4,
    );
    assert_eq!(
        framebuffer_sample_counts_for_format(TextureFormat::Depth24PlusStencil8, limits),
        SC::TYPE_1 | SC::TYPE_4,
    );

    let color = texture_format_features_with(
        TextureFormat::Rgba8Unorm,
        Features::empty(),
        limits,
        || Some(img_props(SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4 | SC::TYPE_8, 256)),
    );
    assert!(color.flags.contains(FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X4 | FF::MULTISAMPLE_RESOLVE));
    assert!(!color.flags.intersects(FF::MULTISAMPLE_X8 | FF::MULTISAMPLE_X16));

    // Single-sample-only format drops all MULTISAMPLE_X* flags and MULTISAMPLE_RESOLVE.
    let no_msaa = texture_format_features_with(
        TextureFormat::Rgba8Unorm,
        Features::empty(),
        limits,
        || Some(img_props(SC::TYPE_1, 256)),
    );
    assert!(!no_msaa.flags.intersects(
        FF::MULTISAMPLE_X2
            | FF::MULTISAMPLE_X4
            | FF::MULTISAMPLE_X8
            | FF::MULTISAMPLE_X16
            | FF::MULTISAMPLE_RESOLVE
    ));

    // Missing properties2 keeps guaranteed format features unchanged.
    let fallback = texture_format_features_with(
        TextureFormat::Rgba8Unorm,
        Features::empty(),
        limits,
        || None,
    );
    assert_eq!(fallback, TextureFormat::Rgba8Unorm.guaranteed_format_features(Features::empty()));

    // Non-renderable and compressed formats never query image format properties.
    let bc = texture_format_features_with(
        TextureFormat::Bc1RgbaUnorm,
        Features::TEXTURE_COMPRESSION_BC,
        limits,
        || panic!("compressed format must not be queried for MSAA"),
    );
    assert!(!bc.flags.intersects(FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X4));
    let snorm = texture_format_features_with(
        TextureFormat::R8Snorm,
        Features::empty(),
        limits,
        || panic!("non-renderable format must not be queried for MSAA"),
    );
    assert!(!snorm.flags.intersects(FF::MULTISAMPLE_X2 | FF::MULTISAMPLE_X4));
}

#[test]
fn validate_sample_count_and_view_dim_are_strictly_opt_in() {
    use vk::SampleCountFlags as SC;

    let s124 = SC::TYPE_1 | SC::TYPE_2 | SC::TYPE_4;
    let limits = sample_limits(s124, s124, s124);
    let ra = TextureUsages::RENDER_ATTACHMENT;
    let transient = ra | TextureUsages::TRANSIENT_ATTACHMENT;
    let ok_props = || Some(img_props(s124, 256));

    // Without either feature, existing errors stay unchanged.
    assert!(matches!(
        validate_sample_count_with(
            Features::empty(),
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 1, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument("texture sample_count must be 1 or 4")),
    ));
    assert!(matches!(
        validate_sample_count_with(
            Features::empty(),
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 4, 2, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument(
            "multisampled texture must be 2D, 1 mip, 1 layer, uncompressed, with RENDER_ATTACHMENT and no STORAGE_BINDING"
        )),
    ));
    assert!(matches!(
        validate_sample_count_with(
            Features::empty(),
            limits,
            &msaa_desc(TextureFormat::Rgba32Float, 4, 1, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument("texture format does not support multisampling")),
    ));
    assert!(
        validate_sample_count_with(
            Features::empty(),
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 4, 1, ra),
            ok_props,
        )
        .is_ok()
    );

    // TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES alone unlocks reported counts (e.g. 2x), not arrays.
    let spec = Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
    assert!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 1, ra),
            ok_props,
        )
        .is_ok()
    );
    assert!(matches!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 2, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument(msg)) if msg.contains("1 layer"),
    ));
    assert!(matches!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 3, 1, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument("texture sample_count must be 1, 2, 4, 8, or 16")),
    ));
    assert!(matches!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 8, 1, ra),
            ok_props,
        ),
        Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR)),
    ));
    assert!(matches!(
        validate_sample_count_with(
            spec,
            sample_limits(SC::TYPE_1 | SC::TYPE_4, s124, s124),
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 1, ra),
            ok_props,
        ),
        Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR)),
    ));
    assert!(matches!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 1, ra),
            || Some(vk::ImageFormatProperties::default()),
        ),
        Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR)),
    ));
    assert!(matches!(
        validate_sample_count_with(
            spec,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 1, ra),
            || None,
        ),
        Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR)),
    ));

    // MULTISAMPLE_ARRAY alone unlocks multi-layer 4x (including transient color & depth), not 2x.
    let arr = Features::MULTISAMPLE_ARRAY;
    for (fmt, usage) in [
        (TextureFormat::Rgba8Unorm, ra),
        (TextureFormat::Rgba8Unorm, transient),
        (TextureFormat::Depth32Float, transient),
    ] {
        assert!(
            validate_sample_count_with(arr, limits, &msaa_desc(fmt, 4, 2, usage), ok_props).is_ok(),
            "{fmt:?} {usage:?}",
        );
    }
    assert!(matches!(
        validate_sample_count_with(
            arr,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 2, 2, ra),
            ok_props,
        ),
        Err(VulkanError::InvalidArgument("texture sample_count must be 1 or 4")),
    ));
    assert!(matches!(
        validate_sample_count_with(
            arr,
            limits,
            &msaa_desc(TextureFormat::Rgba8Unorm, 4, 2, ra),
            || Some(img_props(s124, 1)),
        ),
        Err(VulkanError::Unsupported(_)),
    ));

    // Both features together allow 2x and 4x multi-layer transient color and depth.
    let both = spec | arr;
    for (fmt, usage) in [
        (TextureFormat::Rgba8Unorm, ra),
        (TextureFormat::Rgba8Unorm, transient),
        (TextureFormat::Depth32Float, transient),
    ] {
        assert!(
            validate_sample_count_with(both, limits, &msaa_desc(fmt, 2, 2, usage), ok_props)
                .is_ok(),
            "{fmt:?} {usage:?}",
        );
    }

    // View dimension gating.
    assert!(validate_multisampled_view_dim(4, TextureViewDimension::D2, Features::empty()).is_ok());
    assert!(matches!(
        validate_multisampled_view_dim(4, TextureViewDimension::D2Array, Features::empty()),
        Err(VulkanError::InvalidArgument("multisampled texture view must have dimension D2")),
    ));
    assert!(validate_multisampled_view_dim(2, TextureViewDimension::D2Array, arr).is_ok());
    assert!(validate_multisampled_view_dim(2, TextureViewDimension::Cube, arr).is_err());
    assert!(validate_multisampled_view_dim(2, TextureViewDimension::CubeArray, arr).is_err());
    assert!(validate_multisampled_view_dim(1, TextureViewDimension::Cube, Features::empty()).is_ok());

    // Unsupported sample-count message names both format and count (and preserves label).
    let msg = format_unsupported_sample_count_error(Some("eye"), TextureFormat::Rgba8Unorm, 16);
    assert!(msg.starts_with("eye: "), "{msg}");
    assert!(msg.contains("Rgba8Unorm") && msg.contains("16"), "{msg}");
    let unlabeled = format_unsupported_sample_count_error(None, TextureFormat::Depth32Float, 8);
    assert!(unlabeled.contains("Depth32Float") && unlabeled.contains('8'), "{unlabeled}");
}

#[test]
fn opt_in_msaa_2x_and_array_resolve_when_adapter_present() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let instance = super::exports::Instance::new(InstanceDescriptor {
        backends: Backends::VULKAN,
        ..InstanceDescriptor::new_without_display_handle()
    });
    let Some(adapter) =
        rune_core::task::block_on(instance.enumerate_adapters(Backends::VULKAN)).into_iter().next()
    else {
        return;
    };
    let supported = adapter.features();
    assert!(supported.contains(Features::MULTISAMPLE_ARRAY));
    let req = supported
        & (Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES | Features::MULTISAMPLE_ARRAY);
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: req,
        ..Default::default()
    }))
    .expect("open Vulkan device with opt-in MSAA features");

    let format = TextureFormat::Rgba8Unorm;
    let color_ff = adapter.get_texture_format_features(format);
    let has_spec = req.contains(Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);

    if has_spec
        && let Some(&bad_count) =
            [2u32, 4, 8, 16].iter().find(|&&c| !color_ff.flags.sample_count_supported(c))
    {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let tex = device.create_texture(&TextureDescriptor {
            label: Some("bad-msaa"),
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: bad_count,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        assert!(tex.raw_vulkan().is_none());
        let err = rune_core::task::block_on(scope.pop())
            .expect("unsupported sample count must report validation error")
            .to_string();
        assert!(
            err.contains("Rgba8Unorm") && err.contains(&bad_count.to_string()),
            "expected format and count in error, got: {err}",
        );
    }

    let transient = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;
    let depth_ff = adapter.get_texture_format_features(TextureFormat::Depth32Float);
    for (sample_count, layers) in [(2u32, 1u32), (4, 2), (2, 2)] {
        if sample_count != 4 && !has_spec {
            continue;
        }
        if !color_ff.flags.sample_count_supported(sample_count) {
            continue;
        }
        let size = Extent3d { width: 64, height: 4, depth_or_array_layers: layers };
        let msaa = device.create_texture(&TextureDescriptor {
            label: Some("msaa-color"),
            size,
            mip_level_count: 1,
            sample_count,
            dimension: TextureDimension::D2,
            format,
            usage: transient,
            view_formats: &[],
        });
        assert!(msaa.raw_vulkan().is_some(), "create {sample_count}x {layers}-layer transient color");
        if layers > 1 {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let _arr_view = msaa.create_view(&TextureViewDescriptor::default());
            assert!(
                rune_core::task::block_on(scope.pop()).is_none(),
                "default D2Array view for {sample_count}x {layers}-layer MSAA texture",
            );
        }
        let depth = if depth_ff.flags.sample_count_supported(sample_count) {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let d = device.create_texture(&TextureDescriptor {
                label: Some("msaa-depth"),
                size,
                mip_level_count: 1,
                sample_count,
                dimension: TextureDimension::D2,
                format: TextureFormat::Depth32Float,
                usage: transient,
                view_formats: &[],
            });
            let _ = rune_core::task::block_on(scope.pop());
            d.raw_vulkan().is_some().then_some(d)
        } else {
            None
        };
        let resolved = device.create_texture(&TextureDescriptor {
            label: Some("msaa-resolved"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        for layer in 0..layers {
            let clear = if layer == 0 {
                Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }
            } else {
                Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }
            };
            let expected = if layer == 0 { [0u8, 255, 0, 255] } else { [0u8, 0, 255, 255] };
            let layer_desc = TextureViewDescriptor {
                dimension: Some(TextureViewDimension::D2),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..Default::default()
            };
            let msaa_view = msaa.create_view(&layer_desc);
            let res_view = resolved.create_view(&layer_desc);
            let depth_view = depth.as_ref().map(|d| d.create_view(&layer_desc));
            let rb = device.create_buffer(&BufferDescriptor {
                label: Some("msaa-rb"),
                size: 256 * 4,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
            {
                let _rp = enc.begin_render_pass(&super::exports::RenderPassDescriptor {
                    label: Some("msaa-resolve"),
                    color_attachments: &[Some(super::exports::RenderPassColorAttachment {
                        view: &msaa_view,
                        depth_slice: None,
                        resolve_target: Some(&res_view),
                        ops: Operations { load: LoadOp::Clear(clear), store: StoreOp::Discard },
                    })],
                    depth_stencil_attachment: depth_view.as_ref().map(|view| {
                        super::exports::RenderPassDepthStencilAttachment {
                            view,
                            depth_ops: Some(Operations {
                                load: LoadOp::Clear(1.0),
                                store: StoreOp::Discard,
                            }),
                            stencil_ops: None,
                        }
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            enc.copy_texture_to_buffer(
                TexelCopyTextureInfo {
                    texture: &resolved,
                    mip_level: 0,
                    origin: Origin3d { x: 0, y: 0, z: layer },
                    aspect: TextureAspect::All,
                },
                TexelCopyBufferInfo {
                    buffer: &rb,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(4),
                    },
                },
                Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
            );
            let _ = queue.submit([enc.finish()]);
            let done = Arc::new(AtomicBool::new(false));
            let done_c = Arc::clone(&done);
            rb.slice(..).map_async(MapMode::Read, move |res| {
                assert!(res.is_ok(), "map_async failed");
                done_c.store(true, Ordering::SeqCst);
            });
            device
                .poll(PollType::Wait {
                    submission_index: None,
                    timeout: Some(Duration::from_secs(5)),
                })
                .expect("poll msaa readback");
            device.poll(PollType::Poll).expect("poll callbacks");
            assert!(done.load(Ordering::SeqCst));
            let data = rb.slice(..).get_mapped_range().expect("mapped range").to_vec();
            rb.unmap();
            assert_eq!(&data[0..4], &expected, "{sample_count}x layer {layer}/{layers}");
        }
    }
}
