#[cfg(feature = "wgsl-compiler")]
use core::time::Duration;
#[cfg(feature = "wgsl-compiler")]
use std::borrow::Cow;
use std::sync::Arc;

#[cfg(feature = "wgsl-compiler")]
use crate::types::{
    MapMode, PipelineCompilationOptions, ShaderModuleDescriptor, ShaderSource, TextureSampleType,
};
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferDescriptor, BufferUsages, Color,
    CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, ImageSubresourceRange,
    IndexFormat, InstanceDescriptor, LoadOp, Operations, Origin3d, PollType, QuerySetDescriptor,
    QueryType, RequestAdapterOptions, ShaderStages, StorageTextureAccess, StoreOp,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect,
    TextureDimension, TextureFormat, TextureSelector, TextureTransition, TextureUsages,
    TextureUses, TextureViewDescriptor, TextureViewDimension,
};

#[cfg(feature = "wgsl-compiler")]
use super::command::VulkanComputePass;
use super::command::{ColorAttachment, RenderPassDesc};
use super::copy_check::{CopyTextureMeta, build_buf_img_copy_checked, checked_texel_row_length};
use super::descriptors::{VulkanBindGroupEntry, VulkanBindResource};
use super::pass_state::{flush_graphics, texture_uses_to_vk_layout, validate_texture_transition};
use super::query::validate::{
    resolve_push_constant_stages, validate_clear_buffer_usage, validate_clear_texture,
    validate_copy_buffer_to_buffer, validate_index_buffer, validate_indirect_buffer,
    validate_query_range, validate_scissor_rect, validate_vertex_buffer,
};
use super::{VulkanError, build_buf_img_copy, exports, vk_ffi as vk};

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    #[cfg(feature = "wgsl-compiler")]
    crate::register_wgsl_compiler();
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn assert_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    assert!(
        rune_core::task::block_on(scope.pop()).is_some(),
        "expected Validation error for: {label}",
    );
}

fn assert_no_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_none(), "unexpected Validation error for {label}: {err:?}");
}

fn meta(
    size: Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    dimension: TextureDimension,
    format: TextureFormat,
) -> CopyTextureMeta {
    CopyTextureMeta {
        format,
        dimension,
        size,
        mip_level_count,
        array_layer_count: if dimension == TextureDimension::D3 {
            1
        } else {
            size.depth_or_array_layers.max(1)
        },
        sample_count,
    }
}

fn buf_info(buffer: &exports::Buffer) -> TexelCopyBufferInfo<&exports::Buffer> {
    TexelCopyBufferInfo {
        buffer,
        layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
    }
}

fn ext(width: u32, height: u32, depth_or_array_layers: u32) -> Extent3d {
    Extent3d { width, height, depth_or_array_layers }
}

fn assert_transition_usage_validation() {
    let sampled = TextureUsages::TEXTURE_BINDING;
    assert_eq!(validate_texture_transition(TextureUses::empty(), sampled, false, false).unwrap(), None);
    assert_eq!(validate_texture_transition(TextureUses::UNINITIALIZED, sampled, false, false).unwrap(), None);
    assert_eq!(
        validate_texture_transition(TextureUses::RESOURCE, sampled, false, false).unwrap(),
        Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
    );
    for bad in [
        TextureUses::COPY_SRC,
        TextureUses::COPY_DST,
        TextureUses::STORAGE_READ_ONLY,
        TextureUses::STORAGE_WRITE_ONLY,
        TextureUses::STORAGE_READ_WRITE,
        TextureUses::STORAGE_ATOMIC,
        TextureUses::COLOR_TARGET,
        TextureUses::DEPTH_STENCIL_READ,
        TextureUses::DEPTH_STENCIL_WRITE,
        TextureUses::PRESENT,
        TextureUses::COPY_SRC | TextureUses::RESOURCE,
    ] {
        assert!(
            matches!(validate_texture_transition(bad, sampled, false, false), Err(VulkanError::InvalidArgument(_))),
            "sampled-only texture must reject {:#x}", bad.bits(),
        );
    }
    assert_eq!(
        validate_texture_transition(TextureUses::COPY_SRC, TextureUsages::COPY_SRC, false, false).unwrap(),
        Some(vk::ImageLayout::TRANSFER_SRC_OPTIMAL),
    );
    assert_eq!(
        validate_texture_transition(TextureUses::COPY_DST, TextureUsages::COPY_DST, false, false).unwrap(),
        Some(vk::ImageLayout::TRANSFER_DST_OPTIMAL),
    );
    for st in [TextureUses::STORAGE_READ_ONLY, TextureUses::STORAGE_WRITE_ONLY, TextureUses::STORAGE_READ_WRITE] {
        assert_eq!(
            validate_texture_transition(st, TextureUsages::STORAGE_BINDING, false, false).unwrap(),
            Some(vk::ImageLayout::GENERAL),
        );
    }
    assert!(validate_texture_transition(TextureUses::STORAGE_ATOMIC, TextureUsages::STORAGE_BINDING, false, false).is_err());
    assert_eq!(
        validate_texture_transition(
            TextureUses::STORAGE_ATOMIC,
            TextureUsages::STORAGE_BINDING | TextureUsages::STORAGE_ATOMIC,
            false,
            false,
        )
        .unwrap(),
        Some(vk::ImageLayout::GENERAL),
    );
    assert_eq!(
        validate_texture_transition(TextureUses::COLOR_TARGET, TextureUsages::RENDER_ATTACHMENT, false, false).unwrap(),
        Some(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
    );
    assert!(validate_texture_transition(TextureUses::COLOR_TARGET, TextureUsages::RENDER_ATTACHMENT, true, false).is_err());
    assert!(
        validate_texture_transition(
            TextureUses::COLOR_TARGET | TextureUses::COPY_SRC,
            TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            true,
            false,
        )
        .is_err()
    );
    assert_eq!(
        validate_texture_transition(
            TextureUses::DEPTH_STENCIL_READ | TextureUses::DEPTH_STENCIL_WRITE,
            TextureUsages::RENDER_ATTACHMENT,
            true,
            false,
        )
        .unwrap(),
        Some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
    );
    assert!(validate_texture_transition(TextureUses::DEPTH_STENCIL_WRITE, TextureUsages::RENDER_ATTACHMENT, false, false).is_err());
    assert_eq!(
        validate_texture_transition(TextureUses::PRESENT, TextureUsages::RENDER_ATTACHMENT, false, true).unwrap(),
        Some(vk::ImageLayout::PRESENT_SRC_KHR),
    );
    assert!(validate_texture_transition(TextureUses::PRESENT | TextureUses::RESOURCE, TextureUsages::TEXTURE_BINDING, false, true).is_err());
}

#[test]
fn depth_stencil_aspect_zero_extent_z_bounds_and_msaa_copy_guards() {
    assert_eq!(texture_uses_to_vk_layout(TextureUses::empty(), false), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::UNINITIALIZED, false), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::UNKNOWN, true), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::PRESENT, false), Some(vk::ImageLayout::PRESENT_SRC_KHR));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::PRESENT | TextureUses::RESOURCE, false), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::COPY_SRC, false), Some(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::COPY_DST, true), Some(vk::ImageLayout::TRANSFER_DST_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::RESOURCE, false), Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::RESOURCE, true), Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::COLOR_TARGET, false), Some(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::COLOR_TARGET, true), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::DEPTH_STENCIL_WRITE, true), Some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::DEPTH_STENCIL_READ, true), Some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::DEPTH_STENCIL_WRITE, false), None);
    assert_eq!(texture_uses_to_vk_layout(TextureUses::STORAGE_READ_WRITE, false), Some(vk::ImageLayout::GENERAL));
    assert_eq!(texture_uses_to_vk_layout(TextureUses::COPY_SRC | TextureUses::RESOURCE, false), Some(vk::ImageLayout::GENERAL));
    assert_transition_usage_validation();

    // MSAA copy rejection (VUID-00179).
    let msaa = meta(ext(4, 4, 1), 1, 4, TextureDimension::D2, TextureFormat::Rgba8Unorm);
    assert!(matches!(
        build_buf_img_copy_checked(256, 0, 16, 4, msaa, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All),
        Err(VulkanError::InvalidArgument(_))
    ));

    // Combined depth-stencil, single-aspect depth/stencil, color, and multi-planar guards (VUID-00212).
    let d32s8 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Depth32FloatStencil8);
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, d32s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    let d_reg = build_buf_img_copy_checked(64, 0, 16, 4, d32s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::DepthOnly)
        .expect("d32s8 depth")
        .expect("non-empty");
    assert_eq!(d_reg.image_subresource.aspect_mask, vk::ImageAspectFlags::DEPTH);
    assert_eq!(d_reg.buffer_row_length, 4);
    let s_reg = build_buf_img_copy_checked(16, 0, 4, 4, d32s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::StencilOnly)
        .expect("d32s8 stencil")
        .expect("non-empty");
    assert_eq!(s_reg.image_subresource.aspect_mask, vk::ImageAspectFlags::STENCIL);
    assert!(build_buf_img_copy_checked(15, 0, 4, 4, d32s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::StencilOnly).is_err());

    let d24s8 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Depth24PlusStencil8);
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, d24s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, d24s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::DepthOnly).is_err());
    assert_eq!(
        build_buf_img_copy_checked(16, 0, 4, 0, d24s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::StencilOnly)
            .unwrap()
            .unwrap()
            .image_subresource
            .aspect_mask,
        vk::ImageAspectFlags::STENCIL,
    );

    let d24 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Depth24Plus);
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, d24, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, d24, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::DepthOnly).is_err());

    let d16 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Depth16Unorm);
    assert_eq!(
        build_buf_img_copy_checked(32, 0, 8, 0, d16, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All)
            .unwrap()
            .unwrap()
            .image_subresource
            .aspect_mask,
        vk::ImageAspectFlags::DEPTH,
    );
    assert!(build_buf_img_copy_checked(32, 0, 8, 0, d16, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::StencilOnly).is_err());

    let s8 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Stencil8);
    assert_eq!(
        build_buf_img_copy_checked(16, 0, 4, 0, s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All)
            .unwrap()
            .unwrap()
            .image_subresource
            .aspect_mask,
        vk::ImageAspectFlags::STENCIL,
    );
    assert!(build_buf_img_copy_checked(16, 0, 4, 0, s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::DepthOnly).is_err());

    // Multi-planar NV12/P010: single-plane aspect, Plane1 2x2 subsampling, and even-dimension rules.
    let nv12 = meta(ext(4, 4, 1), 3, 1, TextureDimension::D2, TextureFormat::NV12);
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, nv12, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(256, 0, 0, 0, nv12, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane2).is_err());
    assert_eq!(
        build_buf_img_copy_checked(16, 0, 4, 0, nv12, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::Plane0)
            .unwrap()
            .unwrap()
            .image_subresource
            .aspect_mask,
        vk::ImageAspectFlags::PLANE_0,
    );
    assert!(build_buf_img_copy_checked(64, 0, 8, 0, nv12, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::Plane1).is_err());
    assert!(build_buf_img_copy_checked(64, 0, 4, 0, nv12, 0, Origin3d { x: 1, y: 0, z: 0 }, ext(2, 2, 1), TextureAspect::Plane1).is_err());
    assert!(build_buf_img_copy_checked(7, 0, 4, 0, nv12, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1).is_err());
    let nv12_p1 = build_buf_img_copy_checked(8, 0, 4, 0, nv12, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1)
        .unwrap()
        .unwrap();
    assert_eq!(nv12_p1.image_subresource.aspect_mask, vk::ImageAspectFlags::PLANE_1);
    assert_eq!((nv12_p1.image_extent.width, nv12_p1.image_extent.height, nv12_p1.image_extent.depth), (2, 2, 1));
    assert_eq!(nv12_p1.buffer_row_length, 2);
    assert!(build_buf_img_copy_checked(16, 0, 0, 0, nv12, 2, Origin3d::ZERO, ext(1, 1, 1), TextureAspect::Plane0).is_err());
    assert!(build_buf_img_copy_checked(16, 0, 0, 0, nv12, 2, Origin3d::ZERO, ext(1, 1, 1), TextureAspect::Plane1).is_err());

    let p010 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::P010);
    assert!(build_buf_img_copy_checked(64, 0, 16, 0, p010, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::Plane1).is_err());
    let p010_p1 = build_buf_img_copy_checked(16, 0, 8, 0, p010, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1)
        .unwrap()
        .unwrap();
    assert_eq!((p010_p1.image_extent.width, p010_p1.image_extent.height, p010_p1.image_extent.depth), (2, 2, 1));
    for odd in [
        meta(ext(5, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::NV12),
        meta(ext(4, 5, 1), 1, 1, TextureDimension::D2, TextureFormat::NV12),
        meta(ext(3, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::P010),
    ] {
        assert!(build_buf_img_copy_checked(64, 0, 0, 0, odd, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane0).is_err());
        assert!(build_buf_img_copy_checked(64, 0, 0, 0, odd, 0, Origin3d::ZERO, ext(1, 1, 1), TextureAspect::Plane1).is_err());
    }

    // Z-bounds, mip bounds, overflow, rows_per_image, and compressed block alignment (VUID-01700).
    let arr = meta(ext(4, 4, 3), 1, 1, TextureDimension::D2, TextureFormat::Rgba8Unorm);
    let arr_r = build_buf_img_copy_checked(128, 0, 16, 4, arr, 0, Origin3d { x: 0, y: 0, z: 1 }, ext(4, 4, 2), TextureAspect::All)
        .unwrap()
        .unwrap();
    assert_eq!((arr_r.image_subresource.base_array_layer, arr_r.image_subresource.layer_count), (1, 2));
    assert!(build_buf_img_copy_checked(256, 0, 16, 4, arr, 0, Origin3d { x: 0, y: 0, z: 2 }, ext(4, 4, 2), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(256, 0, 16, 4, arr, 0, Origin3d { x: 0, y: 0, z: u32::MAX }, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(u64::MAX, 0, 16, u32::MAX, arr, 0, Origin3d::ZERO, ext(4, 4, 2), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(128, 0, 16, u32::MAX, arr, 0, Origin3d::ZERO, ext(4, 4, 2), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(u64::MAX, 0, u32::MAX & !3, u32::MAX, arr, 0, Origin3d::ZERO, ext(4, 4, 3), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(128, 0, 16, 2, arr, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 0, 16, 4, arr, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::DepthOnly).is_err());

    let vol = meta(ext(4, 4, 4), 3, 1, TextureDimension::D3, TextureFormat::Rgba8Unorm);
    assert!(build_buf_img_copy_checked(64, 0, 8, 2, vol, 1, Origin3d::ZERO, ext(2, 2, 2), TextureAspect::All).unwrap().is_some());
    assert!(build_buf_img_copy_checked(64, 0, 8, 2, vol, 1, Origin3d { x: 0, y: 0, z: 1 }, ext(2, 2, 2), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 0, 8, 2, vol, 3, Origin3d::ZERO, ext(1, 1, 1), TextureAspect::All).is_err());

    // Compressed block alignment and small-mip clamping (VUID-00207 / VUID-00208).
    let bc1 = meta(ext(8, 8, 1), 4, 1, TextureDimension::D2, TextureFormat::Bc1RgbaUnorm);
    assert_eq!(
        build_buf_img_copy_checked(8, 0, 8, 1, bc1, 0, Origin3d { x: 4, y: 0, z: 0 }, ext(4, 4, 1), TextureAspect::All)
            .unwrap()
            .unwrap()
            .buffer_image_height,
        4,
    );
    assert!(build_buf_img_copy_checked(32, 0, 8, 0, bc1, 0, Origin3d { x: 2, y: 0, z: 0 }, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(32, 0, 16, 0, bc1, 0, Origin3d::ZERO, ext(6, 4, 1), TextureAspect::All).is_err());
    let bc1_mip2_phys = build_buf_img_copy_checked(8, 0, 8, 1, bc1, 2, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All)
        .unwrap()
        .unwrap();
    assert_eq!((bc1_mip2_phys.image_extent.width, bc1_mip2_phys.image_extent.height, bc1_mip2_phys.image_extent.depth), (2, 2, 1));
    assert_eq!((bc1_mip2_phys.buffer_row_length, bc1_mip2_phys.buffer_image_height), (4, 4));
    let bc1_mip2_log = build_buf_img_copy_checked(8, 0, 8, 1, bc1, 2, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::All)
        .unwrap()
        .unwrap();
    assert_eq!((bc1_mip2_log.image_extent.width, bc1_mip2_log.image_extent.height), (2, 2));
    assert!(build_buf_img_copy_checked(8, 0, 8, 1, bc1, 2, Origin3d::ZERO, ext(3, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(7, 0, 8, 1, bc1, 2, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    let bc1_mip3 = build_buf_img_copy_checked(8, 0, 0, 0, bc1, 3, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All)
        .unwrap()
        .unwrap();
    assert_eq!((bc1_mip3.image_extent.width, bc1_mip3.image_extent.height), (1, 1));
    assert!(build_buf_img_copy_checked(8, 0, 0, 0, bc1, 3, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::All).is_err());
    let bc1_5x5 = meta(ext(5, 5, 1), 1, 1, TextureDimension::D2, TextureFormat::Bc1RgbaUnorm);
    let bc1_edge = build_buf_img_copy_checked(8, 0, 8, 1, bc1_5x5, 0, Origin3d { x: 4, y: 4, z: 0 }, ext(4, 4, 1), TextureAspect::All)
        .unwrap()
        .unwrap();
    assert_eq!((bc1_edge.image_extent.width, bc1_edge.image_extent.height), (1, 1));
    assert!(build_buf_img_copy_checked(8, 0, 8, 1, bc1_5x5, 0, Origin3d { x: 4, y: 4, z: 0 }, ext(2, 2, 1), TextureAspect::All).is_err());

    // Buffer-offset alignment (VUID-00193 / VUID-09104).
    let rgba = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Rgba8Unorm);
    let r8 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::R8Unorm);
    let bc7 = meta(ext(4, 4, 1), 1, 1, TextureDimension::D2, TextureFormat::Bc7RgbaUnorm);
    assert!(build_buf_img_copy_checked(128, 1, 16, 4, rgba, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(128, 4, 16, 4, rgba, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(17, 1, 4, 4, r8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(64, 2, 8, 4, d16, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 4, 8, 4, d16, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(64, 2, 4, 4, d32s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::StencilOnly).is_err());
    assert!(build_buf_img_copy_checked(64, 2, 4, 4, s8, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 4, 8, 1, bc1, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 8, 8, 1, bc1, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(64, 8, 16, 1, bc7, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(64, 16, 16, 1, bc7, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::All).is_ok());
    assert!(build_buf_img_copy_checked(17, 1, 4, 0, nv12, 0, Origin3d::ZERO, ext(4, 4, 1), TextureAspect::Plane0).is_ok());
    assert!(build_buf_img_copy_checked(16, 1, 4, 0, nv12, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1).is_err());
    assert!(build_buf_img_copy_checked(16, 2, 4, 0, nv12, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1).is_ok());
    assert!(build_buf_img_copy_checked(32, 2, 8, 0, p010, 0, Origin3d::ZERO, ext(2, 2, 1), TextureAspect::Plane1).is_err());

    // Zero-extent copies validate offset bounds/alignment, bytes_per_row, and rows_per_image (VUID-06659).
    assert!(build_buf_img_copy_checked(0, 0, 0, 0, rgba, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).unwrap().is_none());
    assert!(build_buf_img_copy_checked(16, 16, 16, 0, rgba, 0, Origin3d::ZERO, ext(4, 0, 1), TextureAspect::All).unwrap().is_none());
    assert!(build_buf_img_copy_checked(16, 16, 0, 0, rgba, 0, Origin3d::ZERO, ext(4, 4, 0), TextureAspect::All).unwrap().is_none());
    assert!(build_buf_img_copy_checked(16, 16, 8, 0, rgba, 0, Origin3d::ZERO, ext(4, 0, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 1, 0, 0, rgba, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 2, 0, 0, d16, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 17, 0, 0, rgba, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 0, 6, 0, rgba, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 0, 16, 2, arr, 0, Origin3d::ZERO, ext(0, 4, 2), TextureAspect::All).is_err());
    assert!(build_buf_img_copy_checked(16, 0, 16, 4, arr, 0, Origin3d::ZERO, ext(0, 4, 2), TextureAspect::All).unwrap().is_none());
    assert!(build_buf_img_copy_checked(16, 0, 8, (u32::MAX / 4) + 1, bc1, 0, Origin3d::ZERO, ext(0, 4, 1), TextureAspect::All).is_err());
    assert_eq!(checked_texel_row_length(0, 4, 1).unwrap(), 0);
    assert_eq!(checked_texel_row_length(16, 8, 4).unwrap(), 8);
    assert!(checked_texel_row_length(u32::MAX & !1, 2, 4).is_err());

    let Some((device, queue)) = open_test_device() else { return };

    // Real encoder usage checks, aspect forwarding, zero-extent no-op, and transition_resources.
    let copy_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("copy_tex"), size: ext(4, 4, 1), mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let raw_copy_tex = copy_tex.raw_vulkan().expect("copy_tex");
    assert!(build_buf_img_copy(16, 0, 0, 0, raw_copy_tex, 0, Origin3d::ZERO, ext(0, 4, 1)).is_err());
    let no_copy_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("no_copy_tex"), size: ext(4, 4, 1), mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    let copy_buf = device.create_buffer(&BufferDescriptor {
        label: Some("copy_buf"), size: 64, usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let no_copy_buf = device.create_buffer(&BufferDescriptor {
        label: Some("no_copy_buf"), size: 64, usage: BufferUsages::UNIFORM, mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    assert_no_validation(&device, "zero-extent copy_buffer_to_texture", || {
        enc.copy_buffer_to_texture(buf_info(&copy_buf), copy_tex.as_image_copy(), ext(0, 4, 1));
        enc.copy_texture_to_buffer(copy_tex.as_image_copy(), buf_info(&copy_buf), ext(4, 4, 0));
    });
    assert_validation(&device, "b2t missing buf COPY_SRC", || {
        enc.copy_buffer_to_texture(buf_info(&no_copy_buf), copy_tex.as_image_copy(), ext(4, 4, 1));
    });
    assert_validation(&device, "b2t missing tex COPY_DST", || {
        enc.copy_buffer_to_texture(buf_info(&copy_buf), no_copy_tex.as_image_copy(), ext(4, 4, 1));
    });
    assert_validation(&device, "t2b missing tex COPY_SRC", || {
        enc.copy_texture_to_buffer(no_copy_tex.as_image_copy(), buf_info(&copy_buf), ext(4, 4, 1));
    });
    assert_validation(&device, "t2b missing buf COPY_DST", || {
        enc.copy_texture_to_buffer(copy_tex.as_image_copy(), buf_info(&no_copy_buf), ext(4, 4, 1));
    });
    assert_validation(&device, "b2t invalid DepthOnly aspect on color texture", || {
        enc.copy_buffer_to_texture(
            buf_info(&copy_buf),
            TexelCopyTextureInfo { texture: &copy_tex, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::DepthOnly },
            ext(4, 4, 1),
        );
    });
    assert_no_validation(&device, "transition_resources valid", || {
        enc.transition_resources(
            core::iter::empty(),
            [TextureTransition { texture: &copy_tex, selector: None, state: TextureUses::COPY_SRC }].into_iter(),
        );
    });
    assert_validation(&device, "transition_resources sampled-only to COPY_SRC", || {
        enc.transition_resources(
            core::iter::empty(),
            [TextureTransition { texture: &no_copy_tex, selector: None, state: TextureUses::COPY_SRC }].into_iter(),
        );
    });
    assert_validation(&device, "transition_resources oob selector", || {
        enc.transition_resources(
            core::iter::empty(),
            [TextureTransition {
                texture: &copy_tex,
                selector: Some(TextureSelector { mips: 0..2, layers: 0..1 }),
                state: TextureUses::RESOURCE,
            }]
            .into_iter(),
        );
    });
    assert_validation(&device, "write_texture missing COPY_DST", || {
        queue.write_texture(
            no_copy_tex.as_image_copy(),
            &[0u8; 64],
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
            ext(4, 4, 1),
        );
    });
    drop(enc);
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn compute_cached_bind_group_restores_sampled_layout_and_unclosed_occlusion_query_ends_cleanly() {
    let Some((device, queue)) = open_test_device() else { return };
    let wgsl = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(0) var dst_tex: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(1)
fn main() {
    let c = textureLoad(src_tex, vec2<i32>(0, 0), 0);
    textureStore(dst_tex, vec2<i32>(0, 0), c);
}
"#;
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("copy_compute"),
        source: ShaderSource::Wgsl(Cow::Borrowed(wgsl)),
    });
    let bgl_sample = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("sample_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: false },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    });
    let bgl_storage = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("storage_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::StorageTexture {
                access: StorageTextureAccess::WriteOnly,
                format: TextureFormat::Rgba8Unorm,
                view_dimension: TextureViewDimension::D2,
            },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("copy_pl"),
        bind_group_layouts: &[Some(&bgl_sample), Some(&bgl_storage)],
        immediate_size: 0,
    });
    let pipe = device.create_compute_pipeline(&exports::ComputePipelineDescriptor {
        label: Some("copy_pipe"),
        layout: Some(&pl),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    let mk_tex = |label| {
        device.create_texture(&exports::TextureDescriptor {
            label: Some(label), size: ext(4, 4, 1), mip_level_count: 1, sample_count: 1,
            dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let (tex_a, tex_b) = (mk_tex("tex_a"), mk_tex("tex_b"));
    let (view_a, view_b) = (tex_a.create_view(&TextureViewDescriptor::default()), tex_b.create_view(&TextureViewDescriptor::default()));
    queue.write_texture(
        tex_a.as_image_copy(),
        &[0u8, 255, 0, 255].repeat(16),
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        ext(4, 4, 1),
    );
    let mk_bg = |label: &str, layout: &exports::BindGroupLayout, view: &exports::TextureView| {
        device.create_bind_group(&exports::BindGroupDescriptor {
            label: Some(label),
            layout,
            entries: &[exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(view) }],
        })
    };
    let bg_sa = mk_bg("bg_sa", &bgl_sample, &view_a);
    let bg_wa = mk_bg("bg_wa", &bgl_storage, &view_a);
    let bg_wb = mk_bg("bg_wb", &bgl_storage, &view_b);

    // Conflicting layouts across active sets (sampled + storage on same subresource) must fail.
    assert_validation(&device, "compute layout conflict on same subresource", || {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_pipeline(&pipe);
        cp.set_bind_group(0, &bg_sa, &[]);
        cp.set_bind_group(1, &bg_wa, &[]);
        cp.dispatch_workgroups(1, 1, 1);
    });

    // Cached hardware-bound Set 0 must still transition back to SHADER_READ_ONLY_OPTIMAL before dispatch.
    let raw_pipe = pipe.raw.as_ref().expect("compute pipe");
    let raw_bg_sa = bg_sa.raw.as_ref().expect("bg_sa");
    let raw_bg_wa = bg_wa.raw.as_ref().expect("bg_wa");
    let raw_bg_wb = bg_wb.raw.as_ref().expect("bg_wb");
    let raw_a = tex_a.raw_vulkan().expect("tex_a");
    let raw_b = tex_b.raw_vulkan().expect("tex_b");
    let (key_a, key_b) = (Arc::as_ptr(&raw_a.inner).addr(), Arc::as_ptr(&raw_b.inner).addr());
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("copy_rb"), size: 64, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let raw_rb = rb.raw_vulkan().expect("rb");

    let mut raw_enc = device.0.create_command_encoder().expect("raw enc");
    raw_enc.pass_binds.set_pipeline_layout(Arc::clone(raw_pipe.layout()));
    raw_enc.pass_binds.set_vk_bind_group(&device.0.shared, 0, Some(raw_bg_sa), &[]).expect("gfx bg0");
    raw_enc.pass_binds.set_vk_bind_group(&device.0.shared, 1, Some(raw_bg_wa), &[]).expect("gfx bg1");
    assert!(matches!(flush_graphics(&mut raw_enc), Err(VulkanError::InvalidArgument(_))));
    raw_enc.pass_binds.reset();

    {
        let mut cp = raw_enc.begin_compute_pass();
        cp.set_pipeline(raw_pipe).expect("set pipe");
        cp.set_bind_group(0, Some(raw_bg_sa), &[]).expect("set bg0");
        cp.set_bind_group(1, Some(raw_bg_wb), &[]).expect("set bg1");
        cp.dispatch_workgroups(1, 1, 1);
        core::mem::forget(cp);
    }
    assert_eq!(raw_enc.uses.bind_groups.len(), 2);
    raw_enc.transition_texture(raw_a, vk::ImageLayout::GENERAL).expect("tex_a to general");
    assert_eq!(raw_enc.local_images.get(&(key_a, 0, 0)).expect("a").2.layout, vk::ImageLayout::GENERAL);
    assert_no_validation(&device, "cached Set 0 compute dispatch restores sampled layout", || {
        let mut cp = VulkanComputePass { encoder: &mut raw_enc, end_timestamp: None };
        cp.dispatch_workgroups(1, 1, 1);
        core::mem::forget(cp);
    });
    assert_eq!(raw_enc.uses.bind_groups.len(), 2, "Set 0/1 stayed hardware-cached (already_bound)");
    assert_eq!(
        raw_enc.local_images.get(&(key_a, 0, 0)).expect("a restored").2.layout,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    );
    drop(VulkanComputePass { encoder: &mut raw_enc, end_timestamp: None });
    assert_eq!(
        raw_enc.local_images.get(&(key_b, 0, 0)).expect("b post-pass").2.layout,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    );
    raw_enc.copy_texture_to_buffer(raw_b, 0, Origin3d::ZERO, raw_rb, 0, 16, 4, ext(4, 4, 1)).expect("copy b");
    queue.0.submit(vec![raw_enc.finish().expect("finish compute")]).expect("submit compute");
    raw_rb.map_sync(MapMode::Read, 0..64, Some(Duration::from_secs(5))).expect("map_sync");
    assert_eq!(&raw_rb.get_mapped_range(0..64).expect("mapped")[0..4], &[0, 255, 0, 255]);
    raw_rb.unmap().expect("unmap");

    // Unclosed occlusion query ends before vkCmdEndRenderPass (VUID-07004) in both Drop paths.
    let oqs = device.create_query_set(&QuerySetDescriptor {
        label: Some("occ_qs"), ty: QueryType::Occlusion, count: 2,
    });
    let rt = device.create_texture(&exports::TextureDescriptor {
        label: Some("occ_rt"), size: ext(4, 4, 1), mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    let rt_view = rt.create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    assert_validation(&device, "unclosed exports::RenderPass occlusion query", || {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("unclosed_occ"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            occlusion_query_set: Some(&oqs),
            ..Default::default()
        });
        rp.begin_occlusion_query(0);
    });
    queue.submit([enc.finish()]);

    let raw_oqs = oqs.raw.as_ref().expect("oqs");
    let raw_rt_view = rt_view.raw.as_ref().expect("rt_view");
    let mut occ_enc = device.0.create_command_encoder().expect("occ enc");
    occ_enc.reset_query_set(raw_oqs, 0..2).expect("reset occ");
    {
        let mut rp = occ_enc
            .begin_render_pass(&RenderPassDesc {
                color_attachments: &[Some(ColorAttachment {
                    view: raw_rt_view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin raw rp");
        rp.occlusion_query_set = Some(raw_oqs.clone());
        rp.begin_occlusion_query(1).expect("begin raw occ");
    }
    queue.0.submit(vec![occ_enc.finish().expect("finish occ")]).expect("submit occ");
    device.poll(PollType::wait_indefinitely()).expect("poll final");
}

#[test]
#[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted query ranges")]
fn query_and_clear_texture_pure_validation_matrix() {
    let full = ImageSubresourceRange::default();
    let cd = TextureUsages::COPY_DST;
    let clr = |fmt, samples, usage, owned, mips, layers, r: &ImageSubresourceRange| {
        validate_clear_texture(fmt, samples, usage, owned, mips, layers, r)
    };
    let is_inv = |r: Result<Option<vk::ImageSubresourceRange>, VulkanError>| {
        matches!(r, Err(VulkanError::InvalidArgument(_)))
    };

    // Owned textures implicitly receive TRANSFER_DST; external/swapchain require explicit COPY_DST.
    assert_eq!(
        clr(TextureFormat::Rgba8Unorm, 1, TextureUsages::TEXTURE_BINDING, true, 3, 2, &full).unwrap(),
        Some(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0, level_count: 3, base_array_layer: 0, layer_count: 2,
        }),
    );
    let sub = ImageSubresourceRange {
        aspect: TextureAspect::All, base_mip_level: 1, mip_level_count: Some(2),
        base_array_layer: 1, array_layer_count: Some(1),
    };
    let ok_ext = clr(TextureFormat::Rgba8Unorm, 1, cd, false, 3, 2, &sub).unwrap().unwrap();
    assert_eq!((ok_ext.base_mip_level, ok_ext.level_count, ok_ext.base_array_layer, ok_ext.layer_count), (1, 2, 1, 1));
    assert!(is_inv(clr(TextureFormat::Rgba8Unorm, 1, TextureUsages::TEXTURE_BINDING, false, 1, 1, &full)));
    assert!(is_inv(clr(TextureFormat::Rgba8Unorm, 1, TextureUsages::RENDER_ATTACHMENT, false, 1, 1, &full)));

    // Reject compressed, multi-planar, and multisampled textures.
    for fmt in [TextureFormat::Bc1RgbaUnorm, TextureFormat::Etc2Rgba8Unorm, TextureFormat::NV12, TextureFormat::P010] {
        assert!(is_inv(clr(fmt, 1, cd, true, 1, 1, &full)));
    }
    assert!(is_inv(clr(TextureFormat::NV12, 1, cd, true, 1, 1, &ImageSubresourceRange { aspect: TextureAspect::Plane0, ..full })));
    for samples in [0, 2, 4] {
        assert!(is_inv(clr(TextureFormat::Rgba8Unorm, samples, cd, true, 1, 1, &full)));
    }

    // Aspect compatibility matrix.
    for (fmt, aspect) in [
        (TextureFormat::Rgba8Unorm, TextureAspect::DepthOnly),
        (TextureFormat::Rgba8Unorm, TextureAspect::StencilOnly),
        (TextureFormat::Rgba8Unorm, TextureAspect::Plane0),
        (TextureFormat::Rgba8Unorm, TextureAspect::Plane1),
        (TextureFormat::Rgba8Unorm, TextureAspect::Plane2),
        (TextureFormat::Depth32Float, TextureAspect::StencilOnly),
        (TextureFormat::Stencil8, TextureAspect::DepthOnly),
        (TextureFormat::Depth32FloatStencil8, TextureAspect::Plane0),
    ] {
        assert!(is_inv(clr(fmt, 1, cd, true, 1, 1, &ImageSubresourceRange { aspect, ..full })));
    }
    for (fmt, aspect, want) in [
        (TextureFormat::Depth32Float, TextureAspect::All, vk::ImageAspectFlags::DEPTH),
        (TextureFormat::Stencil8, TextureAspect::All, vk::ImageAspectFlags::STENCIL),
        (TextureFormat::Depth32FloatStencil8, TextureAspect::All, vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL),
        (TextureFormat::Depth24PlusStencil8, TextureAspect::DepthOnly, vk::ImageAspectFlags::DEPTH),
        (TextureFormat::Depth24PlusStencil8, TextureAspect::StencilOnly, vk::ImageAspectFlags::STENCIL),
    ] {
        let got = clr(fmt, 1, cd, true, 1, 1, &ImageSubresourceRange { aspect, ..full }).unwrap().unwrap();
        assert_eq!(got.aspect_mask, want);
    }

    // OOB base/count, u32 overflow, and validated zero-count no-ops (3 mips, 2 layers).
    for (bm, mc, bl, lc) in [
        (3, None, 0, None), (4, Some(0), 0, None), (2, Some(2), 0, None),
        (u32::MAX, Some(1), 0, None), (1, Some(u32::MAX), 0, None),
        (0, None, 2, None), (0, None, 3, Some(0)), (0, None, 1, Some(2)),
        (0, None, u32::MAX, Some(1)), (0, None, 1, Some(u32::MAX)), (0, Some(0), 2, None),
    ] {
        let r = ImageSubresourceRange {
            aspect: TextureAspect::All, base_mip_level: bm, mip_level_count: mc,
            base_array_layer: bl, array_layer_count: lc,
        };
        assert!(is_inv(clr(TextureFormat::Rgba8Unorm, 1, cd, true, 3, 2, &r)));
    }
    let zero_mip = ImageSubresourceRange { base_mip_level: 3, mip_level_count: Some(0), ..full };
    let zero_layer = ImageSubresourceRange { base_array_layer: 2, array_layer_count: Some(0), ..full };
    assert!(clr(TextureFormat::Rgba8Unorm, 1, cd, true, 3, 2, &zero_mip).unwrap().is_none());
    assert!(clr(TextureFormat::Rgba8Unorm, 1, cd, true, 3, 2, &zero_layer).unwrap().is_none());
    assert!(is_inv(clr(TextureFormat::Bc1RgbaUnorm, 1, cd, true, 3, 2, &zero_mip)));

    // Query range validation rejects inverted (5..2) and OOB empty (9..9) before returning 0.
    for (r, count, want) in [(0..0, 8, 0), (8..8, 8, 0), (2..5, 8, 3), (0..8, 8, 8), (0..0, 0, 0)] {
        assert_eq!(validate_query_range(&r, count).unwrap(), want);
    }
    for (r, count) in [(5..2, 8), (9..9, 8), (2..9, 8), (u32::MAX..0, 8), (1..1, 0)] {
        assert!(matches!(validate_query_range(&r, count), Err(VulkanError::InvalidArgument(_))));
    }
}

#[test]
fn scissor_buffer_indirect_and_push_constant_pure_validation_matrix() {
    let imax = i32::MAX as u32;
    let inv = |r: Result<(), VulkanError>| matches!(r, Err(VulkanError::InvalidArgument(_)));

    // Scissor rect i32 bounds, checked_add overflow, and pass extent checks.
    assert_eq!(
        validate_scissor_rect(10, 12, 12, 20, (64, 64)).unwrap(),
        vk::Rect2D { offset: vk::Offset2D { x: 10, y: 12 }, extent: vk::Extent2D { width: 12, height: 20 } },
    );
    assert!(validate_scissor_rect(64, 32, 0, 0, (64, 32)).is_ok());
    assert!(validate_scissor_rect(0, 0, imax, 1, (u32::MAX, 1)).is_ok());
    for (x, y, w, h, pass) in [
        (imax + 1, 0, 0, 0, (u32::MAX, u32::MAX)), (0, imax + 1, 0, 0, (u32::MAX, u32::MAX)),
        (imax, 0, 1, 0, (u32::MAX, u32::MAX)), (0, imax, 0, 1, (u32::MAX, u32::MAX)),
        (1, 0, u32::MAX, 0, (u32::MAX, u32::MAX)), (0, 1, 0, u32::MAX, (u32::MAX, u32::MAX)),
        (60, 0, 5, 1, (64, 32)), (0, 30, 1, 3, (64, 32)),
    ] {
        assert!(matches!(validate_scissor_rect(x, y, w, h, pass), Err(VulkanError::InvalidArgument(_))));
    }

    // copy_buffer_to_buffer: usage, distinctness, 4-byte alignment, and bounds.
    let (cs, cd, st) = (BufferUsages::COPY_SRC, BufferUsages::COPY_DST, BufferUsages::STORAGE);
    assert!(validate_copy_buffer_to_buffer(cs, 64, 4, cd, 64, 8, 16, false).is_ok());
    assert!(validate_copy_buffer_to_buffer(cs, 16, 16, cd, 16, 0, 0, false).is_ok());
    for (su, ss, so, du, ds, do_, sz, same) in [
        (st, 64, 0, cd, 64, 0, 4, false), (cs, 64, 0, st, 64, 0, 4, false),
        (cs | cd, 64, 0, cs | cd, 64, 32, 16, true), (cs | cd, 64, 0, cs | cd, 64, 0, 0, true),
        (cs, 64, 2, cd, 64, 0, 4, false), (cs, 64, 0, cd, 64, 1, 4, false),
        (cs, 64, 0, cd, 64, 0, 3, false), (cs, 64, 2, cd, 64, 0, 0, false),
        (cs, 16, 12, cd, 64, 0, 8, false), (cs, 64, 0, cd, 16, 12, 8, false),
        (cs, u64::MAX, u64::MAX - 3, cd, u64::MAX, 0, 4, false),
    ] {
        assert!(inv(validate_copy_buffer_to_buffer(su, ss, so, du, ds, do_, sz, same)));
    }

    // clear_buffer, vertex, index (2/4-byte align), and indirect buffer validators.
    assert!(validate_clear_buffer_usage(cd).is_ok());
    assert!(inv(validate_clear_buffer_usage(cs)) && inv(validate_clear_buffer_usage(BufferUsages::empty())));
    assert!(validate_vertex_buffer(0, 8, BufferUsages::VERTEX, 16, 0).is_ok());
    assert!(validate_vertex_buffer(7, 8, BufferUsages::VERTEX, 16, 15).is_ok());
    for (slot, max, u, sz, off) in [
        (8, 8, BufferUsages::VERTEX, 16, 0), (0, 8, st, 16, 0),
        (0, 8, BufferUsages::VERTEX, 16, 16), (0, 8, BufferUsages::VERTEX, 16, 17),
        (0, 8, BufferUsages::VERTEX, 0, 0),
    ] {
        assert!(inv(validate_vertex_buffer(slot, max, u, sz, off)));
    }
    assert!(validate_index_buffer(BufferUsages::INDEX, 16, 2, IndexFormat::Uint16).is_ok());
    assert!(validate_index_buffer(BufferUsages::INDEX, 16, 14, IndexFormat::Uint16).is_ok());
    assert!(validate_index_buffer(BufferUsages::INDEX, 16, 4, IndexFormat::Uint32).is_ok());
    assert!(validate_index_buffer(BufferUsages::INDEX, 16, 12, IndexFormat::Uint32).is_ok());
    for (u, sz, off, fmt) in [
        (BufferUsages::VERTEX, 16, 0, IndexFormat::Uint16), (BufferUsages::INDEX, 16, 1, IndexFormat::Uint16),
        (BufferUsages::INDEX, 16, 2, IndexFormat::Uint32), (BufferUsages::INDEX, 16, 16, IndexFormat::Uint32),
        (BufferUsages::INDEX, 16, 18, IndexFormat::Uint16), (BufferUsages::INDEX, 0, 0, IndexFormat::Uint16),
    ] {
        assert!(inv(validate_index_buffer(u, sz, off, fmt)));
    }
    let ind = BufferUsages::INDIRECT;
    assert!(validate_indirect_buffer(ind, 16, 0, 16).is_ok());
    assert!(validate_indirect_buffer(ind, 24, 4, 20).is_ok());
    assert!(validate_indirect_buffer(ind, 12, 0, 12).is_ok());
    for (u, sz, off, cmd) in [
        (st, 32, 0, 16), (ind, 32, 2, 16), (ind, 15, 0, 16),
        (ind, 19, 0, 20), (ind, 11, 0, 12), (ind, u64::MAX, u64::MAX - 3, 12),
    ] {
        assert!(inv(validate_indirect_buffer(u, sz, off, cmd)));
    }

    // Push-constant stage resolution (VUID-01795 / VUID-01796): gaps, disjoint stages, overlaps.
    let (vs, fs) = (vk::ShaderStageFlags::VERTEX, vk::ShaderStageFlags::FRAGMENT);
    let pcr = |stage_flags, offset, size| vk::PushConstantRange { stage_flags, offset, size };
    let inv_pc = |r: Result<Option<vk::ShaderStageFlags>, VulkanError>| {
        matches!(r, Err(VulkanError::InvalidArgument(_)))
    };
    let single = [pcr(vs, 0, 16)];
    let disjoint = [pcr(vs, 0, 16), pcr(fs, 16, 16)];
    let gapped = [pcr(vs, 0, 8), pcr(vs, 16, 8)];
    let partial = [pcr(vs, 0, 16), pcr(fs, 8, 16)];
    let empty_stage = [pcr(vk::ShaderStageFlags::empty(), 0, 16)];
    let wide = [pcr(vs, 0, 32)];
    for (ranges, off, sz, max, want) in [
        (single.as_slice(), 0, 0, 128, None), (single.as_slice(), 16, 0, 128, None),
        (disjoint.as_slice(), 0, 16, 128, Some(vs)), (disjoint.as_slice(), 16, 16, 128, Some(fs)),
        (gapped.as_slice(), 0, 8, 128, Some(vs)), (gapped.as_slice(), 16, 8, 128, Some(vs)),
        (partial.as_slice(), 0, 8, 128, Some(vs)), (partial.as_slice(), 8, 8, 128, Some(vs | fs)),
        (partial.as_slice(), 16, 8, 128, Some(fs)),
    ] {
        assert_eq!(resolve_push_constant_stages(ranges, off, sz, max).unwrap(), want);
    }
    for (ranges, off, sz, max) in [
        ([].as_slice(), 0, 0, 128), (empty_stage.as_slice(), 0, 4, 128),
        (single.as_slice(), 2, 0, 128), (single.as_slice(), 0, 2, 128),
        (wide.as_slice(), 0, 20, 16), (single.as_slice(), 12, 8, 128),
        (single.as_slice(), u32::MAX - 3, 4, u32::MAX), (single.as_slice(), 20, 0, 128),
        (disjoint.as_slice(), 0, 32, 128), (disjoint.as_slice(), 12, 8, 128),
        (gapped.as_slice(), 8, 4, 128), (gapped.as_slice(), 0, 24, 128),
        (partial.as_slice(), 0, 16, 128), (partial.as_slice(), 8, 16, 128),
    ] {
        assert!(inv_pc(resolve_push_constant_stages(ranges, off, sz, max)));
    }
}

#[test]
#[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted query ranges")]
fn live_render_pass_failed_begin_cleanup_nested_occlusion_and_pure_storage_barrier() {
    let Some((device, queue)) = open_test_device() else { return };
    let mk_tex = |label, w, h, usage| {
        device.create_texture(&exports::TextureDescriptor {
            label: Some(label), size: ext(w, h, 1), mip_level_count: 1, sample_count: 1,
            dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm, usage, view_formats: &[],
        })
    };
    let ops = Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store };
    let rt_a = mk_tex("rt_a", 4, 4, TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING);
    let rt_b = mk_tex("rt_b", 8, 8, TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING);
    let no_rt = mk_tex("no_rt", 4, 4, TextureUsages::TEXTURE_BINDING);
    let raw_rt_a = rt_a.raw_vulkan().expect("rt_a");
    let va = raw_rt_a.create_view(&TextureViewDescriptor::default()).expect("va");
    let vb = rt_b.raw_vulkan().expect("rt_b").create_view(&TextureViewDescriptor::default()).expect("vb");
    let vn = no_rt.raw_vulkan().expect("no_rt").create_view(&TextureViewDescriptor::default()).expect("vn");

    // Failed begin_render_pass must not leak staged post-pass transitions or active_render_extent.
    {
        let mut bad_enc = device.0.create_command_encoder().expect("bad_enc");
        for second in [&vb, &vn] {
            let atts = [
                Some(ColorAttachment { view: &va, resolve_target: None, ops }),
                Some(ColorAttachment { view: second, resolve_target: None, ops }),
            ];
            assert!(bad_enc.begin_render_pass(&RenderPassDesc { color_attachments: &atts, depth_stencil_attachment: None }).is_err());
            assert!(bad_enc.pending_post_pass_transitions.is_empty());
            assert!(bad_enc.local_images.is_empty());
            assert!(bad_enc.uses.views.is_empty());
            assert_eq!(bad_enc.active_render_extent, None);
        }
    }

    // Live query/clear/buffer/scissor guards, nested & unreset occlusion query rejection, and
    // deduplicated post-render-pass barrier for pure STORAGE_BINDING (no TEXTURE_BINDING).
    let rt_plain = mk_tex("rt_plain", 4, 4, TextureUsages::RENDER_ATTACHMENT);
    let rt_view = rt_plain.raw_vulkan().expect("rt_plain").create_view(&TextureViewDescriptor::default()).expect("rt_view");
    let pure_st = mk_tex("pure_st", 4, 4, TextureUsages::STORAGE_BINDING);
    let raw_st = pure_st.raw_vulkan().expect("pure_st");
    let st_view = raw_st.create_view(&TextureViewDescriptor::default()).expect("st_view");
    let bgl = device.0.create_bind_group_layout(&[BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::StorageTexture {
            access: StorageTextureAccess::WriteOnly,
            format: TextureFormat::Rgba8Unorm,
            view_dimension: TextureViewDimension::D2,
        },
        count: None,
    }]).expect("st bgl");
    let pl = device.0.create_pipeline_layout(&[&bgl], &[]).expect("st pl");
    let bg = device.0.create_bind_group(&bgl, &[VulkanBindGroupEntry {
        binding: 0, resource: VulkanBindResource::TextureView(&st_view),
    }]).expect("st bg");

    let oqs = device.create_query_set(&QuerySetDescriptor { label: Some("occ_b06"), ty: QueryType::Occlusion, count: 2 });
    let raw_oqs = oqs.raw.as_ref().expect("oqs");
    let q_dst = device.create_buffer(&BufferDescriptor {
        label: Some("q_dst"), size: 256, usage: BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC, mapped_at_creation: false,
    });
    let copy_buf = device.create_buffer(&BufferDescriptor {
        label: Some("copy_buf"), size: 64, usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let (raw_q_dst, raw_copy_buf) = (q_dst.raw_vulkan().expect("q_dst"), copy_buf.raw_vulkan().expect("copy_buf"));

    let mut enc = device.0.create_command_encoder().expect("enc");
    assert!(matches!(enc.reset_query_set(raw_oqs, 2..1), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.reset_query_set(raw_oqs, 3..3), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.resolve_query_set(raw_oqs, 2..1, raw_q_dst, 0), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.resolve_query_set(raw_oqs, 3..3, raw_q_dst, 0), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.clear_buffer(raw_q_dst, 0, Some(4)), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.copy_buffer_to_buffer(raw_copy_buf, 0, raw_copy_buf, 0, 4), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.copy_buffer_to_buffer(raw_q_dst, 0, raw_copy_buf, 0, 3), Err(VulkanError::InvalidArgument(_))));
    assert!(enc.clear_texture(raw_rt_a, &ImageSubresourceRange { base_mip_level: 1, ..Default::default() }).is_err());
    assert!(enc.clear_texture(raw_rt_a, &ImageSubresourceRange { aspect: TextureAspect::DepthOnly, ..Default::default() }).is_err());
    enc.reset_query_set(raw_oqs, 0..2).expect("reset oqs");

    {
        let mut rp = enc.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment { view: &rt_view, resolve_target: None, ops })],
            depth_stencil_attachment: None,
        }).expect("begin rp");
        assert_eq!(rp.encoder.active_render_extent, Some((4, 4)));
        assert_validation(&device, "scissor exceeds pass extent", || rp.set_scissor_rect(2, 0, 3, 2));
        assert_validation(&device, "scissor x overflows i32", || rp.set_scissor_rect(u32::MAX, 0, 1, 1));
        assert_no_validation(&device, "scissor fits pass extent", || rp.set_scissor_rect(0, 0, 4, 4));
        assert!(rp.set_vertex_buffer(0, raw_q_dst, 0).is_err());
        assert!(rp.set_index_buffer(raw_q_dst, 0, IndexFormat::Uint32).is_err());
        assert!(rp.draw_indirect(raw_q_dst, 0).is_err());
        assert!(rp.draw_indexed_indirect(raw_q_dst, 0).is_err());

        rp.occlusion_query_set = Some(raw_oqs.clone());
        rp.begin_occlusion_query(0).expect("begin occ 0");
        assert!(matches!(rp.begin_occlusion_query(1), Err(VulkanError::InvalidArgument(_))));
        assert_eq!(rp.active_occlusion_query, Some(0));
        rp.end_occlusion_query().expect("end occ 0");
        assert!(matches!(rp.begin_occlusion_query(0), Err(VulkanError::InvalidArgument(_))));
        rp.begin_occlusion_query(1).expect("begin occ 1");
        rp.end_occlusion_query().expect("end occ 1");

        rp.encoder.pass_binds.set_pipeline_layout(Arc::clone(&pl));
        rp.set_bind_group(0, Some(&bg), &[]).expect("set st bg");
        flush_graphics(rp.encoder).expect("flush pure storage 1");
        flush_graphics(rp.encoder).expect("flush pure storage 2");
        assert_eq!(rp.encoder.pending_post_pass_transitions.len(), 1, "must deduplicate pending barrier");
        assert!(!rp.encoder.uses.touched_images.contains(&raw_st.raw()));
    }

    assert_eq!(enc.active_render_extent, None);
    assert!(enc.pending_post_pass_transitions.is_empty());
    assert!(enc.uses.touched_images.contains(&raw_st.raw()), "pure STORAGE_BINDING must emit post-pass barrier");
    assert_eq!(
        enc.local_images.get(&(Arc::as_ptr(&raw_st.inner).addr(), 0, 0)).expect("st state").2.layout,
        vk::ImageLayout::GENERAL,
    );
    queue.0.submit(vec![enc.finish().expect("finish enc")]).expect("submit enc");
    device.poll(PollType::wait_indefinitely()).expect("poll b06");
}

#[test]
fn live_sparse_render_pass_key_and_3d_self_copy_layout() {
    use super::pipeline::{ColorAttachmentKey, RenderPassKey, get_or_create_render_pass};
    let Some((device, _queue)) = open_test_device() else { return };
    for (samples, has_resolve) in [(1, false), (4, true)] {
        let key = RenderPassKey {
            color_attachments: vec![None, Some(ColorAttachmentKey {
                format: TextureFormat::Rgba8Unorm, samples, load_op: 1, store_op: 0, has_resolve,
                initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            })],
            depth_stencil: None,
            fragment_density_map: None,
        };
        get_or_create_render_pass(&device.0.shared, &(key, 0)).expect("sparse render pass");
    }
    let mut enc = device.0.create_command_encoder().expect("enc");
    let too_many: Vec<Option<ColorAttachment<'_>>> = (0..=device.0.shared.limits.max_color_attachments).map(|_| None).collect();
    assert!(matches!(enc.begin_render_pass(&RenderPassDesc { color_attachments: &too_many, depth_stencil_attachment: None }), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(enc.begin_render_pass(&RenderPassDesc { color_attachments: &[None], depth_stencil_attachment: None }), Err(VulkanError::InvalidArgument(_))));
    let vol = device.create_texture(&exports::TextureDescriptor {
        label: Some("vol3d"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 }, mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D3, format: TextureFormat::Rgba8Unorm, usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST, view_formats: &[],
    });
    let raw_vol = vol.raw_vulkan().expect("vol");
    let (z0, z1, z2) = (Origin3d { x: 0, y: 0, z: 0 }, Origin3d { x: 0, y: 0, z: 1 }, Origin3d { x: 0, y: 0, z: 2 });
    assert!(matches!(enc.copy_texture_to_texture(raw_vol, 0, z0, TextureAspect::All, raw_vol, 0, z1, TextureAspect::All, Extent3d { width: 4, height: 4, depth_or_array_layers: 2 }), Err(VulkanError::InvalidArgument(_))));
    enc.copy_texture_to_texture(raw_vol, 0, z0, TextureAspect::All, raw_vol, 0, z2, TextureAspect::All, Extent3d { width: 4, height: 4, depth_or_array_layers: 1 }).expect("disjoint 3d copy");
    assert_eq!(enc.local_images.get(&(Arc::as_ptr(&raw_vol.inner).addr(), 0, 0)).expect("3d state").2.layout, vk::ImageLayout::GENERAL);
}
