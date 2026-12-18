//! Deterministic WebGPU parity tests for the direct Vulkan backend (raw SPIR-V, zero `wgsl` dependency).

use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex};

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferDescriptor, BufferUsages, Color, ColorTargetState,
    ColorWrites, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d,
    InstanceDescriptor, LoadOp, MapMode, MultisampleState, Operations, Origin3d,
    PipelineCompilationOptions, PollError, PollType, PrimitiveState, RequestAdapterOptions,
    ShaderStages, StorageTextureAccess, StoreOp, SubmissionIndex, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

use super::super::{VulkanError, swapchain, vk_ffi as vk};
use super::{self as exports, util::DeviceExt as _};

fn try_create_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn assert_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    assert!(
        rune_core::task::block_on(scope.pop()).is_some(),
        "expected Validation error for: {label}",
    );
}

fn assert_no_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_none(), "unexpected Validation error for {label}: {err:?}");
}

fn read_buffer(device: &exports::Device, buf: &exports::Buffer) -> Vec<u8> {
    let done = Arc::new(AtomicBool::new(false));
    let done_c = Arc::clone(&done);
    buf.slice(..).map_async(MapMode::Read, move |res| {
        assert!(res.is_ok(), "map_async failed");
        done_c.store(true, Ordering::SeqCst);
    });
    device
        .poll(PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(5)) })
        .expect("poll read_buffer");
    device.poll(PollType::Poll).expect("poll callbacks");
    assert!(done.load(Ordering::SeqCst), "map_async callback did not run");
    let data = buf.slice(..).get_mapped_range().expect("mapped range").to_vec();
    buf.unmap();
    data
}

const fn spv_op(len: u32, code: u32) -> u32 {
    (len << 16) | code
}

/// Raw SPIR-V fragment shader sampling `(0, 0)` (or `(0, 0, layer)`) mip `0` of `@group(0) @binding(0)`.
fn spirv_fs_fetch_2d(arrayed: bool, layer: u32) -> Vec<u32> {
    let mut words = vec![
        0x0723_0203, 0x0001_0000, 0, 22, 0,
        spv_op(2, 17), 1,                                          // OpCapability Shader
        spv_op(3, 14), 0, 1,                                       // OpMemoryModel Logical GLSL450
        spv_op(6, 15), 4, 4, 0x6d5f_7366, 0x006e_6961, 11,         // OpEntryPoint Fragment %4 "fs_main" %11
        spv_op(3, 16), 4, 7,                                       // OpExecutionMode %4 OriginUpperLeft
        spv_op(4, 71), 11, 30, 0,                                  // OpDecorate %11 Location 0
        spv_op(4, 71), 14, 34, 0,                                  // OpDecorate %14 DescriptorSet 0
        spv_op(4, 71), 14, 33, 0,                                  // OpDecorate %14 Binding 0
        spv_op(2, 19), 1,                                          // %1 = void
        spv_op(3, 33), 2, 1,                                       // %2 = fn() -> void
        spv_op(3, 22), 6, 32,                                      // %6 = f32
        spv_op(4, 23), 7, 6, 4,                                    // %7 = vec4<f32>
        spv_op(4, 32), 8, 3, 7,                                    // %8 = ptr Output vec4<f32>
        spv_op(9, 25), 12, 6, 1, 0, u32::from(arrayed), 0, 1, 0,   // %12 = image 2D[Array] f32
        spv_op(4, 32), 13, 0, 12,                                  // %13 = ptr UniformConstant %12
        spv_op(4, 21), 15, 32, 1,                                  // %15 = i32
        spv_op(4, 23), 16, 15, if arrayed { 3 } else { 2 },        // %16 = ivec2 / ivec3
        spv_op(4, 43), 15, 17, 0,                                  // %17 = 0i32
        spv_op(4, 43), 15, 21, layer,                              // %21 = layer i32
    ];
    if arrayed {
        words.extend_from_slice(&[spv_op(6, 44), 16, 18, 17, 17, 21]);
    } else {
        words.extend_from_slice(&[spv_op(5, 44), 16, 18, 17, 17]);
    }
    words.extend_from_slice(&[
        spv_op(4, 59), 8, 11, 3,                                   // %11 = Output vec4<f32>
        spv_op(4, 59), 13, 14, 0,                                  // %14 = UniformConstant image
        spv_op(5, 54), 1, 4, 0, 2,                                 // %4 = OpFunction
        spv_op(2, 248), 5,                                         // %5 = OpLabel
        spv_op(4, 61), 12, 19, 14,                                 // %19 = OpLoad %12 %14
        spv_op(7, 95), 7, 20, 19, 18, 2, 17,                       // %20 = OpImageFetch Lod 0
        spv_op(3, 62), 11, 20,                                     // OpStore %11 %20
        spv_op(1, 253),                                            // OpReturn
        spv_op(1, 56),                                             // OpFunctionEnd
    ]);
    words
}

/// Raw SPIR-V fragment shader fetching `(0, 0)` mip `0` of a `u32` 2D image and writing `r / 255.0`.
fn spirv_fs_fetch_2d_u32() -> Vec<u32> {
    vec![
        0x0723_0203, 0x0001_0000, 0, 32, 0,
        spv_op(2, 17), 1,
        spv_op(3, 14), 0, 1,
        spv_op(6, 15), 4, 4, 0x6d5f_7366, 0x006e_6961, 11,
        spv_op(3, 16), 4, 7,
        spv_op(4, 71), 11, 30, 0,
        spv_op(4, 71), 14, 34, 0,
        spv_op(4, 71), 14, 33, 0,
        spv_op(2, 19), 1,
        spv_op(3, 33), 2, 1,
        spv_op(3, 22), 6, 32,
        spv_op(4, 23), 7, 6, 4,
        spv_op(4, 32), 8, 3, 7,
        spv_op(4, 21), 9, 32, 0,
        spv_op(4, 23), 10, 9, 4,
        spv_op(9, 25), 12, 9, 1, 0, 0, 0, 1, 0,
        spv_op(4, 32), 13, 0, 12,
        spv_op(4, 21), 15, 32, 1,
        spv_op(4, 23), 16, 15, 2,
        spv_op(4, 43), 15, 17, 0,
        spv_op(5, 44), 16, 18, 17, 17,
        spv_op(4, 43), 6, 25, 0.0_f32.to_bits(),
        spv_op(4, 43), 6, 26, 1.0_f32.to_bits(),
        spv_op(4, 43), 6, 27, 255.0_f32.to_bits(),
        spv_op(4, 59), 8, 11, 3,
        spv_op(4, 59), 13, 14, 0,
        spv_op(5, 54), 1, 4, 0, 2,
        spv_op(2, 248), 5,
        spv_op(4, 61), 12, 19, 14,
        spv_op(7, 95), 10, 20, 19, 18, 2, 17,
        spv_op(5, 81), 9, 21, 20, 0,
        spv_op(4, 112), 6, 22, 21,
        spv_op(5, 136), 6, 23, 22, 27,
        spv_op(7, 80), 7, 24, 23, 25, 25, 26,
        spv_op(3, 62), 11, 24,
        spv_op(1, 253),
        spv_op(1, 56),
    ]
}

fn fetch_view_pixel(
    device: &exports::Device,
    queue: &exports::Queue,
    view: &exports::TextureView,
    sample_type: TextureSampleType,
    view_dimension: TextureViewDimension,
    fs_words: &[u32],
) -> [u8; 4] {
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("fetch_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture { sample_type, view_dimension, multisampled: false },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("fetch_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let vs = device.create_shader_spv(&super::tests::spirv_fullscreen_tri_vs());
    let fs = device.create_shader_spv(fs_words);
    let pipeline = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("fetch_pipe"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &vs,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &fs,
            entry_point: Some("fs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &[Some(ColorTargetState {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("fetch_bg"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: exports::BindingResource::TextureView(view),
        }],
    });
    let rt = device.create_texture(&exports::TextureDescriptor {
        label: Some("fetch_rt"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let rt_view = rt.create_view(&TextureViewDescriptor::default());
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("fetch_rb"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("fetch_rp"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(&pipeline);
        rp.set_bind_group(0, &bg, &[]);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        rt.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    let _ = queue.submit([enc.finish()]);
    let bytes = read_buffer(device, &rb);
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

#[test]
fn parity_buffer_validation_matrix_and_zero_size() {
    let Some((device, _queue)) = try_create_device() else { return };
    let max_buf = device.limits().max_buffer_size;

    assert_validation(&device, "size u64::MAX", || {
        let b = device.create_buffer(&BufferDescriptor {
            label: None, size: u64::MAX, usage: BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        assert!(b.raw_vulkan().is_none());
    });
    if max_buf <= u64::MAX - 4 {
        assert_validation(&device, "size max_buffer_size + 4", || {
            let b = device.create_buffer(&BufferDescriptor {
                label: None, size: max_buf + 4, usage: BufferUsages::COPY_DST, mapped_at_creation: false,
            });
            assert!(b.raw_vulkan().is_none());
        });
    }
    assert_validation(&device, "empty usage", || {
        let b = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::empty(), mapped_at_creation: false,
        });
        assert!(b.raw_vulkan().is_none());
    });
    assert_validation(&device, "unknown usage bits", || {
        let b = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::from_bits_retain(1 << 31), mapped_at_creation: false,
        });
        assert!(b.raw_vulkan().is_none());
    });
    assert_validation(&device, "MAP_READ | MAP_WRITE", || {
        let b = device.create_buffer(&BufferDescriptor {
            label: None, size: 16, usage: BufferUsages::MAP_READ | BufferUsages::MAP_WRITE, mapped_at_creation: false,
        });
        assert!(b.raw_vulkan().is_none());
    });
    assert_validation(&device, "mapped_at_creation size = 6", || {
        let b = device.create_buffer(&BufferDescriptor {
            label: None, size: 6, usage: BufferUsages::COPY_DST, mapped_at_creation: true,
        });
        assert!(b.raw_vulkan().is_none());
    });
    assert_validation(&device, "create_buffer_init invalid usage", || {
        let b = device.create_buffer_init(&exports::util::BufferInitDescriptor {
            label: None, contents: &[1, 2, 3, 4], usage: BufferUsages::MAP_READ | BufferUsages::MAP_WRITE,
        });
        assert!(b.raw_vulkan().is_none());
    });

    assert_no_validation(&device, "valid buffers and size 0", || {
        let r = device.create_buffer(&BufferDescriptor {
            label: None, size: 16,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        assert!(r.raw_vulkan().is_some());
        let w = device.create_buffer(&BufferDescriptor {
            label: None, size: 16,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        assert!(w.raw_vulkan().is_some());
        // Wrong MapMode must fail asynchronously.
        let wrong_mode = Arc::new(AtomicBool::new(false));
        let wm_c = Arc::clone(&wrong_mode);
        w.slice(..).map_async(MapMode::Read, move |res| {
            wm_c.store(res.is_err(), Ordering::SeqCst);
        });
        device.poll(PollType::Poll).expect("poll wrong mode");
        assert!(wrong_mode.load(Ordering::SeqCst));

        let z0 = device.create_buffer(&BufferDescriptor {
            label: None, size: 0, usage: BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        assert!(z0.raw_vulkan().is_some());
        assert_eq!(z0.size(), 0);
        assert!(read_buffer(&device, &z0).is_empty());

        let z1 = device.create_buffer(&BufferDescriptor {
            label: None, size: 0, usage: BufferUsages::COPY_SRC, mapped_at_creation: true,
        });
        assert!(z1.raw_vulkan().is_some());
        assert_eq!(z1.size(), 0);
        assert!(z1.slice(..).get_mapped_range_mut().expect("empty map").is_empty());
        z1.unmap();

        let zi = device.create_buffer_init(&exports::util::BufferInitDescriptor {
            label: None, contents: &[], usage: BufferUsages::COPY_SRC,
        });
        assert!(zi.raw_vulkan().is_some());
        assert_eq!(zi.size(), 0);
    });
}

#[test]
fn parity_submit_poll_ordering_rejection_and_concurrency() {
    let Some((device, queue)) = try_create_device() else { return };

    // 1. map_buffer_on_submit fires strictly before on_submitted_work_done.
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("ord_rb"), size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let ev1 = Arc::clone(&events);
    let ev2 = Arc::clone(&events);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.on_submitted_work_done(move || ev1.lock().unwrap().push("work_done"));
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., move |res| {
        assert!(res.is_ok());
        ev2.lock().unwrap().push("map");
    });
    let s = queue.submit([enc.finish()]);
    device
        .poll(PollType::Wait { submission_index: Some(s), timeout: Some(Duration::from_secs(5)) })
        .expect("wait order");
    assert_eq!(*events.lock().unwrap(), vec!["map", "work_done"]);
    rb.unmap();

    // 2. Rejected submit invokes deferred maps with Err outside submit_lock and drops work_done.
    let mapped_src = device.create_buffer(&BufferDescriptor {
        label: Some("mapped_src"), size: 16,
        usage: BufferUsages::COPY_SRC | BufferUsages::MAP_WRITE, mapped_at_creation: true,
    });
    let shared_c = Arc::clone(&device.0.shared);
    let map_failed = Arc::new(AtomicBool::new(false));
    let mf_c = Arc::clone(&map_failed);
    let done_ran = Arc::new(AtomicBool::new(false));
    let dr_c = Arc::clone(&done_ran);
    let mut bad_enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    bad_enc.copy_buffer_to_buffer(&mapped_src, 0, &rb, 0, 16);
    bad_enc.map_buffer_on_submit(&rb, MapMode::Read, .., move |res| {
        assert!(res.is_err(), "rejected submit must fail deferred map");
        assert!(shared_c.submit_lock.try_lock().is_ok(), "callback must run outside submit_lock");
        mf_c.store(true, Ordering::SeqCst);
    });
    bad_enc.on_submitted_work_done(move || dr_c.store(true, Ordering::SeqCst));
    assert_validation(&device, "submit mapped buffer", || {
        let idx = queue.submit([bad_enc.finish()]);
        assert_eq!(idx.index, 0);
    });
    assert!(map_failed.load(Ordering::SeqCst));
    assert!(!done_ran.load(Ordering::SeqCst));
    mapped_src.unmap();

    // 3. Dropped unsubmitted command buffer runs neither map nor work_done callbacks.
    let drop_map = Arc::new(AtomicBool::new(false));
    let dm_c = Arc::clone(&drop_map);
    let drop_done = Arc::new(AtomicBool::new(false));
    let dd_c = Arc::clone(&drop_done);
    let mut unsub = device.create_command_encoder(&CommandEncoderDescriptor::default());
    unsub.map_buffer_on_submit(&rb, MapMode::Read, .., move |_| dm_c.store(true, Ordering::SeqCst));
    unsub.on_submitted_work_done(move || dd_c.store(true, Ordering::SeqCst));
    drop(unsub.finish());
    let _ = queue.submit(core::iter::empty());
    device.poll(PollType::wait_indefinitely()).expect("wait after drop");
    assert!(!drop_map.load(Ordering::SeqCst));
    assert!(!drop_done.load(Ordering::SeqCst));

    // 4. poll(Wait { submission_index: Some(s1) }) never retires s2, and future index returns WrongSubmissionIndex.
    let last = device.0.shared.sync.last_submitted_serial();
    let bogus = SubmissionIndex::new(last + 50);
    assert!(matches!(
        device.poll(PollType::Wait { submission_index: Some(bogus), timeout: Some(Duration::from_secs(1)) }),
        Err(PollError::WrongSubmissionIndex(req, cur)) if req == last + 50 && cur == last,
    ));
    let rb2 = device.create_buffer(&BufferDescriptor {
        label: Some("ord_rb2"), size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let (s1_m, s1_d, s2_m, s2_d) = (
        Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)),
    );
    let (a, b, c, d) = (Arc::clone(&s1_m), Arc::clone(&s1_d), Arc::clone(&s2_m), Arc::clone(&s2_d));
    let mut e1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    e1.map_buffer_on_submit(&rb, MapMode::Read, .., move |r| { assert!(r.is_ok()); a.store(true, Ordering::SeqCst); });
    e1.on_submitted_work_done(move || b.store(true, Ordering::SeqCst));
    let s1 = queue.submit([e1.finish()]);

    let mut e2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    e2.map_buffer_on_submit(&rb2, MapMode::Read, .., move |r| { assert!(r.is_ok()); c.store(true, Ordering::SeqCst); });
    e2.on_submitted_work_done(move || d.store(true, Ordering::SeqCst));
    let s2 = queue.submit([e2.finish()]);

    device
        .poll(PollType::Wait { submission_index: Some(s1), timeout: Some(Duration::from_secs(5)) })
        .expect("wait s1");
    assert!(s1_m.load(Ordering::SeqCst) && s1_d.load(Ordering::SeqCst));
    assert!(!s2_m.load(Ordering::SeqCst) && !s2_d.load(Ordering::SeqCst));
    device
        .poll(PollType::Wait { submission_index: Some(s2), timeout: Some(Duration::from_secs(5)) })
        .expect("wait s2");
    assert!(s2_m.load(Ordering::SeqCst) && s2_d.load(Ordering::SeqCst));
    rb.unmap();
    rb2.unmap();

    // 5. 4-thread concurrent submits preserve exact-serial map ordering and payload integrity.
    let mut threads = Vec::new();
    for tid in 0..4u8 {
        let dev = device.clone();
        let q = queue.clone();
        threads.push(std::thread::spawn(move || {
            for iter in 0..8u8 {
                let tag = tid.wrapping_mul(31).wrapping_add(iter);
                let src = dev.create_buffer_init(&exports::util::BufferInitDescriptor {
                    label: None, contents: &[tag; 64], usage: BufferUsages::COPY_SRC,
                });
                let dst = dev.create_buffer(&BufferDescriptor {
                    label: None, size: 64,
                    usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
                });
                let mapped = Arc::new(AtomicBool::new(false));
                let m_c = Arc::clone(&mapped);
                let m_c2 = Arc::clone(&mapped);
                let mut enc = dev.create_command_encoder(&CommandEncoderDescriptor::default());
                enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 64);
                enc.on_submitted_work_done(move || {
                    assert!(m_c2.load(Ordering::SeqCst), "work_done ran before deferred map");
                });
                enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
                    assert!(r.is_ok());
                    m_c.store(true, Ordering::SeqCst);
                });
                let idx = q.submit([enc.finish()]);
                dev.poll(PollType::Wait { submission_index: Some(idx), timeout: Some(Duration::from_secs(5)) })
                    .expect("wait mt");
                while !mapped.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                let bytes = dst.slice(..).get_mapped_range().expect("mt map");
                assert_eq!(&*bytes, &[tag; 64]);
                drop(bytes);
                dst.unmap();
            }
        }));
    }
    for t in threads {
        t.join().expect("thread succeeded");
    }
}

#[test]
fn parity_texture_zero_init_subrect_copy_and_msaa_validation() {
    let Some((device, queue)) = try_create_device() else { return };
    let desc16 = exports::TextureDescriptor {
        label: None,
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let _anchor = device.create_texture(&desc16);
    {
        let poison = device.create_texture(&desc16);
        let dirty = vec![0xCDu8; 16 * 16 * 4];
        queue.write_texture(
            poison.as_image_copy(),
            &dirty,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64), rows_per_image: Some(16) },
            desc16.size,
        );
        device.poll(PollType::wait_indefinitely()).expect("wait poison");
    }
    let fresh = device.create_texture(&desc16);
    let dst = device.create_texture(&desc16);
    let patch_bytes = [0x11u8, 0x22, 0x33, 0x44].repeat(4 * 4);
    let staging = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: None, contents: &patch_bytes, usage: BufferUsages::COPY_SRC,
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: None, size: 16 * 16 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_texture(
        TexelCopyBufferInfo {
            buffer: &staging,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        },
        TexelCopyTextureInfo {
            texture: &fresh, mip_level: 0, origin: Origin3d { x: 4, y: 4, z: 0 }, aspect: TextureAspect::All,
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.copy_texture_to_texture(
        TexelCopyTextureInfo {
            texture: &fresh, mip_level: 0, origin: Origin3d { x: 2, y: 2, z: 0 }, aspect: TextureAspect::All,
        },
        TexelCopyTextureInfo {
            texture: &dst, mip_level: 0, origin: Origin3d { x: 4, y: 4, z: 0 }, aspect: TextureAspect::All,
        },
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    enc.copy_texture_to_buffer(
        dst.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(64), rows_per_image: Some(16) },
        },
        desc16.size,
    );
    let _ = queue.submit([enc.finish()]);
    let out = read_buffer(&device, &rb);
    for y in 0..16usize {
        for x in 0..16usize {
            let off = (y * 16 + x) * 4;
            let expected = if (6..10).contains(&x) && (6..10).contains(&y) {
                [0x11, 0x22, 0x33, 0x44]
            } else {
                [0, 0, 0, 0]
            };
            assert_eq!(&out[off..off + 4], &expected, "mismatch at ({x}, {y})");
        }
    }

    // Texture descriptor & MSAA validation matrix.
    let base = exports::TextureDescriptor {
        label: None,
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 4,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    };
    let cases: [(&str, exports::TextureDescriptor<'_>); 12] = [
        ("sample_count 0", exports::TextureDescriptor { sample_count: 0, ..base.clone() }),
        ("sample_count 2", exports::TextureDescriptor { sample_count: 2, ..base.clone() }),
        ("sample_count 8", exports::TextureDescriptor { sample_count: 8, ..base.clone() }),
        ("msaa D1", exports::TextureDescriptor { dimension: TextureDimension::D1, size: Extent3d { width: 8, height: 1, depth_or_array_layers: 1 }, ..base.clone() }),
        ("msaa D3", exports::TextureDescriptor { dimension: TextureDimension::D3, ..base.clone() }),
        ("msaa mips=2", exports::TextureDescriptor { mip_level_count: 2, ..base.clone() }),
        ("msaa layers=2", exports::TextureDescriptor { size: Extent3d { width: 8, height: 8, depth_or_array_layers: 2 }, ..base.clone() }),
        ("msaa no render attachment", exports::TextureDescriptor { usage: TextureUsages::COPY_SRC, ..base.clone() }),
        ("msaa storage", exports::TextureDescriptor { usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::STORAGE_BINDING, ..base.clone() }),
        ("msaa Rgba32Float", exports::TextureDescriptor { format: TextureFormat::Rgba32Float, ..base.clone() }),
        ("mip_level_count 0", exports::TextureDescriptor { sample_count: 1, mip_level_count: 0, ..base.clone() }),
        ("incompatible view_format", exports::TextureDescriptor { sample_count: 1, view_formats: &[TextureFormat::Bgra8Unorm], ..base.clone() }),
    ];
    for (name, desc) in &cases {
        assert_validation(&device, name, || {
            let t = device.create_texture(desc);
            assert!(t.raw_vulkan().is_none());
        });
    }
    assert_no_validation(&device, "valid 4x MSAA Rgba8Unorm", || {
        let msaa = device.create_texture(&base);
        assert!(msaa.raw_vulkan().is_some());
        let v = msaa.create_view(&TextureViewDescriptor::default());
        assert!(v.raw.is_some());
        assert_validation(&device, "msaa D2Array view", || {
            let bad = msaa.create_view(&TextureViewDescriptor {
                dimension: Some(TextureViewDimension::D2Array), ..Default::default()
            });
            assert!(bad.raw.is_none());
        });
    });
}

#[test]
fn parity_texture_view_gpu_sampling_and_validation() {
    let Some((device, queue)) = try_create_device() else { return };
    let fs_2d = spirv_fs_fetch_2d(false, 0);

    // 1. sRGB vs unorm alias + EXTENDED_USAGE narrowing.
    let alias_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("alias"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[TextureFormat::Rgba8UnormSrgb],
    });
    queue.write_texture(
        alias_tex.as_image_copy(),
        &[188u8, 0, 0, 255].repeat(16),
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    assert_validation(&device, "sRGB view inherits STORAGE_BINDING", || {
        let bad = alias_tex.create_view(&TextureViewDescriptor {
            format: Some(TextureFormat::Rgba8UnormSrgb), ..Default::default()
        });
        assert!(bad.raw.is_none());
    });
    let unorm_view = alias_tex.create_view(&TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8Unorm),
        usage: Some(TextureUsages::TEXTURE_BINDING),
        ..Default::default()
    });
    let srgb_view = alias_tex.create_view(&TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8UnormSrgb),
        usage: Some(TextureUsages::TEXTURE_BINDING),
        ..Default::default()
    });
    let f_ty = TextureSampleType::Float { filterable: true };
    let px_unorm = fetch_view_pixel(&device, &queue, &unorm_view, f_ty, TextureViewDimension::D2, &fs_2d);
    let px_srgb = fetch_view_pixel(&device, &queue, &srgb_view, f_ty, TextureViewDimension::D2, &fs_2d);
    assert_eq!(px_unorm, [188, 0, 0, 255]);
    assert!((120..=135).contains(&px_srgb[0]) && px_srgb[3] == 255, "expected sRGB decode ~128, got {px_srgb:?}");

    // 2. Sub-mip isolation.
    let mip_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("mips"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 3,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mips: [(u32, u32, [u8; 4]); 3] = [(0, 4, [255, 0, 0, 255]), (1, 2, [0, 255, 0, 255]), (2, 1, [0, 0, 255, 255])];
    for (mip, dim, col) in mips {
        queue.write_texture(
            TexelCopyTextureInfo { texture: &mip_tex, mip_level: mip, origin: Origin3d::ZERO, aspect: TextureAspect::All },
            &col.repeat((dim * dim) as usize),
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(dim * 4), rows_per_image: Some(dim) },
            Extent3d { width: dim, height: dim, depth_or_array_layers: 1 },
        );
    }
    let mip1 = mip_tex.create_view(&TextureViewDescriptor {
        base_mip_level: 1, mip_level_count: Some(1), ..Default::default()
    });
    let mip2 = mip_tex.create_view(&TextureViewDescriptor {
        base_mip_level: 2, mip_level_count: None, ..Default::default()
    });
    assert_eq!(fetch_view_pixel(&device, &queue, &mip1, f_ty, TextureViewDimension::D2, &fs_2d), [0, 255, 0, 255]);
    assert_eq!(fetch_view_pixel(&device, &queue, &mip2, f_ty, TextureViewDimension::D2, &fs_2d), [0, 0, 255, 255]);

    // 3. Omitted array_layer_count for D2 (defaults to 1) and D2Array (defaults to remaining).
    let arr_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("arr"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let colors = [[255u8, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 255, 255]];
    for (layer, col) in colors.iter().enumerate() {
        queue.write_texture(
            TexelCopyTextureInfo {
                texture: &arr_tex, mip_level: 0, origin: Origin3d { x: 0, y: 0, z: layer as u32 }, aspect: TextureAspect::All,
            },
            &col.repeat(16),
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        );
    }
    let slice_2d = arr_tex.create_view(&TextureViewDescriptor {
        dimension: Some(TextureViewDimension::D2), base_array_layer: 2, array_layer_count: None, ..Default::default()
    });
    assert_eq!(slice_2d.raw.as_ref().expect("d2 slice").inner.array_layer_count, 1);
    assert_eq!(fetch_view_pixel(&device, &queue, &slice_2d, f_ty, TextureViewDimension::D2, &fs_2d), [0, 0, 255, 255]);

    let slice_arr = arr_tex.create_view(&TextureViewDescriptor {
        dimension: Some(TextureViewDimension::D2Array), base_array_layer: 1, array_layer_count: None, ..Default::default()
    });
    assert_eq!(slice_arr.raw.as_ref().expect("d2array slice").inner.array_layer_count, 3);
    let fs_arr1 = spirv_fs_fetch_2d(true, 1);
    let fs_arr2 = spirv_fs_fetch_2d(true, 2);
    assert_eq!(fetch_view_pixel(&device, &queue, &slice_arr, f_ty, TextureViewDimension::D2Array, &fs_arr1), [0, 0, 255, 255]);
    assert_eq!(fetch_view_pixel(&device, &queue, &slice_arr, f_ty, TextureViewDimension::D2Array, &fs_arr2), [255, 255, 255, 255]);

    // 4. Depth32FloatStencil8 StencilOnly view retains parent VkFormat and samples stencil byte.
    let mut fmt_props = vk::FormatProperties2::default();
    if device.0.shared.instance.raw.has_props2() {
        // SAFETY: `physical_device` belongs to `instance.raw` and `fmt_props` has a valid header.
        unsafe {
            device.0.shared.instance.raw.get_physical_device_format_properties2(
                device.0.shared.physical_device,
                vk::Format::D32_SFLOAT_S8_UINT,
                &mut fmt_props,
            );
        }
    }
    let can_sample_d32s8 = if device.0.shared.instance.raw.has_props2() {
        let info = vk::PhysicalDeviceImageFormatInfo2 {
            format: vk::Format::D32_SFLOAT_S8_UINT,
            ty: vk::ImageType::TYPE_2D,
            tiling: vk::ImageTiling::OPTIMAL,
            usage: vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_DST,
            flags: vk::ImageCreateFlags::empty(),
            ..Default::default()
        };
        let mut img_props = vk::ImageFormatProperties2::default();
        // SAFETY: stack-allocated Vulkan query structs on the device's physical device.
        let img_ok = unsafe {
            device.0.shared.instance.raw.get_physical_device_image_format_properties2(
                device.0.shared.physical_device,
                &info,
                &mut img_props,
            )
        }
        .is_ok();
        img_ok && fmt_props.format_properties.optimal_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
    } else {
        true
    };
    if can_sample_d32s8 {
        let ds_tex = device.create_texture(&exports::TextureDescriptor {
            label: Some("d32s8"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Depth32FloatStencil8,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        assert!(ds_tex.raw_vulkan().is_some());
        let ds_all = ds_tex.create_view(&TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let _rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("clear_stencil"),
                color_attachments: &[],
                depth_stencil_attachment: Some(exports::RenderPassDepthStencilAttachment {
                    view: &ds_all,
                    depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
                    stencil_ops: Some(Operations { load: LoadOp::Clear(77), store: StoreOp::Store }),
                }),
                ..Default::default()
            });
        }
        let _ = queue.submit([enc.finish()]);
        let st_view = ds_tex.create_view(&TextureViewDescriptor {
            aspect: TextureAspect::StencilOnly, ..Default::default()
        });
        assert_eq!(st_view.raw.as_ref().expect("stencil view").format(), TextureFormat::Stencil8);
        let fs_u32 = spirv_fs_fetch_2d_u32();
        let px_st = fetch_view_pixel(&device, &queue, &st_view, TextureSampleType::Uint, TextureViewDimension::D2, &fs_u32);
        assert!((76..=78).contains(&px_st[0]) && px_st[3] == 255, "expected stencil ~77, got {px_st:?}");

        assert_validation(&device, "d32s8 All with Stencil8 format", || {
            let bad = ds_tex.create_view(&TextureViewDescriptor {
                aspect: TextureAspect::All, format: Some(TextureFormat::Stencil8), ..Default::default()
            });
            assert!(bad.raw.is_none());
        });
    }

    // 5. Invalid TextureViewDescriptor matrix.
    let rect_cube = device.create_texture(&exports::TextureDescriptor {
        label: Some("rect_cube"),
        size: Extent3d { width: 4, height: 2, depth_or_array_layers: 6 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let sq_cube = device.create_texture(&exports::TextureDescriptor {
        label: Some("sq_cube"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 6 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let bad_views: [(&str, &exports::Texture, TextureViewDescriptor); 15] = [
        ("empty usage", &mip_tex, TextureViewDescriptor { usage: Some(TextureUsages::empty()), ..Default::default() }),
        ("non-subset usage", &mip_tex, TextureViewDescriptor { usage: Some(TextureUsages::COPY_SRC), ..Default::default() }),
        ("mip_level_count 0", &mip_tex, TextureViewDescriptor { mip_level_count: Some(0), ..Default::default() }),
        ("array_layer_count 0", &mip_tex, TextureViewDescriptor { array_layer_count: Some(0), ..Default::default() }),
        ("base_mip OOB", &mip_tex, TextureViewDescriptor { base_mip_level: 3, ..Default::default() }),
        ("mip overflow", &mip_tex, TextureViewDescriptor { base_mip_level: 2, mip_level_count: Some(u32::MAX), ..Default::default() }),
        ("base_layer OOB", &arr_tex, TextureViewDescriptor { base_array_layer: 4, ..Default::default() }),
        ("layer overflow", &arr_tex, TextureViewDescriptor { base_array_layer: 2, array_layer_count: Some(u32::MAX), ..Default::default() }),
        ("D2 layers=2", &arr_tex, TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), array_layer_count: Some(2), ..Default::default() }),
        ("D1 on D2", &mip_tex, TextureViewDescriptor { dimension: Some(TextureViewDimension::D1), ..Default::default() }),
        ("Cube non-square", &rect_cube, TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }),
        ("Cube default 6 > 4", &arr_tex, TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }),
        ("CubeArray count=5", &sq_cube, TextureViewDescriptor { dimension: Some(TextureViewDimension::CubeArray), array_layer_count: Some(5), ..Default::default() }),
        ("DepthOnly on color", &mip_tex, TextureViewDescriptor { aspect: TextureAspect::DepthOnly, ..Default::default() }),
        ("undeclared sRGB alias", &mip_tex, TextureViewDescriptor { format: Some(TextureFormat::Rgba8UnormSrgb), ..Default::default() }),
    ];
    for (name, tex, desc) in &bad_views {
        assert_validation(&device, name, || {
            let v = tex.create_view(desc);
            assert!(v.raw.is_none());
        });
    }
    assert_no_validation(&device, "valid Cube default 6", || {
        let v = sq_cube.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::Cube), ..Default::default()
        });
        assert_eq!(v.raw.as_ref().expect("cube view").inner.array_layer_count, 6);
    });
}

#[test]
fn parity_swapchain_view_formats_and_flag_abi() {
    assert_eq!(core::mem::size_of::<vk::SwapchainCreateFlagsKHR>(), 4);
    assert_eq!(vk::SwapchainCreateFlagsKHR::MUTABLE_FORMAT.as_raw(), 0x4);
    assert_eq!(swapchain::resolve_swapchain_view_formats(TextureFormat::Bgra8UnormSrgb, &[], false).unwrap(), None);
    assert_eq!(swapchain::resolve_swapchain_view_formats(TextureFormat::Bgra8UnormSrgb, &[TextureFormat::Bgra8UnormSrgb], false).unwrap(), None);
    assert!(matches!(swapchain::resolve_swapchain_view_formats(TextureFormat::Bgra8UnormSrgb, &[TextureFormat::Bgra8Unorm], false), Err(VulkanError::Unsupported(_))));
    assert_eq!(
        swapchain::resolve_swapchain_view_formats(TextureFormat::Bgra8UnormSrgb, &[TextureFormat::Bgra8Unorm, TextureFormat::Bgra8Unorm, TextureFormat::Bgra8UnormSrgb], true).unwrap(),
        Some(vec![vk::Format::B8G8R8A8_SRGB, vk::Format::B8G8R8A8_UNORM]),
    );
    assert!(matches!(swapchain::resolve_swapchain_view_formats(TextureFormat::Bgra8UnormSrgb, &[TextureFormat::Rgba8Unorm], true), Err(VulkanError::InvalidArgument(_))));
}

#[test]
fn parity_audit_regression_guards() {
    let Some((dev_a, q_a)) = try_create_device() else { return };
    let Some((dev_b, q_b)) = try_create_device() else { return };
    let rb_desc = BufferDescriptor {
        label: None, size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    };
    let (buf_a, buf_b) = (dev_a.create_buffer(&rb_desc), dev_b.create_buffer(&rb_desc));

    // 1. Cross-device deferred map rejects submit and fails all callbacks outside submit_lock.
    let (fa, fb, wd) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (sa, sb) = (Arc::clone(&dev_a.0.shared), Arc::clone(&dev_b.0.shared));
    let (fa_c, fb_c, wd_c) = (Arc::clone(&fa), Arc::clone(&fb), Arc::clone(&wd));
    let mut enc = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.map_buffer_on_submit(&buf_a, MapMode::Read, .., move |r| { assert!(r.is_err() && sa.submit_lock.try_lock().is_ok()); fa_c.store(true, Ordering::SeqCst); });
    enc.map_buffer_on_submit(&buf_b, MapMode::Read, .., move |r| { assert!(r.is_err() && sb.submit_lock.try_lock().is_ok()); fb_c.store(true, Ordering::SeqCst); });
    enc.on_submitted_work_done(move || wd_c.store(true, Ordering::SeqCst));
    assert_validation(&dev_a, "cross-device deferred map", || assert_eq!(q_a.submit([enc.finish()]).index, 0));
    assert!(fa.load(Ordering::SeqCst) && fb.load(Ordering::SeqCst) && !wd.load(Ordering::SeqCst));
    assert!(!buf_a.raw_vulkan().unwrap().inner.map_state.lock().unwrap().is_mapped_or_pending());
    assert!(!buf_b.raw_vulkan().unwrap().inner.map_state.lock().unwrap().is_mapped_or_pending());

    // 2. Deferred surface submit returns rejected callbacks without running while a slot guard is held.
    let slot = Arc::new(Mutex::new(()));
    let (slot_c, fired) = (Arc::clone(&slot), Arc::new(AtomicBool::new(false)));
    let fired_c = Arc::clone(&fired);
    let mut d_enc = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
    d_enc.map_buffer_on_submit(&buf_b, MapMode::Read, .., move |r| {
        assert!(r.is_err() && slot_c.try_lock().is_ok(), "surface guard still held");
        fired_c.store(true, Ordering::SeqCst);
    });
    let guard = slot.lock().unwrap();
    let (res, deferred) = q_a.0.submit_for_surfaces_deferred(vec![d_enc.finish().raw.unwrap()], &mut []);
    assert!(matches!(res, Err(VulkanError::InvalidArgument(_))) && !fired.load(Ordering::SeqCst));
    drop(guard);
    for cb in deferred { cb(); }
    assert!(fired.load(Ordering::SeqCst));

    // 3. View usage enforcement: sampled-only vs storage-only vs render attachment.
    let tex = dev_a.create_texture(&exports::TextureDescriptor {
        label: Some("usage_tex"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING | TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let sampled_v = tex.create_view(&TextureViewDescriptor { usage: Some(TextureUsages::TEXTURE_BINDING), ..Default::default() });
    let storage_v = tex.create_view(&TextureViewDescriptor { usage: Some(TextureUsages::STORAGE_BINDING), ..Default::default() });
    let storage_bgl = dev_a.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None, entries: &[BindGroupLayoutEntry {
            binding: 0, visibility: ShaderStages::COMPUTE, count: None,
            ty: BindingType::StorageTexture { access: StorageTextureAccess::WriteOnly, format: TextureFormat::Rgba8Unorm, view_dimension: TextureViewDimension::D2 },
        }],
    });
    let sampled_bgl = dev_a.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None, entries: &[BindGroupLayoutEntry {
            binding: 0, visibility: ShaderStages::FRAGMENT, count: None,
            ty: BindingType::Texture { sample_type: TextureSampleType::Float { filterable: true }, view_dimension: TextureViewDimension::D2, multisampled: false },
        }],
    });
    let mk_bg = |layout: &exports::BindGroupLayout, v: &exports::TextureView| dev_a.create_bind_group(&exports::BindGroupDescriptor {
        label: None, layout, entries: &[exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(v) }],
    });
    assert_validation(&dev_a, "sampled-only as storage", || assert!(mk_bg(&storage_bgl, &sampled_v).raw.is_none()));
    assert_validation(&dev_a, "storage-only as sampled", || assert!(mk_bg(&sampled_bgl, &storage_v).raw.is_none()));
    assert_no_validation(&dev_a, "storage-only as storage", || assert!(mk_bg(&storage_bgl, &storage_v).raw.is_some()));
    assert_validation(&dev_a, "sampled-only color attachment", || {
        let mut e = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
        let _rp = e.begin_render_pass(&exports::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &sampled_v, depth_slice: None, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
    });

    // 4. Owned multi-planar NV12/P010 creation is rejected with Validation.
    for fmt in [TextureFormat::NV12, TextureFormat::P010] {
        assert_validation(&dev_a, "owned multi-planar texture", || {
            let t = dev_a.create_texture(&exports::TextureDescriptor {
                label: None, size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
                format: fmt, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
            });
            assert!(t.raw_vulkan().is_none());
        });
    }

    // 5. Device-loss retirement succeeds only for completed serials and fails unfinished maps.
    let s1 = q_b.submit(core::iter::empty());
    dev_b.poll(PollType::Wait { submission_index: Some(s1.clone()), timeout: Some(Duration::from_secs(5)) }).expect("wait s1");
    let done_buf = dev_b.create_buffer(&rb_desc);
    let s2 = {
        let _g = dev_b.0.shared.submit_lock.lock().unwrap();
        let (s2, sig2) = dev_b.0.shared.sync.prepare_submit(&dev_b.0.shared.raw).expect("prepare s2");
        dev_b.0.shared.sync.commit_submit(sig2, Vec::new());
        s2
    };
    assert!(s2 > s1.index);
    let pending_res: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let pr_c = Arc::clone(&pending_res);
    buf_b.slice(..).map_async(MapMode::Read, move |r| *pr_c.lock().unwrap() = Some(r.is_ok()));
    assert_eq!(*pending_res.lock().unwrap(), None);
    dev_b.0.shared.mark_hardware_lost_locked();
    let done_res: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let dr_c = Arc::clone(&done_res);
    let scheduled = {
        let _g = dev_b.0.shared.submit_lock.lock().unwrap();
        done_buf.raw_vulkan().unwrap().schedule_map_at_locked(
            s1.index, MapMode::Read, 0..16, Box::new(move |r| *dr_c.lock().unwrap() = Some(r.is_ok())),
        )
    };
    let Ok(done_obj) = scheduled else { panic!("schedule done_buf") };
    dev_b.0.shared.sync.retire_at(&dev_b.0.shared, s1.index, done_obj);
    assert_eq!(*done_res.lock().unwrap(), Some(true));
    assert!(matches!(dev_b.0.poll(PollType::Poll), Err(VulkanError::DeviceLost)));
    assert_eq!(*pending_res.lock().unwrap(), Some(false));
    assert!(!buf_b.raw_vulkan().unwrap().inner.map_state.lock().unwrap().is_mapped_or_pending());
    done_buf.unmap();
}
