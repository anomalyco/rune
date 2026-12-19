use std::sync::Arc;

use rune_alloc::SmallBuf;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferDescriptor, BufferTransition, BufferUsages, BufferUses, Color, DeviceDescriptor,
    ErrorFilter, Extent3d, IndexFormat, InstanceDescriptor, LoadOp, Operations,
    RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureTransition,
    TextureUsages, TextureUses, TextureViewDescriptor,
};

use super::super::{CommandEncoderDescriptor, Instance, TextureDescriptor};
use super::{
    BindGroup, CommandEncoder, ComputePass, ComputePassDescriptor, ComputePipeline, RenderPass,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline, Texture,
};

fn sample_tex_desc() -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: Some("dx12_hub_test"),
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
fn dx12_invalid_pass_and_smallbuf_scratch_keep_hub_refcount_and_caps() {
    let hub = ErrorHub::new();
    let mut rp = RenderPass::invalid(Arc::clone(&hub));
    let mut cp = ComputePass::invalid(Arc::clone(&hub));
    assert!(rp.resolves.is_empty());
    assert!(!rp.resolves.spilled());
    assert!(cp.uav_resources.is_empty());
    assert!(!cp.uav_resources.spilled());

    let rp_pl = RenderPipeline::new(None, Arc::from([]), None);
    let cp_pl = ComputePipeline::new(None, Arc::from([]));
    let inv_bg = BindGroup {
        raw: None,
        _live: None,
    };
    let inv_buf = CommandEncoder::invalid_buffer_for_test(Arc::clone(&hub));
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
    assert_eq!(Arc::strong_count(&hub), before);

    cp.set_pipeline(&cp_pl);
    cp.set_bind_group(0, None::<&BindGroup>, &[]);
    cp.set_bind_group(0, Some(&inv_bg), &[]);
    cp.set_immediates(0, &[]);
    cp.dispatch_workgroups_indirect(&inv_buf, 0);
    assert_eq!(Arc::strong_count(&hub), before);

    let (mut enc, _slot) = CommandEncoder::new_for_test(Arc::clone(&hub), false);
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
    }

    let mut resolves: SmallBuf<u32, 2> = SmallBuf::new();
    resolves.push(1);
    resolves.push(2);
    assert!(!resolves.spilled());
    resolves.push(3);
    assert!(resolves.spilled());
    let taken_resolves = core::mem::take(&mut resolves);
    assert_eq!(
        taken_resolves.into_iter().collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert!(!resolves.spilled());

    let mut uavs: SmallBuf<u32, 4> = (0..4u32).collect();
    assert!(!uavs.spilled());
    uavs.push(4);
    assert!(uavs.spilled());
    assert!(uavs.iter().any(|r| r == &4u32));
    assert!(!uavs.iter().any(|r| r == &9u32));

    let ok8: SmallBuf<u32, 8> = (0..8u32)
        .map(Ok::<u32, &str>)
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!ok8.spilled());
    let ok9: SmallBuf<u32, 8> = (0..9u32)
        .map(Ok::<u32, &str>)
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(ok9.spilled());
    let err: Result<SmallBuf<u32, 8>, &str> = [Ok(1), Err("bad"), Ok(3)].into_iter().collect();
    assert_eq!(err, Err("bad"));
}

#[test]
fn dx12_with_raw_pass_borrows_hub_without_cloning_and_reports_errors() {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    })) else {
        return;
    };
    let Ok((device, _queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    let tex = device.create_texture(&sample_tex_desc());
    let view = tex.create_view(&TextureViewDescriptor::default());
    let good_vb = device.create_buffer(&BufferDescriptor {
        label: Some("dx12_good_vb"),
        size: 16,
        usage: BufferUsages::VERTEX,
        mapped_at_creation: false,
    });
    let non_vb = device.create_buffer(&BufferDescriptor {
        label: Some("dx12_non_vb"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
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
        assert!(rp.resolves.is_empty());
        assert!(!rp.resolves.spilled());
        assert!(Arc::ptr_eq(&rp.hub, &device.0.error_hub));
        let hub_ptr = Arc::as_ptr(&rp.hub);
        let before = Arc::strong_count(&device.0.error_hub);
        let mut ran = false;
        rp.with_raw_pass(|_p, h| {
            ran = true;
            assert!(core::ptr::eq(h, hub_ptr));
            assert_eq!(Arc::strong_count(&device.0.error_hub), before);
        });
        assert!(ran);
        let scope = device.push_error_scope(ErrorFilter::Validation);
        rp.set_bind_group(99, None::<&BindGroup>, &[]);
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        let ok_scope = device.push_error_scope(ErrorFilter::Validation);
        rp.set_vertex_buffer(0, good_vb.slice(..));
        assert!(rune_core::task::block_on(ok_scope.pop()).is_none());
        let bad_scope = device.push_error_scope(ErrorFilter::Validation);
        rp.set_vertex_buffer(0, non_vb.slice(..));
        assert!(rune_core::task::block_on(bad_scope.pop()).is_some());
    }
    {
        let mut cp = enc.begin_compute_pass(&ComputePassDescriptor::default());
        assert!(cp.uav_resources.is_empty());
        assert!(!cp.uav_resources.spilled());
        assert!(Arc::ptr_eq(&cp.hub, &device.0.error_hub));
        let hub_ptr = Arc::as_ptr(&cp.hub);
        let before = Arc::strong_count(&device.0.error_hub);
        let mut ran = false;
        cp.with_raw_pass(|_p, h| {
            ran = true;
            assert!(core::ptr::eq(h, hub_ptr));
            assert_eq!(Arc::strong_count(&device.0.error_hub), before);
        });
        assert!(ran);
        let scope = device.push_error_scope(ErrorFilter::Validation);
        cp.set_bind_group(99, None::<&BindGroup>, &[]);
        assert!(rune_core::task::block_on(scope.pop()).is_some());
    }
}
