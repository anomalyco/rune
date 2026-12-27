use std::sync::{Arc, Mutex};

use super::super::ring::UPLOAD_SLAB_SIZE;
use super::super::texture::{Dx12Texture, Dx12TextureInner, init_subresource_states};
use super::{BufferHeapPlan, Dx12Buffer, select_buffer_heap_plan};
use crate::dx12::{BufferMapState, Dx12Device, Dx12Instance, Dx12Queue};
use crate::types::{
    BufferAsyncError, BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor,
    Extent3d, InstanceFlags, MapMode, Origin3d, PollType, RequestAdapterOptions,
    TexelCopyBufferLayout, TextureDimension, TextureFormat, TextureUsages,
};
use crate::win_com::d3d12::{
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
};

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

#[test]
fn staging_upload_heap_plan_classifies_usage_and_size_bounds() {
    let half_slab = UPLOAD_SLAB_SIZE / 2;
    assert_eq!(select_buffer_heap_plan(BufferUsages::COPY_SRC, true, 4), BufferHeapPlan::UploadRing);
    assert_eq!(
        select_buffer_heap_plan(BufferUsages::COPY_SRC, true, half_slab),
        BufferHeapPlan::UploadRing,
    );
    assert_eq!(
        select_buffer_heap_plan(BufferUsages::COPY_SRC, true, half_slab + 4),
        BufferHeapPlan::UploadCommitted,
    );
    assert_eq!(select_buffer_heap_plan(BufferUsages::COPY_SRC, false, 4), BufferHeapPlan::Default);
    assert_eq!(
        select_buffer_heap_plan(BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC, true, 4),
        BufferHeapPlan::UploadCommitted,
    );
    assert_eq!(
        select_buffer_heap_plan(BufferUsages::MAP_READ | BufferUsages::COPY_DST, false, 4),
        BufferHeapPlan::Readback,
    );
    for extra in [
        BufferUsages::COPY_DST,
        BufferUsages::STORAGE,
        BufferUsages::VERTEX,
        BufferUsages::INDEX,
        BufferUsages::UNIFORM,
        BufferUsages::INDIRECT,
        BufferUsages::QUERY_RESOLVE,
    ] {
        assert_eq!(
            select_buffer_heap_plan(BufferUsages::COPY_SRC | extra, true, 4),
            BufferHeapPlan::Default,
        );
    }
}

fn open_warp(label: &str) -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor { label: Some(label), ..Default::default() })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

fn read_back(rb: &Dx12Buffer, len: u64) -> Vec<u8> {
    let done = Arc::new(Mutex::new(None));
    let done_cb = Arc::clone(&done);
    rb.map_async(MapMode::Read, 0..len, move |res| {
        *done_cb.lock().unwrap() = Some(res);
    });
    assert_eq!(*done.lock().unwrap(), Some(Ok(())));
    let out = rb.get_mapped_range(0..len).expect("read map").to_vec();
    rb.unmap().expect("unmap readback");
    out
}

#[test]
fn copy_src_mapped_at_creation_uses_upload_heap_and_rejects_remap() {
    let (instance, device, queue) = open_warp("dx12_copy_src_staging_upload");

    let align = u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    let mk_staging = |size| {
        device
            .create_buffer(&BufferDescriptor {
                label: Some("staging"),
                size,
                usage: BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            })
            .expect("create staging buffer")
    };

    let small = mk_staging(64);
    assert_eq!(small.heap_type, D3D12_HEAP_TYPE_UPLOAD);
    assert_eq!(small.committed_state(), D3D12_RESOURCE_STATE_GENERIC_READ);
    assert!(small.mapped_ptr.is_some());
    assert!(small.creation_staging.lock().unwrap().is_none());
    assert!(small.upload_slice.is_some());
    assert_eq!(small.base_offset % align, 0);
    assert!(!small.map_state.is_shared());
    assert!(small.get_mapped_range(0..64).expect("read small").iter().all(|&b| b == 0));
    small.get_mapped_range_mut(0..64).expect("write small").fill(0x11);
    small.unmap().expect("unmap small");

    let small2 = mk_staging(256);
    assert!(small2.upload_slice.is_some());
    assert!(small2.base_offset >= align);
    assert_eq!(small2.base_offset % align, 0);
    assert_ne!(small2.gpu_va, small.gpu_va);
    {
        let mut view = small2.get_mapped_range_mut(0..256).expect("write small2");
        view.fill(0x22);
        view[..4].copy_from_slice(&[0xA1, 0xB2, 0xC3, 0xD4]);
    }
    small2.unmap().expect("unmap small2");
    assert!(!device.sync.upload_ring.has_staged());

    let mk_rb = || {
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 256,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
            .expect("create readback buffer")
    };
    let (rb_buf, rb_tex) = (mk_rb(), mk_rb());
    let tex = device
        .create_texture(&crate::types::TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture");
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) };
    let ext = Extent3d { width: 4, height: 1, depth_or_array_layers: 1 };
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: None })
        .expect("create encoder");
    let self_err = enc.copy_buffer_to_buffer(&small, 0, &small, 0, 64).unwrap_err();
    assert!(self_err.to_string().contains("distinct buffers"));
    let upload_err = enc.copy_buffer_to_buffer(&small, 0, &small2, 0, 64).unwrap_err();
    assert!(upload_err.to_string().contains("UPLOAD heap"));
    enc.copy_buffer_to_buffer(&small2, 0, &rb_buf, 0, 256).expect("copy buf");
    enc.copy_buffer_to_texture(&small2, layout, &tex, 0, Origin3d::ZERO, ext).expect("copy b2t");
    enc.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &rb_tex, layout, ext).expect("copy t2b");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll after copy");

    let got_buf = read_back(&rb_buf, 256);
    assert_eq!(&got_buf[..4], &[0xA1, 0xB2, 0xC3, 0xD4]);
    assert!(got_buf[4..].iter().all(|&b| b == 0x22));
    assert_eq!(&read_back(&rb_tex, 256)[..4], &[0xA1, 0xB2, 0xC3, 0xD4]);

    assert_eq!(small2.committed_state(), D3D12_RESOURCE_STATE_GENERIC_READ);
    for mode in [MapMode::Read, MapMode::Write] {
        let remap = Arc::new(Mutex::new(None));
        let remap_cb = Arc::clone(&remap);
        small.map_async(mode, 0..64, move |res| {
            *remap_cb.lock().unwrap() = Some(res);
        });
        assert_eq!(*remap.lock().unwrap(), Some(Err(BufferAsyncError)));
    }

    drop((small, small2));
    device.poll(PollType::wait_indefinitely()).expect("poll after drop");
    assert_eq!(device.upload_ring_stats().recycled_slabs, 1);
    let recycled = mk_staging(256);
    assert!(recycled.get_mapped_range(0..256).expect("read recycled").iter().all(|&b| b == 0));

    let large_size = UPLOAD_SLAB_SIZE / 2 + 4096;
    let large = mk_staging(large_size);
    assert_eq!(large.heap_type, D3D12_HEAP_TYPE_UPLOAD);
    assert!(large.upload_slice.is_none());
    assert_eq!(large.base_offset, 0);
    assert!(large.mapped_ptr.is_some());
    assert!(!large.map_state.is_shared());
    assert!(large.get_mapped_range(0..large_size).expect("read large").iter().all(|&b| b == 0));
    large.unmap().expect("unmap large");
    assert!(!device.sync.upload_ring.has_staged());

    let rw = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("create rw buffer");
    assert_eq!(rw.heap_type, D3D12_HEAP_TYPE_DEFAULT);

    drop((recycled, large, rw, rb_buf, rb_tex, tex, queue, device, instance));
}

#[test]
fn destroyed_staging_buffer_cannot_be_submitted() {
    let (instance, device, queue) = open_warp("dx12_destroy_staging_submit");
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 256,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create dst");
    let mk_staging = |size| {
        device
            .create_buffer(&BufferDescriptor {
                label: Some("staging_destroy"),
                size,
                usage: BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            })
            .expect("create staging buffer")
    };

    for size in [256u64, UPLOAD_SLAB_SIZE / 2 + 4096] {
        // Holding a live writable view across `destroy()` must still be rejected on `submit()`.
        let src = mk_staging(size);
        let mut view = src.get_mapped_range_mut(0..256).expect("write view");
        view.fill(0x55);
        let mut enc = device
            .create_command_encoder(&CommandEncoderDescriptor { label: None })
            .expect("create encoder");
        enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 256).expect("record copy");
        let cb = enc.finish().expect("finish");
        src.destroy();
        assert_eq!(src.map_state(), BufferMapState::Destroyed);
        let err = queue.submit([cb]).unwrap_err();
        assert!(err.to_string().contains("destroyed buffer"), "unexpected error: {err}");
        view.fill(0xAA);
        drop(view);

        // Destroying after `unmap()` (no live view) is also rejected before `submit()`.
        let src_unmapped = mk_staging(size);
        src_unmapped.unmap().expect("unmap");
        let mut enc = device
            .create_command_encoder(&CommandEncoderDescriptor { label: None })
            .expect("create encoder");
        enc.copy_buffer_to_buffer(&src_unmapped, 0, &dst, 0, 256).expect("record copy");
        let cb = enc.finish().expect("finish");
        src_unmapped.destroy();
        let err = queue.submit([cb]).unwrap_err();
        assert!(err.to_string().contains("destroyed buffer"), "unexpected error: {err}");
    }

    // Destroying an already-staged `DEFAULT` `write_buffer` target must reject new writes without
    // permanently wedging subsequent unrelated `submit()` calls.
    let staged_dst = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create staged dst");
    queue.write_buffer(&staged_dst, 0, &[0x33; 64]).expect("stage write");
    staged_dst.destroy();
    assert!(queue.write_buffer(&staged_dst, 0, &[0x44; 64]).is_err());
    queue.submit(std::iter::empty()).expect("destroyed staged dst must not wedge submit");
    device.poll(PollType::wait_indefinitely()).expect("poll after staged destroy");

    drop((staged_dst, dst, queue, device, instance));
}

#[test]
fn dropped_staging_handle_before_submit_copies_and_recycles() {
    let (instance, device, queue) = open_warp("dx12_drop_staging_before_submit");
    let mk_staging = |size| {
        device
            .create_buffer(&BufferDescriptor {
                label: Some("staging_drop"),
                size,
                usage: BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            })
            .expect("create staging buffer")
    };
    let mk_rb = |size| {
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
            .expect("create readback buffer")
    };

    let src_small = mk_staging(256);
    src_small.get_mapped_range_mut(0..256).expect("write small").fill(0x7E);
    src_small.unmap().expect("unmap small");
    let rb_small = mk_rb(256);
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: None })
        .expect("create encoder");
    enc.copy_buffer_to_buffer(&src_small, 0, &rb_small, 0, 256).expect("copy small");
    let cb_small = enc.finish().expect("finish small");
    drop(src_small);
    queue.submit([cb_small]).expect("submit after dropping small staging handle");
    device.poll(PollType::wait_indefinitely()).expect("poll small");
    assert!(read_back(&rb_small, 256).iter().all(|&b| b == 0x7E));
    assert_eq!(device.upload_ring_stats().recycled_slabs, 1);

    let large_size = UPLOAD_SLAB_SIZE / 2 + 4096;
    let large_len = usize::try_from(large_size).expect("fits in usize");
    let src_large = mk_staging(large_size);
    {
        let mut view = src_large.get_mapped_range_mut(0..large_size).expect("write large");
        view[..4].fill(0x5C);
        view[large_len - 4..].fill(0xC5);
    }
    src_large.unmap().expect("unmap large");
    let rb_large = mk_rb(8);
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: None })
        .expect("create encoder");
    enc.copy_buffer_to_buffer(&src_large, 0, &rb_large, 0, 4).expect("copy large head");
    enc.copy_buffer_to_buffer(&src_large, large_size - 4, &rb_large, 4, 4).expect("copy large tail");
    let cb_large = enc.finish().expect("finish large");
    drop(src_large);
    queue.submit([cb_large]).expect("submit after dropping large staging handle");
    device.poll(PollType::wait_indefinitely()).expect("poll large");
    assert_eq!(
        read_back(&rb_large, 8).as_slice(),
        &[0x5C, 0x5C, 0x5C, 0x5C, 0xC5, 0xC5, 0xC5, 0xC5],
    );

    drop((rb_small, rb_large, queue, device, instance));
}

#[test]
fn cross_device_usage_heap_and_alignment_guards_reject_invalid_ops() {
    use std::sync::atomic::Ordering;
    use crate::dx12::Dx12Error;
    use crate::dx12::command::validate::validate_indirect_buffer;
    use crate::dx12::device::CommandSignatures;
    use crate::types::TextureDescriptor;

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (dev_a, q_a) = adapter
        .request_device(&DeviceDescriptor { label: Some("dx12_guard_a"), ..Default::default() })
        .expect("create WARP device A");
    let (dev_b, q_b) = adapter
        .request_device(&DeviceDescriptor { label: Some("dx12_guard_b"), ..Default::default() })
        .expect("create WARP device B");

    let mk_buf = |dev: &Dx12Device, size: u64, usage: BufferUsages| {
        dev.create_buffer(&BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
            .expect("create buffer")
    };
    let mk_tex = |dev: &Dx12Device, usage: TextureUsages| {
        dev.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture")
    };
    let is_invalid = |r: Result<(), Dx12Error>, needle: &str| {
        matches!(r, Err(Dx12Error::InvalidArgument(ref m)) if m.contains(needle))
    };

    let buf_a = mk_buf(&dev_a, 64, BufferUsages::COPY_SRC | BufferUsages::COPY_DST);
    let dst_a = mk_buf(&dev_a, 64, BufferUsages::COPY_DST);
    let src_only_a = mk_buf(&dev_a, 64, BufferUsages::COPY_SRC);
    let buf_b = mk_buf(&dev_b, 64, BufferUsages::COPY_SRC | BufferUsages::COPY_DST);

    // Queue::write_buffer: device ownership (including empty), COPY_DST, 4-byte alignment, bounds.
    assert!(is_invalid(q_a.write_buffer(&buf_b, 0, &[1, 2, 3, 4]), "different device"));
    assert!(is_invalid(q_a.write_buffer(&buf_b, 0, &[]), "different device"));
    assert!(is_invalid(q_a.write_buffer(&src_only_a, 0, &[1, 2, 3, 4]), "COPY_DST"));
    assert!(is_invalid(q_a.write_buffer(&buf_a, 2, &[1, 2, 3, 4]), "4-byte aligned"));
    assert!(is_invalid(q_a.write_buffer(&buf_a, 0, &[1, 2, 3]), "4-byte aligned"));
    assert!(is_invalid(q_a.write_buffer(&buf_a, 68, &[]), "out of bounds"));
    assert!(!dev_a.sync.upload_ring.has_staged());

    // Queue::write_texture: device ownership (even on singleton WARP ID3D12Device) and COPY_DST.
    let tex_b = mk_tex(&dev_b, TextureUsages::COPY_DST);
    let tex_no_dst_a = mk_tex(&dev_a, TextureUsages::TEXTURE_BINDING);
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) };
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    assert!(is_invalid(
        q_a.write_texture(&tex_b, 0, Origin3d::ZERO, &[0; 64], layout, ext),
        "different device"
    ));
    assert!(is_invalid(
        q_a.write_texture(&tex_no_dst_a, 0, Origin3d::ZERO, &[0; 64], layout, ext),
        "COPY_DST"
    ));
    assert!(!dev_a.sync.upload_ring.has_staged());

    // CommandEncoder::copy_buffer_to_buffer and clear_buffer.
    let mut enc_a = dev_a
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc_a");
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_b, 0, &dst_a, 0, 16), "different device"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 0, &buf_b, 0, 16), "different device"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&dst_a, 0, &buf_a, 0, 16), "COPY_SRC"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 0, &src_only_a, 0, 16), "COPY_DST"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 2, &dst_a, 0, 16), "4-byte aligned"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 0, &dst_a, 2, 16), "4-byte aligned"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 0, &dst_a, 0, 6), "4-byte aligned"));
    assert!(is_invalid(enc_a.copy_buffer_to_buffer(&buf_a, 68, &dst_a, 0, 0), "out of bounds"));

    assert!(is_invalid(enc_a.clear_buffer(&buf_b, 0, Some(16)), "different device"));
    assert!(is_invalid(enc_a.clear_buffer(&src_only_a, 0, Some(16)), "COPY_DST"));
    assert!(is_invalid(enc_a.clear_buffer(&buf_a, 2, Some(16)), "4-byte aligned"));
    assert!(is_invalid(enc_a.clear_buffer(&buf_a, 0, Some(6)), "4-byte aligned"));
    assert!(is_invalid(enc_a.clear_buffer(&buf_a, 68, None), "out of bounds"));
    assert!(is_invalid(enc_a.clear_buffer(&buf_a, 68, Some(0)), "out of bounds"));
    drop(enc_a);

    // Queue::submit defense-in-depth rejects command buffers retaining foreign-device buffers.
    let mut enc_b = dev_b
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc_b");
    enc_b.clear_buffer(&buf_b, 0, Some(16)).expect("record clear on B");
    let cb_b = enc_b.finish().expect("finish B");
    assert!(matches!(
        q_a.submit([cb_b]),
        Err(Dx12Error::InvalidArgument(ref m)) if m.contains("different device")
    ));
    assert_eq!(buf_b.last_used_serial.load(Ordering::Acquire), 0);

    // Pass index and indirect buffers: device ownership, usage, and READBACK heap rejection.
    let rb_idx = mk_buf(&dev_a, 64, BufferUsages::MAP_READ | BufferUsages::INDEX);
    let rb_ind = mk_buf(&dev_a, 64, BufferUsages::MAP_READ | BufferUsages::INDIRECT);
    let idx_b = mk_buf(&dev_b, 64, BufferUsages::INDEX);
    let ind_b = mk_buf(&dev_b, 64, BufferUsages::INDIRECT);
    let ind_a = mk_buf(&dev_a, 64, BufferUsages::INDIRECT);
    assert!(is_invalid(
        idx_b.check_pass_input(&dev_a.sync, BufferUsages::INDEX, "index", "INDEX"),
        "different device"
    ));
    assert!(is_invalid(
        buf_a.check_pass_input(&dev_a.sync, BufferUsages::INDEX, "index", "INDEX"),
        "INDEX"
    ));
    assert!(is_invalid(
        rb_idx.check_pass_input(&dev_a.sync, BufferUsages::INDEX, "index", "INDEX"),
        "READBACK"
    ));
    assert!(is_invalid(
        validate_indirect_buffer(&ind_b, &dev_a.sync, 0, CommandSignatures::DRAW_STRIDE),
        "different device"
    ));
    assert!(is_invalid(
        validate_indirect_buffer(&buf_a, &dev_a.sync, 0, CommandSignatures::DRAW_STRIDE),
        "INDIRECT"
    ));
    assert!(is_invalid(
        validate_indirect_buffer(&rb_ind, &dev_a.sync, 0, CommandSignatures::DRAW_STRIDE),
        "READBACK"
    ));
    assert!(validate_indirect_buffer(&ind_a, &dev_a.sync, 0, CommandSignatures::DRAW_STRIDE).is_ok());
    assert!(is_invalid(
        validate_indirect_buffer(&ind_a, &dev_a.sync, 2, CommandSignatures::DRAW_STRIDE),
        "4-byte aligned"
    ));
    assert!(is_invalid(
        validate_indirect_buffer(&ind_a, &dev_a.sync, 52, CommandSignatures::DRAW_STRIDE),
        "exceed buffer size"
    ));

    drop((ind_a, ind_b, idx_b, rb_ind, rb_idx, tex_no_dst_a, tex_b, buf_b, src_only_a, dst_a, buf_a));
    drop((q_b, dev_b, q_a, dev_a, adapter, instance));
}
