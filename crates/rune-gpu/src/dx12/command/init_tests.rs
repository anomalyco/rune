//! Real Windows DX12 / WARP regression tests for per-subresource lazy initialization, dirty
//! `PlacedPools::rtds` recycling, partial uploads, abandoned encoders, and `StoreOp::Discard`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::{
    Dx12Device, Dx12Instance, Dx12Queue, Dx12RenderPassColorAttachment, Dx12RenderPassDescriptor,
    Dx12Texture,
};
use crate::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor, Extent3d,
    ImageSubresourceRange, InstanceFlags, LoadOp, MapMode, Operations, Origin3d, PollType,
    RequestAdapterOptions, StoreOp, TexelCopyBufferLayout, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

fn open_warp() -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_lazy_init_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

fn readback_buffer(device: &Dx12Device, buf: &crate::dx12::Dx12Buffer, len: usize) -> Vec<u8> {
    let done = Arc::new(AtomicBool::new(false));
    let done_cb = Arc::clone(&done);
    buf.map_async(MapMode::Read, 0..len as u64, move |res| {
        assert!(res.is_ok(), "readback map_async failed");
        done_cb.store(true, Ordering::Release);
    });
    device.poll(PollType::wait_indefinitely()).expect("poll readback");
    assert!(done.load(Ordering::Acquire), "map_async callback must fire");
    let out = buf
        .get_mapped_range(0..len as u64)
        .expect("get_mapped_range")
        .to_vec();
    buf.unmap().expect("unmap readback");
    out
}

fn create_atlas(device: &Dx12Device, label: &str, w: u32, h: u32) -> Dx12Texture {
    device
        .create_texture(&TextureDescriptor {
            label: Some(label),
            size: Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create R8Unorm atlas")
}

fn dirty_rtds_block(device: &Dx12Device, queue: &Dx12Queue, w: u32, h: u32) {
    let dirty = create_atlas(device, "dirty_rtds", w, h);
    let fill = vec![0xAAu8; (w * h) as usize];
    queue
        .write_texture(
            &dirty,
            0,
            Origin3d::ZERO,
            &fill,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w), rows_per_image: Some(h) },
            Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        )
        .expect("fill dirty atlas");
    queue.submit(std::iter::empty()).expect("submit dirty fill");
    device.poll(PollType::wait_indefinitely()).expect("poll dirty fill");
    drop(dirty);
}

fn icon_texel(x: u32, y: u32) -> u8 {
    ((x * 13 + y * 7) % 251 + 1) as u8
}

#[test]
fn partial_upload_and_load_pass_zero_dirty_recycled_atlas() {
    const W: u32 = 2048;
    const H: u32 = 256;
    const ICON: u32 = 16;
    const PITCH: u32 = 256;
    let (_instance, device, queue) = open_warp();

    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("atlas_rb"),
            size: u64::from(W * H),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback");

    // Path 1: `copy_buffer_to_texture` into a recycled dirty `PlacedPools::rtds` block.
    dirty_rtds_block(&device, &queue, W, H);
    let idle_stats = device.memory_stats();
    assert!(idle_stats.placed_suballoc_enabled, "WARP uses placed suballocation");
    assert_eq!(idle_stats.placed_heaps, 1);
    assert_eq!(idle_stats.placed_live_bytes, 0);

    let atlas = create_atlas(&device, "glyph_atlas_copy", W, H);
    assert_eq!(device.memory_stats().placed_heaps, 1, "atlas reuses dirty placed block");
    let lazy = atlas.lazy_init.as_ref().expect("owned RT has lazy_init");
    assert!(lazy.has_uninit());

    let staging = device
        .create_buffer(&BufferDescriptor {
            label: Some("icon_staging"),
            size: u64::from(PITCH * ICON),
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("create staging");
    {
        let mut map = staging
            .get_mapped_range_mut(0..u64::from(PITCH * ICON))
            .expect("map staging");
        for y in 0..ICON {
            for x in 0..ICON {
                map[(y * PITCH + x) as usize] = icon_texel(x, y);
            }
        }
    }
    staging.unmap().expect("unmap staging");

    let view = atlas.create_view(&TextureViewDescriptor::default()).expect("atlas view");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    enc.copy_buffer_to_texture(
        &staging,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(PITCH), rows_per_image: Some(ICON) },
        &atlas,
        0,
        Origin3d { x: 32, y: 16, z: 0 },
        Extent3d { width: ICON, height: ICON, depth_or_array_layers: 1 },
    )
    .expect("copy icon sub-rect");
    assert!(lazy.has_uninit(), "unsubmitted lazy clear must stay local");
    assert_eq!(enc.local_lazy_init.len(), 1);
    {
        let _rp = enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("atlas_load"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin_render_pass Load");
    }
    enc.copy_texture_to_buffer(
        &atlas,
        0,
        Origin3d::ZERO,
        &readback,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W), rows_per_image: Some(H) },
        Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    )
    .expect("copy atlas to readback");
    let cmd = enc.finish().expect("finish encoder");
    assert!(cmd.stats.commands >= 4, "lazy RTV clear + copy + pass + readback");
    queue.submit([cmd]).expect("submit copy path");
    assert!(!lazy.has_uninit(), "submit commits lazy_init");

    let bytes = readback_buffer(&device, &readback, (W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let want = if (32..32 + ICON).contains(&x) && (16..16 + ICON).contains(&y) {
                icon_texel(x - 32, y - 16)
            } else {
                0x00
            };
            assert_eq!(bytes[(y * W + x) as usize], want, "copy path mismatch at ({x}, {y})");
        }
    }
    drop(view);
    drop(atlas);

    // Path 2: `Queue::write_texture` followed by `LoadOp::Load` in the same submission.
    dirty_rtds_block(&device, &queue, W, H);
    let atlas2 = create_atlas(&device, "glyph_atlas_queue", W, H);
    assert_eq!(device.memory_stats().placed_heaps, 1, "atlas2 reuses dirty placed block");
    let lazy2 = atlas2.lazy_init.as_ref().expect("owned RT has lazy_init");
    let mut dense = vec![0u8; (ICON * ICON) as usize];
    for y in 0..ICON {
        for x in 0..ICON {
            dense[(y * ICON + x) as usize] = icon_texel(x, y);
        }
    }
    queue
        .write_texture(
            &atlas2,
            0,
            Origin3d { x: 64, y: 40, z: 0 },
            &dense,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ICON), rows_per_image: Some(ICON) },
            Extent3d { width: ICON, height: ICON, depth_or_array_layers: 1 },
        )
        .expect("write_texture icon");
    assert!(lazy2.has_uninit(), "staged write_texture must commit lazy_init on submit");

    let view2 = atlas2.create_view(&TextureViewDescriptor::default()).expect("atlas2 view");
    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 2");
    {
        let _rp = enc2
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("atlas2_load"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view2,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("begin_render_pass Load 2");
    }
    enc2.copy_texture_to_buffer(
        &atlas2,
        0,
        Origin3d::ZERO,
        &readback,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W), rows_per_image: Some(H) },
        Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    )
    .expect("copy atlas2 to readback");
    queue.submit([enc2.finish().expect("finish 2")]).expect("submit queue path");
    assert!(!lazy2.has_uninit(), "submit commits queued lazy_init");

    let bytes2 = readback_buffer(&device, &readback, (W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let want = if (64..64 + ICON).contains(&x) && (40..40 + ICON).contains(&y) {
                icon_texel(x - 64, y - 40)
            } else {
                0x00
            };
            assert_eq!(bytes2[(y * W + x) as usize], want, "queue path mismatch at ({x}, {y})");
        }
    }
}

#[test]
fn abandoned_encoder_and_store_op_discard_preserve_lazy_init() {
    const W: u32 = 64;
    const H: u32 = 4;
    const ROW: u32 = W * 4;
    let (_instance, device, queue) = open_warp();

    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("discard_rt"),
            size: Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create RT");
    let lazy = tex.lazy_init.as_ref().expect("owned RT has lazy_init");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("discard_rb"),
            size: u64::from(ROW * H),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("readback");
    let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

    // Dropping an unsubmitted encoder or finished command buffer must leave `lazy_init` untouched.
    let mut abandoned = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("abandoned");
    drop(
        abandoned
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("abandoned_clear"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("abandoned pass"),
    );
    drop(abandoned);
    assert!(lazy.has_uninit());

    let mut unsubmitted = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("unsubmitted");
    drop(
        unsubmitted
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("unsubmitted_clear"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("unsubmitted pass"),
    );
    drop(unsubmitted.finish().expect("finish unsubmitted"));
    assert!(lazy.has_uninit());

    // Submit a `Clear(red) + Store`, then verify `StoreOp::Discard` promotes a later `Load` to 0.
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("clear red");
    drop(
        enc.begin_render_pass(&Dx12RenderPassDescriptor {
            label: Some("clear_red"),
            color_attachments: &[Some(Dx12RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(red), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        })
        .expect("clear red pass"),
    );
    enc.copy_texture_to_buffer(
        &tex,
        0,
        Origin3d::ZERO,
        &rb,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW), rows_per_image: Some(H) },
        Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    )
    .expect("rb red");
    queue.submit([enc.finish().expect("finish red")]).expect("submit red");
    assert!(!lazy.has_uninit());
    assert_eq!(&readback_buffer(&device, &rb, (ROW * H) as usize)[..4], &[255, 0, 0, 255]);

    // Abandoned `Discard` must keep `tex` initialized.
    let mut abandoned_discard = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("abandoned discard");
    drop(
        abandoned_discard
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("abandoned_discard"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Discard },
                })],
                depth_stencil_attachment: None,
            })
            .expect("abandoned discard pass"),
    );
    drop(abandoned_discard);
    assert!(!lazy.has_uninit());

    // Submitted `Discard` re-marks uninitialized; next `Load` promotes to zero clear.
    let mut discard_enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("discard");
    drop(
        discard_enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("discard"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Discard },
                })],
                depth_stencil_attachment: None,
            })
            .expect("discard pass"),
    );
    queue.submit([discard_enc.finish().expect("finish discard")]).expect("submit discard");
    assert!(lazy.has_uninit());

    let mut reload_enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("reload");
    drop(
        reload_enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("reload_zero"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("reload pass"),
    );
    reload_enc
        .copy_texture_to_buffer(
            &tex,
            0,
            Origin3d::ZERO,
            &rb,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW), rows_per_image: Some(H) },
            Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        )
        .expect("rb zero");
    queue.submit([reload_enc.finish().expect("finish reload")]).expect("submit reload");
    assert!(!lazy.has_uninit());
    assert_eq!(&readback_buffer(&device, &rb, (ROW * H) as usize)[..4], &[0, 0, 0, 0]);

    // Non-RT textures never attach `lazy_init`, and `clear_texture` targets exact array slices.
    let copy_only = device
        .create_texture(&TextureDescriptor {
            label: Some("copy_only"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("copy_only");
    assert!(copy_only.lazy_init.is_none());

    let arr = device
        .create_texture(&TextureDescriptor {
            label: Some("r8_array"),
            size: Extent3d { width: 256, height: 2, depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("array tex");
    let ones = vec![0xFFu8; 256 * 2 * 2];
    queue
        .write_texture(
            &arr,
            0,
            Origin3d::ZERO,
            &ones,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) },
            Extent3d { width: 256, height: 2, depth_or_array_layers: 2 },
        )
        .expect("fill array");
    let mut arr_enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("arr enc");
    arr_enc
        .clear_texture(
            &arr,
            &ImageSubresourceRange {
                aspect: TextureAspect::All,
                base_mip_level: 0,
                mip_level_count: Some(1),
                base_array_layer: 1,
                array_layer_count: Some(1),
            },
        )
        .expect("clear layer 1");
    arr_enc
        .copy_texture_to_buffer(
            &arr,
            0,
            Origin3d::ZERO,
            &rb,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) },
            Extent3d { width: 256, height: 2, depth_or_array_layers: 2 },
        )
        .expect("rb array");
    queue.submit([arr_enc.finish().expect("finish arr")]).expect("submit arr");
    let arr_bytes = readback_buffer(&device, &rb, 256 * 2 * 2);
    assert!(arr_bytes[..512].iter().all(|&b| b == 0xFF), "layer 0 must stay untouched");
    assert!(arr_bytes[512..1024].iter().all(|&b| b == 0x00), "layer 1 must be cleared");
}
