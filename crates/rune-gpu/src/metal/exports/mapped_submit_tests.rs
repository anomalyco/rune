use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::metal::exports::{self, util::DeviceExt as _};
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferAsyncError, BufferBindingType, BufferDescriptor,
    BufferUsages, Color,
    CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, IndexFormat,
    InstanceDescriptor, LoadOp, MapMode, Operations, Origin3d, PipelineCompilationOptions,
    PollType, RequestAdapterOptions, ShaderStages, StoreOp, TexelCopyBufferInfo,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat,
    TextureUsages, TextureViewDescriptor,
};

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn mapped_buf(device: &exports::Device, label: &str, size: u64, usage: BufferUsages) -> exports::Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: true,
    })
}

fn uniform_bgl(device: &exports::Device, visibility: ShaderStages) -> exports::BindGroupLayout {
    device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("mapped_test_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    })
}

fn uniform_bg(
    device: &exports::Device,
    layout: &exports::BindGroupLayout,
    buffer: &exports::Buffer,
) -> exports::BindGroup {
    device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("mapped_test_bg"),
        layout,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}

#[test]
fn record_while_mapped_mutate_unmap_then_submit_succeeds() {
    let Some((device, queue)) = open_metal() else { return };
    let scope = device.push_error_scope(ErrorFilter::Validation);

    let payload: [u8; 16] = [
        0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0,
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
    ];
    let src = mapped_buf(&device, "copy_src", 16, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("copy_dst"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let tex_src = mapped_buf(&device, "tex_src", 256, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    let tex_extent = Extent3d { width: 4, height: 1, depth_or_array_layers: 1 };
    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("mapped_tex"),
        size: tex_extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let tex_rb = device.create_buffer(&BufferDescriptor {
        label: Some("tex_rb"),
        size: 256,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let rt = device.create_texture(&exports::TextureDescriptor {
        label: Some("mapped_rt"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let rt_view = rt.create_view(&TextureViewDescriptor::default());
    let vb = mapped_buf(&device, "vb", 16, BufferUsages::VERTEX | BufferUsages::COPY_DST);
    let ib = mapped_buf(&device, "ib", 16, BufferUsages::INDEX | BufferUsages::COPY_DST);
    let ub = mapped_buf(&device, "ub", 16, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let rp_bgl = uniform_bgl(&device, ShaderStages::VERTEX_FRAGMENT);
    let rp_bg = uniform_bg(&device, &rp_bgl, &ub);

    let cu = mapped_buf(&device, "cu", 16, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
    let indirect = mapped_buf(&device, "indirect", 16, BufferUsages::INDIRECT | BufferUsages::COPY_DST);
    let cp_bgl = uniform_bgl(&device, ShaderStages::COMPUTE);
    let cp_bg = uniform_bg(&device, &cp_bgl, &cu);
    let cp_pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("cp_pl"),
        bind_group_layouts: &[Some(&cp_bgl)],
        immediate_size: 0,
    });
    let msl = rune_objc::NSString::from_str(
        "#include <metal_stdlib>\nusing namespace metal;\nkernel void cs_main(constant uint4& u [[buffer(0)]]) { (void)u; }\n",
    );
    let lib = device
        .raw_metal_device()
        .new_library_with_source(&msl, None)
    .expect("compile minimal MSL compute shader");
    let shader = exports::ShaderModule {
        raw: Arc::new(crate::metal::shader::ShaderModule::Library {
            library: Ok(lib),
            entries: vec![("cs_main".to_owned(), [1, 1, 1])],
        }),
    };
    let cp_pipe = device.create_compute_pipeline(&exports::ComputePipelineDescriptor {
        label: Some("cp_pipe"),
        layout: Some(&cp_pl),
        module: &shader,
        entry_point: Some("cs_main"),
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    assert!(Arc::ptr_eq(&cp_pipe.layouts, &cp_pl.layouts));

    let mut src_v = src.slice(..).get_mapped_range_mut().unwrap();
    let mut tex_v = tex_src.slice(..).get_mapped_range_mut().unwrap();
    let mut vb_v = vb.slice(..).get_mapped_range_mut().unwrap();
    let mut ib_v = ib.slice(..).get_mapped_range_mut().unwrap();
    let mut ub_v = ub.slice(..).get_mapped_range_mut().unwrap();
    let mut cu_v = cu.slice(..).get_mapped_range_mut().unwrap();
    let mut ind_v = indirect.slice(..).get_mapped_range_mut().unwrap();

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    // Two back-to-back copies on `src`/`dst` also verify 8-entry tail deduplication.
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(8));
    enc.copy_buffer_to_buffer(&src, 8, &dst, 8, Some(8));
    let row_layout = TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(256),
        rows_per_image: Some(1),
    };
    enc.copy_buffer_to_texture(
        TexelCopyBufferInfo { buffer: &tex_src, layout: row_layout },
        tex.as_image_copy(),
        tex_extent,
    );
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo { buffer: &tex_rb, layout: row_layout },
        tex_extent,
    );
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("rp_mapped"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_vertex_buffer(0, vb.slice(..));
        rp.set_index_buffer(ib.slice(..), IndexFormat::Uint16);
        rp.set_bind_group(0, &rp_bg, &[]);
    }
    let has_indirect = device.0.shared.supports_indirect;
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_pipeline(&cp_pipe);
        cp.set_bind_group(0, &cp_bg, &[]);
        if has_indirect {
            cp.dispatch_workgroups_indirect(&indirect, 0);
        }
    }

    // Mutate bytes while mapped after recording, then drop views and unmap before submit.
    src_v.copy_from_slice(&payload);
    tex_v[0..4].copy_from_slice(&[11, 22, 33, 255]);
    vb_v[0] = 1;
    ib_v[0] = 2;
    ub_v[0] = 3;
    cu_v[0..4].copy_from_slice(&42u32.to_ne_bytes());
    ind_v[0..4].copy_from_slice(&1u32.to_ne_bytes());
    ind_v[4..8].copy_from_slice(&1u32.to_ne_bytes());
    ind_v[8..12].copy_from_slice(&1u32.to_ne_bytes());
    drop((src_v, tex_v, vb_v, ib_v, ub_v, cu_v, ind_v));
    for b in [&src, &tex_src, &vb, &ib, &ub, &cu, &indirect] {
        b.unmap();
    }

    enc.map_buffer_on_submit(&dst, MapMode::Read, .., |r| assert!(r.is_ok()));
    enc.map_buffer_on_submit(&tex_rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    let cb = enc.finish();
    let tracked = |b: &exports::Buffer| {
        let tracker = b.map_tracker.as_ref().expect("mapped buffer has map_tracker");
        cb.used_buffers.iter().any(|m| Arc::ptr_eq(m, tracker))
    };
    let src_tracker = src.map_tracker.as_ref().expect("src has map_tracker");
    assert_eq!(cb.used_buffers.iter().filter(|m| Arc::ptr_eq(m, src_tracker)).count(), 1);
    assert!(tracked(&vb));
    assert!(tracked(&ib));
    assert!(tracked(&ub));
    assert!(tracked(&cu));
    if has_indirect {
        assert!(tracked(&indirect));
    }

    queue.submit([cb]);
    device.poll(PollType::wait_indefinitely()).expect("poll metal");
    assert_eq!(&*dst.slice(..).get_mapped_range().unwrap(), &payload);
    assert_eq!(&tex_rb.slice(..).get_mapped_range().unwrap()[0..4], &[11, 22, 33, 255]);
    dst.unmap();
    tex_rb.unmap();
    assert!(rune_core::task::block_on(scope.pop()).is_none());
}

#[test]
fn submit_while_mapped_or_pending_rejects_and_recovers_after_unmap() {
    let Some((device, queue)) = open_metal() else { return };
    let src = mapped_buf(&device, "still_mapped", 16, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("dst"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    // 1. Mapped buffer rejected at submit; deferred map receives Err and work_done is dropped.
    let map_err = Arc::new(AtomicBool::new(false));
    let work_done = Arc::new(AtomicBool::new(false));
    let (m2, w2) = (Arc::clone(&map_err), Arc::clone(&work_done));
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
    enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        m2.store(r.is_err(), Ordering::SeqCst);
    });
    enc.on_submitted_work_done(move || w2.store(true, Ordering::SeqCst));

    let scope = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([enc.finish()]).index, 0);
    let err = rune_core::task::block_on(scope.pop()).expect("expected validation error");
    assert!(format!("{err}").contains("mapped or pending-map"), "unexpected: {err}");
    assert!(map_err.load(Ordering::SeqCst));
    assert!(!work_done.load(Ordering::SeqCst));

    // Unmapping allows a subsequent submit to succeed.
    src.unmap();
    let scope_ok = device.push_error_scope(ErrorFilter::Validation);
    let mut enc_ok = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_ok.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
    queue.submit([enc_ok.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll ok");
    assert!(rune_core::task::block_on(scope_ok.pop()).is_none());

    // 2. Pending-map buffer rejected at submit; cancelling via unmap allows a subsequent submit.
    let pending = device.create_buffer(&BufferDescriptor {
        label: Some("pending"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    pending.slice(..).map_async(MapMode::Read, |_| {});
    assert!(pending.is_mapped_or_pending());

    let pending_err = Arc::new(AtomicBool::new(false));
    let pe2 = Arc::clone(&pending_err);
    let mut enc_p = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_p.copy_buffer_to_buffer(&pending, 0, &dst, 0, Some(16));
    enc_p.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        pe2.store(r.is_err(), Ordering::SeqCst);
    });
    let scope_p = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([enc_p.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_p.pop()).is_some());
    assert!(pending_err.load(Ordering::SeqCst));

    pending.unmap();
    let scope_p_ok = device.push_error_scope(ErrorFilter::Validation);
    let mut enc_p_ok = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_p_ok.copy_buffer_to_buffer(&pending, 0, &dst, 0, Some(16));
    queue.submit([enc_p_ok.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll pending ok");
    assert!(rune_core::task::block_on(scope_p_ok.pop()).is_none());
}

#[test]
fn multi_cb_batch_with_mapped_buffer_rejects_atomically() {
    let Some((device, queue)) = open_metal() else { return };
    let sentinel = [0x5Au8; 16];
    let overwrite = [0xEEu8; 16];
    let good_src = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("good_src"),
        contents: &overwrite,
        usage: BufferUsages::COPY_SRC,
    });
    let target = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("target"),
        contents: &sentinel,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    });
    let mapped_src = mapped_buf(&device, "mapped_src", 16, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    let other_dst = device.create_buffer(&BufferDescriptor {
        label: Some("other_dst"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let cb1_err = Arc::new(AtomicBool::new(false));
    let cb2_err = Arc::new(AtomicBool::new(false));
    let (e1, e2) = (Arc::clone(&cb1_err), Arc::clone(&cb2_err));

    let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc1.copy_buffer_to_buffer(&good_src, 0, &target, 0, Some(16));
    enc1.map_buffer_on_submit(&target, MapMode::Read, .., move |r| {
        e1.store(r.is_err(), Ordering::SeqCst);
    });

    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_buffer_to_buffer(&mapped_src, 0, &other_dst, 0, Some(16));
    enc2.map_buffer_on_submit(&other_dst, MapMode::Read, .., move |r| {
        e2.store(r.is_err(), Ordering::SeqCst);
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([enc1.finish(), enc2.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(cb1_err.load(Ordering::SeqCst));
    assert!(cb2_err.load(Ordering::SeqCst));
    mapped_src.unmap();

    let rb_ok = Arc::new(AtomicBool::new(false));
    let rb2 = Arc::clone(&rb_ok);
    target.slice(..).map_async(MapMode::Read, move |r| {
        rb2.store(r.is_ok(), Ordering::SeqCst);
    });
    device.poll(PollType::wait_indefinitely()).expect("poll sentinel");
    assert!(rb_ok.load(Ordering::SeqCst));
    assert_eq!(&*target.slice(..).get_mapped_range().unwrap(), &sentinel);
    target.unmap();
}

#[test]
fn multi_cb_batch_deferred_map_does_not_poison_later_cb() {
    let Some((device, queue)) = open_metal() else { return };
    let payload = [0x3Cu8; 16];
    let init_src = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("init_src"),
        contents: &payload,
        usage: BufferUsages::COPY_SRC,
    });
    let shared_buf = device.create_buffer(&BufferDescriptor {
        label: Some("shared_buf"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let out_buf = device.create_buffer(&BufferDescriptor {
        label: Some("out_buf"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let cb1_ok = Arc::new(AtomicBool::new(false));
    let cb2_ok = Arc::new(AtomicBool::new(false));
    let (o1, o2) = (Arc::clone(&cb1_ok), Arc::clone(&cb2_ok));

    let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc1.copy_buffer_to_buffer(&init_src, 0, &shared_buf, 0, Some(16));
    enc1.map_buffer_on_submit(&shared_buf, MapMode::Read, .., move |r| {
        o1.store(r.is_ok(), Ordering::SeqCst);
    });

    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_buffer_to_buffer(&shared_buf, 0, &out_buf, 0, Some(16));
    enc2.map_buffer_on_submit(&out_buf, MapMode::Read, .., move |r| {
        o2.store(r.is_ok(), Ordering::SeqCst);
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    queue.submit([enc1.finish(), enc2.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll batch");
    assert!(rune_core::task::block_on(scope.pop()).is_none());
    assert!(cb1_ok.load(Ordering::SeqCst));
    assert!(cb2_ok.load(Ordering::SeqCst));
    assert_eq!(&*shared_buf.slice(..).get_mapped_range().unwrap(), &payload);
    assert_eq!(&*out_buf.slice(..).get_mapped_range().unwrap(), &payload);
    shared_buf.unmap();
    out_buf.unmap();
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn write_in_place_returns_false_while_buffer_mapped_or_pending() {
    let Some((device, _queue)) = open_metal() else { return };
    let direct = crate::direct::try_direct().expect("direct_metal must register write_in_place");

    let buf = mapped_buf(
        &device,
        "direct_mapped",
        16,
        BufferUsages::UNIFORM | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    );
    {
        let mut view = buf.slice(..).get_mapped_range_mut().unwrap();
        view[..4].copy_from_slice(&[0xAA; 4]);
        assert!(!direct(&buf, 0, &[0x11, 0x22, 0x33, 0x44]));
        assert_eq!(&view[..4], &[0xAA; 4]);
    }
    assert!(!direct(&buf, 0, &[0x11, 0x22, 0x33, 0x44]));
    buf.unmap();
    assert!(direct(&buf, 0, &[0x11, 0x22, 0x33, 0x44]));

    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("direct_pending"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    rb.slice(..).map_async(MapMode::Read, |_| {});
    assert!(!direct(&rb, 0, &[0x55; 4]));
    rb.unmap();
    device.poll(PollType::wait_indefinitely()).ok();
}

#[test]
fn deferred_maps_precede_work_done_and_run_before_uncaptured_reject_panic() {
    let Some((device, queue)) = open_metal() else { return };
    let src = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("order_src"),
        contents: &[0x7Au8; 16],
        usage: BufferUsages::COPY_SRC,
    });
    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("order_dst"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    // 1-CB fast path: `map_buffer_on_submit` must fire before `on_submitted_work_done` even when
    // `on_submitted_work_done` was registered earlier on the encoder.
    let single_events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (se_done, se_map) = (Arc::clone(&single_events), Arc::clone(&single_events));
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
    enc.on_submitted_work_done(move || se_done.lock().unwrap().push("work_done"));
    enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        se_map.lock().unwrap().push("map");
    });
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll single ordering");
    assert_eq!(*single_events.lock().unwrap(), vec!["map", "work_done"]);
    dst.unmap();

    // Multi-CB batch path: every deferred map in the batch fires strictly before any `work_done`.
    let dst2 = device.create_buffer(&BufferDescriptor {
        label: Some("order_dst2"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let batch_events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (bd1, bm1) = (Arc::clone(&batch_events), Arc::clone(&batch_events));
    let (bd2, bm2) = (Arc::clone(&batch_events), Arc::clone(&batch_events));
    let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc1.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
    enc1.on_submitted_work_done(move || bd1.lock().unwrap().push("work_done_1"));
    enc1.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        bm1.lock().unwrap().push("map_1");
    });
    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_buffer_to_buffer(&src, 0, &dst2, 0, Some(16));
    enc2.on_submitted_work_done(move || bd2.lock().unwrap().push("work_done_2"));
    enc2.map_buffer_on_submit(&dst2, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        bm2.lock().unwrap().push("map_2");
    });
    queue.submit([enc1.finish(), enc2.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll batch ordering");
    assert_eq!(
        *batch_events.lock().unwrap(),
        vec!["map_1", "map_2", "work_done_1", "work_done_2"]
    );
    dst.unmap();
    dst2.unmap();

    // Uncaptured rejected submits panic in `report()`, yet deferred maps must still receive `Err`
    // and `work_done` must be dropped without running on both 1-CB and multi-CB paths.
    let mapped = mapped_buf(&device, "uncaptured_mapped", 16, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    let single_err = Arc::new(AtomicBool::new(false));
    let single_done = Arc::new(AtomicBool::new(false));
    let (sem, sed) = (Arc::clone(&single_err), Arc::clone(&single_done));
    let mut enc_s = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_s.copy_buffer_to_buffer(&mapped, 0, &dst, 0, Some(16));
    enc_s.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        sem.store(r.is_err(), Ordering::SeqCst);
    });
    enc_s.on_submitted_work_done(move || sed.store(true, Ordering::SeqCst));
    let cb_s = enc_s.finish();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            queue.submit([cb_s]);
        }))
        .is_err(),
        "uncaptured 1-CB mapped submit must panic"
    );
    assert!(single_err.load(Ordering::SeqCst));
    assert!(!single_done.load(Ordering::SeqCst));

    let b1_err = Arc::new(AtomicBool::new(false));
    let b2_err = Arc::new(AtomicBool::new(false));
    let b_done = Arc::new(AtomicBool::new(false));
    let (be1, be2, bdf) = (Arc::clone(&b1_err), Arc::clone(&b2_err), Arc::clone(&b_done));
    let mut enc_b1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_b1.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(16));
    enc_b1.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        be1.store(r.is_err(), Ordering::SeqCst);
    });
    enc_b1.on_submitted_work_done(move || bdf.store(true, Ordering::SeqCst));
    let mut enc_b2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_b2.copy_buffer_to_buffer(&mapped, 0, &dst2, 0, Some(16));
    enc_b2.map_buffer_on_submit(&dst2, MapMode::Read, .., move |r| {
        be2.store(r.is_err(), Ordering::SeqCst);
    });
    let (cb_b1, cb_b2) = (enc_b1.finish(), enc_b2.finish());
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            queue.submit([cb_b1, cb_b2]);
        }))
        .is_err(),
        "uncaptured multi-CB mapped submit must panic"
    );
    assert!(b1_err.load(Ordering::SeqCst));
    assert!(b2_err.load(Ordering::SeqCst));
    assert!(!b_done.load(Ordering::SeqCst));
    mapped.unmap();
}

#[test]
fn create_buffer_validation_rejects_oversize_conflicting_usage_and_unaligned_mapped() {
    let Some((device, _queue)) = open_metal() else { return };
    let max = device.limits().max_buffer_size;
    let mut cases = vec![
        ("u64_max", u64::MAX, BufferUsages::COPY_DST, false),
        ("rw_map", 16, BufferUsages::MAP_READ | BufferUsages::MAP_WRITE, false),
        ("unknown_bits", 16, BufferUsages::from_bits_retain(1 << 31), false),
        ("unaligned_mapped", 6, BufferUsages::COPY_DST, true),
    ];
    if let Some(over) = max.checked_add(4) {
        cases.push(("over_max", over, BufferUsages::COPY_DST, false));
    }
    for (label, size, usage, mapped_at_creation) in cases {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let buf = device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation,
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some(), "{label}: expected Validation error");
        assert!(!buf.is_mapped_or_pending(), "{label}: invalid buffer must stay unmapped");
    }
}

#[test]
fn private_texture_zero_init_and_subrect_b2t_t2t_t2b_roundtrip() {
    let Some((device, queue)) = open_metal() else { return };
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let desc = exports::TextureDescriptor {
        label: Some("priv_src"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let src = device.create_texture(&desc);
    let dst = device.create_texture(&exports::TextureDescriptor { label: Some("priv_dst"), ..desc });
    assert!(!src.raw.raw.is_shared() && !src.raw.raw.is_lazy());
    let up = mapped_buf(&device, "priv_up", 512, BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC);
    {
        let mut v = up.slice(..).get_mapped_range_mut().unwrap();
        v[0..8].copy_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
        v[256..264].copy_from_slice(&[70, 80, 90, 255, 100, 110, 120, 255]);
    }
    up.unmap();
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("priv_rb"),
        size: 256 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let sub = Extent3d { width: 2, height: 2, depth_or_array_layers: 1 };
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_texture(
        TexelCopyBufferInfo {
            buffer: &up,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) },
        },
        TexelCopyTextureInfo { texture: &src, mip_level: 0, origin: Origin3d { x: 1, y: 1, z: 0 }, aspect: TextureAspect::All },
        sub,
    );
    enc.copy_texture_to_texture(
        TexelCopyTextureInfo { texture: &src, mip_level: 0, origin: Origin3d { x: 1, y: 1, z: 0 }, aspect: TextureAspect::All },
        TexelCopyTextureInfo { texture: &dst, mip_level: 0, origin: Origin3d { x: 2, y: 2, z: 0 }, aspect: TextureAspect::All },
        sub,
    );
    enc.copy_texture_to_buffer(
        dst.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll private texture roundtrip");
    let view = rb.slice(..).get_mapped_range().unwrap();
    let px = |x: usize, y: usize| &view[y * 256 + x * 4..y * 256 + x * 4 + 4];
    assert_eq!(px(0, 0), &[0, 0, 0, 0]);
    assert_eq!(px(1, 2), &[0, 0, 0, 0]);
    assert_eq!(px(2, 2), &[10, 20, 30, 255]);
    assert_eq!(px(3, 2), &[40, 50, 60, 255]);
    assert_eq!(px(2, 3), &[70, 80, 90, 255]);
    assert_eq!(px(3, 3), &[100, 110, 120, 255]);
    drop(view);
    rb.unmap();
    assert!(rune_core::task::block_on(scope.pop()).is_none());
}

#[test]
fn multisampled_color_texture_init_and_missing_render_attachment_validation() {
    let Some((device, _queue)) = open_metal() else { return };
    if !device.0.shared.sample_counts.x4 {
        return;
    }
    let ok_scope = device.push_error_scope(ErrorFilter::Validation);
    let msaa = device.create_texture(&exports::TextureDescriptor {
        label: Some("msaa_ok"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 4,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    assert!(msaa.raw.raw.is_valid());
    assert!(rune_core::task::block_on(ok_scope.pop()).is_none());

    let bad_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad = device.create_texture(&exports::TextureDescriptor {
        label: Some("msaa_no_rt"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 4,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert!(!bad.raw.raw.is_valid());
    assert!(rune_core::task::block_on(bad_scope.pop()).is_some());
}

#[test]
fn unmappable_buffer_map_async_fails_and_mapped_at_creation_rejects_submit() {
    let Some((device, queue)) = open_metal() else { return };
    let scope = device.push_error_scope(ErrorFilter::Validation);

    let unmappable = device.create_buffer(&BufferDescriptor {
        label: Some("unmappable"),
        size: 16,
        usage: BufferUsages::UNIFORM
            | BufferUsages::STORAGE
            | BufferUsages::VERTEX
            | BufferUsages::INDEX
            | BufferUsages::COPY_DST
            | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let unmappable_dst = device.create_buffer(&BufferDescriptor {
        label: Some("unmappable_dst"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(unmappable.map_tracker.is_none());
    assert!(unmappable_dst.map_tracker.is_none());
    assert!(!unmappable.is_mapped_or_pending());

    for mode in [MapMode::Read, MapMode::Write] {
        let res = Arc::new(Mutex::new(None));
        let res_c = Arc::clone(&res);
        unmappable.slice(..).map_async(mode, move |r| {
            *res_c.lock().unwrap() = Some(r);
        });
        assert_eq!(*res.lock().unwrap(), Some(Err(BufferAsyncError)));
        assert!(!unmappable.is_mapped_or_pending());
    }
    assert_eq!(
        unmappable.slice(..).get_mapped_range().unwrap_err().0,
        "Metal buffer is not mapped for requested range",
    );
    assert_eq!(
        unmappable.slice(..).get_mapped_range_mut().unwrap_err().0,
        "Metal buffer is not write-mapped for requested range",
    );

    let bgl = uniform_bgl(&device, ShaderStages::VERTEX_FRAGMENT);
    let bg = uniform_bg(&device, &bgl, &unmappable);
    assert!(bg.raw.as_ref().expect("valid bind group").bound_buffers.is_empty());
    let rt_view = device
        .create_texture(&exports::TextureDescriptor {
            label: Some("unmappable_rt"),
            size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&unmappable, 0, &unmappable_dst, 0, Some(16));
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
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
        });
        rp.set_bind_group(0, &bg, &[]);
        rp.set_vertex_buffer(0, unmappable.slice(..));
        rp.set_index_buffer(unmappable.slice(..), IndexFormat::Uint16);
    }
    let cb = enc.finish();
    assert!(cb.used_buffers.is_empty());
    assert_ne!(queue.submit([cb]).index, 0);
    device.poll(PollType::wait_indefinitely()).expect("poll unmappable ok");

    // `unmap()` and `destroy()` are no-ops on unmappable buffers.
    unmappable.unmap();
    unmappable.destroy();
    assert!(!unmappable.is_mapped_or_pending());

    let map_read = device.create_buffer(&BufferDescriptor {
        label: Some("map_read"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let map_write = device.create_buffer(&BufferDescriptor {
        label: Some("map_write"),
        size: 16,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    assert!(map_read.map_tracker.is_some() && !map_read.is_mapped_or_pending());
    assert!(map_write.map_tracker.is_some() && !map_write.is_mapped_or_pending());
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    // `mapped_at_creation: true` without `MAP_WRITE` still tracks mapping state and rejects submit.
    let mapped_no_usage =
        mapped_buf(&device, "mapped_no_usage", 16, BufferUsages::COPY_SRC | BufferUsages::UNIFORM);
    assert!(mapped_no_usage.map_tracker.is_some() && mapped_no_usage.is_mapped_or_pending());
    let mut enc_rej = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_rej.copy_buffer_to_buffer(&mapped_no_usage, 0, &unmappable_dst, 0, Some(16));
    let cb_rej = enc_rej.finish();
    assert!(!cb_rej.used_buffers.is_empty());
    let rej_scope = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([cb_rej]).index, 0);
    assert!(rune_core::task::block_on(rej_scope.pop()).is_some());

    mapped_no_usage.unmap();
    assert!(!mapped_no_usage.is_mapped_or_pending());
    let mut enc_ok = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_ok.copy_buffer_to_buffer(&mapped_no_usage, 0, &unmappable_dst, 0, Some(16));
    let ok_scope = device.push_error_scope(ErrorFilter::Validation);
    assert_ne!(queue.submit([enc_ok.finish()]).index, 0);
    device.poll(PollType::wait_indefinitely()).expect("poll after unmap ok");
    assert!(rune_core::task::block_on(ok_scope.pop()).is_none());
}

#[test]
fn write_buffer_with_staging_bounds_ordering_and_multi_view() {
    use crate::types::BufferSize;

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<exports::QueueWriteBufferView<'static>>();
    let sz = |n: u64| match BufferSize::new(n) {
        Some(v) => v,
        None => panic!("expected non-zero BufferSize"),
    };
    let Some((device, queue)) = open_metal() else { return };
    let read_buf = |src: &exports::Buffer| -> Vec<u8> {
        let rb = device.create_buffer(&BufferDescriptor {
            label: Some("wbw_rb"),
            size: src.size(),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(src, 0, &rb, 0, Some(src.size()));
        let ok = Arc::new(AtomicBool::new(false));
        let ok2 = Arc::clone(&ok);
        enc.map_buffer_on_submit(&rb, MapMode::Read, .., move |res| {
            ok2.store(res.is_ok(), Ordering::Release);
        });
        assert_ne!(queue.submit([enc.finish()]).index, 0);
        assert!(device.poll(PollType::wait_indefinitely()).is_ok());
        assert!(ok.load(Ordering::Acquire));
        let bytes = match rb.slice(..).get_mapped_range() {
            Ok(view) => view.to_vec(),
            Err(err) => panic!("readback map failed: {err:?}"),
        };
        rb.unmap();
        bytes
    };

    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_buf"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let inv_scope = device.push_error_scope(ErrorFilter::Validation);
    let invalid = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_invalid"),
        size: 16,
        usage: BufferUsages::empty(),
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(inv_scope.pop()).is_some());
    let clean = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&invalid, 0, sz(4)).is_none());
    assert!(queue.write_buffer_with(&buf, 12, sz(8)).is_none());
    assert!(queue.write_buffer_with(&buf, u64::MAX - 3, sz(4)).is_none());
    assert!(rune_core::task::block_on(clean.pop()).is_none());

    let no_copy = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_no_copy"),
        size: 16,
        usage: BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    for (target, off, len) in [(&no_copy, 0, 4), (&buf, 2, 4), (&buf, 0, 2)] {
        let s = device.push_error_scope(ErrorFilter::Validation);
        assert!(queue.write_buffer_with(target, off, sz(len)).is_none());
        assert!(rune_core::task::block_on(s.pop()).is_some());
    }
    let mapped = mapped_buf(&device, "wbw_mapped", 16, BufferUsages::COPY_DST);
    let s = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&mapped, 0, sz(4)).is_none());
    assert!(rune_core::task::block_on(s.pop()).is_some());
    mapped.unmap();

    let oom = device.push_error_scope(ErrorFilter::OutOfMemory);
    device.0.shared.set_faults(crate::metal::device::fault::BUFFER);
    assert!(queue.write_buffer_with(&buf, 0, sz(4)).is_none());
    assert!(rune_core::task::block_on(oom.pop()).is_some());

    // Overlapping full views stay disjoint; drop-time swap avoids opening a blit encoder.
    let Some(mut v1) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v1"); };
    let Some(mut v2) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v2"); };
    assert_ne!(v1.as_ptr(), v2.as_ptr());
    v1.fill(0x11);
    v2.fill(0x22);
    let blits_before = device.0.shared.blit_encoders.load(Ordering::Acquire);
    let ptr_before = buf.raw.store.current().map(|r| Arc::as_ptr(&r).addr());
    drop(v2);
    queue.write_buffer(&buf, 4, &[0x33; 4]);
    drop(v1);
    assert_eq!(device.0.shared.blit_encoders.load(Ordering::Acquire), blits_before);
    assert!(!buf.raw.store.pinned());
    assert_ne!(buf.raw.store.current().map(|r| Arc::as_ptr(&r).addr()), ptr_before);
    assert_eq!(read_buf(&buf), [0x11; 16]);

    // Partial idle write preserves surrounding bytes without opening a blit encoder.
    let blits_before = device.0.shared.blit_encoders.load(Ordering::Acquire);
    let Some(mut partial) = queue.write_buffer_with(&buf, 4, sz(8)) else { panic!("partial"); };
    partial.fill(0x44);
    drop(partial);
    assert_eq!(device.0.shared.blit_encoders.load(Ordering::Acquire), blits_before);
    let got = read_buf(&buf);
    assert_eq!((&got[0..4], &got[4..12], &got[12..16]), (&[0x11; 4][..], &[0x44; 8][..], &[0x11; 4][..]));

    // While an encoder holds `buf`, drop commits via `Shared::upload` ahead of the encoded copy.
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_busy_rb"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&buf, 0, &rb, 0, Some(16));
    let Some(mut busy) = queue.write_buffer_with(&buf, 4, sz(4)) else { panic!("busy"); };
    busy.fill(0x77);
    drop(busy);
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |res| assert!(res.is_ok()));
    assert_ne!(queue.submit([enc.finish()]).index, 0);
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    let busy_bytes = match rb.slice(..).get_mapped_range() {
        Ok(view) => view.to_vec(),
        Err(err) => panic!("busy map failed: {err:?}"),
    };
    rb.unmap();
    assert_eq!(&busy_bytes[4..8], &[0x77; 4]);
    assert_eq!((&busy_bytes[0..4], &busy_bytes[8..12], &busy_bytes[12..16]), (&[0x11; 4][..], &[0x44; 4][..], &[0x11; 4][..]));

    // Mapping while held rejects commit; destroy keeps active-view flag and rejects writes.
    let Some(mut held) = queue.write_buffer_with(&rb, 0, sz(16)) else { panic!("held"); };
    held.fill(0x55);
    rb.slice(..).map_async(MapMode::Read, |res| assert!(res.is_ok()));
    let s = device.push_error_scope(ErrorFilter::Validation);
    drop(held);
    assert!(rune_core::task::block_on(s.pop()).is_some());
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    let Ok(rv) = rb.slice(..).get_mapped_range() else { panic!("rv"); };
    rb.destroy();
    assert!(rb.is_mapped_or_pending());
    assert!(queue.write_buffer_with(&rb, 0, sz(4)).is_none());
    drop(rv);
    assert!(!rb.is_mapped_or_pending());

    let doomed = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_doomed"), size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC, mapped_at_creation: false,
    });
    queue.write_buffer(&doomed, 0, &[0x22; 16]);
    let Some(mut dv) = queue.write_buffer_with(&doomed, 0, sz(16)) else { panic!("dv"); };
    dv.fill(0x66);
    doomed.destroy();
    drop(dv);
    assert!(queue.write_buffer_with(&doomed, 0, sz(16)).is_none());
    assert_eq!(read_buf(&doomed), [0x22; 16]);

    if let Some((other_dev, other_q)) = open_metal() {
        let ob = other_dev.create_buffer(&BufferDescriptor {
            label: Some("wbw_other"), size: 16, usage: BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        drop((other_dev, other_q));
        let s = device.push_error_scope(ErrorFilter::Validation);
        assert!(queue.write_buffer_with(&ob, 0, sz(4)).is_none());
        assert!(rune_core::task::block_on(s.pop()).is_some());
        assert!(!device.is_lost());
    }
    device.destroy();
    assert!(queue.write_buffer_with(&buf, 0, sz(4)).is_none());
    assert!(!device.is_lost());
}
