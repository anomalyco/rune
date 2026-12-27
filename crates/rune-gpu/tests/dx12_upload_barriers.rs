//! Real Windows DX12 / WARP integration tests covering:
//! - `#7759`: `mapped_at_creation` on non-`MAP_WRITE` `DEFAULT` (`STORAGE`) buffers
//! - `#7760`: upload slab pinning across overlapping submits, mapped-buffer submit rejection,
//!   and `MAP_WRITE` `write_buffer` synchronization against in-flight GPU serials
//! - `#7761`: small 4x MSAA render-target & depth-stencil texture committed fallback
//! - `#7762`: simultaneous `GENERIC_READ` buffer state combination in a single pass/encoder
//!
//! Run on Windows with:
//! `cargo test -p rune-gpu --features direct-dx12 --test dx12_upload_barriers`

#![cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]

use rune_gpu::dx12::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages, Color,
    CommandEncoderDescriptor, DeviceDescriptor, Extent3d, ImageSubresourceRange, InstanceFlags, LoadOp, MapMode,
    Operations, Origin3d, PollType, ShaderStages, StoreOp, TexelCopyBufferLayout,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor,
};
use rune_gpu::dx12::{
    BufferMapState, Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindingResource, Dx12Buffer,
    Dx12BufferBinding, Dx12ComputePassDescriptor, Dx12ComputePipelineDescriptor, Dx12Device,
    Dx12Error, Dx12Instance, Dx12PipelineLayoutDescriptor, Dx12Queue,
    Dx12RenderPassColorAttachment, Dx12RenderPassDepthStencilAttachment, Dx12RenderPassDescriptor,
    Dx12Texture,
};
use rune_gpu::win_com::{
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDEX_BUFFER,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
};

fn open_warp() -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_warp_adapter()
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_upload_barriers_warp"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

fn readback_bytes(device: &Dx12Device, rb: &Dx12Buffer, len: u64) -> Vec<u8> {
    rb.map_async(MapMode::Read, 0..len, |r| {
        assert!(r.is_ok(), "readback map_async must succeed");
    });
    device.poll(PollType::Poll).expect("poll readback map");
    let data = rb
        .get_mapped_range(0..len)
        .expect("get_mapped_range")
        .to_vec();
    rb.unmap().expect("unmap readback");
    data
}

#[test]
fn mapped_at_creation_default_storage_buffer_uploads_and_runs_uav_compute() {
    let (_instance, device, queue) = open_warp();

    let storage_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("default_storage_mapped_at_creation"),
            size: 64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("create mapped_at_creation STORAGE buffer");
    assert_eq!(
        storage_buf.map_state(),
        BufferMapState::Mapped { mode: MapMode::Write, range: 0..64 }
    );
    {
        let initial = storage_buf.get_mapped_range(0..64).expect("initial read view");
        assert!(initial.iter().all(|&b| b == 0), "creation staging must be zero-initialized");
    }
    {
        let mut view = storage_buf.get_mapped_range_mut(0..64).expect("initial mut view");
        for i in 0u32..16 {
            let off = (i * 4) as usize;
            view[off..off + 4].copy_from_slice(&(i + 1).to_le_bytes());
        }
    }

    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("storage_rb"),
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback");

    // Submitting a command buffer referencing a still-mapped buffer must be rejected.
    let mut bad_enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("mapped_reject") })
        .expect("bad enc");
    bad_enc
        .copy_buffer_to_buffer(&storage_buf, 0, &readback, 0, 64)
        .expect("encode copy");
    let bad_res = queue.submit([bad_enc.finish().expect("finish bad")]);
    assert!(
        matches!(bad_res, Err(Dx12Error::InvalidArgument(_))),
        "submit referencing mapped buffer must fail with InvalidArgument"
    );

    storage_buf.unmap().expect("unmap default mapped_at_creation buffer");
    assert_eq!(storage_buf.map_state(), BufferMapState::Unmapped);

    // Run a real UAV compute shader against the DEFAULT STORAGE buffer.
    let hlsl = "
RWByteAddressBuffer data : register(u0, space0);
[numthreads(1, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint v0 = data.Load(0);
    uint v1 = data.Load(4);
    data.Store(0, v0 + 100);
    data.Store(4, v1 * 3);
}
";
    let shader = device
        .create_shader_hlsl(Some("uav_cs"), hlsl, "cs_main", "cs_5_1")
        .expect("compile compute HLSL");
    let bgl = device.create_bind_group_layout(
        Some("uav_bgl"),
        &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    );
    let bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("uav_bg"),
            layout: &bgl,
            entries: &[Dx12BindGroupEntry {
                binding: 0,
                resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                    buffer: &storage_buf,
                    offset: 0,
                    size: None,
                }),
            }],
        })
        .expect("create UAV bind group on DEFAULT mapped_at_creation buffer");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("uav_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        })
        .expect("pipeline layout");
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("uav_cp"),
            layout: &pl,
            module: &shader,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("compute pipeline");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("uav_enc") })
        .expect("enc");
    {
        let mut pass = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("uav_pass") })
            .expect("compute pass");
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]).expect("set_bind_group");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&storage_buf, 0, &readback, 0, 64)
        .expect("copy storage to readback");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");

    let out = readback_bytes(&device, &readback, 64);
    assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 101);
    assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), 6);
    assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(out[12..16].try_into().unwrap()), 4);
}

#[test]
fn upload_slab_pinning_overlapping_submits_and_map_write_sync() {
    let (_instance, device, queue) = open_warp();

    // Part A: keep a live creation_staging slice on slab S while another upload submits & finishes.
    let buf_a = device
        .create_buffer(&BufferDescriptor {
            label: Some("buf_a"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("buf_a");
    buf_a
        .get_mapped_range_mut(0..256)
        .expect("map buf_a")
        .fill(0xA5);

    let buf_b = device
        .create_buffer(&BufferDescriptor {
            label: Some("buf_b"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("buf_b");
    let rb_a = device
        .create_buffer(&BufferDescriptor {
            label: Some("rb_a"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("rb_a");
    let rb_b = device
        .create_buffer(&BufferDescriptor {
            label: Some("rb_b"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("rb_b");

    queue.write_buffer(&buf_b, 0, &[0x3C; 256]).expect("write buf_b");
    let mut enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("sub1") })
        .expect("enc1");
    enc1.copy_buffer_to_buffer(&buf_b, 0, &rb_b, 0, 256).expect("copy b");
    queue.submit([enc1.finish().expect("fin1")]).expect("submit 1");
    device.poll(PollType::wait_indefinitely()).expect("poll 1");
    assert_eq!(
        device.upload_ring_stats().recycled_slabs,
        0,
        "slab with live creation_staging slice must remain unsealed and unrecycled"
    );

    // Unmapping moves the UploadSlice into StagedCopy without releasing its lease!
    buf_a.unmap().expect("unmap buf_a");
    device.poll(PollType::Poll).expect("poll while staged");
    assert_eq!(
        device.upload_ring_stats().recycled_slabs,
        0,
        "slab with staged copy slice must not recycle before submission"
    );

    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("sub2") })
        .expect("enc2");
    enc2.copy_buffer_to_buffer(&buf_a, 0, &rb_a, 0, 256).expect("copy a");
    queue.submit([enc2.finish().expect("fin2")]).expect("submit 2");
    device.poll(PollType::wait_indefinitely()).expect("poll 2");
    assert!(
        device.upload_ring_stats().recycled_slabs >= 1,
        "slab must recycle once all slices have submitted and completed"
    );
    assert_eq!(readback_bytes(&device, &rb_b, 256), vec![0x3C; 256]);
    assert_eq!(readback_bytes(&device, &rb_a, 256), vec![0xA5; 256]);

    // Part B: MAP_WRITE UPLOAD buffer write_buffer waits on last_used_serial before overwriting.
    let upload_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("map_write_sync"),
            size: 256,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("upload_buf");
    upload_buf
        .get_mapped_range_mut(0..256)
        .expect("map upload_buf")
        .fill(0x11);
    upload_buf.unmap().expect("unmap upload_buf");

    let mut enc_u1 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("u1") })
        .expect("enc_u1");
    enc_u1
        .copy_buffer_to_buffer(&upload_buf, 0, &rb_a, 0, 256)
        .expect("copy u1");
    queue.submit([enc_u1.finish().expect("fin u1")]).expect("submit u1");

    // Immediately overwrite without polling — must wait for submit u1's serial first!
    queue
        .write_buffer(&upload_buf, 0, &[0x22; 256])
        .expect("sync write_buffer");
    let mut enc_u2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("u2") })
        .expect("enc_u2");
    enc_u2
        .copy_buffer_to_buffer(&upload_buf, 0, &rb_b, 0, 256)
        .expect("copy u2");
    queue.submit([enc_u2.finish().expect("fin u2")]).expect("submit u2");
    device.poll(PollType::wait_indefinitely()).expect("poll u2");

    assert_eq!(readback_bytes(&device, &rb_a, 256), vec![0x11; 256]);
    assert_eq!(readback_bytes(&device, &rb_b, 256), vec![0x22; 256]);

    // Part C: Dx12Buffer::map_buffer_on_submit() must NOT be rejected by its intended submit.
    let mut enc_mos = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("mos") })
        .expect("enc_mos");
    enc_mos
        .copy_buffer_to_buffer(&upload_buf, 0, &rb_a, 0, 256)
        .expect("copy mos");
    rb_a.map_buffer_on_submit(MapMode::Read, 0..256, |r| {
        assert!(r.is_ok(), "map_buffer_on_submit callback must succeed");
    });
    queue
        .submit([enc_mos.finish().expect("fin mos")])
        .expect("submit must accept buffer with PendingMap armed for upcoming serial");
    device.poll(PollType::wait_indefinitely()).expect("poll mos");
    device.poll(PollType::Poll).expect("poll mos map");
    assert_eq!(
        rb_a.get_mapped_range(0..256).expect("mos view").to_vec(),
        vec![0x22; 256]
    );

    // Part D: Staged copy into a mapped MAP_READ | COPY_DST destination must be rejected.
    assert!(
        matches!(
            queue.write_buffer(&rb_a, 0, &[0x5A; 256]),
            Err(Dx12Error::InvalidArgument(_))
        ),
        "write_buffer into a mapped MAP_READ buffer must fail"
    );
    rb_a.unmap().expect("unmap rb_a");
    queue
        .write_buffer(&rb_a, 0, &[0x5A; 256])
        .expect("stage write into unmapped rb_a");
    rb_a.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll rb_a mapped");
    assert!(
        matches!(queue.submit(std::iter::empty()), Err(Dx12Error::InvalidArgument(_))),
        "empty submit must reject staged copy into a currently mapped buffer"
    );
    rb_a.unmap().expect("unmap rb_a before flush");
    queue
        .submit(std::iter::empty())
        .expect("empty submit flushes staged copy once unmapped");
    device.poll(PollType::wait_indefinitely()).expect("poll flush");
    assert_eq!(readback_bytes(&device, &rb_a, 256), vec![0x5A; 256]);
}

#[test]
fn small_msaa_rt_and_ds_textures_fallback_to_committed_and_resolve() {
    let (_instance, device, queue) = open_warp();
    let committed_before = device.memory_stats().committed_allocations;

    let msaa_color = device
        .create_texture(&TextureDescriptor {
            label: Some("msaa4_color"),
            size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 4,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create small 4x MSAA color RT");
    let msaa_depth = device
        .create_texture(&TextureDescriptor {
            label: Some("msaa4_depth"),
            size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 4,
            dimension: TextureDimension::D2,
            format: TextureFormat::Depth32Float,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create small 4x MSAA depth DS");
    assert!(
        device.memory_stats().committed_allocations >= committed_before + 2,
        "4 MiB-aligned small MSAA RT/DS textures must fall back to CreateCommittedResource"
    );

    let resolve_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("resolve_1x"),
            size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create resolve target");

    let msaa_view = msaa_color.create_view(&TextureViewDescriptor::default()).expect("msaa view");
    let depth_view = msaa_depth.create_view(&TextureViewDescriptor::default()).expect("depth view");
    let resolve_view = resolve_tex.create_view(&TextureViewDescriptor::default()).expect("res view");

    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("msaa_rb"),
            size: 256 * 4,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("msaa_rb");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("msaa_enc") })
        .expect("enc");
    {
        let _pass = enc
            .begin_render_pass(&Dx12RenderPassDescriptor {
                label: Some("msaa_clear_resolve"),
                color_attachments: &[Some(Dx12RenderPassColorAttachment {
                    view: &msaa_view,
                    resolve_target: Some(&resolve_view),
                    ops: Operations { load: LoadOp::Clear(Color::GREEN), store: StoreOp::Store },
                })],
                depth_stencil_attachment: Some(Dx12RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
                    stencil_ops: None,
                }),
            })
            .expect("begin MSAA render pass");
    }
    enc.copy_texture_to_buffer(
        &resolve_tex,
        0,
        Origin3d::ZERO,
        &rb,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) },
        Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
    )
    .expect("copy resolved texture");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");

    let pixels = readback_bytes(&device, &rb, 256 * 4);
    assert_eq!(&pixels[0..4], &[0, 255, 0, 255]);
    assert_eq!(&pixels[(2 * 64 + 32) * 4..(2 * 64 + 32) * 4 + 4], &[0, 255, 0, 255]);
}

#[test]
fn combined_generic_read_buffer_states_stay_valid_simultaneously() {
    let (_instance, device, queue) = open_warp();

    let shared_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("multi_read_buf"),
            size: 256,
            usage: BufferUsages::VERTEX
                | BufferUsages::INDEX
                | BufferUsages::UNIFORM
                | BufferUsages::STORAGE
                | BufferUsages::COPY_SRC
                | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        })
        .expect("shared_buf");
    {
        let mut view = shared_buf.get_mapped_range_mut(0..256).expect("map shared_buf");
        view[0..4].copy_from_slice(&42u32.to_le_bytes());
    }
    shared_buf.unmap().expect("unmap shared_buf");

    let out_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("multi_read_out"),
            size: 64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("out_buf");
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("multi_read_rb"),
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("rb");

    let hlsl = "
cbuffer Params : register(b0, space0) { uint4 cval; };
ByteAddressBuffer Src : register(t0, space0);
RWByteAddressBuffer Dst : register(u0, space0);
[numthreads(1, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    Dst.Store(0, cval.x + Src.Load(0));
}
";
    let shader = device
        .create_shader_hlsl(Some("combo_read_cs"), hlsl, "cs_main", "cs_5_1")
        .expect("compile combo HLSL");
    let bgl = device.create_bind_group_layout(
        Some("combo_bgl"),
        &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 2,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    );
    let bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("combo_bg"),
            layout: &bgl,
            entries: &[
                Dx12BindGroupEntry {
                    binding: 0,
                    resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                        buffer: &shared_buf,
                        offset: 0,
                        size: None,
                    }),
                },
                Dx12BindGroupEntry {
                    binding: 1,
                    resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                        buffer: &shared_buf,
                        offset: 0,
                        size: None,
                    }),
                },
                Dx12BindGroupEntry {
                    binding: 2,
                    resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                        buffer: &out_buf,
                        offset: 0,
                        size: None,
                    }),
                },
            ],
        })
        .expect("combo bind group");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("combo_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        })
        .expect("combo pl");
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("combo_cp"),
            layout: &pl,
            module: &shader,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("combo cp");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("combo_enc") })
        .expect("combo enc");
    {
        let mut pass = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("combo_pass") })
            .expect("combo pass");
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]).expect("set combo bg");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&out_buf, 0, &rb, 0, 64).expect("copy out");
    queue.submit([enc.finish().expect("finish combo")]).expect("submit combo");
    assert_eq!(
        shared_buf.committed_state(),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    );
    device.poll(PollType::wait_indefinitely()).expect("poll combo");
    let out = readback_bytes(&device, &rb, 64);
    assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 84);

    // Queueing VERTEX + INDEX + COPY_SRC on one encoder combines all three read bits cleanly.
    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("combo_vb_ib") })
        .expect("enc2");
    enc2.queue_buffer_transition(&shared_buf, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
    enc2.queue_buffer_transition(&shared_buf, D3D12_RESOURCE_STATE_INDEX_BUFFER);
    enc2.copy_buffer_to_buffer(&shared_buf, 0, &rb, 0, 64).expect("copy shared");
    queue.submit([enc2.finish().expect("finish enc2")]).expect("submit enc2");
    assert_eq!(
        shared_buf.committed_state(),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            | D3D12_RESOURCE_STATE_INDEX_BUFFER
            | D3D12_RESOURCE_STATE_COPY_SOURCE
    );
    device.poll(PollType::wait_indefinitely()).expect("poll enc2");
    let copied = readback_bytes(&device, &rb, 64);
    assert_eq!(u32::from_le_bytes(copied[0..4].try_into().unwrap()), 42);
}

#[test]
fn recycled_placed_buffers_zero_uncovered_bytes_and_cbv_tail() {
    let (_instance, device, queue) = open_warp();
    assert!(device.memory_stats().placed_suballoc_enabled, "WARP uses placed suballocation");

    let mk_buf = |label, size, usage, mapped_at_creation| {
        device
            .create_buffer(&BufferDescriptor { label: Some(label), size, usage, mapped_at_creation })
            .expect(label)
    };
    let rb = mk_buf("rb", 256, BufferUsages::COPY_DST | BufferUsages::MAP_READ, false);
    let out_buf = mk_buf("out_buf", 256, BufferUsages::STORAGE | BufferUsages::COPY_SRC, false);
    let dirty_slot = |fill: u8| -> u64 {
        let dirty = mk_buf("dirty_buf", 256, BufferUsages::COPY_DST | BufferUsages::COPY_SRC, false);
        let va = dirty.gpu_va;
        queue.write_buffer(&dirty, 0, &[fill; 256]).expect("write dirty");
        queue.submit(std::iter::empty()).expect("submit dirty");
        device.poll(PollType::wait_indefinitely()).expect("poll dirty");
        drop(dirty);
        va
    };

    // 1. Partial staged write zeroes uncovered prefix and suffix while preserving written bytes.
    let va1 = dirty_slot(0xDE);
    let partial = mk_buf("partial", 256, BufferUsages::COPY_DST | BufferUsages::COPY_SRC, false);
    assert_eq!(partial.gpu_va, va1, "partial buffer must reuse recycled slot");
    queue.write_buffer(&partial, 64, &[0xAB; 32]).expect("partial write");
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_buffer_to_buffer(&partial, 0, &rb, 0, 256).expect("copy partial");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    let out = readback_bytes(&device, &rb, 256);
    assert!(out[..64].iter().all(|&b| b == 0), "uncovered prefix must be zero");
    assert_eq!(&out[64..96], &[0xAB; 32]);
    assert!(out[96..].iter().all(|&b| b == 0), "uncovered suffix must be zero");
    drop(partial);

    // 2. Unwritten recycled buffer read directly in a command buffer is zeroed in the preamble.
    let va2 = dirty_slot(0xEE);
    let unread = mk_buf("unread", 256, BufferUsages::COPY_DST | BufferUsages::COPY_SRC, false);
    assert_eq!(unread.gpu_va, va2, "unread buffer must reuse recycled slot");
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_buffer_to_buffer(&unread, 0, &rb, 0, 256).expect("copy unread");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert!(readback_bytes(&device, &rb, 256).iter().all(|&b| b == 0));
    drop(unread);

    // 3. Full aligned staged overwrite skips allocating an extra zero-fill upload slice.
    let va3 = dirty_slot(0xCC);
    let full = mk_buf("full", 256, BufferUsages::COPY_DST | BufferUsages::COPY_SRC, false);
    assert_eq!(full.gpu_va, va3, "full buffer must reuse recycled slot");
    let before = device.upload_ring_stats().total_uploads;
    queue.write_buffer(&full, 0, &[0x55; 256]).expect("full write");
    assert_eq!(device.upload_ring_stats().total_uploads, before + 1);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_buffer_to_buffer(&full, 0, &rb, 0, 256).expect("copy full");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert_eq!(device.upload_ring_stats().total_uploads, before + 1, "full write skips zero slice");
    assert_eq!(readback_bytes(&device, &rb, 256), vec![0x55; 256]);
    drop(full);

    // 4. `mapped_at_creation` recycled UNIFORM buffer keeps mapped length `desc.size` (16 B)
    //    while flushing zeroed trailing 256 B CBV padding on `unmap`.
    let va4 = dirty_slot(0xDD);
    let ubo = mk_buf("ubo", 16, BufferUsages::UNIFORM | BufferUsages::COPY_SRC, true);
    assert_eq!(ubo.gpu_va, va4, "ubo must reuse recycled slot");
    assert_eq!(ubo.size(), 16);
    assert!(ubo.get_mapped_range(0..256).is_err(), "mapped view must stay clamped to desc.size");
    ubo.get_mapped_range_mut(0..16).expect("map ubo").fill(0x77);
    ubo.unmap().expect("unmap ubo");

    let hlsl = "
cbuffer Params : register(b0, space0) { uint4 w[16]; };
RWByteAddressBuffer Dst : register(u0, space0);
[numthreads(1, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    [unroll] for (uint i = 0; i < 16; ++i) { Dst.Store4(i * 16, w[i]); }
}
";
    let shader = device.create_shader_hlsl(Some("cbv_tail_cs"), hlsl, "cs_main", "cs_5_1").expect("cs");
    let bgl = device.create_bind_group_layout(
        Some("cbv_tail_bgl"),
        &[
            BindGroupLayoutEntry {
                binding: 0, visibility: ShaderStages::COMPUTE, count: None,
                ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            },
            BindGroupLayoutEntry {
                binding: 1, visibility: ShaderStages::COMPUTE, count: None,
                ty: BindingType::Buffer { ty: BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
            },
        ],
    );
    let bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("cbv_tail_bg"),
            layout: &bgl,
            entries: &[
                Dx12BindGroupEntry { binding: 0, resource: Dx12BindingResource::Buffer(Dx12BufferBinding { buffer: &ubo, offset: 0, size: None }) },
                Dx12BindGroupEntry { binding: 1, resource: Dx12BindingResource::Buffer(Dx12BufferBinding { buffer: &out_buf, offset: 0, size: None }) },
            ],
        })
        .expect("bg");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor { label: Some("cbv_tail_pl"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 })
        .expect("pl");
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor { label: Some("cbv_tail_cp"), layout: &pl, module: &shader, entry_point: "cs_main", constants: &[] })
        .expect("cp");
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    {
        let mut pass = enc.begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("cbv_tail") }).expect("pass");
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]).expect("set_bg");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&out_buf, 0, &rb, 0, 256).expect("copy out");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    let cbv = readback_bytes(&device, &rb, 256);
    assert_eq!(&cbv[..16], &[0x77; 16]);
    assert!(cbv[16..].iter().all(|&b| b == 0), "trailing CBV padding must be zeroed");
}

#[test]
fn recycled_non_rtds_textures_zero_untouched_texels_and_skip_full_overwrite() {
    const W: u32 = 64;
    const H: u32 = 64;
    const ROW: u32 = W * 4;
    const LEN: usize = (ROW * H) as usize;
    let full_ext = Extent3d { width: W, height: H, depth_or_array_layers: 1 };
    let full_layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW), rows_per_image: Some(H) };
    let (_instance, device, queue) = open_warp();
    assert!(device.memory_stats().placed_suballoc_enabled);

    let mk_tex = |label| -> Dx12Texture {
        device
            .create_texture(&TextureDescriptor {
                label: Some(label), size: full_ext, mip_level_count: 1, sample_count: 1,
                dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
                view_formats: &[] as &[TextureFormat],
            })
            .expect(label)
    };
    let rb = device
        .create_buffer(&BufferDescriptor {
            label: Some("tex_rb"), size: LEN as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
        })
        .expect("rb");
    let read_tex = |tex: &Dx12Texture| -> Vec<u8> {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
        enc.copy_texture_to_buffer(tex, 0, Origin3d::ZERO, &rb, full_layout, full_ext).expect("copy tex");
        queue.submit([enc.finish().expect("finish")]).expect("submit");
        device.poll(PollType::wait_indefinitely()).expect("poll");
        readback_bytes(&device, &rb, LEN as u64)
    };
    let dirty_tex = |fill: u8| {
        let t = mk_tex("dirty_tex");
        let data = vec![fill; LEN];
        queue.write_texture(&t, 0, Origin3d::ZERO, &data, full_layout, full_ext).expect("dirty wt");
        queue.submit(std::iter::empty()).expect("submit dirty");
        device.poll(PollType::wait_indefinitely()).expect("poll dirty");
        drop(t);
        let st = device.memory_stats();
        assert_eq!((st.placed_heaps, st.placed_live_bytes), (1, 0));
    };

    // 1. Partial staged `write_texture` (8x8 at (16, 16)) leaves all untouched texels zero.
    dirty_tex(0xEE);
    let t1 = mk_tex("t1");
    assert_eq!(device.memory_stats().placed_heaps, 1);
    queue
        .write_texture(
            &t1, 0, Origin3d { x: 16, y: 16, z: 0 }, &[0x33u8; 8 * 8 * 4],
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: Some(8) },
            Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        )
        .expect("partial wt");
    let px1 = read_tex(&t1);
    for y in 0..H {
        for x in 0..W {
            let off = (y * ROW + x * 4) as usize;
            let expected = if (16..24).contains(&x) && (16..24).contains(&y) { [0x33; 4] } else { [0; 4] };
            assert_eq!(&px1[off..off + 4], &expected, "t1 texel ({x},{y})");
        }
    }
    drop(t1);

    // 2. Encoder partial `copy_buffer_to_texture` (8x8 at (0, 0)) zeroes untouched texels in preamble.
    dirty_tex(0xCC);
    let stg = device
        .create_buffer(&BufferDescriptor {
            label: Some("stg"), size: LEN as u64,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC, mapped_at_creation: true,
        })
        .expect("stg");
    stg.get_mapped_range_mut(0..LEN as u64).expect("map stg").fill(0x44);
    stg.unmap().expect("unmap stg");
    let t2 = mk_tex("t2");
    assert_eq!(device.memory_stats().placed_heaps, 1);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_buffer_to_texture(
        &stg,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW), rows_per_image: Some(8) },
        &t2, 0, Origin3d::ZERO, Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    )
    .expect("partial cbt");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    let px2 = read_tex(&t2);
    for y in 0..H {
        for x in 0..W {
            let off = (y * ROW + x * 4) as usize;
            let expected = if x < 8 && y < 8 { [0x44; 4] } else { [0; 4] };
            assert_eq!(&px2[off..off + 4], &expected, "t2 texel ({x},{y})");
        }
    }
    drop(t2);

    // 3. Full-overwrite staged `write_texture` skips extra zero-copy, and `clear_texture` zeroes it.
    dirty_tex(0xBB);
    let t3 = mk_tex("t3");
    assert_eq!(device.memory_stats().placed_heaps, 1);
    let before = device.upload_ring_stats().total_uploads;
    queue.write_texture(&t3, 0, Origin3d::ZERO, &[0x66; LEN], full_layout, full_ext).expect("full wt");
    assert_eq!(device.upload_ring_stats().total_uploads, before + 1);
    let px3 = read_tex(&t3);
    assert_eq!(device.upload_ring_stats().total_uploads, before + 1, "full write_texture skips zero copy");
    assert!(px3.iter().all(|&b| b == 0x66));
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.clear_texture(&t3, &ImageSubresourceRange::default()).expect("clear non-rt tex");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert!(read_tex(&t3).iter().all(|&b| b == 0));
    drop(t3);

    // 4. Full-overwrite encoder `copy_buffer_to_texture` skips extra zero-copy.
    dirty_tex(0xAA);
    let t4 = mk_tex("t4");
    assert_eq!(device.memory_stats().placed_heaps, 1);
    let before = device.upload_ring_stats().total_uploads;
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_buffer_to_texture(&stg, full_layout, &t4, 0, Origin3d::ZERO, full_ext).expect("full cbt");
    queue.submit([enc.finish().expect("finish")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("poll");
    assert_eq!(device.upload_ring_stats().total_uploads, before, "full copy_buffer_to_texture skips zero copy");
    assert!(read_tex(&t4).iter().all(|&b| b == 0x44));
    drop(t4);

    // 5. Non-RT Depth24Plus / Depth24PlusStencil8 bypass dirty PlacedBlock via OS-zeroed committed
    //    allocations so submit never fails trying to CopyTextureRegion a depth plane or leaks VRAM.
    dirty_tex(0xFF);
    let committed_before = device.memory_stats().committed_allocations;
    let mk_depth = |label, format, usage| {
        device
            .create_texture(&TextureDescriptor {
                label: Some(label), size: full_ext, mip_level_count: 1, sample_count: 1,
                dimension: TextureDimension::D2, format, usage, view_formats: &[] as &[TextureFormat],
            })
            .expect(label)
    };
    let d24 = mk_depth("d24", TextureFormat::Depth24Plus, TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC);
    let d24s8 = mk_depth("d24s8", TextureFormat::Depth24PlusStencil8, TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC);
    let st = device.memory_stats();
    assert_eq!(st.committed_allocations, committed_before + 2, "uncopyable non-RT depth formats bypass PlacedBlock");
    assert_eq!((st.placed_heaps, st.placed_live_bytes), (1, 0));
    let d24_dst = mk_depth("d24_dst", TextureFormat::Depth24Plus, TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST);
    let d24s8_dst = mk_depth("d24s8_dst", TextureFormat::Depth24PlusStencil8, TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    enc.copy_texture_to_texture(&d24, 0, Origin3d::ZERO, &d24_dst, 0, Origin3d::ZERO, full_ext).expect("copy d24");
    enc.copy_texture_to_texture(&d24s8, 0, Origin3d::ZERO, &d24s8_dst, 0, Origin3d::ZERO, full_ext).expect("copy d24s8");
    enc.copy_texture_to_buffer_aspect(&d24s8, 0, Origin3d::ZERO, TextureAspect::StencilOnly, &rb, full_layout, full_ext)
        .expect("rb d24s8 stencil");
    queue.submit([enc.finish().expect("finish")]).expect("submit non-rt depth copies");
    device.poll(PollType::wait_indefinitely()).expect("poll depth copies");
    let stencil = readback_bytes(&device, &rb, LEN as u64);
    for y in 0..H as usize {
        assert!(stencil[y * ROW as usize..y * ROW as usize + W as usize].iter().all(|&b| b == 0));
    }
}