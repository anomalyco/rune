use crate::metal::exports;
use crate::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    Extent3d, InstanceDescriptor, LoadOp, MapMode, Operations, PollType, RequestAdapterOptions,
    StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDimension, TextureFormat,
    TextureUsages, TextureViewDescriptor,
};

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    assert_eq!(adapter.get_info().backend, crate::types::Backend::Metal);
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn make_2d(
    device: &exports::Device,
    label: &str,
    sample_count: u32,
    format: TextureFormat,
    usage: TextureUsages,
) -> exports::Texture {
    device.create_texture(&exports::TextureDescriptor {
        label: Some(label),
        size: Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

#[test]
fn resolve_target_only_written_by_msaa_resolve_preserves_resolved_pixels() {
    let Some((device, queue)) = open_metal() else { return };

    for store in [StoreOp::Store, StoreOp::Discard] {
        for split_encoders in [false, true] {
            let val_scope = device.push_error_scope(ErrorFilter::Validation);
            let int_scope = device.push_error_scope(ErrorFilter::Internal);

            let target = make_2d(
                &device,
                "resolve_target",
                1,
                TextureFormat::Rgba8UnormSrgb,
                TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            );
            let target_view = target.create_view(&TextureViewDescriptor::default());
            let samples = make_2d(
                &device,
                "msaa_samples",
                4,
                TextureFormat::Rgba8UnormSrgb,
                TextureUsages::RENDER_ATTACHMENT,
            );
            let samples_view = samples.create_view(&TextureViewDescriptor::default());
            let readback = device.create_buffer(&BufferDescriptor {
                label: Some("resolve_readback"),
                size: 256 * 64,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });

            let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
            drop(enc1.begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("msaa_resolve_pass"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &samples_view,
                    depth_slice: None,
                    resolve_target: Some(&target_view),
                    ops: Operations { load: LoadOp::Clear(Color::BLUE), store },
                })],
                ..Default::default()
            }));

            let copy_layout = TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(64),
            };
            let copy_extent = Extent3d { width: 64, height: 64, depth_or_array_layers: 1 };
            let copy_dst = TexelCopyBufferInfo { buffer: &readback, layout: copy_layout };

            if split_encoders {
                let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
                enc2.copy_texture_to_buffer(target.as_image_copy(), copy_dst, copy_extent);
                enc2.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
                queue.submit([enc1.finish(), enc2.finish()]);
            } else {
                enc1.copy_texture_to_buffer(target.as_image_copy(), copy_dst, copy_extent);
                enc1.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
                queue.submit([enc1.finish()]);
            }

            device.poll(PollType::wait_indefinitely()).expect("poll resolve readback");
            let first_pixel = {
                let bytes = readback.slice(..).get_mapped_range().expect("mapped readback");
                [bytes[0], bytes[1], bytes[2], bytes[3]]
            };
            readback.unmap();

            assert_eq!(
                first_pixel,
                [0, 0, 255, 255],
                "resolve_target must not be zero-filled (store={store:?}, split={split_encoders})",
            );
            assert!(
                target.raw.raw.lazy_init.as_ref().is_none_or(|l| !l.has_uninit()),
                "resolve_target subresource must be marked initialized after resolve",
            );
            assert!(rune_core::task::block_on(int_scope.pop()).is_none(), "unexpected internal error");
            assert!(rune_core::task::block_on(val_scope.pop()).is_none(), "unexpected validation error");
        }
    }
}

#[test]
fn resolve_target_cancels_pending_discard_on_shared_texture() {
    let Some((device, queue)) = open_metal() else { return };

    let target = make_2d(
        &device,
        "shared_r8_resolve_target",
        1,
        TextureFormat::R8Unorm,
        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
    );
    let target_view = target.create_view(&TextureViewDescriptor::default());
    let samples = make_2d(
        &device,
        "r8_msaa_samples",
        4,
        TextureFormat::R8Unorm,
        TextureUsages::RENDER_ATTACHMENT,
    );
    let samples_view = samples.create_view(&TextureViewDescriptor::default());

    // Dropping an unsubmitted resolve encoder on a Shared target must leave it uninitialized.
    if target.raw.raw.is_shared() {
        let mut unsubmitted = device.create_command_encoder(&CommandEncoderDescriptor::default());
        drop(unsubmitted.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("unsubmitted_resolve"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &samples_view,
                depth_slice: None,
                resolve_target: Some(&target_view),
                ops: Operations { load: LoadOp::Clear(Color::WHITE), store: StoreOp::Discard },
            })],
            ..Default::default()
        }));
        drop(unsubmitted);
        assert!(
            target.raw.raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit()),
            "unsubmitted resolve pass must not publish Shared lazy_init",
        );
    }

    // Same-encoder Discard followed by MSAA resolve into `target` must cancel the pending discard
    // and leave `target` initialized with zero CPU-zeroing passes.
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("discard_target"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &target_view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations { load: LoadOp::Clear(Color::WHITE), store: StoreOp::Discard },
        })],
        ..Default::default()
    }));
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("resolve_after_discard"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view: &samples_view,
            depth_slice: None,
            resolve_target: Some(&target_view),
            ops: Operations { load: LoadOp::Clear(Color::WHITE), store: StoreOp::Discard },
        })],
        ..Default::default()
    }));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll shared resolve");

    assert!(
        target.raw.raw.lazy_init.as_ref().is_none_or(|l| !l.has_uninit()),
        "resolve_target must cancel pending discard and commit initialized state",
    );
    assert_eq!(target.raw.raw.zero_count(), 0, "resolve_target must not trigger CPU zeroing");
}
