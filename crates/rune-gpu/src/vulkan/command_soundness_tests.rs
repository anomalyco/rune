#[cfg(feature = "wgsl-compiler")]
use core::time::Duration;
#[cfg(feature = "wgsl-compiler")]
use std::borrow::Cow;
#[cfg(feature = "wgsl-compiler")]
use std::sync::Arc;

#[cfg(feature = "wgsl-compiler")]
use crate::types::{
    BindGroupLayoutEntry, BindingType, Color, LoadOp, MapMode, Operations,
    PipelineCompilationOptions, PollType, QuerySetDescriptor, QueryType, ShaderModuleDescriptor,
    ShaderSource, ShaderStages, StorageTextureAccess, StoreOp, TextureSampleType,
    TextureViewDescriptor, TextureViewDimension,
};
use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    Extent3d, InstanceDescriptor, Origin3d, RequestAdapterOptions, TexelCopyBufferInfo,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat,
    TextureSelector, TextureTransition, TextureUsages, TextureUses,
};

#[cfg(feature = "wgsl-compiler")]
use super::command::{ColorAttachment, RenderPassDesc, VulkanComputePass};
#[cfg(feature = "wgsl-compiler")]
use super::pass_state::flush_graphics;
use super::copy_check::{CopyTextureMeta, build_buf_img_copy_checked, checked_texel_row_length};
use super::pass_state::{texture_uses_to_vk_layout, validate_texture_transition};
use super::{VulkanError, build_buf_img_copy, exports, vk_ffi as vk};

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    #[cfg(feature = "wgsl-compiler")]
    crate::wgsl::register_runtime_hooks();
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
    let raw_copy_tex = copy_tex.raw.as_ref().expect("copy_tex");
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
    let raw_a = tex_a.raw.as_ref().expect("tex_a");
    let raw_b = tex_b.raw.as_ref().expect("tex_b");
    let (key_a, key_b) = (Arc::as_ptr(&raw_a.inner).addr(), Arc::as_ptr(&raw_b.inner).addr());
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("copy_rb"), size: 64, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let raw_rb = rb.raw.as_ref().expect("rb");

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
                color_attachments: &[ColorAttachment {
                    view: raw_rt_view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                }],
                depth_stencil_attachment: None,
            })
            .expect("begin raw rp");
        rp.occlusion_query_set = Some(raw_oqs.clone());
        rp.begin_occlusion_query(1).expect("begin raw occ");
    }
    queue.0.submit(vec![occ_enc.finish().expect("finish occ")]).expect("submit occ");
    device.poll(PollType::wait_indefinitely()).expect("poll final");
}
