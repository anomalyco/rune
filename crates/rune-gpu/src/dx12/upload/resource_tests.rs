use std::sync::{Arc, Mutex};

use super::super::texture::{Dx12Texture, Dx12TextureInner, init_subresource_states};
use super::Dx12Buffer;
use crate::dx12::Dx12Instance;
use crate::types::{
    BufferAsyncError, BufferDescriptor, BufferUsages, DeviceDescriptor, Extent3d, InstanceFlags,
    MapMode, RequestAdapterOptions, TextureDimension, TextureFormat, TextureUsages,
};
use crate::win_com::d3d12::{D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET};

#[test]
fn buffer_and_texture_handles_are_compact_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Dx12Buffer>();
    assert_send_sync::<Dx12Texture>();

    assert!(size_of::<Dx12Buffer>() <= 16);
    assert_eq!(size_of::<Option<Dx12Buffer>>(), size_of::<Dx12Buffer>());
    assert_eq!(size_of::<Dx12Texture>(), size_of::<Arc<Dx12TextureInner>>());
    assert_eq!(size_of::<Option<Dx12Texture>>(), size_of::<Dx12Texture>());
}

#[test]
fn single_subresource_state_storage_stays_inline_and_multi_spills() {
    let empty = init_subresource_states(D3D12_RESOURCE_STATE_COMMON, 0);
    assert!(empty.is_empty() && !empty.spilled());

    let single = init_subresource_states(D3D12_RESOURCE_STATE_RENDER_TARGET, 1);
    assert!(!single.spilled());
    assert_eq!(single.as_slice(), &[D3D12_RESOURCE_STATE_RENDER_TARGET]);

    let multi = init_subresource_states(D3D12_RESOURCE_STATE_COMMON, 4);
    assert!(multi.spilled());
    assert_eq!(multi.len(), 4);
    assert!(multi.iter().all(|&s| s == D3D12_RESOURCE_STATE_COMMON));
}

#[test]
fn clones_share_single_arc_identity_and_single_subresource_stays_inline() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_single_arc_resources"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 256,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create buffer");
    assert_eq!(Arc::strong_count(&buf.inner), 1);
    let mut buf_clone = buf.clone();
    assert!(Arc::ptr_eq(&buf.inner, &buf_clone.inner));
    assert_eq!(buf.identity(), buf_clone.identity());
    assert_eq!(buf.gpu_va, buf_clone.gpu_va);
    assert_eq!(buf.resource, buf_clone.resource);
    assert_eq!(Arc::strong_count(&buf.inner), 2);
    buf_clone.aligned_size = 128;
    assert_eq!((buf.aligned_size, buf_clone.aligned_size), (256, 128));
    drop(buf_clone);
    assert_eq!(Arc::strong_count(&buf.inner), 1);

    let mk_tex = |mip_level_count| {
        device
            .create_texture(&crate::types::TextureDescriptor {
                label: None,
                size: Extent3d {
                    width: 16,
                    height: 16,
                    depth_or_array_layers: 1,
                },
                mip_level_count,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::R8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[] as &[TextureFormat],
            })
            .expect("create texture")
    };
    let tex = mk_tex(1);
    assert_eq!(Arc::strong_count(&tex.inner), 1);
    {
        let states = tex.subresource_states.lock().unwrap();
        assert!(!states.spilled());
        assert_eq!(states.len(), 1);
    }
    let tex_clone = tex.clone();
    assert!(Arc::ptr_eq(&tex.inner, &tex_clone.inner));
    assert_eq!(tex.identity(), tex_clone.identity());
    assert_eq!(tex.resource, tex_clone.resource);
    assert_eq!(Arc::strong_count(&tex.inner), 2);
    drop(tex_clone);
    assert_eq!(Arc::strong_count(&tex.inner), 1);

    let mip_tex = mk_tex(2);
    {
        let states = mip_tex.subresource_states.lock().unwrap();
        assert!(states.spilled());
        assert_eq!(states.len(), 2);
    }

    assert!(buf.sync.upgrade().is_some());
    drop((tex, mip_tex, queue, device));
    assert!(buf.sync.upgrade().is_none());
    drop((buf, instance));
}

#[test]
fn pending_or_cancelled_map_does_not_retain_buffer_inner() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_map_slot_retention"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let default_buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create default buffer");
    assert!(!default_buf.map_state.is_shared());

    let mk_rb = || {
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
            .expect("create readback buffer")
    };

    // Cancelled via unmap(): inner (and its ID3D12Resource) drops immediately on drop(rb).
    let rb_unmap = mk_rb();
    assert!(rb_unmap.map_state.is_shared());
    let weak_unmap = Arc::downgrade(&rb_unmap.inner);
    let res_unmap = Arc::new(Mutex::new(None));
    let res_unmap_cb = Arc::clone(&res_unmap);
    rb_unmap.map_buffer_on_submit(MapMode::Read, 0..64, move |res| {
        *res_unmap_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(Arc::strong_count(&rb_unmap.inner), 1);
    rb_unmap.unmap().expect("cancel pending map via unmap");
    assert_eq!(*res_unmap.lock().unwrap(), Some(Err(BufferAsyncError)));
    drop(rb_unmap);
    assert!(weak_unmap.upgrade().is_none());

    // Cancelled via destroy(): inner drops immediately on drop(rb).
    let rb_destroy = mk_rb();
    let weak_destroy = Arc::downgrade(&rb_destroy.inner);
    let res_destroy = Arc::new(Mutex::new(None));
    let res_destroy_cb = Arc::clone(&res_destroy);
    rb_destroy.map_buffer_on_submit(MapMode::Read, 0..64, move |res| {
        *res_destroy_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(Arc::strong_count(&rb_destroy.inner), 1);
    rb_destroy.destroy();
    assert_eq!(*res_destroy.lock().unwrap(), Some(Err(BufferAsyncError)));
    drop(rb_destroy);
    assert!(weak_destroy.upgrade().is_none());

    // Dropped while pending without cancelling: inner drops immediately, and the decoupled map
    // slot still delivers the teardown error callback without invoking user code inside Drop.
    let rb_drop = mk_rb();
    let weak_drop = Arc::downgrade(&rb_drop.inner);
    let res_drop = Arc::new(Mutex::new(None));
    let res_drop_cb = Arc::clone(&res_drop);
    rb_drop.map_buffer_on_submit(MapMode::Read, 0..64, move |res| {
        *res_drop_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(Arc::strong_count(&rb_drop.inner), 1);
    drop(rb_drop);
    assert!(weak_drop.upgrade().is_none());
    assert!(res_drop.lock().unwrap().is_none());

    drop((default_buf, queue, device));
    assert_eq!(*res_drop.lock().unwrap(), Some(Err(BufferAsyncError)));
    drop(instance);
}
