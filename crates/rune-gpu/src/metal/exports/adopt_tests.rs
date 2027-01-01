//! Tests for raw-pointer Metal queue adoption, raw handle accessors, and external texture import.

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::types::{
    Backends, Color, DeviceDescriptor, Extent3d, InstanceDescriptor, LoadOp, Operations, PollType,
    RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureTransition,
    TextureUsages, TextureUses, TextureViewDescriptor,
};

use super::{
    CommandEncoderDescriptor, Instance, RenderPassColorAttachment, RenderPassDescriptor,
    TextureDescriptor,
};

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn sample_tex_desc<'a>() -> TextureDescriptor<'a> {
    TextureDescriptor {
        label: Some("external-metal-tex"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    }
}

#[test]
fn adopt_raw_metal_queue_rejects_disabled_backend_and_null() {
    let mut disabled = InstanceDescriptor::new_without_display_handle();
    disabled.backends = Backends::empty();
    let inst_disabled = Instance::new(disabled);
    // SAFETY: null pointer is explicitly permitted and rejected before dereferencing.
    let err = unsafe {
        inst_disabled.adopt_raw_metal_queue(ptr::null_mut(), &DeviceDescriptor::default())
    };
    assert!(err.is_err());

    let inst = Instance::default();
    // SAFETY: null pointer is explicitly permitted and rejected before dereferencing.
    let err = unsafe { inst.adopt_raw_metal_queue(ptr::null_mut(), &DeviceDescriptor::default()) };
    assert!(err.is_err());
}

#[test]
fn adopt_raw_metal_queue_shares_handles_and_imports_texture() {
    let inst = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = inst.request_adapter(&RequestAdapterOptions::default()).into_inner() else {
        return;
    };
    let (owner_dev, owner_queue) = adapter
        .request_device(&DeviceDescriptor::default())
        .into_inner()
        .expect("open owner Metal device");

    let raw_dev = owner_dev.try_raw_metal_device_ptr().expect("raw MTLDevice");
    let raw_q = owner_queue.try_raw_metal_queue_ptr().expect("raw MTLCommandQueue");
    assert!(!raw_dev.is_null());
    assert!(!raw_q.is_null());

    // SAFETY: `raw_q` is a live `id<MTLCommandQueue>` owned by `owner_queue`.
    let (_adopted_adapter, adopted_dev, adopted_queue) = unsafe {
        inst.adopt_raw_metal_queue(raw_q, &DeviceDescriptor::default())
    }
    .expect("adopt external Metal queue");

    assert_eq!(adopted_dev.try_raw_metal_device_ptr(), Some(raw_dev));
    assert_eq!(adopted_queue.try_raw_metal_queue_ptr(), Some(raw_q));
    assert_ne!(adopted_dev.key(), owner_dev.key());

    let desc = sample_tex_desc();
    // SAFETY: null pointer is explicitly rejected without dereferencing.
    assert!(unsafe { adopted_dev.texture_from_raw_metal(ptr::null_mut(), &desc, None) }.is_err());

    let owner_tex = owner_dev.create_texture(&desc);
    let raw_tex = owner_tex.try_raw_metal_texture_ptr().expect("raw MTLTexture");
    let dropped = Arc::new(AtomicBool::new(false));
    let keep: Arc<dyn core::any::Any + Send + Sync> = Arc::new(DropFlag(Arc::clone(&dropped)));

    // SAFETY: `raw_tex` is a live `id<MTLTexture>` on the same `MTLDevice` matching `desc`.
    let imported = unsafe { adopted_dev.texture_from_raw_metal(raw_tex, &desc, Some(keep)) }
        .expect("import external Metal texture");
    assert_eq!(imported.try_raw_metal_texture_ptr(), Some(raw_tex));
    assert!(!dropped.load(Ordering::SeqCst));

    let view = imported.create_view(&TextureViewDescriptor::default());
    let mut enc = adopted_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let _pass = enc.begin_render_pass(&RenderPassDescriptor {
            label: Some("adopt-clear"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::GREEN),
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    enc.transition_resources(
        core::iter::empty(),
        core::iter::once(TextureTransition {
            texture: &imported,
            selector: None,
            state: TextureUses::RESOURCE,
        }),
    );
    let sub = adopted_queue.submit(core::iter::once(enc.finish()));
    drop(view);
    drop(imported);
    adopted_dev
        .poll(PollType::Wait { submission_index: Some(sub), timeout: None })
        .expect("wait for adopted submission");
    assert!(dropped.load(Ordering::SeqCst));

    // Dropping the adopted device/queue must leave the owner's device, queue, and texture usable.
    drop(adopted_queue);
    drop(adopted_dev);
    let enc = owner_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    let owner_sub = owner_queue.submit(core::iter::once(enc.finish()));
    owner_dev
        .poll(PollType::Wait { submission_index: Some(owner_sub), timeout: None })
        .expect("owner queue remains live after adopted handles drop");
    assert_eq!(owner_tex.try_raw_metal_texture_ptr(), Some(raw_tex));
}
