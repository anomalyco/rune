//! Unit and live-Vulkan tests for opt-in `VK_EXT_fragment_density_map` support.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::types::{
    Backends, DeviceDescriptor, ErrorFilter, Extent3d, Features, InstanceDescriptor,
    RequestAdapterOptions, TextureDimension, TextureFormat, TextureUsages,
};
use crate::vulkan::format_features::{resolve_device_features, validate_required_features};
use crate::vulkan::pipeline::{ColorAttachmentKey, RenderPassKey};
use crate::vulkan::shader_f16::ShaderF16Mode;
use crate::vulkan::{state_for_layout, vk_ffi as vk};

use super::density_map::{
    VulkanFragmentDensityMapSupport, append_render_pass_attachment, check_pipeline_compatibility,
    enable_feature_structs, push_device_extensions, query_support_with, validate_density_map_desc,
    validate_subsampled_texture_desc,
};
use super::{Instance, TextureDescriptor, VkFragmentDensityMapDesc};

fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn fill_fdm_chain(
    f2: &mut vk::PhysicalDeviceFeatures2,
    fdm: bool,
    dynamic: bool,
    non_subsampled: bool,
    deferred: bool,
) -> bool {
    let mut saw_fdm2 = false;
    let mut next = f2.p_next.cast::<vk::BaseOutStructure>();
    while !next.is_null() {
        // SAFETY: `query_support_with` chains valid stack-allocated Vulkan output structs.
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT {
            // SAFETY: `s_type` matches `PhysicalDeviceFragmentDensityMapFeaturesEXT`.
            let out = unsafe { &mut *next.cast::<vk::PhysicalDeviceFragmentDensityMapFeaturesEXT>() };
            out.fragment_density_map = vk::Bool32::from(fdm);
            out.fragment_density_map_dynamic = vk::Bool32::from(dynamic);
            out.fragment_density_map_non_subsampled_images = vk::Bool32::from(non_subsampled);
        } else if s_type == vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_2_FEATURES_EXT {
            saw_fdm2 = true;
            // SAFETY: `s_type` matches `PhysicalDeviceFragmentDensityMap2FeaturesEXT`.
            let out = unsafe { &mut *next.cast::<vk::PhysicalDeviceFragmentDensityMap2FeaturesEXT>() };
            out.fragment_density_map_deferred = vk::Bool32::from(deferred);
        }
        // SAFETY: `next` is a valid non-null Vulkan output header.
        next = unsafe { (*next).p_next };
    }
    saw_fdm2
}

#[test]
fn query_support_gates_on_extension_and_props2() {
    // Missing extension or missing `features2` skips the query and reports no feature.
    let no_ext = query_support_with(false, true, true, |_| panic!("must not query without ext"));
    assert_eq!(no_ext, VulkanFragmentDensityMapSupport::default());
    assert!(no_ext.adapter_features().is_empty());

    let no_f2 = query_support_with(true, true, false, |_| panic!("must not query without f2"));
    assert_eq!(no_f2, VulkanFragmentDensityMapSupport::default());

    // Extension present without `fragmentDensityMap == TRUE` masks out sub-features.
    let disabled = query_support_with(true, true, true, |f2| {
        assert!(fill_fdm_chain(f2, false, true, true, true));
    });
    assert_eq!(disabled, VulkanFragmentDensityMapSupport::default());

    // `VK_EXT_fragment_density_map` without `2` does not chain `2`'s feature struct.
    let v1_only = query_support_with(true, false, true, |f2| {
        assert!(!fill_fdm_chain(f2, true, false, true, true));
    });
    assert_eq!(
        v1_only,
        VulkanFragmentDensityMapSupport {
            supported: true,
            dynamic: false,
            non_subsampled_images: true,
            deferred: false,
        }
    );
    assert_eq!(v1_only.adapter_features(), Features::VULKAN_FRAGMENT_DENSITY_MAP);

    // Both extensions present and supported.
    let full = query_support_with(true, true, true, |f2| {
        assert!(fill_fdm_chain(f2, true, true, false, true));
    });
    let mut exts = Vec::new();
    push_device_extensions(&mut exts, full);
    assert_eq!(exts, vec![vk::EXT_FRAGMENT_DENSITY_MAP_NAME, vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME]);
    let (en1, en2) = enable_feature_structs(full);
    assert_eq!(en1.fragment_density_map, vk::TRUE);
    assert_eq!(en1.fragment_density_map_dynamic, vk::TRUE);
    assert_eq!(en1.fragment_density_map_non_subsampled_images, vk::FALSE);
    assert_eq!(en2.fragment_density_map_deferred, vk::TRUE);

    // Feature is native-only (outside WebGPU mask) and masked out when extension is absent.
    assert!(!Features::all_webgpu_mask().contains(Features::VULKAN_FRAGMENT_DENSITY_MAP));
    assert!(Features::all_wgpu_mask().contains(Features::VULKAN_FRAGMENT_DENSITY_MAP));
    assert!(validate_required_features(Features::empty(), Features::VULKAN_FRAGMENT_DENSITY_MAP).is_err());
    let resolved_without = resolve_device_features(
        Features::VULKAN_FRAGMENT_DENSITY_MAP,
        &[],
        ShaderF16Mode::Disabled,
        &vk::PhysicalDeviceFeatures::default(),
    );
    assert!(!resolved_without.contains(Features::VULKAN_FRAGMENT_DENSITY_MAP));
    let resolved_with = resolve_device_features(
        Features::VULKAN_FRAGMENT_DENSITY_MAP,
        &[vk::EXT_FRAGMENT_DENSITY_MAP_NAME],
        ShaderF16Mode::Disabled,
        &vk::PhysicalDeviceFeatures::default(),
    );
    assert!(resolved_with.contains(Features::VULKAN_FRAGMENT_DENSITY_MAP));
}

#[test]
fn render_pass_key_attachment_and_pipeline_compatibility() {
    let color = Some(ColorAttachmentKey {
        format: TextureFormat::Rgba8UnormSrgb,
        samples: 1,
        load_op: 1,
        store_op: 0,
        has_resolve: false,
        initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    });
    let plain = RenderPassKey {
        color_attachments: vec![color],
        depth_stencil: None,
        fragment_density_map: None,
    };
    let foveated_rg8 = RenderPassKey {
        color_attachments: vec![color],
        depth_stencil: None,
        fragment_density_map: Some(vk::Format::R8G8_UNORM),
    };
    let foveated_r8 = RenderPassKey {
        color_attachments: vec![color],
        depth_stencil: None,
        fragment_density_map: Some(vk::Format::R8_UNORM),
    };
    assert_ne!(plain, foveated_rg8);
    assert_ne!(foveated_rg8, foveated_r8);
    assert_ne!(hash_of(&plain), hash_of(&foveated_rg8));

    let mut descs = vec![vk::AttachmentDescription::default()];
    let mut dep = vk::SubpassDependency::default();
    let info = append_render_pass_attachment(vk::Format::R8G8_UNORM, &mut descs, &mut dep);
    assert_eq!(descs.len(), 2);
    assert_eq!(descs[1].format, vk::Format::R8G8_UNORM);
    assert_eq!(descs[1].samples, vk::SampleCountFlags::TYPE_1);
    assert_eq!(descs[1].load_op, vk::AttachmentLoadOp::LOAD);
    assert_eq!(descs[1].store_op, vk::AttachmentStoreOp::DONT_CARE);
    assert_eq!(descs[1].initial_layout, vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT);
    assert_eq!(descs[1].final_layout, vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT);
    assert_eq!(info.s_type, vk::StructureType::RENDER_PASS_FRAGMENT_DENSITY_MAP_CREATE_INFO_EXT);
    assert_eq!(info.fragment_density_map_attachment.attachment, 1);
    assert_eq!(info.fragment_density_map_attachment.layout, vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT);
    assert!(dep.dst_stage_mask.contains(vk::PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT));
    assert!(dep.dst_access_mask.contains(vk::AccessFlags::FRAGMENT_DENSITY_MAP_READ_EXT));

    let st = state_for_layout(vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT);
    assert_eq!(st.stage, vk::PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT);
    assert_eq!(st.access, vk::AccessFlags::FRAGMENT_DENSITY_MAP_READ_EXT);

    assert!(check_pipeline_compatibility(None, None).is_ok());
    assert!(check_pipeline_compatibility(Some(vk::Format::R8G8_UNORM), Some(vk::Format::R8G8_UNORM)).is_ok());
    assert!(check_pipeline_compatibility(None, Some(vk::Format::R8G8_UNORM)).is_err());
    assert!(check_pipeline_compatibility(Some(vk::Format::R8G8_UNORM), None).is_err());
    assert!(check_pipeline_compatibility(Some(vk::Format::R8G8_UNORM), Some(vk::Format::R8_UNORM)).is_err());
}

#[test]
fn validates_density_map_and_subsampled_texture_descriptors() {
    let base_support = VulkanFragmentDensityMapSupport {
        supported: true,
        dynamic: false,
        non_subsampled_images: false,
        deferred: false,
    };
    let img = vk::Image::from_raw(1);
    let ok_desc = VkFragmentDensityMapDesc {
        format: vk::Format::R8G8_UNORM,
        width: 32,
        height: 32,
        array_layers: 2,
        view_flags: vk::ImageViewCreateFlags::empty(),
    };
    assert!(validate_density_map_desc(base_support, img, &ok_desc).is_ok());
    assert!(validate_density_map_desc(VulkanFragmentDensityMapSupport::default(), img, &ok_desc).is_err());
    assert!(validate_density_map_desc(base_support, vk::Image::null(), &ok_desc).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { format: vk::Format::UNDEFINED, ..ok_desc }).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { width: 0, ..ok_desc }).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { array_layers: 0, ..ok_desc }).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { view_flags: vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DYNAMIC_EXT, ..ok_desc }).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { view_flags: vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DEFERRED_EXT, ..ok_desc }).is_err());
    assert!(validate_density_map_desc(base_support, img, &VkFragmentDensityMapDesc { view_flags: vk::ImageViewCreateFlags::from_raw(0x80), ..ok_desc }).is_err());

    let tex_ok = TextureDescriptor {
        label: Some("subsampled-depth"),
        size: Extent3d { width: 64, height: 64, depth_or_array_layers: 2 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Depth32Float,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT,
        view_formats: &[],
    };
    assert!(validate_subsampled_texture_desc(base_support, &tex_ok).is_ok());
    assert!(validate_subsampled_texture_desc(VulkanFragmentDensityMapSupport::default(), &tex_ok).is_err());
    assert!(validate_subsampled_texture_desc(base_support, &TextureDescriptor { dimension: TextureDimension::D3, ..tex_ok }).is_err());
    assert!(validate_subsampled_texture_desc(base_support, &TextureDescriptor { mip_level_count: 2, ..tex_ok }).is_err());
    assert!(validate_subsampled_texture_desc(base_support, &TextureDescriptor { usage: TextureUsages::TEXTURE_BINDING, ..tex_ok }).is_err());
    assert!(validate_subsampled_texture_desc(base_support, &TextureDescriptor { usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST, ..tex_ok }).is_err());
}

#[test]
fn noop_and_unrequested_device_reject_fragment_density_map() {
    let mut noop_desc = InstanceDescriptor::new_without_display_handle();
    noop_desc.backends = Backends::NOOP;
    noop_desc.backend_options.noop.enable = true;
    let noop_inst = crate::noop::NoopInstance::new(noop_desc);
    let noop_adapter = rune_core::task::block_on(noop_inst.request_adapter(&RequestAdapterOptions::default()))
        .expect("noop adapter");
    let (noop_dev, _) = rune_core::task::block_on(noop_adapter.request_device(&DeviceDescriptor::default()))
        .expect("noop device");
    assert!(!noop_dev.has_vk_fragment_density_map_non_subsampled_images());
    assert!(!noop_dev.has_vk_fragment_density_map_dynamic());
    assert!(!noop_dev.has_vk_fragment_density_map_deferred());
    let dm_desc = VkFragmentDensityMapDesc {
        format: vk::Format::R8G8_UNORM,
        width: 16,
        height: 16,
        array_layers: 1,
        view_flags: vk::ImageViewCreateFlags::empty(),
    };
    // SAFETY: noop stub never touches the raw handle and always returns `Err`.
    assert!(unsafe { noop_dev.create_vk_fragment_density_map(vk::Image::from_raw(1), &dm_desc, None) }.is_err());

    let inst = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(inst.request_adapter(&RequestAdapterOptions::default())) else {
        return;
    };
    if !adapter.features().contains(Features::VULKAN_FRAGMENT_DENSITY_MAP) {
        let req = DeviceDescriptor {
            required_features: Features::VULKAN_FRAGMENT_DENSITY_MAP,
            ..Default::default()
        };
        assert!(rune_core::task::block_on(adapter.request_device(&req)).is_err());
    }
    let (device, _) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("default device");
    assert!(!device.features().contains(Features::VULKAN_FRAGMENT_DENSITY_MAP));
    assert!(!device.has_vk_fragment_density_map_non_subsampled_images());
    // SAFETY: rejected before touching `raw_image` because the feature is not enabled.
    assert!(unsafe { device.create_vk_fragment_density_map(vk::Image::from_raw(1), &dm_desc, None) }.is_err());

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _tex = device.create_vk_subsampled_texture(&TextureDescriptor {
        label: Some("rejected-subsampled"),
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Depth32Float,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
}
