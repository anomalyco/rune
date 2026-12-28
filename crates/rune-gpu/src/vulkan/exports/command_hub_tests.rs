use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;
use rune_core::FxHashMap;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferDescriptor, BufferTransition, BufferUsages, BufferUses, Color, DeviceDescriptor, Error,
    ErrorFilter, Extent3d,
    IndexFormat, InstanceDescriptor, LoadOp, Operations, RequestAdapterOptions, StoreOp,
    TextureDimension, TextureFormat, TextureTransition, TextureUsages, TextureUses,
    TextureViewDescriptor,
};

use super::super::surface::peek_matching_active_surfaces;
use super::super::{CommandEncoderDescriptor, Instance, TextureDescriptor};
use super::{
    BindGroup, Buffer, CommandEncoder, ComputePass, ComputePassDescriptor, ComputePipeline,
    ExportsScratchPool, RenderPass, RenderPassColorAttachment, RenderPassDescriptor,
    RenderPipeline, Texture, vk,
};

fn sample_tex_desc() -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: Some("vk_hub_test"),
        size: Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    }
}

#[test]
fn vulkan_invalid_pass_and_transition_scratch_keep_hub_refcount_and_inline_cap() {
    let hub = ErrorHub::new();
    let mut rp = RenderPass::invalid(Arc::clone(&hub));
    let mut cp = ComputePass::invalid(Arc::clone(&hub));
    let rp_pl = RenderPipeline::new(None, Arc::from([]));
    let cp_pl = ComputePipeline {
        raw: None,
        layouts: Arc::from([]),
    };
    let inv_bg = BindGroup { raw: None };
    let inv_buf = Buffer::invalid(Arc::clone(&hub), 64, BufferUsages::COPY_SRC);
    let inv_tex = Texture::invalid(Arc::clone(&hub), &sample_tex_desc());

    let before = Arc::strong_count(&hub);
    rp.set_pipeline(&rp_pl);
    rp.set_bind_group(0, None::<&BindGroup>, &[]);
    rp.set_bind_group(0, Some(&inv_bg), &[]);
    rp.set_vertex_buffer(0, inv_buf.slice(..));
    rp.set_index_buffer(inv_buf.slice(..), IndexFormat::Uint16);
    rp.set_immediates(0, &[]);
    rp.draw_indirect(&inv_buf, 0);
    rp.draw_indexed_indirect(&inv_buf, 0);
    rp.begin_occlusion_query(0);
    rp.end_occlusion_query();
    assert_eq!(Arc::strong_count(&hub), before);

    cp.set_pipeline(&cp_pl);
    cp.set_bind_group(0, None::<&BindGroup>, &[]);
    cp.set_bind_group(0, Some(&inv_bg), &[]);
    cp.set_immediates(0, &[]);
    cp.dispatch_workgroups_indirect(&inv_buf, 0);
    assert_eq!(Arc::strong_count(&hub), before);

    let pool = Arc::new(ExportsScratchPool::default());
    let mut enc = CommandEncoder::new(1, None, pool, Arc::clone(&hub));
    for n in [0usize, 1, 8, 9, 12] {
        let mut buf_seen = 0usize;
        let mut tex_seen = 0usize;
        enc.transition_resources(
            (0..n).map(|_| {
                buf_seen += 1;
                BufferTransition {
                    buffer: &inv_buf,
                    state: BufferUses::empty(),
                }
            }),
            (0..n).map(|_| {
                tex_seen += 1;
                TextureTransition {
                    texture: &inv_tex,
                    selector: None,
                    state: TextureUses::empty(),
                }
            }),
        );
        assert_eq!((buf_seen, tex_seen), (n, n));

        let scratch: SmallBuf<usize, 8> = (0..n).collect();
        assert_eq!(scratch.spilled(), n > 8);
    }

    let active: Mutex<FxHashMap<vk::Image, _>> = Mutex::new(FxHashMap::default());
    let empty = peek_matching_active_surfaces(&active, &[]);
    assert!(empty.is_empty());
    assert!(!empty.spilled());
}

#[test]
fn vulkan_with_raw_pass_borrows_hub_and_peek_surfaces_sorts_inline_and_spilled() {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    let tex = device.create_texture(&sample_tex_desc());
    let view = tex.create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::RED),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        assert!(Arc::ptr_eq(&rp.hub, &device.0.shared.error_hub));
        let hub_ptr = Arc::as_ptr(&rp.hub);
        let before = Arc::strong_count(&device.0.shared.error_hub);
        let mut ran = false;
        rp.with_raw_pass(|_p, h| {
            ran = true;
            assert!(core::ptr::eq(h, hub_ptr));
            assert_eq!(Arc::strong_count(&device.0.shared.error_hub), before);
        });
        assert!(ran);
        let scope = device.push_error_scope(ErrorFilter::Validation);
        rp.set_bind_group(99, None::<&BindGroup>, &[]);
        assert!(rune_core::task::block_on(scope.pop()).is_some());
    }
    {
        let mut cp = enc.begin_compute_pass(&ComputePassDescriptor::default());
        assert!(Arc::ptr_eq(&cp.hub, &device.0.shared.error_hub));
        let hub_ptr = Arc::as_ptr(&cp.hub);
        let before = Arc::strong_count(&device.0.shared.error_hub);
        let mut ran = false;
        cp.with_raw_pass(|_p, h| {
            ran = true;
            assert!(core::ptr::eq(h, hub_ptr));
            assert_eq!(Arc::strong_count(&device.0.shared.error_hub), before);
        });
        assert!(ran);
        let scope = device.push_error_scope(ErrorFilter::Validation);
        cp.set_bind_group(99, None::<&BindGroup>, &[]);
        assert!(rune_core::task::block_on(scope.pop()).is_some());
    }
    drop(enc);

    let mut slots: Vec<_> = (0..4).map(|_| Arc::new(Mutex::new(None))).collect();
    slots.sort_by_key(|s| core::cmp::Reverse(Arc::as_ptr(s).addr()));
    let imgs = [
        vk::Image::from_raw(0x11),
        vk::Image::from_raw(0x22),
        vk::Image::from_raw(0x33),
        vk::Image::from_raw(0x44),
    ];
    let active: Mutex<FxHashMap<vk::Image, _>> =
        Mutex::new(imgs.iter().copied().zip(slots.iter().cloned()).collect());
    let make_cb = |touched: &[vk::Image]| {
        let mut raw = super::super::super::command::VulkanCommandEncoder::new(&device.0.shared)
            .expect("raw encoder");
        raw.uses.touched_images.extend_from_slice(touched);
        raw.finish().expect("finish cb")
    };

    let one = peek_matching_active_surfaces(&active, &[make_cb(&[imgs[0]])]);
    assert_eq!(one.len(), 1);
    assert!(!one.spilled());
    assert!(Arc::ptr_eq(&one[0], &slots[0]));

    let two = peek_matching_active_surfaces(&active, &[make_cb(&[imgs[0], imgs[1], imgs[0]])]);
    assert_eq!(two.len(), 2);
    assert!(!two.spilled());
    assert!(Arc::ptr_eq(&two[0], &slots[1]));
    assert!(Arc::ptr_eq(&two[1], &slots[0]));

    let four = peek_matching_active_surfaces(
        &active,
        &[make_cb(&[imgs[0], imgs[1], imgs[2], imgs[3], imgs[1]])],
    );
    assert_eq!(four.len(), 4);
    assert!(four.spilled());
    for i in 0..4 {
        assert!(Arc::ptr_eq(&four[i], &slots[3 - i]));
    }
}

#[test]
fn vulkan_transition_resources_reports_destroyed_buffer() {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    let evicted = device.create_buffer(&BufferDescriptor {
        label: Some("vk_transition_evicted"),
        size: 64,
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let src = device.create_buffer(&BufferDescriptor {
        label: Some("vk_transition_src"),
        size: 64,
        usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let live = device.create_buffer(&BufferDescriptor {
        label: Some("vk_transition_live"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC | BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    let inv = Buffer::invalid(
        Arc::clone(&device.0.shared.error_hub),
        64,
        BufferUsages::VERTEX | BufferUsages::COPY_DST,
    );

    // Live and inert (failed-creation) buffers do not emit a validation error.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.transition_resources(
        [
            BufferTransition { buffer: &evicted, state: BufferUses::empty() },
            BufferTransition { buffer: &inv, state: BufferUses::empty() },
        ]
        .into_iter(),
        core::iter::empty(),
    );
    let _ = queue.submit([enc.finish()]);
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    // Destroyed buffer reports a Validation error into the active scope across submit.
    evicted.destroy();
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.transition_resources(
        core::iter::once(BufferTransition { buffer: &evicted, state: BufferUses::empty() }),
        core::iter::empty(),
    );
    let _ = queue.submit([enc.finish()]);
    match rune_core::task::block_on(scope.pop()) {
        Some(Error::Validation { description, .. }) => {
            assert!(description.contains("destroyed"), "unexpected message: {description}");
        }
        other => panic!("expected Validation error for destroyed buffer, got {other:?}"),
    }

    // Mixed destroyed + live transitions consume every item, report Validation, and still flush
    // pending transfer barriers only when a live buffer is present.
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&src, 0, &live, 0, Some(64));
    let scope = device.push_error_scope(ErrorFilter::Validation);
    enc.transition_resources(
        core::iter::once(BufferTransition { buffer: &evicted, state: BufferUses::empty() }),
        core::iter::empty(),
    );
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(Error::Validation { .. })));
    assert_eq!(enc.slot().enc.lock().unwrap().as_ref().unwrap().transfer_write_barriers, 0);

    let mut seen = 0usize;
    let scope = device.push_error_scope(ErrorFilter::Validation);
    enc.transition_resources(
        [&evicted, &live].into_iter().map(|buffer| {
            seen += 1;
            BufferTransition { buffer, state: BufferUses::UNIFORM }
        }),
        core::iter::empty(),
    );
    assert_eq!(seen, 2);
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(Error::Validation { .. })));
    assert_eq!(enc.slot().enc.lock().unwrap().as_ref().unwrap().transfer_write_barriers, 1);
}
