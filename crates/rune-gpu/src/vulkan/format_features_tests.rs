use super::VulkanError;
use super::format_features::{
    DRM_FORMAT_MOD_INVALID, NORM16_FORMATS, can_query_dmabuf_modifiers,
    has_importable_dmabuf_modifier, has_importable_sampled_planar_modifier,
    resolve_device_features, supports_16bit_norm_with, validate_required_features,
};
use super::shader_f16::ShaderF16Mode;
use super::vk_ffi as vk;
use crate::types::{
    Backends, DeviceDescriptor, ErrorFilter, Features, InstanceDescriptor, Limits,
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
