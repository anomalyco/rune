use std::sync::Arc;

use crate::types::{
    Color, DeviceDescriptor, Extent3d, ImageSubresourceRange, InstanceDescriptor, LoadOp,
    Operations, PollType, RequestAdapterOptions, StoreOp, TextureDescriptor, TextureDimension,
    TextureFormat, TextureUsages, TextureUses, TextureViewDescriptor,
};

use super::super::command::{ColorAttachment, DepthStencilAttachment, RenderPassDesc};
use super::super::pass_state::validate_texture_transition;
use super::super::pipeline::{
    ColorAttachmentKey, DepthStencilAttachmentKey, RenderPassKey, load_op_code, store_op_code,
    vk_load_op, vk_store_op,
};
use super::super::query::validate::validate_clear_texture;
use super::super::{VulkanError, exports, lock_unpoison, texture_usage_to_vk, vk_ffi as vk};
use super::{
    attachment_initial_layout, initial_texture_layout, is_transient_view, owned_image_usage_to_vk,
    validate_transient_texture_usage,
};

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn transient_usage_mapping_validation_and_layouts() {
    let transient = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;

    // Color & depth transient images emit TRANSIENT_ATTACHMENT and omit implicit TRANSFER_DST.
    let color_vk = owned_image_usage_to_vk(transient, TextureFormat::Rgba8Unorm);
    assert_eq!(
        color_vk,
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT
    );
    assert!(!color_vk.contains(vk::ImageUsageFlags::TRANSFER_DST));
    assert_eq!(
        texture_usage_to_vk(transient, TextureFormat::Rgba8Unorm),
        color_vk
    );

    let depth_vk = owned_image_usage_to_vk(transient, TextureFormat::Depth32Float);
    assert_eq!(
        depth_vk,
        vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT,
    );
    assert!(!depth_vk.contains(vk::ImageUsageFlags::TRANSFER_DST));

    // Non-transient owned images retain implicit TRANSFER_DST for lazy zero-init and clear_texture.
    let regular_vk =
        owned_image_usage_to_vk(TextureUsages::RENDER_ATTACHMENT, TextureFormat::Rgba8Unorm);
    assert_eq!(
        regular_vk,
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST
    );

    // Validation accepts RENDER_ATTACHMENT | TRANSIENT_ATTACHMENT and non-transient usages.
    assert!(validate_transient_texture_usage(transient).is_ok());
    assert!(validate_transient_texture_usage(TextureUsages::RENDER_ATTACHMENT).is_ok());
    assert!(
        validate_transient_texture_usage(TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING)
            .is_ok()
    );

    // Bare TRANSIENT_ATTACHMENT and any extra usage bit violate VUID-VkImageCreateInfo-usage-00963/00966.
    let invalid = [
        TextureUsages::TRANSIENT_ATTACHMENT,
        transient | TextureUsages::COPY_SRC,
        transient | TextureUsages::COPY_DST,
        transient | TextureUsages::TEXTURE_BINDING,
        transient | TextureUsages::STORAGE_BINDING,
        transient | TextureUsages::STORAGE_ATOMIC,
    ];
    for bad in invalid {
        assert!(
            matches!(
                validate_transient_texture_usage(bad),
                Err(VulkanError::InvalidArgument(_))
            ),
            "{bad:?}"
        );
    }

    // Transient textures start in UNDEFINED; non-transient textures retain existing layouts.
    assert_eq!(
        initial_texture_layout(transient),
        vk::ImageLayout::UNDEFINED
    );
    assert_eq!(
        initial_texture_layout(TextureUsages::RENDER_ATTACHMENT),
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
    );
    assert_eq!(
        initial_texture_layout(TextureUsages::TEXTURE_BINDING),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    );

    // Render-pass initial layout drops to UNDEFINED only when transient and not loading prior data.
    assert_eq!(
        attachment_initial_layout(true, false, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
        vk::ImageLayout::UNDEFINED,
    );
    assert_eq!(
        attachment_initial_layout(true, true, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    );
    assert_eq!(
        attachment_initial_layout(
            false,
            false,
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
        ),
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
    );
    assert_eq!(
        vk_load_op(load_op_code(&LoadOp::Clear(1.0_f32))),
        vk::AttachmentLoadOp::CLEAR
    );
    assert_eq!(
        vk_store_op(store_op_code(StoreOp::Discard)),
        vk::AttachmentStoreOp::DONT_CARE
    );
    assert_eq!(
        vk_store_op(store_op_code(StoreOp::Store)),
        vk::AttachmentStoreOp::STORE
    );

    // clear_texture must reject single-sampled owned transient textures (no TRANSFER_DST).
    let full = ImageSubresourceRange::default();
    assert!(matches!(
        validate_clear_texture(TextureFormat::Rgba8Unorm, 1, transient, true, 1, 1, &full),
        Err(VulkanError::InvalidArgument(_)),
    ));

    // transition_resources allows attachment states and rejects transfer/sample/storage states.
    assert_eq!(
        validate_texture_transition(TextureUses::COLOR_TARGET, transient, false, false).unwrap(),
        Some(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
    );
    assert_eq!(
        validate_texture_transition(TextureUses::DEPTH_STENCIL_WRITE, transient, true, false)
            .unwrap(),
        Some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
    );
    for bad in [
        TextureUses::COPY_SRC,
        TextureUses::COPY_DST,
        TextureUses::RESOURCE,
    ] {
        assert!(
            validate_texture_transition(bad, transient, false, false).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn live_transient_msaa_color_and_depth_resolve_pass() {
    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let transient = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;
    let extent = Extent3d {
        width: 16,
        height: 16,
        depth_or_array_layers: 1,
    };
    let in_pending = |tex: &super::VulkanTexture| {
        lock_unpoison(&device.0.shared.pending_init_textures)
            .iter()
            .any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&tex.inner)))
    };

    // Invalid transient descriptor usages are rejected before vkCreateImage.
    for bad in [
        TextureUsages::TRANSIENT_ATTACHMENT,
        transient | TextureUsages::COPY_DST,
    ] {
        let res = device.0.create_texture(&TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 4,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: bad,
            view_formats: &[],
        });
        assert!(
            matches!(res, Err(VulkanError::InvalidArgument(_))),
            "{bad:?}"
        );
    }

    // 4x MSAA transient color texture falls back cleanly on GPUs without LAZILY_ALLOCATED.
    let msaa_color = device
        .0
        .create_texture(&TextureDescriptor {
            label: Some("transient-msaa-color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 4,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: transient,
            view_formats: &[],
        })
        .expect("4x MSAA transient color texture");
    assert_eq!(
        msaa_color.committed_layout(0, 0),
        vk::ImageLayout::UNDEFINED
    );
    assert!(
        !in_pending(&msaa_color),
        "transient color must skip pending zero-init"
    );

    let msaa_view = msaa_color
        .create_view(&TextureViewDescriptor::default())
        .expect("msaa view");
    let narrow_view = msaa_color
        .create_view(&TextureViewDescriptor {
            usage: Some(TextureUsages::RENDER_ATTACHMENT),
            ..Default::default()
        })
        .expect("narrow RENDER_ATTACHMENT view");
    assert!(is_transient_view(&msaa_view));
    assert!(is_transient_view(&narrow_view));
    assert!(matches!(
        msaa_color.create_view(&TextureViewDescriptor {
            usage: Some(TextureUsages::TRANSIENT_ATTACHMENT),
            ..Default::default()
        }),
        Err(VulkanError::InvalidArgument(_)),
    ));

    let msaa_depth = match device.0.create_texture(&TextureDescriptor {
        label: Some("transient-msaa-depth"),
        size: extent,
        mip_level_count: 1,
        sample_count: 4,
        dimension: TextureDimension::D2,
        format: TextureFormat::Depth32Float,
        usage: transient,
        view_formats: &[],
    }) {
        Ok(tex) => {
            assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::UNDEFINED);
            assert!(
                !in_pending(&tex),
                "transient depth must skip pending zero-init"
            );
            Some(tex)
        }
        Err(VulkanError::Unsupported(_)) => None,
        Err(err) => panic!("unexpected transient depth error: {err:?}"),
    };
    let depth_view = msaa_depth.as_ref().map(|t| {
        t.create_view(&TextureViewDescriptor::default())
            .expect("depth view")
    });

    // 1x transient attachment cannot be cleared via clear_texture (no TRANSFER_DST).
    let transient_1x = device
        .0
        .create_texture(&TextureDescriptor {
            label: Some("transient-1x"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: transient,
            view_formats: &[],
        })
        .expect("1x transient color texture");
    let resolved = device
        .0
        .create_texture(&TextureDescriptor {
            label: Some("resolved-1x"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        })
        .expect("resolved target");
    let resolved_view = resolved
        .create_view(&TextureViewDescriptor::default())
        .expect("resolved view");

    let mut enc = device.0.create_command_encoder().expect("encoder");
    assert!(matches!(
        enc.clear_texture(&transient_1x, &ImageSubresourceRange::default()),
        Err(VulkanError::InvalidArgument(_)),
    ));
    let rp = enc
        .begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &msaa_view,
                resolve_target: Some(&resolved_view),
                ops: Operations {
                    load: LoadOp::Clear(Color::GREEN),
                    store: StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: depth_view.as_ref().map(|view| DepthStencilAttachment {
                view,
                depth_ops: Some(Operations {
                    load: LoadOp::Clear(1.0),
                    store: StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
        })
        .expect("begin transient MSAA render pass");
    drop(rp);
    let cb = enc.finish().expect("finish encoder");
    queue
        .0
        .submit(vec![cb])
        .expect("submit transient MSAA pass");
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll transient MSAA pass");

    let expected_key = RenderPassKey {
        color_attachments: vec![Some(ColorAttachmentKey {
            format: TextureFormat::Rgba8Unorm,
            samples: 4,
            load_op: 1,
            store_op: 1,
            has_resolve: true,
            initial_layout: vk::ImageLayout::UNDEFINED,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        })],
        depth_stencil: depth_view.as_ref().map(|_| DepthStencilAttachmentKey {
            format: TextureFormat::Depth32Float,
            samples: 4,
            depth_load: 1,
            depth_store: 1,
            stencil_load: 2,
            stencil_store: 1,
            initial_layout: vk::ImageLayout::UNDEFINED,
        }),
    };
    assert!(lock_unpoison(&device.0.shared.render_pass_cache).contains_key(&expected_key));
    assert_eq!(
        msaa_color.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(
        resolved.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
}
