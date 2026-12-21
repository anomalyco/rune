//! Real Windows DX12 / WARP regression tests for per-subresource lazy initialization, dirty
//! `PlacedPools::rtds` recycling, partial uploads, abandoned encoders, and `StoreOp::Discard`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::{
    Dx12Device, Dx12Instance, Dx12Queue, Dx12RenderPassColorAttachment,
    Dx12RenderPassDepthStencilAttachment, Dx12RenderPassDescriptor, Dx12Texture,
};
use crate::lazy_init::SubresourceRange;
use crate::win_com::d3d12::{
    D3D12_CLEAR_FLAG_DEPTH, D3D12_CLEAR_FLAG_STENCIL, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_DEPTH_READ, D3D12_RESOURCE_STATE_DEPTH_WRITE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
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
    let _pool_guard = crate::dx12::sync::pool_tests::lock_warp_pool_tests(); let (_instance, device, queue) = open_warp();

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
    assert_eq!(enc.scratch().local_lazy_init.len(), 1);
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
    assert_eq!(cmd.stats.commands, 3, "copy + pass + readback; lazy clear deferred to submit preamble");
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

#[test]
fn concurrent_encoders_preserve_prior_write_at_submit() {
    const W: u32 = 256;
    const H: u32 = 4;
    const LEN: usize = (W * H) as usize;
    let (_instance, device, queue) = open_warp();

    dirty_rtds_block(&device, &queue, W, H);
    let tex = create_atlas(&device, "concurrent_rt", W, H);
    let lazy = tex.lazy_init.as_ref().expect("owned RT has lazy_init");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let staging = device
        .create_buffer(&BufferDescriptor {
            label: Some("concurrent_src"),
            size: LEN as u64,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("staging");
    staging.get_mapped_range_mut(0..LEN as u64).expect("map staging").fill(0x7F);
    staging.unmap().expect("unmap staging");
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("concurrent_rb"),
            size: LEN as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("readback");
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W), rows_per_image: Some(H) };
    let extent = Extent3d { width: W, height: H, depth_or_array_layers: 1 };

    // Record both encoders before submitting either: `enc2` must not wipe `enc1`'s write.
    let mut enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc1");
    enc1.copy_buffer_to_texture(&staging, layout, &tex, 0, Origin3d::ZERO, extent)
        .expect("enc1 copy");

    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc2");
    drop(
        enc2.begin_render_pass(&Dx12RenderPassDescriptor {
            label: Some("enc2_load"),
            color_attachments: &[Some(Dx12RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        })
        .expect("enc2 pass"),
    );
    enc2.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &rb, layout, extent)
        .expect("enc2 readback");

    let cmd1 = enc1.finish().expect("finish enc1");
    let cmd2 = enc2.finish().expect("finish enc2");
    assert_eq!(cmd1.stats.commands, 1, "enc1 must not emit inline lazy clear");
    assert_eq!(cmd2.stats.commands, 2, "enc2 must not emit inline lazy clear");
    assert!(lazy.has_uninit(), "lazy_init stays uninit until submit");

    queue.submit([cmd1, cmd2]).expect("submit [enc1, enc2]");
    assert!(!lazy.has_uninit(), "submit commits lazy_init");
    assert!(readback_buffer(&device, &rb, LEN).iter().all(|&b| b == 0x7F));

    // Concurrent `StoreOp::Discard` between a writer and a reader clears the reader to 0x00.
    let mut enc_w = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc_w");
    enc_w.copy_buffer_to_texture(&staging, layout, &tex, 0, Origin3d::ZERO, extent)
        .expect("enc_w copy");
    let mut enc_d = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc_d");
    drop(
        enc_d
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("enc_d_discard"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Discard },
                })],
                depth_stencil_attachment: None,
            })
            .expect("enc_d pass"),
    );
    let mut enc_r = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc_r");
    drop(
        enc_r
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("enc_r_load"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("enc_r pass"),
    );
    enc_r.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &rb, layout, extent)
        .expect("enc_r readback");
    queue
        .submit([
            enc_w.finish().expect("finish w"),
            enc_d.finish().expect("finish d"),
            enc_r.finish().expect("finish r"),
        ])
        .expect("submit [w, d, r]");
    assert!(readback_buffer(&device, &rb, LEN).iter().all(|&b| b == 0x00));
}

#[test]
fn mixed_layer_array_and_3d_origin_z_copy() {
    const W: u32 = 256;
    const H: u32 = 2;
    const SLICE: usize = (W * H) as usize;
    let (_instance, device, queue) = open_warp();

    let usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::COPY_SRC;
    let make_r8 = |label: &str, dim: TextureDimension| {
        device
            .create_texture(&TextureDescriptor {
                label: Some(label),
                size: Extent3d { width: W, height: H, depth_or_array_layers: 2 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: dim,
                format: TextureFormat::R8Unorm,
                usage,
                view_formats: &[] as &[TextureFormat],
            })
            .expect("create R8Unorm texture")
    };
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("slice_rb"),
            size: (SLICE * 2) as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("rb");
    let rb2 = device
        .create_buffer(&BufferDescriptor {
            label: Some("slice_rb2"),
            size: (SLICE * 2) as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("rb2");
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W), rows_per_image: Some(H) };
    let one_slice = Extent3d { width: W, height: H, depth_or_array_layers: 1 };
    let two_slices = Extent3d { width: W, height: H, depth_or_array_layers: 2 };

    // 1. Mixed-layer 2-layer 2D array: layer 0 written 0x55, layer 1 stays uninitialized.
    dirty_rtds_block(&device, &queue, W, H * 2);
    let arr = make_r8("mixed_arr", TextureDimension::D2);
    let arr_dst = make_r8("mixed_arr_dst", TextureDimension::D2);
    let arr_lazy = arr.lazy_init.as_ref().expect("array lazy_init");
    queue
        .write_texture(&arr, 0, Origin3d::ZERO, &[0x55u8; SLICE], layout, one_slice)
        .expect("write layer 0");
    queue.submit(std::iter::empty()).expect("submit layer 0");
    assert!(arr_lazy.has_uninit(), "layer 1 must still be uninitialized");

    let view_l0 = arr
        .create_view(&TextureViewDescriptor {
            base_array_layer: 0,
            array_layer_count: Some(1),
            ..Default::default()
        })
        .expect("view l0");
    let view_l1 = arr
        .create_view(&TextureViewDescriptor {
            base_array_layer: 1,
            array_layer_count: Some(1),
            ..Default::default()
        })
        .expect("view l1");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("arr enc");
    for v in [&view_l0, &view_l1] {
        drop(
            enc.begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("arr_load"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: v,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Load, store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
            })
            .expect("arr load pass"),
        );
    }
    enc.copy_texture_to_buffer(&arr, 0, Origin3d::ZERO, &rb, layout, two_slices)
        .expect("rb arr");
    enc.copy_texture_to_texture(&arr, 0, Origin3d::ZERO, &arr_dst, 0, Origin3d::ZERO, two_slices)
        .expect("copy both layers");
    enc.copy_texture_to_buffer(&arr_dst, 0, Origin3d::ZERO, &rb2, layout, two_slices)
        .expect("rb arr_dst");
    queue.submit([enc.finish().expect("finish arr")]).expect("submit arr");
    assert!(!arr_lazy.has_uninit());
    let out = readback_buffer(&device, &rb, SLICE * 2);
    assert!(out[..SLICE].iter().all(|&b| b == 0x55), "layer 0 must stay 0x55");
    assert!(out[SLICE..].iter().all(|&b| b == 0x00), "layer 1 must clear to 0x00");
    let out2 = readback_buffer(&device, &rb2, SLICE * 2);
    assert!(out2[..SLICE].iter().all(|&b| b == 0x55), "copied layer 0 must be 0x55");
    assert!(out2[SLICE..].iter().all(|&b| b == 0x00), "copied layer 1 must be 0x00");

    // 2. 3D texture copy with `origin.z > 0`: Z is a voxel slice, never an array layer.
    let vol_src = make_r8("vol_src", TextureDimension::D3);
    let vol_dst = make_r8("vol_dst", TextureDimension::D3);
    assert_eq!(vol_src.array_layer_count, 1);
    assert_eq!(vol_dst.array_layer_count, 1);
    let z1 = Origin3d { x: 0, y: 0, z: 1 };
    queue
        .write_texture(&vol_src, 0, z1, &[0x33u8; SLICE], layout, one_slice)
        .expect("write vol_src z=1");
    let mut venc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("vol enc");
    venc.copy_texture_to_texture(&vol_src, 0, z1, &vol_dst, 0, z1, one_slice)
        .expect("copy 3D z=1");
    venc.copy_texture_to_buffer(&vol_dst, 0, Origin3d::ZERO, &rb, layout, two_slices)
        .expect("rb vol_dst");
    venc.copy_texture_to_buffer(&vol_src, 0, z1, &rb2, layout, one_slice)
        .expect("rb vol_src z=1");
    queue.submit([venc.finish().expect("finish vol")]).expect("submit vol");
    let vout = readback_buffer(&device, &rb, SLICE * 2);
    assert!(vout[..SLICE].iter().all(|&b| b == 0x00), "3D slice 0 must be 0x00");
    assert!(vout[SLICE..].iter().all(|&b| b == 0x33), "3D slice 1 must be 0x33");
    assert!(readback_buffer(&device, &rb2, SLICE).iter().all(|&b| b == 0x33));

    // 3. Depth vs stencil aspect split and format-exact `ClearDepthStencilView` flags.
    assert_eq!(super::dsv_clear_flags(TextureFormat::Depth32Float), D3D12_CLEAR_FLAG_DEPTH);
    assert_eq!(super::dsv_clear_flags(TextureFormat::Depth16Unorm), D3D12_CLEAR_FLAG_DEPTH);
    assert_eq!(super::dsv_clear_flags(TextureFormat::Stencil8), D3D12_CLEAR_FLAG_STENCIL);
    assert_eq!(
        super::dsv_clear_flags_for_aspect(TextureFormat::Stencil8, TextureAspect::DepthOnly).0,
        0,
    );
    assert_eq!(
        super::dsv_clear_flags(TextureFormat::Depth24PlusStencil8),
        D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
    );
    assert_eq!(
        super::dsv_clear_flags(TextureFormat::Depth32FloatStencil8),
        D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
    );
    let ds = device
        .create_texture(&TextureDescriptor {
            label: Some("ds_split"),
            size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Depth24PlusStencil8,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("ds");
    let ds_lazy = ds.lazy_init.as_ref().expect("ds lazy_init");
    let ds_view = ds.create_view(&TextureViewDescriptor::default()).expect("ds view");
    let mut denc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("ds enc");
    drop(
        denc.begin_render_pass(&Dx12RenderPassDescriptor {
            label: Some("ds_pass"),
            color_attachments: &[],
            depth_stencil_attachment: Some(Dx12RenderPassDepthStencilAttachment {
                view: &ds_view,
                depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Discard }),
                stencil_ops: Some(Operations { load: LoadOp::Load, store: StoreOp::Store }),
            }),
        })
        .expect("ds pass"),
    );
    queue.submit([denc.finish().expect("finish ds")]).expect("submit ds");
    assert_eq!(ds_lazy.uninit_in(SubresourceRange::single(0, 0)).len(), 1, "depth discarded");
    assert!(ds_lazy.uninit_in(SubresourceRange::single(0, 1)).is_empty(), "stencil initialized");

    let mut denc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("ds enc2");
    denc2
        .clear_texture(
            &ds,
            &ImageSubresourceRange {
                aspect: TextureAspect::DepthOnly,
                base_mip_level: 0,
                mip_level_count: Some(1),
                base_array_layer: 0,
                array_layer_count: Some(1),
            },
        )
        .expect("clear depth only");
    queue.submit([denc2.finish().expect("finish ds2")]).expect("submit ds2");
    assert!(!ds_lazy.has_uninit(), "depth-only clear completes initialization");
}

#[test]
fn stencil_plane_barriers_failed_pass_and_upload_requeue() {
    use TextureFormat as Tf;
    for fmt in [Tf::Stencil8, Tf::Depth24PlusStencil8, Tf::Depth32FloatStencil8, Tf::NV12, Tf::P010] {
        assert_eq!(super::d3d12_plane_count(fmt), 2, "{fmt:?} must track 2 D3D12 planes");
    }
    for fmt in [Tf::Rgba8Unorm, Tf::R8Unorm, Tf::Depth16Unorm, Tf::Depth24Plus, Tf::Depth32Float] {
        assert_eq!(super::d3d12_plane_count(fmt), 1, "{fmt:?} must track 1 D3D12 plane");
    }
    assert_eq!(super::dsv_clear_planes(Tf::Depth24PlusStencil8, D3D12_CLEAR_FLAG_STENCIL), ([1, 0], 1));
    assert_eq!(super::dsv_clear_planes(Tf::Depth24PlusStencil8, D3D12_CLEAR_FLAG_DEPTH), ([0, 0], 1));
    assert_eq!(super::dsv_clear_planes(Tf::Depth24PlusStencil8, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL), ([0, 1], 2));
    assert_eq!(super::dsv_clear_planes(Tf::Depth32FloatStencil8, D3D12_CLEAR_FLAG_STENCIL), ([1, 0], 1));
    assert_eq!(super::dsv_clear_planes(Tf::Stencil8, D3D12_CLEAR_FLAG_STENCIL), ([1, 0], 1));
    assert_eq!(super::dsv_clear_planes(Tf::Depth32Float, D3D12_CLEAR_FLAG_DEPTH), ([0, 0], 1));

    let (_instance, device, queue) = open_warp();
    let mk_tex = |w, h, layers, mips, samples, format, usage| {
        device.create_texture(&TextureDescriptor {
            label: None, size: Extent3d { width: w, height: h, depth_or_array_layers: layers },
            mip_level_count: mips, sample_count: samples, dimension: TextureDimension::D2,
            format, usage, view_formats: &[] as &[TextureFormat],
        }).expect("create_texture")
    };
    let mk_buf = |size, usage| {
        device.create_buffer(&BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
            .expect("create_buffer")
    };

    // 1. Stencil-only barrier targets exact plane 1 (index 7); DEPTH_WRITE updates both planes.
    let ds = mk_tex(16, 16, 2, 2, 1, Tf::Depth24PlusStencil8, TextureUsages::RENDER_ATTACHMENT);
    let s8 = mk_tex(8, 8, 1, 1, 1, Tf::Stencil8, TextureUsages::RENDER_ATTACHMENT);
    assert_eq!((ds.subresource_count(), ds.subresource_states.lock().unwrap().len()), (8, 8));
    assert_eq!((s8.subresource_count(), s8.subresource_states.lock().unwrap().len()), (2, 2));
    let (d_sub, s_sub) = (ds.calc_subresource_plane(1, 1, 0), ds.calc_subresource_plane(1, 1, 1));
    assert_eq!((d_sub, s_sub), (3, 7));
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.clear_texture(&ds, &ImageSubresourceRange {
        aspect: TextureAspect::StencilOnly,
        base_mip_level: 1, mip_level_count: Some(1), base_array_layer: 1, array_layer_count: Some(1),
    }).expect("clear stencil only");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    assert_eq!(ds.committed_subresource_state(s_sub), D3D12_RESOURCE_STATE_DEPTH_WRITE);
    assert_eq!(ds.committed_subresource_state(d_sub), D3D12_RESOURCE_STATE_COMMON);

    let slice_v = ds.create_view(&TextureViewDescriptor {
        base_mip_level: 1, mip_level_count: Some(1), base_array_layer: 1, array_layer_count: Some(1),
        ..Default::default()
    }).expect("slice view");
    let s8_v = s8.create_view(&TextureViewDescriptor::default()).expect("s8 view");
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    drop(enc.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[],
        depth_stencil_attachment: Some(Dx12RenderPassDepthStencilAttachment {
            view: &slice_v,
            depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
            stencil_ops: Some(Operations { load: LoadOp::Load, store: StoreOp::Store }),
        }),
    }).expect("ds pass"));
    drop(enc.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[],
        depth_stencil_attachment: Some(Dx12RenderPassDepthStencilAttachment {
            view: &s8_v, depth_ops: None,
            stencil_ops: Some(Operations { load: LoadOp::Load, store: StoreOp::Store }),
        }),
    }).expect("s8 pass"));
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    assert_eq!(ds.committed_subresource_state(d_sub), D3D12_RESOURCE_STATE_DEPTH_WRITE);
    assert_eq!(ds.committed_subresource_state(s_sub), D3D12_RESOURCE_STATE_DEPTH_WRITE);
    assert_eq!(ds.committed_subresource_state(0), D3D12_RESOURCE_STATE_COMMON);
    assert_eq!(s8.committed_subresource_state(0), D3D12_RESOURCE_STATE_DEPTH_READ);
    assert_eq!(s8.committed_subresource_state(1), D3D12_RESOURCE_STATE_DEPTH_WRITE);
    let (dw, srv) = (D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    let ds_s = mk_tex(8, 8, 2, 2, 1, Tf::Depth24PlusStencil8, TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING);
    let (ds_d, ds_p) = (ds_s.calc_subresource_plane(1, 1, 0), ds_s.calc_subresource_plane(1, 1, 1));
    let mk_v = |t: &Dx12Texture, aspect, m, l| t.create_view(&TextureViewDescriptor {
        aspect, base_mip_level: m, mip_level_count: Some(1), base_array_layer: l, array_layer_count: Some(1), ..Default::default()
    }).expect("view");
    let (all_v, st_v, dp_v) = (mk_v(&ds_s, TextureAspect::All, 1, 1), mk_v(&ds_s, TextureAspect::StencilOnly, 1, 1), mk_v(&ds_s, TextureAspect::DepthOnly, 1, 1));
    assert_eq!((st_v.aspect, dp_v.aspect, st_v.dimension, st_v.base_layer, st_v.layer_count), (TextureAspect::StencilOnly, TextureAspect::DepthOnly, crate::types::TextureViewDimension::D2Array, 1, 1));
    let mut e = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    e.queue_texture_view(&all_v, dw);
    e.queue_texture_view(&st_v, srv);
    assert_eq!(e.scratch().pending_barriers.iter().map(|b| (b.subresource, b.before, b.after)).collect::<Vec<_>>(), [(ds_p, dw, srv)]);
    queue.submit([e.finish().expect("finish")]).expect("submit");
    assert_eq!((ds_s.committed_subresource_state(ds_d), ds_s.committed_subresource_state(ds_p)), (dw, srv));
    let mut e = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    e.queue_texture_view(&all_v, dw);
    e.queue_texture_view(&dp_v, srv);
    assert_eq!(e.scratch().pending_barriers.iter().map(|b| (b.subresource, b.before, b.after)).collect::<Vec<_>>(), [(ds_d, dw, srv)]);
    queue.submit([e.finish().expect("finish")]).expect("submit");
    assert_eq!((ds_s.committed_subresource_state(ds_d), ds_s.committed_subresource_state(ds_p)), (srv, dw));
    let s8_s = mk_tex(8, 8, 1, 1, 1, Tf::Stencil8, TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING);
    let s8_sv = mk_v(&s8_s, TextureAspect::All, 0, 0);
    let mut e = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    e.queue_texture_view(&s8_sv, dw);
    e.queue_texture_view(&s8_sv, srv);
    queue.submit([e.finish().expect("finish")]).expect("submit");
    assert_eq!((s8_s.committed_subresource_state(0), s8_s.committed_subresource_state(1)), (dw, srv));

    // 2. Failed begin_render_pass never marks earlier unexecuted attachments initialized.
    const W: u32 = 256;
    const H: u32 = 2;
    const LEN: usize = (W * H) as usize;
    let rt = create_atlas(&device, "fail_rt", W, H);
    let rt_v = rt.create_view(&TextureViewDescriptor::default()).expect("rt view");
    let no_rtv = mk_tex(W, H, 1, 1, 1, Tf::R8Unorm, TextureUsages::COPY_SRC);
    let no_rtv_v = no_rtv.create_view(&TextureViewDescriptor::default()).expect("no_rtv view");
    let msaa = mk_tex(16, 16, 1, 1, 4, Tf::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let msaa_v = msaa.create_view(&TextureViewDescriptor::default()).expect("msaa view");
    let bad_fmt = mk_tex(16, 16, 1, 1, 1, Tf::Bgra8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let bad_fmt_v = bad_fmt.create_view(&TextureViewDescriptor::default()).expect("bad_fmt view");
    let white = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    let clear_s = Operations { load: LoadOp::Clear(white), store: StoreOp::Store };
    let clear_d = Operations { load: LoadOp::Clear(white), store: StoreOp::Discard };
    let load_s = Operations { load: LoadOp::Load, store: StoreOp::Store };
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    fn ca<'a>(view: &'a crate::dx12::Dx12TextureView, resolve_target: Option<&'a crate::dx12::Dx12TextureView>, ops: Operations<Color>) -> Option<Dx12RenderPassColorAttachment<'a>> { Some(Dx12RenderPassColorAttachment { view, resolve_target, ops }) }
    assert!(enc.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[ca(&rt_v, None, clear_s), ca(&no_rtv_v, None, clear_s)],
        depth_stencil_attachment: None,
    }).is_err());
    assert!(enc.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[ca(&rt_v, None, clear_s)],
        depth_stencil_attachment: Some(Dx12RenderPassDepthStencilAttachment { view: &rt_v, depth_ops: None, stencil_ops: None }),
    }).is_err());
    for (v, res) in [(&msaa_v, &bad_fmt_v), (&msaa_v, &no_rtv_v), (&rt_v, &rt_v)] {
        assert!(enc.begin_render_pass(&Dx12RenderPassDescriptor {
            label: None, color_attachments: &[ca(v, Some(res), clear_s)], depth_stencil_attachment: None,
        }).is_err());
    }
    let cmd = enc.finish().expect("finish");
    assert!(cmd.list.is_none() && cmd.scratch.lazy_init_ops.is_empty());
    queue.submit([cmd]).expect("submit");
    assert!(rt.lazy_init.as_ref().expect("rt lazy").has_uninit());
    assert!(msaa.lazy_init.as_ref().expect("msaa lazy").has_uninit());

    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc2");
    drop(enc2.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[ca(&rt_v, None, clear_d)], depth_stencil_attachment: None,
    }).expect("discard"));
    assert!(enc2.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[ca(&rt_v, None, load_s), ca(&no_rtv_v, None, clear_s)],
        depth_stencil_attachment: None,
    }).is_err());
    let before = enc2.stats.commands;
    drop(enc2.begin_render_pass(&Dx12RenderPassDescriptor {
        label: None, color_attachments: &[ca(&rt_v, None, load_s)], depth_stencil_attachment: None,
    }).expect("load"));
    assert_eq!(enc2.stats.commands, before + 2);
    let tex_rb = mk_buf(LEN as u64, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(W), rows_per_image: Some(H) };
    let ext = Extent3d { width: W, height: H, depth_or_array_layers: 1 };
    enc2.copy_texture_to_buffer(&rt, 0, Origin3d::ZERO, &tex_rb, layout, ext).expect("copy rt");
    queue.submit([enc2.finish().expect("finish2")]).expect("submit2");
    assert!(readback_buffer(&device, &tex_rb, LEN).iter().all(|&b| b == 0));

    // 3. Uncommitted upload guard restores drained staged uploads to the front (FIFO).
    let dst = mk_buf(16, BufferUsages::COPY_DST | BufferUsages::COPY_SRC);
    let rb = mk_buf(16, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    let tex = create_atlas(&device, "req_tex", W, H);
    queue.write_buffer(&dst, 0, &[0xAAu8; 8]).expect("a1");
    queue.write_buffer(&dst, 8, &[0x11u8; 8]).expect("a2");
    queue.write_texture(&tex, 0, Origin3d::ZERO, &[0x5Au8; LEN], layout, ext).expect("wt");
    {
        let mut shadow = super::LazyInitShadow::default();
        let mut preamble = crate::dx12::sync::PendingPreamble::new(&queue.sync);
        let _guard = queue.sync.upload_ring
            .flush_staged_copies(&queue.sync, &mut preamble, &mut shadow)
            .expect("flush").expect("batch");
        queue.write_buffer(&dst, 8, &[0xBBu8; 8]).expect("b");
    }
    let mut staged_count = 0usize;
    queue.sync.upload_ring.try_for_each_staged_buffer_destination(|_| { staged_count += 1; Ok::<(), ()>(()) }).unwrap();
    assert_eq!(staged_count, 3);
    assert!(tex.lazy_init.as_ref().expect("tex lazy").has_uninit());
    assert_eq!(tex.committed_subresource_state(0), D3D12_RESOURCE_STATE_COMMON);
    queue.sync.upload_ring.retire_up_to(u64::MAX);
    queue.write_buffer(&dst, 12, &[0xCCu8; 4]).expect("c");
    let mut enc3 = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc3");
    enc3.copy_buffer_to_buffer(&dst, 0, &rb, 0, 16).expect("copy dst");
    enc3.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &tex_rb, layout, ext).expect("copy tex");
    queue.submit([enc3.finish().expect("finish3")]).expect("submit3");
    let out = readback_buffer(&device, &rb, 16);
    assert_eq!((&out[0..8], &out[8..12], &out[12..16]), (&[0xAAu8; 8][..], &[0xBBu8; 4][..], &[0xCCu8; 4][..]));
    assert!(readback_buffer(&device, &tex_rb, LEN).iter().all(|&b| b == 0x5A));
    assert!(!tex.lazy_init.as_ref().expect("tex lazy").has_uninit());
    assert!(queue.sync.upload_ring.try_for_each_staged_buffer_destination(|_| Err(())).is_ok());
}
