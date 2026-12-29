use std::sync::atomic::Ordering;

use crate::types::{
    BindGroupLayoutEntry, BindingType, Color, DeviceDescriptor, Extent3d, InstanceDescriptor,
    LoadOp, Operations, RequestAdapterOptions, ShaderStages, StoreOp, TextureDescriptor,
    TextureDimension, TextureFormat, TextureSampleType, TextureUsages, TextureViewDescriptor,
    TextureViewDimension,
};

use super::super::command::{ColorAttachment, RenderPassDesc};
use super::super::{
    VulkanBindGroupEntry, VulkanBindResource, VulkanError, exports, vk_ffi as vk,
};
use super::{VulkanViewUsagePlan, resolve_texture_view_usage, resolve_view_aspect};

#[test]
fn resolve_view_aspect_applies_plane_override_only_for_all() {
    use crate::types::TextureAspect as A;
    assert_eq!(
        resolve_view_aspect(TextureFormat::R8Unorm, A::All, None),
        vk::ImageAspectFlags::COLOR,
    );
    assert_eq!(
        resolve_view_aspect(TextureFormat::R8Unorm, A::All, Some(vk::ImageAspectFlags::PLANE_0)),
        vk::ImageAspectFlags::PLANE_0,
    );
    assert_eq!(
        resolve_view_aspect(TextureFormat::Rg8Unorm, A::All, Some(vk::ImageAspectFlags::PLANE_1)),
        vk::ImageAspectFlags::PLANE_1,
    );
    assert_eq!(
        resolve_view_aspect(TextureFormat::R16Unorm, A::All, Some(vk::ImageAspectFlags::PLANE_0)),
        vk::ImageAspectFlags::PLANE_0,
    );
    assert_eq!(
        resolve_view_aspect(TextureFormat::Rg16Unorm, A::All, Some(vk::ImageAspectFlags::PLANE_1)),
        vk::ImageAspectFlags::PLANE_1,
    );
    assert_eq!(
        resolve_view_aspect(TextureFormat::NV12, A::Plane1, Some(vk::ImageAspectFlags::PLANE_0)),
        vk::ImageAspectFlags::PLANE_1,
    );
}

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn texture_view_usage_allows_copy_only_null_view_and_strips_transfer_override() {
    use TextureFormat as F;
    use TextureUsages as U;
    use VulkanViewUsagePlan as P;
    use vk::ImageUsageFlags as V;

    // Non-view-compatible textures/overrides (copy-only or atomic-only without STORAGE_BINDING)
    // succeed via SkipVkImageView (null VkImageView, matching Dawn, Metal, and DX12).
    for (tex_u, req) in [
        (U::COPY_SRC, None),
        (U::COPY_DST, None),
        (U::COPY_SRC | U::COPY_DST, None),
        (U::COPY_SRC | U::COPY_DST, Some(U::COPY_SRC)),
        (U::STORAGE_ATOMIC, None),
        (U::STORAGE_BINDING | U::STORAGE_ATOMIC, Some(U::STORAGE_ATOMIC)),
    ] {
        let expected = req.unwrap_or(tex_u);
        assert_eq!(
            resolve_texture_view_usage(tex_u, req, F::Rgba8Unorm, true).unwrap(),
            (expected, P::SkipVkImageView),
            "{tex_u:?} / {req:?}",
        );
    }

    // View-compatible textures allow copy-only desc.usage via SkipVkImageView (null VkImageView).
    let mixed = U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST;
    for copy_u in [U::COPY_SRC, U::COPY_DST, U::COPY_SRC | U::COPY_DST] {
        assert_eq!(
            resolve_texture_view_usage(mixed, Some(copy_u), F::Rgba8Unorm, true).unwrap(),
            (copy_u, P::SkipVkImageView),
            "{copy_u:?}",
        );
    }

    // Empty, unknown, non-subset, and bare transient usages still fail validation.
    for bad in [
        U::empty(),
        U::RENDER_ATTACHMENT,
        U::from_bits_retain(1 << 31),
    ] {
        assert!(
            matches!(
                resolve_texture_view_usage(mixed, Some(bad), F::Rgba8Unorm, true),
                Err(VulkanError::InvalidArgument(_))
            ),
            "{bad:?}",
        );
    }
    assert!(matches!(
        resolve_texture_view_usage(
            U::RENDER_ATTACHMENT | U::TRANSIENT_ATTACHMENT,
            Some(U::TRANSIENT_ATTACHMENT),
            F::Rgba8Unorm,
            true,
        ),
        Err(VulkanError::InvalidArgument(_))
    ));

    // Default / matching usage omits VkImageViewUsageCreateInfo; narrowing strips TRANSFER_SRC|DST.
    let no_override = P::CreateVkImageView { override_usage: None };
    assert_eq!(
        resolve_texture_view_usage(mixed, None, F::Rgba8Unorm, true).unwrap(),
        (mixed, no_override),
    );
    assert_eq!(
        resolve_texture_view_usage(mixed, Some(mixed), F::Rgba8Unorm, true).unwrap(),
        (mixed, no_override),
    );
    let full = U::TEXTURE_BINDING | U::STORAGE_BINDING | U::COPY_SRC | U::COPY_DST;
    let sampled_copy = U::TEXTURE_BINDING | U::COPY_SRC;
    assert_eq!(
        resolve_texture_view_usage(full, Some(sampled_copy), F::Rgba8Unorm, true).unwrap(),
        (
            sampled_copy,
            P::CreateVkImageView { override_usage: Some(V::SAMPLED) },
        ),
    );
    assert_eq!(
        resolve_texture_view_usage(full, Some(sampled_copy), F::Rgba8Unorm, false).unwrap(),
        (sampled_copy, no_override),
    );
    assert_eq!(
        resolve_texture_view_usage(
            U::RENDER_ATTACHMENT | U::COPY_DST,
            Some(U::RENDER_ATTACHMENT),
            F::Depth32Float,
            true,
        )
        .unwrap(),
        (
            U::RENDER_ATTACHMENT,
            P::CreateVkImageView { override_usage: Some(V::DEPTH_STENCIL_ATTACHMENT) },
        ),
    );

    // Exercise live Vulkan create_view, null-view rejection in passes/bind groups, and drop.
    let Some((device, _)) = open_test_device() else { return };
    let base_views = device.0.shared.counters.texture_views.load(Ordering::Relaxed);
    let mk = |usage| {
        device
            .0
            .create_texture(&TextureDescriptor {
                label: Some("view-usage"),
                size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: F::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
            .expect("texture")
    };
    let copy_only = mk(U::COPY_SRC | U::COPY_DST);
    let copy_view = copy_only
        .create_view(&TextureViewDescriptor::default())
        .expect("copy-only texture view");
    assert_eq!(copy_view.raw(), vk::ImageView::null());
    assert_eq!(copy_view.usage(), U::COPY_SRC | U::COPY_DST);

    let sampled_tex = mk(U::TEXTURE_BINDING | U::COPY_SRC);
    let narrowed_copy = sampled_tex
        .create_view(&TextureViewDescriptor {
            usage: Some(U::COPY_SRC),
            ..Default::default()
        })
        .expect("copy-only narrowed view");
    assert_eq!(narrowed_copy.raw(), vk::ImageView::null());
    assert_eq!(narrowed_copy.usage(), U::COPY_SRC);

    let narrowed_sampled = sampled_tex
        .create_view(&TextureViewDescriptor {
            usage: Some(U::TEXTURE_BINDING),
            ..Default::default()
        })
        .expect("narrow sampled view");
    assert_ne!(narrowed_sampled.raw(), vk::ImageView::null());

    // Null views must be rejected by render passes and bind groups.
    let mut enc = device.0.create_command_encoder().expect("encoder");
    assert!(matches!(
        enc.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &copy_view,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        }),
        Err(VulkanError::InvalidArgument(_)),
    ));
    let bgl = device
        .0
        .create_bind_group_layout(&[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }])
        .expect("bgl");
    assert!(matches!(
        device.0.create_bind_group(
            &bgl,
            &[VulkanBindGroupEntry {
                binding: 0,
                resource: VulkanBindResource::TextureView(&narrowed_copy),
            }],
        ),
        Err(VulkanError::InvalidArgument(_)),
    ));

    drop((copy_view, narrowed_copy, narrowed_sampled));
    assert_eq!(
        device.0.shared.counters.texture_views.load(Ordering::Relaxed),
        base_views,
    );
}
