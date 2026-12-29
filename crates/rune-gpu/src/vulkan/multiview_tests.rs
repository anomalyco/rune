use core::num::NonZeroU32;

use super::VulkanError;
use super::exports;
use super::multiview::{
    CAP_MULTI_VIEW, can_query_multiview, check_spv_multiview, enable_feature_struct,
    query_support_with, resolve_device_limits, resolve_requested, validate_attachment_layers,
    validate_mask, validate_pass_occlusion, validate_pipeline_view_mask,
};
use super::vk_ffi as vk;
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    Extent3d, Features, InstanceDescriptor, Limits, LoadOp, MapMode, Operations, PollType,
    QuerySetDescriptor, QueryType, RequestAdapterOptions, StoreOp, TexelCopyBufferInfo,
    TexelCopyBufferLayout, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

fn populate_mv_features(f2: &mut vk::PhysicalDeviceFeatures2, enabled: bool) {
    assert_eq!(f2.s_type, vk::StructureType::PHYSICAL_DEVICE_FEATURES_2);
    let mut next = f2.p_next.cast::<vk::BaseOutStructure>();
    let mut saw = false;
    while !next.is_null() {
        // SAFETY: `f2.p_next` chains valid `#[repr(C)]` Vulkan output structs for this callback.
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_FEATURES {
            // SAFETY: `s_type` identifies `PhysicalDeviceMultiviewFeatures`.
            let node = unsafe { &mut *next.cast::<vk::PhysicalDeviceMultiviewFeatures>() };
            node.multiview = vk::Bool32::from(enabled);
            saw = true;
        }
        // SAFETY: `next` points to a valid non-null Vulkan output structure header.
        next = unsafe { (*next).p_next };
    }
    assert!(saw, "PhysicalDeviceMultiviewFeatures must be chained");
}

fn populate_mv_props(p2: &mut vk::PhysicalDeviceProperties2, max_views: u32) {
    assert_eq!(p2.s_type, vk::StructureType::PHYSICAL_DEVICE_PROPERTIES_2);
    let mut next = p2.p_next.cast::<vk::BaseOutStructure>();
    let mut saw = false;
    while !next.is_null() {
        // SAFETY: `p2.p_next` chains valid `#[repr(C)]` Vulkan output structs for this callback.
        let s_type = unsafe { (*next).s_type };
        if s_type == vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_PROPERTIES {
            // SAFETY: `s_type` identifies `PhysicalDeviceMultiviewProperties`.
            let node = unsafe { &mut *next.cast::<vk::PhysicalDeviceMultiviewProperties>() };
            node.max_multiview_view_count = max_views;
            saw = true;
        }
        // SAFETY: `next` points to a valid non-null Vulkan output structure header.
        next = unsafe { (*next).p_next };
    }
    assert!(saw, "PhysicalDeviceMultiviewProperties must be chained");
}

#[test]
fn query_support_gates_on_vulkan_1_1_and_nonzero_view_count() {
    assert!(!can_query_multiview(vk::API_VERSION_1_0));
    assert!(can_query_multiview(vk::API_VERSION_1_1));
    assert!(can_query_multiview(vk::API_VERSION_1_2));

    let v10 = query_support_with(
        vk::API_VERSION_1_0,
        true,
        |_| panic!("must not query on 1.0"),
        |_| panic!("must not query on 1.0"),
    );
    assert!(!v10.supports_multiview());

    let no_props2 = query_support_with(
        vk::API_VERSION_1_1,
        false,
        |_| panic!("must not query without props2"),
        |_| panic!("must not query without props2"),
    );
    assert!(!no_props2.supports_multiview());

    let disabled = query_support_with(
        vk::API_VERSION_1_1,
        true,
        |f2| populate_mv_features(f2, false),
        |_| panic!("must skip properties query when multiview feature is false"),
    );
    assert!(!disabled.supports_multiview());

    let zero_views = query_support_with(
        vk::API_VERSION_1_1,
        true,
        |f2| populate_mv_features(f2, true),
        |p2| populate_mv_props(p2, 0),
    );
    assert!(!zero_views.supports_multiview());

    let ok = query_support_with(
        vk::API_VERSION_1_1,
        true,
        |f2| populate_mv_features(f2, true),
        |p2| populate_mv_props(p2, 6),
    );
    assert!(ok.supports_multiview());
    assert_eq!(ok.max_view_count, 6);
}

#[test]
fn resolve_requested_enable_struct_and_limits() {
    assert_eq!(resolve_requested(Features::empty(), Features::empty()), Ok(false));
    assert_eq!(resolve_requested(Features::MULTIVIEW, Features::empty()), Ok(false));
    assert_eq!(resolve_requested(Features::MULTIVIEW, Features::MULTIVIEW), Ok(true));
    assert!(resolve_requested(Features::empty(), Features::MULTIVIEW).is_err());

    let en = enable_feature_struct();
    assert_eq!(en.s_type, vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_FEATURES);
    assert_eq!(en.multiview, vk::TRUE);
    assert_eq!(en.multiview_geometry_shader, vk::FALSE);
    assert_eq!(en.multiview_tessellation_shader, vk::FALSE);

    let adapter = Limits { max_multiview_view_count: 6, ..Limits::defaults() };
    let req = Limits { max_multiview_view_count: 16, ..Limits::defaults() };
    assert_eq!(resolve_device_limits(&req, &adapter, false).max_multiview_view_count, 0);
    assert_eq!(resolve_device_limits(&req, &adapter, true).max_multiview_view_count, 6);
    let req_two = Limits { max_multiview_view_count: 2, ..Limits::defaults() };
    assert_eq!(resolve_device_limits(&req_two, &adapter, true).max_multiview_view_count, 2);
}

#[test]
fn validate_mask_layers_occlusion_and_pipeline_match() {
    let mv = Features::MULTIVIEW;
    assert_eq!(validate_mask(None, Features::empty(), 0).unwrap(), (0, 1));
    assert!(matches!(
        validate_mask(NonZeroU32::new(0b11), Features::empty(), 6),
        Err(VulkanError::Unsupported(_))
    ));
    assert_eq!(validate_mask(NonZeroU32::new(0b1), mv, 6).unwrap(), (0b1, 1));
    assert_eq!(validate_mask(NonZeroU32::new(0b11), mv, 6).unwrap(), (0b11, 2));
    assert_eq!(validate_mask(NonZeroU32::new(0b11_1111), mv, 6).unwrap(), (0b11_1111, 6));
    assert_eq!(validate_mask(NonZeroU32::new(u32::MAX), mv, 32).unwrap(), (u32::MAX, 32));

    for bad in [0b10, 0b101, 0b110, 1 << 31] {
        assert!(
            matches!(validate_mask(NonZeroU32::new(bad), mv, 32), Err(VulkanError::InvalidArgument(_))),
            "mask {bad:#b} must be rejected as non-contiguous",
        );
    }
    assert!(matches!(
        validate_mask(NonZeroU32::new(0b11), mv, 0),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_mask(NonZeroU32::new(0b111), mv, 2),
        Err(VulkanError::InvalidArgument(_))
    ));

    assert!(validate_attachment_layers(0, 1, 0).is_ok());
    assert!(validate_attachment_layers(1, 2, 0b11).is_err());
    assert!(validate_attachment_layers(2, 2, 0b11).is_ok());
    assert!(validate_attachment_layers(4, 2, 0b11).is_ok());

    assert!(validate_pass_occlusion(None, true).is_ok());
    assert!(validate_pass_occlusion(NonZeroU32::new(0b11), false).is_ok());
    assert!(validate_pass_occlusion(NonZeroU32::new(0b11), true).is_err());

    assert!(validate_pipeline_view_mask(0, 0).is_ok());
    assert!(validate_pipeline_view_mask(0b11, 0b11).is_ok());
    assert!(validate_pipeline_view_mask(0b11, 0).is_err());
    assert!(validate_pipeline_view_mask(0, 0b11).is_err());
    assert!(validate_pipeline_view_mask(0b11, 0b1).is_err());
}

#[test]
fn check_spv_multiview_gates_capability_4439() {
    let make = |cap: u32| vec![SPIRV_MAGIC, 0x0001_0300, 0, 1, 0, (2 << 16) | 17, cap];
    assert!(check_spv_multiview(&[], false).is_ok());
    assert!(check_spv_multiview(&make(1), false).is_ok());
    assert!(check_spv_multiview(&make(CAP_MULTI_VIEW), false).is_err());
    assert!(check_spv_multiview(&make(CAP_MULTI_VIEW), true).is_ok());
}

#[test]
fn live_multiview_rejects_without_feature_and_clears_both_layers_when_supported() {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };

    let size = Extent3d { width: 4, height: 4, depth_or_array_layers: 2 };
    let tex_desc = exports::TextureDescriptor {
        label: Some("mv_target"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

    // Without Features::MULTIVIEW, multiview_mask must report a validation error.
    let (plain_dev, plain_q) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open default vulkan device");
    let plain_tex = plain_dev.create_texture(&tex_desc);
    let plain_view = plain_tex.create_view(&TextureViewDescriptor::default());
    let scope = plain_dev.push_error_scope(ErrorFilter::Validation);
    let mut enc = plain_dev.create_command_encoder(&CommandEncoderDescriptor { label: None });
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("mv_disabled"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &plain_view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: NonZeroU32::new(0b11),
    }));
    plain_q.submit([enc.finish()]);
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_some(), "multiview_mask without Features::MULTIVIEW must fail validation");
    drop((plain_view, plain_tex, plain_q, plain_dev));

    let max_views = adapter.limits().max_multiview_view_count;
    if !adapter.features().contains(Features::MULTIVIEW) || max_views < 2 {
        eprintln!(
            "skipping live multiview clear test: adapter '{}' does not report >=2-view MULTIVIEW",
            adapter.get_info().name,
        );
        return;
    }

    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::MULTIVIEW,
        required_limits: Limits { max_multiview_view_count: max_views, ..Limits::defaults() },
        ..Default::default()
    }))
    .expect("open multiview vulkan device");

    let tex = device.create_texture(&tex_desc);
    let view = tex.create_view(&TextureViewDescriptor::default());
    let one_layer_view = tex.create_view(&TextureViewDescriptor {
        base_array_layer: 0,
        array_layer_count: Some(1),
        ..Default::default()
    });

    // Too few layers must fail validation.
    let s_layers = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("mv_too_few_layers"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &one_layer_view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: NonZeroU32::new(0b11),
    }));
    queue.submit([enc.finish()]);
    assert!(rune_core::task::block_on(s_layers.pop()).is_some(), "1-layer view must be rejected");

    // Occlusion query set with multiview must fail validation.
    let occ = device.create_query_set(&QuerySetDescriptor {
        label: Some("mv_occ"),
        ty: QueryType::Occlusion,
        count: 2,
    });
    let s_occ = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("mv_occ_pass"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: Some(&occ),
        multiview_mask: NonZeroU32::new(0b11),
    }));
    queue.submit([enc.finish()]);
    assert!(rune_core::task::block_on(s_occ.pop()).is_some(), "occlusion query must be rejected");

    // Clear both layers with 0b11, then preserve both in a second LoadOp::Load pass and read back.
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("mv_rb"),
        size: 4 * 4 * 4 * 2,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let s_ok = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor { label: None });
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("mv_clear"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: NonZeroU32::new(0b11),
    }));
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("mv_load"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: NonZeroU32::new(0b11),
    }));
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: Some(4),
            },
        },
        size,
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll multiview clear");
    device.poll(PollType::Poll).expect("poll multiview map");
    assert!(rune_core::task::block_on(s_ok.pop()).is_none(), "valid multiview pass failed");
    {
        let bytes = rb.slice(..).get_mapped_range().expect("mapped multiview readback");
        for (idx, px) in bytes.chunks_exact(4).enumerate() {
            assert_eq!(px, &[255, 0, 0, 255], "pixel {idx} (layer {}) must be red", idx / 16);
        }
    }
    rb.unmap();
}
