use std::sync::Arc;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages, Color,
    CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor, LoadOp,
    Operations, PollType, RequestAdapterOptions, ShaderStages, StoreOp, TextureDimension,
    TextureFormat, TextureSampleType, TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

use super as exports;

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn bind_group_identity_smallbuf_spill_and_mapped_submit_reject() {
    let Some((device, queue)) = open_metal() else { return };

    let bufs: Vec<_> = (0..5)
        .map(|i| {
            device.create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: i == 4,
            })
        })
        .collect();
    let make_tex = |usage| {
        device.create_texture(&exports::TextureDescriptor {
            label: None,
            size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        })
    };
    let tex_view = make_tex(TextureUsages::TEXTURE_BINDING)
        .create_view(&TextureViewDescriptor::default());
    let rt_view = make_tex(TextureUsages::RENDER_ATTACHMENT)
        .create_view(&TextureViewDescriptor::default());

    let layout_entries: Vec<_> = (0..5)
        .map(|binding| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        })
        .chain((5..10).map(|binding| BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }))
        .collect();
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &layout_entries,
    });
    let entries: Vec<_> = bufs
        .iter()
        .enumerate()
        .map(|(i, b)| exports::BindGroupEntry {
            binding: i as u32,
            resource: b.as_entire_binding(),
        })
        .chain((5..10).map(|binding| exports::BindGroupEntry {
            binding,
            resource: exports::BindingResource::TextureView(&tex_view),
        }))
        .collect();

    let make_bg = |count| {
        device.create_bind_group(&exports::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &entries[..count],
        })
    };
    let bg = make_bg(10);
    let bg2 = make_bg(10);
    let bg_clone = bg.clone();
    let group = bg.raw.as_ref().expect("valid bind group");

    assert_eq!(bg, bg_clone);
    assert_ne!(bg, bg2);
    assert!(Arc::ptr_eq(group, bg_clone.raw.as_ref().expect("cloned bind group")));
    assert_eq!(
        core::mem::size_of::<exports::BindGroup>(),
        core::mem::size_of::<Option<Arc<()>>>(),
    );
    assert!(!group.invalid);
    assert!(group.bound_buffers.spilled() && group.bound_buffers.len() == 5);
    assert!(group.sizes.spilled() && group.sizes.len() == 5);
    assert!(group.stages[2].buffers.spilled() && group.stages[2].buffers.len() == 5);
    assert!(group.stages[2].textures.spilled() && group.stages[2].textures.len() == 5);

    // Invalid bind group drops cloned map trackers and resets spilled storage back inline.
    let bad_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad = make_bg(9);
    assert!(rune_core::task::block_on(bad_scope.pop()).is_some());
    assert!(bad.raw.as_ref().is_some_and(|r| {
        r.invalid && r.bound_buffers.is_empty() && !r.bound_buffers.spilled()
    }));

    // Mapped buffer at index 4 (past inline capacity) rejects both compute and render submits.
    let mut enc_compute = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_compute = device.push_error_scope(ErrorFilter::Validation);
    enc_compute
        .begin_compute_pass(&exports::ComputePassDescriptor::default())
        .set_bind_group(0, &bg, &[]);
    assert_eq!(queue.submit([enc_compute.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_compute.pop()).is_some());

    let mut enc_render = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_render = device.push_error_scope(ErrorFilter::Validation);
    enc_render
        .begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        })
        .set_bind_group(0, &bg, &[]);
    assert_eq!(queue.submit([enc_render.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_render.pop()).is_some());

    // Unmapping the buffer clears the shared `MetalMapState` flag so a later submit succeeds.
    bufs[4].unmap();
    let mut enc_ok = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let scope_ok = device.push_error_scope(ErrorFilter::Validation);
    enc_ok
        .begin_compute_pass(&exports::ComputePassDescriptor::default())
        .set_bind_group(0, &bg, &[]);
    assert_ne!(queue.submit([enc_ok.finish()]).index, 0);
    device.poll(PollType::wait_indefinitely()).expect("poll ok");
    assert!(rune_core::task::block_on(scope_ok.pop()).is_none());
}

#[test]
fn bind_group_submit_drop_without_poll_releases_shared() {
    let Some((device, queue)) = open_metal() else { return };
    let weak_shared = Arc::downgrade(&device.0.shared);

    let buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let weak_tracker = Arc::downgrade(&buf.map_tracker);
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: buf.as_entire_binding(),
        }],
    });
    let weak_group = Arc::downgrade(bg.raw.as_ref().expect("valid bind group"));

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_bind_group(0, &bg, &[]);
    }
    let mut cb = enc.finish();
    assert!(cb.used_buffers.iter().any(|m| Arc::ptr_eq(m, &buf.map_tracker)));

    // Commit without draining so `Pending::keep` is guaranteed to retain `Arc<GroupRaw>` in
    // `Shared::state` when the last external handles drop (no explicit `Device::poll`).
    queue.0.submit_direct_no_drain(cb.raw.take().expect("command buffer"));
    drop((cb, bg, bgl, buf));
    assert!(
        weak_group.upgrade().is_some(),
        "submitted Pending::keep should retain GroupRaw until Shared drains on drop",
    );

    drop((queue, device));
    assert!(
        weak_shared.upgrade().is_none(),
        "Shared leaked after dropping submitted buffer-backed BindGroup without polling",
    );
    assert!(weak_group.upgrade().is_none(), "GroupRaw leaked after Shared dropped");
    assert!(weak_tracker.upgrade().is_none(), "MetalMapState leaked after Shared dropped");
}
