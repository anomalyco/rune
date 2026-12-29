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
    attachment_initial_layout, depth_stencil_aspect_mask, initial_texture_layout,
    is_transient_view, owned_image_usage_to_vk, transient_post_pass_state,
    validate_transient_attachment_load, validate_transient_texture_usage,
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
        fragment_density_map: None,
    };
    assert!(lock_unpoison(&device.0.shared.render_pass_cache).contains_key(&(expected_key, 0)));
    // StoreOp::Discard resets tracked transient layouts back to UNDEFINED; the stored resolve
    // target remains in COLOR_ATTACHMENT_OPTIMAL.
    assert_eq!(
        msaa_color.committed_layout(0, 0),
        vk::ImageLayout::UNDEFINED
    );
    if let Some(ref depth) = msaa_depth {
        assert_eq!(depth.committed_layout(0, 0), vk::ImageLayout::UNDEFINED);
    }
    assert_eq!(
        resolved.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
}

#[test]
fn transient_load_validation_aspect_masks_and_post_pass_state() {
    let empty = vk::ImageAspectFlags::empty();
    let c = vk::ImageAspectFlags::COLOR;
    let d = vk::ImageAspectFlags::DEPTH;
    let s = vk::ImageAspectFlags::STENCIL;
    let ds = d | s;

    let color_state = super::super::state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let ds_state =
        super::super::state_for_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);

    // Depth/stencil aspect masks respect the format's actual aspects.
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Depth32Float, true, true),
        d
    );
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Depth32Float, false, true),
        empty
    );
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Stencil8, true, true),
        s
    );
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Depth24PlusStencil8, true, false),
        d
    );
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Depth24PlusStencil8, false, true),
        s
    );
    assert_eq!(
        depth_stencil_aspect_mask(TextureFormat::Depth24PlusStencil8, true, true),
        ds
    );

    // Store keeps optimal layout; full discard resets layout to UNDEFINED while keeping stage/access.
    assert_eq!(transient_post_pass_state(color_state, c), color_state);
    let color_disc = transient_post_pass_state(color_state, empty);
    assert_eq!(color_disc.layout, vk::ImageLayout::UNDEFINED);
    assert_eq!(color_disc.stage, color_state.stage);
    assert_eq!(color_disc.access, color_state.access);

    assert_eq!(transient_post_pass_state(ds_state, d), ds_state);
    let ds_disc = transient_post_pass_state(ds_state, empty);
    assert_eq!(ds_disc.layout, vk::ImageLayout::UNDEFINED);
    assert_eq!(ds_disc.stage, ds_state.stage);
    assert_eq!(ds_disc.access, ds_state.access);

    // Non-load passes always validate; loads require non-UNDEFINED layout and all requested aspects.
    assert!(validate_transient_attachment_load(empty, vk::ImageLayout::UNDEFINED, empty).is_ok());
    assert!(
        validate_transient_attachment_load(c, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, c).is_ok()
    );
    assert!(matches!(
        validate_transient_attachment_load(c, vk::ImageLayout::UNDEFINED, empty),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_transient_attachment_load(c, vk::ImageLayout::UNDEFINED, c),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_transient_attachment_load(c, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, empty),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_transient_attachment_load(d, vk::ImageLayout::UNDEFINED, empty),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_transient_attachment_load(
            ds,
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            d
        ),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(
        validate_transient_attachment_load(d, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, d)
            .is_ok()
    );
}

#[test]
fn live_transient_load_validation_and_cross_cb_store_load_preservation() {
    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let transient = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;
    let extent = Extent3d {
        width: 16,
        height: 16,
        depth_or_array_layers: 1,
    };

    let color = device
        .0
        .create_texture(&TextureDescriptor {
            label: Some("transient-color-state"),
            size: extent,
            mip_level_count: 1,
            sample_count: 4,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: transient,
            view_formats: &[],
        })
        .expect("transient 4x color");
    let color_view = color
        .create_view(&TextureViewDescriptor::default())
        .expect("color view");

    // 1. First-use color LoadOp::Load (even after transition_resources) must fail at submit and
    //    leave committed layout UNDEFINED without baking an UNDEFINED transition into the CB.
    let mut enc = device.0.create_command_encoder().expect("enc");
    super::super::pass_state::transition_texture_selector(
        &mut enc,
        &color,
        None,
        TextureUses::COLOR_TARGET,
    )
    .expect("transient transition_resources validates cleanly");
    assert!(enc.local_images.is_empty());
    let rp = enc
        .begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("deferred load records without UNDEFINED barrier");
    drop(rp);
    let first_load_cb = enc.finish().expect("finish");
    let first_tr = first_load_cb
        .uses
        .image_transitions
        .iter()
        .find(|t| t.texture.raw() == color.raw())
        .expect("color transition");
    assert_eq!(
        first_tr.assumed_initial.layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert!(!first_tr.first_use_barrier);
    assert_eq!(first_tr.required_aspects, vk::ImageAspectFlags::COLOR);
    assert!(matches!(
        queue.0.submit(vec![first_load_cb]),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert_eq!(color.committed_layout(0, 0), vk::ImageLayout::UNDEFINED);

    // 2. Same-encoder Clear + Discard -> LoadOp::Load is rejected immediately at begin_render_pass.
    let mut same_enc = device.0.create_command_encoder().expect("same_enc");
    let rp = same_enc
        .begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::RED),
                    store: StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("clear+discard");
    drop(rp);
    assert!(matches!(
        same_enc.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Discard
                },
            })],
            depth_stencil_attachment: None,
        }),
        Err(VulkanError::InvalidArgument(_))
    ));
    drop(same_enc);

    // 3. Two separately recorded CBs: cb1 (Clear + Store), cb2 (Load + Store) before submitting
    //    cb1. cb2 must not record an UNDEFINED transition, and submitting [cb1, cb2] keeps the
    //    stored layout COLOR_ATTACHMENT_OPTIMAL.
    let mut enc1 = device.0.create_command_encoder().expect("enc1");
    drop(
        enc1.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::GREEN),
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("cb1 pass"),
    );
    let cb1 = enc1.finish().expect("cb1");
    assert_eq!(color.committed_layout(0, 0), vk::ImageLayout::UNDEFINED);

    let mut enc2 = device.0.create_command_encoder().expect("enc2");
    drop(
        enc2.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("cb2 pass"),
    );
    let cb2 = enc2.finish().expect("cb2");
    let tr2 = cb2
        .uses
        .image_transitions
        .iter()
        .find(|t| t.texture.raw() == color.raw())
        .expect("cb2 color transition");
    assert_eq!(
        tr2.assumed_initial.layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert!(!tr2.first_use_barrier);
    assert_eq!(
        tr2.final_state.layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(tr2.final_valid_aspects, Some(vk::ImageAspectFlags::COLOR));

    queue
        .0
        .submit(vec![cb1, cb2])
        .expect("Store -> Load across separate CBs");
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll store->load");
    assert_eq!(
        color.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );

    let load_rp_key = RenderPassKey {
        color_attachments: vec![Some(ColorAttachmentKey {
            format: TextureFormat::Rgba8Unorm,
            samples: 4,
            load_op: 0,
            store_op: 0,
            has_resolve: false,
            initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        })],
        depth_stencil: None,
        fragment_density_map: None,
    };
    assert!(lock_unpoison(&device.0.shared.render_pass_cache).contains_key(&(load_rp_key, 0)));

    // 4. Cross-CB post-discard Load: cb3 discards (Load + Discard), cb4 loads -> rejected at
    //    submit even though committed layout was COLOR_ATTACHMENT_OPTIMAL at record time.
    let mut enc3 = device.0.create_command_encoder().expect("enc3");
    drop(
        enc3.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("cb3 discard"),
    );
    let cb3 = enc3.finish().expect("cb3");

    let mut enc4 = device.0.create_command_encoder().expect("enc4");
    drop(
        enc4.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Load,
                    store: StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: None,
        })
        .expect("cb4 load"),
    );
    let cb4 = enc4.finish().expect("cb4");
    assert!(matches!(
        queue.0.submit(vec![cb3, cb4]),
        Err(VulkanError::InvalidArgument(_))
    ));
    // Failed submit must not mutate committed layout.
    assert_eq!(
        color.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );

    // 5. Depth/stencil: first-use Load rejected, Clear+Discard -> Load rejected, and
    //    Clear+Store -> Load across separate CBs preserves DEPTH_STENCIL_ATTACHMENT_OPTIMAL.
    if let Ok(depth) = device.0.create_texture(&TextureDescriptor {
        label: Some("transient-depth-state"),
        size: extent,
        mip_level_count: 1,
        sample_count: 4,
        dimension: TextureDimension::D2,
        format: TextureFormat::Depth32Float,
        usage: transient,
        view_formats: &[],
    }) {
        let depth_view = depth
            .create_view(&TextureViewDescriptor::default())
            .expect("depth view");

        let mut d_enc = device.0.create_command_encoder().expect("d_enc");
        drop(
            d_enc
                .begin_render_pass(&RenderPassDesc {
                    color_attachments: &[],
                    depth_stencil_attachment: Some(DepthStencilAttachment {
                        view: &depth_view,
                        depth_ops: Some(Operations {
                            load: LoadOp::Load,
                            store: StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                })
                .expect("deferred depth load"),
        );
        let d_cb = d_enc.finish().expect("d_cb");
        assert!(matches!(
            queue.0.submit(vec![d_cb]),
            Err(VulkanError::InvalidArgument(_))
        ));

        let mut d_same = device.0.create_command_encoder().expect("d_same");
        drop(
            d_same
                .begin_render_pass(&RenderPassDesc {
                    color_attachments: &[],
                    depth_stencil_attachment: Some(DepthStencilAttachment {
                        view: &depth_view,
                        depth_ops: Some(Operations {
                            load: LoadOp::Clear(1.0),
                            store: StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                })
                .expect("depth clear+discard"),
        );
        assert!(matches!(
            d_same.begin_render_pass(&RenderPassDesc {
                color_attachments: &[],
                depth_stencil_attachment: Some(DepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Discard
                    }),
                    stencil_ops: None,
                }),
            }),
            Err(VulkanError::InvalidArgument(_))
        ));
        drop(d_same);

        let mut d1 = device.0.create_command_encoder().expect("d1");
        drop(
            d1.begin_render_pass(&RenderPassDesc {
                color_attachments: &[],
                depth_stencil_attachment: Some(DepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(Operations {
                        load: LoadOp::Clear(1.0),
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
            })
            .expect("depth store"),
        );
        let d1_cb = d1.finish().expect("d1_cb");

        let mut d2 = device.0.create_command_encoder().expect("d2");
        drop(
            d2.begin_render_pass(&RenderPassDesc {
                color_attachments: &[],
                depth_stencil_attachment: Some(DepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
            })
            .expect("depth load"),
        );
        let d2_cb = d2.finish().expect("d2_cb");
        queue
            .0
            .submit(vec![d1_cb, d2_cb])
            .expect("depth Store -> Load across CBs");
        device
            .poll(PollType::wait_indefinitely())
            .expect("poll depth");
        assert_eq!(
            depth.committed_layout(0, 0),
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
        );
    }
}

#[test]
fn live_transient_single_layer_validity_and_transition_texture_guard() {
    use crate::types::TextureViewDimension;

    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let transient = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;
    let mk_tex = |layers| {
        let desc = TextureDescriptor {
            label: None,
            size: Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: transient,
            view_formats: &[] as &[TextureFormat],
        };
        device.0.create_texture(&desc).expect("transient texture")
    };
    fn begin_color(
        enc: &mut super::super::command::VulkanCommandEncoder,
        view: &super::VulkanTextureView,
        load: LoadOp<Color>,
        store: StoreOp,
    ) -> Result<(), VulkanError> {
        let atts = [Some(ColorAttachment {
            view,
            resolve_target: None,
            ops: Operations { load, store },
        })];
        let desc = RenderPassDesc {
            color_attachments: &atts,
            depth_stencil_attachment: None,
        };
        enc.begin_render_pass(&desc).map(drop)
    }
    let clr = LoadOp::Clear(Color::TRANSPARENT);

    // 1. Storing via a 2-layer transient view only renders and validates base_array_layer (0).
    let arr = mk_tex(2);
    let mk_view = |dim, base, count| {
        arr.create_view(&TextureViewDescriptor {
            dimension: Some(dim),
            base_array_layer: base,
            array_layer_count: Some(count),
            ..Default::default()
        })
        .expect("view")
    };
    let (both, layer0, layer1) = (
        mk_view(TextureViewDimension::D2Array, 0, 2),
        mk_view(TextureViewDimension::D2, 0, 1),
        mk_view(TextureViewDimension::D2, 1, 1),
    );
    let arr_key = Arc::as_ptr(&arr.inner).addr();
    let mut enc = device.0.create_command_encoder().expect("enc");
    begin_color(&mut enc, &both, clr, StoreOp::Store).expect("store 2-layer view");
    assert!(enc.local_images.contains_key(&(arr_key, 0, 0)));
    assert!(!enc.local_images.contains_key(&(arr_key, 0, 1)));
    assert_eq!(
        enc.local_transient.get(&(arr_key, 0, 0)).copied(),
        Some((vk::ImageAspectFlags::empty(), vk::ImageAspectFlags::COLOR))
    );
    assert!(!enc.local_transient.contains_key(&(arr_key, 0, 1)));
    queue
        .0
        .submit(vec![enc.finish().expect("finish")])
        .expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert_eq!(
        arr.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(arr.committed_layout(0, 1), vk::ImageLayout::UNDEFINED);
    assert!(arr.inner.snapshot_transient_valid_aspects(0, 1).is_empty());

    // Subsequent LoadOp::Load on unrendered layer 1 must fail at submit.
    let mut enc_l1 = device.0.create_command_encoder().expect("enc_l1");
    begin_color(&mut enc_l1, &layer1, LoadOp::Load, StoreOp::Discard).expect("record l1 load");
    assert!(matches!(
        queue.0.submit(vec![enc_l1.finish().expect("finish l1")]),
        Err(VulkanError::InvalidArgument(_))
    ));

    // Same-encoder: discard layer 1, store `both` (base 0), then load layer 1 -> immediate Err.
    let mut enc_same = device.0.create_command_encoder().expect("enc_same");
    begin_color(&mut enc_same, &layer1, clr, StoreOp::Discard).expect("discard l1");
    begin_color(&mut enc_same, &both, clr, StoreOp::Store).expect("store base 0");
    assert!(matches!(
        begin_color(&mut enc_same, &layer1, LoadOp::Load, StoreOp::Discard),
        Err(VulkanError::InvalidArgument(_))
    ));
    drop(enc_same);

    // Loading layer 0 after storing via `both` succeeds.
    let mut enc_l0 = device.0.create_command_encoder().expect("enc_l0");
    begin_color(&mut enc_l0, &layer0, LoadOp::Load, StoreOp::Store).expect("load l0");
    queue
        .0
        .submit(vec![enc_l0.finish().expect("finish l0")])
        .expect("submit l0");

    // 2. Public `transition_texture` is a no-op on transient textures before Load and across Store->Load.
    let tex = mk_tex(1);
    let view = tex
        .create_view(&TextureViewDescriptor::default())
        .expect("view");
    let mut enc_pre = device.0.create_command_encoder().expect("enc_pre");
    enc_pre
        .transition_texture(&tex, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .expect("no-op");
    assert!(enc_pre.local_images.is_empty());
    begin_color(&mut enc_pre, &view, LoadOp::Load, StoreOp::Discard).expect("record load");
    assert!(matches!(
        queue.0.submit(vec![enc_pre.finish().expect("finish pre")]),
        Err(VulkanError::InvalidArgument(_))
    ));

    let mut enc_s = device.0.create_command_encoder().expect("enc_s");
    begin_color(&mut enc_s, &view, clr, StoreOp::Store).expect("store");
    let cb_store = enc_s.finish().expect("cb_store");
    let mut enc_l = device.0.create_command_encoder().expect("enc_l");
    enc_l
        .transition_texture(&tex, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .expect("no-op");
    enc_l
        .transition_texture(&tex, vk::ImageLayout::GENERAL)
        .expect("no-op");
    assert!(enc_l.local_images.is_empty());
    begin_color(&mut enc_l, &view, LoadOp::Load, StoreOp::Store).expect("load");
    let cb_load = enc_l.finish().expect("cb_load");
    let tr = cb_load
        .uses
        .image_transitions
        .iter()
        .find(|t| t.texture.raw() == tex.raw())
        .expect("load transition");
    assert!(!tr.first_use_barrier);
    assert_eq!(
        tr.assumed_initial.layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    queue
        .0
        .submit(vec![cb_store, cb_load])
        .expect("Store -> transition_texture -> Load");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert_eq!(
        tex.committed_layout(0, 0),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
}
